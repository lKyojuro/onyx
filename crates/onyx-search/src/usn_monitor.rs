//! NTFS USN Change Journal coordination for [`crate::IncrementalIndexer`].

use crate::index::SearchIndex;
use crate::types::{canonical_db_path, path_starts_with_dir};
use crate::updater::{PathAction, is_path_excluded};
use onyx_windows::{UsnReadError, UsnRecord, UsnVolumeReader, extract_volume_letter};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const USN_POLL_BATCH_LIMIT: usize = 4096;

/// Active filesystem change backend used by [`crate::IncrementalIndexer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexBackendMode {
    /// Standard OS recursive directory watcher (`notify`).
    #[default]
    StandardWatcher,
    /// Native NTFS USN Change Journal reader backed by `DeviceIoControl` with `notify` fallback.
    NtfsUsnJournal,
}

/// High-level mutation classification for a single USN record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsnChangeKind {
    /// File or directory created, moved in, or renamed to a new name.
    CreateOrRename,
    /// Existing entry metadata or content modified in place.
    ModifyOnly,
    /// File or directory deleted or renamed away from its previous name.
    Delete,
}

/// A USN record already mapped to an explicit filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnResolvedChange {
    pub path: PathBuf,
    pub action: UsnChangeKind,
}

/// Maps raw NTFS USN reason flags to an index mutation kind.
///
/// Returns `None` for non-mutating close notifications (e.g., handle closed without edits).
#[must_use]
pub fn classify_usn_record(record: &UsnRecord) -> Option<UsnChangeKind> {
    if record.is_deleted() || record.is_renamed_old() {
        Some(UsnChangeKind::Delete)
    } else if record.is_created() || record.is_renamed_new() {
        Some(UsnChangeKind::CreateOrRename)
    } else if record.is_modified() {
        Some(UsnChangeKind::ModifyOnly)
    } else {
        None
    }
}

/// Filters resolved USN changes against `watched_roots` and `excluded_dirs` and coalesces them
/// into `(PathBuf, PathAction)` operations compatible with `apply_debounced_paths`.
#[must_use]
pub(crate) fn plan_usn_actions(
    changes: &[UsnResolvedChange],
    watched_roots: &[PathBuf],
    excluded_dirs: &[PathBuf],
) -> Vec<(PathBuf, PathAction)> {
    if changes.is_empty() || watched_roots.is_empty() {
        return Vec::new();
    }

    let root_canonical: Vec<String> = watched_roots
        .iter()
        .map(|root| canonical_db_path(root))
        .collect();
    let mut coalesced: HashMap<PathBuf, PathAction> = HashMap::new();

    for change in changes {
        if is_path_excluded(&change.path, excluded_dirs) {
            continue;
        }
        let candidate = canonical_db_path(&change.path);
        let in_watched_root = root_canonical
            .iter()
            .any(|root| path_starts_with_dir(&candidate, root));
        if !in_watched_root {
            continue;
        }

        // `apply_debounced_paths` inspects `symlink_metadata` on disk: missing paths are removed
        // regardless of action, whereas creations/renames require CreateOrRename so new directories
        // trigger a recursive subtree index walk.
        let action = match change.action {
            UsnChangeKind::CreateOrRename | UsnChangeKind::Delete => PathAction::CreateOrRename,
            UsnChangeKind::ModifyOnly => PathAction::ModifyOnly,
        };

        coalesced
            .entry(change.path.clone())
            .and_modify(|existing| {
                if action == PathAction::CreateOrRename {
                    *existing = PathAction::CreateOrRename;
                }
            })
            .or_insert(action);
    }

    coalesced.into_iter().collect()
}

pub(crate) struct PollOutcome {
    pub path_actions: Vec<(PathBuf, PathAction)>,
    pub reconcile_roots: Vec<PathBuf>,
}

struct VolumeUsnState {
    reader: UsnVolumeReader,
    last_usn: i64,
}

#[derive(Default)]
pub(crate) struct UsnVolumePool {
    volumes: HashMap<char, VolumeUsnState>,
}

impl UsnVolumePool {
    #[must_use]
    pub(crate) fn has_active_volumes(&self) -> bool {
        !self.volumes.is_empty()
    }

    #[must_use]
    pub(crate) fn is_volume_active(&self, root: &Path) -> bool {
        extract_volume_letter(root).is_some_and(|letter| self.volumes.contains_key(&letter))
    }

    /// Synchronizes attached NTFS USN volume readers with the active `watched_roots`.
    ///
    /// Returns `true` if at least one volume has an active USN reader.
    pub(crate) fn sync_volumes(
        &mut self,
        watched_roots: &[PathBuf],
        index: &Arc<Mutex<SearchIndex>>,
    ) -> bool {
        let mut needed: HashMap<char, PathBuf> = HashMap::new();
        for root in watched_roots {
            if let Some(letter) = extract_volume_letter(root) {
                needed.entry(letter).or_insert_with(|| root.clone());
            }
        }

        self.volumes.retain(|letter, _| needed.contains_key(letter));

        for (letter, sample_root) in needed {
            if self.volumes.contains_key(&letter) {
                continue;
            }
            self.try_attach_volume(letter, &sample_root, index);
        }

        self.has_active_volumes()
    }

