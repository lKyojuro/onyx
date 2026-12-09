use onyx_core::{OnyxError, OnyxResult, normalize_display_path};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::warn;

const BUSY_TIMEOUT_SECS: u64 = 5;

/// Upper bound for the SQLite page cache, in KiB (negative `cache_size` semantics).
/// Keeps this long-lived metadata connection's idle RAM footprint small.
const MAX_PAGE_CACHE_KIB: i64 = -512;

/// Schema version at which every path-keyed table uses the shared [`normalize_tag_key`] form.
///
/// Bumping this makes the next `open` rewrite legacy (raw `to_string_lossy`) keys in place.
const NORMALIZED_PATH_KEYS_VERSION: i64 = 1;

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS folder_visits (
    path TEXT PRIMARY KEY,
    display_path TEXT NOT NULL DEFAULT '',
    visit_count INTEGER NOT NULL,
    last_visited INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_folder_visits_last_visited
    ON folder_visits (last_visited DESC);
CREATE INDEX IF NOT EXISTS idx_folder_visits_count
    ON folder_visits (visit_count DESC, last_visited DESC);

CREATE TABLE IF NOT EXISTS dir_metadata (
    path TEXT PRIMARY KEY,
    entry_count INTEGER NOT NULL,
    total_size INTEGER NOT NULL,
    modified_at INTEGER,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS file_tags (
    path TEXT NOT NULL,
    display_path TEXT NOT NULL,
    tag_id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (path, tag_id)
);
CREATE INDEX IF NOT EXISTS idx_file_tags_tag_id
    ON file_tags (tag_id, updated_at DESC);
";

/// Recorded folder visit frequency and timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderVisit {
    pub path: PathBuf,
    pub visit_count: u64,
    /// Unix timestamp in seconds (UTC).
    pub last_visited: i64,
}

/// Cached summary metadata for a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirMetadataRecord {
    pub path: PathBuf,
    pub entry_count: u64,
    pub total_size: u64,
    /// Directory mtime as Unix timestamp in seconds (UTC).
    pub modified_at: Option<i64>,
    /// Cache insertion/update time as Unix timestamp in seconds (UTC).
    pub updated_at: i64,
}

/// SQLite-backed store for folder visit statistics and directory metadata caching.
pub struct MetadataStore {
    conn: Mutex<Connection>,
    db_path: Option<PathBuf>,
}

