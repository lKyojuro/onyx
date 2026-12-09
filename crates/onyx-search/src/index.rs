use crate::types::{
    CompiledQuery, IndexStats, SearchQuery, SearchResult, SearchSource, canonical_db_path,
    current_unix_secs, file_entry_from_metadata, is_safe_traversable_dir, normalize_db_path_key,
    normalize_extension, path_starts_with_dir, score_filename, sort_search_results,
};
use onyx_core::{
    FileAttributes, FileEntry, FileKind, OnyxError, OnyxResult, infer_type_label,
    to_extended_length_path,
};
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use std::collections::VecDeque;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const INDEX_BATCH_SIZE: usize = 512;
const CANCEL_CHECK_INTERVAL: usize = 64;

/// Persisted NTFS USN Change Journal checkpoint for a volume (e.g. `"C:"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsnCheckpoint {
    pub volume: String,
    pub journal_id: u64,
    pub last_usn: i64,
    pub updated_at: i64,
}

/// Phase B SQLite WAL + FTS5 persistent search index.
pub struct SearchIndex {
    conn: Mutex<Connection>,
    /// Interior mutability so the index can be shared as a plain `Arc<SearchIndex>`:
    /// holds no lock across disk walks, only for the duration of a single statement.
    excluded_dirs: Mutex<Vec<PathBuf>>,
}

impl fmt::Debug for SearchIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchIndex")
            .field("excluded_dirs", &self.excluded_dirs())
            .finish_non_exhaustive()
    }
}

