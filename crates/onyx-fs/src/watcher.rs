use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use onyx_core::{OnyxError, OnyxResult};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

/// Default debounce window for filesystem change notifications.
pub const DEFAULT_DEBOUNCE_DURATION: Duration = Duration::from_millis(150);

/// A debounced filesystem change notification for a watched directory.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchEvent {
    pub path: PathBuf,
    /// `true` when the watcher could not enumerate what changed — the OS queue overflowed, the
    /// backend asked for a rescan, or it reported an error — so the directory must be re-read
    /// from the filesystem instead of applying the change incrementally.
    pub needs_rescan: bool,
}

impl WatchEvent {
    /// A change that the consumer can apply to what it already shows.
    fn changed(path: PathBuf) -> Self {
        Self {
            path,
            needs_rescan: false,
        }
    }

    /// A change the consumer cannot enumerate on its own, so it re-reads `path`.
    fn rescan(path: PathBuf) -> Self {
        Self {
            path,
            needs_rescan: true,
        }
    }
}

/// Pre-debounce signal: whether a path changed in a way the consumer can enumerate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawWatchSignal {
    /// The backend named the entries that changed.
    Changed,
    /// Events were dropped, so the whole directory has to be re-read.
    Rescan,
}

impl RawWatchSignal {
    /// Combines two signals for one path. A rescan implies a change, never the reverse.
    fn merge(self, other: Self) -> Self {
        if self == Self::Rescan || other == Self::Rescan {
            Self::Rescan
        } else {
            Self::Changed
        }
    }

    fn into_event(self, path: PathBuf) -> WatchEvent {
        match self {
            Self::Changed => WatchEvent::changed(path),
            Self::Rescan => WatchEvent::rescan(path),
        }
    }
}

/// Watches one or more directories and emits debounced [`WatchEvent`] notifications.
/// Stops watching and shuts down its debouncer thread cleanly when dropped.
pub struct DirectoryWatcher {
    watcher: Option<RecommendedWatcher>,
    watched: Arc<Mutex<HashSet<PathBuf>>>,
    debounce_thread: Option<JoinHandle<()>>,
}

impl DirectoryWatcher {
    /// Creates a `DirectoryWatcher` with [`DEFAULT_DEBOUNCE_DURATION`].
    pub fn new(tx: UnboundedSender<WatchEvent>) -> OnyxResult<Self> {
        Self::with_debounce(tx, DEFAULT_DEBOUNCE_DURATION)
    }

    /// Creates a `DirectoryWatcher` with a custom debounce interval.
    pub fn with_debounce(tx: UnboundedSender<WatchEvent>, debounce: Duration) -> OnyxResult<Self> {
        let (raw_tx, raw_rx) = std_mpsc::channel::<(PathBuf, RawWatchSignal)>();
        let watched = Arc::new(Mutex::new(HashSet::<PathBuf>::new()));
        let watched_for_cb = Arc::clone(&watched);

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => {
                let watched_snapshot = watched_snapshot(&watched_for_cb);
                for (path, signal) in classify_event(&event, &watched_snapshot) {
                    let _ = raw_tx.send((path, signal));
                }
            }
            Err(err) => {
                // An OS-level watcher error is how a queue overflow surfaces during a large copy
                // or delete storm: events were dropped, so the consumer cannot patch what it
                // shows and must re-read every watched directory.
                warn!(error = %err, "Filesystem watcher error; requesting a directory rescan");
                for dir in watched_snapshot(&watched_for_cb) {
                    let _ = raw_tx.send((dir, RawWatchSignal::Rescan));
                }
            }
        })
        .map_err(|err| OnyxError::OperationFailed {
            message: format!("failed to initialize directory watcher: {err}"),
        })?;

        let debounce_thread = thread::Builder::new()
            .name("onyx-fs-watcher-debounce".to_string())
            .spawn(move || run_debounce_loop(raw_rx, tx, debounce))
            .map_err(|err| OnyxError::OperationFailed {
                message: format!("failed to spawn watcher debounce thread: {err}"),
            })?;

        Ok(Self {
            watcher: Some(watcher),
            watched,
            debounce_thread: Some(debounce_thread),
        })
    }

    /// Starts watching `path` (non-recursively). No-op if already watched.
    pub fn watch(&mut self, path: &Path) -> OnyxResult<()> {
        let normalized = path.to_path_buf();
        {
            let guard = lock_unpoisoned(&self.watched);
            if guard.contains(&normalized) {
                return Ok(());
            }
        }

        if let Some(watcher) = self.watcher.as_mut() {
            watcher
                .watch(&normalized, RecursiveMode::NonRecursive)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("failed to watch {}: {err}", normalized.display()),
                })?;
        }

        let mut guard = lock_unpoisoned(&self.watched);
        guard.insert(normalized);
        Ok(())
    }

    /// Stops watching `path`. No-op if not currently watched.
    pub fn unwatch(&mut self, path: &Path) -> OnyxResult<()> {
        let was_watched = {
            let mut guard = lock_unpoisoned(&self.watched);
            guard.remove(path)
        };
        if !was_watched {
            return Ok(());
        }

        if let Some(watcher) = self.watcher.as_mut() {
            watcher
                .unwatch(path)
                .map_err(|err| OnyxError::OperationFailed {
                    message: format!("failed to unwatch {}: {err}", path.display()),
                })?;
        }
        Ok(())
    }

    /// Replaces the current watch set with a single directory `path`.
    pub fn switch_path(&mut self, path: &Path) -> OnyxResult<()> {
        self.set_watched_paths(&[path.to_path_buf()])
    }

    /// Synchronizes the watched directories so that exactly `paths` are watched.
    pub fn set_watched_paths(&mut self, paths: &[PathBuf]) -> OnyxResult<()> {
        let desired: HashSet<PathBuf> = paths.iter().cloned().collect();
        let current: Vec<PathBuf> = {
            let guard = lock_unpoisoned(&self.watched);
            guard.iter().cloned().collect()
        };

        for existing in current {
            if !desired.contains(&existing) {
                let _ = self.unwatch(&existing);
            }
        }

        for path in paths {
            self.watch(path)?;
        }

        Ok(())
    }

    /// Stops watching all currently watched directories.
    pub fn unwatch_all(&mut self) {
        let current: Vec<PathBuf> = {
            let mut guard = lock_unpoisoned(&self.watched);
            guard.drain().collect()
        };
        if let Some(watcher) = self.watcher.as_mut() {
            for path in current {
                let _ = watcher.unwatch(&path);
            }
        }
    }

    /// Returns a snapshot of currently watched directory paths.
    #[must_use]
    pub fn watched_paths(&self) -> Vec<PathBuf> {
        let guard = lock_unpoisoned(&self.watched);
        guard.iter().cloned().collect()
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        self.unwatch_all();
        // Dropping the notify watcher closes `raw_tx`, allowing the debounce thread to exit.
        let _ = self.watcher.take();
        if let Some(handle) = self.debounce_thread.take() {
            let _ = handle.join();
        }
    }
}

