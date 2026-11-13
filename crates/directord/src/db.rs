//! The daemon's only store: one SQLite file in WAL mode.

use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;

/// Schema migrations, applied in order; `PRAGMA user_version` counts how many have run.
/// Append only: never edit or reorder an entry once it has shipped.
const MIGRATIONS: &[&str] = &[
    // 1
    "CREATE TABLE projects (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;",
    // 2: the Director's transcript. The CHECK ties each kind to the columns it may use, so a row
    // that breaks the shape is rejected here, not discovered later when it is read back.
    // `tool_calls` and `reasoning_details` hold JSON arrays (assistant rows only).
    "CREATE TABLE chat_entries (
        id                INTEGER PRIMARY KEY,
        kind              TEXT NOT NULL,
        text              TEXT,
        tool_calls        TEXT,
        reasoning_details TEXT,
        tool_call_id      TEXT,
        tool_name         TEXT,
        is_error          INTEGER,
        model             TEXT,
        cost_nanos        INTEGER,
        prompt_tokens     INTEGER,
        completion_tokens INTEGER,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        CHECK (CASE kind
            WHEN 'user' THEN text IS NOT NULL
                AND tool_calls IS NULL AND reasoning_details IS NULL AND tool_call_id IS NULL
                AND tool_name IS NULL AND is_error IS NULL AND model IS NULL
                AND cost_nanos IS NULL AND prompt_tokens IS NULL AND completion_tokens IS NULL
            WHEN 'notice' THEN text IS NOT NULL
                AND tool_calls IS NULL AND reasoning_details IS NULL AND tool_call_id IS NULL
                AND tool_name IS NULL AND is_error IS NULL AND model IS NULL
                AND cost_nanos IS NULL AND prompt_tokens IS NULL AND completion_tokens IS NULL
            WHEN 'assistant' THEN model IS NOT NULL
                AND tool_calls IS NOT NULL AND json_valid(tool_calls)
                AND json_type(tool_calls) = 'array'
                AND (reasoning_details IS NULL
                     OR (json_valid(reasoning_details) AND json_type(reasoning_details) = 'array'))
                AND tool_call_id IS NULL AND tool_name IS NULL AND is_error IS NULL
                AND (cost_nanos IS NULL OR cost_nanos >= 0)
                AND (prompt_tokens IS NULL OR prompt_tokens >= 0)
                AND (completion_tokens IS NULL OR completion_tokens >= 0)
            WHEN 'tool_result' THEN text IS NOT NULL
                AND tool_call_id IS NOT NULL AND tool_name IS NOT NULL
                AND is_error IS NOT NULL AND is_error IN (0, 1)
                AND tool_calls IS NULL AND reasoning_details IS NULL AND model IS NULL
                AND cost_nanos IS NULL AND prompt_tokens IS NULL AND completion_tokens IS NULL
            ELSE 0
        END)
    ) STRICT;",
    // 3: accounts and their logins (signed-in browsers). `email` is trimmed and lowercased by the
    // daemon; `password_hash` is an Argon2id PHC string. A login's cookie token is never stored,
    // only its hex SHA-256, so a copy of this file can't be replayed as cookies.
    "CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        email         TEXT NOT NULL UNIQUE,
        name          TEXT NOT NULL,
        password_hash TEXT NOT NULL,
        created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE TABLE logins (
        id           INTEGER PRIMARY KEY,
        user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        token_hash   TEXT NOT NULL UNIQUE,
        user_agent   TEXT,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        expires_at   TEXT NOT NULL
    ) STRICT;
    CREATE INDEX logins_by_user ON logins(user_id);",
];

/// The schema version this build writes: the number of migrations.
const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Shared handle to the database. Clones are cheap and all use the same connection.
///
/// One connection serializes every query. That is plenty for one box running a few dozen
/// agents; move to a pool with separate read connections if lock waits show up in traces.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    /// Opens the database at `path`, creating it if needed, and applies pending migrations.
    /// Fails if WAL mode is unavailable (e.g. a network filesystem) or if the file was
    /// migrated by a newer build than this one.
    pub fn open(path: &Path) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let conn = Connection::open(path)?;
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if mode != "wal" {
            return Err(format!("SQLite could not enable WAL mode (got {mode:?})").into());
        }
        // `synchronous` stays at its FULL default: a committed transaction must survive power
        // loss, because redoing agent work costs money.
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, Box<dyn Error + Send + Sync>> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, Box<dyn Error + Send + Sync>> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    /// Runs `f` with the connection on a blocking thread, so disk I/O never stalls the async
    /// runtime. Panics if an earlier `f` panicked while holding the connection.
    pub async fn call<T, F>(&self, f: F) -> rusqlite::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || {
            let mut conn = conn
                .lock()
                .expect("an earlier query panicked while holding the connection");
            f(&mut conn)
        })
        .await
        .expect("database task panicked")
    }
}

fn migrate(conn: &mut Connection) -> Result<(), Box<dyn Error + Send + Sync>> {
    let tx = conn.transaction()?;
    let applied: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if applied > SCHEMA_VERSION {
        return Err(format!(
            "database schema is at version {applied}, newer than this build's {SCHEMA_VERSION}; \
             refusing to run an older build against it"
        )
        .into());
    }
    for (version, sql) in (1..=SCHEMA_VERSION).zip(MIGRATIONS) {
        if version > applied {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", version)?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_survives_reopen_and_migrations_run_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");

        let db = Db::open(&path).unwrap();
        let conn = db.0.lock().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('kept')", [])
            .unwrap();
        drop(conn);
        drop(db);

        let db = Db::open(&path).unwrap();
        let conn = db.0.lock().unwrap();
        let names: Vec<String> = conn
            .prepare("SELECT name FROM projects")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(names, ["kept"]);
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn refuses_a_database_from_a_newer_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        drop(conn);

        assert!(Db::open(&path).is_err());
    }
}
