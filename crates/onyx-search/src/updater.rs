//! Background filesystem watcher and debounced incremental updater for [`SearchIndex`].

use crate::index::{SearchIndex, is_definitely_missing_io_error};
use crate::types::{
    canonical_db_path, file_entry_from_metadata, is_safe_traversable_dir, path_starts_with_dir,
};
use crate::usn_monitor::{IndexBackendMode, UsnVolumePool, persist_checkpoints};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};
use onyx_core::{OnyxError, OnyxResult, to_extended_length_path};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
    mpsc as std_mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Default debounce window for batching rapid filesystem events before updating the SQLite index.
pub const DEFAULT_INDEXER_DEBOUNCE: Duration = Duration::from_millis(75);
const USN_POLL_INTERVAL: Duration = Duration::from_millis(500);

type BackendCallback = Arc<dyn Fn(IndexBackendMode) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathAction {
    /// Metadata or content modification: never trigger recursive directory walks.
    ModifyOnly,
    /// Creation or rename: if target is a directory on disk, recursively index descendants.
    CreateOrRename,
}

enum IndexerCommand {
    FsEvents {
        paths: Vec<PathBuf>,
        action: PathAction,
    },
    RootsChanged,
    Reconcile(PathBuf),
    ReconcileWatchedRoots,
    Shutdown,
}

/// Background incremental updater that watches registered root directories via `notify`
/// (and native NTFS USN Change Journal when volume access permits),
/// debounces create/modify/rename/remove events, and applies incremental `upsert_path` /
/// `remove_path` updates to a shared [`SearchIndex`].
pub struct IncrementalIndexer {
    index: Arc<SearchIndex>,
    excluded_dirs: Vec<PathBuf>,
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    watched_roots: Arc<Mutex<HashSet<PathBuf>>>,
    notify_watched: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    usn_active: Arc<AtomicBool>,
    backend_callback: Arc<Mutex<Option<BackendCallback>>>,
    cmd_tx: Mutex<Option<std_mpsc::Sender<IndexerCommand>>>,
    cancel: CancellationToken,
    worker_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for IncrementalIndexer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncrementalIndexer")
            .field("excluded_dirs", &self.excluded_dirs)
            .field("watched_roots", &self.watched_roots())
            .finish_non_exhaustive()
    }
}

impl IncrementalIndexer {
    /// Starts a background incremental indexer for `index` with [`DEFAULT_INDEXER_DEBOUNCE`].
    pub fn start(index: Arc<SearchIndex>, excluded_dirs: Vec<PathBuf>) -> OnyxResult<Self> {
        Self::start_with_debounce(index, excluded_dirs, DEFAULT_INDEXER_DEBOUNCE)
    }