impl SearchIndex {
    /// Opens or creates an on-disk SQLite search index at `db_path` using WAL mode.
    /// If the existing database is corrupt or fails schema/integrity checks, it is
    /// quarantined (renamed with a `.corrupt-<timestamp>` suffix) and recreated cleanly.
    pub fn open(db_path: &Path) -> OnyxResult<Self> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        match open_and_initialize_file(db_path) {
            Ok(conn) => Ok(Self {
                conn: Mutex::new(conn),
                excluded_dirs: Mutex::new(Vec::new()),
            }),
            Err(initial_err) => {
                tracing::warn!(
                    path = %db_path.display(),
                    error = %initial_err,
                    "SearchIndex SQLite DB failed integrity check or open; recovering by recreating"
                );
                quarantine_corrupt_db(db_path);
                let conn = open_and_initialize_file(db_path)?;
                Ok(Self {
                    conn: Mutex::new(conn),
                    excluded_dirs: Mutex::new(Vec::new()),
                })
            }
        }
    }

    /// Opens an isolated in-memory SQLite search index (ideal for tests and ephemeral caches).
    pub fn open_in_memory() -> OnyxResult<Self> {
        let mut conn = Connection::open_in_memory().map_err(db_err)?;
        configure_connection(&conn, false)?;
        init_schema(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            excluded_dirs: Mutex::new(Vec::new()),
        })
    }

    /// Returns the currently configured excluded directories.
    #[must_use]
    pub fn excluded_dirs(&self) -> Vec<PathBuf> {
        self.excluded_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the list of excluded directories.
    pub fn set_excluded_dirs(&self, dirs: Vec<PathBuf>) {
        *self
            .excluded_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = dirs;
    }

    /// Appends a single excluded directory path or folder name.
    pub fn add_excluded_dir(&self, dir: PathBuf) {
        self.excluded_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(dir);
    }

    /// Builder-style configuration for excluded directories.
    #[must_use]
    pub fn with_excluded_dirs(self, dirs: Vec<PathBuf>) -> Self {
        self.set_excluded_dirs(dirs);
        self
    }

    /// Recursively indexes all files and directories under `root` using batched transactions.
    ///
    /// Skips configured excluded directories as well as symlink and reparse-point loops.
    pub fn index_directory(&self, root: &Path, cancel: &CancellationToken) -> OnyxResult<usize> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let root_ext = to_extended_length_path(root);
        let root_meta = match std::fs::symlink_metadata(&root_ext) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(OnyxError::NotFound {
                    path: root.to_path_buf(),
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(OnyxError::PermissionDenied {
                    path: root.to_path_buf(),
                });
            }
            Err(err) => return Err(OnyxError::Io(err)),
        };

        if !root_meta.is_dir() {
            return Err(OnyxError::InvalidPath {
                message: format!("index root is not a directory: {}", root.display()),
            });
        }

        let mut queue = VecDeque::new();
        queue.push_back(root.to_path_buf());

        let mut pending = Vec::with_capacity(INDEX_BATCH_SIZE);
        let mut total_indexed = 0usize;
        let mut scanned = 0usize;

        while let Some(dir) = queue.pop_front() {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            if self.is_excluded(&dir) {
                continue;
            }

            let dir_ext = to_extended_length_path(&dir);
            let read_dir = match std::fs::read_dir(&dir_ext) {
                Ok(rd) => rd,
                Err(err) => {
                    tracing::debug!(path = %dir.display(), error = %err, "skipping unreadable dir during indexing");
                    continue;
                }
            };

            for entry_res in read_dir {
                scanned += 1;
                if scanned.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }

                let Ok(dir_entry) = entry_res else {
                    continue;
                };

                let entry_path = dir.join(dir_entry.file_name());
                if self.is_excluded(&entry_path) {
                    continue;
                }

                let entry_ext = to_extended_length_path(&entry_path);
                let Ok(meta) = std::fs::symlink_metadata(&entry_ext) else {
                    continue;
                };

                let file_entry = file_entry_from_metadata(&entry_path, &meta);
                if is_safe_traversable_dir(&meta) {
                    queue.push_back(entry_path);
                }

                pending.push(file_entry);
                if pending.len() >= INDEX_BATCH_SIZE {
                    let count = self.upsert_batch(&pending)?;
                    total_indexed += count;
                    pending.clear();
                }
            }
        }

        if !pending.is_empty() {
            let count = self.upsert_batch(&pending)?;
            total_indexed += count;
        }

        self.set_last_indexed_now()?;
        Ok(total_indexed)
    }

    /// Inserts or updates a single [`FileEntry`] in the index and FTS5 table.
    pub fn upsert_entry(&self, entry: &FileEntry) -> OnyxResult<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        upsert_entry_in_tx(&tx, entry)?;
        set_meta_in_tx(&tx, "last_indexed_at", &current_unix_secs().to_string())?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Reads filesystem metadata for `path` and inserts or updates it in the index.
    ///
    /// - If `path` matches [`Self::excluded_dirs`], ensures it is removed and returns `Ok(())`.
    /// - If `path` no longer exists on disk, removes it (and any descendants) and returns `Ok(())`.
    /// - If `path` is a directory, upserts the directory entry and recursively indexes its
    ///   non-excluded descendants.
    pub fn upsert_path(&self, path: &Path) -> OnyxResult<()> {
        self.upsert_path_with_cancel(path, &CancellationToken::new())
    }

    /// Cancellable variant of [`Self::upsert_path`] that aborts promptly when `cancel` is triggered.
    pub fn upsert_path_with_cancel(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> OnyxResult<()> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        if self.is_excluded(path) {
            return self.remove_path(path);
        }

        let ext_path = to_extended_length_path(path);
        let meta = match std::fs::symlink_metadata(&ext_path) {
            Ok(m) => m,
            Err(err) if is_definitely_missing_io_error(&err) => {
                return self.remove_path(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(OnyxError::PermissionDenied {
                    path: path.to_path_buf(),
                });
            }
            Err(err) => return Err(OnyxError::Io(err)),
        };

        let root_entry = file_entry_from_metadata(path, &meta);
        if !is_safe_traversable_dir(&meta) {
            return self.upsert_entry(&root_entry);
        }

        let mut pending = Vec::with_capacity(INDEX_BATCH_SIZE);
        pending.push(root_entry);

        let mut queue = VecDeque::new();
        queue.push_back(path.to_path_buf());

        while let Some(dir) = queue.pop_front() {
            if cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            if self.is_excluded(&dir) {
                continue;
            }
            let dir_ext = to_extended_length_path(&dir);
            let Ok(read_dir) = std::fs::read_dir(&dir_ext) else {
                continue;
            };

            for entry_res in read_dir {
                if cancel.is_cancelled() {
                    return Err(OnyxError::Cancelled);
                }
                let Ok(dir_entry) = entry_res else {
                    continue;
                };
                let child_path = dir.join(dir_entry.file_name());
                if self.is_excluded(&child_path) {
                    continue;
                }
                let child_ext = to_extended_length_path(&child_path);
                let Ok(child_meta) = std::fs::symlink_metadata(&child_ext) else {
                    continue;
                };
                let child_entry = file_entry_from_metadata(&child_path, &child_meta);
                if is_safe_traversable_dir(&child_meta) {
                    queue.push_back(child_path);
                }
                pending.push(child_entry);
                if pending.len() >= INDEX_BATCH_SIZE {
                    if cancel.is_cancelled() {
                        return Err(OnyxError::Cancelled);
                    }
                    self.upsert_batch(&pending)?;
                    pending.clear();
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }
        if !pending.is_empty() {
            self.upsert_batch(&pending)?;
        }
        self.set_last_indexed_now()?;
        Ok(())
    }

    /// Removes `path` and any indexed descendants under `path` from the index.
    pub fn remove_path(&self, path: &Path) -> OnyxResult<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(db_err)?;

        let exact_key = normalize_db_path_key(path);
        if !exact_key.is_empty() {
            tx.execute(
                "DELETE FROM indexed_files WHERE path_key = ?1",
                params![exact_key],
            )
            .map_err(db_err)?;
            if let Some((lower, upper)) = dir_descendant_bounds(path) {
                tx.execute(
                    "DELETE FROM indexed_files WHERE path_key > ?1 AND path_key < ?2",
                    params![lower, upper],
                )
                .map_err(db_err)?;
            }
        }
        set_meta_in_tx(&tx, "last_indexed_at", &current_unix_secs().to_string())?;

        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Removes stale or newly excluded indexed entries under `root` and indexes any current
    /// non-excluded entries on disk.
    ///
    /// Returns the number of pruned entries.
    pub fn reconcile_directory(&self, root: &Path) -> OnyxResult<usize> {
        self.reconcile_directory_with_cancel(root, &CancellationToken::new())
    }

    /// Cancellable variant of [`Self::reconcile_directory`] that respects `cancel` and
    /// [`Self::excluded_dirs`].
    ///
    /// Prunes entries under `root` that no longer exist on disk or now match `excluded_dirs`,
    /// and upserts any current non-excluded entries on disk. Returns the number of pruned entries.
    pub fn reconcile_directory_with_cancel(
        &self,
        root: &Path,
        cancel: &CancellationToken,
    ) -> OnyxResult<usize> {
        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        let exact_key = normalize_db_path_key(root);
        let bounds = dir_descendant_bounds(root);

        let entries: Vec<(String, String)> = if exact_key.is_empty() {
            Vec::new()
        } else {
            let conn = self.lock_conn()?;
            let mut collected = Vec::new();
            let mut collect_rows = |sql: &str, p: &[&str]| -> OnyxResult<()> {
                let mut stmt = conn.prepare(sql).map_err(db_err)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(p.iter().copied()), |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(db_err)?;
                for row in rows {
                    collected.push(row.map_err(db_err)?);
                }
                Ok(())
            };
            if let Some((ref lower, ref upper)) = bounds {
                collect_rows(
                    "SELECT path_key, path FROM indexed_files WHERE path_key = ?1
                     UNION ALL
                     SELECT path_key, path FROM indexed_files WHERE path_key > ?2 AND path_key < ?3",
                    &[&exact_key, lower, upper],
                )?;
            } else {
                collect_rows(
                    "SELECT path_key, path FROM indexed_files WHERE path_key = ?1",
                    &[&exact_key],
                )?;
            }
            collected
        };

        let mut stale_keys = Vec::new();
        for (idx, (key, p)) in entries.into_iter().enumerate() {
            if idx.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.is_cancelled() {
                return Err(OnyxError::Cancelled);
            }
            let path_obj = Path::new(&p);
            if self.is_excluded(path_obj) {
                stale_keys.push(key);
                continue;
            }
            let ext_path = to_extended_length_path(path_obj);
            if let Err(err) = std::fs::symlink_metadata(&ext_path) {
                if is_definitely_missing_io_error(&err) {
                    stale_keys.push(key);
                } else {
                    tracing::debug!(
                        path = %path_obj.display(),
                        error = %err,
                        "preserving indexed entry across transient/permission metadata error"
                    );
                }
            }
        }

        let pruned_count = stale_keys.len();
        if !stale_keys.is_empty() {
            let mut conn = self.lock_conn()?;
            let tx = conn.transaction().map_err(db_err)?;
            {
                let mut del_stmt = tx
                    .prepare("DELETE FROM indexed_files WHERE path_key = ?1")
                    .map_err(db_err)?;
                for key in &stale_keys {
                    del_stmt.execute(params![key]).map_err(db_err)?;
                }
            }
            set_meta_in_tx(&tx, "last_indexed_at", &current_unix_secs().to_string())?;
            tx.commit().map_err(db_err)?;
        }

        if cancel.is_cancelled() {
            return Err(OnyxError::Cancelled);
        }

        // If `root` still exists on disk and is not excluded, walk and upsert current files.
        let root_ext = to_extended_length_path(root);
        if !self.is_excluded(root)
            && let Ok(meta) = std::fs::symlink_metadata(&root_ext)
            && meta.is_dir()
        {
            let _ = self.index_directory(root, cancel)?;
        }

        Ok(pruned_count)
    }

    /// Queries the SQLite FTS5 index with safe query escaping and SQL metadata filters.
    pub fn query(&self, root: Option<&Path>, query: &SearchQuery) -> OnyxResult<Vec<SearchResult>> {
        if query.max_results == 0 {
            return Ok(Vec::new());
        }

        let compiled = CompiledQuery::from_query(query);
        let fts_expr = build_safe_fts5_query(&query.text);

        let mut sql = String::new();
        let mut values: Vec<Value> = Vec::new();

        if let Some(ref expr) = fts_expr {
            sql.push_str(
                "SELECT f.path, f.name, f.extension, f.size, f.modified, f.is_dir, f.is_hidden \
                 FROM indexed_files f \
                 JOIN files_fts ON files_fts.rowid = f.rowid \
                 WHERE files_fts MATCH ?",
            );
            values.push(Value::Text(expr.clone()));
        } else {
            sql.push_str(
                "SELECT f.path, f.name, f.extension, f.size, f.modified, f.is_dir, f.is_hidden \
                 FROM indexed_files f \
                 WHERE 1=1",
            );
            // If user entered punctuation-only tokens (no FTS5 word tokens), narrow in SQL with LIKE.
            for tok in &compiled.tokens {
                sql.push_str(" AND LOWER(f.name) LIKE LOWER(?) ESCAPE '!'");
                values.push(Value::Text(format!("%{}%", escape_like(tok))));
            }
        }

        if let Some(root_path) = root {
            let Some((lower, upper)) = dir_descendant_bounds(root_path) else {
                return Ok(Vec::new());
            };
            sql.push_str(" AND f.path_key > ? AND f.path_key < ?");
            values.push(Value::Text(lower));
            values.push(Value::Text(upper));
        }

        if !compiled.include_hidden {
            sql.push_str(" AND f.is_hidden = 0 AND f.name NOT LIKE '.%'");
        }

        if !compiled.extensions.is_empty() {
            sql.push_str(" AND LOWER(COALESCE(f.extension, '')) IN (");
            for (idx, ext) in compiled.extensions.iter().enumerate() {
                if idx > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
                values.push(Value::Text(ext.clone()));
            }
            sql.push(')');
        }

        if let Some(min_size) = compiled.min_size {
            let min_i64 = i64::try_from(min_size).unwrap_or(i64::MAX);
            sql.push_str(" AND f.size >= ?");
            values.push(Value::Integer(min_i64));
        }

        if let Some(max_size) = compiled.max_size {
            let max_i64 = i64::try_from(max_size).unwrap_or(i64::MAX);
            sql.push_str(" AND f.size <= ?");
            values.push(Value::Integer(max_i64));
        }

        if let Some(after) = compiled.modified_after {
            sql.push_str(" AND f.modified IS NOT NULL AND f.modified >= ?");
            values.push(Value::Integer(after));
        }

        if let Some(before) = compiled.modified_before {
            sql.push_str(" AND f.modified IS NOT NULL AND f.modified <= ?");
            values.push(Value::Integer(before));
        }

        // Over-fetch slightly so multi-token substring verification and re-ranking produce optimal top-N.
        let sql_limit = compiled.max_results.saturating_mul(4).clamp(200, 10_000);
        sql.push_str(" LIMIT ?");
        values.push(Value::Integer(i64::try_from(sql_limit).unwrap_or(10_000)));

        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                let path_str: String = row.get(0)?;
                let name: String = row.get(1)?;
                let extension: Option<String> = row.get(2)?;
                let size_i64: i64 = row.get(3)?;
                let modified: Option<i64> = row.get(4)?;
                let is_dir_int: i64 = row.get(5)?;
                let is_hidden_int: i64 = row.get(6)?;
                Ok((
                    path_str,
                    name,
                    extension,
                    size_i64,
                    modified,
                    is_dir_int != 0,
                    is_hidden_int != 0,
                ))
            })
            .map_err(db_err)?;

        let mut results = Vec::new();
        for row_res in rows {
            let (path_str, name, extension, size_i64, modified, is_dir, is_hidden) =
                row_res.map_err(db_err)?;

            let path = PathBuf::from(path_str);
            if self.is_excluded(&path) {
                continue;
            }
            let hidden = is_hidden || name.starts_with('.');
            if !compiled.include_hidden && hidden {
                continue;
            }

            let Some(score) = score_filename(&name, &compiled.full_lower, &compiled.tokens) else {
                continue;
            };

            let kind = if is_dir {
                FileKind::Directory
            } else {
                FileKind::File
            };
            let size = u64::try_from(size_i64).unwrap_or(0);
            let type_label = infer_type_label(kind, extension.as_deref());

            let entry = FileEntry {
                path,
                name,
                extension,
                kind,
                size,
                modified,
                created: None,
                attributes: FileAttributes {
                    hidden,
                    ..FileAttributes::default()
                },
                is_symlink: false,
                symlink_target: None,
                type_label,
            };

            results.push(SearchResult {
                entry,
                score,
                source: SearchSource::SqliteIndex,
            });
        }

        sort_search_results(&mut results);
        results.truncate(compiled.max_results);
        Ok(results)
    }

    /// Returns whether the index contains at least one entry at or under `root`.
    pub fn has_entries_under(&self, root: &Path) -> OnyxResult<bool> {
        let exact_key = normalize_db_path_key(root);
        if exact_key.is_empty() {
            return Ok(false);
        }
        let bounds = dir_descendant_bounds(root);

        let conn = self.lock_conn()?;
        let found: Option<i64> = if let Some((lower, upper)) = bounds {
            conn.query_row(
                "SELECT 1 FROM indexed_files WHERE path_key = ?1 OR (path_key > ?2 AND path_key < ?3) LIMIT 1",
                params![exact_key, lower, upper],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?
        } else {
            conn.query_row(
                "SELECT 1 FROM indexed_files WHERE path_key = ?1 LIMIT 1",
                params![exact_key],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?
        };
        Ok(found.is_some())
    }

    /// Returns summary statistics about the search index.
    pub fn stats(&self) -> OnyxResult<IndexStats> {
        let conn = self.lock_conn()?;
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM indexed_files", [], |row| row.get(0))
            .map_err(db_err)?;
        let last_indexed_str: Option<String> = conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'last_indexed_at'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;

        let last_indexed_at = last_indexed_str.and_then(|s| s.parse::<i64>().ok());

        Ok(IndexStats {
            total_entries: usize::try_from(total).unwrap_or(0),
            last_indexed_at,
        })
    }

    /// Returns whether `path` is inside or matches any configured excluded directory.
    #[must_use]
    pub fn is_excluded(&self, path: &Path) -> bool {
        let excluded_dirs = self.excluded_dirs();
        if excluded_dirs.is_empty() {
            return false;
        }
        let candidate = canonical_db_path(path);

        for excluded in &excluded_dirs {
            if excluded.is_absolute() {
                let excluded_str = canonical_db_path(excluded);
                if path_starts_with_dir(&candidate, &excluded_str) {
                    return true;
                }
            } else {
                let excluded_name = excluded.to_string_lossy();
                for comp in path.components() {
                    if let Component::Normal(os_str) = comp {
                        let comp_str = os_str.to_string_lossy();
                        #[cfg(windows)]
                        let matches = comp_str.eq_ignore_ascii_case(&excluded_name);
                        #[cfg(not(windows))]
                        let matches = comp_str == excluded_name.as_ref();
                        if matches {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn upsert_batch(&self, entries: &[FileEntry]) -> OnyxResult<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        for entry in entries {
            upsert_entry_in_tx(&tx, entry)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(entries.len())
    }

    fn set_last_indexed_now(&self) -> OnyxResult<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        set_meta_in_tx(&tx, "last_indexed_at", &current_unix_secs().to_string())?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    fn lock_conn(&self) -> OnyxResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| OnyxError::Database {
            message: "search index database lock poisoned".to_string(),
        })
    }

    /// Reads the persisted NTFS USN journal checkpoint for `volume` (e.g. `"C:"` or `"C:\\"`).
    pub fn get_usn_checkpoint(&self, volume: &str) -> OnyxResult<Option<UsnCheckpoint>> {
        let key = normalize_usn_volume_key(volume);
        if key.is_empty() {
            return Ok(None);
        }
        let conn = self.lock_conn()?;
        let row: Option<(String, String, i64, i64)> = conn
            .query_row(
                "SELECT volume, journal_id, last_usn, updated_at FROM usn_checkpoints WHERE volume = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(db_err)?;

        let Some((vol, journal_str, last_usn, updated_at)) = row else {
            return Ok(None);
        };
        let journal_id = journal_str
            .parse::<u64>()
            .map_err(|err| OnyxError::Database {
                message: format!("invalid stored usn journal_id '{journal_str}': {err}"),
            })?;
        Ok(Some(UsnCheckpoint {
            volume: vol,
            journal_id,
            last_usn,
            updated_at,
        }))
    }

    /// Inserts or updates the NTFS USN journal checkpoint for `volume`.
    pub fn set_usn_checkpoint(
        &self,
        volume: &str,
        journal_id: u64,
        last_usn: i64,
    ) -> OnyxResult<()> {
        let key = normalize_usn_volume_key(volume);
        if key.is_empty() {
            return Err(OnyxError::InvalidPath {
                message: format!("invalid USN checkpoint volume identifier '{volume}'"),
            });
        }
        let conn = self.lock_conn()?;
        let now = current_unix_secs();
        conn.execute(
            "INSERT INTO usn_checkpoints (volume, journal_id, last_usn, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(volume) DO UPDATE SET
                 journal_id = excluded.journal_id,
                 last_usn = excluded.last_usn,
                 updated_at = excluded.updated_at",
            params![key, journal_id.to_string(), last_usn, now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Removes any persisted NTFS USN journal checkpoint for `volume`.
    pub fn delete_usn_checkpoint(&self, volume: &str) -> OnyxResult<()> {
        let key = normalize_usn_volume_key(volume);
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM usn_checkpoints WHERE volume = ?1",
            params![key],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Releases freeable SQLite cache memory held by the search index.
    pub fn shrink_memory(&self) {
        if let Ok(conn) = self.lock_conn() {
            let _ = conn.execute_batch("PRAGMA shrink_memory;");
        }
    }

    #[cfg(test)]
    pub(crate) fn total_db_changes(&self) -> OnyxResult<u64> {
        let conn = self.lock_conn()?;
        Ok(conn.total_changes())
    }
}

/// Returns `true` only when `err` definitively indicates the path does not exist on disk
/// (`NotFound` or `NotADirectory`), never for transient drive or permission errors.
#[must_use]
pub(crate) fn is_definitely_missing_io_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Upper bound for the FTS5 search index SQLite page cache, in KiB
/// (negative `cache_size` semantics). Caps idle RAM while staying fast for FTS5 queries.
const MAX_PAGE_CACHE_KIB: i64 = -2048;

fn open_and_initialize_file(db_path: &Path) -> OnyxResult<Connection> {
    let mut conn = Connection::open(db_path).map_err(db_err)?;
    configure_connection(&conn, true)?;
    let check: String = conn
        .query_row("PRAGMA quick_check;", [], |row| row.get(0))
        .map_err(db_err)?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(OnyxError::Database {
            message: format!("SQLite quick_check failed: {check}"),
        });
    }
    init_schema(&mut conn)?;
    Ok(conn)
}

fn quarantine_corrupt_db(path: &Path) {
    let ts = current_unix_secs();
    let suffix_tag = format!(".corrupt-{ts}");
    for ext in ["", "-wal", "-shm"] {
        let candidate = append_suffix(path, ext);
        if candidate.exists() {
            let corrupt_backup = append_suffix(&candidate, &suffix_tag);
            let _ = std::fs::remove_file(&corrupt_backup);
            if std::fs::rename(&candidate, &corrupt_backup).is_err() {
                let _ = std::fs::remove_file(&candidate);
            }
        }
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn configure_connection(conn: &Connection, enable_wal: bool) -> OnyxResult<()> {
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(db_err)?;
    if enable_wal {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(db_err)?;
    }
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(db_err)?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(db_err)?;
    conn.pragma_update(None, "busy_timeout", 5000)
        .map_err(db_err)?;
    conn.pragma_update(None, "cache_size", MAX_PAGE_CACHE_KIB)
        .map_err(db_err)?;
    Ok(())
}

fn init_schema(conn: &mut Connection) -> OnyxResult<()> {
    let cols = read_indexed_files_columns(conn)?;
    if cols.is_empty() {
        create_fresh_schema(conn)?;
        return Ok(());
    }

    let has_path_key = cols.iter().any(|(name, _)| name == "path_key");
    let path_key_is_pk = cols.iter().any(|(name, pk)| name == "path_key" && *pk > 0);
    let has_parent_key = cols.iter().any(|(name, _)| name == "parent_key");
    let has_is_hidden = cols.iter().any(|(name, _)| name == "is_hidden");

    if !has_path_key || !path_key_is_pk || !has_parent_key || !has_is_hidden {
        migrate_indexed_files_schema(conn, has_is_hidden)?;
    } else {
        ensure_indexes_and_aux_tables(conn)?;
    }

    Ok(())
}

fn read_indexed_files_columns(conn: &Connection) -> OnyxResult<Vec<(String, i64)>> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(indexed_files)")
        .map_err(db_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(1)?, row.get::<_, i64>(5)?))
        })
        .map_err(db_err)?;
    let mut cols = Vec::new();
    for row in rows {
        cols.push(row.map_err(db_err)?);
    }
    Ok(cols)
}

const CREATE_INDEXES_AND_AUX_SQL: &str = "
    CREATE UNIQUE INDEX IF NOT EXISTS idx_indexed_files_path_key ON indexed_files(path_key);
    CREATE INDEX IF NOT EXISTS idx_indexed_files_parent_key ON indexed_files(parent_key);
    CREATE INDEX IF NOT EXISTS idx_indexed_files_parent ON indexed_files(parent_dir);
    CREATE INDEX IF NOT EXISTS idx_indexed_files_ext ON indexed_files(extension);

    CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
        name,
        path,
        content='indexed_files',
        content_rowid='rowid',
        tokenize='unicode61'
    );

    CREATE TRIGGER IF NOT EXISTS indexed_files_ai AFTER INSERT ON indexed_files BEGIN
        INSERT INTO files_fts(rowid, name, path) VALUES (new.rowid, new.name, new.path);
    END;

    CREATE TRIGGER IF NOT EXISTS indexed_files_ad AFTER DELETE ON indexed_files BEGIN
        INSERT INTO files_fts(files_fts, rowid, name, path) VALUES ('delete', old.rowid, old.name, old.path);
    END;

    CREATE TRIGGER IF NOT EXISTS indexed_files_au AFTER UPDATE ON indexed_files BEGIN
        INSERT INTO files_fts(files_fts, rowid, name, path) VALUES ('delete', old.rowid, old.name, old.path);
        INSERT INTO files_fts(rowid, name, path) VALUES (new.rowid, new.name, new.path);
    END;

    CREATE TABLE IF NOT EXISTS index_meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS usn_checkpoints (
        volume TEXT PRIMARY KEY,
        journal_id TEXT NOT NULL,
        last_usn INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );";

fn create_fresh_schema(conn: &Connection) -> OnyxResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS indexed_files (
            path_key TEXT PRIMARY KEY,
            path TEXT NOT NULL,
            parent_key TEXT NOT NULL,
            parent_dir TEXT NOT NULL,
            name TEXT NOT NULL,
            extension TEXT,
            size INTEGER NOT NULL,
            modified INTEGER,
            is_dir INTEGER NOT NULL,
            is_hidden INTEGER NOT NULL DEFAULT 0
        );",
    )
    .map_err(db_err)?;
    conn.execute_batch(CREATE_INDEXES_AND_AUX_SQL)
        .map_err(db_err)
}

fn ensure_indexes_and_aux_tables(conn: &Connection) -> OnyxResult<()> {
    conn.execute_batch(CREATE_INDEXES_AND_AUX_SQL)
        .map_err(db_err)
}

fn migrate_indexed_files_schema(conn: &mut Connection, has_is_hidden: bool) -> OnyxResult<()> {
    let tx = conn.transaction().map_err(db_err)?;

    tx.execute_batch(
        "DROP TRIGGER IF EXISTS indexed_files_ai;
         DROP TRIGGER IF EXISTS indexed_files_ad;
         DROP TRIGGER IF EXISTS indexed_files_au;
         DROP TABLE IF EXISTS indexed_files_migrated;
         CREATE TABLE indexed_files_migrated (
             path_key TEXT PRIMARY KEY,
             path TEXT NOT NULL,
             parent_key TEXT NOT NULL,
             parent_dir TEXT NOT NULL,
             name TEXT NOT NULL,
             extension TEXT,
             size INTEGER NOT NULL,
             modified INTEGER,
             is_dir INTEGER NOT NULL,
             is_hidden INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(db_err)?;

    let select_sql = if has_is_hidden {
        "SELECT path, parent_dir, name, extension, size, modified, is_dir, COALESCE(is_hidden, 0) \
         FROM indexed_files \
         ORDER BY COALESCE(modified, 0) ASC, rowid ASC"
    } else {
        "SELECT path, parent_dir, name, extension, size, modified, is_dir, 0 AS is_hidden \
         FROM indexed_files \
         ORDER BY COALESCE(modified, 0) ASC, rowid ASC"
    };

    {
        let mut sel_stmt = tx.prepare(select_sql).map_err(db_err)?;
        let mut ins_stmt = tx
            .prepare(
                "INSERT INTO indexed_files_migrated (
                     path_key, path, parent_key, parent_dir, name, extension, size, modified, is_dir, is_hidden
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(path_key) DO UPDATE SET
                     path = excluded.path,
                     parent_key = excluded.parent_key,
                     parent_dir = excluded.parent_dir,
                     name = excluded.name,
                     extension = excluded.extension,
                     size = excluded.size,
                     modified = excluded.modified,
                     is_dir = excluded.is_dir,
                     is_hidden = excluded.is_hidden",
            )
            .map_err(db_err)?;

        let rows = sel_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                ))
            })
            .map_err(db_err)?;

        for row_res in rows {
            let (raw_path, raw_parent_dir, name, ext, size, modified, is_dir, raw_is_hidden) =
                row_res.map_err(db_err)?;
            let raw_path_obj = Path::new(&raw_path);
            let norm_path = canonical_db_path(raw_path_obj);
            let path_key = normalize_db_path_key(raw_path_obj);
            if path_key.is_empty() {
                continue;
            }
            let norm_parent = Path::new(&norm_path)
                .parent()
                .map(canonical_db_path)
                .unwrap_or_else(|| canonical_db_path(Path::new(&raw_parent_dir)));
            let parent_key = normalize_db_path_key(Path::new(&norm_parent));
            let is_hidden = i64::from(raw_is_hidden != 0 || name.starts_with('.'));

            ins_stmt
                .execute(params![
                    path_key,
                    norm_path,
                    parent_key,
                    norm_parent,
                    name,
                    ext,
                    size,
                    modified,
                    is_dir,
                    is_hidden
                ])
                .map_err(db_err)?;
        }
    }

    tx.execute_batch(
        "DROP TABLE indexed_files;
         ALTER TABLE indexed_files_migrated RENAME TO indexed_files;
         DROP TABLE IF EXISTS files_fts;",
    )
    .map_err(db_err)?;
    tx.execute_batch(CREATE_INDEXES_AND_AUX_SQL)
        .map_err(db_err)?;
    tx.execute_batch("INSERT INTO files_fts(files_fts) VALUES('rebuild');")
        .map_err(db_err)?;

    tx.commit().map_err(db_err)?;
    Ok(())
}

fn upsert_entry_in_tx(tx: &rusqlite::Transaction<'_>, entry: &FileEntry) -> OnyxResult<()> {
    let path_str = canonical_db_path(&entry.path);
    let path_key = normalize_db_path_key(&entry.path);
    let parent_dir = entry
        .path
        .parent()
        .map(canonical_db_path)
        .unwrap_or_default();
    let parent_key = entry
        .path
        .parent()
        .map(normalize_db_path_key)
        .unwrap_or_default();
    let ext = entry
        .extension
        .as_deref()
        .map(normalize_extension)
        .filter(|e| !e.is_empty());
    let size = i64::try_from(entry.size).unwrap_or(i64::MAX);
    let is_dir = i64::from(entry.is_dir());
    let is_hidden = i64::from(entry.attributes.hidden);

    tx.execute(
        "INSERT INTO indexed_files (
             path_key, path, parent_key, parent_dir, name, extension, size, modified, is_dir, is_hidden
         )
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(path_key) DO UPDATE SET
             path = excluded.path,
             parent_key = excluded.parent_key,
             parent_dir = excluded.parent_dir,
             name = excluded.name,
             extension = excluded.extension,
             size = excluded.size,
             modified = excluded.modified,
             is_dir = excluded.is_dir,
             is_hidden = excluded.is_hidden
         WHERE excluded.path IS NOT path
            OR excluded.parent_dir IS NOT parent_dir
            OR excluded.name IS NOT name
            OR excluded.extension IS NOT extension
            OR excluded.size IS NOT size
            OR excluded.modified IS NOT modified
            OR excluded.is_dir IS NOT is_dir
            OR excluded.is_hidden IS NOT is_hidden",
        params![
            path_key,
            path_str,
            parent_key,
            parent_dir,
            entry.name,
            ext,
            size,
            entry.modified,
            is_dir,
            is_hidden
        ],
    )
    .map_err(db_err)?;

    Ok(())
}

fn set_meta_in_tx(tx: &rusqlite::Transaction<'_>, key: &str, value: &str) -> OnyxResult<()> {
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(db_err)?;
    Ok(())
}

/// Converts arbitrary user input into a safe FTS5 `MATCH` expression against the `name` column.
///
/// Extracts alphanumeric runs (matching SQLite's `unicode61` tokenizer), wraps each in double
/// quotes (preventing any FTS5 operator or special-character syntax errors), and appends `*`
/// for prefix matching. Returns `None` if no searchable alphanumeric tokens exist.
pub(crate) fn build_safe_fts5_query(raw: &str) -> Option<String> {
    let mut terms = Vec::new();
    let mut current = String::new();

    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }

    if terms.is_empty() {
        return None;
    }

    let clauses: Vec<String> = terms
        .into_iter()
        .map(|term| {
            let escaped = term.replace('"', "\"\"");
            format!("name : \"{escaped}\"*")
        })
        .collect();

    Some(clauses.join(" AND "))
}

/// Escapes SQL `LIKE` wildcards using `'!'` as the escape character (safe with Windows `\`).
fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out
}

