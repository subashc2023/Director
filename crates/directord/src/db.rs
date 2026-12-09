//! The daemon's only store: one SQLite file in WAL mode.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension};

use crate::poison::exit_on_poison;

/// The schema the 67 numbered migrations before it made (`plans/collapse-migrations.md`): each
/// object's SQL as SQLite stored it, in the order to make them. A new database gets it and is then
/// at version 67. Never edit it: the server's database was made by those migrations, and a new one
/// must come out the same, row for row. The old migrations are in db.rs at
/// director-0.1.0-7ef1364a16 and earlier.
const BASELINE: &str = include_str!("db/baseline.sql");

/// The version a database is at once it has the baseline.
const BASELINE_VERSION: i64 = 67;

/// The last release with the migrations before the baseline. It brings an older database to 67.
const LAST_RELEASE_BEFORE_BASELINE: &str = "director-0.1.0-7ef1364a16";

/// Schema migrations after the baseline, applied in order and numbered from 68; `PRAGMA
/// user_version` counts on from the baseline's 67. Append only: never edit or reorder an entry
/// once it has shipped.
const MIGRATIONS: &[&str] = &[
    // 68: the summarizer's label for each long message a user typed (`plans/summaries.md`).
    // `summary` is NULL while it has failed; `attempts`, `error` and `retry_at` say how often, why
    // and when to try again. `model` is the `provider:model` of the last call made for it.
    // `retry_at` is NULL once it has a label or was given up on. Gone with its entry.
    "CREATE TABLE summaries (
        entry_id    INTEGER PRIMARY KEY REFERENCES chat_entries(id) ON DELETE CASCADE,
        summary     TEXT CHECK (summary IS NULL OR length(summary) BETWEEN 1 AND 60),
        model       TEXT NOT NULL,
        attempts    INTEGER NOT NULL CHECK (attempts >= 1),
        error       TEXT,
        retry_at    TEXT,
        updated_at  TEXT NOT NULL
    ) STRICT;",
    // 69: spend by chat and time (`plans/read-connections.md`). The two kinds of entry that hold
    // a cost, so the ledger reads only its window's calls and a budget only a tree's calls, not
    // every entry; and each chat's reviews by time.
    "CREATE INDEX chat_entries_spend ON chat_entries (session_id, created_at)
         WHERE kind IN ('assistant', 'compaction');
     CREATE INDEX tool_reviews_by_session ON tool_reviews (session_id, created_at);",
    // 70: ranked search of the wiki (`plans/wiki-search-and-links.md`). An FTS5 index of the live
    // pages, its team a column a query can name (`t` and the id, a word no page's text is likely
    // to hold, unlike a bare number), so it reads one team's hits. Its content is a view of the
    // live pages, since a deleted page keeps its row with `text` NULL: the index matches its
    // content row for row, as FTS5's integrity check and `rebuild` need. Triggers keep it,
    // cascades included; an update of `revision_bytes` leaves it be. `wiki_terms` is its
    // vocabulary, for the closest word to a misspelled one. Filled from the pages there are.
    "CREATE VIEW wiki_live AS
         SELECT id, 't' || team_id AS team, path, text FROM wiki_pages WHERE text IS NOT NULL;
     CREATE VIRTUAL TABLE wiki_fts USING fts5(team, path, text, content = 'wiki_live',
         content_rowid = 'id', tokenize = 'porter unicode61 remove_diacritics 2');
     CREATE VIRTUAL TABLE wiki_terms USING fts5vocab(wiki_fts, 'row');
     CREATE TRIGGER wiki_fts_insert AFTER INSERT ON wiki_pages WHEN NEW.text IS NOT NULL
     BEGIN
         INSERT INTO wiki_fts (rowid, team, path, text)
         VALUES (NEW.id, 't' || NEW.team_id, NEW.path, NEW.text);
     END;
     CREATE TRIGGER wiki_fts_update AFTER UPDATE OF team_id, path, text ON wiki_pages
     BEGIN
         INSERT INTO wiki_fts (wiki_fts, rowid, team, path, text)
         SELECT 'delete', OLD.id, 't' || OLD.team_id, OLD.path, OLD.text WHERE OLD.text IS NOT NULL;
         INSERT INTO wiki_fts (rowid, team, path, text)
         SELECT NEW.id, 't' || NEW.team_id, NEW.path, NEW.text WHERE NEW.text IS NOT NULL;
     END;
     CREATE TRIGGER wiki_fts_delete AFTER DELETE ON wiki_pages WHEN OLD.text IS NOT NULL
     BEGIN
         INSERT INTO wiki_fts (wiki_fts, rowid, team, path, text)
         VALUES ('delete', OLD.id, 't' || OLD.team_id, OLD.path, OLD.text);
     END;
     INSERT INTO wiki_fts (wiki_fts) VALUES ('rebuild');",
    // 71: links between wiki pages (`plans/wiki-search-and-links.md`): each live page's
    // `[[path]]` targets, by path, since a link may lead to a page that doesn't exist yet. Kept by
    // `wiki::write`; filled by `BACKFILLS`, since SQL can't read links out of a page. Gone with
    // its page.
    "CREATE TABLE wiki_links (
        page_id INTEGER NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
        target  TEXT NOT NULL CHECK (length(target) BETWEEN 1 AND 200),
        PRIMARY KEY (page_id, target)
    ) STRICT, WITHOUT ROWID;
     CREATE INDEX wiki_links_to ON wiki_links (target, page_id);",
    // 72: memory from past chats (`plans/memory-from-chats.md`). `memory_runs` is each chat's
    // run: `through_id` the head it last read (NULL: none yet); `attempts`, `error` and
    // `retry_at` how often, why and when it's tried again, `retry_at` NULL while it waits for the
    // chat's next entry. Gone with its chat. `director_settings.memory` turns it off for an
    // account; `memory_from` is when it came, so a chat with no message from the user since
    // waits for Remember past chats (NULL: none waits). Every account there is gets a row, so
    // its older chats wait; a later account's row is made with NULL.
    "CREATE TABLE memory_runs (
        session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
        through_id INTEGER CHECK (through_id IS NULL OR through_id > 0),
        attempts   INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
        error      TEXT,
        retry_at   TEXT,
        updated_at TEXT NOT NULL
    ) STRICT;
     ALTER TABLE director_settings ADD COLUMN memory INTEGER NOT NULL DEFAULT 1
         CHECK (memory IN (0, 1));
     ALTER TABLE director_settings ADD COLUMN memory_from TEXT;
     INSERT INTO director_settings (user_id) SELECT id FROM users WHERE true ON CONFLICT DO NOTHING;
     UPDATE director_settings SET memory_from = strftime('%Y-%m-%dT%H:%M:%fZ', 'now');",
    // 73: memory from Claude Code's and Codex's transcripts on a machine (the same plan's Phase
    // 2). `memory_imports` is an import: its chat, which holds its spend, budget and notices and
    // which it goes with; the machine it reads; `error` and `retry_at` while it waits; and
    // `ended_at` once every transcript was read. `memory_transcripts` is how far each transcript
    // on a machine was read: `next_line`, and `modified`, the file's last change (seconds since
    // 1970) once it was read to its end, so a later import reads only what's new. Gone with its
    // machine.
    "CREATE TABLE memory_imports (
        session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
        machine_id INTEGER NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
        error      TEXT,
        retry_at   TEXT,
        ended_at   TEXT,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
     CREATE INDEX memory_imports_by_machine ON memory_imports (machine_id);
     CREATE TABLE memory_transcripts (
        machine_id INTEGER NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
        path       TEXT NOT NULL,
        next_line  INTEGER NOT NULL CHECK (next_line >= 0),
        modified   INTEGER CHECK (modified IS NULL OR modified >= 0),
        updated_at TEXT NOT NULL,
        PRIMARY KEY (machine_id, path)
    ) STRICT, WITHOUT ROWID;",
    // 74: sharing a chat with its team (`plans/chat-sharing.md`). `shared_at` is when its owner
    // shared it, on a chat nobody hired only: its hires are read through it. A move to another
    // team ends it, however the chat moved (a setting, or its team deleted). The index is the
    // shared chats by team, which a viewer's list reads.
    "ALTER TABLE chat_sessions ADD COLUMN shared_at TEXT
         CHECK (shared_at IS NULL OR parent_id IS NULL);
     CREATE INDEX chat_sessions_shared ON chat_sessions (team_id) WHERE shared_at IS NOT NULL;
     CREATE TRIGGER chat_sessions_unshare AFTER UPDATE OF team_id ON chat_sessions
         WHEN NEW.shared_at IS NOT NULL AND NEW.team_id IS NOT OLD.team_id
     BEGIN
         UPDATE chat_sessions SET shared_at = NULL WHERE id = NEW.id;
     END;",
    // 75: the user's rules for every agent in a chat's tree, word for word
    // (`plans/tree-rules.md`), on a chat nobody hired only: each agent in its tree is told them
    // in its system prompt.
    "ALTER TABLE chat_sessions ADD COLUMN rules TEXT
         CHECK (rules IS NULL OR (parent_id IS NULL AND length(rules) BETWEEN 1 AND 4000));",
    // 76: the context size in tokens at which an account's chats compact by themselves, besides
    // the share of the window (`plans/compact-at-tokens.md`); the most, 10M, leaves the share
    // to decide.
    "ALTER TABLE director_settings ADD COLUMN context_compact_tokens INTEGER NOT NULL
         DEFAULT 10000000 CHECK (context_compact_tokens BETWEEN 50000 AND 10000000);",
    // 77: the budget a hire was told it had spent most of, on the tool result the note ended
    // (`plans/eval-leftovers.md`, 1): it is told once per budget, and again after a raise.
    "ALTER TABLE chat_entries ADD COLUMN budget_note_nanos INTEGER
         CHECK (budget_note_nanos IS NULL
                OR (kind = 'tool_result' AND budget_note_nanos > 0));",
    // 78: a random id this server makes once, which with a chat's id names the chat's scratch
    // folder on its machine (`sessions::Settings::scratch`), so two servers' chats on one machine
    // (a test's, an eval's) never share one (`plans/eval-leftovers.md`, 6).
    "CREATE TABLE this_server (
         id        INTEGER PRIMARY KEY CHECK (id = 1),
         random_id TEXT NOT NULL CHECK (length(random_id) = 12)
     ) STRICT;
     INSERT INTO this_server (id, random_id) VALUES (1, lower(hex(randomblob(6))));",
    // 79: the reply shown to the user as the end of the work (`plans/shared-pages.md`, 1): in a
    // chat nobody hired, a reply that ended its turn with nothing in the chat's tree still
    // working or waiting. Set as it's stored, so the chat shows it whatever started the turn.
    "ALTER TABLE chat_entries ADD COLUMN to_user INTEGER
         CHECK (to_user IS NULL OR (to_user = 1 AND kind = 'assistant'));",
    // 80: the rules hold the user's decisions too, so they may be 8,000 characters, not 4,000
    // (`plans/shared-pages.md`, 2). A column's CHECK can't change in place: the rules move to a
    // new column with the new one, which takes the old one's name.
    "ALTER TABLE chat_sessions ADD COLUMN rules_8k TEXT
         CHECK (rules_8k IS NULL OR (parent_id IS NULL AND length(rules_8k) BETWEEN 1 AND 8000));
     UPDATE chat_sessions SET rules_8k = rules WHERE rules IS NOT NULL;
     ALTER TABLE chat_sessions DROP COLUMN rules;
     ALTER TABLE chat_sessions RENAME COLUMN rules_8k TO rules;",
    // 81: the wiki pages a hire follows, by path (`plans/shared-pages.md`, 4): the links of the
    // newest brief that had any, which its prompt tells whole.
    "ALTER TABLE chat_sessions ADD COLUMN pages TEXT NOT NULL DEFAULT '[]'
         CHECK (json_valid(pages) AND json_type(pages) = 'array');",
    // 82: a timer may wait on a page of its chat's team's wiki (`plans/shared-pages.md`, 5): a
    // write to the page by anyone else fires it, telling what changed (`changed`); `due_at`
    // stays its deadline.
    "ALTER TABLE chat_timers ADD COLUMN page TEXT
         CHECK (page IS NULL OR length(page) BETWEEN 1 AND 200);
     ALTER TABLE chat_timers ADD COLUMN changed TEXT CHECK (changed IS NULL OR page IS NOT NULL);",
    // 83: a hire's question for its hirer (`hirer_ask`, `plans/reports-together.md`, 2), kept
    // until its next report, which begins with it and wakes the hirer at once.
    "ALTER TABLE chat_sessions ADD COLUMN asks_hirer TEXT
         CHECK (asks_hirer IS NULL
                OR (parent_id IS NOT NULL AND length(asks_hirer) BETWEEN 1 AND 4000));",
    // 84: a team's pool (`plans/work-queue.md`, 1): what was put in it (`pool_entries`) less
    // what the team's calls cost since, which the triggers add up as each cost is stored, so a
    // check before a call reads one row. A team starts with the most its members had as an
    // allowance, or $5; a new team with $5. Costs are never changed once stored.
    "CREATE TABLE pools (
         team_id     INTEGER PRIMARY KEY REFERENCES teams(id) ON DELETE CASCADE,
         spent_nanos INTEGER NOT NULL DEFAULT 0 CHECK (spent_nanos >= 0)
     ) STRICT;
     CREATE TABLE pool_entries (
         id           INTEGER PRIMARY KEY,
         team_id      INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         amount_nanos INTEGER NOT NULL CHECK (amount_nanos > 0),
         kind         TEXT NOT NULL CHECK (kind IN ('start', 'added', 'refill')),
         user_id      INTEGER REFERENCES users(id) ON DELETE SET NULL,
         created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
     ) STRICT;
     CREATE INDEX pool_entries_by_team ON pool_entries (team_id, id);
     INSERT INTO pools (team_id) SELECT id FROM teams;
     INSERT INTO pool_entries (team_id, amount_nanos, kind)
         SELECT t.id,
                COALESCE((SELECT MAX(d.allowance_nanos) FROM team_members m
                          JOIN director_settings d ON d.user_id = m.user_id
                          WHERE m.team_id = t.id), 5000000000),
                'start'
         FROM teams t;
     CREATE TRIGGER teams_have_a_pool AFTER INSERT ON teams BEGIN
         INSERT INTO pools (team_id) VALUES (NEW.id);
         INSERT INTO pool_entries (team_id, amount_nanos, kind) VALUES (NEW.id, 5000000000, 'start');
     END;
     CREATE TRIGGER chat_entries_draw_on_the_pool AFTER INSERT ON chat_entries
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
     END;
     CREATE TRIGGER tool_reviews_draw_on_the_pool AFTER INSERT ON tool_reviews
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
     END;
     CREATE TRIGGER tool_spend_draws_on_the_pool AFTER INSERT ON tool_spend
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
     END;",
    // 85: a pool's most an hour (`plans/work-queue.md`, 1): what a team's calls cost in each
    // clock hour (UTC, `pool_hours`, kept a day), added up by the triggers as costs are stored;
    // past `hourly_nanos` ($5 unless set), paid calls wait for the next hour, or until someone
    // says go on for this one (`go_on_hour`). `pool_waits`: the chats paused for the pool, which
    // go on by themselves once it has room again.
    "CREATE TABLE pool_waits (
         session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
         since      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
     ) STRICT;
     ALTER TABLE pools ADD COLUMN hourly_nanos INTEGER NOT NULL DEFAULT 5000000000
         CHECK (hourly_nanos > 0);
     ALTER TABLE pools ADD COLUMN go_on_hour TEXT;
     CREATE TABLE pool_hours (
         team_id     INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         hour        TEXT NOT NULL,
         spent_nanos INTEGER NOT NULL CHECK (spent_nanos >= 0),
         PRIMARY KEY (team_id, hour)
     ) STRICT;
     DROP TRIGGER chat_entries_draw_on_the_pool;
     DROP TRIGGER tool_reviews_draw_on_the_pool;
     DROP TRIGGER tool_spend_draws_on_the_pool;
     CREATE TRIGGER chat_entries_draw_on_the_pool AFTER INSERT ON chat_entries
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
         INSERT INTO pool_hours (team_id, hour, spent_nanos)
             VALUES (NEW.team_id, strftime('%Y-%m-%dT%H', 'now'), NEW.cost_nanos)
             ON CONFLICT DO UPDATE SET spent_nanos = spent_nanos + excluded.spent_nanos;
         DELETE FROM pool_hours
             WHERE team_id = NEW.team_id AND hour < strftime('%Y-%m-%dT%H', 'now', '-1 day');
     END;
     CREATE TRIGGER tool_reviews_draw_on_the_pool AFTER INSERT ON tool_reviews
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
         INSERT INTO pool_hours (team_id, hour, spent_nanos)
             VALUES (NEW.team_id, strftime('%Y-%m-%dT%H', 'now'), NEW.cost_nanos)
             ON CONFLICT DO UPDATE SET spent_nanos = spent_nanos + excluded.spent_nanos;
     END;
     CREATE TRIGGER tool_spend_draws_on_the_pool AFTER INSERT ON tool_spend
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE pools SET spent_nanos = spent_nanos + NEW.cost_nanos WHERE team_id = NEW.team_id;
         INSERT INTO pool_hours (team_id, hour, spent_nanos)
             VALUES (NEW.team_id, strftime('%Y-%m-%dT%H', 'now'), NEW.cost_nanos)
             ON CONFLICT DO UPDATE SET spent_nanos = spent_nanos + excluded.spent_nanos;
     END;",
    // 86: a pool's weekly top-up (`plans/work-queue.md`, 1): in the first minute the server runs
    // each week (from Monday, UTC), money is put in to bring the pool back to `refill_to_nanos`;
    // `refilled_week` is the week it last did, as `strftime('%Y-%W')` gives it.
    "ALTER TABLE pools ADD COLUMN refill_to_nanos INTEGER
         CHECK (refill_to_nanos IS NULL OR refill_to_nanos > 0);
     ALTER TABLE pools ADD COLUMN refilled_week TEXT;",
    // 87: tickets (`plans/work-queue.md`, 2): packets of work a team's account adds, by hand or
    // through its agents, that wait until the machines they need are free, then run as a new
    // chat with the Director (`session_id`). `spec` is the chat's request, as a schedule saves
    // one (`schedules::Spec`); `gpu_gb`, a GPU of at least that much memory it needs, on
    // whichever machine has one when it names none; `state` is where it is, a running ticket's
    // needing the user read from its chat.
    "CREATE TABLE tickets (
         id         INTEGER PRIMARY KEY,
         user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
         team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         title      TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 80),
         spec       TEXT NOT NULL CHECK (json_valid(spec)),
         priority   TEXT NOT NULL CHECK (priority IN ('now', 'soon', 'whenever')),
         gpu_gb     INTEGER CHECK (gpu_gb IS NULL OR gpu_gb BETWEEN 1 AND 1024),
         added_by   INTEGER REFERENCES chat_sessions(id) ON DELETE SET NULL,
         state      TEXT NOT NULL DEFAULT 'waiting'
             CHECK (state IN ('waiting', 'running', 'done', 'failed', 'dropped')),
         session_id INTEGER REFERENCES chat_sessions(id) ON DELETE SET NULL,
         result     TEXT,
         created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
         started_at TEXT,
         ended_at   TEXT
     ) STRICT;
     CREATE INDEX tickets_by_state ON tickets (state, user_id);
     CREATE INDEX tickets_by_session ON tickets (session_id);
     CREATE INDEX tickets_by_adder ON tickets (added_by);",
    // 88: what a team's paid keys really have (`plans/pool-sources.md`, 1): a balance read from
    // the provider or entered by a person, as of `as_of`, and what the team's calls on that
    // provider have cost since (`spent_nanos`, which these triggers add up as costs are stored,
    // as the pool's do). The sentinel's reviews go to OpenRouter on the team's key.
    "CREATE TABLE key_balances (
         team_id       INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         provider      TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 40),
         balance_nanos INTEGER NOT NULL CHECK (balance_nanos >= 0),
         spent_nanos   INTEGER NOT NULL DEFAULT 0 CHECK (spent_nanos >= 0),
         as_of         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
         expires_on    TEXT CHECK (expires_on IS NULL OR date(expires_on) IS expires_on),
         read_from     TEXT NOT NULL CHECK (read_from IN ('provider', 'user')),
         PRIMARY KEY (team_id, provider)
     ) STRICT;
     CREATE TRIGGER chat_entries_draw_on_the_key AFTER INSERT ON chat_entries
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE key_balances SET spent_nanos = spent_nanos + NEW.cost_nanos
             WHERE team_id = NEW.team_id AND provider = NEW.provider;
     END;
     CREATE TRIGGER tool_reviews_draw_on_the_key AFTER INSERT ON tool_reviews
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE key_balances SET spent_nanos = spent_nanos + NEW.cost_nanos
             WHERE team_id = NEW.team_id AND provider = 'openrouter';
     END;
     CREATE TRIGGER tool_spend_draws_on_the_key AFTER INSERT ON tool_spend
         WHEN NEW.cost_nanos > 0 AND NEW.team_id IS NOT NULL BEGIN
         UPDATE key_balances SET spent_nanos = spent_nanos + NEW.cost_nanos
             WHERE team_id = NEW.team_id AND provider = NEW.provider;
     END;",
    // 89: a pool kept full (`plans/pool-sources.md`, 3): with `refill_to_nanos` set, money is put
    // in to bring it back to that level whenever it falls below a fifth of it, as `refill`
    // entries, while this calendar month's (UTC) stay within `keep_full_most_nanos`. A pool kept
    // full has no weekly top-up.
    "ALTER TABLE pools ADD COLUMN keep_full_most_nanos INTEGER
         CHECK (keep_full_most_nanos IS NULL OR keep_full_most_nanos > 0);",
];