    fn try_attach_volume(&mut self, letter: char, root: &Path, index: &Arc<Mutex<SearchIndex>>) {
        let (reader, current_next_usn) = match UsnVolumeReader::open(root) {
            Ok(opened) => opened,
            Err(err) => {
                tracing::debug!(
                    volume = %letter,
                    error = %err,
                    "NTFS USN reader unavailable for volume; continuing with notify watcher"
                );
                return;
            }
        };

        let vol_key = format!("{letter}:");
        let checkpoint = match index.lock() {
            Ok(guard) => guard.get_usn_checkpoint(&vol_key).ok().flatten(),
            Err(poisoned) => poisoned
                .into_inner()
                .get_usn_checkpoint(&vol_key)
                .ok()
                .flatten(),
        };

        let start_usn = match checkpoint {
            Some(cp) if cp.journal_id == reader.journal_id() => cp.last_usn,
            _ => {
                persist_checkpoint(index, &vol_key, reader.journal_id(), current_next_usn);
                current_next_usn
            }
        };

        tracing::info!(
            volume = %vol_key,
            journal_id = reader.journal_id(),
            start_usn,
            "Attached NTFS USN Change Journal reader"
        );
        self.volumes.insert(
            letter,
            VolumeUsnState {
                reader,
                last_usn: start_usn,
            },
        );
    }

    pub(crate) fn poll_all(
        &mut self,
        index: &Arc<Mutex<SearchIndex>>,
        watched_roots: &[PathBuf],
        excluded_dirs: &[PathBuf],
        cancel: &CancellationToken,
    ) -> PollOutcome {
        let mut resolved = Vec::new();
        let mut reconcile_roots = Vec::new();
        let mut detach_letters = Vec::new();
        let mut reset_letters = Vec::new();
        let mut checkpoint_updates: Vec<(String, u64, i64)> = Vec::new();

        for (&letter, state) in &mut self.volumes {
            if cancel.is_cancelled() {
                break;
            }
            let prev_usn = state.last_usn;
            match state
                .reader
                .read_changes_since(prev_usn, USN_POLL_BATCH_LIMIT)
            {
                Ok(batch) => {
                    for record in &batch.records {
                        let Some(action) = classify_usn_record(record) else {
                            continue;
                        };
                        if let Some(path) = state.reader.resolve_record_path(record) {
                            resolved.push(UsnResolvedChange { path, action });
                        }
                    }
                    state.last_usn = batch.next_usn;
                    if batch.next_usn != prev_usn {
                        checkpoint_updates.push((
                            format!("{letter}:"),
                            state.reader.journal_id(),
                            batch.next_usn,
                        ));
                    }
                }
                Err(UsnReadError::JournalDeletedOrWrapped) => {
                    tracing::warn!(
                        volume = %letter,
                        "NTFS USN journal cursor wrapped or deleted; resyncing checkpoint"
                    );
                    reset_letters.push(letter);
                }
                Err(err) => {
                    tracing::debug!(
                        volume = %letter,
                        error = %err,
                        "Detaching NTFS USN reader; falling back to notify watcher"
                    );
                    detach_letters.push(letter);
                }
            }
        }

        for (vol_key, journal_id, last_usn) in checkpoint_updates {
            persist_checkpoint(index, &vol_key, journal_id, last_usn);
        }

        for letter in detach_letters {
            self.volumes.remove(&letter);
        }

        if !reset_letters.is_empty() {
            let mut seen_roots = HashSet::new();
            for letter in reset_letters {
                self.volumes.remove(&letter);
                let vol_key = format!("{letter}:");
                delete_checkpoint(index, &vol_key);

                if let Some(sample_root) = watched_roots
                    .iter()
                    .find(|root| extract_volume_letter(root) == Some(letter))
                {
                    self.try_attach_volume(letter, sample_root, index);
                    for root in watched_roots {
                        if extract_volume_letter(root) == Some(letter)
                            && seen_roots.insert(root.clone())
                        {
                            reconcile_roots.push(root.clone());
                        }
                    }
                }
            }
        }

        let path_actions = plan_usn_actions(&resolved, watched_roots, excluded_dirs);
        PollOutcome {
            path_actions,
            reconcile_roots,
        }
    }
}

fn persist_checkpoint(
    index: &Arc<Mutex<SearchIndex>>,
    vol_key: &str,
    journal_id: u64,
    last_usn: i64,
) {
    let result = match index.lock() {
        Ok(guard) => guard.set_usn_checkpoint(vol_key, journal_id, last_usn),
        Err(poisoned) => poisoned
            .into_inner()
            .set_usn_checkpoint(vol_key, journal_id, last_usn),
    };
    if let Err(err) = result {
        tracing::debug!(volume = %vol_key, error = %err, "Failed to persist USN checkpoint");
    }
}

