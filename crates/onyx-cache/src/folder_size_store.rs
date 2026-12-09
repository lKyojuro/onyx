use crate::memory::CachedFolderSize;
use onyx_core::{OnyxError, OnyxResult, normalize_display_path};
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::warn;

const BUSY_TIMEOUT_SECS: u64 = 5;

/// Upper bound for the SQLite page cache, in KiB (negative `cache_size` semantics).
/// The folder-size table holds one row per folder, so 512 KiB is ample while keeping
/// this long-lived connection's idle RAM footprint small (SQLite default: 2000 KiB).
const MAX_PAGE_CACHE_KIB: i64 = -512;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS folder_sizes (
    path TEXT PRIMARY KEY,
    total_bytes INTEGER NOT NULL,
    file_count INTEGER NOT NULL,
    truncated INTEGER NOT NULL,
    mtime_secs INTEGER NOT NULL,
    mtime_nanos INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);
";

/// Returns the directory's modification time as `(unix_secs, subsec_nanos)` (UTC), if available.
#[must_use]
pub fn dir_mtime_parts(path: &Path) -> Option<(i64, u32)> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    let secs = i64::try_from(duration.as_secs()).ok()?;
    Some((secs, duration.subsec_nanos()))
}

/// Returns the directory's modification time as Unix seconds (UTC), if available.
#[must_use]
pub fn dir_mtime_secs(path: &Path) -> Option<i64> {
    dir_mtime_parts(path).map(|(secs, _)| secs)
}

fn normalize_folder_key(path: &Path) -> String {
    let normalized = normalize_display_path(path).replace('/', "\\");
    let trimmed = normalized.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\").to_ascii_lowercase()
    } else if trimmed.is_empty() {
        normalized.to_ascii_lowercase()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Persistent SQLite-backed store for recursive folder sizes, validated against directory `mtime_secs`.
pub struct FolderSizeStore {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for FolderSizeStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderSizeStore").finish_non_exhaustive()
    }
}