/// A migration's step that SQL can't do, run right after that migration's SQL, in its
/// transaction.
type Backfill = fn(&Connection) -> rusqlite::Result<()>;

/// The migrations of `MIGRATIONS` with a step of their own, by version. Append only, as
/// `MIGRATIONS` is.
const BACKFILLS: &[(i64, Backfill)] = &[
    // 71: the links of the pages there are.
    (71, crate::wiki::links::fill),
];

/// The schema version this build writes (`migrate` counts it from the list it's given).
#[cfg(test)]
const SCHEMA_VERSION: i64 = BASELINE_VERSION + MIGRATIONS.len() as i64;

/// The error for a stored value in column number `column` of the row being read (of SQL type
/// `ty`) that doesn't convert to what the code expects: `err` says why. For a `row.get` or
/// `query_map` closure to return.
pub(crate) fn column_error(
    column: usize,
    ty: rusqlite::types::Type,
    err: impl Into<Box<dyn Error + Send + Sync>>,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, ty, err.into())
}

/// An account's preference kept as JSON in `column` of `table` (one row per `user_id`, with an
/// `updated_at`): `None` until it saves one. `table` and `column` are the caller's constants, never
/// input. A stored value that doesn't parse is an error, not a default.
pub(crate) fn load_json<T: serde::de::DeserializeOwned>(
    conn: &Connection,
    table: &str,
    column: &str,
    user_id: i64,
) -> rusqlite::Result<Option<T>> {
    let stored: Option<String> = conn
        .query_row(
            &format!("SELECT {column} FROM {table} WHERE user_id = ?1"),
            [user_id],
            |row| row.get(0),
        )
        .optional()?;
    stored
        .map(|json| {
            serde_json::from_str(&json)
                .map_err(|err| column_error(0, rusqlite::types::Type::Text, err))
        })
        .transpose()
}

