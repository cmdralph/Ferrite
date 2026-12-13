//! `localStorage` (HTML §12.2.2): the process-wide local storage service,
//! persisted in SQLite.
//!
//! Storage §4.3 "local storage shed": one bottle map per storage key
//! (Ferrite keys by serialized origin), shared by every document of that
//! origin in every tab. Areas are loaded lazily on first use and cached;
//! every change is written through to the database in its own transaction
//! before the call returns, so a browser crash loses at most the in-flight
//! change. The database runs in WAL mode with `synchronous = NORMAL`
//! (consistent after power loss, possibly missing the last commits), which
//! keeps a write to one fsync-free append.
//!
//! Robustness: a database that cannot be opened, is corrupt, or carries a
//! newer schema is logged and replaced by an empty in-memory store (the file
//! is left untouched). Later I/O failures are logged and the in-memory
//! change is kept, so pages keep working for the rest of the session.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::Connection;

use crate::area::{StorageArea, StorageChange, StorageError};

/// The schema version stored in `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 1;

/// Version 1 schema: one row per (origin, key); `seq` orders an origin's
/// keys by first insertion (`key(n)` order survives restarts).
const SCHEMA_V1: &str = "
    CREATE TABLE IF NOT EXISTS local_storage (
        origin TEXT NOT NULL,
        key    TEXT NOT NULL,
        value  TEXT NOT NULL,
        seq    INTEGER NOT NULL,
        PRIMARY KEY (origin, key)
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS local_storage_order ON local_storage (origin, seq);
";

const SELECT_AREA: &str = "SELECT key, value FROM local_storage WHERE origin = ?1 ORDER BY seq";

const UPSERT: &str = "
    INSERT INTO local_storage (origin, key, value, seq)
    VALUES (?1, ?2, ?3,
            (SELECT COALESCE(MAX(seq), 0) + 1 FROM local_storage WHERE origin = ?1))
    ON CONFLICT (origin, key) DO UPDATE SET value = excluded.value";

const DELETE_KEY: &str = "DELETE FROM local_storage WHERE origin = ?1 AND key = ?2";

const DELETE_ORIGIN: &str = "DELETE FROM local_storage WHERE origin = ?1";

/// How long a write waits for another process holding the database lock.
/// Writes happen on tab threads, so the wait is short: a write that cannot
/// get the lock in time is kept in memory only (and logged).
const BUSY_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, thiserror::Error)]
enum OpenError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("database schema version {0} is newer than supported version {SCHEMA_VERSION}")]
    NewerSchema(i64),
}

struct Inner {
    /// `None` for in-memory stores (private windows, tests, recovery).
    db: Option<Connection>,
    /// Loaded areas by serialized origin.
    areas: HashMap<String, StorageArea>,
}

/// Handle to the local storage service. Cheap to clone; all clones share
/// the same areas and database, from any thread.
#[derive(Clone)]
pub struct LocalStorage {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for LocalStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStorage")
            .field("persistent", &self.is_persistent())
            .finish_non_exhaustive()
    }
}