impl FolderSizeStore {
    /// Opens (or creates) a SQLite folder-size cache database at `path` using WAL mode.
    /// If the database is corrupt, it is quarantined/removed and recreated cleanly.
    pub fn open(path: &Path) -> OnyxResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        match open_and_initialize_file(path) {
            Ok(conn) => Ok(Self {
                conn: Mutex::new(conn),
            }),
            Err(initial_err) => {
                warn!(
                    path = %path.display(),
                    error = %initial_err,
                    "FolderSizeStore SQLite DB failed integrity check or open; recreating"
                );
                quarantine_corrupt_db(path);
                let conn = open_and_initialize_file(path)?;
                Ok(Self {
                    conn: Mutex::new(conn),
                })
            }
        }
    }

    /// Opens an ephemeral in-memory SQLite folder-size store (useful for unit tests).
    pub fn open_in_memory() -> OnyxResult<Self> {
        let conn = Connection::open_in_memory().map_err(map_sqlite_err)?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Returns the directory's modification time as `(unix_secs, subsec_nanos)` (UTC), if available.
    #[must_use]
    pub fn dir_mtime(path: &Path) -> Option<(i64, u32)> {
        dir_mtime_parts(path)
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load_cached_row(&self, path: &Path) -> OnyxResult<Option<(CachedFolderSize, i64, i64)>> {
        let key = normalize_folder_key(path);
        let conn = self.lock();
        conn.query_row(
            "SELECT total_bytes, file_count, truncated, mtime_secs, mtime_nanos
             FROM folder_sizes
             WHERE path = ?1",
            params![key],
            |row| {
                let total_bytes: i64 = row.get(0)?;
                let file_count: i64 = row.get(1)?;
                let truncated: i64 = row.get(2)?;
                let mtime_secs: i64 = row.get(3)?;
                let mtime_nanos: i64 = row.get(4)?;
                let cached = CachedFolderSize::new(
                    u64::try_from(total_bytes).unwrap_or(0),
                    u64::try_from(file_count).unwrap_or(0),
                    truncated != 0,
                );
                Ok((cached, mtime_secs, mtime_nanos))
            },
        )
        .optional()
        .map_err(map_sqlite_err)
    }

    /// Looks up a cached folder size for `path`, returning `Some` only if `mtime_secs` matches.
    pub fn get_if_fresh(
        &self,
        path: &Path,
        current_mtime_secs: i64,
    ) -> OnyxResult<Option<CachedFolderSize>> {
        Ok(self
            .load_cached_row(path)?
            .and_then(|(cached, mtime_secs, _)| {
                (mtime_secs == current_mtime_secs).then_some(cached)
            }))
    }

    /// Looks up a cached folder size for `path`, returning `Some` only if both `mtime_secs`
    /// and `mtime_nanos` match.
    pub fn get_if_fresh_with_nanos(
        &self,
        path: &Path,
        current_mtime_secs: i64,
        current_mtime_nanos: u32,
    ) -> OnyxResult<Option<CachedFolderSize>> {
        let target_nanos = i64::from(current_mtime_nanos);
        Ok(self
            .load_cached_row(path)?
            .and_then(|(cached, mtime_secs, mtime_nanos)| {
                (mtime_secs == current_mtime_secs && mtime_nanos == target_nanos).then_some(cached)
            }))
    }

    /// Inserts or updates a cached folder size along with the directory's `mtime_secs`.
    pub fn upsert(&self, path: &Path, size: CachedFolderSize, mtime_secs: i64) -> OnyxResult<()> {
        self.upsert_with_nanos(path, size, mtime_secs, 0)
    }

    /// Inserts or updates a cached folder size along with the directory's `(mtime_secs, mtime_nanos)`.
    pub fn upsert_with_nanos(
        &self,
        path: &Path,
        size: CachedFolderSize,
        mtime_secs: i64,
        mtime_nanos: u32,
    ) -> OnyxResult<()> {
        let key = normalize_folder_key(path);
        let updated_at = unix_now_secs();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO folder_sizes (path, total_bytes, file_count, truncated, mtime_secs, mtime_nanos, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
                total_bytes = excluded.total_bytes,
                file_count = excluded.file_count,
                truncated = excluded.truncated,
                mtime_secs = excluded.mtime_secs,
                mtime_nanos = excluded.mtime_nanos,
                updated_at = excluded.updated_at",
            params![
                key,
                i64::try_from(size.total_bytes).unwrap_or(i64::MAX),
                i64::try_from(size.file_count).unwrap_or(i64::MAX),
                i64::from(size.truncated),
                mtime_secs,
                i64::from(mtime_nanos),
                updated_at,
            ],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Inserts or updates a batch of cached folder sizes in a single transaction.
    ///
    /// Returns the number of entries written. If `entries` is empty, returns `Ok(0)`
    /// without locking the database.
    pub fn upsert_batch(&self, entries: &[(PathBuf, CachedFolderSize, i64)]) -> OnyxResult<usize> {
        self.upsert_batch_rows(
            entries
                .iter()
                .map(|(p, s, secs)| (p.as_path(), *s, *secs, 0u32)),
        )
    }

    /// Inserts or updates a batch of cached folder sizes with nanosecond `mtime` precision
    /// in a single transaction.
    pub fn upsert_batch_with_nanos(
        &self,
        entries: &[(PathBuf, CachedFolderSize, i64, u32)],
    ) -> OnyxResult<usize> {
        self.upsert_batch_rows(
            entries
                .iter()
                .map(|(p, s, secs, nanos)| (p.as_path(), *s, *secs, *nanos)),
        )
    }

    fn upsert_batch_rows<'a>(
        &self,
        entries: impl IntoIterator<Item = (&'a Path, CachedFolderSize, i64, u32)>,
    ) -> OnyxResult<usize> {
        let mut iter = entries.into_iter().peekable();
        if iter.peek().is_none() {
            return Ok(0);
        }

        let updated_at = unix_now_secs();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let mut written = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO folder_sizes (path, total_bytes, file_count, truncated, mtime_secs, mtime_nanos, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(path) DO UPDATE SET
                        total_bytes = excluded.total_bytes,
                        file_count = excluded.file_count,
                        truncated = excluded.truncated,
                        mtime_secs = excluded.mtime_secs,
                        mtime_nanos = excluded.mtime_nanos,
                        updated_at = excluded.updated_at",
                )
                .map_err(map_sqlite_err)?;

            for (path, size, mtime_secs, mtime_nanos) in iter {
                let key = normalize_folder_key(path);
                stmt.execute(params![
                    key,
                    i64::try_from(size.total_bytes).unwrap_or(i64::MAX),
                    i64::try_from(size.file_count).unwrap_or(i64::MAX),
                    i64::from(size.truncated),
                    mtime_secs,
                    i64::from(mtime_nanos),
                    updated_at,
                ])
                .map_err(map_sqlite_err)?;
                written += 1;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;
        Ok(written)
    }

    /// Deletes cached entries for `path` and all of its ancestor directories.
    /// Returns the total number of rows removed.
    pub fn invalidate_with_ancestors(&self, path: &Path) -> OnyxResult<usize> {
        let mut keys = Vec::new();
        for ancestor in path.ancestors() {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            let key = normalize_folder_key(ancestor);
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return Ok(0);
        }

        let mut conn = self.lock();
        let tx = conn.transaction().map_err(map_sqlite_err)?;
        let mut removed = 0usize;
        {
            let mut stmt = tx
                .prepare("DELETE FROM folder_sizes WHERE path = ?1")
                .map_err(map_sqlite_err)?;
            for key in keys {
                removed += stmt.execute(params![key]).map_err(map_sqlite_err)?;
            }
        }
        tx.commit().map_err(map_sqlite_err)?;
        Ok(removed)
    }

    /// Removes all cached folder size entries.
    pub fn clear(&self) -> OnyxResult<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM folder_sizes", [])
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Releases freeable SQLite cache memory held by this store.
    pub fn shrink_memory(&self) {
        let conn = self.lock();
        let _ = conn.execute_batch("PRAGMA shrink_memory;");
    }
}

fn open_and_initialize_file(path: &Path) -> OnyxResult<Connection> {
    let conn = Connection::open(path).map_err(map_sqlite_err)?;
    configure_and_migrate(&conn)?;
    verify_quick_check(&conn)?;
    Ok(conn)
}

fn configure_and_migrate(conn: &Connection) -> OnyxResult<()> {
    conn.busy_timeout(Duration::from_secs(BUSY_TIMEOUT_SECS))
        .map_err(map_sqlite_err)?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = {MAX_PAGE_CACHE_KIB};"
    ))
    .map_err(map_sqlite_err)?;
    conn.execute_batch(SCHEMA_SQL).map_err(map_sqlite_err)?;
    ensure_mtime_nanos_column(conn)?;
    Ok(())
}

fn ensure_mtime_nanos_column(conn: &Connection) -> OnyxResult<()> {
    let has_col: bool = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(folder_sizes);")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(map_sqlite_err)?;
        let mut found = false;
        for name in rows {
            if name
                .map_err(map_sqlite_err)?
                .eq_ignore_ascii_case("mtime_nanos")
            {
                found = true;
            }
        }
        found
    };
    if !has_col {
        conn.execute_batch(
            "ALTER TABLE folder_sizes ADD COLUMN mtime_nanos INTEGER NOT NULL DEFAULT 0;",
        )
        .map_err(map_sqlite_err)?;
    }
    Ok(())
}

fn verify_quick_check(conn: &Connection) -> OnyxResult<()> {
    let status: String = conn
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(map_sqlite_err)?;
    if status.eq_ignore_ascii_case("ok") {
        Ok(())
    } else {
        Err(OnyxError::Database {
            message: format!("SQLite quick_check failed: {status}"),
        })
    }
}

fn quarantine_corrupt_db(path: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut os = path.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        if candidate.exists() {
            let mut corrupt_os = candidate.as_os_str().to_os_string();
            corrupt_os.push(".corrupt");
            let corrupt_path = PathBuf::from(corrupt_os);
            if fs::rename(&candidate, &corrupt_path).is_err() {
                let _ = fs::remove_file(&candidate);
            }
        }
    }
}