    /// Starts a background incremental indexer with a custom debounce interval.
    pub fn start_with_debounce(
        index: Arc<SearchIndex>,
        mut excluded_dirs: Vec<PathBuf>,
        debounce: Duration,
    ) -> OnyxResult<Self> {
        // Synchronize excluded directories between the shared SearchIndex and the background worker.
        for existing in index.excluded_dirs() {
            if !excluded_dirs.contains(&existing) {
                excluded_dirs.push(existing);
            }
        }
        for dir in &excluded_dirs {
            if !index.excluded_dirs().contains(dir) {
                index.add_excluded_dir(dir.clone());
            }
        }

        let (cmd_tx, cmd_rx) = std_mpsc::channel::<IndexerCommand>();
        let event_tx = cmd_tx.clone();
        let cancel = CancellationToken::new();

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => forward_notify_event(event, &event_tx),
            Err(err) => {
                tracing::warn!(error = %err, "IncrementalIndexer filesystem watcher error");
            }
        })
        .map_err(|err| OnyxError::Search {
            message: format!("failed to initialize incremental index watcher: {err}"),
        })?;

        let watched_roots = Arc::new(Mutex::new(HashSet::<PathBuf>::new()));
        let notify_watched = Arc::new(Mutex::new(HashMap::<PathBuf, PathBuf>::new()));
        let watcher = Arc::new(Mutex::new(Some(watcher)));
        let usn_active = Arc::new(AtomicBool::new(false));
        let backend_callback: Arc<Mutex<Option<BackendCallback>>> = Arc::new(Mutex::new(None));
        let worker_index = Arc::clone(&index);
        let worker_roots = Arc::clone(&watched_roots);
        let worker_watcher = Arc::clone(&watcher);
        let worker_notify_watched = Arc::clone(&notify_watched);
        let worker_usn_active = Arc::clone(&usn_active);
        let worker_backend_cb = Arc::clone(&backend_callback);
        let worker_excluded = excluded_dirs.clone();
        let worker_cancel = cancel.clone();

        let worker_thread = thread::Builder::new()
            .name("onyx-search-incremental-indexer".to_string())
            .spawn(move || {
                run_indexer_loop(
                    cmd_rx,
                    worker_index,
                    worker_roots,
                    worker_watcher,
                    worker_notify_watched,
                    worker_usn_active,
                    worker_backend_cb,
                    worker_excluded,
                    debounce,
                    worker_cancel,
                );
            })
            .map_err(|err| OnyxError::Search {
                message: format!("failed to spawn incremental indexer worker thread: {err}"),
            })?;

        Ok(Self {
            index,
            excluded_dirs,
            watcher,
            watched_roots,
            notify_watched,
            usn_active,
            backend_callback,
            cmd_tx: Mutex::new(Some(cmd_tx)),
            cancel,
            worker_thread: Mutex::new(Some(worker_thread)),
        })
    }

    /// Registers `root` for recursive filesystem watching.
    ///
    /// No-op if `root` is already watched.
    pub fn watch_root(&self, root: PathBuf) -> OnyxResult<()> {
        let root_ext = to_extended_length_path(&root);
        let meta = match std::fs::symlink_metadata(&root_ext) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(OnyxError::NotFound { path: root });
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(OnyxError::PermissionDenied { path: root });
            }
            Err(err) => return Err(OnyxError::Io(err)),
        };

        if !meta.is_dir() {
            return Err(OnyxError::InvalidPath {
                message: format!("watch root is not a directory: {}", root.display()),
            });
        }

        let canonical_key = PathBuf::from(canonical_db_path(&root));
        {
            let roots_guard = lock_unpoisoned(&self.watched_roots);
            if roots_guard.contains(&canonical_key) {
                return Ok(());
            }
        }

        {
            let mut watcher_guard = lock_unpoisoned(&self.watcher);
            if let Some(watcher) = watcher_guard.as_mut() {
                watcher
                    .watch(&root, RecursiveMode::Recursive)
                    .map_err(|err| OnyxError::Search {
                        message: format!("failed to watch root {}: {err}", root.display()),
                    })?;
            } else {
                return Err(OnyxError::Cancelled);
            }
        }

        let mut roots_guard = lock_unpoisoned(&self.watched_roots);
        roots_guard.insert(canonical_key.clone());
        drop(roots_guard);

        let mut notify_guard = lock_unpoisoned(&self.notify_watched);
        notify_guard.insert(canonical_key, root);
        drop(notify_guard);

        let tx_guard = lock_unpoisoned(&self.cmd_tx);
        if let Some(tx) = tx_guard.as_ref() {
            let _ = tx.send(IndexerCommand::RootsChanged);
        }
        Ok(())
    }

    /// Stops watching `root`. Gracefully no-ops if `root` is not watched or has disappeared.
    pub fn unwatch_root(&self, root: &Path) {
        let canonical_key = PathBuf::from(canonical_db_path(root));
        let was_watched = {
            let mut roots_guard = lock_unpoisoned(&self.watched_roots);
            roots_guard.remove(&canonical_key) | roots_guard.remove(root)
        };
        if !was_watched {
            return;
        }

        let unwatch_target = {
            let mut notify_guard = lock_unpoisoned(&self.notify_watched);
            notify_guard
                .remove(&canonical_key)
                .or_else(|| notify_guard.remove(root))
        };

        if let Some(target) = unwatch_target {
            let mut watcher_guard = lock_unpoisoned(&self.watcher);
            if let Some(watcher) = watcher_guard.as_mut()
                && let Err(err) = watcher.unwatch(&target)
            {
                tracing::debug!(root = %target.display(), error = %err, "unwatch_root ignored error");
            }
        }

        let tx_guard = lock_unpoisoned(&self.cmd_tx);
        if let Some(tx) = tx_guard.as_ref() {
            let _ = tx.send(IndexerCommand::RootsChanged);
        }
    }

    /// Returns whether the NTFS USN Change Journal reader is currently active on any watched volume.
    #[must_use]
    pub fn backend_mode(&self) -> IndexBackendMode {
        if self.usn_active.load(Ordering::Acquire) {
            IndexBackendMode::NtfsUsnJournal
        } else {
            IndexBackendMode::StandardWatcher
        }
    }

    /// Registers a listener invoked on the background worker thread whenever the active
    /// backend transitions between [`IndexBackendMode::StandardWatcher`] and
    /// [`IndexBackendMode::NtfsUsnJournal`].
    pub fn set_backend_changed_callback<F>(&self, callback: F)
    where
        F: Fn(IndexBackendMode) + Send + Sync + 'static,
    {
        let mut guard = lock_unpoisoned(&self.backend_callback);
        *guard = Some(Arc::new(callback));
    }

    /// Asynchronously triggers a full reconciliation of `root` on the background worker thread.
    pub fn trigger_reconcile(&self, root: PathBuf) {
        let tx_guard = lock_unpoisoned(&self.cmd_tx);
        if let Some(tx) = tx_guard.as_ref() {
            let _ = tx.send(IndexerCommand::Reconcile(root));
        }
    }

    /// Returns a snapshot of currently watched root directories.
    #[must_use]
    pub fn watched_roots(&self) -> Vec<PathBuf> {
        let roots_guard = lock_unpoisoned(&self.watched_roots);
        roots_guard.iter().cloned().collect()
    }

    /// Returns a reference to the shared [`SearchIndex`].
    #[must_use]
    pub fn index(&self) -> &Arc<SearchIndex> {
        &self.index
    }

    /// Stops watching all roots, cancels in-flight indexing work, and joins the background thread.
    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.cancel.cancel();

        // Unwatch all active notify roots and drop the OS watcher first so no new events queue.
        {
            let mut guard = lock_unpoisoned(&self.watched_roots);
            guard.clear();
        }
        let notify_targets: Vec<PathBuf> = {
            let mut guard = lock_unpoisoned(&self.notify_watched);
            guard.drain().map(|(_, path)| path).collect()
        };
        {
            let mut watcher_guard = lock_unpoisoned(&self.watcher);
            if let Some(mut watcher) = watcher_guard.take() {
                for root in notify_targets {
                    let _ = watcher.unwatch(&root);
                }
            }
        }

        // Signal the worker loop to exit and close the sender.
        {
            let mut tx_guard = lock_unpoisoned(&self.cmd_tx);
            if let Some(tx) = tx_guard.take() {
                let _ = tx.send(IndexerCommand::Shutdown);
            }
        }

        let mut thread_guard = lock_unpoisoned(&self.worker_thread);
        if let Some(handle) = thread_guard.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IncrementalIndexer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn forward_notify_event(event: Event, tx: &std_mpsc::Sender<IndexerCommand>) {
    // Windows reports lost change details with a rescan flag and no paths.
    if event.need_rescan() {
        let _ = tx.send(IndexerCommand::ReconcileWatchedRoots);
    } else if !matches!(event.kind, EventKind::Access(_)) && !event.paths.is_empty() {
        let action = classify_event_kind(&event.kind);
        let _ = tx.send(IndexerCommand::FsEvents {
            paths: event.paths,
            action,
        });
    }
}