impl MetadataStore {
    /// Opens (or creates) a SQLite metadata database at `path` using WAL mode,
    /// a busy timeout, and `PRAGMA quick_check`. If the database is corrupt, it is
    /// safely quarantined/removed and recreated cleanly.
    pub fn open(path: &Path) -> OnyxResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        match open_and_initialize_file(path) {
            Ok(conn) => Ok(Self {
                conn: Mutex::new(conn),
                db_path: Some(path.to_path_buf()),
            }),
            Err(initial_err) => {
                warn!(
                    path = %path.display(),
                    error = %initial_err,
                    "Metadata SQLite DB failed integrity check or open; recovering by recreating"
                );
                quarantine_corrupt_db(path);
                let conn = open_and_initialize_file(path)?;
                Ok(Self {
                    conn: Mutex::new(conn),
                    db_path: Some(path.to_path_buf()),
                })
            }
        }
    }

    /// Opens an in-memory SQLite metadata store (primarily for tests or ephemeral sessions).
    pub fn open_in_memory() -> OnyxResult<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        configure_connection(&conn, false)?;
        Ok(Self {
            conn: Mutex::new(conn),
            db_path: None,
        })
    }

    /// Returns the filesystem path of the SQLite database, if file-backed.
    #[must_use]
    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Records a visit to `path` at the current UTC Unix timestamp.
    pub fn record_visit_now(&self, path: &Path) -> OnyxResult<FolderVisit> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        self.record_visit(path, now)
    }

    /// Records a visit to `path` with an explicit UTC Unix timestamp, incrementing its count.
    pub fn record_visit(&self, path: &Path, timestamp: i64) -> OnyxResult<FolderVisit> {
        let key = normalize_tag_key(path);
        let display = normalize_display_path(path);
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO folder_visits (path, display_path, visit_count, last_visited)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(path) DO UPDATE SET
                 display_path = excluded.display_path,
                 visit_count = folder_visits.visit_count + 1,
                 last_visited = MAX(folder_visits.last_visited, excluded.last_visited)",
            params![key, display, timestamp],
        )
        .map_err(db_err)?;

        let (visit_count, last_visited): (i64, i64) = conn
            .query_row(
                "SELECT visit_count, last_visited FROM folder_visits WHERE path = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(db_err)?;

        Ok(FolderVisit {
            path: path.to_path_buf(),
            visit_count: u64::try_from(visit_count).unwrap_or(0),
            last_visited,
        })
    }

    /// Retrieves visit statistics for a specific folder path.
    pub fn get_visit(&self, path: &Path) -> OnyxResult<Option<FolderVisit>> {
        let key = normalize_tag_key(path);
        let conn = lock_unpoisoned(&self.conn);
        conn.query_row(
            "SELECT path, display_path, visit_count, last_visited
             FROM folder_visits
             WHERE path = ?1",
            params![key],
            row_to_folder_visit,
        )
        .optional()
        .map_err(db_err)
    }

    /// Returns up to `limit` most frequently visited folders (tie-breaking by recency).
    pub fn top_visited(&self, limit: usize) -> OnyxResult<Vec<FolderVisit>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn
            .prepare(
                "SELECT path, display_path, visit_count, last_visited
                 FROM folder_visits
                 ORDER BY visit_count DESC, last_visited DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![i64::try_from(limit).unwrap_or(i64::MAX)],
                row_to_folder_visit,
            )
            .map_err(db_err)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row.map_err(db_err)?);
        }
        Ok(results)
    }

    /// Returns up to `limit` most recently visited folders.
    pub fn recent_visits(&self, limit: usize) -> OnyxResult<Vec<FolderVisit>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn
            .prepare(
                "SELECT path, display_path, visit_count, last_visited
                 FROM folder_visits
                 ORDER BY last_visited DESC, visit_count DESC
                 LIMIT ?1",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![i64::try_from(limit).unwrap_or(i64::MAX)],
                row_to_folder_visit,
            )
            .map_err(db_err)?;
        let mut results = Vec::new();
        for row in rows {
            results.push(row.map_err(db_err)?);
        }
        Ok(results)
    }

    /// Inserts or replaces cached directory metadata.
    pub fn upsert_dir_metadata(&self, record: &DirMetadataRecord) -> OnyxResult<()> {
        let key = normalize_tag_key(&record.path);
        let entry_count = i64::try_from(record.entry_count).unwrap_or(i64::MAX);
        let total_size = i64::try_from(record.total_size).unwrap_or(i64::MAX);
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO dir_metadata (path, entry_count, total_size, modified_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
                 entry_count = excluded.entry_count,
                 total_size = excluded.total_size,
                 modified_at = excluded.modified_at,
                 updated_at = excluded.updated_at",
            params![
                key,
                entry_count,
                total_size,
                record.modified_at,
                record.updated_at
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Retrieves cached metadata for `path`, if present.
    ///
    /// The returned record echoes `path` as given, because the row itself is keyed by the
    /// case-folded [`normalize_tag_key`] form.
    pub fn get_dir_metadata(&self, path: &Path) -> OnyxResult<Option<DirMetadataRecord>> {
        let key = normalize_tag_key(path);
        let conn = lock_unpoisoned(&self.conn);
        let record = conn
            .query_row(
                "SELECT path, entry_count, total_size, modified_at, updated_at
                 FROM dir_metadata
                 WHERE path = ?1",
                params![key],
                |row| {
                    let stored_path: String = row.get(0)?;
                    let entry_count: i64 = row.get(1)?;
                    let total_size: i64 = row.get(2)?;
                    let modified_at: Option<i64> = row.get(3)?;
                    let updated_at: i64 = row.get(4)?;
                    Ok(DirMetadataRecord {
                        path: PathBuf::from(stored_path),
                        entry_count: u64::try_from(entry_count).unwrap_or(0),
                        total_size: u64::try_from(total_size).unwrap_or(0),
                        modified_at,
                        updated_at,
                    })
                },
            )
            .optional()
            .map_err(db_err)?;
        Ok(record.map(|record| DirMetadataRecord {
            path: path.to_path_buf(),
            ..record
        }))
    }

    /// Removes cached metadata for `path`. Returns `true` if a row was deleted.
    pub fn delete_dir_metadata(&self, path: &Path) -> OnyxResult<bool> {
        let key = normalize_tag_key(path);
        let conn = lock_unpoisoned(&self.conn);
        let deleted = conn
            .execute("DELETE FROM dir_metadata WHERE path = ?1", params![key])
            .map_err(db_err)?;
        Ok(deleted > 0)
    }

    /// Clears all cached directory metadata rows.
    pub fn clear_dir_metadata(&self) -> OnyxResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute("DELETE FROM dir_metadata", [])
            .map_err(db_err)?;
        Ok(())
    }

    /// Toggles `tag_id` on `path`. Returns `true` if the tag was added, `false` if removed.
    pub fn toggle_tag(&self, path: &Path, tag_id: &str) -> OnyxResult<bool> {
        let key = normalize_tag_key(path);
        let display = normalize_display_path(path);
        let tag = tag_id.trim().to_ascii_lowercase();
        if key.is_empty() || tag.is_empty() {
            return Ok(false);
        }
        let now = current_unix_secs();
        let conn = lock_unpoisoned(&self.conn);
        let deleted = conn
            .execute(
                "DELETE FROM file_tags WHERE path = ?1 AND tag_id = ?2",
                params![key, tag],
            )
            .map_err(db_err)?;
        if deleted > 0 {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO file_tags (path, display_path, tag_id, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path, tag_id) DO UPDATE SET
                 display_path = excluded.display_path,
                 updated_at = excluded.updated_at",
            params![key, display, tag, now],
        )
        .map_err(db_err)?;
        Ok(true)
    }

    /// Returns all persisted tag IDs attached to `path`.
    pub fn tags_for_path(&self, path: &Path) -> OnyxResult<Vec<String>> {
        let key = normalize_tag_key(path);
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn
            .prepare("SELECT tag_id FROM file_tags WHERE path = ?1 ORDER BY tag_id ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![key], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut tags = Vec::new();
        for tag in rows {
            tags.push(tag.map_err(db_err)?);
        }
        Ok(tags)
    }

    /// Batch-fetches tag IDs for every path in `paths`, chunked safely below SQLite's bind limit.
    pub fn tags_for_paths(&self, paths: &[PathBuf]) -> OnyxResult<HashMap<PathBuf, Vec<String>>> {
        let mut result = HashMap::new();
        if paths.is_empty() {
            return Ok(result);
        }

        let mut key_to_paths: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let mut keys = Vec::new();
        for p in paths {
            let key = normalize_tag_key(p);
            if key.is_empty() {
                continue;
            }
            if !key_to_paths.contains_key(&key) {
                keys.push(key.clone());
            }
            key_to_paths.entry(key).or_default().push(p.clone());
        }

        let conn = lock_unpoisoned(&self.conn);
        for chunk in keys.chunks(400) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT path, tag_id FROM file_tags WHERE path IN ({placeholders}) ORDER BY tag_id ASC"
            );
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let params_vec: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt
                .query_map(params_vec.as_slice(), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            for row in rows {
                let (key, tag) = row.map_err(db_err)?;
                if let Some(orig_paths) = key_to_paths.get(&key) {
                    for orig in orig_paths {
                        result
                            .entry(orig.clone())
                            .or_insert_with(Vec::new)
                            .push(tag.clone());
                    }
                }
            }
        }
        Ok(result)
    }

    /// Returns all file/folder paths tagged with `tag_id`, ordered most recently tagged first.
    pub fn paths_with_tag(&self, tag_id: &str) -> OnyxResult<Vec<PathBuf>> {
        let tag = tag_id.trim().to_ascii_lowercase();
        if tag.is_empty() {
            return Ok(Vec::new());
        }
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn
            .prepare(
                "SELECT display_path FROM file_tags WHERE tag_id = ?1 ORDER BY updated_at DESC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![tag], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut paths = Vec::new();
        for p in rows {
            paths.push(PathBuf::from(p.map_err(db_err)?));
        }
        Ok(paths)
    }

    /// Returns item counts grouped by persisted `tag_id`.
    pub fn tag_counts(&self) -> OnyxResult<HashMap<String, usize>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn
            .prepare("SELECT tag_id, COUNT(*) FROM file_tags GROUP BY tag_id")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(db_err)?;
        let mut counts = HashMap::new();
        for row in rows {
            let (tag, count) = row.map_err(db_err)?;
            counts.insert(tag, usize::try_from(count).unwrap_or(0));
        }
        Ok(counts)
    }

    /// Removes all color tags attached to `path`.
    pub fn clear_tags_for_path(&self, path: &Path) -> OnyxResult<()> {
        let key = normalize_tag_key(path);
        if key.is_empty() {
            return Ok(());
        }
        let conn = lock_unpoisoned(&self.conn);
        conn.execute("DELETE FROM file_tags WHERE path = ?1", params![key])
            .map_err(db_err)?;
        Ok(())
    }

    /// Releases freeable SQLite cache memory held by this metadata store.
    pub fn shrink_memory(&self) {
        let conn = lock_unpoisoned(&self.conn);
        let _ = conn.execute_batch("PRAGMA shrink_memory;");
    }

    /// Moves persisted tags from `old_path` to `new_path` when an item is renamed.
    ///
    /// Tags on items *inside* a renamed folder move with it: every row whose normalized path
    /// starts with `old_key + '\'` is rewritten to the new prefix (and its display path
    /// rebased) in the same transaction. The descendant set is read once up front, so a
    /// destination that shares a prefix with the source (`D:\A` → `D:\A\Old`) rewrites exactly
    /// once instead of looping.
    pub fn rename_tagged_path(&self, old_path: &Path, new_path: &Path) -> OnyxResult<()> {
        let old_key = normalize_tag_key(old_path);
        let new_key = normalize_tag_key(new_path);
        if old_key.is_empty() || new_key.is_empty() || old_key == new_key {
            return Ok(());
        }
        let new_display = normalize_display_path(new_path);
        let old_display = normalize_display_path(old_path);
        let now = current_unix_secs();
        let mut conn = lock_unpoisoned(&self.conn);
        let tx = conn.transaction().map_err(db_err)?;

        // Both row sets are read before anything moves: a destination nested inside the source
        // (`D:\Project` → `D:\Project\Old`) would otherwise be picked up as a descendant and
        // rewritten twice.
        let existing: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT tag_id FROM file_tags WHERE path = ?1")
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![old_key], |row| row.get::<_, String>(0))
                .map_err(db_err)?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row.map_err(db_err)?);
            }
            list
        };
        let separator = key_separator(&old_key);
        let descendants = tagged_descendants(&tx, &old_key, separator)?;

        if !existing.is_empty() {
            tx.execute("DELETE FROM file_tags WHERE path = ?1", params![old_key])
                .map_err(db_err)?;
            for tag_id in existing {
                upsert_tag(&tx, &new_key, &new_display, &tag_id, now)?;
            }
        }

        for (descendant_path, descendant_display, tag_id) in descendants {
            let suffix = descendant_path
                .strip_prefix(old_key.as_str())
                .unwrap_or_default();
            let display_suffix =
                strip_prefix_ignore_ascii_case(&descendant_display, &old_display).unwrap_or(suffix);
            let moved_key = format!("{new_key}{suffix}");
            let moved_display = format!("{new_display}{display_suffix}");
            tx.execute(
                "DELETE FROM file_tags WHERE path = ?1 AND tag_id = ?2",
                params![descendant_path, tag_id],
            )
            .map_err(db_err)?;
            upsert_tag(&tx, &moved_key, &moved_display, &tag_id, now)?;
        }

        tx.commit().map_err(db_err)?;
        Ok(())
    }
}

