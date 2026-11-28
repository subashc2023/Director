# The 67 migrations become one baseline, and `cargo test` writes the schema down

Status: approved 2026-11-28. Open question 9 of `plans/repo-cleanup.md` asked whether the Debian
server's database is the only Director database; you answered yes, and "Collapse the migrations".
Done 2026-11-28: merged in pull request #25 as `8617e4f` and deployed as director-0.1.0-8617e4f5f1,
which left the server's database as it was.

This is the first of repo-cleanup's Next plans ("Collapse the 62 migrations"; there are 67 now).
It changes how a database is created, not what is in one: the server's database is left exactly as
it is, and a new one comes out the same.

## Goal

1. **A database at version 67 is untouched.** The server's database is at 67. The new code reads
   its `user_version`, finds it current and returns, as today's code does: no schema or data change,
   and `user_version` stays 67. Migrations after the baseline are numbered from 68, so the same
   counter keeps working.
2. **A new database gets the baseline** and ends up with exactly the schema the 67 migrations
   made: the same `sqlite_master` rows (type, name, table and SQL text) as the server's.
3. **It is proved before anything is deleted.** While the old migrations still exist, a test builds
   one database with them and one from the baseline and compares their `sqlite_master` rows
   exactly; and a one-off compares both with the server's schema. The results go in Progress.
4. **A database from before the collapse is refused, never half-migrated.** One at a version from 1
   to 66 stops the daemon at startup with an error that says to upgrade it first with a release from
   before the collapse (director-0.1.0-7ef1364a16, the last one). One above what the build knows is
   refused as today.
5. **`cargo test` writes the schema** to `crates/directord/schema.sql`, the way it writes the
   TypeScript bindings, and CI fails on a stale copy.
6. **Tests:** those that only checked how a migration upgraded old rows go (listed below); the rules
   they also checked on the current schema stay, on a new database.
7. **Docs:** AGENTS.md's "Don't touch" line, ARCHITECTURE and hosting say how it works now.

Not the goal: changing the schema. The baseline is today's schema, text for text, untidy column
order and all.

## What's there now

- **The migrations** are `MIGRATIONS` in `crates/directord/src/db.rs:15-1558`, 67 strings and 1,544
  lines. "Append only: never edit or reorder an entry once it has shipped" (`db.rs:13-14`).
  `SCHEMA_VERSION` is their count (`db.rs:1561`).
- **`migrate`** (`db.rs:1761-1796`) runs with foreign keys off, in one transaction. It reads
  `user_version` (`:1765`), refuses a newer database (`:1766-1772`), returns at once when current
  (`:1773-1775`), else runs each pending migration and sets `user_version` after each (`:1776-1781`),
  then refuses to commit if `PRAGMA foreign_key_check` finds a broken reference (`:1782-1793`).
- **The tests** are `db.rs:1798-4359`, 2,560 lines and 46 tests. 37 build a database at an old
  version (`MIGRATIONS[..N]`, `version_3_database` at `:1872`, `version_19_database` at `:3095`)
  and check how its rows were upgraded; 21 of those also check rules of the current schema
  (CHECKs, triggers, cascades).
- **Nothing else names them.** `MIGRATIONS`, `SCHEMA_VERSION` and `user_version` appear only in
  db.rs. db.rs is the same at `main` (`1e1084d`) and at the deployed tag director-0.1.0-7ef1364a16.
- **No seed data.** Every `INSERT` in the migrations copies rows that already exist
  (`INSERT … SELECT`: `db.rs:104`, `:152`, `:387-391`, `:410`, `:573`, `:817`, `:1242`, `:1367`),
  and every `UPDATE` outside a trigger body rewrites existing rows (`:190` to `:1481`). On a new
  database they touch nothing. The equivalence test checks that too: every table is empty after the
  67 migrations.
- **The server's schema** (dumped read-only on 2026-11-28): `user_version` 67, 34 tables, 48
  indexes, 24 triggers, no views.
- **The bindings:** `.cargo/config.toml:3` points ts-rs at `apps/web/app/bindings`, and every
  `cargo test` rewrites them. A stale copy is caught by the typecheck in `pnpm check` (the web app
  stops compiling), and release-linux.ps1 refuses a dirty tree (`scripts/release-linux.ps1:18`).
- **The docs:** AGENTS.md:27 says not to touch "the migrations already in `db.rs` (add new ones)".
  ARCHITECTURE cites migrations by number about 35 times ("`visibility.rs`, migration 13"), and its
  Not built section says new modules get "their tables in `db.rs` migrations" (`:1229`). hosting.md's
  rollback (`docs/hosting.md:173-175`) puts the pre-upgrade snapshot back "since a newer build may
  have migrated the database".

## Options and picks