impl LocalStorage {
    /// Open (creating if needed) the database at `path`. Never fails: an
    /// unusable database is logged and an empty in-memory store is used.
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let db = match open_db(path) {
            Ok(conn) => Some(conn),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "localStorage database unusable; using an empty in-memory store"
                );
                None
            }
        };
        Self::with_db(db)
    }

    /// A store that lives only in memory (private browsing, tests).
    pub fn open_in_memory() -> Self {
        Self::with_db(None)
    }

    fn with_db(db: Option<Connection>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                db,
                areas: HashMap::new(),
            })),
        }
    }

    /// True if changes are written to a database file.
    pub fn is_persistent(&self) -> bool {
        self.lock().db.is_some()
    }

    /// A poisoned lock only means another thread panicked mid-operation;
    /// every operation leaves `Inner` consistent before it can panic, so
    /// the state is still usable.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` on the origin's area, loading it first if needed.
    fn with_area<R>(&self, origin: &str, f: impl FnOnce(&mut StorageArea) -> R) -> R {
        f(load_into(&mut self.lock(), origin))
    }

    /// HTML §12.2.1 `getItem()`.
    pub fn get(&self, origin: &str, key: &str) -> Option<String> {
        self.with_area(origin, |a| a.get(key).map(str::to_owned))
    }

    /// HTML §12.2.1 `setItem()`: `Ok(None)` when the key already held
    /// `value`; [`StorageError::QuotaExceeded`] (nothing changed) when the
    /// origin's area would exceed its quota.
    pub fn set(
        &self,
        origin: &str,
        key: &str,
        value: &str,
    ) -> Result<Option<StorageChange>, StorageError> {
        // Hold the lock across the in-memory change and the write so that
        // concurrent writers reach the database in the same order as the cache.
        let mut guard = self.lock();
        let change = load_into(&mut guard, origin).set(key, value)?;
        if change.is_some() {
            write_through(&mut guard, "setItem", |conn| {
                conn.prepare_cached(UPSERT)?
                    .execute((origin, key, value))
                    .map(drop)
            });
        }
        Ok(change)
    }

    /// HTML §12.2.1 `removeItem()`: `None` if the key was absent.
    pub fn remove(&self, origin: &str, key: &str) -> Option<StorageChange> {
        let mut guard = self.lock();
        let change = load_into(&mut guard, origin).remove(key);
        if change.is_some() {
            write_through(&mut guard, "removeItem", |conn| {
                conn.prepare_cached(DELETE_KEY)?
                    .execute((origin, key))
                    .map(drop)
            });
        }
        change
    }

    /// HTML §12.2.1 `clear()`: `None` if the area was already empty.
    pub fn clear(&self, origin: &str) -> Option<StorageChange> {
        let mut guard = self.lock();
        let change = load_into(&mut guard, origin).clear();
        if change.is_some() {
            write_through(&mut guard, "clear", |conn| {
                conn.prepare_cached(DELETE_ORIGIN)?
                    .execute((origin,))
                    .map(drop)
            });
        }
        change
    }

    /// HTML §12.2.1 `length`.
    pub fn len(&self, origin: &str) -> usize {
        self.with_area(origin, |a| a.len())
    }

    /// HTML §12.2.1 `key(index)`.
    pub fn key(&self, origin: &str, index: usize) -> Option<String> {
        self.with_area(origin, |a| a.key(index).map(str::to_owned))
    }

    /// The origin's keys in order (supported property names).
    pub fn keys(&self, origin: &str) -> Vec<String> {
        self.with_area(origin, |a| a.keys().map(str::to_owned).collect())
    }

    /// UTF-16 code units the origin uses (against
    /// [`crate::QUOTA_CODE_UNITS`]).
    pub fn usage(&self, origin: &str) -> usize {
        self.with_area(origin, |a| a.usage())
    }
}

/// Ensure the origin's area is cached and return it.
fn load_into<'a>(inner: &'a mut Inner, origin: &str) -> &'a mut StorageArea {
    let Inner { db, areas } = inner;
    if !areas.contains_key(origin) {
        let area = db
            .as_ref()
            .map(|conn| load_area(conn, origin))
            .unwrap_or_default();
        areas.insert(origin.to_owned(), area);
    }
    areas.entry(origin.to_owned()).or_default()
}

/// Write a change through in a transaction, logging failures.
fn write_through(
    inner: &mut Inner,
    op: &str,
    write: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) {
    let Some(conn) = inner.db.as_mut() else {
        return;
    };
    let result = conn.transaction().and_then(|tx| {
        write(&tx)?;
        tx.commit()
    });
    if let Err(err) = result {
        tracing::warn!(op, error = %err, "localStorage write failed; change kept in memory only");
    }
}

/// Open the database file and bring its schema to [`SCHEMA_VERSION`].
fn open_db(path: &Path) -> Result<Connection, OpenError> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Reading the header fails here for files that are not SQLite databases.
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    // Only switch journal modes on a database we understand; a file with a
    // newer schema must not be modified.
    if version <= SCHEMA_VERSION {
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    match version {
        0 => {
            let tx = conn.transaction()?;
            tx.execute_batch(SCHEMA_V1)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            tx.commit()?;
        }
        SCHEMA_VERSION => {}
        newer => return Err(OpenError::NewerSchema(newer)),
    }
    // Catch damaged tables now rather than on first use.
    conn.query_row("SELECT COUNT(*) FROM local_storage", [], |row| {
        row.get::<_, i64>(0)
    })?;
    Ok(conn)
}

/// Load one origin's area. Rows that cannot be decoded (non-UTF-8 text,
/// NULLs from a damaged file) are skipped; a failing query yields whatever
/// was read so far. Both are logged.
fn load_area(conn: &Connection, origin: &str) -> StorageArea {
    let mut area = StorageArea::new();
    let result = conn.prepare_cached(SELECT_AREA).and_then(|mut stmt| {
        let rows = stmt.query_map([origin], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            match row {
                Ok((key, value)) => area.load_entry(key, value),
                Err(
                    err @ (rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::Utf8Error(..)
                    | rusqlite::Error::InvalidColumnType(..)),
                ) => {
                    tracing::warn!(origin, error = %err, "skipping undecodable localStorage row");
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    });
    if let Err(err) = result {
        tracing::warn!(origin, error = %err, "localStorage area could not be fully loaded");
    }
    area
}