fn delete_checkpoint(index: &Arc<Mutex<SearchIndex>>, vol_key: &str) {
    let result = match index.lock() {
        Ok(guard) => guard.delete_usn_checkpoint(vol_key),
        Err(poisoned) => poisoned.into_inner().delete_usn_checkpoint(vol_key),
    };
    if let Err(err) = result {
        tracing::debug!(volume = %vol_key, error = %err, "Failed to clear USN checkpoint");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn record_with_reason(reason: u32) -> UsnRecord {
        UsnRecord {
            file_reference_number: 1,
            parent_file_reference_number: 2,
            usn: 100,
            timestamp_filetime: 0,
            reason,
            file_attributes: 0,
            file_name: "sample.txt".to_string(),
        }
    }

    #[test]
    fn classify_usn_record_prioritizes_delete_then_create_rename_then_modify() {
        const CREATE: u32 = 0x0000_0100;
        const DELETE: u32 = 0x0000_0200;
        const DATA_EXTEND: u32 = 0x0000_0002;
        const RENAME_OLD: u32 = 0x0000_1000;
        const RENAME_NEW: u32 = 0x0000_2000;
        const CLOSE: u32 = 0x8000_0000;

        assert_eq!(
            classify_usn_record(&record_with_reason(CREATE | CLOSE)),
            Some(UsnChangeKind::CreateOrRename)
        );
        assert_eq!(
            classify_usn_record(&record_with_reason(CREATE | DELETE | CLOSE)),
            Some(UsnChangeKind::Delete)
        );
        assert_eq!(
            classify_usn_record(&record_with_reason(RENAME_OLD)),
            Some(UsnChangeKind::Delete)
        );
        assert_eq!(
            classify_usn_record(&record_with_reason(RENAME_NEW | CLOSE)),
            Some(UsnChangeKind::CreateOrRename)
        );
        assert_eq!(
            classify_usn_record(&record_with_reason(DATA_EXTEND | CLOSE)),
            Some(UsnChangeKind::ModifyOnly)
        );
        assert_eq!(classify_usn_record(&record_with_reason(CLOSE)), None);
    }

    #[test]
    fn plan_usn_actions_filters_by_watched_root_and_exclusions_and_coalesces() {
        let watched = vec![PathBuf::from(r"D:\Workspace\App")];
        let excluded = vec![PathBuf::from("node_modules")];

        let changes = vec![
            // Outside watched root (prefix trap App vs App2 must NOT match).
            UsnResolvedChange {
                path: PathBuf::from(r"D:\Workspace\App2\outside.txt"),
                action: UsnChangeKind::CreateOrRename,
            },
            // Excluded directory inside watched root.
            UsnResolvedChange {
                path: PathBuf::from(r"D:\Workspace\App\node_modules\pkg\index.js"),
                action: UsnChangeKind::CreateOrRename,
            },
            // Coalescing: ModifyOnly followed by CreateOrRename escalates.
            UsnResolvedChange {
                path: PathBuf::from(r"D:\Workspace\App\src\lib.rs"),
                action: UsnChangeKind::ModifyOnly,
            },
            UsnResolvedChange {
                path: PathBuf::from(r"D:\Workspace\App\src\lib.rs"),
                action: UsnChangeKind::CreateOrRename,
            },
            // ModifyOnly alone stays ModifyOnly.
            UsnResolvedChange {
                path: PathBuf::from(r"D:\Workspace\App\README.md"),
                action: UsnChangeKind::ModifyOnly,
            },
        ];

        let planned = plan_usn_actions(&changes, &watched, &excluded);
        assert_eq!(planned.len(), 2);

        let by_path: HashMap<PathBuf, PathAction> = planned.into_iter().collect();
        assert_eq!(
            by_path.get(Path::new(r"D:\Workspace\App\src\lib.rs")),
            Some(&PathAction::CreateOrRename)
        );
        assert_eq!(
            by_path.get(Path::new(r"D:\Workspace\App\README.md")),
            Some(&PathAction::ModifyOnly)
        );
    }

    #[test]
    fn incremental_indexer_reports_valid_backend_mode_on_temp_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let index = Arc::new(Mutex::new(SearchIndex::open_in_memory().unwrap()));
        let indexer = crate::IncrementalIndexer::start(Arc::clone(&index), Vec::new()).unwrap();
        assert_eq!(indexer.backend_mode(), IndexBackendMode::StandardWatcher);

        indexer.watch_root(dir.path().to_path_buf()).unwrap();
        let mode = indexer.backend_mode();
        assert!(matches!(
            mode,
            IndexBackendMode::StandardWatcher | IndexBackendMode::NtfsUsnJournal
        ));

        std::fs::write(dir.path().join("live_probe.txt"), "ok").unwrap();
        indexer.shutdown();
    }

    #[test]
    fn usn_volume_pool_reports_inactive_by_default() {
        let pool = UsnVolumePool::default();
        assert!(!pool.has_active_volumes());
        assert!(!pool.is_volume_active(Path::new(r"C:\Users")));
        assert!(!pool.is_volume_active(Path::new(r"\\server\share")));
    }
}