/// Inserts (or refreshes) a single `(path, tag_id)` row inside `tx`.
fn upsert_tag(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    display: &str,
    tag_id: &str,
    now: i64,
) -> OnyxResult<()> {
    tx.execute(
        "INSERT INTO file_tags (path, display_path, tag_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(path, tag_id) DO UPDATE SET
             display_path = excluded.display_path,
             updated_at = excluded.updated_at",
        params![key, display, tag_id, now],
    )
    .map_err(db_err)?;
    Ok(())
}

/// Returns `(path, display_path, tag_id)` for every tagged row strictly inside `ancestor_key`.
fn tagged_descendants(
    tx: &rusqlite::Transaction<'_>,
    ancestor_key: &str,
    separator: char,
) -> OnyxResult<Vec<(String, String, String)>> {
    let prefix = format!("{ancestor_key}{separator}");
    let prefix_chars = i64::try_from(prefix.chars().count()).unwrap_or(i64::MAX);
    let mut stmt = tx
        .prepare(
            "SELECT path, display_path, tag_id FROM file_tags
             WHERE substr(path, 1, ?1) = ?2",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![prefix_chars, prefix], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(db_err)?;
    let mut list = Vec::new();
    for row in rows {
        list.push(row.map_err(db_err)?);
    }
    Ok(list)
}

/// Separator used by normalized path keys: `\` for Windows-style paths, `/` otherwise.
fn key_separator(key: &str) -> char {
    if key.contains('\\') {
        '\\'
    } else if key.contains('/') {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    }
}

/// Strips `prefix` from `text` ignoring ASCII case, returning the remainder.
fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    text.get(prefix.len()..)
}