fn classify_event_kind(kind: &EventKind) -> PathAction {
    match kind {
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_)) => PathAction::CreateOrRename,
        _ => PathAction::ModifyOnly,
    }
}

fn merge_pending_action(
    pending: &mut HashMap<PathBuf, PathAction>,
    paths: Vec<PathBuf>,
    action: PathAction,
) {
    for p in paths {
        pending
            .entry(p)
            .and_modify(|existing| {
                if action == PathAction::CreateOrRename {
                    *existing = PathAction::CreateOrRename;
                }
            })
            .or_insert(action);
    }
}

fn set_usn_active_and_notify(
    usn_active: &Arc<AtomicBool>,
    backend_callback: &Arc<Mutex<Option<BackendCallback>>>,
    active: bool,
) {
    let previous = usn_active.swap(active, Ordering::AcqRel);
    if previous != active {
        let cb = lock_unpoisoned(backend_callback).clone();
        if let Some(cb) = cb {
            let mode = if active {
                IndexBackendMode::NtfsUsnJournal
            } else {
                IndexBackendMode::StandardWatcher
            };
            cb(mode);
        }
    }
}

/// Keeps the notify watcher attached to exactly the watched roots.
///
/// The journal reader does not replace it, even on a volume it covers: the journal is read in
/// polls and lags behind a busy volume, while `notify` delivers the event as it happens. Both
/// sources feed the same `pending_paths` map, which coalesces them, so carrying both costs
/// duplicate events only for the debounce window and never a double upsert.
fn sync_notify_watcher(
    watcher: &Arc<Mutex<Option<RecommendedWatcher>>>,
    notify_watched: &Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    watched_roots: &[PathBuf],
) {
    let active_keys: HashSet<PathBuf> = watched_roots.iter().cloned().collect();
    let (to_unwatch, to_watch): (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) = {
        let notify_guard = lock_unpoisoned(notify_watched);
        let to_unwatch = notify_guard
            .iter()
            .filter(|(canon, _orig)| !active_keys.contains(*canon))
            .map(|(canon, orig)| (canon.clone(), orig.clone()))
            .collect();
        let to_watch = watched_roots
            .iter()
            .filter(|root| !notify_guard.contains_key(*root))
            .cloned()
            .collect();
        (to_unwatch, to_watch)
    };

    if to_unwatch.is_empty() && to_watch.is_empty() {
        return;
    }

    let mut watcher_guard = lock_unpoisoned(watcher);
    let Some(watcher_ref) = watcher_guard.as_mut() else {
        return;
    };
    let mut notify_guard = lock_unpoisoned(notify_watched);
    for (canon, orig) in to_unwatch {
        let _ = watcher_ref.unwatch(&orig);
        notify_guard.remove(&canon);
    }
    for root in to_watch {
        if let Err(err) = watcher_ref.watch(&root, RecursiveMode::Recursive) {
            tracing::debug!(root = %root.display(), error = %err, "Failed to re-attach notify fallback watch");
        } else {
            notify_guard.insert(root.clone(), root);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_indexer_loop(
    cmd_rx: std_mpsc::Receiver<IndexerCommand>,
    index: Arc<SearchIndex>,
    watched_roots: Arc<Mutex<HashSet<PathBuf>>>,
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    notify_watched: Arc<Mutex<HashMap<PathBuf, PathBuf>>>,
    usn_active: Arc<AtomicBool>,
    backend_callback: Arc<Mutex<Option<BackendCallback>>>,
    excluded_dirs: Vec<PathBuf>,
    debounce: Duration,
    cancel: CancellationToken,
) {
    let mut pending_paths = HashMap::<PathBuf, PathAction>::new();
    let mut pending_reconciles = VecDeque::<PathBuf>::new();
    // USN cursors are committed only after the indexed path actions above are applied, so a
    // crash or shutdown can replay records but never skip them.
    let mut pending_checkpoints: Vec<(String, u64, i64)> = Vec::new();
    let mut usn_pool = UsnVolumePool::default();
    let mut need_usn_sync = false;
    let mut rescan_watched_roots = false;

    while !cancel.is_cancelled() {
        let mut received_any_cmd = false;
        let mut timed_out_for_usn = false;

        if usn_pool.has_active_volumes() {
            match cmd_rx.recv_timeout(USN_POLL_INTERVAL) {
                Ok(cmd) => {
                    received_any_cmd = true;
                    match cmd {
                        IndexerCommand::FsEvents { paths, action } => {
                            merge_pending_action(&mut pending_paths, paths, action);
                        }
                        IndexerCommand::RootsChanged => {
                            need_usn_sync = true;
                        }
                        IndexerCommand::ReconcileWatchedRoots => {
                            rescan_watched_roots = true;
                        }
                        IndexerCommand::Reconcile(root) => {
                            if !pending_reconciles.contains(&root) {
                                pending_reconciles.push_back(root);
                            }
                        }
                        IndexerCommand::Shutdown => break,
                    }
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {
                    timed_out_for_usn = true;
                }
                Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(cmd) => {
                    received_any_cmd = true;
                    match cmd {
                        IndexerCommand::FsEvents { paths, action } => {
                            merge_pending_action(&mut pending_paths, paths, action);
                        }
                        IndexerCommand::RootsChanged => {
                            need_usn_sync = true;
                        }
                        IndexerCommand::ReconcileWatchedRoots => {
                            rescan_watched_roots = true;
                        }
                        IndexerCommand::Reconcile(root) => {
                            if !pending_reconciles.contains(&root) {
                                pending_reconciles.push_back(root);
                            }
                        }
                        IndexerCommand::Shutdown => break,
                    }
                }
                Err(_) => break,
            }
        }

        let mut should_shutdown = false;
        if received_any_cmd {
            // Coalesce subsequent events within the debounce window.
            let deadline = Instant::now() + debounce;
            while !cancel.is_cancelled() {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                match cmd_rx.recv_timeout(deadline.saturating_duration_since(now)) {
                    Ok(IndexerCommand::FsEvents { paths, action }) => {
                        merge_pending_action(&mut pending_paths, paths, action);
                    }
                    Ok(IndexerCommand::RootsChanged) => {
                        need_usn_sync = true;
                    }
                    Ok(IndexerCommand::ReconcileWatchedRoots) => {
                        rescan_watched_roots = true;
                    }
                    Ok(IndexerCommand::Reconcile(root)) => {
                        if !pending_reconciles.contains(&root) {
                            pending_reconciles.push_back(root);
                        }
                    }
                    Ok(IndexerCommand::Shutdown)
                    | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                        should_shutdown = true;
                        break;
                    }
                    Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
        }

        if should_shutdown || cancel.is_cancelled() {
            // Flush queued work so the durable USN cursor never outruns the index.
            if !cancel.is_cancelled() && !pending_paths.is_empty() {
                let batch: Vec<(PathBuf, PathAction)> = pending_paths.drain().collect();
                apply_debounced_paths(&index, &watched_roots, &excluded_dirs, &batch, &cancel);
            }
            break;
        }

        let roots_vec: Vec<PathBuf> = {
            let guard = lock_unpoisoned(&watched_roots);
            guard.iter().cloned().collect()
        };

        if rescan_watched_roots {
            for root in &roots_vec {
                if !pending_reconciles.contains(root) {
                    pending_reconciles.push_back(root.clone());
                }
            }
            rescan_watched_roots = false;
        }

        if need_usn_sync {
            let active = usn_pool.sync_volumes(&roots_vec, &index);
            sync_notify_watcher(&watcher, &notify_watched, &roots_vec);
            set_usn_active_and_notify(&usn_active, &backend_callback, active);
            for root in usn_pool.collect_pending_reconcile_roots(&roots_vec) {
                if !pending_reconciles.contains(&root) {
                    pending_reconciles.push_back(root);
                }
            }
            need_usn_sync = false;
        }

        if usn_pool.has_active_volumes() && (timed_out_for_usn || !pending_paths.is_empty()) {
            let outcome = usn_pool.poll_all(&index, &roots_vec, &excluded_dirs, &cancel);
            sync_notify_watcher(&watcher, &notify_watched, &roots_vec);
            set_usn_active_and_notify(
                &usn_active,
                &backend_callback,
                usn_pool.has_active_volumes(),
            );
            for (path, action) in outcome.path_actions {
                pending_paths
                    .entry(path)
                    .and_modify(|existing| {
                        if action == PathAction::CreateOrRename {
                            *existing = PathAction::CreateOrRename;
                        }
                    })
                    .or_insert(action);
            }
            for root in outcome.reconcile_roots {
                if !pending_reconciles.contains(&root) {
                    pending_reconciles.push_back(root);
                }
            }
            for update in outcome.checkpoint_updates {
                match pending_checkpoints
                    .iter_mut()
                    .find(|existing| existing.0 == update.0)
                {
                    Some(existing) => *existing = update,
                    None => pending_checkpoints.push(update),
                }
            }
        }

        if !pending_paths.is_empty() {
            let batch: Vec<(PathBuf, PathAction)> = pending_paths.drain().collect();
            apply_debounced_paths(&index, &watched_roots, &excluded_dirs, &batch, &cancel);
        }

        while let Some(root) = pending_reconciles.pop_front() {
            if cancel.is_cancelled() {
                break;
            }
            apply_reconcile(&index, &root, &cancel);
        }

        if !pending_checkpoints.is_empty() && !cancel.is_cancelled() {
            persist_checkpoints(&index, &pending_checkpoints);
            pending_checkpoints.clear();
        }
    }

    set_usn_active_and_notify(&usn_active, &backend_callback, false);
}

pub(crate) fn apply_debounced_paths(
    index: &Arc<SearchIndex>,
    watched_roots: &Arc<Mutex<HashSet<PathBuf>>>,
    excluded_dirs: &[PathBuf],
    paths: &[(PathBuf, PathAction)],
    cancel: &CancellationToken,
) {
    let roots_snapshot: HashSet<String> = {
        let guard = lock_unpoisoned(watched_roots);
        guard.iter().map(|p| canonical_db_path(p)).collect()
    };

    for (path, action) in paths {
        if cancel.is_cancelled() {
            return;
        }

        if is_path_excluded(path, excluded_dirs) {
            continue;
        }

        let canonical = canonical_db_path(path);
        let is_watched_root = roots_snapshot.iter().any(|r| {
            if cfg!(windows) {
                r.eq_ignore_ascii_case(&canonical)
            } else {
                r == &canonical
            }
        });

        let ext_path = to_extended_length_path(path);
        match std::fs::symlink_metadata(&ext_path) {
            Ok(meta) => {
                if is_watched_root {
                    // Watched root directory mtime changed when a child changed; child events handle the child.
                    continue;
                }
                if !is_safe_traversable_dir(&meta) || *action == PathAction::ModifyOnly {
                    // For files and directory Modify events, only upsert this entry's own metadata
                    // (never walk subtrees recursively on directory Modify events).
                    let entry = file_entry_from_metadata(path, &meta);
                    if let Err(err) = index.upsert_entry(&entry) {
                        tracing::debug!(path = %path.display(), error = %err, "IncrementalIndexer upsert_entry failed");
                    }
                } else if let Err(err) = index.upsert_path_with_cancel(path, cancel) {
                    tracing::debug!(path = %path.display(), error = %err, "IncrementalIndexer dir upsert_path_with_cancel failed");
                }
            }
            Err(err) if is_definitely_missing_io_error(&err) => {
                if let Err(db_err) = index.remove_path(path) {
                    tracing::debug!(path = %path.display(), error = %db_err, "IncrementalIndexer remove_path failed");
                }
            }
            Err(err) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %err,
                    "IncrementalIndexer skipping inaccessible path"
                );
            }
        }
    }
}

pub(crate) fn apply_reconcile(index: &Arc<SearchIndex>, root: &Path, cancel: &CancellationToken) {
    if cancel.is_cancelled() {
        return;
    }

    let root_ext = to_extended_length_path(root);
    match std::fs::symlink_metadata(&root_ext) {
        Ok(_) => {
            if let Err(err) = index.reconcile_directory_with_cancel(root, cancel) {
                tracing::debug!(root = %root.display(), error = %err, "IncrementalIndexer reconcile_directory failed");
            }
        }
        Err(err) if is_definitely_missing_io_error(&err) => {
            if let Err(db_err) = index.remove_path(root) {
                tracing::debug!(root = %root.display(), error = %db_err, "IncrementalIndexer remove missing root failed");
            }
        }
        Err(err) => {
            tracing::warn!(
                root = %root.display(),
                error = %err,
                "IncrementalIndexer skipping reconcile on temporarily inaccessible root"
            );
        }
    }
}

pub(crate) fn is_path_excluded(path: &Path, excluded_dirs: &[PathBuf]) -> bool {
    if excluded_dirs.is_empty() {
        return false;
    }
    let candidate = canonical_db_path(path);

    for excluded in excluded_dirs {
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

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::SearchQuery;
    use notify::event::Flag;

    #[test]
    fn pathless_notify_rescan_recovers_missed_rename() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path();
        let old_path = root.join("rescan_old.txt");
        let new_path = root.join("rescan_new.txt");
        std::fs::write(&old_path, "rename me").unwrap();

        let index = Arc::new(SearchIndex::open_in_memory().unwrap());
        index
            .index_directory(root, &CancellationToken::new())
            .unwrap();
        let indexer = IncrementalIndexer::start(Arc::clone(&index), Vec::new()).unwrap();

        // Register the root with the worker without subscribing to individual OS events.
        // The rescan signal is the only notification the worker receives about the rename.
        lock_unpoisoned(&indexer.watched_roots).insert(root.to_path_buf());
        std::fs::rename(&old_path, &new_path).unwrap();
        let tx = lock_unpoisoned(&indexer.cmd_tx).as_ref().unwrap().clone();
        forward_notify_event(Event::new(EventKind::Other).set_flag(Flag::Rescan), &tx);

        let query = SearchQuery {
            text: "rescan*".to_string(),
            ..SearchQuery::default()
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let hits = index.query(Some(root), &query).unwrap();
            if hits.len() == 1 && hits[0].entry.path == new_path {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "rescan did not replace {old_path:?} with {new_path:?}: {hits:?}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}
