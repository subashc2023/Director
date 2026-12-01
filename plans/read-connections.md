# Read connections, and an index by time for spend

Status: approved 2026-12-01, when the user asked for both after a review of the project ("add the
read only connections and time index as well").

## The problem

`Db` is one SQLite connection behind one mutex (`db.rs`). Every query waits its turn, the
smallest write included. That was the right start, and the `load` line measures the wait.
Two kinds of read hold the lock longest, and both grow with use:

- **Reports over a whole history.** The ledger reads every model call an account ever made to
  find the last 30 days: `chat_entries` has no index by time, so each chat's entries are read
  through `chat_entries_by_session` and filtered (`ledger.rs`: "fine to about a million entries an
  account"). A budget check sums a tree's spend the same way, entry by entry, before every model
  call.
- **Reads that repeat.** Every open chat list reads the session list every 5 s, every open team
  view reads its tree every second while a turn runs, and every open chat reads its state every
  second. `history_search` reads up to 64 MB a call, in pages, so other queries get the
  connection between pages.

Meanwhile a running turn needs the same connection to store each step. More accounts on one
server means more of both.

## Goal

1. Long or repeated reads run on read-only connections of their own, beside the writer. In WAL
   mode a reader sees the last committed state and neither blocks the writer nor waits for it.
2. The ledger reads only the calls in its window, and a budget check only a tree's calls, not
   every entry.

No change to what any API returns.

## Not the goal

- Moving every read. A read that decides a write (the budget check and hold, a claim, queueing,
  a compare-and-set on an ask) relies on the one connection serializing them; it stays there.
- Full-text search for `history_search` (FTS5). Its own plan if chats outgrow 64 MB scans.
- A second writer. SQLite has one.

## Design

1. **`Db::read`.** Runs `f(&Connection)` on one of `READERS` (4) read connections, on a
   blocking thread, inside one deferred transaction: every statement in `f` sees the same
   snapshot, as on the writer, where nothing could write between them. `&Connection` rather than
   `&mut`: `f` can't start a transaction of its own, and `PRAGMA query_only` refuses any write.
2. **The pool.** A `Mutex<Vec<Connection>>` of free connections and a semaphore with `READERS`
   permits. `Db::open` opens them after the writer has migrated the file. A connection lost to a
   panic is opened again by the next read. A database in memory (the tests) has no readers:
   `read` runs on the writer, so every test still runs the same closures.
3. **Waits.** Reads count their wait in buckets of their own. The `load` line adds
   `db_read_calls`, `db_read_wait_p50_ms` and `db_read_wait_p99_ms`.
4. **What moves.** Pure reads only:
   - the ledger;
   - `history_search`'s pages and `history_read`;
   - the session list (`Chat::sessions`: `GET /api/sessions` and every list stream);
   - the Agents page (`Chat::agents_page`);
   - a chat's state (`Chat::state`: `GET /api/sessions/:id` and every events stream);
   - the team view and its stream;
   - a chat's export and the account's export.
5. **The index.** Migration 69:

   ```sql
   CREATE INDEX chat_entries_spend ON chat_entries (session_id, created_at)
       WHERE kind IN ('assistant', 'compaction');
   CREATE INDEX tool_reviews_by_session ON tool_reviews (session_id, created_at);
   ```

   Partial, on the two kinds that hold a cost (`chat_entries`' CHECK), keyed as the readers ask:
   by session, then time. The ledger's `p.at >= ?2`, pushed into `SPEND`'s arms, seeks to the
   window; a budget's sum reads a session's calls, not its tool results and messages. A test
   holds the ledger's query plan to the index, as `EXPLAIN QUERY PLAN` shows it.

## Options that lost

- **A pool crate** (r2d2, deadpool-sqlite): a dependency for about 60 lines.
- **Shared-cache memory databases for the tests' readers:** shared cache locks by table, which
  isn't how WAL readers behave, so the tests would check something else.
- **An index on `created_at` alone:** the ledger reads by account, then session; by time alone it
  would read every account's calls in the window.
- **A covering index with the costs:** larger, for a read that is now small anyway.

## Risks

- A read on a reader may see the state from just before a write that is under way, as a read
  queued behind that write would have a moment earlier. No read moved here decides a write.
- Four more open files and their page caches: small.

## Progress

- [x] `Db::read`, the pool and its waits, with tests: a read runs while the writer is held, sees
  what was committed and one snapshot, can't write, and the readers run at once, one lost to a
  panic opened again.
- [x] The reads in Design 4 move. The chat tests' harness can open its database in a file
  (`harness_on_file`), and one test reads each moved route through it on the read connections.
- [x] Migration 69, and the ledger's plan test (`EXPLAIN QUERY PLAN` names both indexes).
- [x] Docs: `docs/architecture/database.md` (Read connections), `spend.md` (the ledger),
  `hosting.md` (the `load` line).