impl fmt::Debug for DirectoryWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectoryWatcher")
            .field("watched_paths", &self.watched_paths())
            .finish()
    }
}

fn resolve_watched_dir(event_path: &Path, watched_dirs: &[PathBuf]) -> PathBuf {
    for dir in watched_dirs {
        if event_path == dir || event_path.starts_with(dir) {
            return dir.clone();
        }
    }
    event_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| event_path.to_path_buf())
}

/// Copies the current watch set so the notify callback does not hold the lock.
fn watched_snapshot(watched: &Mutex<HashSet<PathBuf>>) -> Vec<PathBuf> {
    let guard = lock_unpoisoned(watched);
    guard.iter().cloned().collect()
}

/// Maps one raw notify event onto the signals sent to consumers.
///
/// A backend that lost events reports either [`notify::event::Flag::Rescan`] or an error; both
/// mean the individual entries are unknown, so the affected directory is classified as needing a
/// rescan. Each watched directory appears at most once, keeping the strongest signal for it.
fn classify_event(event: &Event, watched_dirs: &[PathBuf]) -> Vec<(PathBuf, RawWatchSignal)> {
    let signal = if event.need_rescan() {
        RawWatchSignal::Rescan
    } else {
        RawWatchSignal::Changed
    };

    let mut out: Vec<(PathBuf, RawWatchSignal)> = Vec::with_capacity(event.paths.len());
    for event_path in &event.paths {
        let resolved = resolve_watched_dir(event_path, watched_dirs);
        match out.iter_mut().find(|(dir, _)| dir == &resolved) {
            Some((_, existing)) => *existing = existing.merge(signal),
            None => out.push((resolved, signal)),
        }
    }
    // A rescan may be flagged without naming a path; every watched directory is stale then.
    if out.is_empty() && signal == RawWatchSignal::Rescan {
        out.extend(
            watched_dirs
                .iter()
                .cloned()
                .map(|dir| (dir, RawWatchSignal::Rescan)),
        );
    }
    out
}