1. **What the baseline is.**
   - **The migrated schema's own SQL texts, in the order SQLite holds them** (my pick). That is
     `SELECT sql FROM sqlite_master ORDER BY rowid` on a database the 67 migrations made, leaving out
     what SQLite makes itself (`sqlite_sequence`, the `sqlite_autoindex_*` indexes). SQLite records
     an `ALTER TABLE … ADD COLUMN` by editing the table's `CREATE TABLE` text, and a rebuilt table
     keeps its last `CREATE` text, so these texts are the schema. Replayed in rowid order, each
     object is made after what it stands on (a table before its indexes and triggers), and triggers
     on the same table keep their order, which is the order SQLite fires them in. The result is the
     server's rows exactly, which the test can check by string equality.
   - Hand-written, tidy `CREATE TABLE`s. Easier to read, but the text would differ from the
     server's, so a new database and the server's would no longer match row for row, the proof
     becomes "the same meaning", and a later table rebuild would start from two different texts.
   - Keep the migrations and add only the snapshot. Nothing to prove, but the 1,544 lines and the
     upgrade tests stay, and every new database replays 67 steps.
2. **Where the baseline lives.**
   - **`crates/directord/src/db/baseline.sql`, read with `include_str!`** (my pick). The texts must
     stay byte for byte; a `.sql` file keeps them as they are, editors show it as SQL, and db.rs
     drops to about 1,600 lines.
   - Inline in db.rs as a string. One file, but 900 lines of SQL in a Rust string.
3. **The snapshot's path.**
   - **`crates/directord/schema.sql`** (my pick): beside the crate that owns the schema, outside
     `src/` because nothing compiles it, and not in `data/`. It is what a new database has now:
     the baseline plus every migration after it. Today it is the same text as the baseline; it
     moves on with migration 68, while the baseline stays.
   - `docs/schema.sql`. The docs are written by hand; a generated file there invites edits.
4. **How a stale snapshot is caught.**
   - **The test writes the file, and fails when the committed copy was stale and `CI` is set**
     (my pick). Locally it behaves like the bindings: `cargo test` brings it up to date and git
     shows the change. CI checks out what was committed, so a migration pushed without its
     `schema.sql` fails there. Nothing type-checks `schema.sql`, so without that a stale copy would
     go unnoticed.
   - Fail whenever it was stale, locally too. Stricter, but every schema change fails one local run.
5. **The migrations after the baseline.** `MIGRATIONS` stays, empty, as "the migrations after the
   baseline, numbered from 68". `SCHEMA_VERSION` is `67 + MIGRATIONS.len()`. `migrate` takes the list
   as an argument, so a test can run a made-up migration 68 against both a new database and one at
   67.
6. **ARCHITECTURE's migration numbers.**
   - **Leave them as history, with one sentence saying where they are** (my pick): db.rs at
     director-0.1.0-7ef1364a16 and earlier, as plans are cited. Each citation names its module or
     table too, so it still leads somewhere.
   - Rewrite all 35 to name tables instead. Churn, and the plans cite the numbers anyway.

## The tests that go, and what stays

Upgrade-only, removed with the migrations (16): `migration_4_picks_the_default_model_…`, 5, 6, 7, 8,
9, 20 (`…_leaves_keys_and_projects_unclaimed_…`), 22, 28, 35, 36, 42, 44, 46, 50, 54; with the
helpers `version_3_database`, `version_19_database`, `schema_of` and `row_counts`.