impl fmt::Debug for MetadataStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataStore")
            .field("db_path", &self.db_path)
            .finish()
    }
}

fn open_and_initialize_file(path: &Path) -> OnyxResult<Connection> {
    let conn = Connection::open(path).map_err(db_err)?;
    configure_connection(&conn, true)?;
    Ok(conn)
}

fn configure_connection(conn: &Connection, enable_wal: bool) -> OnyxResult<()> {
    conn.busy_timeout(Duration::from_secs(BUSY_TIMEOUT_SECS))
        .map_err(db_err)?;

    let check: String = conn
        .query_row("PRAGMA quick_check;", [], |row| row.get(0))
        .map_err(db_err)?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(OnyxError::Database {
            message: format!("SQLite quick_check failed: {check}"),
        });
    }

    if enable_wal {
        let _mode: String = conn
            .query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))
            .map_err(db_err)?;
        conn.execute_batch("PRAGMA synchronous = NORMAL;")
            .map_err(db_err)?;
    }

    conn.pragma_update(None, "cache_size", MAX_PAGE_CACHE_KIB)
        .map_err(db_err)?;
    conn.execute_batch(SCHEMA_SQL).map_err(db_err)?;
    migrate_path_keys(conn)?;
    Ok(())
}

/// Rewrites legacy raw-`to_string_lossy` keys in `folder_visits` and `dir_metadata` into the
/// shared [`normalize_tag_key`] form, merging rows that collapse onto the same folder.
///
/// The work is tracked with `PRAGMA user_version`, so it runs once per database; a repeat run on
/// already-normalized keys is a no-op because every rewrite is keyed off an in-place comparison.
fn migrate_path_keys(conn: &Connection) -> OnyxResult<()> {
    ensure_column(
        conn,
        "folder_visits",
        "display_path",
        "TEXT NOT NULL DEFAULT ''",
    )?;

    let version: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(db_err)?;
    if version >= NORMALIZED_PATH_KEYS_VERSION {
        return Ok(());
    }

    let tx = conn.unchecked_transaction().map_err(db_err)?;
    normalize_folder_visit_keys(&tx)?;
    normalize_dir_metadata_keys(&tx)?;
    tx.pragma_update(None, "user_version", NORMALIZED_PATH_KEYS_VERSION)
        .map_err(db_err)?;
    tx.commit().map_err(db_err)?;
    Ok(())
}