/// Returns `(lower_exclusive, upper_exclusive)` bounds for all descendants strictly under
/// `root` using SQLite `BINARY` collation against `path_key` (`path_key > lower AND path_key < upper`).
fn dir_descendant_bounds(root: &Path) -> Option<(String, String)> {
    let key = normalize_db_path_key(root);
    if key.is_empty() {
        return None;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let lower = if key.ends_with(sep) {
        key
    } else {
        format!("{key}{sep}")
    };
    let upper = next_prefix_bound(&lower)?;
    Some((lower, upper))
}

fn next_prefix_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let next_u32 = match u32::from(last) {
            0xD7FF => 0xE000,
            n if n < u32::from(char::MAX) => n + 1,
            _ => continue,
        };
        if let Some(next_ch) = char::from_u32(next_u32) {
            let mut out: String = chars.into_iter().collect();
            out.push(next_ch);
            return Some(out);
        }
    }
    None
}

fn normalize_usn_volume_key(volume: &str) -> String {
    let trimmed = volume
        .trim()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/']);
    trimmed.to_ascii_uppercase()
}

fn db_err(err: rusqlite::Error) -> OnyxError {
    OnyxError::Database {
        message: err.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_page_cache_is_bounded() {
        let index = SearchIndex::open_in_memory().unwrap();
        let conn = index.conn.lock().unwrap();
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(cache_size, MAX_PAGE_CACHE_KIB);
    }

    #[test]
    fn usn_checkpoint_crud_roundtrips_u64_max_journal_id() {
        let index = SearchIndex::open_in_memory().unwrap();
        assert!(index.get_usn_checkpoint("c:").unwrap().is_none());

        index
            .set_usn_checkpoint(r"c:\", u64::MAX, 123_456_789)
            .unwrap();
        let cp = index.get_usn_checkpoint("C:").unwrap().unwrap();
        assert_eq!(cp.volume, "C:");
        assert_eq!(cp.journal_id, u64::MAX);
        assert_eq!(cp.last_usn, 123_456_789);
        assert!(cp.updated_at > 0);

        index.set_usn_checkpoint("C:", 42, 987_654).unwrap();
        let updated = index.get_usn_checkpoint("c:").unwrap().unwrap();
        assert_eq!(updated.journal_id, 42);
        assert_eq!(updated.last_usn, 987_654);

        index.delete_usn_checkpoint(r"\\?\c:").unwrap();
        assert!(index.get_usn_checkpoint("C:").unwrap().is_none());
    }

    #[test]
    fn case_only_rename_and_mixed_casing_deduplicate_without_duplicate_fts_hits() {
        let index = SearchIndex::open_in_memory().unwrap();
        let make_entry = |path: &str, name: &str, modified: i64| FileEntry {
            path: PathBuf::from(path),
            name: name.to_string(),
            extension: Some("txt".to_string()),
            kind: FileKind::File,
            size: 64,
            modified: Some(modified),
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "Text Document".to_string(),
        };

        index
            .upsert_entry(&make_entry(
                r"C:\Projects\Docs\readme.txt",
                "readme.txt",
                100,
            ))
            .unwrap();
        // Case-only rename + mixed drive/folder casing + forward slashes
        index
            .upsert_entry(&make_entry(
                r"c:/projects/DOCS/README.txt",
                "README.txt",
                200,
            ))
            .unwrap();

        assert_eq!(index.stats().unwrap().total_entries, 1);

        let fts_count: i64 = {
            let conn = index.conn.lock().unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM files_fts WHERE files_fts MATCH 'name : \"readme\"*'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(fts_count, 1);

        let hits = index
            .query(
                Some(Path::new(r"C:\projects\docs")),
                &SearchQuery {
                    text: "readme".to_string(),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name, "README.txt");
        assert_eq!(
            hits[0].entry.path,
            PathBuf::from(r"c:\projects\DOCS\README.txt")
        );
    }

    #[test]
    fn migration_deduplicates_legacy_case_collisions_and_rebuilds_fts() {
        let temp = tempfile::TempDir::new().unwrap();
        let db_path = temp.path().join("legacy.db");

        // Create a legacy v1 schema database with case-colliding paths.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE indexed_files (
                    path TEXT PRIMARY KEY,
                    parent_dir TEXT NOT NULL,
                    name TEXT NOT NULL,
                    extension TEXT,
                    size INTEGER NOT NULL,
                    modified INTEGER,
                    is_dir INTEGER NOT NULL
                );
                CREATE VIRTUAL TABLE files_fts USING fts5(
                    name,
                    path,
                    content='indexed_files',
                    content_rowid='rowid',
                    tokenize='unicode61'
                );
                CREATE TRIGGER indexed_files_ai AFTER INSERT ON indexed_files BEGIN
                    INSERT INTO files_fts(rowid, name, path) VALUES (new.rowid, new.name, new.path);
                END;
                INSERT INTO indexed_files (path, parent_dir, name, extension, size, modified, is_dir)
                VALUES
                    ('C:\\Work\\readme.txt', 'C:\\Work', 'readme.txt', 'txt', 10, 100, 0),
                    ('c:\\work\\README.TXT', 'c:\\work', 'README.TXT', 'txt', 20, 200, 0),
                    ('C:\\Work\\other.rs', 'C:\\Work', 'other.rs', 'rs', 30, 150, 0);",
            )
            .unwrap();
        }

        let index = SearchIndex::open(&db_path).unwrap();
        assert_eq!(index.stats().unwrap().total_entries, 2);

        let hits = index
            .query(
                Some(Path::new(r"C:\work")),
                &SearchQuery {
                    text: "readme".to_string(),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name, "README.TXT");

        // Re-opening an already-migrated database is idempotent and preserves entries.
        drop(index);
        let reopened = SearchIndex::open(&db_path).unwrap();
        assert_eq!(reopened.stats().unwrap().total_entries, 2);
    }

    #[test]
    fn include_hidden_filters_windows_hidden_entries_without_leading_dot() {
        let index = SearchIndex::open_in_memory().unwrap();
        let make_entry = |name: &str, hidden: bool| FileEntry {
            path: PathBuf::from(format!(r"C:\Folder\{name}")),
            name: name.to_string(),
            extension: Some("ini".to_string()),
            kind: FileKind::File,
            size: 128,
            modified: Some(1_700_000_000),
            created: None,
            attributes: FileAttributes {
                hidden,
                ..FileAttributes::default()
            },
            is_symlink: false,
            symlink_target: None,
            type_label: "Configuration Settings".to_string(),
        };

        index
            .upsert_entry(&make_entry("desktop.ini", true))
            .unwrap();
        index
            .upsert_entry(&make_entry("visible.ini", false))
            .unwrap();
        index
            .upsert_entry(&make_entry(".dotfile.ini", false))
            .unwrap();

        let without_hidden = index
            .query(
                Some(Path::new(r"C:\folder")),
                &SearchQuery {
                    text: String::new(),
                    include_hidden: false,
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(without_hidden.len(), 1);
        assert_eq!(without_hidden[0].entry.name, "visible.ini");

        let with_hidden = index
            .query(
                Some(Path::new(r"C:\folder")),
                &SearchQuery {
                    text: String::new(),
                    include_hidden: true,
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(with_hidden.len(), 3);
        let desktop_hit = with_hidden
            .iter()
            .find(|r| r.entry.name == "desktop.ini")
            .unwrap();
        assert!(desktop_hit.entry.attributes.hidden);
    }

    #[test]
    fn prefix_scoped_query_excludes_sibling_directories_with_shared_prefix() {
        let index = SearchIndex::open_in_memory().unwrap();
        let make_entry = |path: &str, name: &str| FileEntry {
            path: PathBuf::from(path),
            name: name.to_string(),
            extension: Some("txt".to_string()),
            kind: FileKind::File,
            size: 32,
            modified: Some(1_700_000_000),
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "Text Document".to_string(),
        };

        index
            .upsert_entry(&make_entry(r"C:\Root\subdir\alpha.txt", "alpha.txt"))
            .unwrap();
        index
            .upsert_entry(&make_entry(r"C:\Root\subdir\nested\beta.txt", "beta.txt"))
            .unwrap();
        index
            .upsert_entry(&make_entry(r"C:\Root\subdir2\alpha.txt", "alpha.txt"))
            .unwrap();
        index
            .upsert_entry(&make_entry(r"C:\Root\subdir_extra\alpha.txt", "alpha.txt"))
            .unwrap();

        let hits = index
            .query(
                Some(Path::new(r"C:\Root\subdir")),
                &SearchQuery {
                    text: "alpha".to_string(),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].entry.path,
            PathBuf::from(r"C:\Root\subdir\alpha.txt")
        );

        let all_in_subdir = index
            .query(
                Some(Path::new(r"C:\Root\subdir")),
                &SearchQuery {
                    text: String::new(),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(all_in_subdir.len(), 2);
        assert!(
            index
                .has_entries_under(Path::new(r"C:\Root\subdir"))
                .unwrap()
        );
        assert!(!index.has_entries_under(Path::new(r"C:\Root\sub")).unwrap());

        // Verify SQLite uses the path_key index (SEARCH) rather than a full-table SCAN.
        let (lower, upper) = dir_descendant_bounds(Path::new(r"C:\Root\subdir")).unwrap();
        let plan_detail: String = {
            let conn = index.conn.lock().unwrap();
            conn.query_row(
                "EXPLAIN QUERY PLAN SELECT 1 FROM indexed_files WHERE path_key > ?1 AND path_key < ?2 LIMIT 1",
                params![lower, upper],
                |row| row.get(3),
            )
            .unwrap()
        };
        assert!(
            plan_detail.contains("SEARCH"),
            "Expected index SEARCH plan, got: {plan_detail}"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn index_and_live_search_match_on_windows_hidden_attribute_without_leading_dot() {
        let temp = tempfile::TempDir::new().unwrap();
        let hidden_file = temp.path().join("desktop.ini");
        let visible_file = temp.path().join("settings.ini");
        std::fs::write(&hidden_file, "[.ShellClassInfo]\n").unwrap();
        std::fs::write(&visible_file, "visible=true\n").unwrap();

        let status = std::process::Command::new("attrib")
            .arg("+H")
            .arg(&hidden_file)
            .status()
            .unwrap();
        assert!(status.success());

        let index = SearchIndex::open_in_memory().unwrap();
        index
            .index_directory(temp.path(), &CancellationToken::new())
            .unwrap();

        let live = crate::LiveSearchEngine::new();

        for include_hidden in [false, true] {
            let q = SearchQuery {
                text: "ini".to_string(),
                include_hidden,
                ..SearchQuery::default()
            };
            let idx_hits = index.query(Some(temp.path()), &q).unwrap();
            let live_hits = live
                .search(temp.path().to_path_buf(), q, CancellationToken::new())
                .await
                .unwrap();

            let idx_names: Vec<&str> = idx_hits.iter().map(|r| r.entry.name.as_str()).collect();
            let live_names: Vec<&str> = live_hits.iter().map(|r| r.entry.name.as_str()).collect();
            assert_eq!(idx_names, live_names);
            if include_hidden {
                assert!(idx_names.contains(&"desktop.ini"));
            } else {
                assert!(!idx_names.contains(&"desktop.ini"));
            }
        }
    }

    #[test]
    fn corrupt_search_db_is_quarantined_and_recreated() {
        let temp = tempfile::TempDir::new().unwrap();
        let db_path = temp.path().join("search.db");
        let wal_path = append_suffix(&db_path, "-wal");
        let shm_path = append_suffix(&db_path, "-shm");
        std::fs::write(&db_path, b"not a valid sqlite database file!").unwrap();
        std::fs::write(&wal_path, b"corrupt wal").unwrap();
        std::fs::write(&shm_path, b"corrupt shm").unwrap();

        let index = SearchIndex::open(&db_path).unwrap();
        let entry = FileEntry {
            path: temp.path().join("recovered.txt"),
            name: "recovered.txt".to_string(),
            extension: Some("txt".to_string()),
            kind: FileKind::File,
            size: 42,
            modified: Some(1_700_000_000),
            created: None,
            attributes: FileAttributes::default(),
            is_symlink: false,
            symlink_target: None,
            type_label: "Text Document".to_string(),
        };
        index.upsert_entry(&entry).unwrap();

        let hits = index
            .query(
                Some(temp.path()),
                &SearchQuery {
                    text: "recovered".to_string(),
                    ..SearchQuery::default()
                },
            )
            .unwrap();
        assert_eq!(hits.len(), 1);

        let quarantined: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(
            quarantined.iter().any(|e| e
                .file_name()
                .to_string_lossy()
                .starts_with("search.db.corrupt-")),
            "expected quarantined search.db.corrupt-* backup, got: {quarantined:?}"
        );
    }

    #[test]
    fn has_entries_under_matches_root_directory_entry_without_descendants() {
        let temp = tempfile::TempDir::new().unwrap();
        let empty_dir = temp.path().join("empty_folder");
        std::fs::create_dir(&empty_dir).unwrap();

        let index = SearchIndex::open_in_memory().unwrap();
        assert!(!index.has_entries_under(&empty_dir).unwrap());

        index.upsert_path(&empty_dir).unwrap();
        assert!(
            index.has_entries_under(&empty_dir).unwrap(),
            "directory containing only its own root row must be treated as indexed"
        );
        let sibling_prefix = temp.path().join("empty");
        assert!(!index.has_entries_under(&sibling_prefix).unwrap());
    }
}