fn map_sqlite_err(err: rusqlite::Error) -> OnyxError {
    OnyxError::Database {
        message: format!("folder size store sqlite error: {err}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn folder_size_store_save_load_and_mtime_invalidation() {
        let store = FolderSizeStore::open_in_memory().unwrap();
        let path = Path::new(r"D:\Workspace\Project");
        let size = CachedFolderSize::new(42_000, 17, false);

        store.upsert(path, size, 1_700_000_100).unwrap();

        // Matching mtime returns cached size (case & trailing-slash insensitive).
        assert_eq!(
            store
                .get_if_fresh(Path::new(r"d:\workspace\project\"), 1_700_000_100)
                .unwrap(),
            Some(size)
        );

        // Changed mtime invalidates the lookup.
        assert_eq!(store.get_if_fresh(path, 1_700_000_200).unwrap(), None);

        // Upserting with new mtime replaces the old value.
        let updated = CachedFolderSize::new(99_000, 30, true);
        store.upsert(path, updated, 1_700_000_200).unwrap();
        assert_eq!(
            store.get_if_fresh(path, 1_700_000_200).unwrap(),
            Some(updated)
        );
    }

    #[test]
    fn folder_size_store_invalidates_path_and_ancestors() {
        let store = FolderSizeStore::open_in_memory().unwrap();
        let root = Path::new(r"D:\Work");
        let child = Path::new(r"D:\Work\Alpha");
        let grandchild = Path::new(r"D:\Work\Alpha\Nested");
        let sibling = Path::new(r"D:\Work\Beta");

        store
            .upsert(root, CachedFolderSize::new(1000, 10, false), 100)
            .unwrap();
        store
            .upsert(child, CachedFolderSize::new(600, 6, false), 100)
            .unwrap();
        store
            .upsert(grandchild, CachedFolderSize::new(200, 2, false), 100)
            .unwrap();
        store
            .upsert(sibling, CachedFolderSize::new(400, 4, false), 100)
            .unwrap();

        let removed = store.invalidate_with_ancestors(grandchild).unwrap();
        assert_eq!(removed, 3);
        assert_eq!(store.get_if_fresh(grandchild, 100).unwrap(), None);
        assert_eq!(store.get_if_fresh(child, 100).unwrap(), None);
        assert_eq!(store.get_if_fresh(root, 100).unwrap(), None);
        assert_eq!(
            store.get_if_fresh(sibling, 100).unwrap(),
            Some(CachedFolderSize::new(400, 4, false))
        );
    }

    #[test]
    fn folder_size_store_corrupt_db_recovers_cleanly() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("folder_sizes.db");
        fs::write(&db_path, b"not a valid sqlite database").unwrap();

        let store = FolderSizeStore::open(&db_path).unwrap();
        let path = Path::new(r"C:\Temp");
        store
            .upsert(path, CachedFolderSize::new(123, 1, false), 555)
            .unwrap();
        assert_eq!(
            store.get_if_fresh(path, 555).unwrap(),
            Some(CachedFolderSize::new(123, 1, false))
        );
    }

    #[test]
    fn folder_size_store_upsert_batch_empty_and_multi_entry() {
        let store = FolderSizeStore::open_in_memory().unwrap();

        // 1. Empty batch returns 0 without error
        assert_eq!(store.upsert_batch(&[]).unwrap(), 0);

        // 2. Multi-entry batch insert + lookup
        let p1 = PathBuf::from(r"C:\Users\Test\Dir1");
        let p2 = PathBuf::from(r"C:\Users\Test\Dir2");
        let p3 = PathBuf::from(r"C:\Users\Test\Dir3");

        let s1 = CachedFolderSize::new(1024, 2, false);
        let s2 = CachedFolderSize::new(2048, 5, true);
        let s3 = CachedFolderSize::new(4096, 10, false);

        let batch = vec![
            (p1.clone(), s1, 1_000),
            (p2.clone(), s2, 2_000),
            (p3.clone(), s3, 3_000),
        ];

        let written = store.upsert_batch(&batch).unwrap();
        assert_eq!(written, 3);

        assert_eq!(store.get_if_fresh(&p1, 1_000).unwrap(), Some(s1));
        assert_eq!(store.get_if_fresh(&p2, 2_000).unwrap(), Some(s2));
        assert_eq!(store.get_if_fresh(&p3, 3_000).unwrap(), Some(s3));

        // 3. mtime update overwrite
        let s2_updated = CachedFolderSize::new(9999, 12, false);
        let update_batch = vec![(p2.clone(), s2_updated, 2_500)];
        let update_written = store.upsert_batch(&update_batch).unwrap();
        assert_eq!(update_written, 1);

        // Old mtime is stale
        assert_eq!(store.get_if_fresh(&p2, 2_000).unwrap(), None);
        // New mtime is fresh with updated size
        assert_eq!(store.get_if_fresh(&p2, 2_500).unwrap(), Some(s2_updated));
    }

    #[test]
    fn folder_size_store_subsecond_mtime_invalidates_same_second() {
        let store = FolderSizeStore::open_in_memory().unwrap();
        let path = PathBuf::from(r"D:\Workspace\SubSecond");
        let initial = CachedFolderSize::new(1024, 3, false);

        store
            .upsert_with_nanos(&path, initial, 1_700_000_500, 123_456_789)
            .unwrap();
        assert_eq!(
            store
                .get_if_fresh_with_nanos(&path, 1_700_000_500, 123_456_789)
                .unwrap(),
            Some(initial)
        );
        // Modification within the exact same second (only sub-second nanoseconds changed) invalidates cache.
        assert_eq!(
            store
                .get_if_fresh_with_nanos(&path, 1_700_000_500, 123_456_790)
                .unwrap(),
            None
        );

        let updated = CachedFolderSize::new(2048, 4, false);
        assert_eq!(
            store
                .upsert_batch_with_nanos(&[(path.clone(), updated, 1_700_000_500, 999_000_000)])
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .get_if_fresh_with_nanos(&path, 1_700_000_500, 123_456_789)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .get_if_fresh_with_nanos(&path, 1_700_000_500, 999_000_000)
                .unwrap(),
            Some(updated)
        );

        let tmp = TempDir::new().unwrap();
        let (secs, nanos) = FolderSizeStore::dir_mtime(tmp.path()).unwrap();
        assert_eq!(dir_mtime_secs(tmp.path()), Some(secs));
        let _ = nanos;
    }

    #[test]
    fn folder_size_store_migrates_legacy_schema_without_mtime_nanos() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy_folder_sizes.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE folder_sizes (
                    path TEXT PRIMARY KEY,
                    total_bytes INTEGER NOT NULL,
                    file_count INTEGER NOT NULL,
                    truncated INTEGER NOT NULL,
                    mtime_secs INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                INSERT INTO folder_sizes (path, total_bytes, file_count, truncated, mtime_secs, updated_at)
                VALUES ('d:\\legacy', 4096, 8, 0, 1700000100, 1700000200);",
            )
            .unwrap();
        }

        let store = FolderSizeStore::open(&db_path).unwrap();
        let legacy_path = Path::new(r"D:\Legacy");
        assert_eq!(
            store.get_if_fresh(legacy_path, 1_700_000_100).unwrap(),
            Some(CachedFolderSize::new(4096, 8, false))
        );
        assert_eq!(
            store
                .get_if_fresh_with_nanos(legacy_path, 1_700_000_100, 0)
                .unwrap(),
            Some(CachedFolderSize::new(4096, 8, false))
        );
        assert_eq!(
            store
                .get_if_fresh_with_nanos(legacy_path, 1_700_000_100, 1)
                .unwrap(),
            None
        );
    }
}