/// Adds `column` to `table` when the database predates it, keeping `open` idempotent.
fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> OnyxResult<()> {
    let existing: Vec<String> = {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table});"))
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(db_err)?;
        let mut names = Vec::new();
        for name in rows {
            names.push(name.map_err(db_err)?);
        }
        names
    };

    if existing
        .iter()
        .any(|name| name.eq_ignore_ascii_case(column))
    {
        return Ok(());
    }
    conn.execute_batch(&format!(
        "ALTER TABLE {table} ADD COLUMN {column} {declaration};"
    ))
    .map_err(db_err)?;
    Ok(())
}

fn normalize_folder_visit_keys(tx: &rusqlite::Transaction<'_>) -> OnyxResult<()> {
    let legacy: Vec<(String, i64, i64)> = {
        let mut stmt = tx
            .prepare("SELECT path, visit_count, last_visited FROM folder_visits ORDER BY path")
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(db_err)?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row.map_err(db_err)?);
        }
        list
    };

    for (raw_key, visit_count, last_visited) in legacy {
        let display = normalize_display_path(Path::new(&raw_key));
        let key = normalize_tag_key(Path::new(&raw_key));
        if key == raw_key {
            tx.execute(
                "UPDATE folder_visits SET display_path = ?1 WHERE path = ?2 AND display_path = ''",
                params![display, raw_key],
            )
            .map_err(db_err)?;
            continue;
        }
        tx.execute(
            "INSERT INTO folder_visits (path, display_path, visit_count, last_visited)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                 display_path = CASE WHEN folder_visits.display_path = ''
                     THEN excluded.display_path
                     ELSE folder_visits.display_path END,
                 visit_count = folder_visits.visit_count + excluded.visit_count,
                 last_visited = MAX(folder_visits.last_visited, excluded.last_visited)",
            params![key, display, visit_count, last_visited],
        )
        .map_err(db_err)?;
        tx.execute(
            "DELETE FROM folder_visits WHERE path = ?1",
            params![raw_key],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

fn normalize_dir_metadata_keys(tx: &rusqlite::Transaction<'_>) -> OnyxResult<()> {
    let legacy: Vec<(String, i64, i64, Option<i64>, i64)> = {
        let mut stmt = tx
            .prepare(
                "SELECT path, entry_count, total_size, modified_at, updated_at FROM dir_metadata",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(db_err)?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row.map_err(db_err)?);
        }
        list
    };

    for (raw_key, entry_count, total_size, modified_at, updated_at) in legacy {
        let key = normalize_tag_key(Path::new(&raw_key));
        if key == raw_key {
            continue;
        }
        // Keep the freshest of the colliding rows.
        tx.execute(
            "INSERT INTO dir_metadata (path, entry_count, total_size, modified_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
                 entry_count = excluded.entry_count,
                 total_size = excluded.total_size,
                 modified_at = excluded.modified_at,
                 updated_at = excluded.updated_at
             WHERE excluded.updated_at >= dir_metadata.updated_at",
            params![key, entry_count, total_size, modified_at, updated_at],
        )
        .map_err(db_err)?;
        tx.execute("DELETE FROM dir_metadata WHERE path = ?1", params![raw_key])
            .map_err(db_err)?;
    }
    Ok(())
}

fn quarantine_corrupt_db(path: &Path) {
    let corrupt_backup = append_suffix(path, ".corrupt");
    let _ = fs::remove_file(&corrupt_backup);
    if fs::rename(path, &corrupt_backup).is_err() {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_file(append_suffix(path, "-wal"));
    let _ = fs::remove_file(append_suffix(path, "-shm"));
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Returns the case-folded key shared by every path-keyed table (`folder_visits`,
/// `dir_metadata` and `file_tags`), so one folder can never occupy two rows.
fn normalize_tag_key(path: &Path) -> String {
    let display = normalize_display_path(path);
    #[cfg(windows)]
    {
        display.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        display
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn row_to_folder_visit(row: &rusqlite::Row<'_>) -> rusqlite::Result<FolderVisit> {
    let key: String = row.get(0)?;
    let display: String = row.get(1)?;
    let visit_count: i64 = row.get(2)?;
    let last_visited: i64 = row.get(3)?;
    Ok(FolderVisit {
        path: PathBuf::from(if display.is_empty() { key } else { display }),
        visit_count: u64::try_from(visit_count).unwrap_or(0),
        last_visited,
    })
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn db_err(err: rusqlite::Error) -> OnyxError {
    OnyxError::Database {
        message: err.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn metadata_store_visits_and_dir_metadata() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("metadata.db");
        let store = MetadataStore::open(&db_path).unwrap();

        let p1 = PathBuf::from(r"C:\Projects");
        let p2 = PathBuf::from(r"D:\Onyx");

        let v1 = store.record_visit(&p1, 100).unwrap();
        assert_eq!(v1.visit_count, 1);
        let v1_again = store.record_visit(&p1, 200).unwrap();
        assert_eq!(v1_again.visit_count, 2);
        assert_eq!(v1_again.last_visited, 200);

        store.record_visit(&p2, 300).unwrap();

        let top = store.top_visited(5).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].path, p1);

        let recent = store.recent_visits(5).unwrap();
        assert_eq!(recent[0].path, p2);
        assert_eq!(store.get_visit(&p1).unwrap().unwrap().visit_count, 2);

        let meta = DirMetadataRecord {
            path: p2.clone(),
            entry_count: 42,
            total_size: 1024 * 1024,
            modified_at: Some(1_700_000_000),
            updated_at: 1_700_000_123,
        };
        store.upsert_dir_metadata(&meta).unwrap();
        assert_eq!(store.get_dir_metadata(&p2).unwrap(), Some(meta));
        assert!(store.delete_dir_metadata(&p2).unwrap());
        assert!(store.get_dir_metadata(&p2).unwrap().is_none());
    }

    #[test]
    fn corrupt_sqlite_db_is_recovered_safely() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("corrupt.db");
        fs::write(
            &db_path,
            b"this is definitely not a valid sqlite database file!",
        )
        .unwrap();

        let store = MetadataStore::open(&db_path).unwrap();
        let visit = store
            .record_visit(Path::new(r"C:\Recovered"), 1_700_000_000)
            .unwrap();
        assert_eq!(visit.visit_count, 1);
        assert_eq!(store.recent_visits(10).unwrap().len(), 1);
    }

    #[test]
    fn sqlite_page_cache_is_bounded() {
        let store = MetadataStore::open_in_memory().unwrap();
        let conn = store.conn.lock().unwrap();
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(cache_size, MAX_PAGE_CACHE_KIB);
    }

    #[test]
    fn file_tags_crud_batch_counts_and_rename() {
        let store = MetadataStore::open_in_memory().unwrap();
        let file_a = PathBuf::from(r"D:\Work\Alpha.rs");
        let file_a_case = PathBuf::from(r"d:\work\alpha.rs");
        let file_b = PathBuf::from(r"D:\Work\Beta.md");

        assert!(store.toggle_tag(&file_a, "red").unwrap());
        assert!(store.toggle_tag(&file_a, "blue").unwrap());
        assert!(store.toggle_tag(&file_b, "red").unwrap());

        assert_eq!(
            store.tags_for_path(&file_a_case).unwrap(),
            vec!["blue".to_string(), "red".to_string()]
        );

        let batch = store
            .tags_for_paths(&[file_a_case.clone(), file_b.clone()])
            .unwrap();
        assert_eq!(batch.get(&file_a_case).unwrap().len(), 2);
        assert_eq!(batch.get(&file_b).unwrap(), &vec!["red".to_string()]);

        let red_paths = store.paths_with_tag("red").unwrap();
        assert_eq!(red_paths.len(), 2);
        assert!(red_paths.contains(&file_a));
        assert!(red_paths.contains(&file_b));

        let counts = store.tag_counts().unwrap();
        assert_eq!(counts.get("red"), Some(&2));
        assert_eq!(counts.get("blue"), Some(&1));

        // Toggle removes when already set.
        assert!(!store.toggle_tag(&file_a_case, "red").unwrap());
        assert_eq!(
            store.tags_for_path(&file_a).unwrap(),
            vec!["blue".to_string()]
        );

        // Rename migrates remaining tags to new path.
        let file_a_renamed = PathBuf::from(r"D:\Work\Gamma.rs");
        store.rename_tagged_path(&file_a, &file_a_renamed).unwrap();
        assert!(store.tags_for_path(&file_a).unwrap().is_empty());
        assert_eq!(
            store.tags_for_path(&file_a_renamed).unwrap(),
            vec!["blue".to_string()]
        );

        store.clear_tags_for_path(&file_a_renamed).unwrap();
        assert!(store.tags_for_path(&file_a_renamed).unwrap().is_empty());
        store.shrink_memory();
    }

    fn row_count(store: &MetadataStore, table: &str) -> i64 {
        store
            .conn
            .lock()
            .unwrap()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[test]
    fn visits_and_dir_metadata_share_the_normalized_tag_key() {
        let store = MetadataStore::open_in_memory().unwrap();
        let plain = PathBuf::from(r"D:\Work\Alpha");
        let verbatim = PathBuf::from(r"\\?\D:\Work\Alpha");

        // Both spellings of one folder land on a single row.
        assert_eq!(store.record_visit(&plain, 100).unwrap().visit_count, 1);
        assert_eq!(store.record_visit(&verbatim, 200).unwrap().visit_count, 2);
        assert_eq!(store.get_visit(&verbatim).unwrap().unwrap().visit_count, 2);
        assert_eq!(row_count(&store, "folder_visits"), 1);
        assert_eq!(store.recent_visits(10).unwrap().len(), 1);
        assert_eq!(store.top_visited(10).unwrap().len(), 1);
        // The stored display path stays in the plain (non-verbatim) form.
        assert_eq!(store.recent_visits(1).unwrap()[0].path, plain);

        let record = DirMetadataRecord {
            path: verbatim.clone(),
            entry_count: 3,
            total_size: 4096,
            modified_at: Some(1_700_000_000),
            updated_at: 1_700_000_100,
        };
        store.upsert_dir_metadata(&record).unwrap();
        assert_eq!(row_count(&store, "dir_metadata"), 1);
        let fetched = store.get_dir_metadata(&plain).unwrap().unwrap();
        assert_eq!(fetched.entry_count, 3);
        assert_eq!(fetched.total_size, 4096);
        // Reads echo the requested path rather than the case-folded key.
        assert_eq!(fetched.path, plain);
        assert!(store.delete_dir_metadata(&verbatim).unwrap());
        assert_eq!(row_count(&store, "dir_metadata"), 0);
    }

    #[cfg(windows)]
    #[test]
    fn case_variant_paths_share_one_visit_and_dir_metadata_row() {
        let store = MetadataStore::open_in_memory().unwrap();
        let upper = PathBuf::from(r"D:\Work\Alpha");
        let lower = PathBuf::from(r"d:\work\alpha");

        assert_eq!(store.record_visit(&upper, 100).unwrap().visit_count, 1);
        assert_eq!(store.record_visit(&lower, 200).unwrap().visit_count, 2);
        assert_eq!(store.get_visit(&upper).unwrap().unwrap().visit_count, 2);
        assert_eq!(row_count(&store, "folder_visits"), 1);

        store
            .upsert_dir_metadata(&DirMetadataRecord {
                path: upper.clone(),
                entry_count: 7,
                total_size: 99,
                modified_at: None,
                updated_at: 1,
            })
            .unwrap();
        assert_eq!(
            store.get_dir_metadata(&lower).unwrap().unwrap().entry_count,
            7
        );
        assert_eq!(row_count(&store, "dir_metadata"), 1);
    }

    #[test]
    fn legacy_keys_are_migrated_on_open() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("legacy.db");
        {
            // Pre-normalization shape: raw keys, no `display_path`, no schema version.
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE folder_visits (
                     path TEXT PRIMARY KEY,
                     visit_count INTEGER NOT NULL,
                     last_visited INTEGER NOT NULL
                 );
                 CREATE TABLE dir_metadata (
                     path TEXT PRIMARY KEY,
                     entry_count INTEGER NOT NULL,
                     total_size INTEGER NOT NULL,
                     modified_at INTEGER,
                     updated_at INTEGER NOT NULL
                 );
                 INSERT INTO folder_visits (path, visit_count, last_visited)
                     VALUES ('\\\\?\\D:\\Work\\Alpha', 2, 100);
                 INSERT INTO folder_visits (path, visit_count, last_visited)
                     VALUES ('D:\\Work\\Alpha', 3, 200);
                 INSERT INTO folder_visits (path, visit_count, last_visited)
                     VALUES ('D:\\Other', 1, 50);
                 INSERT INTO dir_metadata (path, entry_count, total_size, modified_at, updated_at)
                     VALUES ('\\\\?\\D:\\Work\\Alpha', 4, 400, NULL, 10);",
            )
            .unwrap();
        }

        let store = MetadataStore::open(&db_path).unwrap();
        let visits = store.top_visited(10).unwrap();
        // The two spellings collapse into one merged row.
        assert_eq!(visits.len(), 2);
        let alpha = visits
            .iter()
            .find(|visit| visit.path.as_path() == Path::new(r"D:\Work\Alpha"))
            .unwrap();
        assert_eq!(alpha.visit_count, 5);
        assert_eq!(alpha.last_visited, 200);
        assert!(
            visits
                .iter()
                .any(|visit| visit.path.as_path() == Path::new(r"D:\Other"))
        );

        let metadata = store
            .get_dir_metadata(Path::new(r"D:\Work\Alpha"))
            .unwrap()
            .unwrap();
        assert_eq!(metadata.total_size, 400);
        assert_eq!(row_count(&store, "dir_metadata"), 1);

        let version: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, NORMALIZED_PATH_KEYS_VERSION);
        drop(store);

        // Re-opening an already migrated database must not double-count or move anything.
        let reopened = MetadataStore::open(&db_path).unwrap();
        let visits = reopened.top_visited(10).unwrap();
        assert_eq!(visits.len(), 2);
        assert_eq!(
            visits
                .iter()
                .find(|visit| visit.path.as_path() == Path::new(r"D:\Work\Alpha"))
                .unwrap()
                .visit_count,
            5
        );
        assert_eq!(row_count(&reopened, "dir_metadata"), 1);
    }

    #[test]
    fn renaming_a_folder_moves_tags_of_contained_items() {
        let store = MetadataStore::open_in_memory().unwrap();
        let parent = PathBuf::from(r"D:\Work\Project");
        let child = PathBuf::from(r"D:\Work\Project\src\main.rs");
        let grandchild = PathBuf::from(r"D:\Work\Project\src\deep\mod.rs");
        let sibling = PathBuf::from(r"D:\Work\Project2\other.rs");

        assert!(store.toggle_tag(&parent, "red").unwrap());
        assert!(store.toggle_tag(&child, "blue").unwrap());
        assert!(store.toggle_tag(&grandchild, "green").unwrap());
        assert!(store.toggle_tag(&sibling, "red").unwrap());

        store
            .rename_tagged_path(&parent, Path::new(r"D:\Work\Renamed"))
            .unwrap();

        assert!(store.tags_for_path(&parent).unwrap().is_empty());
        assert!(store.tags_for_path(&child).unwrap().is_empty());
        assert!(store.tags_for_path(&grandchild).unwrap().is_empty());
        assert_eq!(
            store.tags_for_path(Path::new(r"D:\Work\Renamed")).unwrap(),
            vec!["red".to_string()]
        );
        assert_eq!(
            store
                .tags_for_path(Path::new(r"D:\Work\Renamed\src\main.rs"))
                .unwrap(),
            vec!["blue".to_string()]
        );
        assert_eq!(
            store
                .tags_for_path(Path::new(r"D:\Work\Renamed\src\deep\mod.rs"))
                .unwrap(),
            vec!["green".to_string()]
        );
        // Paths that merely share a textual prefix are untouched.
        assert_eq!(
            store.tags_for_path(&sibling).unwrap(),
            vec!["red".to_string()]
        );
        assert_eq!(
            store.paths_with_tag("blue").unwrap(),
            vec![PathBuf::from(r"D:\Work\Renamed\src\main.rs")]
        );
    }

    #[test]
    fn renaming_a_folder_into_its_own_subfolder_moves_each_row_once() {
        let store = MetadataStore::open_in_memory().unwrap();
        let parent = PathBuf::from(r"D:\Work\Project");
        let child = PathBuf::from(r"D:\Work\Project\a.txt");
        assert!(store.toggle_tag(&parent, "red").unwrap());
        assert!(store.toggle_tag(&child, "red").unwrap());

        store
            .rename_tagged_path(&parent, Path::new(r"D:\Work\Project\Old"))
            .unwrap();

        assert_eq!(store.paths_with_tag("red").unwrap().len(), 2);
        assert_eq!(
            store
                .tags_for_path(Path::new(r"D:\Work\Project\Old"))
                .unwrap(),
            vec!["red".to_string()]
        );
        assert_eq!(
            store
                .tags_for_path(Path::new(r"D:\Work\Project\Old\a.txt"))
                .unwrap(),
            vec!["red".to_string()]
        );
    }
}