fn run_debounce_loop(
    raw_rx: std_mpsc::Receiver<(PathBuf, RawWatchSignal)>,
    tx: UnboundedSender<WatchEvent>,
    debounce: Duration,
) {
    let mut pending = HashMap::<PathBuf, RawWatchSignal>::new();

    while let Ok((first, signal)) = raw_rx.recv() {
        pending.insert(first, signal);
        let deadline = Instant::now() + debounce;

        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match raw_rx.recv_timeout(deadline.saturating_duration_since(now)) {
                Ok((path, signal)) => {
                    pending
                        .entry(path)
                        .and_modify(|existing| *existing = existing.merge(signal))
                        .or_insert(signal);
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                    for (path, signal) in pending.drain() {
                        let _ = tx.send(signal.into_event(path));
                    }
                    return;
                }
            }
        }

        for (path, signal) in pending.drain() {
            if tx.send(signal.into_event(path)).is_err() {
                return;
            }
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use notify::event::{EventKind, Flag};
    use std::fs;
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn watcher_emits_debounced_event_and_switches_paths() {
        let dir_a = TempDir::new().unwrap();
        let dir_b = TempDir::new().unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut watcher = DirectoryWatcher::with_debounce(tx, Duration::from_millis(50)).unwrap();
        watcher.watch(dir_a.path()).unwrap();
        assert_eq!(watcher.watched_paths().len(), 1);

        // Trigger multiple rapid writes in dir_a -> should coalesce cleanly.
        fs::write(dir_a.path().join("one.txt"), b"1").unwrap();
        fs::write(dir_a.path().join("two.txt"), b"2").unwrap();

        let event = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for watch event")
            .expect("watcher channel closed unexpectedly");
        assert_eq!(event.path, dir_a.path());
        assert!(
            !event.needs_rescan,
            "an ordinary write must not ask for a full rescan"
        );

        // Switch to dir_b and verify events come from dir_b.
        watcher.switch_path(dir_b.path()).unwrap();
        assert_eq!(watcher.watched_paths(), vec![dir_b.path().to_path_buf()]);

        // Drain any lingering buffered event from dir_a before mutating dir_b.
        while rx.try_recv().is_ok() {}

        fs::write(dir_b.path().join("three.txt"), b"3").unwrap();
        let event_b = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("timed out waiting for dir_b event")
            .expect("watcher channel closed unexpectedly");
        assert_eq!(event_b.path, dir_b.path());

        drop(watcher);
    }

    #[test]
    fn rescan_flagged_and_plain_events_classify_separately() {
        let dir = TempDir::new().unwrap();
        let watched = vec![dir.path().to_path_buf()];

        let plain = Event::new(EventKind::Any).add_path(dir.path().join("one.txt"));
        assert_eq!(
            classify_event(&plain, &watched),
            vec![(dir.path().to_path_buf(), RawWatchSignal::Changed)]
        );

        // A backend that lost events sets `Flag::Rescan`, so the folder must be re-read.
        let overflow = Event::new(EventKind::Any)
            .add_path(dir.path().to_path_buf())
            .set_flag(Flag::Rescan);
        let classified = classify_event(&overflow, &watched);
        assert_eq!(
            classified,
            vec![(dir.path().to_path_buf(), RawWatchSignal::Rescan)]
        );
        assert_eq!(
            classified
                .into_iter()
                .map(|(path, signal)| signal.into_event(path))
                .collect::<Vec<_>>(),
            vec![WatchEvent {
                path: dir.path().to_path_buf(),
                needs_rescan: true,
            }]
        );

        // Several paths in one directory collapse into a single rescan signal.
        let mixed = Event::new(EventKind::Any)
            .add_path(dir.path().join("a.txt"))
            .add_path(dir.path().join("b.txt"))
            .set_flag(Flag::Rescan);
        assert_eq!(
            classify_event(&mixed, &watched),
            vec![(dir.path().to_path_buf(), RawWatchSignal::Rescan)]
        );

        // A rescan flagged without a path still marks every watched directory as stale.
        let pathless = Event::new(EventKind::Any).set_flag(Flag::Rescan);
        assert_eq!(
            classify_event(&pathless, &watched),
            vec![(dir.path().to_path_buf(), RawWatchSignal::Rescan)]
        );
        // Whereas a pathless ordinary event carries no directory and is ignored.
        assert!(classify_event(&Event::new(EventKind::Any), &watched).is_empty());
    }

    #[test]
    fn debounce_promotes_a_change_to_a_rescan_for_the_same_directory() {
        let dir = PathBuf::from("watched");
        let (raw_tx, raw_rx) = std_mpsc::channel();
        raw_tx.send((dir.clone(), RawWatchSignal::Changed)).unwrap();
        raw_tx.send((dir.clone(), RawWatchSignal::Rescan)).unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle =
            thread::spawn(move || run_debounce_loop(raw_rx, tx, Duration::from_millis(10)));

        let event = rx.blocking_recv().expect("a debounced watch event");
        assert_eq!(event.path, dir);
        assert!(event.needs_rescan, "the rescan signal must win the merge");

        // Dropping the raw sender ends the loop, which closes the event channel.
        drop(raw_tx);
        assert!(rx.blocking_recv().is_none());
        handle.join().unwrap();
    }
}