/// Saves `value` as `load_json` reads it, replacing the account's earlier one.
pub(crate) fn store_json<T: serde::Serialize>(
    conn: &Connection,
    table: &str,
    column: &str,
    user_id: i64,
    value: &T,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(value)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.execute(
        &format!(
            "INSERT INTO {table} (user_id, {column}) VALUES (?1, ?2)
             ON CONFLICT (user_id) DO UPDATE
             SET {column} = excluded.{column},
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"
        ),
        rusqlite::params![user_id, json],
    )?;
    Ok(())
}

/// Shared handle to the database. Clones are cheap and share its connections.
///
/// One connection writes, and `call` serializes every query on it, so a read that decides a write
/// (a budget's check and hold, a claim) sees nothing change in between. Reads that only report run
/// on read connections beside it (`read`), which in WAL mode neither wait for the writer nor
/// hold it up (`plans/read-connections.md`). The minute's `load` line shows the waits for both.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    /// The read connections; none for a database in memory, whose `read` runs on the writer.
    readers: Option<Arc<Readers>>,
    /// How long `call`s waited for the connection, per `WAIT_BUCKETS` bucket.
    waits: Arc<WaitCounts>,
    /// How long `read`s waited for a read connection.
    read_waits: Arc<WaitCounts>,
}

/// Read connections `Db::read` keeps.
const READERS: usize = 4;

type WaitCounts = [AtomicU64; WAIT_BUCKETS.len() + 1];

/// The read connections that aren't in use, and a permit for each.
struct Readers {
    path: PathBuf,
    free: Mutex<Vec<Connection>>,
    permits: tokio::sync::Semaphore,
}

/// A read connection to the file at `path`: it waits for a lock as the writer does, and refuses
/// to write.
fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Counts a wait that began at `asked` in its bucket of `waits`.
fn count_wait(waits: &WaitCounts, asked: Instant) {
    let waited = u64::try_from(asked.elapsed().as_micros()).unwrap_or(u64::MAX);
    let bucket = WAIT_BUCKETS
        .iter()
        .position(|&bound| waited <= bound)
        .unwrap_or(WAIT_BUCKETS.len());
    waits[bucket].fetch_add(1, Ordering::Relaxed);
}

/// The upper bounds of the buckets a wait for the connection is counted in, in microseconds,
/// from 0.1 to 1,000 ms. A last bucket counts the waits over 1 s.
const WAIT_BUCKETS: [u64; 12] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 20_000, 50_000, 100_000, 250_000, 1_000_000,
];

/// How long calls waited for the connection since the last `Db::take_waits`: a count per bucket.
#[derive(Debug, Default, PartialEq)]
pub struct Waits([u64; WAIT_BUCKETS.len() + 1]);

impl Waits {
    /// Calls counted.
    pub fn calls(&self) -> u64 {
        self.0.iter().sum()
    }

    /// The upper bound, in milliseconds, of the bucket the `per_cent`th percentile wait (1 to
    /// 100) falls in: at most that long. Infinite for the last bucket, over 1 s; `None` without
    /// calls.
    pub fn percentile(&self, per_cent: u64) -> Option<f64> {
        let calls = self.calls();
        if calls == 0 {
            return None;
        }
        // The rank-th shortest wait, from 1.
        let rank = (calls * per_cent).div_ceil(100);
        let mut seen = 0;
        let bucket = self.0.iter().position(|&count| {
            seen += count;
            seen >= rank
        })?;
        Some(match WAIT_BUCKETS.get(bucket) {
            Some(&micros) => micros as f64 / 1_000.0,
            None => f64::INFINITY,
        })
    }
}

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
        let mut db = Self::init(conn)?;
        // After the writer has migrated the file, so each reader sees the schema whole.
        let free = (0..READERS)
            .map(|_| open_reader(path))
            .collect::<rusqlite::Result<_>>()?;
        db.readers = Some(Arc::new(Readers {
            path: path.to_path_buf(),
            free: Mutex::new(free),
            permits: tokio::sync::Semaphore::new(READERS),
        }));
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, Box<dyn Error + Send + Sync>> {
        Self::init(Connection::open_in_memory()?)
    }

    /// Runs `f` with the connection on this thread, for test setup that has no runtime to await
    /// `call` in.
    #[cfg(test)]
    pub fn call_now<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        f(&mut self.conn.lock().expect("no test query panicked"))
    }

    fn init(mut conn: Connection) -> Result<Self, Box<dyn Error + Send + Sync>> {
        conn.busy_timeout(Duration::from_secs(5))?;
        migrate(&mut conn, MIGRATIONS, BACKFILLS)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // The note each running step's first tool result ends with, and a context note's level
        // (`chat_store::set_step_note`). A temporary table is this connection's own and never on
        // disk, so a crash leaves no note behind, and no migration is needed.
        conn.execute_batch(
            "CREATE TEMP TABLE step_notes (session_id INTEGER PRIMARY KEY, note TEXT NOT NULL,
                                           tokens INTEGER)
             STRICT;",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            readers: None,
            waits: Arc::default(),
            read_waits: Arc::default(),
        })
    }

    /// Runs `f` with the connection on a blocking thread, so disk I/O never stalls the async
    /// runtime, and counts how long it waited for the connection, from the call to taking it
    /// (`take_waits`). Exits the process if an earlier `f` panicked while holding the
    /// connection (`poison`).
    pub async fn call<T, F>(&self, f: F) -> rusqlite::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let asked = Instant::now();
        let conn = Arc::clone(&self.conn);
        let waits = Arc::clone(&self.waits);
        tokio::task::spawn_blocking(move || {
            let mut conn = conn
                .lock()
                .unwrap_or_else(|_| exit_on_poison("the database connection"));
            count_wait(&waits, asked);
            f(&mut conn)
        })
        .await
        .expect("database task panicked")
    }

    /// Runs `f` on a read connection, on a blocking thread, in one transaction, so all it reads
    /// is one snapshot: the state as of the last commit before it began. For reads that decide
    /// nothing written after them; `f` can't write (`query_only`). Counts how long it waited for
    /// a connection (`take_read_waits`). On a database in memory it runs on the writer.
    pub async fn read<T, F>(&self, f: F) -> rusqlite::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let Some(readers) = &self.readers else {
            return self.call(move |conn| f(conn)).await;
        };
        let asked = Instant::now();
        let _permit = readers
            .permits
            .acquire()
            .await
            .expect("the readers' semaphore is never closed");
        let free = readers
            .free
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the read connections"))
            .pop();
        let (path, waits) = (readers.path.clone(), Arc::clone(&self.read_waits));
        let (conn, read) = tokio::task::spawn_blocking(move || {
            count_wait(&waits, asked);
            // One lost to a panic in an earlier `f` is opened again.
            let conn = match free {
                Some(conn) => conn,
                None => match open_reader(&path) {
                    Ok(conn) => conn,
                    Err(err) => return (None, Err(err)),
                },
            };
            let read = conn.unchecked_transaction().and_then(|tx| {
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            });
            (Some(conn), read)
        })
        .await
        .expect("database task panicked");
        if let Some(conn) = conn {
            readers
                .free
                .lock()
                .unwrap_or_else(|_| exit_on_poison("the read connections"))
                .push(conn);
        }
        read
    }

    /// How long calls waited for the connection since the last `take_waits`, which starts the
    /// count again.
    pub fn take_waits(&self) -> Waits {
        take(&self.waits)
    }

    /// How long reads waited for a read connection since the last `take_read_waits`.
    pub fn take_read_waits(&self) -> Waits {
        take(&self.read_waits)
    }
}

/// The counts in `waits`, which start again from 0.
fn take(waits: &WaitCounts) -> Waits {
    Waits(std::array::from_fn(|bucket| {
        waits[bucket].swap(0, Ordering::Relaxed)
    }))
}