Mixed (21): `migration_4_moves_…`, 10, 11, 12, 13, 14, 15, 17, 19, 20 (`…_gives_each_account_a_team_…`),
24, 27, 29, 30, 31, 32, 41, 51, 52, 57 and 58, 60. Their upgrade assertions go; their checks of the
current schema (a CHECK's range, a trigger moving the head, a cascade, a unique key) move to tests
on a new database, named for the rule, not the migration. A check the current schema no longer
holds (migration 29's one foreman per account, which 41 lifted) goes with the upgrade.

Kept as they are, renamed where the name cites a migration: the wait counters, the reopen test,
34 (a share per machine and team), 43, 59, 61, the index-per-reference test, and the newer-build
refusal.

## Steps

One commit each, about 200 lines, not counting the deleted migrations and the generated SQL.
`cargo test -p directord` passes at each.

1. **This plan**, and its row in plans/README.md.
2. **The snapshot and the proof.** A test writes `schema.sql` from a database the 67 migrations
   made (`-- user_version 67`, then each text in rowid order). Another builds a database by running
   `schema.sql` and compares it with the migrated one: every `sqlite_master` row (type, name, table,
   SQL, in rowid order, SQLite's own rows included), and every table empty in both. A one-off diffs
   `schema.sql`, run by `sqlite3`, against the server's dump.
3. **The schema's rules on a new database.** The 21 mixed tests become tests of the current schema
   on `Db::open_in_memory`, still against the migrations, so they are known to pass before the
   baseline replaces them.
4. **The baseline replaces the migrations.** `baseline.sql` is a copy of step 2's `schema.sql`.
   `migrate` runs it on a database at 0 and sets 67; refuses 1 to 66; then runs the migrations after
   67. The 16 upgrade-only tests and the proof test go. New tests: a database at 67 keeps its rows,
   its `schema_version` cookie (so its schema wasn't touched) and its `user_version`; one at 1 to 66
   is refused and left as it was; a made-up migration 68 runs once on a new database and once on
   one at 67; the newer-build refusal still holds. `schema.sql` must come out unchanged.
5. **The docs.** AGENTS.md: "the baseline (`db/baseline.sql`) and the migrations after it in
   `db.rs` (add new ones); `crates/directord/schema.sql` (`cargo test` writes it)". ARCHITECTURE: the
   sentence on old migration numbers, and the Not built line. hosting.md: a rollback to a release from
   before the collapse still works, and a database older than 67 needs director-0.1.0-7ef1364a16
   first. README's checks list names `schema.sql` beside the bindings.

## Risks, rollback and what you'll see

- **A new database differs from the server's.** Step 2 proves it doesn't, row for row, against both
  the migrations and the server's dump, before step 4 deletes anything.
- **An old database somewhere.** You said the server's is the only one. Any other (a local test or
  QA database below 67) is refused with the error above rather than damaged; delete it, or open it
  once with director-0.1.0-7ef1364a16.
- **Branches in flight with a migration.** One that appended migration 68 to the old list conflicts;
  it moves to the new, empty list and keeps its number.
- **Rollback.** The schema at 67 is the same before and after, so a release from before the
  collapse runs against a database this one made or kept, and upgrade.sh's rollback works as today.
  Reverting these commits needs nothing done to any database.
- **Deploy.** Nothing requires one. On the next deploy the server's database is at 67 and nothing
  runs.
- **What you'll see:** nothing in the app. In the repo: db.rs about 2,800 lines shorter,
  `src/db/baseline.sql`, and `schema.sql`, which shows every later schema change as a diff.

## Open questions

None left. Picks 3, 4 and 6 are mine and easy to change after: say if you want the snapshot
elsewhere, a local failure on a stale one, or ARCHITECTURE's numbers rewritten.

## Progress

- 2026-11-28: drafted on branch `collapse-migrations`, from `main` at `1e1084d`. Measured: the test
  triage (a read of each of db.rs's 46 tests), every `INSERT` and `UPDATE` in the migrations, and
  the server's schema as dumped read-only.
- 2026-11-28, built on branch `collapse-migrations` (not pushed), one commit per step:
  - **Step 2, the proof:** `schema_sql_makes_the_schema_the_migrations_make` passed. `schema.sql`
    replayed on an empty database gave every `sqlite_master` row the 67 migrations make, SQLite's
    own included, in the same rowid order: 34 tables, 48 indexes, 24 triggers. Every table was
    empty after the migrations, with one exception: `sqlite_sequence` held `teams = 0`, left by
    migration 20's `INSERT INTO teams … SELECT` copying no rows. A missing counter means the same
    (the next team is 1 either way), so the baseline doesn't make it.
  - **Against the server:** `schema.sql`, and later `db/baseline.sql`, run by `sqlite3` on an empty
    file and dumped with the same query as the server's dump, matched it byte for byte (`cmp`),
    `user_version` line included.
  - **Step 3:** the 21 mixed tests became 20 (model visibility and pins share one), each named for
    its rule. Migration 31's "a chat with no role never pauses" still holds and stays.
  - **Step 4:** `schema.sql` came out unchanged after the baseline replaced the migrations. db.rs
    went from 4,359 lines to 1,595; its tests from 46 to 33: the 16 upgrade-only tests and the
    proof test went, and three came: a database at 67 keeps its rows, its `user_version` and its
    schema cookie (`PRAGMA schema_version`, which any schema change moves); one at 1, 30 or 66 is
    refused, naming director-0.1.0-7ef1364a16, and left as it was; a made-up migration 68 runs once
    on a new database and once on one at 67. A negative `user_version` is refused with them.
  - **Step 5:** AGENTS.md, ARCHITECTURE (principle 2, Not built), hosting (Schema versions) and
    README's checks list.
  - **`pnpm check`** passed with the docs in: 1,111 server tests (1,124 before the branch), the machine
    program's, 157 web tests and the web build, with no change to the bindings or `schema.sql`.
- 2026-11-28, after a review (no blockers; the 20 rule tests each kept every rule the old ones
  asserted):
  - **Line endings:** `baseline.sql` and `schema.sql` are LF in `.gitattributes`. `include_str!`
    keeps a file's bytes, where the migrations' Rust strings lost any CR. A release built from a
    CRLF checkout (`release-linux.ps1` on the Windows PC) would otherwise make databases unlike the
    server's.
  - **`the_baseline_is_never_edited`:** pins the baseline's SHA-256. schema.sql is made from the
    baseline, so it can't catch an edit.
  - **Foreign keys:** the test of a database at 67 checks they're on after it opens, as the old
    test of migrations 57 and 58 did.
- 2026-11-28: merged in pull request #25 (`8617e4f`) once its CI and then `main`'s passed, and
  deployed as director-0.1.0-8617e4f5f1. On the server, `user_version` (67), the schema cookie
  (`PRAGMA schema_version`, 236) and a hash of every `sqlite_master` row were the same before and
  after the upgrade, and the daemon logged no warnings.
