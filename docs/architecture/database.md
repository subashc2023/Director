# The database

Director keeps all its state in one SQLite file. This page covers the file, how its schema
changes, the connections that use it, and the indexes and triggers the code relies on. Part of
the [architecture map](../ARCHITECTURE.md) (principle 2). Backing it up is in
[hosting.md](../hosting.md).

## One file

- **Where:** `<data dir>/director.db` (`DIRECTOR_DATA_DIR`, `data` by default). Files attached to
  chats are kept beside it, in `<data dir>/files` ([chat](chat.md#files)), and the master key in
  `<data dir>/secret.key` ([accounts](accounts.md#keys)).
- **WAL mode.** `Db::open` turns it on and refuses to start without it (on a network filesystem,
  say). Readers then see the last committed state, and neither block the writer nor wait for it.
- **`synchronous=FULL`,** SQLite's default, kept: a committed transaction survives power loss,
  because redoing agent work costs money.
- **Foreign keys on** for the writer, and every connection waits up to 5 s for a lock.
- *Rejected:* Postgres and the like (principle 2); a pool crate (r2d2, deadpool-sqlite), a
  dependency for about 60 lines.

## The schema

The schema is a baseline and the migrations after it (`db.rs`).

- **A new database** gets `crates/directord/src/db/baseline.sql`, the schema the first 67
  migrations made, at version 67. A test holds the baseline's hash, so it never changes.
- **`MIGRATIONS`** holds the ones after it, numbered from 68. `PRAGMA user_version` counts them.
  The list is append only: an entry is never edited or reordered once it has shipped.
- **`BACKFILLS`** holds a migration's step that SQL can't do, by version, run right after that
  migration's SQL in the same transaction: 71's reads the links out of the wiki's pages
  ([wiki](wiki.md#links)). Append only, as `MIGRATIONS` is.
- **One transaction** applies what is pending. Foreign keys are off meanwhile, as SQLite's
  procedure for rebuilding a table requires, and `PRAGMA foreign_key_check` must find none broken
  before the commit.
- **Refused, with nothing changed:** a database a newer build has migrated, and one from before
  the baseline (versions 1 to 66). The latter needs one run of director-0.1.0-7ef1364a16, the
  last release before the baseline, which brings it to 67.
- **`cargo test` writes the whole current schema** to `crates/directord/schema.sql`. CI fails on a
  stale copy.

The first 67 migrations are in `db.rs` at director-0.1.0-7ef1364a16 and earlier; plans written
before the baseline name them by number.

## The writer

`Db` holds one writing connection behind a mutex.

- **`Db::call`** runs a closure with it on a blocking thread, so disk I/O never stalls the async
  runtime, and counts how long it waited for the connection.
- **It serializes.** A read that decides a write sees nothing change in between: the pool's check
  and hold, a claim on a chat, queueing a message, a compare-and-set on an ask. These stay on the
  writer.
- **A panic while holding it** poisons the lock, and every later request would panic too. So the
  process exits instead (`poison.rs`), and systemd starts it again.
- **A temporary table**, `step_notes`, is the writer's own: the note a running step's first tool
  result ends with, and a context note's level. It is never on disk, so a crash leaves no note.

## Read connections

Reads that only report run beside the writer, on read-only connections (`Db::read`,
`plans/read-connections.md`).

- **Four of them** (`READERS`), opened by `Db::open` after the writer has migrated the file, so
  each sees the schema whole. A semaphore hands them out; a connection lost to a panic is opened
  again by the next read.
- **One snapshot.** `f(&Connection)` runs on a blocking thread inside one deferred transaction, so
  every statement in it sees the same committed state, as on the writer. It gets `&Connection`,
  not `&mut`, so it can't start a transaction of its own, and `PRAGMA query_only` refuses any
  write.
- **What runs there:** pure reads only.
  - the ledger;
  - `history_search`'s pages and `history_read`;
  - the session list (`Chat::sessions`: `GET /api/sessions` and every list stream);
  - the Agents page (`Chat::agents_page`);
  - a chat's state (`Chat::state`: `GET /api/sessions/:id` and every events stream);
  - the team view and its stream;
  - a chat's export and the account's export;
  - the wiki tools' reads (`wiki_list`, `wiki_read`, `wiki_search`, `wiki_find`), and the wiki's
    `GET .../page`, `.../find` and `.../graph`.
- **What a read may miss:** a write under way. It sees the state from just before, as a read
  queued behind that write would have a moment earlier. No read moved here decides a write.
- **The tests.** A database in memory has no readers: `read` runs on the writer, so every test
  still runs the same closures. *Rejected:* shared-cache memory databases for the tests'
  readers. Shared cache locks by table, which isn't how WAL readers behave.

## Waits and the load line

Each connection kind counts how long a request waited for it, in buckets from 0.1 ms to 1 s and
over. Once a minute the daemon logs a `load` line (`load.rs`) with the writer's calls and the p50
and p99 of their waits (`db_calls`, `db_wait_p50_ms`, `db_wait_p99_ms`), and the same for the read
connections (`db_read_calls`, `db_read_wait_p50_ms`, `db_read_wait_p99_ms`). The rest of the line
is in [hosting.md](../hosting.md).

## Indexes for spend

Spend is read by chat, then time ([spend](spend.md)):

```sql
CREATE INDEX chat_entries_spend ON chat_entries (session_id, created_at)
    WHERE kind IN ('assistant', 'compaction');
CREATE INDEX tool_reviews_by_session ON tool_reviews (session_id, created_at);
```

- **Partial,** on the two kinds of entry that hold a cost (`chat_entries`' CHECK), so an agent's
  spend reads its tree's calls, not its tool results and messages.
- **The ledger's window.** Its `p.at >= ?2`, pushed into each arm of `SPEND`, seeks to the window
  instead of reading every entry. A test holds the ledger's query plan to these indexes, as
  `EXPLAIN QUERY PLAN` shows it.
- *Rejected:* an index on `created_at` alone, which would read every account's calls in the
  window; a covering index with the costs, larger, for a read that is now small anyway.

## Triggers

**Storage counts** (`storage.rs`, [accounts](accounts.md#storage-limits)) are kept inside the
statement that writes, cascades included:

- An entry's or a review's UTF-8 bytes, plus 200 for the row, go into its chat's `stored_bytes`,
  and on into `users.chat_bytes`. A file attached to a chat counts there too: 200, plus its name,
  plus its bytes.
- A wiki revision's bytes, plus 100, go into its page's `revision_bytes`, and the page's text plus
  those into `teams.wiki_bytes`.
- There are two levels so that a cascade's order doesn't matter.

**A team's pool** ([spend](spend.md#the-pool)) is kept the same way: a cost stored in
`chat_entries`, `tool_reviews` or `tool_spend` adds to its team's `pools.spent_nanos` and to that
clock hour's `pool_hours` row, which keeps a day; and a new team gets its pool, with $5
(`teams_have_a_pool`). So the check before a call reads one row, not the team's spend.

**The wiki's search index** (`wiki_fts`, [wiki](wiki.md#search)) follows `wiki_pages`: a live page
joins it when it is written, and leaves it, as it was, when it changes, is deleted or goes with its
team. An update of a page's `revision_bytes` leaves it be.

**Invariants** the code relies on:

- a new entry becomes its chat's `head_id` (`chat_entries_become_head`);
- a hired agent is in the account of the agent that hired it;
- a chat with an account has a team, at creation and after;
- a stored file's row never changes (`chat_files_immutable`);
- a chat that moves to another team, however it moved, is no longer shared
  (`chat_sessions_unshare`, [chat](chat.md#sharing)).

Plans: `plans/collapse-migrations.md`, `plans/read-connections.md`, `plans/storage-limits.md`,
`plans/host-load-and-tenancy.md`.