/// Brings the database up to date in one transaction: the baseline on a new database (version
/// 0), then each of `later`, the migrations after it (68 on), that hasn't run, each with its
/// step in `backfills` if it has one. A database from before the baseline (1 to 66) or from a
/// newer build is refused, and nothing is changed.
///
/// Foreign keys are off meanwhile, as SQLite's procedure for rebuilding a table requires: with
/// them on, dropping a table deletes every row that refers to it. So nothing checks the
/// references meanwhile, and `PRAGMA foreign_key_check` must find none broken before the commit.
/// The caller turns foreign keys on after.
fn migrate(
    conn: &mut Connection,
    later: &[&str],
    backfills: &[(i64, Backfill)],
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let latest = BASELINE_VERSION + later.len() as i64;
    // A no-op inside a transaction, so before it.
    conn.pragma_update(None, "foreign_keys", false)?;
    let tx = conn.transaction()?;
    let applied: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if applied > latest {
        return Err(format!(
            "database schema is at version {applied}, newer than this build's {latest}; \
             refusing to run an older build against it"
        )
        .into());
    }
    if applied == latest {
        return Ok(());
    }
    if applied != 0 && applied < BASELINE_VERSION {
        return Err(format!(
            "database schema is at version {applied}, from before this build's baseline \
             ({BASELINE_VERSION}); run {LAST_RELEASE_BEFORE_BASELINE} against it once to bring it \
             to {BASELINE_VERSION}, then this build; nothing was changed"
        )
        .into());
    }
    if applied == 0 {
        tx.execute_batch(BASELINE)?;
        tx.pragma_update(None, "user_version", BASELINE_VERSION)?;
    }
    for (version, sql) in (BASELINE_VERSION + 1..).zip(later) {
        if version > applied {
            tx.execute_batch(sql)?;
            for (_, backfill) in backfills.iter().filter(|(at, _)| *at == version) {
                backfill(&tx)?;
            }
            tx.pragma_update(None, "user_version", version)?;
        }
    }
    let broken: Option<(String, Option<i64>, String)> = tx
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    if let Some((table, row, parent)) = broken {
        return Err(format!(
            "migrating to version {latest} left a row of {table} (rowid {row:?}) \
             referring to a missing row of {parent}; nothing was changed"
        )
        .into());
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Waits` with `counts` in the buckets they name, from 0 (up to 0.1 ms).
    fn waits(counts: &[(usize, u64)]) -> Waits {
        let mut waits = Waits::default();
        for &(bucket, count) in counts {
            waits.0[bucket] = count;
        }
        waits
    }

    #[test]
    fn a_percentile_is_its_buckets_upper_bound() {
        assert_eq!(Waits::default().percentile(50), None);
        // One call, in the bucket up to 1 ms.
        let one = waits(&[(3, 1)]);
        assert_eq!(
            (one.percentile(50), one.percentile(99)),
            (Some(1.0), Some(1.0))
        );
        // All over 1 s.
        assert_eq!(waits(&[(12, 5)]).percentile(50), Some(f64::INFINITY));
        // The 99th of 100 is the last in the first bucket, exactly on its edge; the 100th isn't.
        let edge = waits(&[(0, 99), (5, 1)]);
        assert_eq!(edge.percentile(99), Some(0.1));
        assert_eq!(edge.percentile(100), Some(5.0));
        assert_eq!(waits(&[(0, 98), (5, 2)]).percentile(99), Some(5.0));
        // Of 3, the 50th percentile is the 2nd.
        assert_eq!(waits(&[(0, 1), (1, 1), (2, 1)]).percentile(50), Some(0.25));
    }

    #[tokio::test]
    async fn each_call_counts_its_wait_and_taking_them_starts_again() {
        let db = Db::open_in_memory().unwrap();
        for _ in 0..3 {
            db.call(|conn| conn.query_row("SELECT 1", [], |_| Ok(())))
                .await
                .unwrap();
        }
        assert_eq!(db.take_waits().calls(), 3);
        assert_eq!(db.take_waits(), Waits::default());
    }

    /// `n` rows in `projects`, read on `db`'s read connections.
    async fn projects(db: &Db) -> i64 {
        db.read(|conn| conn.query_row("SELECT count(*) FROM projects", [], |row| row.get(0)))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_read_runs_while_the_writer_is_held_and_sees_what_was_committed() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("director.db")).unwrap();
        db.call(|conn| conn.execute("INSERT INTO projects (name) VALUES ('a')", []))
            .await
            .unwrap();
        // A long write holds the writer until told to let go.
        let (held, release) = (
            Arc::new(std::sync::Barrier::new(2)),
            std::sync::mpsc::channel(),
        );
        let (writer, held_too) = (Arc::clone(&db.conn), Arc::clone(&held));
        let (let_go, wait) = release;
        let holder = std::thread::spawn(move || {
            let _conn = writer.lock().unwrap();
            held_too.wait();
            wait.recv_timeout(Duration::from_secs(10)).ok();
        });
        held.wait();
        let read = tokio::time::timeout(Duration::from_secs(5), projects(&db)).await;
        let_go.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(read.expect("a read doesn't wait for the writer"), 1);
        assert_eq!(db.take_read_waits().calls(), 1);
        assert_eq!(db.take_waits().calls(), 1);
    }

    #[tokio::test]
    async fn a_read_cant_write_and_sees_one_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let db = Db::open(&path).unwrap();
        let write = db
            .read(|conn| conn.execute("INSERT INTO projects (name) VALUES ('a')", []))
            .await;
        assert!(write.is_err(), "{write:?}");
        // A commit between two of a read's statements isn't in the second.
        let (before, after) = db
            .read(move |conn| {
                let count = |conn: &Connection| -> rusqlite::Result<i64> {
                    conn.query_row("SELECT count(*) FROM projects", [], |row| row.get(0))
                };
                let before = count(conn)?;
                Connection::open(&path)?.execute("INSERT INTO projects (name) VALUES ('b')", [])?;
                Ok((before, count(conn)?))
            })
            .await
            .unwrap();
        assert_eq!((before, after), (0, 0));
        assert_eq!(projects(&db).await, 1);
    }

    #[tokio::test]
    async fn the_readers_run_at_once_and_one_lost_to_a_panic_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("director.db")).unwrap();
        let panicked = tokio::spawn({
            let db = db.clone();
            async move {
                db.read(|_| -> rusqlite::Result<()> { panic!("a bad read") })
                    .await
            }
        })
        .await;
        assert!(panicked.is_err());
        // Each read waits until all `READERS` run, so they must run at once, one of them on a
        // connection opened again.
        let all = Arc::new(std::sync::Barrier::new(READERS));
        let mut reads = tokio::task::JoinSet::new();
        for _ in 0..READERS {
            let (db, all) = (db.clone(), Arc::clone(&all));
            reads.spawn(async move {
                db.read(move |conn| {
                    all.wait();
                    conn.query_row("SELECT count(*) FROM projects", [], |row| {
                        row.get::<_, i64>(0)
                    })
                })
                .await
            });
        }
        let counts = tokio::time::timeout(Duration::from_secs(10), reads.join_all())
            .await
            .expect("the reads run at once");
        let counts: Vec<i64> = counts.into_iter().map(Result::unwrap).collect();
        assert_eq!(counts, [0; READERS]);
    }

    #[test]
    fn data_survives_reopen_and_the_baseline_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");

        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('kept')", [])
            .unwrap();
        drop(conn);
        drop(db);

        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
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

    /// What `schema.sql` holds for the database on `conn`: its `user_version`, then the SQL of each
    /// object SQLite didn't make itself, in the order SQLite holds them (the order to make them in).
    fn schema_text(conn: &Connection) -> String {
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let mut text = format!(
            "-- The schema a new database has. `cargo test` writes this file\n\
             -- (db.rs, `schema_sql_is_what_a_new_database_has`); don't edit it.\n\
             -- user_version {version}\n"
        );
        let sqls: Vec<String> = rows(
            conn,
            "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
             ORDER BY rowid",
        );
        for sql in sqls {
            text.push_str(&format!("\n{sql};\n"));
        }
        text
    }

    /// Every row of the schema on `conn`, SQLite's own included, in the order SQLite holds them.
    fn master_rows(conn: &Connection) -> Vec<(String, String, String, Option<String>)> {
        conn.prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY rowid")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Writes `crates/directord/schema.sql`, as `cargo test` writes the bindings. A stale copy
    /// fails in CI, which checks out what was committed.
    #[test]
    fn schema_sql_is_what_a_new_database_has() {
        let db = Db::open_in_memory().unwrap();
        let text = db.call_now(|conn| Ok(schema_text(conn))).unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema.sql");
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, &text).unwrap();
            assert!(
                std::env::var_os("CI").is_none(),
                "crates/directord/schema.sql was out of date; `cargo test` rewrote it, so commit it"
            );
        }
    }

    /// The baseline is what the server's database was made by, so a new database comes out the
    /// same only while it doesn't change; schema.sql, made from it, can't catch an edit. A change
    /// to the schema is a migration after it.
    #[test]
    fn the_baseline_is_never_edited() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            format!("{:x}", Sha256::digest(BASELINE.as_bytes())),
            "a40cec6b5520bb2efb90c5c6748c97ba80328b50cd816b79e44c1d772a4ec3bc",
            "db/baseline.sql changed: put the change in MIGRATIONS instead"
        );
    }

    fn query<T: rusqlite::types::FromSql>(db: &Db, sql: &str) -> Vec<T> {
        rows(&db.conn.lock().unwrap(), sql)
    }

    /// `query` on a connection of its own.
    fn rows<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> Vec<T> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn an_entry_needs_its_session_and_goes_with_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 't');",
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text) VALUES (99, 'user', 't')",
                []
            )
            .is_err()
        );
        conn.execute("DELETE FROM chat_sessions", []).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM chat_entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_new_entry_becomes_its_sessions_head() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 'a', 'x/y'), (2, 'b', 'x/y');
             INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 2, 'user', 'b1');",
        )
        .unwrap();
        assert_eq!(rows::<String>(&conn, HEADS), ["1:-", "2:1"]);
        conn.execute(
            "INSERT INTO chat_entries (id, session_id, kind, text, parent_id)
             VALUES (2, 2, 'user', 'b2', 1)",
            [],
        )
        .unwrap();
        assert_eq!(rows::<String>(&conn, HEADS), ["1:-", "2:2"]);
    }

    #[test]
    fn effort_is_a_known_level_or_none() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b')",
            [],
        )
        .unwrap();
        assert_eq!(
            rows::<Option<String>>(&conn, "SELECT effort FROM chat_sessions"),
            [None]
        );
        conn.execute("UPDATE chat_sessions SET effort = 'xhigh'", [])
            .unwrap();
        assert!(
            conn.execute("UPDATE chat_sessions SET effort = 'ultra'", [])
                .is_err()
        );
    }

    #[test]
    fn a_reply_limit_is_none_or_a_count_that_fits_32_bits() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b')",
            [],
        )
        .unwrap();
        assert_eq!(
            rows::<Option<i64>>(&conn, "SELECT max_output_tokens FROM chat_sessions"),
            [None]
        );
        let set =
            |tokens: i64| conn.execute("UPDATE chat_sessions SET max_output_tokens = ?1", [tokens]);
        assert!(set(64_000).is_ok());
        assert!(set(0).is_err());
        assert!(set(4_294_967_296).is_err());
    }

    #[test]
    fn model_visibility_and_pins_are_one_list_per_account_and_go_with_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        for (table, column) in [("model_visibility", "rules"), ("model_pins", "pins")] {
            conn.execute(
                "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x')",
                [],
            )
            .unwrap();
            let save = |user: i64, list: &str| {
                conn.execute(
                    &format!("INSERT INTO {table} (user_id, {column}) VALUES (?1, ?2)"),
                    rusqlite::params![user, list],
                )
            };
            assert!(save(1, "[]").is_ok());
            // One row per account, a list and not anything else, and only for an account.
            assert!(save(1, "[]").is_err());
            for bad in ["{}", "nope"] {
                let update = format!("UPDATE {table} SET {column} = '{bad}'");
                assert!(conn.execute(&update, []).is_err(), "{table} {bad}");
            }
            assert!(save(2, "[]").is_err());
            conn.execute("DELETE FROM users", []).unwrap();
            let left: i64 = conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(left, 0, "{table}");
        }
    }

    #[test]
    fn only_a_tool_result_has_a_duration_within_range() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hi');
             INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name, is_error)
                 VALUES (1, 'tool_result', '15', 'c', 'calculate', 0);",
        )
        .unwrap();
        assert_eq!(
            rows::<Option<i64>>(&conn, "SELECT duration_ms FROM chat_entries ORDER BY id"),
            [None, None]
        );
        let set = |kind: &str, ms: i64| {
            conn.execute(
                "UPDATE chat_entries SET duration_ms = ?2 WHERE kind = ?1",
                rusqlite::params![kind, ms],
            )
        };
        assert!(set("tool_result", 0).is_ok());
        assert!(set("tool_result", 4_294_967_295).is_ok());
        assert!(set("tool_result", -1).is_err());
        assert!(set("tool_result", 4_294_967_296).is_err());
        // Only a tool result has a duration.
        assert!(set("user", 5).is_err());
    }

    #[test]
    fn a_chats_folders_are_a_json_array_and_start_empty() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b')",
            [],
        )
        .unwrap();
        assert_eq!(
            rows::<String>(&conn, "SELECT folders FROM chat_sessions"),
            ["[]"]
        );
        let set = |folders: &str| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = 1",
                [folders],
            )
        };
        // A list and not anything else.
        assert!(set(r#"["/d"]"#).is_ok());
        assert!(set("{}").is_err());
        assert!(set("nope").is_err());
    }

    #[test]
    fn a_machine_a_chat_is_on_cant_be_deleted_and_its_id_is_not_reused() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO chat_sessions (id, title, model) VALUES (1, 'with folders', 'a/b');",
        )
        .unwrap();
        assert_eq!(
            rows::<Option<i64>>(&conn, "SELECT machine_id FROM chat_sessions"),
            [None]
        );
        conn.execute(
            "INSERT INTO machines (id, user_id, name, os, token_hash) VALUES (1, 1, 'L', 'linux', 'h')",
            [],
        )
        .unwrap();
        conn.execute("UPDATE chat_sessions SET machine_id = 1", [])
            .unwrap();
        // A machine a session is on can't be deleted until the session is moved off it.
        assert!(
            conn.execute("DELETE FROM machines WHERE id = 1", [])
                .is_err()
        );
        conn.execute("UPDATE chat_sessions SET machine_id = NULL", [])
            .unwrap();
        assert_eq!(
            conn.execute("DELETE FROM machines WHERE id = 1", [])
                .unwrap(),
            1
        );
        // A removed machine's id isn't given to the next one, and no two share a token.
        let insert = "INSERT INTO machines (user_id, name, os, token_hash)
                      VALUES (1, 'M', 'linux', 'same') RETURNING id";
        let next: i64 = conn.query_row(insert, [], |r| r.get(0)).unwrap();
        assert_eq!(next, 2);
        assert!(conn.query_row(insert, [], |r| r.get::<_, i64>(0)).is_err());
    }

    #[test]
    fn a_model_machine_needs_provider_machine_and_cant_be_deleted_under_a_chat() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO chat_sessions (id, title, model) VALUES (1, 'earlier', 'a/b');
             INSERT INTO machines (id, user_id, name, os, token_hash)
                 VALUES (1, 1, 'gufo', 'linux', 'h');",
        )
        .unwrap();
        assert_eq!(
            rows::<Option<i64>>(&conn, "SELECT model_machine_id FROM chat_sessions"),
            [None]
        );
        // Only a chat on provider `machine` names one.
        let on_gufo = "UPDATE chat_sessions SET model_machine_id = 1";
        assert!(conn.execute(on_gufo, []).is_err());
        conn.execute(
            "UPDATE chat_sessions SET provider = 'machine', model_machine_id = 1",
            [],
        )
        .unwrap();
        assert!(
            conn.execute("UPDATE chat_sessions SET provider = 'ollama'", [])
                .is_err()
        );
        // The machine can't be deleted while a chat's model runs on it.
        assert!(
            conn.execute("DELETE FROM machines WHERE id = 1", [])
                .is_err()
        );
        conn.execute("UPDATE chat_sessions SET model_machine_id = NULL", [])
            .unwrap();
        assert_eq!(
            conn.execute("DELETE FROM machines WHERE id = 1", [])
                .unwrap(),
            1
        );
    }

    #[test]
    fn an_agent_has_a_role_and_a_budget_together_and_never_reserves_less_than_none() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES
                 (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of) VALUES (1, 'Personal', 1), (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (user_id, team_id, title, model) VALUES (1, 1, 'Old', 'a/b');",
        )
        .unwrap();
        // A chat with no role has no budget and nothing reserved.
        assert_eq!(
            conn.query_row(
                "SELECT title || '|' || COALESCE(role, '-') || '|' || COALESCE(budget_nanos, '-')
                        || '|' || reserved_nanos FROM chat_sessions",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "Old|-|-|0"
        );
        let insert = |user: i64, role: &str, budget: &str| {
            conn.execute(
                &format!(
                    "INSERT INTO chat_sessions (user_id, team_id, title, model, role, budget_nanos)
                     VALUES ({user}, {user}, 'New', 'a/b', {role}, {budget})"
                ),
                [],
            )
        };
        for (role, budget) in [
            ("'boss'", "1"),
            ("'foreman'", "NULL"),
            ("NULL", "1"),
            ("'foreman'", "0"),
            ("'worker'", "-1"),
        ] {
            assert!(insert(1, role, budget).is_err(), "{role} {budget}");
        }
        insert(1, "'foreman'", "1").unwrap();
        insert(2, "'foreman'", "2").unwrap();
        // Managers and workers, hired by the foreman.
        for role in ["manager", "worker"] {
            conn.execute(
                &format!(
                    "INSERT INTO chat_sessions
                         (user_id, team_id, title, model, role, budget_nanos, parent_id)
                     SELECT 1, 1, 'New', 'a/b', '{role}', 1, id FROM chat_sessions
                     WHERE user_id = 1 AND role = 'foreman'"
                ),
                [],
            )
            .unwrap();
        }
        assert!(
            conn.execute("UPDATE chat_sessions SET reserved_nanos = -1", [])
                .is_err()
        );
    }

    #[test]
    fn a_hired_agent_has_a_parent_in_its_account_and_goes_with_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES
                 (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of) VALUES (1, 'Personal', 1), (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                 VALUES (1, 1, 1, 'Old', 'a/b');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
                 VALUES (2, 1, 1, 'Foreman', 'a/b', 'foreman', 10);",
        )
        .unwrap();
        let hire = |id: i64, user: i64, role: &str, parent: &str| {
            conn.execute(
                &format!(
                    "INSERT INTO chat_sessions
                         (id, user_id, team_id, title, model, role, budget_nanos, parent_id)
                     VALUES ({id}, {user}, {user}, 'Hired', 'a/b', '{role}', 5, {parent})"
                ),
                [],
            )
        };
        // A manager or worker has a parent; a foreman and a plain chat don't.
        assert!(hire(3, 1, "worker", "NULL").is_err());
        assert!(hire(3, 1, "foreman", "2").is_err());
        assert!(
            conn.execute("UPDATE chat_sessions SET parent_id = 2 WHERE id = 1", [])
                .is_err()
        );
        // In its parent's account, and only one that exists.
        assert!(hire(3, 2, "worker", "2").is_err());
        assert!(hire(3, 1, "worker", "99").is_err());
        hire(3, 1, "manager", "2").unwrap();
        hire(4, 1, "worker", "3").unwrap();
        assert!(
            conn.execute("UPDATE chat_sessions SET user_id = 2 WHERE id = 4", [])
                .is_err()
        );
        conn.execute(
            "INSERT INTO chat_entries (session_id, kind, text, from_session_id)
             VALUES (4, 'user', 'a brief', 3)",
            [],
        )
        .unwrap();
        // A parent that goes takes its tree.
        conn.execute("DELETE FROM chat_sessions WHERE id = 2", [])
            .unwrap();
        assert_eq!(
            rows::<i64>(&conn, "SELECT id FROM chat_sessions ORDER BY id"),
            [1]
        );
    }

    #[test]
    fn an_agent_pauses_for_one_of_three_reasons_and_never_runs_a_negative_count_unattended() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                 VALUES (1, 'Foreman', 'a/b', 'foreman', 10);
             INSERT INTO chat_sessions (id, title, model) VALUES (2, 'Plain', 'a/b');",
        )
        .unwrap();
        // A new agent is not paused, and has run nothing unattended.
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT ifnull(paused, 'none') || '|' || unattended_turns FROM chat_sessions
                 WHERE id = 1"
            ),
            ["none|0"]
        );
        let set = |sql: &str| conn.execute(sql, []);
        for paused in ["stopped", "unattended", "budget"] {
            set(&format!(
                "UPDATE chat_sessions SET paused = '{paused}' WHERE id = 1"
            ))
            .unwrap();
        }
        assert!(set("UPDATE chat_sessions SET paused = 'tired' WHERE id = 1").is_err());
        // A chat with no role is no agent, so it never pauses.
        assert!(set("UPDATE chat_sessions SET paused = 'stopped' WHERE id = 2").is_err());
        assert!(set("UPDATE chat_sessions SET unattended_turns = -1 WHERE id = 1").is_err());
    }

    #[test]
    fn a_call_names_a_machine_only_for_provider_machine_and_outlives_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO machines (id, user_id, name, os, token_hash)
                 VALUES (1, 1, 'gufo', 'linux', 'h');
             INSERT INTO chat_sessions (id, title, model, provider, model_machine_id)
                 VALUES (1, 'on gufo', 'qwen3:8b', 'machine', 1),
                        (2, 'elsewhere', 'a/b', 'openrouter', NULL);
             INSERT INTO chat_entries
                     (session_id, kind, text, model, tool_calls, provider, model_machine_id) VALUES
                 (1, 'user', 'hi', NULL, NULL, NULL, NULL),
                 (1, 'assistant', NULL, 'qwen3:8b', '[]', 'machine', 1),
                 (2, 'assistant', NULL, 'a/b', '[]', 'openrouter', NULL);",
        )
        .unwrap();
        // Only a call to provider `machine` names one.
        assert!(
            conn.execute(
                "UPDATE chat_entries SET model_machine_id = 1 WHERE provider = 'openrouter'",
                []
            )
            .is_err()
        );
        // Removing the machine leaves its calls, naming none.
        conn.execute("UPDATE chat_sessions SET model_machine_id = NULL", [])
            .unwrap();
        conn.execute("DELETE FROM machines WHERE id = 1", [])
            .unwrap();
        assert_eq!(
            rows::<Option<i64>>(
                &conn,
                "SELECT model_machine_id FROM chat_entries WHERE provider = 'machine'"
            ),
            [None]
        );
    }

    #[test]
    fn the_schema_keeps_one_share_per_machine_and_team_and_drops_it_with_either() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO orgs (id, name) VALUES (1, 'Acme');
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Engineering'), (2, 1, 'Sales');
             INSERT INTO machines (id, user_id, name, os, token_hash) VALUES
                 (1, 1, 'gufo', 'linux', 'h1'), (2, 1, 'box', 'linux', 'h2');
             INSERT INTO machine_model_teams (machine_id, team_id) VALUES (1, 1), (1, 2), (2, 1);",
        )
        .unwrap();
        let again = "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (1, 1)";
        assert!(conn.execute(again, []).is_err());
        conn.execute("DELETE FROM machines WHERE id = 2", [])
            .unwrap();
        conn.execute("DELETE FROM teams WHERE id = 2", []).unwrap();
        drop(conn);
        assert_eq!(
            query::<String>(
                &db,
                "SELECT machine_id || '|' || team_id FROM machine_model_teams"
            ),
            ["1|1"]
        );
    }

    #[test]
    fn a_team_owns_its_keys_and_projects_and_an_accounts_chat_needs_one() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES
                 (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of, operator) VALUES
                 (1, 'Personal', 1, 1), (2, 'Personal', 2, 0);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model) VALUES
                 (1, 1, 1, 'ann', 'a/b'), (2, 2, 2, 'bob', 'a/b');
             INSERT INTO projects (name, team_id) VALUES ('alpha', 1), ('beta', 1);
             INSERT INTO provider_keys (team_id, name, sealed)
                 VALUES (1, 'OPENROUTER_API_KEY', x'0102');",
        )
        .unwrap();
        let (first, second) = (1_i64, 2_i64);
        // One key per team and slot, and another team may have its own.
        let save = |team: i64| {
            conn.execute(
                "INSERT INTO provider_keys (team_id, name, sealed) VALUES (?1, 'OPENROUTER_API_KEY', x'03')",
                [team],
            )
        };
        assert!(save(first).is_err());
        assert!(save(second).is_ok());
        // There is one operator, and only a personal org can be it.
        assert!(
            conn.execute("UPDATE orgs SET operator = 1 WHERE personal_of = 2", [])
                .is_err()
        );
        assert!(
            conn.execute("INSERT INTO orgs (name, operator) VALUES ('Shared', 1)", [])
                .is_err()
        );
        // A chat with an account needs a team, when made and from then on.
        assert!(
            conn.execute(
                "INSERT INTO chat_sessions (user_id, title, model) VALUES (1, 't', 'a/b')",
                []
            )
            .is_err()
        );
        assert!(
            conn.execute("UPDATE chat_sessions SET team_id = NULL WHERE id = 1", [])
                .is_err()
        );
        // A team's keys and projects go with it; a team with chats can't go.
        assert!(
            conn.execute("DELETE FROM teams WHERE id = ?1", [first])
                .is_err()
        );
        conn.execute("DELETE FROM chat_sessions WHERE team_id = ?1", [second])
            .unwrap();
        conn.execute("UPDATE projects SET team_id = ?1", [second])
            .unwrap();
        conn.execute("DELETE FROM teams WHERE id = ?1", [second])
            .unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT count(*) FROM projects) + (SELECT count(*) FROM provider_keys)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 1, "only the first team's key is left");
        // A removed team's id isn't given to the next one.
        let next: i64 = conn
            .query_row(
                "INSERT INTO teams (org_id, name) VALUES (1, 'Next') RETURNING id",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(next > second, "{next} after {second}");
    }

    /// Each session's head.
    const HEADS: &str = "SELECT id || ':' || ifnull(head_id, '-') FROM chat_sessions ORDER BY id";

    #[test]
    fn the_transcript_table_takes_only_well_formed_entries_and_its_head_follows() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        // Two sessions with entries, and a session 3 with none.
        conn.execute_batch(
            r#"INSERT INTO chat_sessions (id, title, model) VALUES
                (1, 'one', 'a/b'), (2, 'two', 'a/b'), (3, 'three', 'a/b');
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 'q');
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (3, 1, 'user', 'q, again');
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (6, 2, 'user', 'other');"#,
        )
        .unwrap();
        assert_eq!(rows::<String>(&conn, HEADS), ["1:3", "2:6", "3:-"]);
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT name FROM sqlite_master WHERE tbl_name = 'chat_entries' AND type <> 'table'
                 ORDER BY name"
            ),
            [
                "chat_entries_become_head",
                "chat_entries_by_first_kept",
                "chat_entries_by_parent",
                "chat_entries_by_parent_id",
                "chat_entries_by_review",
                "chat_entries_by_sender",
                "chat_entries_by_session",
                "chat_entries_by_team",
                "chat_entries_draw_on_the_key",
                "chat_entries_draw_on_the_pool",
                "chat_entries_spend",
                "chat_entries_stored_delete",
                "chat_entries_stored_insert",
                "chat_entries_stored_update"
            ]
        );
        // The table's references to itself name it, not a table it was rebuilt from.
        let sql = rows::<String>(
            &conn,
            "SELECT sql FROM sqlite_master WHERE name = 'chat_entries'",
        );
        assert!(!sql[0].contains("chat_entries_new"), "{}", sql[0]);

        let insert = |sql: &str| conn.execute(sql, []);
        let good = [
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (2, 'system', 'You are...', '{\"folders\":[]}')",
            "INSERT INTO chat_entries (session_id, kind, text, context_json, parent_id)
                 VALUES (2, 'context', 'Date: ...', '{}', 6)",
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before, cost_nanos, prompt_tokens)
                 VALUES (1, 'compaction', 'Summary', 'a/b', 3, 120000, 9, 50000)",
        ];
        for sql in good {
            insert(sql).unwrap_or_else(|err| panic!("{sql}: {err}"));
        }
        let bad = [
            // A system prompt or a change needs its text and a JSON object.
            "INSERT INTO chat_entries (session_id, kind, text) VALUES (2, 'system', 'x')",
            "INSERT INTO chat_entries (session_id, kind, context_json) VALUES (2, 'context', '{}')",
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (2, 'context', 'x', '[]')",
            "INSERT INTO chat_entries (session_id, kind, text, context_json, model)
                 VALUES (2, 'system', 'x', '{}', 'a/b')",
            // A compaction needs its model, its first kept entry and its estimate.
            "INSERT INTO chat_entries (session_id, kind, text, model, tokens_before)
                 VALUES (1, 'compaction', 'S', 'a/b', 1)",
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id)
                 VALUES (1, 'compaction', 'S', 'a/b', 3)",
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before)
                 VALUES (1, 'compaction', 'S', 'a/b', 3, -1)",
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before, tool_calls)
                 VALUES (1, 'compaction', 'S', 'a/b', 3, 1, '[]')",
            // The columns belong to their kinds only.
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (1, 'notice', 'n', '{}')",
            "INSERT INTO chat_entries (session_id, kind, text, tokens_before)
                 VALUES (1, 'user', 'q', 5)",
            "INSERT INTO chat_entries (session_id, kind, text, first_kept_id)
                 VALUES (1, 'user', 'q', 1)",
            // References hold: to an entry that exists.
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before)
                 VALUES (1, 'compaction', 'S', 'a/b', 999, 1)",
            "INSERT INTO chat_entries (session_id, kind, text, parent_id) VALUES (1, 'user', 'q', 999)",
            "INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'bogus', 'x')",
        ];
        for sql in bad {
            assert!(insert(sql).is_err(), "accepted: {sql}");
        }
        // Each new entry became its session's head.
        assert_eq!(rows::<String>(&conn, HEADS), ["1:9", "2:8", "3:-"]);
    }

    #[test]
    fn an_account_has_many_directors_and_one_checked_row_of_settings_that_goes_with_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES
                 (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of) VALUES (1, 'Personal', 1), (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
                 VALUES (1, 1, 1, 'Director', 'a/b', 'foreman', 1);
             INSERT INTO director_settings (user_id) VALUES (1);",
        )
        .unwrap();
        // A new row has the default allowance and no hidden tools or policies.
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT user_id || '|' || allowance_nanos || '|' || hidden_toolsets || '|'
                        || tool_policies FROM director_settings"
            ),
            ["1|5000000000|[]|{}"]
        );
        let insert = |sql: &str| conn.execute(sql, []);
        // An account may start as many as it likes.
        insert(
            "INSERT INTO chat_sessions (user_id, team_id, title, model, role, budget_nanos)
             VALUES (1, 1, 'Another', 'a/b', 'foreman', 1)",
        )
        .unwrap();
        insert("INSERT INTO director_settings (user_id) VALUES (2)").unwrap();
        for bad in [
            "UPDATE director_settings SET allowance_nanos = 0",
            "INSERT INTO director_settings (user_id) VALUES (1)",
            "INSERT INTO director_settings (user_id) VALUES (9)",
            "UPDATE director_settings SET hidden_toolsets = '{}'",
            "UPDATE director_settings SET tool_policies = '[]'",
            "UPDATE director_settings SET tool_policies = 'x'",
        ] {
            assert!(insert(bad).is_err(), "accepted: {bad}");
        }
        // An account's settings go with it.
        insert("DELETE FROM users WHERE id = 2").unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT group_concat(user_id) FROM director_settings",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "1"
        );
    }

    #[test]
    fn the_schema_marks_only_chats_nobody_hired_and_keeps_deleted_spend_whole() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                 VALUES (1, 'Chat', 'a/b', 'foreman', 1);
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                 VALUES (2, 'Hire', 'a/b', 'worker', 1, 1);
             UPDATE chat_sessions SET starred_at = 'x', archived_at = 'y' WHERE id = 1;",
        )
        .unwrap();
        let run = |sql: &str| conn.execute_batch(sql);
        let spend = |columns: &str, values: &str| {
            format!(
                "INSERT INTO deleted_spend (day, review, calls, unpriced_calls, cost_nanos{columns})
                 VALUES ({values})"
            )
        };
        run(&spend(
            ", provider, model",
            "'2026-11-17', 0, 2, 1, 5, 'openrouter', 'm'",
        ))
        .unwrap();
        run(&spend("", "'2026-11-17', 1, 1, 0, 0")).unwrap();
        for bad in [
            // A hire may be archived since migration 60, but not starred.
            "UPDATE chat_sessions SET starred_at = 'x' WHERE id = 2".to_owned(),
            spend("", "'2026-11-17T00:00:00.000Z', 0, 1, 0, 0"),
            spend("", "'2026-13-01', 0, 1, 0, 0"),
            spend("", "'2026-11-17', 2, 1, 0, 0"),
            spend("", "'2026-11-17', 0, 0, 0, 0"),
            spend("", "'2026-11-17', 0, 1, 2, 0"),
            spend("", "'2026-11-17', 0, 1, 0, -1"),
            spend(", provider", "'2026-11-17', 1, 1, 0, 0, 'openrouter'"),
            spend(
                ", provider, machine_id",
                "'2026-11-17', 0, 1, 0, 0, 'openrouter', 1",
            ),
        ] {
            assert!(run(&bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn context_limits_start_at_their_defaults_and_hold_their_ranges() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            conn.execute_batch(
                "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
                 INSERT INTO director_settings (user_id) VALUES (1);
                 INSERT INTO chat_sessions (id, title, model) VALUES (1, 'Chat', 'a/b');
                 INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 'hi');",
            )
        })
        .unwrap();
        assert_eq!(
            query::<String>(
                &db,
                "SELECT unattended_turns || ' ' || context_warn_tokens || ' '
                        || context_warn_percent || ' ' || context_warn_every_percent || ' '
                        || context_compact_percent || ' ' || context_compact_tokens
                 FROM director_settings"
            ),
            ["100 300000 50 10 75 10000000"]
        );
        // Each range's edges hold and the values just outside them don't, and only a tool
        // result carries a level.
        let set = |sql: &str| db.call_now(|conn| conn.execute_batch(sql));
        for (column, low, high) in [
            ("context_warn_tokens", 10_000, 10_000_000),
            ("context_warn_percent", 10, 90),
            ("context_warn_every_percent", 5, 50),
            ("context_compact_percent", 50, 100),
            ("context_compact_tokens", 50_000, 10_000_000),
        ] {
            let to = |value: i64| format!("UPDATE director_settings SET {column} = {value}");
            assert!(set(&to(low)).is_ok() && set(&to(high)).is_ok(), "{column}");
            assert!(
                set(&to(low - 1)).is_err() && set(&to(high + 1)).is_err(),
                "{column}"
            );
        }
        assert!(set("UPDATE chat_entries SET context_note_tokens = 64000").is_err());
        assert!(set("UPDATE chat_entries SET budget_note_nanos = 1").is_err());
        assert!(
            set(
                "INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name,
                                           is_error, context_note_tokens)
                 VALUES (1, 'tool_result', 'r', 'c', 't', 0, 64000)"
            )
            .is_ok()
        );
    }

    #[test]
    fn compaction_is_fast_or_cached_and_starts_cached() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            conn.execute_batch(
                "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
                 INSERT INTO director_settings (user_id) VALUES (1);",
            )
        })
        .unwrap();
        assert_eq!(
            query::<String>(&db, "SELECT compaction FROM director_settings"),
            ["cached"]
        );
        let set = |to: &str| {
            db.call_now(|conn| {
                conn.execute_batch(&format!("UPDATE director_settings SET compaction = '{to}'"))
            })
        };
        assert!(set("fast").is_ok() && set("cached").is_ok());
        assert!(set("Fast").is_err() && set("cheap").is_err());
    }

    /// A manager is at the top or hired, the Director only at the top, a worker only hired; deleting
    /// a chat takes what refers to it, and its account's count.
    #[test]
    fn a_chats_role_follows_the_hiring_rule_and_its_delete_takes_what_refers_to_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
               INSERT INTO orgs (id, name, personal_of) VALUES (1, 'P', 1);
               INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'P');
               INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                          parent_id, folders, starred_at)
                   VALUES (1, 1, 1, 'Project', 'a/b', 'manager', 1, NULL, '["/w"]', 'x'),
                          (2, 1, 1, 'Hire', 'a/b', 'worker', 1, 1, '[]', NULL),
                          (3, 1, 1, 'Talk', 'a/b', 'foreman', 1, NULL, '[]', NULL);
               INSERT INTO chat_entries (id, session_id, kind, text)
                   VALUES (1, 1, 'user', 'Fix it'), (2, 2, 'user', 'Brief');
               INSERT INTO chat_entries (id, session_id, kind, text, from_session_id)
                   VALUES (3, 1, 'user', 'Report', 2);
               INSERT INTO chat_queue (session_id, text, from_session_id) VALUES (1, 'More', 2);
               INSERT INTO chat_timers (session_id, due_at, note, set_at)
                   VALUES (2, 'x', 'Check', 'x');"#,
        )
        .unwrap();
        let bytes = |conn: &Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT chat_bytes, (SELECT SUM(stored_bytes) FROM chat_sessions WHERE user_id = 1)
                 FROM users WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        let stored = bytes(&conn);
        assert!(stored.0 > 0 && stored.0 == stored.1, "{stored:?}");
        assert!(rows::<String>(&conn, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
        assert_eq!(rows::<String>(&conn, "PRAGMA integrity_check"), ["ok"]);

        let insert = |id: i64, role: &str, parent: Option<i64>| {
            conn.execute(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                            budget_nanos, parent_id)
                 VALUES (?1, 1, 1, 't', 'a/b', ?2, 1, ?3)",
                rusqlite::params![id, role, parent],
            )
        };
        assert!(insert(10, "manager", None).is_ok());
        assert!(insert(11, "manager", Some(10)).is_ok());
        assert!(insert(12, "foreman", Some(10)).is_err());
        assert!(insert(13, "worker", None).is_err());
        assert!(insert(14, "worker", Some(10)).is_ok());

        // Deleting a chat still takes what refers to it, and its account's count.
        conn.execute("DELETE FROM chat_sessions WHERE id = 1", [])
            .unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM chat_entries) + (SELECT COUNT(*) FROM chat_queue)
                        + (SELECT COUNT(*) FROM chat_timers)
                        + (SELECT COUNT(*) FROM chat_sessions WHERE id IN (1, 2))",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        let (counted, held) = bytes(&conn);
        assert_eq!(counted, held);
    }

    /// A hire may be archived; it may not be starred, nor on Autopilot.
    #[test]
    fn a_hire_may_be_archived_but_not_starred_nor_on_autopilot() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
               INSERT INTO orgs (id, name, personal_of) VALUES (1, 'P', 1);
               INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'P');
               INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                          parent_id, folders, starred_at, archived_at, autopilot)
                   VALUES (1, 1, 1, 'Project', 'a/b', 'manager', 1, NULL, '["/w"]', 'x', 'y', 1),
                          (2, 1, 1, 'Hire', 'a/b', 'worker', 1, 1, '[]', NULL, NULL, 0),
                          (3, 1, 1, 'Talk', 'a/b', 'foreman', 1, NULL, '[]', NULL, NULL, 0);
               INSERT INTO chat_entries (id, session_id, kind, text)
                   VALUES (1, 1, 'user', 'Fix it'), (2, 2, 'user', 'Brief');
               INSERT INTO chat_queue (session_id, text, from_session_id) VALUES (1, 'More', 2);
               INSERT INTO chat_timers (session_id, due_at, note, set_at)
                   VALUES (2, 'x', 'Check', 'x');"#,
        )
        .unwrap();
        let bytes = |conn: &Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT chat_bytes, (SELECT SUM(stored_bytes) FROM chat_sessions WHERE user_id = 1)
                 FROM users WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        let stored = bytes(&conn);
        assert!(stored.0 > 0 && stored.0 == stored.1, "{stored:?}");
        let set = |column: &str, to: &str| {
            conn.execute(
                &format!("UPDATE chat_sessions SET {column} = {to} WHERE id = 2"),
                [],
            )
        };
        assert!(set("archived_at", "'z'").is_ok());
        assert!(set("starred_at", "'z'").is_err());
        assert!(set("autopilot", "1").is_err());
        // Deleting a chat still takes what refers to it, and its account's count.
        conn.execute("DELETE FROM chat_sessions WHERE id = 1", [])
            .unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM chat_entries) + (SELECT COUNT(*) FROM chat_queue)
                        + (SELECT COUNT(*) FROM chat_timers)
                        + (SELECT COUNT(*) FROM chat_sessions WHERE id IN (1, 2))",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        let (counted, held) = bytes(&conn);
        assert_eq!(counted, held);
    }

    /// Migration 61: a chat's task list is NULL or a JSON array, which nothing else may be.
    #[test]
    fn the_schema_keeps_a_task_list_to_a_json_array_or_none() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
             VALUES (1, 'Chat', 'a/b', 'foreman', 1);",
        )
        .unwrap();
        let set = |to: &str| conn.execute("UPDATE chat_sessions SET tasks = ?1 WHERE id = 1", [to]);
        assert!(set("[]").is_ok() && set(r#"[{"title":"a","status":"done"}]"#).is_ok());
        assert!(
            conn.execute("UPDATE chat_sessions SET tasks = NULL WHERE id = 1", [])
                .is_ok()
        );
        for bad in ["{}", "not json", r#""text""#, "3"] {
            assert!(set(bad).is_err(), "accepted {bad}");
        }
    }

    /// Deleting a chat removes its entries, reviews, sub-chats and wiki pages' rows; for each, SQLite
    /// looks up what refers to it, which without an index is a scan of the whole table per row.
    #[test]
    fn every_reference_a_chats_delete_looks_up_has_an_index() {
        let db = Db::open_in_memory().unwrap();
        let unindexed = db
            .call_now(|conn| {
                let tables: Vec<String> = conn
                    .prepare(
                        "SELECT name FROM sqlite_master
                         WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut unindexed = Vec::new();
                for table in &tables {
                    let references: Vec<(String, String)> = conn
                        .prepare("SELECT \"table\", \"from\" FROM pragma_foreign_key_list(?1)")?
                        .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?;
                    for (parent, column) in references {
                        let deleted = [
                            "chat_sessions",
                            "chat_entries",
                            "tool_reviews",
                            "wiki_pages",
                        ];
                        if !deleted.contains(&parent.as_str()) {
                            continue;
                        }
                        // An index led by the column (a partial one only for the column's non-NULL
                        // rows, which every lookup is for), or the column as the table's rowid.
                        let indexed: bool = conn.query_row(
                            "SELECT EXISTS (SELECT 1 FROM pragma_index_list(?1) AS l,
                                                          pragma_index_info(l.name) AS i
                                            WHERE i.seqno = 0 AND i.name = ?2
                                              AND (NOT l.partial
                                                   OR (SELECT sql FROM sqlite_master
                                                       WHERE name = l.name)
                                                      LIKE '%WHERE ' || ?2 || ' IS NOT NULL'))
                                 OR EXISTS (SELECT 1 FROM pragma_table_info(?1)
                                            WHERE name = ?2 AND pk = 1 AND type = 'INTEGER')",
                            [table, &column],
                            |row| row.get(0),
                        )?;
                        if !indexed {
                            unindexed.push(format!("{table}.{column} refers to {parent}"));
                        }
                    }
                }
                Ok(unindexed)
            })
            .unwrap();
        assert!(unindexed.is_empty(), "{unindexed:#?}");
    }

    #[test]
    fn call_times_and_the_screens_share_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("director.db")).unwrap();
        db.call_now(|conn| {
            conn.execute_batch(
                "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
                 INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 'hi');
                 INSERT INTO chat_entries (id, session_id, kind, model, tool_calls)
                     VALUES (2, 1, 'assistant', 'a/b', '[]');
                 INSERT INTO chat_entries (id, session_id, kind, text, model, first_kept_id,
                                           tokens_before)
                     VALUES (3, 1, 'compaction', 's', 'a/b', 2, 10);
                 INSERT INTO tool_reviews (id, session_id, call_id, tool_name, arguments, stage,
                                           verdict, reason, cost_nanos, ms)
                     VALUES (1, 1, 'c', 'shell_run', '{}', 'screen', 'allow', 'r', 100, 1);",
            )?;
            let call_ms = |id: i64, ms: i64| {
                conn.execute(
                    "UPDATE chat_entries SET call_ms = ?2 WHERE id = ?1",
                    [id, ms],
                )
            };
            // A call's time fits a `u32`, on a reply or a compaction and nowhere else.
            assert!(call_ms(2, 0).is_ok());
            assert!(call_ms(3, 4_294_967_295).is_ok());
            assert!(call_ms(2, -1).is_err());
            assert!(call_ms(2, 4_294_967_296).is_err());
            assert!(call_ms(1, 5).is_err(), "a user entry has no call");
            let screen = |nanos: i64| {
                conn.execute(
                    "UPDATE tool_reviews SET screen_nanos = ?1 WHERE id = 1",
                    [nanos],
                )
            };
            // Jev's share is part of the review's cost.
            assert!(screen(0).is_ok());
            assert!(screen(100).is_ok());
            assert!(screen(101).is_err());
            assert!(screen(-1).is_err());
            Ok(())
        })
        .unwrap();
    }

    /// A database at `version` on a file in `dir`, made outside `Db`, as the server's was: the
    /// baseline with a project in it at 67, a stand-in table below it.
    fn database_at(dir: &Path, version: i64) -> std::path::PathBuf {
        let path = dir.join(format!("at-{version}.db"));
        let conn = Connection::open(&path).unwrap();
        if version == BASELINE_VERSION {
            conn.execute_batch(BASELINE).unwrap();
            conn.execute("INSERT INTO projects (name) VALUES ('kept')", [])
                .unwrap();
        } else {
            conn.execute_batch("CREATE TABLE projects (id INTEGER PRIMARY KEY, name TEXT);")
                .unwrap();
        }
        conn.pragma_update(None, "user_version", version).unwrap();
        path
    }

    /// The version, the schema cookie (which every schema change moves), the schema and the
    /// projects of a database.
    type Snapshot = (
        i64,
        i64,
        Vec<(String, String, String, Option<String>)>,
        Vec<String>,
    );

    fn snapshot(path: &Path) -> Snapshot {
        let conn = Connection::open(path).unwrap();
        let pragma = |name: &str| -> i64 {
            conn.pragma_query_value(None, name, |row| row.get(0))
                .unwrap()
        };
        (
            pragma("user_version"),
            pragma("schema_version"),
            master_rows(&conn),
            rows(&conn, "SELECT name FROM projects ORDER BY id"),
        )
    }

    #[test]
    fn a_database_at_this_builds_version_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        drop(Db::open(&path).unwrap());
        let before = snapshot(&path);

        let db = Db::open(&path).unwrap();
        let foreign_keys: bool = db
            .call_now(|conn| conn.pragma_query_value(None, "foreign_keys", |row| row.get(0)))
            .unwrap();
        assert!(foreign_keys, "on, though nothing was migrated");
        drop(db);

        assert_eq!(snapshot(&path), before);
        assert_eq!(
            (before.0, before.3),
            (SCHEMA_VERSION, vec!["kept".to_string()])
        );
    }

    /// Migration 68: a label is 1 to 60 characters, or NULL while it has failed, and goes with
    /// its entry.
    #[test]
    fn a_summary_is_short_and_goes_with_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 't');",
        )
        .unwrap();
        let store = |summary: Option<&str>| {
            conn.execute(
                "INSERT OR REPLACE INTO summaries (entry_id, summary, model, attempts, updated_at)
                 VALUES (1, ?1, 'openrouter:a/b:free', 1, 'now')",
                [summary],
            )
        };
        for summary in [None, Some("a"), Some(&*"é".repeat(60))] {
            store(summary).unwrap();
        }
        for summary in ["", &*"é".repeat(61)] {
            assert!(store(Some(summary)).is_err(), "{summary:?} was stored");
        }
        conn.execute("DELETE FROM chat_sessions", []).unwrap();
        assert_eq!(rows::<i64>(&conn, "SELECT count(*) FROM summaries"), [0]);
    }

    /// Migration 70 indexes the live pages there are, and not a deleted one.
    #[test]
    fn the_wiki_index_is_filled_from_the_pages_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO orgs (id, name) VALUES (1, 'o');
                 INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                 INSERT INTO wiki_pages (team_id, path, text, revision)
                 VALUES (1, 'how/release', 'Deploying a release.', 1),
                        (1, 'gone', 'A deploy that was deleted.', 2);
                 UPDATE wiki_pages SET text = NULL WHERE path = 'gone';",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO wiki_fts (wiki_fts, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .unwrap();
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT p.path FROM wiki_fts JOIN wiki_pages p ON p.id = wiki_fts.rowid
                 WHERE wiki_fts MATCH 'team:\"t1\" AND deploy'"
            ),
            ["how/release"]
        );
    }

    /// Migration 73: an import goes with its chat, and how far a transcript was read with its
    /// machine.
    #[test]
    fn an_import_goes_with_its_chat_and_a_read_transcript_with_its_machine() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'h');
             INSERT INTO machines (id, user_id, name, os, token_hash) VALUES (1, 1, 'm', 'linux', 'h');
             INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO memory_imports (session_id, machine_id) VALUES (1, 1);
             INSERT INTO memory_transcripts (machine_id, path, next_line, updated_at)
             VALUES (1, '/a.jsonl', 3, 'now');",
        )
        .unwrap();
        let bad = "INSERT INTO memory_transcripts (machine_id, path, next_line, updated_at)
                   VALUES (1, '/b.jsonl', -1, 'now')";
        assert!(conn.execute(bad, []).is_err());
        conn.execute("DELETE FROM chat_sessions", []).unwrap();
        assert!(rows::<i64>(&conn, "SELECT session_id FROM memory_imports").is_empty());
        assert_eq!(
            rows::<i64>(&conn, "SELECT next_line FROM memory_transcripts"),
            [3]
        );
        conn.execute("DELETE FROM machines", []).unwrap();
        assert!(rows::<i64>(&conn, "SELECT next_line FROM memory_transcripts").is_empty());
    }

    /// Migration 74: only a chat nobody hired is shared, and moving it to another team ends it.
    #[test]
    fn only_a_chat_nobody_hired_is_shared_and_a_move_ends_it() {
        let db = Db::open_in_memory().unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO orgs (id, name) VALUES (1, 'o');
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'a'), (2, 1, 'b');
             INSERT INTO chat_sessions (id, title, model, team_id, role, budget_nanos, shared_at)
             VALUES (1, 'chat', 'a/b', 1, 'foreman', 1, 'then'),
                    (2, 'other', 'a/b', 1, 'foreman', 1, 'then');
             INSERT INTO chat_sessions (id, title, model, team_id, role, budget_nanos, parent_id)
             VALUES (3, 'hire', 'a/b', 1, 'worker', 1, 1);",
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE chat_sessions SET shared_at = 'now' WHERE id = 3",
                []
            )
            .is_err()
        );
        let shared = |conn: &Connection| {
            rows::<i64>(
                conn,
                "SELECT id FROM chat_sessions WHERE shared_at IS NOT NULL ORDER BY id",
            )
        };
        conn.execute("UPDATE chat_sessions SET team_id = 1, title = 'x'", [])
            .unwrap();
        assert_eq!(shared(&conn), [1, 2]);
        conn.execute(
            "UPDATE chat_sessions SET team_id = 2 WHERE id IN (1, 3)",
            [],
        )
        .unwrap();
        assert_eq!(shared(&conn), [2]);
    }

    /// Migration 72: the accounts there were wait for Remember past chats, a later one doesn't,
    /// and a chat's memory run goes with it.
    #[test]
    fn older_accounts_wait_to_remember_and_a_run_goes_with_its_chat() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO users (id, email, name, password_hash)
                 VALUES (1, 'a@x', 'A', 'h'), (2, 'b@x', 'B', 'h');
                 INSERT INTO director_settings (user_id, unattended_turns) VALUES (2, 20);",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (3, 'c@x', 'C', 'h');
             INSERT INTO director_settings (user_id) VALUES (3);",
        )
        .unwrap();
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT user_id || ':' || memory || ':' || (memory_from IS NOT NULL) || ':'
                        || unattended_turns
                 FROM director_settings ORDER BY user_id"
            ),
            ["1:1:1:100", "2:1:1:20", "3:1:0:100"]
        );
        assert!(
            conn.execute("UPDATE director_settings SET memory = 2", [])
                .is_err()
        );
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO memory_runs (session_id, through_id, updated_at) VALUES (1, 5, 'now');",
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO memory_runs (session_id, attempts, updated_at) VALUES (1, -1, 'now')",
                []
            )
            .is_err()
        );
        conn.execute("DELETE FROM chat_sessions", []).unwrap();
        assert_eq!(rows::<i64>(&conn, "SELECT count(*) FROM memory_runs"), [0]);
    }

    #[test]
    fn a_database_from_before_the_baseline_is_refused_and_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        for version in [1, 30, 66] {
            let path = database_at(dir.path(), version);
            let before = snapshot(&path);

            let err = Db::open(&path).err().expect("refused").to_string();

            assert!(
                err.contains(&format!("version {version},"))
                    && err.contains("director-0.1.0-7ef1364a16"),
                "{err}"
            );
            assert_eq!(snapshot(&path), before);
        }
    }

    #[test]
    fn a_later_migration_runs_once_numbered_from_68() {
        let later = ["CREATE TABLE later (id INTEGER PRIMARY KEY);"];
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.db");
        let at_baseline = database_at(dir.path(), BASELINE_VERSION);
        for path in [&fresh, &at_baseline] {
            for _ in 0..2 {
                // A second run would fail on the table that's there.
                migrate(&mut Connection::open(path).unwrap(), &later, &[]).unwrap();
            }
            let conn = Connection::open(path).unwrap();
            let version: i64 = conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, 68);
            assert_eq!(rows::<i64>(&conn, "SELECT count(*) FROM later"), [0]);
        }
        assert_eq!(
            rows::<String>(
                &Connection::open(&at_baseline).unwrap(),
                "SELECT name FROM projects"
            ),
            ["kept"]
        );
    }

    /// A migration's step runs once, right after its SQL, in its transaction.
    #[test]
    fn a_migrations_step_runs_once_after_its_sql() {
        let later = ["CREATE TABLE later (id INTEGER PRIMARY KEY);"];
        let step: Backfill = |conn| {
            conn.execute("INSERT INTO later DEFAULT VALUES", [])
                .map(drop)
        };
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        for _ in 0..2 {
            migrate(&mut Connection::open(&path).unwrap(), &later, &[(68, step)]).unwrap();
        }
        let conn = Connection::open(&path).unwrap();
        assert_eq!(rows::<i64>(&conn, "SELECT count(*) FROM later"), [1]);
    }

    /// Migration 84 starts each team's pool at the most its members had as an allowance, and a
    /// team whose members set none at $5; a team made after it starts at $5.
    #[test]
    fn each_pool_starts_at_its_members_allowance() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        let mut conn = Connection::open(&path).unwrap();
        // Migration 84 is the seventeenth.
        migrate(&mut conn, &MIGRATIONS[..16], BACKFILLS).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, name, email, password_hash)
                 VALUES (1, 'a', 'a@x', 'h'), (2, 'b', 'b@x', 'h');
             INSERT INTO orgs (id, name) VALUES (1, 'o');
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'both'), (2, 1, 'none');
             INSERT INTO team_members (team_id, user_id) VALUES (1, 1), (1, 2);
             INSERT INTO director_settings (user_id, allowance_nanos)
                 VALUES (1, 2000000000), (2, 7000000000);",
        )
        .unwrap();
        migrate(&mut conn, MIGRATIONS, BACKFILLS).unwrap();
        conn.execute(
            "INSERT INTO teams (id, org_id, name) VALUES (3, 1, 'new')",
            [],
        )
        .unwrap();
        let left = |team| crate::pool::of(&conn, team).unwrap().unwrap().left.nanos();
        assert_eq!(
            (left(1), left(2), left(3)),
            (7_000_000_000, 5_000_000_000, 5_000_000_000)
        );
    }

    /// Migration 80 keeps the rules a chat had, and lets them be 8,000 characters, on a chat
    /// nobody hired only.
    #[test]
    fn the_rules_are_kept_and_may_be_8000_characters() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        let mut conn = Connection::open(&path).unwrap();
        // Migration 80 is the thirteenth.
        migrate(&mut conn, &MIGRATIONS[..12], BACKFILLS).unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model, rules) VALUES (1, 't', 'a/b', 'Be brief.');
             INSERT INTO chat_sessions (id, title, model, parent_id, role, budget_nanos)
             VALUES (2, 'h', 'a/b', 1, 'worker', 1000);",
        )
        .unwrap();
        migrate(&mut conn, MIGRATIONS, BACKFILLS).unwrap();

        assert_eq!(
            rows::<String>(&conn, "SELECT rules FROM chat_sessions WHERE id = 1"),
            ["Be brief."]
        );
        let set = |id: i64, chars: usize| {
            conn.execute(
                "UPDATE chat_sessions SET rules = ?2 WHERE id = ?1",
                rusqlite::params![id, "r".repeat(chars)],
            )
        };
        assert!(set(1, 8_000).is_ok());
        assert!(set(1, 8_001).is_err());
        assert!(set(2, 10).is_err(), "a hire holds no rules");
    }

    /// Migration 71's step fills the links of the live pages there are.
    #[test]
    fn the_wiki_links_are_filled_from_the_pages_there_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = database_at(dir.path(), BASELINE_VERSION);
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO orgs (id, name) VALUES (1, 'o');
                 INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                 INSERT INTO wiki_pages (team_id, path, text, revision)
                 VALUES (1, 'index', 'See [[how/release]] and [[ops]].', 1),
                        (1, 'gone', 'Was [[how/release]].', 2);
                 UPDATE wiki_pages SET text = NULL WHERE path = 'gone';",
            )
            .unwrap();
        let db = Db::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT p.path || ' > ' || l.target FROM wiki_links l
                 JOIN wiki_pages p ON p.id = l.page_id ORDER BY l.target"
            ),
            ["index > how/release", "index > ops"]
        );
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
