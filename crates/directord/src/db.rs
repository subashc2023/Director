//! The daemon's only store: one SQLite file in WAL mode.

use std::error::Error;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension};

use crate::poison::exit_on_poison;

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
    // 4: chat sessions. `chat_sessions.user_id` is NULL for the session made from the transcript
    // that predates accounts; the first account adopts it (`sessions::adopt_orphan_sessions`).
    // `disabled_tools` is a JSON array of tool names. `chat_entries` is rebuilt (copy, drop,
    // rename: SQLite can't add a NOT NULL column without a default) with the same columns and the
    // same CHECK as migration 2, plus `session_id`. Nothing references `chat_entries`, so the drop
    // is safe with foreign keys on. Existing entries become one session, "Earlier conversation",
    // on the model of the newest assistant entry (else the daemon's old default). With no
    // entries, no session is made.
    "CREATE TABLE chat_sessions (
        id             INTEGER PRIMARY KEY,
        user_id        INTEGER REFERENCES users(id) ON DELETE CASCADE,
        title          TEXT NOT NULL,
        model          TEXT NOT NULL,
        disabled_tools TEXT NOT NULL DEFAULT '[]'
            CHECK (json_valid(disabled_tools) AND json_type(disabled_tools) = 'array'),
        created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX chat_sessions_by_user ON chat_sessions(user_id, updated_at);
    INSERT INTO chat_sessions (title, model, created_at, updated_at)
        SELECT 'Earlier conversation',
               COALESCE((SELECT model FROM chat_entries WHERE kind = 'assistant'
                         ORDER BY id DESC LIMIT 1), 'anthropic/claude-haiku-5.5'),
               (SELECT created_at FROM chat_entries ORDER BY id LIMIT 1),
               (SELECT created_at FROM chat_entries ORDER BY id DESC LIMIT 1)
        WHERE EXISTS (SELECT 1 FROM chat_entries);
    CREATE TABLE chat_entries_new (
        id                INTEGER PRIMARY KEY,
        session_id        INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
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
    ) STRICT;
    INSERT INTO chat_entries_new
            (id, session_id, kind, text, tool_calls, reasoning_details, tool_call_id, tool_name,
             is_error, model, cost_nanos, prompt_tokens, completion_tokens, created_at)
        SELECT id, (SELECT id FROM chat_sessions), kind, text, tool_calls, reasoning_details,
               tool_call_id, tool_name, is_error, model, cost_nanos, prompt_tokens,
               completion_tokens, created_at
        FROM chat_entries;
    DROP TABLE chat_entries;
    ALTER TABLE chat_entries_new RENAME TO chat_entries;
    CREATE INDEX chat_entries_by_session ON chat_entries(session_id, id);",
    // 5: prompt-cache tokens a model call reported (OpenRouter's `prompt_tokens_details`), both
    // NULL when not reported. Only assistant rows set them; the CHECK from migration 4 isn't
    // extended (SQLite can't alter it), `chat_store` is the only writer.
    "ALTER TABLE chat_entries ADD COLUMN cached_tokens INTEGER;
    ALTER TABLE chat_entries ADD COLUMN cache_write_tokens INTEGER;",
    // 6: tool settings, model routing, and API keys saved in the app.
    // - `hidden_toolsets`: JSON array of toolset ids the model isn't offered.
    // - `tool_policies`: JSON object, tool name -> "allow" | "ask" | "deny"; unset is allow.
    // - `awaiting_call_id`: the tool call a stopped turn waits on for the user's decision.
    // - `provider` and `route`: where model calls go (a provider id) and, for a provider that
    //   routes, which upstream serves them (JSON, a tagged route).
    // - `provider_keys`: keys saved in the app, sealed with AES-256-GCM; `name` is the key's
    //   environment variable.
    "ALTER TABLE chat_sessions ADD COLUMN hidden_toolsets TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE chat_sessions ADD COLUMN tool_policies TEXT NOT NULL DEFAULT '{}';
    ALTER TABLE chat_sessions ADD COLUMN awaiting_call_id TEXT;
    ALTER TABLE chat_sessions ADD COLUMN provider TEXT NOT NULL DEFAULT 'openrouter';
    ALTER TABLE chat_sessions ADD COLUMN route TEXT NOT NULL DEFAULT '{\"kind\":\"auto\"}';
    CREATE TABLE provider_keys (
        name       TEXT PRIMARY KEY,
        sealed     BLOB NOT NULL,
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;",
    // 7: `disabled_tools` becomes the migration-6 tool settings, then goes. A toolset whose tools
    // are all disabled is hidden; every other disabled tool is denied (still offered, but each
    // call gets an error). The toolsets are the ones of this build: projects (list_projects,
    // create_project) and usage (get_budget). The drop works because the column's only CHECK is
    // the one on the column itself.
    "UPDATE chat_sessions SET hidden_toolsets = json_insert(hidden_toolsets, '$[#]', 'projects')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.disabled_tools) AS d
                      WHERE d.value = 'list_projects')
          AND EXISTS (SELECT 1 FROM json_each(chat_sessions.disabled_tools) AS d
                      WHERE d.value = 'create_project');
    UPDATE chat_sessions SET hidden_toolsets = json_insert(hidden_toolsets, '$[#]', 'usage')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.disabled_tools) AS d
                      WHERE d.value = 'get_budget');
    UPDATE chat_sessions SET tool_policies = (
        SELECT json_group_object(d.value, 'deny')
        FROM json_each(chat_sessions.disabled_tools) AS d
        WHERE NOT (d.value IN ('list_projects', 'create_project')
                   AND EXISTS (SELECT 1 FROM json_each(chat_sessions.hidden_toolsets) AS h
                               WHERE h.value = 'projects'))
          AND NOT (d.value = 'get_budget'
                   AND EXISTS (SELECT 1 FROM json_each(chat_sessions.hidden_toolsets) AS h
                               WHERE h.value = 'usage'))
    );
    ALTER TABLE chat_sessions DROP COLUMN disabled_tools;",
    // 8: per-session routes (which upstream OpenRouter uses) are gone; OpenRouter picks.
    "ALTER TABLE chat_sessions DROP COLUMN route;",
    // 9: the provider an assistant entry's call went to (a `providers` id), which also says what
    // its `reasoning_details` hold: OpenRouter's reasoning details, or Anthropic's whole content
    // array. Every earlier assistant entry came from OpenRouter.
    "ALTER TABLE chat_entries ADD COLUMN provider TEXT;
    UPDATE chat_entries SET provider = 'openrouter' WHERE kind = 'assistant';",
    // 10: a session's transcript is a tree, so a user message can have versions (edits and
    // retries), each with its own branch. `parent_id` is the entry before this one in its
    // branch (NULL for a first message); `head_id` is the newest entry of the branch on screen,
    // and the transcript is the path from it back to the root. The trigger makes every new entry
    // the head. Every earlier session is one branch.
    // `thinking`: the reasoning text a reply came with, when the provider returned any. Earlier
    // replies get theirs from their stored native content.
    "ALTER TABLE chat_entries ADD COLUMN parent_id INTEGER REFERENCES chat_entries(id);
    ALTER TABLE chat_entries ADD COLUMN thinking TEXT;
    ALTER TABLE chat_sessions ADD COLUMN head_id INTEGER REFERENCES chat_entries(id);
    UPDATE chat_entries SET parent_id = (
        SELECT MAX(p.id) FROM chat_entries p
        WHERE p.session_id = chat_entries.session_id AND p.id < chat_entries.id
    );
    UPDATE chat_sessions SET head_id = (
        SELECT MAX(id) FROM chat_entries WHERE session_id = chat_sessions.id
    );
    UPDATE chat_entries SET thinking = (
        SELECT NULLIF(group_concat(CASE
                WHEN chat_entries.provider = 'openrouter'
                     AND json_extract(d.value, '$.type') = 'reasoning.text'
                    THEN NULLIF(json_extract(d.value, '$.text'), '')
                WHEN chat_entries.provider = 'openrouter'
                     AND json_extract(d.value, '$.type') = 'reasoning.summary'
                    THEN NULLIF(json_extract(d.value, '$.summary'), '')
                WHEN chat_entries.provider = 'anthropic'
                     AND json_extract(d.value, '$.type') = 'thinking'
                    THEN NULLIF(json_extract(d.value, '$.thinking'), '')
            END, char(10) || char(10)), '')
        FROM json_each(chat_entries.reasoning_details) AS d
    )
    WHERE kind = 'assistant' AND reasoning_details IS NOT NULL;
    CREATE INDEX chat_entries_by_parent ON chat_entries(session_id, parent_id);
    CREATE TRIGGER chat_entries_become_head AFTER INSERT ON chat_entries
    BEGIN
        UPDATE chat_sessions SET head_id = NEW.id WHERE id = NEW.session_id;
    END;",
    // 11: a session's thinking level (`chat_completions::Effort`); NULL: the model's default.
    "ALTER TABLE chat_sessions ADD COLUMN effort TEXT
        CHECK (effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'));",
    // 12: the most tokens a session's replies may use (`CallOptions::max_output_tokens`); NULL:
    // the daemon's default. The upper bound is a `u32`'s.
    "ALTER TABLE chat_sessions ADD COLUMN max_output_tokens INTEGER
        CHECK (max_output_tokens BETWEEN 1 AND 4294967295);",
    // 13: which models an account's model picker shows (`visibility`). `rules` is the account's
    // whole list as a JSON array, replaced as one; no row means no rules.
    "CREATE TABLE model_visibility (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        rules      TEXT NOT NULL CHECK (json_valid(rules) AND json_type(rules) = 'array'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;",
    // 14: how long a tool result's tool ran, in milliseconds (`ChatEntry::ToolResult`); NULL when
    // it didn't run, and for every earlier result. Migration 4's CHECK can't be altered, but a
    // column can bring its own. The upper bound is a `u32`'s.
    "ALTER TABLE chat_entries ADD COLUMN duration_ms INTEGER
        CHECK (duration_ms IS NULL
               OR (kind = 'tool_result' AND duration_ms BETWEEN 0 AND 4294967295));",
    // 15: the models an account pinned to the top of its model dropdown (`pins`). `pins` is the
    // account's whole list as a JSON array, replaced as one; no row means no pins.
    "CREATE TABLE model_pins (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        pins       TEXT NOT NULL CHECK (json_valid(pins) AND json_type(pins) = 'array'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;",
    // 16: an account's workspaces (`workspaces`), each a name and its directories as a JSON
    // array, replaced as one; and the workspace a session is in, which deleting the workspace
    // takes it out of. The app checks the workspace is the session's account's.
    "CREATE TABLE workspaces (
        id         INTEGER PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        dirs       TEXT NOT NULL CHECK (json_valid(dirs) AND json_type(dirs) = 'array'),
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX workspaces_by_user ON workspaces(user_id);
    ALTER TABLE chat_sessions ADD COLUMN workspace_id INTEGER
        REFERENCES workspaces(id) ON DELETE SET NULL;
    CREATE INDEX chat_sessions_by_workspace ON chat_sessions(workspace_id);",
    // 17: workspaces give way to each session's own folders (`folders`): a JSON array of paths,
    // replaced as one. A session that was in a workspace keeps its directories; then the
    // workspaces go. SQLite drops the column in place once its index is gone.
    "ALTER TABLE chat_sessions ADD COLUMN folders TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(folders) AND json_type(folders) = 'array');
    UPDATE chat_sessions SET folders = (
        SELECT json_group_array(dir.value ->> 'path')
        FROM workspaces w, json_each(w.dirs) dir
        WHERE w.id = chat_sessions.workspace_id)
    WHERE workspace_id IS NOT NULL;
    DROP INDEX chat_sessions_by_workspace;
    ALTER TABLE chat_sessions DROP COLUMN workspace_id;
    DROP TABLE workspaces;",
    // 18: the tool call a turn is running whose effect is outside the database (a file write),
    // set just before it runs and cleared with its result: after a crash, `chat_store::repair`
    // answers it "outcome unknown", not "not run".
    "ALTER TABLE chat_sessions ADD COLUMN running_call_id TEXT;",
    // 19: machines, the computers running `director-machine` whose folders an account's chats
    // can work in (`machines`). A machine's token is stored only as its hex SHA-256, like a
    // login's, and so is a join code, which works once before `expires_at`. A session's
    // `machine_id` is the machine its folders are on; NULL: the daemon's own disk ("This
    // computer"). Removing a machine first takes its sessions off it (the reference has no ON
    // DELETE action, so a machine still in use can't be deleted by mistake). AUTOINCREMENT: an id
    // is never reused, since the relay keys requests by machine id and a poll that passed its
    // token check just before its machine was removed may still be waiting under that id.
    "CREATE TABLE machines (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        name         TEXT NOT NULL,
        os           TEXT NOT NULL,
        token_hash   TEXT NOT NULL UNIQUE,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX machines_by_user ON machines(user_id);
    CREATE TABLE machine_join_codes (
        code_hash  TEXT PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL
    ) STRICT;
    ALTER TABLE chat_sessions ADD COLUMN machine_id INTEGER REFERENCES machines(id);
    CREATE INDEX chat_sessions_by_machine ON chat_sessions(machine_id);",
    // 20: organizations and teams (`teams`). Every account has a personal org (`personal_of`)
    // with one team, "Personal", and is its owner and member. Saved keys, projects and chats
    // belong to a team; a chat stays its account's too, and private to it.
    // - `orgs.operator` marks the first account's personal org, at most one: its teams use the
    //   deployment's own keys (the environment and `.env`), and only its account may use "This
    //   computer". A stored mark, not "the lowest user id", so removing that account hands
    //   neither to the next one.
    // - Team ids are never reused (`AUTOINCREMENT`): the key store keys saved keys by team id
    //   in memory.
    // - A team's saved keys and projects go with it; a team that still has chats can't be
    //   deleted (no ON DELETE action, like `machine_id`).
    // - Backfill: each account gets its org and team, and its chats go to that team. Saved keys
    //   and projects go to the first account's team: there was only ever one account to own
    //   them. With no account at all, keys, projects and the pre-accounts chat stay unclaimed
    //   (NULL) until the first sign-up adopts them (`teams::adopt_unclaimed`).
    // - `provider_keys` is rebuilt (copy, drop, rename) to key it by team and name; nothing
    //   references it. Its `team_id` is NULL only while unclaimed.
    // - The triggers keep a chat with an account in a team from now on. They check only rows
    //   that are written, so a chat whose account row was deleted by hand (no account, so the
    //   backfill had no team to give it) stays as it was, until an account with that id signs
    //   up and adopts it.
    "CREATE TABLE orgs (
        id          INTEGER PRIMARY KEY,
        name        TEXT NOT NULL,
        personal_of INTEGER UNIQUE REFERENCES users(id) ON DELETE CASCADE,
        operator    INTEGER NOT NULL DEFAULT 0
            CHECK (operator IN (0, 1) AND (operator = 0 OR personal_of IS NOT NULL)),
        created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE UNIQUE INDEX orgs_one_operator ON orgs(operator) WHERE operator = 1;
    CREATE TABLE org_members (
        org_id  INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
        user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        role    TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'member')),
        PRIMARY KEY (org_id, user_id)
    ) STRICT;
    CREATE INDEX org_members_by_user ON org_members(user_id);
    CREATE TABLE teams (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        org_id     INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (org_id, name)
    ) STRICT;
    CREATE TABLE team_members (
        team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        PRIMARY KEY (team_id, user_id)
    ) STRICT;
    CREATE INDEX team_members_by_user ON team_members(user_id);
    INSERT INTO orgs (name, personal_of, operator)
        SELECT 'Personal', id, id = (SELECT MIN(id) FROM users) FROM users ORDER BY id;
    INSERT INTO org_members (org_id, user_id, role) SELECT id, personal_of, 'owner' FROM orgs;
    INSERT INTO teams (org_id, name) SELECT id, 'Personal' FROM orgs ORDER BY id;
    INSERT INTO team_members (team_id, user_id)
        SELECT t.id, o.personal_of FROM teams t JOIN orgs o ON o.id = t.org_id;
    ALTER TABLE chat_sessions ADD COLUMN team_id INTEGER REFERENCES teams(id);
    UPDATE chat_sessions SET team_id = (
        SELECT t.id FROM teams t JOIN orgs o ON o.id = t.org_id
        WHERE o.personal_of = chat_sessions.user_id)
    WHERE user_id IS NOT NULL;
    CREATE INDEX chat_sessions_by_team ON chat_sessions(team_id);
    ALTER TABLE projects ADD COLUMN team_id INTEGER REFERENCES teams(id) ON DELETE CASCADE;
    UPDATE projects SET team_id = (
        SELECT t.id FROM teams t JOIN orgs o ON o.id = t.org_id WHERE o.operator = 1);
    CREATE INDEX projects_by_team ON projects(team_id);
    CREATE TABLE provider_keys_new (
        team_id    INTEGER REFERENCES teams(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        sealed     BLOB NOT NULL,
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (team_id, name)
    ) STRICT;
    INSERT INTO provider_keys_new (team_id, name, sealed, updated_at)
        SELECT (SELECT t.id FROM teams t JOIN orgs o ON o.id = t.org_id WHERE o.operator = 1),
               name, sealed, updated_at
        FROM provider_keys;
    DROP TABLE provider_keys;
    ALTER TABLE provider_keys_new RENAME TO provider_keys;
    CREATE TRIGGER chat_sessions_new_in_a_team BEFORE INSERT ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;
    CREATE TRIGGER chat_sessions_stay_in_a_team BEFORE UPDATE OF user_id, team_id ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;",
    // 21: invites to an org (`orgs`). A token is stored only as its hex SHA-256, like a login's.
    // An invite is deleted when it is used, which is what makes it single-use, or revoked, and
    // works until `expires_at`. Accepting it joins its org with `role` and its teams, which
    // `invite_teams` lists so a deleted team drops out of the invites naming it.
    "CREATE TABLE invites (
        id         INTEGER PRIMARY KEY,
        org_id     INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
        role       TEXT NOT NULL CHECK (role IN ('admin', 'member')),
        token_hash TEXT NOT NULL UNIQUE,
        created_by INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        expires_at TEXT NOT NULL
    ) STRICT;
    CREATE INDEX invites_by_org ON invites(org_id);
    CREATE TABLE invite_teams (
        invite_id INTEGER NOT NULL REFERENCES invites(id) ON DELETE CASCADE,
        team_id   INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        PRIMARY KEY (invite_id, team_id)
    ) STRICT;
    CREATE INDEX invite_teams_by_team ON invite_teams(team_id);",
    // 22: the team that paid for an assistant entry's model call (`chat_store::insert_assistant`),
    // so a chat that moves to another team leaves what it spent with the team that paid; a
    // team's spend sums its entries (`orgs`). Earlier calls go to their chat's team: until now a
    // chat never changed teams. NULL for other entries, and once the team is deleted.
    "ALTER TABLE chat_entries ADD COLUMN team_id INTEGER REFERENCES teams(id) ON DELETE SET NULL;
    UPDATE chat_entries SET team_id = (
        SELECT s.team_id FROM chat_sessions s WHERE s.id = chat_entries.session_id)
    WHERE kind = 'assistant';
    CREATE INDEX chat_entries_by_team ON chat_entries(team_id);",
    // 23: the sentinel's reviews of tool calls (`sentinel`), one row each. `stage` is what decided
    // it: a `rule`, the cheap `screen` model, the reasoning `review` model, `unreviewed` (no review
    // could be made, so the user decides), or an `allowance` (the user's Run anyway on an earlier
    // denial). Its model calls count in the spend of its chat and of the team that paid
    // (`team_id`), like an assistant entry's. `arguments` is the call's, for matching an
    // allowance; `allowed_at` is set by Run anyway on a denial, and `used_by` names the call that
    // then ran on it. A tool result points at the review its call had (`review_id`).
    "CREATE TABLE tool_reviews (
        id             INTEGER PRIMARY KEY,
        session_id     INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        call_id        TEXT NOT NULL,
        tool_name      TEXT NOT NULL,
        arguments      TEXT NOT NULL,
        team_id        INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        stage          TEXT NOT NULL
            CHECK (stage IN ('rule', 'screen', 'review', 'unreviewed', 'allowance')),
        verdict        TEXT NOT NULL CHECK (verdict IN ('allow', 'deny', 'ask_user')),
        risk           TEXT CHECK (risk IN ('low', 'medium', 'high', 'critical')),
        summary        TEXT,
        reason         TEXT NOT NULL,
        screen_p       REAL CHECK (screen_p BETWEEN 0 AND 1),
        model          TEXT,
        cost_nanos     INTEGER NOT NULL DEFAULT 0 CHECK (cost_nanos >= 0),
        model_calls    INTEGER NOT NULL DEFAULT 0 CHECK (model_calls >= 0),
        unpriced_calls INTEGER NOT NULL DEFAULT 0
            CHECK (unpriced_calls BETWEEN 0 AND model_calls),
        ms             INTEGER NOT NULL CHECK (ms >= 0),
        allowed_at     TEXT,
        used_by        TEXT,
        created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX tool_reviews_by_call ON tool_reviews(session_id, call_id);
    CREATE INDEX tool_reviews_by_team ON tool_reviews(team_id);
    ALTER TABLE chat_entries ADD COLUMN review_id INTEGER REFERENCES tool_reviews(id);",
    // 24: three more kinds of transcript entry (`chat_store::ChatEntry`, `plans/harness-core.md`):
    // `system`, the system prompt from that entry on, and `context`, a change to it, each with the
    // snapshot it describes as a JSON object (`context_json`); and `compaction`, a summary of the
    // entries before `first_kept_id`, with the summary call's model, cost and tokens and the
    // estimate that set it off (`tokens_before`). SQLite can't alter a CHECK, so the table is
    // rebuilt with every column, the earlier kinds' rules unchanged. Inside the migrations'
    // transaction, with foreign keys on: the new table refers to itself by its own name (which
    // the rename turns into `chat_entries`), so dropping the old one leaves it alone; the
    // sessions' heads, the only other reference, are put aside while the old table goes. Rows
    // copy in id order, so each one's parent is already there.
    "CREATE TABLE chat_entries_new (
        id                 INTEGER PRIMARY KEY,
        session_id         INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        kind               TEXT NOT NULL,
        text               TEXT,
        tool_calls         TEXT,
        reasoning_details  TEXT,
        tool_call_id       TEXT,
        tool_name          TEXT,
        is_error           INTEGER,
        model              TEXT,
        cost_nanos         INTEGER,
        prompt_tokens      INTEGER,
        completion_tokens  INTEGER,
        created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        cached_tokens      INTEGER,
        cache_write_tokens INTEGER,
        provider           TEXT,
        parent_id          INTEGER REFERENCES chat_entries_new(id),
        thinking           TEXT,
        duration_ms        INTEGER
            CHECK (duration_ms IS NULL
                   OR (kind = 'tool_result' AND duration_ms BETWEEN 0 AND 4294967295)),
        team_id            INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        review_id          INTEGER REFERENCES tool_reviews(id),
        context_json       TEXT
            CHECK (context_json IS NULL
                   OR (kind IN ('system', 'context') AND json_valid(context_json)
                       AND json_type(context_json) = 'object')),
        first_kept_id      INTEGER REFERENCES chat_entries_new(id)
            CHECK (first_kept_id IS NULL OR kind = 'compaction'),
        tokens_before      INTEGER
            CHECK (tokens_before IS NULL OR (kind = 'compaction' AND tokens_before >= 0)),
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
            WHEN 'system' THEN text IS NOT NULL AND context_json IS NOT NULL
                AND tool_calls IS NULL AND reasoning_details IS NULL AND tool_call_id IS NULL
                AND tool_name IS NULL AND is_error IS NULL AND model IS NULL
                AND cost_nanos IS NULL AND prompt_tokens IS NULL AND completion_tokens IS NULL
            WHEN 'context' THEN text IS NOT NULL AND context_json IS NOT NULL
                AND tool_calls IS NULL AND reasoning_details IS NULL AND tool_call_id IS NULL
                AND tool_name IS NULL AND is_error IS NULL AND model IS NULL
                AND cost_nanos IS NULL AND prompt_tokens IS NULL AND completion_tokens IS NULL
            WHEN 'compaction' THEN text IS NOT NULL AND model IS NOT NULL
                AND first_kept_id IS NOT NULL AND tokens_before IS NOT NULL
                AND tool_calls IS NULL AND reasoning_details IS NULL AND tool_call_id IS NULL
                AND tool_name IS NULL AND is_error IS NULL
                AND (cost_nanos IS NULL OR cost_nanos >= 0)
                AND (prompt_tokens IS NULL OR prompt_tokens >= 0)
                AND (completion_tokens IS NULL OR completion_tokens >= 0)
            ELSE 0
        END)
    ) STRICT;
    INSERT INTO chat_entries_new
            (id, session_id, kind, text, tool_calls, reasoning_details, tool_call_id, tool_name,
             is_error, model, cost_nanos, prompt_tokens, completion_tokens, created_at,
             cached_tokens, cache_write_tokens, provider, parent_id, thinking, duration_ms,
             team_id, review_id)
        SELECT id, session_id, kind, text, tool_calls, reasoning_details, tool_call_id,
               tool_name, is_error, model, cost_nanos, prompt_tokens, completion_tokens,
               created_at, cached_tokens, cache_write_tokens, provider, parent_id, thinking,
               duration_ms, team_id, review_id
        FROM chat_entries ORDER BY id;
    CREATE TEMP TABLE heads AS
        SELECT id, head_id FROM chat_sessions WHERE head_id IS NOT NULL;
    UPDATE chat_sessions SET head_id = NULL WHERE head_id IS NOT NULL;
    DROP TABLE chat_entries;
    ALTER TABLE chat_entries_new RENAME TO chat_entries;
    UPDATE chat_sessions
        SET head_id = (SELECT h.head_id FROM temp.heads h WHERE h.id = chat_sessions.id)
        WHERE id IN (SELECT id FROM temp.heads);
    DROP TABLE temp.heads;
    CREATE INDEX chat_entries_by_session ON chat_entries(session_id, id);
    CREATE INDEX chat_entries_by_parent ON chat_entries(session_id, parent_id);
    CREATE INDEX chat_entries_by_team ON chat_entries(team_id);
    CREATE TRIGGER chat_entries_become_head AFTER INSERT ON chat_entries
    BEGIN
        UPDATE chat_sessions SET head_id = NEW.id WHERE id = NEW.session_id;
    END;",
    // 25: turn state that outlives the process (`plans/host-load-and-tenancy.md`). `turn` is the
    // kind of turn running in the session (`chat_store::TurnKind`), set in the transaction that
    // starts it and cleared when it ends; NULL: none. `chat_queue` holds the messages sent while a
    // turn runs (`chat_store::queue`) until a turn stores them. AUTOINCREMENT: an id is never
    // reused, since `DELETE /api/sessions/:id/queue/:id` takes one back by it, and a page that
    // hasn't seen its message stored must not take back a later one.
    "ALTER TABLE chat_sessions ADD COLUMN turn TEXT CHECK (turn IN ('messages', 'compaction'));
    CREATE TABLE chat_queue (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        text       TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX chat_queue_by_session ON chat_queue(session_id, id);",
    // 26: password reset links (`auth`): the server's owner makes one for an account that lost its
    // password and hands it over, since nothing is emailed. At most one per account, replaced by
    // the next. The token is stored only as its hex SHA-256, like a login's, and works once,
    // before `expires_at`. Deleting either account deletes the link.
    "CREATE TABLE password_resets (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        token_hash TEXT NOT NULL UNIQUE,
        created_by INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL
    ) STRICT;
    CREATE INDEX password_resets_by_creator ON password_resets(created_by);",
    // 27: the machine a chat's model runs on, for provider `machine` (`plans/machines-as-supply.md`):
    // one of the account's machines, whose model server it offers. It may be another machine than
    // the one its folders are on (`machine_id`). NULL for every other provider, and once that
    // machine is removed; the chat then makes no call until another model is picked.
    "ALTER TABLE chat_sessions ADD COLUMN model_machine_id INTEGER REFERENCES machines(id)
        CHECK (model_machine_id IS NULL OR provider = 'machine');",
    // 28: the Projects toolset is gone (`plans/foreman.md`): its id leaves the hidden toolsets and
    // its tools' policies go, so stored settings name only toolsets and tools that exist. The
    // `projects` table stays, unread, until dropping it is decided.
    "UPDATE chat_sessions SET hidden_toolsets = (
        SELECT json_group_array(h.value) FROM json_each(chat_sessions.hidden_toolsets) AS h
        WHERE h.value <> 'projects')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.hidden_toolsets) AS h
                      WHERE h.value = 'projects');
    UPDATE chat_sessions
        SET tool_policies = json_remove(tool_policies, '$.list_projects', '$.create_project')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.tool_policies) AS p
                      WHERE p.key IN ('list_projects', 'create_project'));",
    // 29: agents (`plans/foreman.md`). A chat with a role is an agent and has a budget: what it
    // may spend, in nanodollars; a plain chat has neither. `reserved_nanos` is the most its call
    // in flight can cost, held against its budget until the reply is stored (`budget`). One
    // foreman per account.
    "ALTER TABLE chat_sessions ADD COLUMN role TEXT
        CHECK (role IN ('foreman', 'manager', 'worker'));
    ALTER TABLE chat_sessions ADD COLUMN budget_nanos INTEGER
        CHECK ((budget_nanos IS NULL) = (role IS NULL) AND budget_nanos > 0);
    ALTER TABLE chat_sessions ADD COLUMN reserved_nanos INTEGER NOT NULL DEFAULT 0
        CHECK (reserved_nanos >= 0);
    CREATE UNIQUE INDEX chat_sessions_one_foreman ON chat_sessions (user_id)
        WHERE role = 'foreman';",
    // 30: agents' trees (`plans/foreman.md`). A manager or a worker names the agent that hired it,
    // in the same account; a foreman and a plain chat name none. A brief or a report is a user
    // entry, or a queued message, naming the agent that wrote it; the user's own name none.
    "ALTER TABLE chat_sessions ADD COLUMN parent_id INTEGER
        REFERENCES chat_sessions(id) ON DELETE CASCADE
        CHECK ((parent_id IS NULL) = (role IS NULL OR role = 'foreman'));
    ALTER TABLE chat_entries ADD COLUMN from_session_id INTEGER
        REFERENCES chat_sessions(id) ON DELETE SET NULL;
    ALTER TABLE chat_queue ADD COLUMN from_session_id INTEGER
        REFERENCES chat_sessions(id) ON DELETE SET NULL;
    CREATE INDEX chat_sessions_by_parent ON chat_sessions (parent_id);
    CREATE TRIGGER chat_sessions_hired_in_the_account BEFORE INSERT ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;
    CREATE TRIGGER chat_sessions_stay_in_the_account BEFORE UPDATE OF parent_id, user_id
        ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;",
    // 31: pausing (`plans/foreman.md`). Why an agent starts no turn on its own until the user's
    // next message: the user stopped it or a tree it is in, its tree ran too many turns since the
    // user's last word, or its budget ran short. A plain chat never pauses. `unattended_turns` is
    // kept on a tree's root: the turns agents' messages started in the tree since then.
    "ALTER TABLE chat_sessions ADD COLUMN paused TEXT
        CHECK (paused IS NULL
               OR (paused IN ('stopped', 'unattended', 'budget') AND role IS NOT NULL));
    ALTER TABLE chat_sessions ADD COLUMN unattended_turns INTEGER NOT NULL DEFAULT 0
        CHECK (unattended_turns >= 0);",
    // 32: the machine whose model server made an assistant or compaction entry's call, for
    // provider `machine` (`plans/foreman.md`, the ledger): its chat's model machine then
    // (`chat_store::insert_assistant`). Earlier calls go to their chat's model machine now, the
    // nearest record there is: until now nothing kept which machine made a call. NULL for every
    // other entry, and once that machine is removed.
    "ALTER TABLE chat_entries ADD COLUMN model_machine_id INTEGER
        REFERENCES machines(id) ON DELETE SET NULL
        CHECK (model_machine_id IS NULL OR provider = 'machine');
    UPDATE chat_entries SET model_machine_id = (
        SELECT s.model_machine_id FROM chat_sessions s WHERE s.id = chat_entries.session_id)
    WHERE provider = 'machine';",
    // 33: passkeys, sign-in's second step (`plans/machine-trust.md`, piece 4). `passkey_user` is
    // the account's WebAuthn user handle, a random UUID set when its first passkey is added. A
    // passkey row holds webauthn-rs's `Passkey` as JSON: the public key, its credential id
    // (also kept as a column, unique across accounts) and its signature counter. Only adds.
    "ALTER TABLE users ADD COLUMN passkey_user TEXT;
    CREATE UNIQUE INDEX users_passkey_user ON users (passkey_user)
        WHERE passkey_user IS NOT NULL;
    CREATE TABLE passkeys (
        id INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
        credential_id BLOB NOT NULL UNIQUE,
        passkey TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_used_at TEXT
    );
    CREATE INDEX passkeys_user ON passkeys (user_id);",
    // 34: the teams whose chats may use a machine's models, chosen by its owner
    // (`plans/shared-machine-models.md`). A row counts only while that owner may use the team
    // (`machines::model_access`). Only adds.
    "CREATE TABLE machine_model_teams (
        machine_id INTEGER NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
        team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        PRIMARY KEY (machine_id, team_id)
    ) STRICT;
    CREATE INDEX machine_model_teams_by_team ON machine_model_teams (team_id);",
    // 35: the Calculator toolset is gone (`plans/superagent.md`, Phase 2): as migration 28 did for
    // Projects, its id leaves the hidden toolsets and `calculate` leaves the tool policies, so
    // stored settings name only toolsets and tools that exist.
    "UPDATE chat_sessions SET hidden_toolsets = (
        SELECT json_group_array(h.value) FROM json_each(chat_sessions.hidden_toolsets) AS h
        WHERE h.value <> 'calculator')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.hidden_toolsets) AS h
                      WHERE h.value = 'calculator');
    UPDATE chat_sessions SET tool_policies = json_remove(tool_policies, '$.calculate')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.tool_policies) AS p
                      WHERE p.key = 'calculate');",
    // 36: tools are named `<toolset>_<verb>` (`plans/superagent.md`, Phase 2): each stored policy
    // moves to its tool's new name, in the order it had. Toolset ids stay as they were. Stored
    // calls and frozen system entries keep the names they were made under, which
    // `tools::canonical` maps.
    "UPDATE chat_sessions SET tool_policies = (
        SELECT json_group_object(
            CASE p.key
                WHEN 'get_budget' THEN 'usage_openrouter_credits'
                WHEN 'list_dir' THEN 'files_list'
                WHEN 'read_file' THEN 'files_read'
                WHEN 'search' THEN 'files_search'
                WHEN 'write_file' THEN 'files_write'
                WHEN 'edit_file' THEN 'files_edit'
                WHEN 'shell' THEN 'shell_run'
                WHEN 'delegate' THEN 'agents_delegate'
                WHEN 'overview' THEN 'agents_overview'
                ELSE p.key
            END,
            p.value)
        FROM json_each(chat_sessions.tool_policies) AS p)
    WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.tool_policies) AS p
                  WHERE p.key IN ('get_budget', 'list_dir', 'read_file', 'search', 'write_file',
                                  'edit_file', 'shell', 'delegate', 'overview'));",
    // 37: an account's model tiers (`tiers`): `fast`, `standard` and `strong`, each a model it
    // chose, as one JSON object replaced whole; no row means none chosen. Only adds.
    "CREATE TABLE model_tiers (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        tiers      TEXT NOT NULL CHECK (json_valid(tiers) AND json_type(tiers) = 'object'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;",
    // 38: a hired agent's type as it was at the hire (`agent_types::HiredAs`, JSON: name, source,
    // prompt), whose text its prompt says in place of the plain role's. NULL for a chat that
    // wasn't hired, and one hired before types. Only adds.
    "ALTER TABLE chat_sessions ADD COLUMN agent_type TEXT
        CHECK (agent_type IS NULL OR (json_valid(agent_type) AND role IN ('manager', 'worker')));",
    // 39: the team wiki (`wiki`). A page is a team's path and its text (NULL: deleted; its
    // history stays) at its newest revision; each revision names who made it, a person or an
    // agent's chat (NULL once that is gone). Only adds.
    "CREATE TABLE wiki_pages (
        id         INTEGER PRIMARY KEY,
        team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        path       TEXT NOT NULL CHECK (length(path) BETWEEN 1 AND 200),
        text       TEXT,
        revision   INTEGER NOT NULL CHECK (revision >= 1),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (team_id, path)
    ) STRICT;
    CREATE TABLE wiki_revisions (
        page_id    INTEGER NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
        revision   INTEGER NOT NULL,
        text       TEXT,
        user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
        session_id INTEGER REFERENCES chat_sessions(id) ON DELETE SET NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        PRIMARY KEY (page_id, revision),
        CHECK (user_id IS NULL OR session_id IS NULL)
    ) STRICT;",
    // 40: what a machine's MCP servers offer (`plans/mcp-on-machines.md`), as its last report
    // said (`FromMachine::Mcp`, held to the limits by `mcp_servers::checked`; JSON: an array of
    // servers, each with its tools and problems). NULL until it reports, which an older
    // director-machine never does. Only adds.
    "ALTER TABLE machines ADD COLUMN mcp_json TEXT
        CHECK (mcp_json IS NULL OR (json_valid(mcp_json) AND json_type(mcp_json) = 'array'));",
    // 41: one Director, many chats (`plans/director-chats.md`). Every chat nobody hired is a chat
    // with the account's Director (`role = 'foreman'`), so an account has as many as it starts.
    // Its budget is an allowance: what its tree may spend between the user's messages (`budget`),
    // the account's (`director_settings`, `director::DEFAULT_ALLOWANCE_NANOS` without a row) when
    // it starts. Every such chat, the existing Director's included, gets the default. The
    // CHECKs of migrations 29-31 hold: a foreman has a budget and no parent.
    // `director_settings` also holds the Director's tool settings, as JSON like a chat's, which
    // every chat with it shares: the existing Director chat's, taken here because once every chat
    // is a foreman, nothing tells which one it was.
    "DROP INDEX chat_sessions_one_foreman;
    CREATE TABLE director_settings (
        user_id         INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        allowance_nanos INTEGER NOT NULL DEFAULT 5000000000 CHECK (allowance_nanos > 0),
        hidden_toolsets TEXT NOT NULL DEFAULT '[]'
            CHECK (json_valid(hidden_toolsets) AND json_type(hidden_toolsets) = 'array'),
        tool_policies   TEXT NOT NULL DEFAULT '{}'
            CHECK (json_valid(tool_policies) AND json_type(tool_policies) = 'object')
    ) STRICT;
    INSERT INTO director_settings (user_id, hidden_toolsets, tool_policies)
        SELECT user_id, hidden_toolsets, tool_policies FROM chat_sessions
        WHERE role = 'foreman' AND user_id IS NOT NULL;
    UPDATE chat_sessions SET role = 'foreman', budget_nanos = 5000000000 WHERE parent_id IS NULL;",
    // 42: the Director's tools (`plans/director-chats.md`). A chat with the Director uses the
    // Director's tool settings (migration 41), so it keeps only its own No memory choice: `history`
    // and `wiki` hidden when it hid both, else nothing; its policies go. A hire keeps its copy.
    "UPDATE chat_sessions
        SET hidden_toolsets = CASE
                WHEN EXISTS (SELECT 1 FROM json_each(hidden_toolsets) WHERE value = 'history')
                 AND EXISTS (SELECT 1 FROM json_each(hidden_toolsets) WHERE value = 'wiki')
                THEN '[\"history\",\"wiki\"]'
                ELSE '[]'
            END,
            tool_policies = '{}'
        WHERE parent_id IS NULL;",
    // 43: star, archive and delete (`plans/director-chats.md`). A chat nobody hired may be
    // starred or archived, when; its hires go with it. A deleted chat's tree leaves its model
    // calls as `deleted_spend`, summed by what a team's spend and the ledger group them by
    // (`sessions::delete`): the team that paid, the account, the UTC day, a review's or a call's,
    // where it ran and the model. A team's spend and the ledger add them, so a delete lowers
    // neither. Their team, account and machine go to NULL with those, as an entry's do.
    "ALTER TABLE chat_sessions ADD COLUMN starred_at TEXT
        CHECK (starred_at IS NULL OR parent_id IS NULL);
    ALTER TABLE chat_sessions ADD COLUMN archived_at TEXT
        CHECK (archived_at IS NULL OR parent_id IS NULL);
    CREATE TABLE deleted_spend (
        team_id           INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        user_id           INTEGER REFERENCES users(id) ON DELETE SET NULL,
        day               TEXT NOT NULL CHECK (date(day) IS day),
        review            INTEGER NOT NULL CHECK (review IN (0, 1)),
        provider          TEXT,
        machine_id        INTEGER REFERENCES machines(id) ON DELETE SET NULL
            CHECK (machine_id IS NULL OR provider = 'machine'),
        model             TEXT,
        calls             INTEGER NOT NULL CHECK (calls > 0),
        unpriced_calls    INTEGER NOT NULL CHECK (unpriced_calls BETWEEN 0 AND calls),
        cost_nanos        INTEGER NOT NULL CHECK (cost_nanos >= 0),
        prompt_tokens     INTEGER CHECK (prompt_tokens >= 0),
        cached_tokens     INTEGER CHECK (cached_tokens >= 0),
        completion_tokens INTEGER CHECK (completion_tokens >= 0),
        CHECK (review = 0 OR (provider IS NULL AND model IS NULL AND prompt_tokens IS NULL))
    ) STRICT;
    CREATE INDEX deleted_spend_by_team ON deleted_spend (team_id);
    CREATE INDEX deleted_spend_by_user ON deleted_spend (user_id, day);",
    // 44: the Director's notes (`notes`) reach past a chat as past chats and the wiki do, so a No
    // memory chat, which migration 42 left hiding exactly those two, hides the notes too.
    "UPDATE chat_sessions SET hidden_toolsets = '[\"history\",\"notes\",\"wiki\"]'
        WHERE parent_id IS NULL AND hidden_toolsets = '[\"history\",\"wiki\"]';",
    // 45: wake timers (`plans/wake-timers.md`, `timers`). A chat's one pending "wake me in N
    // minutes": when it is due (UTC, as `created_at`), its note is queued as a message from the
    // chat itself, and the row goes. It goes with its chat. Only adds.
    "CREATE TABLE chat_timers (
        session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
        due_at     TEXT NOT NULL,
        note       TEXT NOT NULL CHECK (length(note) BETWEEN 1 AND 2000),
        set_at     TEXT NOT NULL
    ) STRICT;
    CREATE INDEX chat_timers_by_due ON chat_timers (due_at);",
    // 46: background commands (`plans/wake-timers.md`, `jobs`). A job a chat started with
    // `shell_start` on a machine (NULL: this computer), numbered by its id, which its machine knows
    // as `job-<id>`. `started`: the machine said it started. `ended_at` NULL: running. A job goes
    // with its chat, and with its machine, whose removal first ends its running jobs as lost. Each
    // stored policy of `shell_run`'s, the Director's and every hire's, becomes `shell_start`'s too,
    // so a chat that asks before a shell command asks before a background one.
    "CREATE TABLE shell_jobs (
        id         INTEGER PRIMARY KEY,
        session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        machine_id INTEGER REFERENCES machines(id) ON DELETE CASCADE,
        command    TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        started    INTEGER NOT NULL DEFAULT 0 CHECK (started IN (0, 1)),
        ended_at   TEXT
    ) STRICT;
    CREATE INDEX shell_jobs_running ON shell_jobs (machine_id) WHERE ended_at IS NULL;
    CREATE INDEX shell_jobs_running_in ON shell_jobs (session_id) WHERE ended_at IS NULL;
    UPDATE director_settings
        SET tool_policies = json_set(tool_policies, '$.shell_start',
                                     json_extract(tool_policies, '$.shell_run'))
        WHERE json_extract(tool_policies, '$.shell_run') IS NOT NULL;
    UPDATE chat_sessions
        SET tool_policies = json_set(tool_policies, '$.shell_start',
                                     json_extract(tool_policies, '$.shell_run'))
        WHERE json_extract(tool_policies, '$.shell_run') IS NOT NULL;",
    // 47: Claude Code and Codex as workers on their owner's machines
    // (`plans/subscription-workers.md`). `harnesses_json`: the coding CLIs a machine offers, as its
    // last report said (`FromMachine::Harnesses`, held to the limits by `harness::checked`; JSON:
    // an array of reports), NULL until it reports, which an older director-machine never does.
    // `harness_session`: a harness chat's conversation in its CLI (Claude Code's session uuid,
    // Codex's thread id), NULL until its first turn starts one. Only adds.
    "ALTER TABLE machines ADD COLUMN harnesses_json TEXT
        CHECK (harnesses_json IS NULL
               OR (json_valid(harnesses_json) AND json_type(harnesses_json) = 'array'));
    ALTER TABLE chat_sessions ADD COLUMN harness_session TEXT
        CHECK (harness_session IS NULL OR length(harness_session) BETWEEN 1 AND 100);",
    // 48: asks go up the tree (`plans/the-company.md`). `awaiting_with`: who answers the call in
    // `awaiting_call_id`, an agent it was sent up to; NULL is the user, as every ask was before.
    // Cleared with `awaiting_call_id`. `asks_go_to`: whether a hire's asks go to its hirer first or
    // straight to the user. `unattended_turns`: the turns a tree may run since the user last wrote
    // in it, which `agents::MAX_UNATTENDED_TURNS` fixed at 100 before. Only adds.
    "ALTER TABLE chat_sessions ADD COLUMN awaiting_with INTEGER
        REFERENCES chat_sessions(id) ON DELETE SET NULL;
    ALTER TABLE director_settings ADD COLUMN asks_go_to TEXT NOT NULL DEFAULT 'hirer'
        CHECK (asks_go_to IN ('hirer', 'user'));
    ALTER TABLE director_settings ADD COLUMN unattended_turns INTEGER NOT NULL DEFAULT 100
        CHECK (unattended_turns BETWEEN 10 AND 10000);",
    // 49: paid work a tool does besides the chat's own model calls (`plans/robust-tools.md`): web
    // searches and llm_map's calls, a row per tool call. Counted with the chat's entries and
    // reviews wherever spend is added up; a deleted chat's folds into `deleted_spend` as review 0.
    // `provider`: a service (`providers::services`, e.g. 'tavily') or the provider llm_map's calls
    // went to; `model`: llm_map's, NULL for a search. Only adds.
    "CREATE TABLE tool_spend (
        id                INTEGER PRIMARY KEY,
        session_id        INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        call_id           TEXT NOT NULL,
        team_id           INTEGER REFERENCES teams(id) ON DELETE SET NULL,
        provider          TEXT NOT NULL,
        model             TEXT,
        machine_id        INTEGER REFERENCES machines(id) ON DELETE SET NULL
            CHECK (machine_id IS NULL OR provider = 'machine'),
        calls             INTEGER NOT NULL CHECK (calls > 0),
        unpriced_calls    INTEGER NOT NULL DEFAULT 0 CHECK (unpriced_calls BETWEEN 0 AND calls),
        cost_nanos        INTEGER NOT NULL CHECK (cost_nanos >= 0),
        prompt_tokens     INTEGER CHECK (prompt_tokens >= 0),
        completion_tokens INTEGER CHECK (completion_tokens >= 0),
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX tool_spend_by_session ON tool_spend (session_id);
    CREATE INDEX tool_spend_by_team ON tool_spend (team_id);",
    // 50: the Usage toolset is gone (`plans/cleanup.md`, C1): as migration 35 did for the
    // Calculator, its id leaves the hidden toolsets and `usage_openrouter_credits` leaves the tool
    // policies, the Director's and every chat's. A hidden list is sent back whole and checked
    // (`tools::parse_hidden`), so one naming a toolset that doesn't exist would refuse every
    // later change to it.
    "UPDATE director_settings SET hidden_toolsets = (
        SELECT json_group_array(h.value) FROM json_each(director_settings.hidden_toolsets) AS h
        WHERE h.value <> 'usage')
        WHERE EXISTS (SELECT 1 FROM json_each(director_settings.hidden_toolsets) AS h
                      WHERE h.value = 'usage');
    UPDATE director_settings
        SET tool_policies = json_remove(tool_policies, '$.usage_openrouter_credits')
        WHERE EXISTS (SELECT 1 FROM json_each(director_settings.tool_policies) AS p
                      WHERE p.key = 'usage_openrouter_credits');
    UPDATE chat_sessions SET hidden_toolsets = (
        SELECT json_group_array(h.value) FROM json_each(chat_sessions.hidden_toolsets) AS h
        WHERE h.value <> 'usage')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.hidden_toolsets) AS h
                      WHERE h.value = 'usage');
    UPDATE chat_sessions
        SET tool_policies = json_remove(tool_policies, '$.usage_openrouter_credits')
        WHERE EXISTS (SELECT 1 FROM json_each(chat_sessions.tool_policies) AS p
                      WHERE p.key = 'usage_openrouter_credits');",
    // 51: compaction warnings (`plans/compaction-warnings.md`). An account's context limits
    // (`compaction::ContextLimits`): the first warning at the smaller of `context_warn_tokens` and
    // `context_warn_percent` of the window, then every `context_warn_every_percent` of it, and
    // compaction by itself at `context_compact_percent`. `context_note_tokens`: the warning level
    // a tool result's context note reported, so each level is told once. Only adds.
    "ALTER TABLE director_settings ADD COLUMN context_warn_tokens INTEGER NOT NULL DEFAULT 300000
        CHECK (context_warn_tokens BETWEEN 10000 AND 10000000);
    ALTER TABLE director_settings ADD COLUMN context_warn_percent INTEGER NOT NULL DEFAULT 50
        CHECK (context_warn_percent BETWEEN 10 AND 90);
    ALTER TABLE director_settings ADD COLUMN context_warn_every_percent INTEGER NOT NULL DEFAULT 10
        CHECK (context_warn_every_percent BETWEEN 5 AND 50);
    ALTER TABLE director_settings ADD COLUMN context_compact_percent INTEGER NOT NULL DEFAULT 75
        CHECK (context_compact_percent BETWEEN 50 AND 100);
    ALTER TABLE chat_entries ADD COLUMN context_note_tokens INTEGER
        CHECK (context_note_tokens IS NULL
               OR (kind = 'tool_result' AND context_note_tokens BETWEEN 1 AND 4294967295));",
    // 52: how an account's chats compact (`plans/cheap-compaction.md`, `compaction::Compactor`):
    // 'cached', the chat's own model sent its own request, mostly from the provider's cache; or
    // 'fast', the account's fast tier sent the transcript. Only adds.
    "ALTER TABLE director_settings ADD COLUMN compaction TEXT NOT NULL DEFAULT 'cached'
        CHECK (compaction IN ('cached', 'fast'));",
    // 53: what its owner says a machine is for (`plans/prompt-layers.md`), told to every agent
    // of theirs with the machine's stored facts (`context::machines_block`). Only adds.
    "ALTER TABLE machines ADD COLUMN about TEXT NOT NULL DEFAULT ''
        CHECK (length(about) <= 500);",
    // 54: what each account's chats and each team's wiki hold (`storage`,
    // `plans/storage-limits.md`): a row's counted columns in UTF-8 bytes, plus 200 for an entry's
    // or a review's row and indexes and 100 for a wiki page's or revision's. Triggers keep the
    // counts in the statement of every write, cascades included, in two levels: entries and
    // reviews into their chat's `stored_bytes`, which goes into its account's `chat_bytes`;
    // revisions into their page's `revision_bytes`, and a page's own text with that into its
    // team's `wiki_bytes` (an org's wiki is its teams' sum). Two levels so a cascade's order
    // doesn't matter: a deleted chat or page takes its whole count from the level above, and a
    // child's trigger that runs first only moves part of it there sooner. An account that signs
    // up with the id of one deleted by hand takes on the chats it left (`teams::adopt_unclaimed`).
    // The counts are filled from what's stored before the triggers start.
    "ALTER TABLE chat_sessions ADD COLUMN stored_bytes INTEGER NOT NULL DEFAULT 0
        CHECK (stored_bytes >= 0);
    ALTER TABLE users ADD COLUMN chat_bytes INTEGER NOT NULL DEFAULT 0 CHECK (chat_bytes >= 0);
    ALTER TABLE wiki_pages ADD COLUMN revision_bytes INTEGER NOT NULL DEFAULT 0
        CHECK (revision_bytes >= 0);
    ALTER TABLE teams ADD COLUMN wiki_bytes INTEGER NOT NULL DEFAULT 0 CHECK (wiki_bytes >= 0);
    UPDATE chat_sessions SET stored_bytes =
        (SELECT COALESCE(SUM(200 + COALESCE(octet_length(text), 0)
                             + COALESCE(octet_length(tool_calls), 0)
                             + COALESCE(octet_length(reasoning_details), 0)
                             + COALESCE(octet_length(thinking), 0)
                             + COALESCE(octet_length(context_json), 0)), 0)
         FROM chat_entries WHERE session_id = chat_sessions.id)
        + (SELECT COALESCE(SUM(200 + COALESCE(octet_length(arguments), 0)
                               + COALESCE(octet_length(summary), 0)
                               + COALESCE(octet_length(reason), 0)), 0)
           FROM tool_reviews WHERE session_id = chat_sessions.id);
    UPDATE users SET chat_bytes =
        (SELECT COALESCE(SUM(stored_bytes), 0) FROM chat_sessions WHERE user_id = users.id);
    UPDATE wiki_pages SET revision_bytes =
        (SELECT COALESCE(SUM(100 + COALESCE(octet_length(text), 0)), 0)
         FROM wiki_revisions WHERE page_id = wiki_pages.id);
    UPDATE teams SET wiki_bytes =
        (SELECT COALESCE(SUM(100 + COALESCE(octet_length(text), 0) + revision_bytes), 0)
         FROM wiki_pages WHERE team_id = teams.id);
    CREATE TRIGGER chat_entries_stored_insert AFTER INSERT ON chat_entries
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes + 200
            + COALESCE(octet_length(NEW.text), 0) + COALESCE(octet_length(NEW.tool_calls), 0)
            + COALESCE(octet_length(NEW.reasoning_details), 0)
            + COALESCE(octet_length(NEW.thinking), 0) + COALESCE(octet_length(NEW.context_json), 0)
            WHERE id = NEW.session_id;
    END;
    CREATE TRIGGER chat_entries_stored_update
        AFTER UPDATE OF session_id, text, tool_calls, reasoning_details, thinking, context_json
        ON chat_entries
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes - 200
            - COALESCE(octet_length(OLD.text), 0) - COALESCE(octet_length(OLD.tool_calls), 0)
            - COALESCE(octet_length(OLD.reasoning_details), 0)
            - COALESCE(octet_length(OLD.thinking), 0) - COALESCE(octet_length(OLD.context_json), 0)
            WHERE id = OLD.session_id;
        UPDATE chat_sessions SET stored_bytes = stored_bytes + 200
            + COALESCE(octet_length(NEW.text), 0) + COALESCE(octet_length(NEW.tool_calls), 0)
            + COALESCE(octet_length(NEW.reasoning_details), 0)
            + COALESCE(octet_length(NEW.thinking), 0) + COALESCE(octet_length(NEW.context_json), 0)
            WHERE id = NEW.session_id;
    END;
    CREATE TRIGGER chat_entries_stored_delete AFTER DELETE ON chat_entries
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes - 200
            - COALESCE(octet_length(OLD.text), 0) - COALESCE(octet_length(OLD.tool_calls), 0)
            - COALESCE(octet_length(OLD.reasoning_details), 0)
            - COALESCE(octet_length(OLD.thinking), 0) - COALESCE(octet_length(OLD.context_json), 0)
            WHERE id = OLD.session_id;
    END;
    CREATE TRIGGER tool_reviews_stored_insert AFTER INSERT ON tool_reviews
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes + 200
            + COALESCE(octet_length(NEW.arguments), 0) + COALESCE(octet_length(NEW.summary), 0)
            + COALESCE(octet_length(NEW.reason), 0)
            WHERE id = NEW.session_id;
    END;
    CREATE TRIGGER tool_reviews_stored_update
        AFTER UPDATE OF session_id, arguments, summary, reason ON tool_reviews
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes - 200
            - COALESCE(octet_length(OLD.arguments), 0) - COALESCE(octet_length(OLD.summary), 0)
            - COALESCE(octet_length(OLD.reason), 0)
            WHERE id = OLD.session_id;
        UPDATE chat_sessions SET stored_bytes = stored_bytes + 200
            + COALESCE(octet_length(NEW.arguments), 0) + COALESCE(octet_length(NEW.summary), 0)
            + COALESCE(octet_length(NEW.reason), 0)
            WHERE id = NEW.session_id;
    END;
    CREATE TRIGGER tool_reviews_stored_delete AFTER DELETE ON tool_reviews
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes - 200
            - COALESCE(octet_length(OLD.arguments), 0) - COALESCE(octet_length(OLD.summary), 0)
            - COALESCE(octet_length(OLD.reason), 0)
            WHERE id = OLD.session_id;
    END;
    CREATE TRIGGER chat_sessions_stored_change AFTER UPDATE OF stored_bytes ON chat_sessions
        WHEN OLD.user_id IS NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes - OLD.stored_bytes
            WHERE id = NEW.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_moved AFTER UPDATE OF user_id ON chat_sessions
        WHEN OLD.user_id IS NOT NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes WHERE id = NEW.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_delete AFTER DELETE ON chat_sessions
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
    END;
    CREATE TRIGGER users_stored_insert AFTER INSERT ON users
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes
            + (SELECT COALESCE(SUM(stored_bytes), 0) FROM chat_sessions WHERE user_id = NEW.id)
            WHERE id = NEW.id;
    END;
    CREATE TRIGGER wiki_revisions_stored_insert AFTER INSERT ON wiki_revisions
    BEGIN
        UPDATE wiki_pages SET revision_bytes = revision_bytes + 100
            + COALESCE(octet_length(NEW.text), 0)
            WHERE id = NEW.page_id;
    END;
    CREATE TRIGGER wiki_revisions_stored_update AFTER UPDATE OF page_id, text ON wiki_revisions
    BEGIN
        UPDATE wiki_pages SET revision_bytes = revision_bytes - 100
            - COALESCE(octet_length(OLD.text), 0)
            WHERE id = OLD.page_id;
        UPDATE wiki_pages SET revision_bytes = revision_bytes + 100
            + COALESCE(octet_length(NEW.text), 0)
            WHERE id = NEW.page_id;
    END;
    CREATE TRIGGER wiki_revisions_stored_delete AFTER DELETE ON wiki_revisions
    BEGIN
        UPDATE wiki_pages SET revision_bytes = revision_bytes - 100
            - COALESCE(octet_length(OLD.text), 0)
            WHERE id = OLD.page_id;
    END;
    CREATE TRIGGER wiki_pages_stored_insert AFTER INSERT ON wiki_pages
    BEGIN
        UPDATE teams SET wiki_bytes = wiki_bytes + 100 + COALESCE(octet_length(NEW.text), 0)
            + NEW.revision_bytes
            WHERE id = NEW.team_id;
    END;
    CREATE TRIGGER wiki_pages_stored_update AFTER UPDATE OF team_id, text, revision_bytes
        ON wiki_pages
    BEGIN
        UPDATE teams SET wiki_bytes = wiki_bytes - 100 - COALESCE(octet_length(OLD.text), 0)
            - OLD.revision_bytes
            WHERE id = OLD.team_id;
        UPDATE teams SET wiki_bytes = wiki_bytes + 100 + COALESCE(octet_length(NEW.text), 0)
            + NEW.revision_bytes
            WHERE id = NEW.team_id;
    END;
    CREATE TRIGGER wiki_pages_stored_delete AFTER DELETE ON wiki_pages
    BEGIN
        UPDATE teams SET wiki_bytes = wiki_bytes - 100 - COALESCE(octet_length(OLD.text), 0)
            - OLD.revision_bytes
            WHERE id = OLD.team_id;
    END;",
    // 55: an index for each reference that deleting a chat looks up (`plans/storage-limits.md`).
    // With foreign keys on, SQLite looks for the rows referring to each row a delete removes, and
    // without an index whose first column is the referring one, that is a scan of the whole table
    // per row: a chat of 8,000 entries, which refer to each other, took 107 s to delete, holding the
    // one connection, and each chat, review and entry it removed scanned every account's entries.
    // Partial, since a lookup is never for NULL: they hold only the rows that refer to something.
    "CREATE INDEX chat_entries_by_parent_id ON chat_entries (parent_id)
        WHERE parent_id IS NOT NULL;
    CREATE INDEX chat_entries_by_first_kept ON chat_entries (first_kept_id)
        WHERE first_kept_id IS NOT NULL;
    CREATE INDEX chat_entries_by_review ON chat_entries (review_id) WHERE review_id IS NOT NULL;
    CREATE INDEX chat_entries_by_sender ON chat_entries (from_session_id)
        WHERE from_session_id IS NOT NULL;
    CREATE INDEX chat_sessions_by_head ON chat_sessions (head_id) WHERE head_id IS NOT NULL;
    CREATE INDEX chat_sessions_by_awaiting ON chat_sessions (awaiting_with)
        WHERE awaiting_with IS NOT NULL;
    CREATE INDEX chat_queue_by_sender ON chat_queue (from_session_id)
        WHERE from_session_id IS NOT NULL;
    CREATE INDEX wiki_revisions_by_session ON wiki_revisions (session_id)
        WHERE session_id IS NOT NULL;
    CREATE INDEX shell_jobs_by_session ON shell_jobs (session_id);",
    // 56: Autopilot (`plans/autopilot.md`): the sentinel decides the calls a tree would ask the
    // user about. Set on a chat nobody hired and read there for its whole tree, as
    // `unattended_turns` is; a hire's stays 0. Only adds.
    "ALTER TABLE chat_sessions ADD COLUMN autopilot INTEGER NOT NULL DEFAULT 0
        CHECK (autopilot IN (0, 1) AND (autopilot = 0 OR parent_id IS NULL));",
    // 57: a chat the user starts may be a manager (`plans/unified-director.md`): the Director has
    // no folder, and one with folders is its project's manager, at the top of its own tree. The
    // role rule becomes: `foreman` only at the top, `worker` only hired, `manager` either. SQLite
    // can't alter migration 30's CHECK, so the table is rebuilt (SQLite's documented procedure,
    // which `migrate` runs with foreign keys off: with them on, dropping the old table would delete
    // every row that refers to it). Every other column is as it was, in the same order, word for
    // word, so `SELECT *` copies the rows; the indexes and the triggers on it go with the old
    // table and are made again as they were. No trigger fires on the copy, so the accounts' stored
    // bytes stay. The rename runs in legacy mode: the triggers on other tables that name
    // `chat_sessions` can't be parsed while it is gone, and need no rewrite.
    "CREATE TABLE chat_sessions_new (
        id                INTEGER PRIMARY KEY,
        user_id           INTEGER REFERENCES users(id) ON DELETE CASCADE,
        title             TEXT NOT NULL,
        model             TEXT NOT NULL,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        hidden_toolsets   TEXT NOT NULL DEFAULT '[]',
        tool_policies     TEXT NOT NULL DEFAULT '{}',
        awaiting_call_id  TEXT,
        provider          TEXT NOT NULL DEFAULT 'openrouter',
        head_id           INTEGER REFERENCES chat_entries(id),
        effort            TEXT
            CHECK (effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max')),
        max_output_tokens INTEGER
            CHECK (max_output_tokens BETWEEN 1 AND 4294967295),
        folders           TEXT NOT NULL DEFAULT '[]'
            CHECK (json_valid(folders) AND json_type(folders) = 'array'),
        running_call_id   TEXT,
        machine_id        INTEGER REFERENCES machines(id),
        team_id           INTEGER REFERENCES teams(id),
        turn              TEXT CHECK (turn IN ('messages', 'compaction')),
        model_machine_id  INTEGER REFERENCES machines(id)
            CHECK (model_machine_id IS NULL OR provider = 'machine'),
        role              TEXT
            CHECK (role IN ('foreman', 'manager', 'worker')),
        budget_nanos      INTEGER
            CHECK ((budget_nanos IS NULL) = (role IS NULL) AND budget_nanos > 0),
        reserved_nanos    INTEGER NOT NULL DEFAULT 0
            CHECK (reserved_nanos >= 0),
        parent_id         INTEGER
            REFERENCES chat_sessions(id) ON DELETE CASCADE
            CHECK (CASE role WHEN 'manager' THEN 1 WHEN 'worker' THEN parent_id IS NOT NULL
                   ELSE parent_id IS NULL END),
        paused            TEXT
            CHECK (paused IS NULL
                   OR (paused IN ('stopped', 'unattended', 'budget') AND role IS NOT NULL)),
        unattended_turns  INTEGER NOT NULL DEFAULT 0
            CHECK (unattended_turns >= 0),
        agent_type        TEXT
            CHECK (agent_type IS NULL OR (json_valid(agent_type) AND role IN ('manager', 'worker'))),
        starred_at        TEXT
            CHECK (starred_at IS NULL OR parent_id IS NULL),
        archived_at       TEXT
            CHECK (archived_at IS NULL OR parent_id IS NULL),
        harness_session   TEXT
            CHECK (harness_session IS NULL OR length(harness_session) BETWEEN 1 AND 100),
        awaiting_with     INTEGER
            REFERENCES chat_sessions(id) ON DELETE SET NULL,
        stored_bytes      INTEGER NOT NULL DEFAULT 0
            CHECK (stored_bytes >= 0),
        autopilot         INTEGER NOT NULL DEFAULT 0
            CHECK (autopilot IN (0, 1) AND (autopilot = 0 OR parent_id IS NULL))
    ) STRICT;
    INSERT INTO chat_sessions_new SELECT * FROM chat_sessions ORDER BY id;
    DROP TABLE chat_sessions;
    PRAGMA legacy_alter_table = ON;
    ALTER TABLE chat_sessions_new RENAME TO chat_sessions;
    PRAGMA legacy_alter_table = OFF;
    CREATE INDEX chat_sessions_by_awaiting ON chat_sessions (awaiting_with)
        WHERE awaiting_with IS NOT NULL;
    CREATE INDEX chat_sessions_by_head ON chat_sessions (head_id) WHERE head_id IS NOT NULL;
    CREATE INDEX chat_sessions_by_machine ON chat_sessions(machine_id);
    CREATE INDEX chat_sessions_by_parent ON chat_sessions (parent_id);
    CREATE INDEX chat_sessions_by_team ON chat_sessions(team_id);
    CREATE INDEX chat_sessions_by_user ON chat_sessions(user_id, updated_at);
    CREATE TRIGGER chat_sessions_hired_in_the_account BEFORE INSERT ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;
    CREATE TRIGGER chat_sessions_new_in_a_team BEFORE INSERT ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;
    CREATE TRIGGER chat_sessions_stay_in_a_team BEFORE UPDATE OF user_id, team_id ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;
    CREATE TRIGGER chat_sessions_stay_in_the_account BEFORE UPDATE OF parent_id, user_id
        ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;
    CREATE TRIGGER chat_sessions_stored_change AFTER UPDATE OF stored_bytes ON chat_sessions
        WHEN OLD.user_id IS NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes - OLD.stored_bytes
            WHERE id = NEW.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_delete AFTER DELETE ON chat_sessions
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_moved AFTER UPDATE OF user_id ON chat_sessions
        WHEN OLD.user_id IS NOT NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes WHERE id = NEW.user_id;
    END;",
    // 58: each chat with the Director that has folders becomes its project's manager
    // (`sessions::top_role`, `plans/unified-director.md`). Its allowance stays; its next message
    // writes it a manager's prompt, without the notes tools or the memory notes.
    "UPDATE chat_sessions SET role = 'manager'
        WHERE role = 'foreman' AND parent_id IS NULL AND json_array_length(folders) > 0;",
    // 59: what the team view's timeline and its Jev split need (`plans/team-view.md`). `call_ms`:
    // how long a model call took, from its first attempt to its reply, retries and their waits
    // included and the wait for a slot not; kept for an API call's reply and a compaction's
    // summary call, NULL for older ones and a harness turn's. `screen_nanos`: Jev's part of a
    // review's `cost_nanos` (the cheap stage; the rest is the reviewer's); NULL where unknown:
    // older rows, a screen that failed or cost nothing known, and a call that skipped the screen.
    "ALTER TABLE chat_entries ADD COLUMN call_ms INTEGER
        CHECK (call_ms IS NULL OR (kind IN ('assistant', 'compaction')
                                   AND call_ms BETWEEN 0 AND 4294967295));
    ALTER TABLE tool_reviews ADD COLUMN screen_nanos INTEGER
        CHECK (screen_nanos IS NULL OR screen_nanos BETWEEN 0 AND cost_nanos);",
    // 60: any agent may be archived (`plans/team-view.md`): `archived_at` no longer needs
    // `parent_id IS NULL`; `starred_at` and `autopilot` stay for the chats the user starts. SQLite
    // can't drop a CHECK, so the table is rebuilt as migration 57 did, by its procedure and for
    // the same reasons: every other column word for word and in order, the indexes and triggers
    // made again as they were, no trigger firing on the copy, and the rename in legacy mode.
    "CREATE TABLE chat_sessions_new (
        id                INTEGER PRIMARY KEY,
        user_id           INTEGER REFERENCES users(id) ON DELETE CASCADE,
        title             TEXT NOT NULL,
        model             TEXT NOT NULL,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        hidden_toolsets   TEXT NOT NULL DEFAULT '[]',
        tool_policies     TEXT NOT NULL DEFAULT '{}',
        awaiting_call_id  TEXT,
        provider          TEXT NOT NULL DEFAULT 'openrouter',
        head_id           INTEGER REFERENCES chat_entries(id),
        effort            TEXT
            CHECK (effort IN ('none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max')),
        max_output_tokens INTEGER
            CHECK (max_output_tokens BETWEEN 1 AND 4294967295),
        folders           TEXT NOT NULL DEFAULT '[]'
            CHECK (json_valid(folders) AND json_type(folders) = 'array'),
        running_call_id   TEXT,
        machine_id        INTEGER REFERENCES machines(id),
        team_id           INTEGER REFERENCES teams(id),
        turn              TEXT CHECK (turn IN ('messages', 'compaction')),
        model_machine_id  INTEGER REFERENCES machines(id)
            CHECK (model_machine_id IS NULL OR provider = 'machine'),
        role              TEXT
            CHECK (role IN ('foreman', 'manager', 'worker')),
        budget_nanos      INTEGER
            CHECK ((budget_nanos IS NULL) = (role IS NULL) AND budget_nanos > 0),
        reserved_nanos    INTEGER NOT NULL DEFAULT 0
            CHECK (reserved_nanos >= 0),
        parent_id         INTEGER
            REFERENCES chat_sessions(id) ON DELETE CASCADE
            CHECK (CASE role WHEN 'manager' THEN 1 WHEN 'worker' THEN parent_id IS NOT NULL
                   ELSE parent_id IS NULL END),
        paused            TEXT
            CHECK (paused IS NULL
                   OR (paused IN ('stopped', 'unattended', 'budget') AND role IS NOT NULL)),
        unattended_turns  INTEGER NOT NULL DEFAULT 0
            CHECK (unattended_turns >= 0),
        agent_type        TEXT
            CHECK (agent_type IS NULL OR (json_valid(agent_type) AND role IN ('manager', 'worker'))),
        starred_at        TEXT
            CHECK (starred_at IS NULL OR parent_id IS NULL),
        archived_at       TEXT,
        harness_session   TEXT
            CHECK (harness_session IS NULL OR length(harness_session) BETWEEN 1 AND 100),
        awaiting_with     INTEGER
            REFERENCES chat_sessions(id) ON DELETE SET NULL,
        stored_bytes      INTEGER NOT NULL DEFAULT 0
            CHECK (stored_bytes >= 0),
        autopilot         INTEGER NOT NULL DEFAULT 0
            CHECK (autopilot IN (0, 1) AND (autopilot = 0 OR parent_id IS NULL))
    ) STRICT;
    INSERT INTO chat_sessions_new SELECT * FROM chat_sessions ORDER BY id;
    DROP TABLE chat_sessions;
    PRAGMA legacy_alter_table = ON;
    ALTER TABLE chat_sessions_new RENAME TO chat_sessions;
    PRAGMA legacy_alter_table = OFF;
    CREATE INDEX chat_sessions_by_awaiting ON chat_sessions (awaiting_with)
        WHERE awaiting_with IS NOT NULL;
    CREATE INDEX chat_sessions_by_head ON chat_sessions (head_id) WHERE head_id IS NOT NULL;
    CREATE INDEX chat_sessions_by_machine ON chat_sessions(machine_id);
    CREATE INDEX chat_sessions_by_parent ON chat_sessions (parent_id);
    CREATE INDEX chat_sessions_by_team ON chat_sessions(team_id);
    CREATE INDEX chat_sessions_by_user ON chat_sessions(user_id, updated_at);
    CREATE TRIGGER chat_sessions_hired_in_the_account BEFORE INSERT ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;
    CREATE TRIGGER chat_sessions_new_in_a_team BEFORE INSERT ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;
    CREATE TRIGGER chat_sessions_stay_in_a_team BEFORE UPDATE OF user_id, team_id ON chat_sessions
        WHEN NEW.user_id IS NOT NULL AND NEW.team_id IS NULL
    BEGIN
        SELECT RAISE(ABORT, 'a chat with an account needs a team');
    END;
    CREATE TRIGGER chat_sessions_stay_in_the_account BEFORE UPDATE OF parent_id, user_id
        ON chat_sessions
        WHEN NEW.parent_id IS NOT NULL
         AND NEW.user_id IS NOT (SELECT user_id FROM chat_sessions WHERE id = NEW.parent_id)
    BEGIN
        SELECT RAISE(ABORT, 'an agent is in the account of the agent that hired it');
    END;
    CREATE TRIGGER chat_sessions_stored_change AFTER UPDATE OF stored_bytes ON chat_sessions
        WHEN OLD.user_id IS NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes - OLD.stored_bytes
            WHERE id = NEW.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_delete AFTER DELETE ON chat_sessions
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
    END;
    CREATE TRIGGER chat_sessions_stored_moved AFTER UPDATE OF user_id ON chat_sessions
        WHEN OLD.user_id IS NOT NEW.user_id
    BEGIN
        UPDATE users SET chat_bytes = chat_bytes - OLD.stored_bytes WHERE id = OLD.user_id;
        UPDATE users SET chat_bytes = chat_bytes + NEW.stored_bytes WHERE id = NEW.user_id;
    END;",
    // 61: an agent's task list (`plans/team-view.md`, Part 4, `tasks`): a JSON array of
    // `{title, status, agent?, note?}`, replaced whole by `tasks_update`; NULL when it has none.
    // Only adds, after 59's rebuild.
    "ALTER TABLE chat_sessions ADD COLUMN tasks TEXT
        CHECK (tasks IS NULL OR (json_valid(tasks) AND json_type(tasks) = 'array'));",
    // 62: files attached to user messages (`plans/chat-attachments.md`, `files`). A file's bytes
    // are `<data dir>/files/<2 hex>/<sha256>`; its row is never changed, since messages are never
    // edited, only given new versions. A link says which message (an entry, or a queued message
    // until it's delivered) a file goes with, in order; a message's other versions (a retry, an
    // edit) link the same file, so its bytes are stored and counted once. A file counts 200 + its
    // name + its bytes into its chat (migration 54's rule).
    "CREATE TABLE chat_files (
        -- Never reused, so a file's URL always names the same bytes and a browser may keep them.
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
        bytes INTEGER NOT NULL CHECK (bytes BETWEEN 1 AND 20000000),
        kind TEXT NOT NULL CHECK (kind IN ('png', 'jpeg', 'gif', 'webp', 'pdf', 'text')),
        name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
        -- The context estimate's tokens for it (`files::estimate_tokens`).
        tokens INTEGER NOT NULL CHECK (tokens >= 0),
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;
    CREATE INDEX chat_files_session ON chat_files(session_id);
    CREATE INDEX chat_files_sha256 ON chat_files(sha256);
    CREATE TABLE chat_message_files (
        file_id INTEGER NOT NULL REFERENCES chat_files(id) ON DELETE CASCADE,
        entry_id INTEGER REFERENCES chat_entries(id) ON DELETE CASCADE,
        queued_id INTEGER REFERENCES chat_queue(id) ON DELETE CASCADE,
        position INTEGER NOT NULL CHECK (position BETWEEN 0 AND 9),
        CHECK ((entry_id IS NULL) <> (queued_id IS NULL))
    ) STRICT;
    CREATE UNIQUE INDEX chat_message_files_entry ON chat_message_files(entry_id, position)
        WHERE entry_id IS NOT NULL;
    CREATE UNIQUE INDEX chat_message_files_queued ON chat_message_files(queued_id, position)
        WHERE queued_id IS NOT NULL;
    CREATE INDEX chat_message_files_file ON chat_message_files(file_id);
    CREATE TRIGGER chat_files_stored_insert AFTER INSERT ON chat_files
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes + 200 + octet_length(NEW.name)
            + NEW.bytes
            WHERE id = NEW.session_id;
    END;
    CREATE TRIGGER chat_files_stored_delete AFTER DELETE ON chat_files
    BEGIN
        UPDATE chat_sessions SET stored_bytes = stored_bytes - 200 - octet_length(OLD.name)
            - OLD.bytes
            WHERE id = OLD.session_id;
    END;
    CREATE TRIGGER chat_files_immutable BEFORE UPDATE ON chat_files
    BEGIN
        SELECT RAISE(ABORT, 'a stored file is never changed');
    END;",
    // 63: where each passkey lives and where it's used (`plans/sign-in-anywhere.md`, piece 1):
    // the AAGUID its browser reported when it was added (lowercase and dashed; NULL when there
    // was none, or all zeros), whether it syncs (its backup flag, refreshed at each sign-in, and
    // read here from the stored credential for passkeys added before), the User-Agents it was
    // added and last used from, and when it was last used on a phone or tablet. Only adds.
    "ALTER TABLE passkeys ADD COLUMN aaguid TEXT;
    ALTER TABLE passkeys ADD COLUMN synced INTEGER NOT NULL DEFAULT 0 CHECK (synced IN (0, 1));
    ALTER TABLE passkeys ADD COLUMN added_user_agent TEXT;
    ALTER TABLE passkeys ADD COLUMN used_user_agent TEXT;
    ALTER TABLE passkeys ADD COLUMN phone_used_at TEXT;
    UPDATE passkeys SET synced = 1
        WHERE CASE WHEN json_valid(passkey) THEN json_extract(passkey, '$.cred.backup_state')
            ELSE 0 END = 1;",
    // 64: what a login may change (`plans/sign-in-anywhere.md`, The rules). How it was made:
    // `legacy` (before this, so it stays full), `password` (an account without passkeys, sign-up
    // or a reset link), `passkey` (with `passkey_id`, which signs it out when removed), `device`
    // or `email` (an approval, limited, ending at `ends_at` however often it's used). A passkey
    // added from a limited login waits (`waiting_since`) until it's kept, and `added_how` says
    // where it came from, next to Keep. Only adds.
    "ALTER TABLE logins ADD COLUMN method TEXT NOT NULL DEFAULT 'legacy'
        CHECK (method IN ('legacy', 'password', 'passkey', 'device', 'email'));
    ALTER TABLE logins ADD COLUMN passkey_id INTEGER REFERENCES passkeys (id) ON DELETE CASCADE;
    ALTER TABLE logins ADD COLUMN ends_at TEXT;
    CREATE INDEX logins_passkey ON logins (passkey_id) WHERE passkey_id IS NOT NULL;
    ALTER TABLE passkeys ADD COLUMN waiting_since TEXT;
    ALTER TABLE passkeys ADD COLUMN added_how TEXT;",
    // 65: whether an account may sign in by approving an email (`plans/sign-in-anywhere.md`,
    // piece 5), on a server that sends mail. On unless its owner turns it off. Only adds.
    "ALTER TABLE users ADD COLUMN email_sign_in INTEGER NOT NULL DEFAULT 1
        CHECK (email_sign_in IN (0, 1));",
    // 66: notifications (`plans/notifications.md`). A browser that gets them: its push
    // subscription, one per login and gone with it. Director's push key, sealed under
    // `secret.key` (`keys::Keys::seal_own`), in a table of one row. Two settings per account:
    // finished work (on) and email (off). `chat_sessions.notified` names what was last sent for a
    // chat (`ask:<call id>` or `paused:<kind>`), so each is sent once. Only adds.
    "CREATE TABLE push_subscriptions (
        id           INTEGER PRIMARY KEY,
        login_id     INTEGER NOT NULL UNIQUE REFERENCES logins(id) ON DELETE CASCADE,
        endpoint     TEXT NOT NULL UNIQUE,
        p256dh       BLOB NOT NULL,
        auth         BLOB NOT NULL,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_sent_at TEXT
    ) STRICT;
    CREATE TABLE push_key (
        id     INTEGER PRIMARY KEY CHECK (id = 1),
        sealed BLOB NOT NULL
    ) STRICT;
    ALTER TABLE users ADD COLUMN notify_finished INTEGER NOT NULL DEFAULT 1
        CHECK (notify_finished IN (0, 1));
    ALTER TABLE users ADD COLUMN notify_email INTEGER NOT NULL DEFAULT 0
        CHECK (notify_email IN (0, 1));
    ALTER TABLE chat_sessions ADD COLUMN notified TEXT;",
    // 67: scheduled agents (`plans/scheduled-agents.md`). A schedule is an account's saved
    // new-chat request (`spec`, JSON: `schedules::Spec`) that starts a chat with the Director on
    // the days set in `days` (bit 0 Monday to bit 6 Sunday, UTC) at `minute` (of the UTC day),
    // with `budget_nanos` as that chat's allowance. `next_run_at` is set exactly while it's on.
    // The last run's outcome and why, failed runs in a row (3 switch it off), and the
    // `last_run_at` of the failure last told (`notified`). A run's chat names its schedule; it
    // stays when the schedule goes. Only adds.
    "CREATE TABLE schedules (
        id           INTEGER PRIMARY KEY,
        user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        team_id      INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        name         TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
        spec         TEXT NOT NULL CHECK (json_valid(spec) AND json_type(spec) = 'object'),
        days         INTEGER NOT NULL CHECK (days BETWEEN 1 AND 127),
        minute       INTEGER NOT NULL CHECK (minute BETWEEN 0 AND 1439),
        budget_nanos INTEGER NOT NULL CHECK (budget_nanos > 0),
        enabled      INTEGER NOT NULL CHECK (enabled IN (0, 1)),
        next_run_at  TEXT,
        last_run_at  TEXT,
        last_outcome TEXT CHECK (last_outcome IN ('started', 'skipped', 'failed')),
        last_reason  TEXT,
        failures     INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
        notified     TEXT,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        CHECK ((next_run_at IS NULL) = (enabled = 0))
    ) STRICT;
    CREATE INDEX schedules_by_user ON schedules (user_id);
    CREATE INDEX schedules_by_team ON schedules (team_id);
    CREATE INDEX schedules_by_next_run ON schedules (next_run_at)
        WHERE next_run_at IS NOT NULL;
    ALTER TABLE chat_sessions ADD COLUMN schedule_id INTEGER
        REFERENCES schedules(id) ON DELETE SET NULL;
    CREATE INDEX chat_sessions_by_schedule ON chat_sessions (schedule_id)
        WHERE schedule_id IS NOT NULL;",
];

/// The schema version this build writes: the number of migrations.
const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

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

/// Shared handle to the database. Clones are cheap and all use the same connection.
///
/// One connection serializes every query. That is plenty for one box running a few dozen
/// agents; move to a pool with separate read connections if the waits for it (`take_waits`, the
/// minute's `load` line) grow. Phase B's bar: a p99 over 20 ms.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    /// How long `call`s waited for the connection, per `WAIT_BUCKETS` bucket.
    waits: Arc<[AtomicU64; WAIT_BUCKETS.len() + 1]>,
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
        Self::init(conn)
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
        migrate(&mut conn)?;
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
            waits: Arc::default(),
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
            let waited = u64::try_from(asked.elapsed().as_micros()).unwrap_or(u64::MAX);
            let bucket = WAIT_BUCKETS
                .iter()
                .position(|&bound| waited <= bound)
                .unwrap_or(WAIT_BUCKETS.len());
            waits[bucket].fetch_add(1, Ordering::Relaxed);
            f(&mut conn)
        })
        .await
        .expect("database task panicked")
    }

    /// How long calls waited for the connection since the last `take_waits`, which starts the
    /// count again.
    pub fn take_waits(&self) -> Waits {
        Waits(std::array::from_fn(|bucket| {
            self.waits[bucket].swap(0, Ordering::Relaxed)
        }))
    }
}

/// Applies the pending migrations in one transaction, with foreign keys off, as SQLite's
/// procedure for rebuilding a table requires (migration 57): with them on, dropping a table
/// deletes every row that refers to it. So nothing checks the references meanwhile, and
/// `PRAGMA foreign_key_check` must find none broken before the commit. The caller turns foreign
/// keys on after.
fn migrate(conn: &mut Connection) -> Result<(), Box<dyn Error + Send + Sync>> {
    // A no-op inside a transaction, so before it.
    conn.pragma_update(None, "foreign_keys", false)?;
    let tx = conn.transaction()?;
    let applied: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if applied > SCHEMA_VERSION {
        return Err(format!(
            "database schema is at version {applied}, newer than this build's {SCHEMA_VERSION}; \
             refusing to run an older build against it"
        )
        .into());
    }
    if applied == SCHEMA_VERSION {
        return Ok(());
    }
    for (version, sql) in (1..=SCHEMA_VERSION).zip(MIGRATIONS) {
        if version > applied {
            tx.execute_batch(sql)?;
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
            "migrating to version {SCHEMA_VERSION} left a row of {table} (rowid {row:?}) \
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

    #[test]
    fn data_survives_reopen_and_migrations_run_once() {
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

    /// `schema.sql`'s text, run on an empty database, makes exactly the schema the migrations
    /// make: every row of `sqlite_master` the same, in the same order, and no rows anywhere.
    #[test]
    fn schema_sql_makes_the_schema_the_migrations_make() {
        let migrated = Db::open_in_memory().unwrap();
        let (text, expected, tables) = migrated
            .call_now(|conn| {
                let tables: Vec<String> = rows(
                    conn,
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name != 'sqlite_sequence'
                     ORDER BY name",
                );
                Ok((schema_text(conn), master_rows(conn), tables))
            })
            .unwrap();
        for table in &tables {
            assert_eq!(
                query::<i64>(&migrated, &format!("SELECT count(*) FROM \"{table}\"")),
                [0],
                "{table} has rows on a new database"
            );
        }
        // Migration 20's `INSERT INTO teams … SELECT`, copying no rows, left a counter at 0. A
        // missing counter means the same: the next team is 1 either way.
        assert_eq!(
            query::<String>(&migrated, "SELECT name || '=' || seq FROM sqlite_sequence"),
            ["teams=0"]
        );

        let replayed = Connection::open_in_memory().unwrap();
        replayed.execute_batch(&text).unwrap();
        assert_eq!(master_rows(&replayed), expected);
        // As many of each as the server's database had at 67.
        let count = |ty: &str| {
            expected
                .iter()
                .filter(|(t, name, ..)| t == ty && !name.starts_with("sqlite_"))
                .count()
        };
        assert_eq!(
            (count("table"), count("index"), count("trigger")),
            (34, 48, 24)
        );
    }

    /// A database as version 3 left it, with `inserts` run against its `chat_entries`.
    fn version_3_database(path: &Path, inserts: &[&str]) {
        let conn = Connection::open(path).unwrap();
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        for sql in inserts {
            conn.execute(sql, []).unwrap();
        }
    }

    fn query<T: rusqlite::types::FromSql>(db: &Db, sql: &str) -> Vec<T> {
        rows(&db.conn.lock().unwrap(), sql)
    }

    /// `query` on a connection whose migrations a test runs by hand: one whose effect a later
    /// migration changes is checked as it left things.
    fn rows<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> Vec<T> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn migration_4_moves_version_3_entries_into_one_unowned_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        version_3_database(
            &path,
            &[
                "INSERT INTO chat_entries (id, kind, text, created_at)
                 VALUES (3, 'user', 'first', '2026-11-01T10:00:00.000Z')",
                "INSERT INTO chat_entries (id, kind, model, tool_calls, cost_nanos, prompt_tokens, completion_tokens, created_at)
                 VALUES (4, 'assistant', 'vendor/older', '[]', 7, 10, 2, '2026-11-01T10:00:01.000Z')",
                "INSERT INTO chat_entries (id, kind, text, created_at)
                 VALUES (9, 'notice', 'boo', '2026-11-02T08:00:00.000Z')",
                "INSERT INTO chat_entries (id, kind, model, tool_calls, text, created_at)
                 VALUES (12, 'assistant', 'vendor/newest', '[]', 'hi', '2026-11-03T09:30:00.000Z')",
            ],
        );

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT title || '|' || model || '|' || ifnull(user_id, 'none') || '|'
                        || created_at || '|' || updated_at || '|' || hidden_toolsets
                 FROM chat_sessions"
            ),
            [
                "Earlier conversation|vendor/newest|none|2026-11-01T10:00:00.000Z|2026-11-03T09:30:00.000Z|[]"
            ]
        );
        // Every entry, with its id and content, is in that one session.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT id || ':' || kind || ':' || session_id || ':' || ifnull(text, '') || ':'
                        || ifnull(cost_nanos, '') FROM chat_entries ORDER BY id"
            ),
            [
                "3:user:1:first:",
                "4:assistant:1::7",
                "9:notice:1:boo:",
                "12:assistant:1:hi:"
            ]
        );
        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert!(query::<String>(&db, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());

        // The new table enforces the session link, and deleting a session deletes its entries.
        let conn = db.conn.lock().unwrap();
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
    fn migration_4_picks_the_default_model_without_assistant_entries_and_makes_no_session_without_entries()
     {
        let dir = tempfile::tempdir().unwrap();
        let only_user = dir.path().join("a.db");
        version_3_database(
            &only_user,
            &["INSERT INTO chat_entries (kind, text) VALUES ('user', 'hello')"],
        );
        let db = Db::open(&only_user).unwrap();
        assert_eq!(
            query::<String>(&db, "SELECT model FROM chat_sessions"),
            ["anthropic/claude-haiku-5.5"]
        );

        let empty = dir.path().join("b.db");
        version_3_database(&empty, &[]);
        let db = Db::open(&empty).unwrap();
        assert!(query::<i64>(&db, "SELECT id FROM chat_sessions").is_empty());
    }

    #[test]
    fn migration_5_adds_null_cache_columns_to_version_4_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b');
             INSERT INTO chat_entries (session_id, kind, model, tool_calls, prompt_tokens)
                 VALUES (1, 'assistant', 'a/b', '[]', 10);",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert_eq!(
            query::<String>(
                &db,
                "SELECT prompt_tokens || '|' || ifnull(cached_tokens, 'null') || '|'
                        || ifnull(cache_write_tokens, 'null') FROM chat_entries"
            ),
            ["10|null|null"]
        );
        db.conn.lock()
            .unwrap()
            .execute(
                "INSERT INTO chat_entries (session_id, kind, model, tool_calls, cached_tokens, cache_write_tokens)
                 VALUES (1, 'assistant', 'a/b', '[]', 5, 6)",
                [],
            )
            .unwrap();
    }

    #[test]
    fn migration_6_gives_version_5_sessions_default_tool_settings_and_a_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..5] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute(
            "INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b')",
            [],
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT hidden_toolsets || '|' || tool_policies || '|'
                        || ifnull(awaiting_call_id, 'null') || '|' || provider
                 FROM chat_sessions"
            ),
            // The route migration 6 also added is dropped by migration 8.
            [r#"[]|{}|null|openrouter"#]
        );
        assert!(query::<String>(&db, "SELECT name FROM provider_keys").is_empty());
    }

    #[test]
    fn migration_7_folds_disabled_tools_into_hidden_toolsets_and_deny_policies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..6] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        // Each session's `disabled_tools`, as the daemon wrote it (sorted).
        for (title, disabled) in [
            ("none", "[]"),
            ("one of the projects tools", r#"["create_project"]"#),
            (
                "the whole projects toolset",
                r#"["create_project","list_projects"]"#,
            ),
            ("usage", r#"["get_budget"]"#),
            (
                "everything",
                r#"["create_project","get_budget","list_projects"]"#,
            ),
            ("mixed", r#"["get_budget","list_projects"]"#),
        ] {
            conn.execute(
                "INSERT INTO chat_sessions (title, model, disabled_tools, awaiting_call_id)
                 VALUES (?1, 'a/b', ?2, 'keep')",
                [title, disabled],
            )
            .unwrap();
        }
        // Checked at version 7: migration 28 later takes the projects ids out again.
        conn.execute_batch(MIGRATIONS[6]).unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        let folded: Vec<String> = conn
            .prepare(
                "SELECT title || '|' || hidden_toolsets || '|' || tool_policies
                 FROM chat_sessions ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            folded,
            [
                "none|[]|{}",
                r#"one of the projects tools|[]|{"create_project":"deny"}"#,
                r#"the whole projects toolset|["projects"]|{}"#,
                r#"usage|["usage"]|{}"#,
                r#"everything|["projects","usage"]|{}"#,
                r#"mixed|["usage"]|{"list_projects":"deny"}"#,
            ]
        );
        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        // The column is gone and the table's other data survived the drop.
        assert!(
            query::<String>(
                &db,
                "SELECT name FROM pragma_table_info('chat_sessions') WHERE name = 'disabled_tools'"
            )
            .is_empty()
        );
        assert_eq!(
            query::<String>(&db, "SELECT DISTINCT awaiting_call_id FROM chat_sessions"),
            ["keep"]
        );
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO chat_sessions (title, model) VALUES ('new', 'a/b')",
                [],
            )
            .unwrap();
    }

    #[test]
    fn migration_8_drops_the_route_and_keeps_the_rest_of_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..7] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        conn.execute(
            "INSERT INTO chat_sessions (title, model, route)
             VALUES ('t', 'a/b', '{\"kind\":\"sort\",\"by\":\"price\"}')",
            [],
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert!(
            query::<String>(
                &db,
                "SELECT name FROM pragma_table_info('chat_sessions') WHERE name = 'route'"
            )
            .is_empty()
        );
        assert_eq!(
            query::<String>(&db, "SELECT title || '|' || provider FROM chat_sessions"),
            ["t|openrouter"]
        );
    }

    #[test]
    fn migration_9_records_that_every_earlier_reply_came_from_openrouter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..8] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hi');
             INSERT INTO chat_entries (session_id, kind, model, tool_calls)
                 VALUES (1, 'assistant', 'a/b', '[]');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'notice', 'n');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT kind || '|' || COALESCE(provider, 'null') FROM chat_entries ORDER BY id"
            ),
            ["user|null", "assistant|openrouter", "notice|null"]
        );
        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
    }

    #[test]
    fn migration_10_makes_each_session_one_branch_and_keeps_its_thinking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..9] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 9).unwrap();
        conn.execute_batch(
            r#"INSERT INTO chat_sessions (title, model) VALUES ('a', 'x/y'), ('b', 'x/y'),
                                                               ('empty', 'x/y');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'a1');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (2, 'user', 'b1');
             INSERT INTO chat_entries (session_id, kind, model, tool_calls, reasoning_details,
                                       provider)
                 VALUES (1, 'assistant', 'x/y', '[]',
                         '[{"type":"reasoning.text","text":"first"},
                           {"type":"reasoning.encrypted","data":"secret"},
                           {"type":"reasoning.summary","summary":"second"}]', 'openrouter');
             INSERT INTO chat_entries (session_id, kind, model, tool_calls, reasoning_details,
                                       provider)
                 VALUES (2, 'assistant', 'x/y', '[]',
                         '[{"type":"reasoning.encrypted","data":"only"}]', 'openrouter');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'notice', 'n');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        // Entries 1, 3, 5 are session a's; 2 and 4 are b's.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT id || '<' || COALESCE(parent_id, '-') FROM chat_entries ORDER BY id"
            ),
            ["1<-", "2<-", "3<1", "4<2", "5<3"]
        );
        assert_eq!(
            query::<String>(
                &db,
                "SELECT title || ':' || COALESCE(head_id, '-') FROM chat_sessions ORDER BY id"
            ),
            ["a:5", "b:4", "empty:-"]
        );
        assert_eq!(
            query::<String>(
                &db,
                "SELECT COALESCE(thinking, 'null') FROM chat_entries WHERE kind = 'assistant'
                 ORDER BY id"
            ),
            ["first\n\nsecond", "null"]
        );
        // A new entry becomes its session's head.
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO chat_entries (session_id, kind, text, parent_id)
                 VALUES (2, 'user', 'b2', 4)",
                [],
            )
            .unwrap();
        assert_eq!(
            query::<i64>(&db, "SELECT head_id FROM chat_sessions WHERE id = 2"),
            [6]
        );
    }

    #[test]
    fn migration_11_gives_earlier_sessions_the_models_default_thinking_level() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..10] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 10).unwrap();
        conn.execute_batch("INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b');")
            .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(&db, "SELECT COALESCE(effort, 'null') FROM chat_sessions"),
            ["null"]
        );
        let conn = db.conn.lock().unwrap();
        conn.execute("UPDATE chat_sessions SET effort = 'xhigh'", [])
            .unwrap();
        assert!(
            conn.execute("UPDATE chat_sessions SET effort = 'ultra'", [])
                .is_err()
        );
    }

    #[test]
    fn migration_12_gives_earlier_sessions_the_default_reply_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..11] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 11).unwrap();
        conn.execute_batch("INSERT INTO chat_sessions (title, model) VALUES ('t', 'a/b');")
            .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT COALESCE(max_output_tokens, 'null') FROM chat_sessions"
            ),
            ["null"]
        );
        let conn = db.conn.lock().unwrap();
        let set =
            |tokens: i64| conn.execute("UPDATE chat_sessions SET max_output_tokens = ?1", [tokens]);
        assert!(set(64_000).is_ok());
        assert!(set(0).is_err());
        assert!(set(4_294_967_296).is_err());
    }

    #[test]
    fn migration_13_adds_per_account_model_visibility_that_follows_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..12] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 12).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert!(query::<i64>(&db, "SELECT user_id FROM model_visibility").is_empty());
        let conn = db.conn.lock().unwrap();
        let save = |user: i64, rules: &str| {
            conn.execute(
                "INSERT INTO model_visibility (user_id, rules) VALUES (?1, ?2)",
                rusqlite::params![user, rules],
            )
        };
        assert!(save(1, "[]").is_ok());
        // One row per account, a list and not anything else, and only for an account.
        assert!(save(1, "[]").is_err());
        assert!(
            conn.execute("UPDATE model_visibility SET rules = '{}'", [])
                .is_err()
        );
        assert!(
            conn.execute("UPDATE model_visibility SET rules = 'nope'", [])
                .is_err()
        );
        assert!(save(2, "[]").is_err());
        conn.execute("DELETE FROM users", []).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM model_visibility", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn migration_14_adds_tool_durations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..13] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 13).unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 't', 'a/b');
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hi');
             INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name, is_error)
                 VALUES (1, 'tool_result', '15', 'c', 'calculate', 0);",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT COALESCE(duration_ms, 'null') FROM chat_entries ORDER BY id"
            ),
            ["null", "null"]
        );
        let conn = db.conn.lock().unwrap();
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
    fn migration_15_adds_per_account_model_pins_that_follow_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..14] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 14).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert!(query::<i64>(&db, "SELECT user_id FROM model_pins").is_empty());
        let conn = db.conn.lock().unwrap();
        let save = |user: i64, pins: &str| {
            conn.execute(
                "INSERT INTO model_pins (user_id, pins) VALUES (?1, ?2)",
                rusqlite::params![user, pins],
            )
        };
        assert!(save(1, "[]").is_ok());
        // One row per account, a list and not anything else, and only for an account.
        assert!(save(1, "[]").is_err());
        assert!(
            conn.execute("UPDATE model_pins SET pins = '{}'", [])
                .is_err()
        );
        assert!(
            conn.execute("UPDATE model_pins SET pins = 'nope'", [])
                .is_err()
        );
        assert!(save(2, "[]").is_err());
        conn.execute("DELETE FROM users", []).unwrap();
        let left: i64 = conn
            .query_row("SELECT count(*) FROM model_pins", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    /// Migration 16 (workspaces) runs here too, on the way to 17, which removes what it added:
    /// a workspace's rules can no longer be seen on the latest schema.
    #[test]
    fn migration_17_gives_each_session_its_workspaces_folders_and_drops_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..16] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 16).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
               INSERT INTO workspaces (id, user_id, name, dirs) VALUES
                   (1, 1, 'W', '[{"path":"/a","writable":true},{"path":"/b","writable":false}]'),
                   (2, 1, 'Unused', '[{"path":"/c","writable":true}]');
               INSERT INTO chat_sessions (id, user_id, title, model, workspace_id) VALUES
                   (1, 1, 'in W', 'a/b', 1),
                   (2, 1, 'in none', 'a/b', NULL);"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert_eq!(
            query::<String>(&db, "SELECT folders FROM chat_sessions ORDER BY id"),
            [r#"["/a","/b"]"#, "[]"]
        );
        assert!(
            query::<String>(
                &db,
                "SELECT name FROM sqlite_master WHERE name LIKE '%workspace%'
                 UNION ALL SELECT name FROM pragma_table_info('chat_sessions')
                 WHERE name = 'workspace_id'"
            )
            .is_empty()
        );
        let conn = db.conn.lock().unwrap();
        let set = |folders: &str| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = 2",
                [folders],
            )
        };
        // A list and not anything else.
        assert!(set(r#"["/d"]"#).is_ok());
        assert!(set("{}").is_err());
        assert!(set("nope").is_err());
        // A new session starts with none. (In its account's team, which migration 20 requires.)
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
             VALUES (3, 1, (SELECT id FROM teams), 't', 'a/b')",
            [],
        )
        .unwrap();
        let folders: String = conn
            .query_row("SELECT folders FROM chat_sessions WHERE id = 3", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(folders, "[]");
    }

    #[test]
    fn migration_19_puts_earlier_sessions_on_this_computer_and_keeps_used_machines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..18] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 18).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
               INSERT INTO chat_sessions (id, user_id, title, model, folders) VALUES
                   (1, 1, 'with folders', 'a/b', '["/a"]');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<Option<i64>>(&db, "SELECT machine_id FROM chat_sessions"),
            [None]
        );
        let conn = db.conn.lock().unwrap();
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
    fn migration_27_runs_earlier_chats_on_no_machine_and_ties_a_model_machine_to_its_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..26] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 26).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO chat_sessions (id, title, model) VALUES (1, 'earlier', 'a/b');
             INSERT INTO machines (id, user_id, name, os, token_hash)
                 VALUES (1, 1, 'gufo', 'linux', 'h');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<Option<i64>>(&db, "SELECT model_machine_id FROM chat_sessions"),
            [None]
        );
        let conn = db.conn.lock().unwrap();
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
    fn migration_28_takes_projects_out_of_stored_tool_settings_and_keeps_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..27] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 27).unwrap();
        conn.execute("INSERT INTO projects (name) VALUES ('Kept')", [])
            .unwrap();
        // Each chat's settings as the daemon stored them: sorted ids, allow left out.
        for (title, hidden, policies) in [
            ("none", "[]", "{}"),
            ("projects alone", r#"["projects"]"#, "{}"),
            ("projects and more", r#"["files","projects","usage"]"#, "{}"),
            // Other tools, under names no later migration changes.
            ("others only", r#"["usage"]"#, r#"{"history_read":"deny"}"#),
            (
                "policies",
                "[]",
                r#"{"create_project":"ask","history_read":"deny","list_projects":"deny"}"#,
            ),
            (
                "projects policies alone",
                "[]",
                r#"{"create_project":"ask"}"#,
            ),
        ] {
            conn.execute(
                "INSERT INTO chat_sessions (title, model, hidden_toolsets, tool_policies)
                 VALUES (?1, 'a/b', ?2, ?3)",
                [title, hidden, policies],
            )
            .unwrap();
        }
        // Migration 28 alone: migration 42 clears the tool settings of a chat nobody hired.
        conn.execute_batch(MIGRATIONS[27]).unwrap();

        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT title || '|' || hidden_toolsets || '|' || tool_policies
                 FROM chat_sessions ORDER BY id"
            ),
            [
                "none|[]|{}",
                "projects alone|[]|{}",
                r#"projects and more|["files","usage"]|{}"#,
                r#"others only|["usage"]|{"history_read":"deny"}"#,
                r#"policies|[]|{"history_read":"deny"}"#,
                "projects policies alone|[]|{}",
            ]
        );
        assert_eq!(rows::<String>(&conn, "SELECT name FROM projects"), ["Kept"]);
    }

    #[test]
    fn migration_35_takes_the_calculator_out_of_stored_tool_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..34] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 34).unwrap();
        for (title, hidden, policies) in [
            ("none", "[]", "{}"),
            (
                "calculator alone",
                r#"["calculator"]"#,
                r#"{"calculate":"ask"}"#,
            ),
            (
                "calculator and more",
                r#"["agents","calculator","files"]"#,
                r#"{"calculate":"deny","history_read":"ask"}"#,
            ),
            (
                "others only",
                r#"["files"]"#,
                r#"{"history_search":"deny"}"#,
            ),
        ] {
            conn.execute(
                "INSERT INTO chat_sessions (title, model, hidden_toolsets, tool_policies)
                 VALUES (?1, 'a/b', ?2, ?3)",
                [title, hidden, policies],
            )
            .unwrap();
        }
        // Migration 35 alone: migration 42 clears the tool settings of a chat nobody hired.
        conn.execute_batch(MIGRATIONS[34]).unwrap();

        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT title || '|' || hidden_toolsets || '|' || tool_policies
                 FROM chat_sessions ORDER BY id"
            ),
            [
                "none|[]|{}",
                "calculator alone|[]|{}",
                r#"calculator and more|["agents","files"]|{"history_read":"ask"}"#,
                r#"others only|["files"]|{"history_search":"deny"}"#,
            ]
        );
    }

    #[test]
    fn migration_36_moves_stored_policies_to_the_tools_new_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..35] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 35).unwrap();
        for (title, hidden, policies) in [
            ("none", "[]", "{}"),
            (
                "files",
                r#"["shell"]"#,
                r#"{"edit_file":"deny","list_dir":"deny","read_file":"ask","search":"deny","write_file":"ask"}"#,
            ),
            (
                "the rest",
                "[]",
                r#"{"delegate":"ask","get_budget":"deny","history_read":"deny","overview":"deny","shell":"ask"}"#,
            ),
            (
                "new names only",
                r#"["usage"]"#,
                r#"{"history_search":"ask"}"#,
            ),
        ] {
            conn.execute(
                "INSERT INTO chat_sessions (title, model, hidden_toolsets, tool_policies)
                 VALUES (?1, 'a/b', ?2, ?3)",
                [title, hidden, policies],
            )
            .unwrap();
        }
        // Migration 36 alone: migration 42 clears the tool settings of a chat nobody hired.
        conn.execute_batch(MIGRATIONS[35]).unwrap();

        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT title || '|' || hidden_toolsets || '|' || tool_policies
                 FROM chat_sessions ORDER BY id"
            ),
            [
                "none|[]|{}",
                // The Shell toolset keeps its id; its tool is renamed.
                r#"files|["shell"]|{"files_edit":"deny","files_list":"deny","files_read":"ask","files_search":"deny","files_write":"ask"}"#,
                r#"the rest|[]|{"agents_delegate":"ask","usage_openrouter_credits":"deny","history_read":"deny","agents_overview":"deny","shell_run":"ask"}"#,
                r#"new names only|["usage"]|{"history_search":"ask"}"#,
            ]
        );
    }

    #[test]
    fn migration_29_keeps_chats_plain_and_holds_agents_to_a_role_a_budget_and_one_foreman() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        for sql in &MIGRATIONS[..28] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 28).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO users (id, email, name, password_hash) VALUES (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of, operator) VALUES (1, 'Personal', 1, 1);
             INSERT INTO orgs (id, name, personal_of) VALUES (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (user_id, team_id, title, model) VALUES (1, 1, 'Old', 'a/b');",
        )
        .unwrap();
        // Through migration 30, which hired agents need; migration 41 makes every chat nobody
        // hired a foreman, as many per account as it likes.
        for sql in &MIGRATIONS[28..30] {
            conn.execute_batch(sql).unwrap();
        }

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
        // A second foreman for the same account, but another account may have its own.
        assert!(insert(1, "'foreman'", "2").is_err());
        insert(2, "'foreman'", "2").unwrap();
        // Managers and workers, hired by the foreman (migration 30).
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
    fn migration_30_ties_each_hired_agent_to_its_parent_in_its_account_and_marks_senders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..29] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 29).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO users (id, email, name, password_hash) VALUES (2, 'b@x', 'B', 'x');
             INSERT INTO orgs (id, name, personal_of, operator) VALUES (1, 'Personal', 1, 1);
             INSERT INTO orgs (id, name, personal_of) VALUES (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model) VALUES (1, 1, 1, 'Old', 'a/b');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos)
                 VALUES (2, 1, 1, 'Foreman', 'a/b', 'foreman', 10);
             INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'user', 'hi');
             INSERT INTO chat_queue (session_id, text) VALUES (1, 'later');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<Option<i64>>(
                &db,
                "SELECT parent_id FROM chat_sessions UNION ALL
                 SELECT from_session_id FROM chat_entries UNION ALL
                 SELECT from_session_id FROM chat_queue"
            ),
            [None, None, None, None]
        );
        let conn = db.conn.lock().unwrap();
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
        // A sender that goes leaves its messages; a parent that goes takes its tree.
        conn.execute("DELETE FROM chat_sessions WHERE id = 2", [])
            .unwrap();
        let left: Vec<i64> = conn
            .prepare("SELECT id FROM chat_sessions ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, [1]);
    }

    #[test]
    fn migration_31_pauses_only_agents_for_one_of_three_reasons() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..30] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 30).unwrap();
        conn.execute_batch(
            "INSERT INTO chat_sessions (id, title, model) VALUES (1, 'Old', 'a/b');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                 VALUES (2, 'Foreman', 'a/b', 'foreman', 10);",
        )
        .unwrap();
        // Migration 31 alone: migration 41 makes the plain chat an agent.
        conn.execute_batch(MIGRATIONS[30]).unwrap();

        // Nothing is paused, and nothing has run unattended.
        let rows: Vec<String> = conn
            .prepare("SELECT ifnull(paused, 'none') || '|' || unattended_turns FROM chat_sessions")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, ["none|0", "none|0"]);
        let set = |sql: &str| conn.execute(sql, []);
        for paused in ["stopped", "unattended", "budget"] {
            set(&format!(
                "UPDATE chat_sessions SET paused = '{paused}' WHERE id = 2"
            ))
            .unwrap();
        }
        assert!(set("UPDATE chat_sessions SET paused = 'tired' WHERE id = 2").is_err());
        assert!(set("UPDATE chat_sessions SET paused = 'stopped' WHERE id = 1").is_err());
        assert!(set("UPDATE chat_sessions SET unattended_turns = -1 WHERE id = 2").is_err());
    }

    #[test]
    fn migration_32_gives_earlier_machine_calls_their_chats_model_machine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..31] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 31).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO machines (id, user_id, name, os, token_hash)
                 VALUES (1, 1, 'gufo', 'linux', 'h');
             INSERT INTO chat_sessions (id, title, model, provider, model_machine_id)
                 VALUES (1, 'on gufo', 'qwen3:8b', 'machine', 1),
                        (2, 'elsewhere', 'a/b', 'openrouter', NULL);
             INSERT INTO chat_entries (session_id, kind, text, model, tool_calls, provider) VALUES
                 (1, 'user', 'hi', NULL, NULL, NULL),
                 (1, 'assistant', NULL, 'qwen3:8b', '[]', 'machine'),
                 (2, 'assistant', NULL, 'a/b', '[]', 'openrouter');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT kind || '|' || ifnull(model_machine_id, 'none') FROM chat_entries
                 ORDER BY id"
            ),
            ["user|none", "assistant|1", "assistant|none"]
        );
        let conn = db.conn.lock().unwrap();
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
        let left: Vec<Option<i64>> = conn
            .prepare("SELECT model_machine_id FROM chat_entries WHERE provider = 'machine'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, [None]);
    }

    #[test]
    fn migration_34_keeps_one_share_per_machine_and_team_and_drops_it_with_either() {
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

    /// A database as version 19 left it, with `inserts` run against it.
    fn version_19_database(path: &Path, inserts: &str) {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..19] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 19).unwrap();
        conn.execute_batch(inserts).unwrap();
    }

    #[test]
    fn migration_22_charges_each_earlier_call_to_its_chats_team() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        version_19_database(
            &path,
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO chat_sessions (id, user_id, title, model) VALUES
                 (1, 1, 'ann', 'a/b'), (2, NULL, 'before accounts', 'a/b');
             INSERT INTO chat_entries (session_id, kind, text, model, tool_calls, cost_nanos) VALUES
                 (1, 'user', 'hi', NULL, NULL, NULL),
                 (1, 'assistant', NULL, 'a/b', '[]', 5),
                 (2, 'assistant', NULL, 'a/b', '[]', 7);",
        );

        let db = Db::open(&path).unwrap();

        // The account's chat is in its personal team, which paid for its call; a user message
        // costs nothing, and the chat no account owns has no team yet.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT e.kind || '|' || ifnull(e.team_id = s.team_id, 'none')
                 FROM chat_entries e JOIN chat_sessions s ON s.id = e.session_id ORDER BY e.id"
            ),
            ["user|none", "assistant|1", "assistant|none"]
        );
        assert_eq!(
            query::<i64>(
                &db,
                "SELECT count(*) FROM chat_entries WHERE team_id IS NOT NULL"
            ),
            [1]
        );
    }

    #[test]
    fn migration_20_gives_each_account_a_team_and_the_first_one_the_keys_and_projects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        version_19_database(
            &path,
            "INSERT INTO users (id, email, name, password_hash) VALUES
                 (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO chat_sessions (id, user_id, title, model) VALUES
                 (1, 1, 'ann', 'a/b'), (2, 2, 'bob', 'a/b'), (3, NULL, 'before accounts', 'a/b');
             INSERT INTO projects (name) VALUES ('alpha'), ('beta');
             INSERT INTO provider_keys (name, sealed) VALUES ('OPENROUTER_API_KEY', x'0102');",
        );

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        // Each account owns its personal org and is in its one team; the first is the operator.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT o.name || '|' || o.personal_of || '|' || o.operator || '|' || m.role
                        || '|' || t.name || '|' || tm.user_id
                 FROM orgs o
                 JOIN org_members m ON m.org_id = o.id
                 JOIN teams t ON t.org_id = o.id
                 JOIN team_members tm ON tm.team_id = t.id
                 ORDER BY o.id"
            ),
            [
                "Personal|1|1|owner|Personal|1",
                "Personal|2|0|owner|Personal|2"
            ]
        );
        let team_of = |user: i64| -> i64 {
            query(
                &db,
                &format!(
                    "SELECT t.id FROM teams t JOIN orgs o ON o.id = t.org_id
                     WHERE o.personal_of = {user}"
                ),
            )[0]
        };
        let (first, second) = (team_of(1), team_of(2));
        // Each chat is in its account's team; the one nobody owns waits for the first sign-up.
        assert_eq!(
            query::<Option<i64>>(&db, "SELECT team_id FROM chat_sessions ORDER BY id"),
            [Some(first), Some(second), None]
        );
        // Keys and projects were the only account's: they go to the first account's team, and
        // the key keeps its sealed bytes.
        assert_eq!(
            query::<i64>(&db, "SELECT team_id FROM projects ORDER BY id"),
            [first, first]
        );
        assert_eq!(
            query::<String>(
                &db,
                "SELECT team_id || '|' || name || '|' || hex(sealed) FROM provider_keys"
            ),
            [format!("{first}|OPENROUTER_API_KEY|0102")]
        );
        assert!(query::<String>(&db, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());

        let conn = db.conn.lock().unwrap();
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

    #[test]
    fn migration_20_leaves_keys_and_projects_unclaimed_without_an_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        version_19_database(
            &path,
            "INSERT INTO projects (name) VALUES ('alpha');
             INSERT INTO provider_keys (name, sealed) VALUES ('OPENROUTER_API_KEY', x'0102');",
        );

        let db = Db::open(&path).unwrap();

        assert!(query::<i64>(&db, "SELECT id FROM orgs").is_empty());
        assert_eq!(
            query::<Option<i64>>(
                &db,
                "SELECT team_id FROM projects UNION ALL SELECT team_id FROM provider_keys"
            ),
            [None, None]
        );
    }

    /// Every `chat_entries` column as of version 23, one JSON array per row, in id order; and
    /// each session's head.
    const ENTRY_ROWS: &str = "SELECT json_array(id, session_id, kind, text, tool_calls,
            reasoning_details, tool_call_id, tool_name, is_error, model, cost_nanos,
            prompt_tokens, completion_tokens, created_at, cached_tokens, cache_write_tokens,
            provider, parent_id, thinking, duration_ms, team_id, review_id)
        FROM chat_entries ORDER BY id";
    const HEADS: &str = "SELECT id || ':' || ifnull(head_id, '-') FROM chat_sessions ORDER BY id";

    #[test]
    fn migration_24_rebuilds_the_transcript_table_keeping_every_row_and_head() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..23] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 23).unwrap();
        // Every kind, every column set somewhere, two branches in session 1 with the older one
        // on screen, and a session 3 with no entries.
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
            INSERT INTO orgs (id, name, personal_of, operator) VALUES (1, 'Personal', 1, 1);
            INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal');
            INSERT INTO chat_sessions (id, user_id, team_id, title, model) VALUES
                (1, 1, 1, 'one', 'a/b'), (2, 1, 1, 'two', 'a/b'), (3, 1, 1, 'three', 'a/b');
            INSERT INTO tool_reviews (id, session_id, call_id, tool_name, arguments, team_id,
                                      stage, verdict, reason, ms)
                VALUES (1, 1, 'c1', 'shell', '{}', 1, 'rule', 'allow', 'fine', 3);
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 'q');
            INSERT INTO chat_entries (id, session_id, kind, tool_calls, reasoning_details, model,
                    cost_nanos, prompt_tokens, completion_tokens, cached_tokens,
                    cache_write_tokens, provider, parent_id, thinking, team_id)
                VALUES (2, 1, 'assistant', '[{"id":"c1"}]', '[]', 'a/b', 5, 10, 2, 4, 1,
                        'openrouter', 1, 'hmm', 1);
            INSERT INTO chat_entries (id, session_id, kind, text, tool_call_id, tool_name,
                    is_error, duration_ms, parent_id, review_id)
                VALUES (3, 1, 'tool_result', 'ok', 'c1', 'shell', 0, 12, 2, 1);
            INSERT INTO chat_entries (id, session_id, kind, text, parent_id)
                VALUES (4, 1, 'notice', 'n', 3);
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (5, 1, 'user', 'q, again');
            INSERT INTO chat_entries (id, session_id, kind, text) VALUES (6, 2, 'user', 'other');
            UPDATE chat_sessions SET head_id = 4 WHERE id = 1;"#,
        )
        .unwrap();
        let rows = |conn: &Connection, sql: &str| -> Vec<String> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let (entries, heads) = (rows(&conn, ENTRY_ROWS), rows(&conn, HEADS));
        assert_eq!(entries.len(), 6);
        assert_eq!(heads, ["1:4", "2:6", "3:-"]);
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<i64>(&db, "SELECT user_version FROM pragma_user_version"),
            [SCHEMA_VERSION]
        );
        assert_eq!(query::<String>(&db, ENTRY_ROWS), entries);
        assert_eq!(query::<String>(&db, HEADS), heads);
        assert!(query::<String>(&db, "SELECT \"table\" FROM pragma_foreign_key_check").is_empty());
        assert_eq!(
            query::<String>(
                &db,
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
                "chat_entries_stored_delete",
                "chat_entries_stored_insert",
                "chat_entries_stored_update"
            ]
        );
        // The rename pointed the table's references to itself at its new name.
        let sql = query::<String>(
            &db,
            "SELECT sql FROM sqlite_master WHERE name = 'chat_entries'",
        );
        assert!(!sql[0].contains("chat_entries_new"), "{}", sql[0]);

        let conn = db.conn.lock().unwrap();
        let insert = |sql: &str| conn.execute(sql, []);
        let good = [
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (2, 'system', 'You are...', '{\"folders\":[]}')",
            "INSERT INTO chat_entries (session_id, kind, text, context_json, parent_id)
                 VALUES (2, 'context', 'Date: ...', '{}', 6)",
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before, cost_nanos, prompt_tokens, team_id)
                 VALUES (1, 'compaction', 'Summary', 'a/b', 3, 120000, 9, 50000, 1)",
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
            // The new columns belong to their kinds only.
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (1, 'notice', 'n', '{}')",
            "INSERT INTO chat_entries (session_id, kind, text, tokens_before)
                 VALUES (1, 'user', 'q', 5)",
            "INSERT INTO chat_entries (session_id, kind, text, first_kept_id)
                 VALUES (1, 'user', 'q', 1)",
            // References still hold: to an entry that exists, and to itself under its new name.
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before)
                 VALUES (1, 'compaction', 'S', 'a/b', 999, 1)",
            "INSERT INTO chat_entries (session_id, kind, text, parent_id) VALUES (1, 'user', 'q', 999)",
            "INSERT INTO chat_entries (session_id, kind, text) VALUES (1, 'bogus', 'x')",
        ];
        for sql in bad {
            assert!(insert(sql).is_err(), "accepted: {sql}");
        }
        // Each new entry still became its session's head.
        drop(conn);
        assert_eq!(query::<String>(&db, HEADS), ["1:9", "2:8", "3:-"]);
    }

    #[test]
    fn migration_41_makes_every_chat_nobody_hired_a_directors_with_the_default_allowance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..40] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 40).unwrap();
        // Ann has a Director; Bob only a plain chat.
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash)
                 VALUES (1, 'a@x', 'Ann', 'x'), (2, 'b@x', 'Bob', 'x');
             INSERT INTO orgs (id, name, personal_of) VALUES (1, 'Personal', 1), (2, 'Personal', 2);
             INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'Personal'), (2, 2, 'Personal');
             INSERT INTO chat_sessions (id, user_id, team_id, title, model, tool_policies)
                 VALUES (1, 1, 1, 'Plain', 'a/b', '{"shell_run":"allow"}');
             INSERT INTO chat_sessions
                     (id, user_id, team_id, title, model, role, budget_nanos, paused,
                      hidden_toolsets, tool_policies)
                 VALUES (2, 1, 1, 'Director', 'a/b', 'foreman', 20000000000, 'budget',
                         '["files"]', '{"files_write":"ask"}');
             INSERT INTO chat_sessions
                     (id, user_id, team_id, title, model, role, budget_nanos, parent_id)
                 VALUES (3, 1, 1, 'Worker', 'a/b', 'worker', 300000000, 2);
             INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                 VALUES (4, 2, 2, 'Bob', 'a/b');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        // A pause stays: the user's next message lifts it, as before.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT role || '|' || budget_nanos || '|' || ifnull(paused, '-')
                 FROM chat_sessions ORDER BY id"
            ),
            [
                format!("foreman|{}|-", crate::director::DEFAULT_ALLOWANCE_NANOS),
                format!(
                    "foreman|{}|budget",
                    crate::director::DEFAULT_ALLOWANCE_NANOS
                ),
                "worker|300000000|-".to_owned(),
                format!("foreman|{}|-", crate::director::DEFAULT_ALLOWANCE_NANOS),
            ]
        );
        // The Director's tool settings are its old chat's; without one, there's no row.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT user_id || '|' || allowance_nanos || '|' || hidden_toolsets || '|'
                        || tool_policies FROM director_settings"
            ),
            [format!(
                r#"1|{}|["files"]|{{"files_write":"ask"}}"#,
                crate::director::DEFAULT_ALLOWANCE_NANOS
            )]
        );
        let conn = db.conn.lock().unwrap();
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
        insert("DELETE FROM chat_sessions WHERE user_id = 2").unwrap();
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
    fn migration_42_leaves_a_directors_chat_only_its_no_memory_choice_and_a_hire_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..41] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 41).unwrap();
        conn.execute_batch(
            r#"INSERT INTO chat_sessions (id, title, model, role, budget_nanos, hidden_toolsets,
                                         tool_policies)
                 VALUES (1, 'No memory', 'a/b', 'foreman', 1, '["history","usage","wiki"]',
                         '{"shell_run":"ask"}'),
                        (2, 'Only history', 'a/b', 'foreman', 1, '["history"]', '{}');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id,
                                        hidden_toolsets, tool_policies)
                 VALUES (3, 'Hire', 'a/b', 'worker', 1, 1, '["usage"]',
                         '{"files_write":"deny"}');"#,
        )
        .unwrap();
        // Migration 42 alone: migration 44 hides the notes in a No memory chat too.
        conn.execute_batch(MIGRATIONS[41]).unwrap();

        assert_eq!(
            rows::<String>(
                &conn,
                "SELECT hidden_toolsets || '|' || tool_policies FROM chat_sessions ORDER BY id"
            ),
            [
                r#"["history","wiki"]|{}"#,
                "[]|{}",
                r#"["usage"]|{"files_write":"deny"}"#,
            ]
        );
    }

    #[test]
    fn migration_43_marks_only_chats_nobody_hired_and_keeps_deleted_spend_whole() {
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
    fn migration_44_hides_the_notes_in_a_no_memory_chat_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..43] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 43).unwrap();
        conn.execute_batch(
            r#"INSERT INTO chat_sessions (id, title, model, role, budget_nanos, hidden_toolsets)
                 VALUES (1, 'No memory', 'a/b', 'foreman', 1, '["history","wiki"]'),
                        (2, 'Memory', 'a/b', 'foreman', 1, '[]');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id,
                                        hidden_toolsets)
                 VALUES (3, 'Hire', 'a/b', 'worker', 1, 1, '["history","wiki"]');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(&db, "SELECT hidden_toolsets FROM chat_sessions ORDER BY id"),
            [
                r#"["history","notes","wiki"]"#,
                "[]",
                r#"["history","wiki"]"#
            ]
        );
    }

    #[test]
    fn migration_46_gives_shell_start_the_shell_runs_stored_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..45] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 45).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash)
                 VALUES (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
             INSERT INTO director_settings (user_id, tool_policies)
                 VALUES (1, '{"files_write":"deny","shell_run":"ask"}'), (2, '{}');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, tool_policies)
                 VALUES (1, 'Director', 'a/b', 'foreman', 1, '{}');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id,
                                        tool_policies)
                 VALUES (2, 'Asks', 'a/b', 'worker', 1, 1, '{"shell_run":"deny"}'),
                        (3, 'Allows', 'a/b', 'worker', 1, 1, '{"files_edit":"ask"}');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        assert_eq!(
            query::<String>(
                &db,
                "SELECT tool_policies FROM director_settings ORDER BY user_id"
            ),
            [
                r#"{"files_write":"deny","shell_run":"ask","shell_start":"ask"}"#,
                "{}"
            ]
        );
        assert_eq!(
            query::<String>(&db, "SELECT tool_policies FROM chat_sessions ORDER BY id"),
            [
                "{}",
                r#"{"shell_run":"deny","shell_start":"deny"}"#,
                r#"{"files_edit":"ask"}"#
            ]
        );
    }

    #[test]
    fn migration_50_takes_the_usage_toolset_out_of_stored_tool_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..49] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 49).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash)
                 VALUES (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x'), (3, 'c@x', 'C', 'x');
             INSERT INTO director_settings (user_id, hidden_toolsets, tool_policies)
                 VALUES (1, '["files","usage","wake"]',
                         '{"files_write":"ask","usage_openrouter_credits":"deny"}'),
                        (2, '["usage"]', '{"usage_openrouter_credits":"ask"}'),
                        (3, '["history"]', '{"shell_run":"ask"}');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, hidden_toolsets)
                 VALUES (1, 'No memory', 'a/b', 'foreman', 1, '["history","notes","wiki"]');
             INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id,
                                        hidden_toolsets, tool_policies)
                 VALUES (2, 'Hire', 'a/b', 'worker', 1, 1, '["agents","usage"]',
                         '{"usage_openrouter_credits":"deny","shell_run":"ask"}'),
                        (3, 'Other', 'a/b', 'worker', 1, 1, '["usage"]', '{}');"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();

        // The rest of each list and map stays, in its order.
        assert_eq!(
            query::<String>(
                &db,
                "SELECT hidden_toolsets || '|' || tool_policies FROM director_settings
                 ORDER BY user_id"
            ),
            [
                r#"["files","wake"]|{"files_write":"ask"}"#,
                "[]|{}",
                r#"["history"]|{"shell_run":"ask"}"#
            ]
        );
        assert_eq!(
            query::<String>(
                &db,
                "SELECT hidden_toolsets || '|' || tool_policies FROM chat_sessions ORDER BY id"
            ),
            [
                r#"["history","notes","wiki"]|{}"#,
                r#"["agents"]|{"shell_run":"ask"}"#,
                "[]|{}"
            ]
        );
    }

    #[test]
    fn migration_51_gives_every_account_the_default_context_limits_and_checks_their_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..50] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 50).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO director_settings (user_id, unattended_turns) VALUES (1, 20);
             INSERT INTO chat_sessions (id, title, model) VALUES (1, 'Chat', 'a/b');
             INSERT INTO chat_entries (id, session_id, kind, text) VALUES (1, 1, 'user', 'hi');",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();
        assert_eq!(
            query::<String>(
                &db,
                "SELECT unattended_turns || ' ' || context_warn_tokens || ' '
                        || context_warn_percent || ' ' || context_warn_every_percent || ' '
                        || context_compact_percent FROM director_settings"
            ),
            ["20 300000 50 10 75"]
        );
        // Each range's edges hold and the values just outside them don't, and only a tool
        // result carries a level.
        let set = |sql: &str| db.call_now(|conn| conn.execute_batch(sql));
        for (column, low, high) in [
            ("context_warn_tokens", 10_000, 10_000_000),
            ("context_warn_percent", 10, 90),
            ("context_warn_every_percent", 5, 50),
            ("context_compact_percent", 50, 100),
        ] {
            let to = |value: i64| format!("UPDATE director_settings SET {column} = {value}");
            assert!(set(&to(low)).is_ok() && set(&to(high)).is_ok(), "{column}");
            assert!(
                set(&to(low - 1)).is_err() && set(&to(high + 1)).is_err(),
                "{column}"
            );
        }
        assert!(set("UPDATE chat_entries SET context_note_tokens = 64000").is_err());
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
    fn migration_52_compacts_every_account_from_the_cache_until_it_picks_the_fast_tier() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..51] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 51).unwrap();
        conn.execute_batch(
            "INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
             INSERT INTO director_settings (user_id, context_warn_percent) VALUES (1, 60);",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();
        assert_eq!(
            query::<String>(
                &db,
                "SELECT context_warn_percent || ' ' || compaction FROM director_settings"
            ),
            ["60 cached"]
        );
        let set = |to: &str| {
            db.call_now(|conn| {
                conn.execute_batch(&format!("UPDATE director_settings SET compaction = '{to}'"))
            })
        };
        assert!(set("fast").is_ok() && set("cached").is_ok());
        assert!(set("Fast").is_err() && set("cheap").is_err());
    }

    #[test]
    fn migration_54_counts_what_every_chat_and_wiki_already_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..53] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 53).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash)
                   VALUES (1, 'a@x', 'A', 'x'), (2, 'b@x', 'B', 'x');
               INSERT INTO orgs (id, name, personal_of) VALUES (1, 'P', 1), (2, 'P', 2);
               INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'P'), (2, 2, 'P'), (3, 2, 'Ops');
               INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                          parent_id)
                   VALUES (1, 1, 1, 'Chat', 'a/b', 'foreman', 1, NULL),
                          (2, 1, 1, 'Hire', 'a/b', 'worker', 1, 1),
                          (3, 2, 2, 'Empty', 'a/b', 'foreman', 1, NULL),
                          (4, NULL, NULL, 'Earlier', 'a/b', NULL, NULL, NULL);
               INSERT INTO chat_entries (id, session_id, kind, text, context_json) VALUES
                   (1, 1, 'system', 'You are Director — ✓',
                    '{"breaks":[100,400],"tool_specs":[{"name":"wiki_read"}],"machines":"TOWER"}');
               INSERT INTO chat_entries (id, session_id, kind, text) VALUES
                   (2, 1, 'user', 'héllo 👋'), (3, 2, 'user', 'Brief'), (4, 4, 'user', 'Old');
               INSERT INTO chat_entries (id, session_id, kind, text, tool_calls, reasoning_details,
                                         thinking, model)
                   VALUES (5, 1, 'assistant', 'Sure', '[{"id":"c1"}]', '[{"t":"ä"}]', 'Hmm 🤔',
                           'a/b');
               INSERT INTO chat_entries (id, session_id, kind, text, tool_call_id, tool_name,
                                         is_error)
                   VALUES (6, 1, 'tool_result', 'Pägé', 'c1', 'wiki_read', 0);
               INSERT INTO chat_entries (id, session_id, kind, text, model, first_kept_id,
                                         tokens_before)
                   VALUES (7, 1, 'compaction', 'Summary ✓', 'a/b', 5, 9000);
               INSERT INTO chat_entries (id, session_id, kind, text, context_json)
                   VALUES (8, 1, 'system', 'Fresh', '{"breaks":[10]}');
               INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, stage, verdict,
                                         summary, reason, ms)
                   VALUES (2, 'c', 'shell_run', '{"command":"ls"}', 'review', 'allow', 'Lists',
                           'Häs no effect', 1);
               INSERT INTO wiki_pages (id, team_id, path, text, revision)
                   VALUES (1, 1, 'index', 'Ïndex', 2), (2, 3, 'gone', NULL, 2),
                          (3, 2, 'notes/x', 'X', 1);
               INSERT INTO wiki_revisions (page_id, revision, text, user_id)
                   VALUES (1, 1, 'First', 1), (1, 2, 'Ïndex', 1), (2, 1, 'Was here', 2),
                          (2, 2, NULL, 2), (3, 1, 'X', 2);"#,
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();
        db.call_now(|conn| {
            let counters = crate::storage::tests::recount(conn)?;
            let wrong: Vec<_> = counters.iter().filter(|(_, (s, r))| s != r).collect();
            assert!(wrong.is_empty(), "{wrong:?}");
            // Each kind was counted, its text in UTF-8 bytes, and the empty chat holds nothing.
            let chat = |id| counters[&("chat", id)].0;
            // The hire's brief (5 bytes) and its review (16 + 5 + 14), each with its 200.
            assert_eq!((chat(2), chat(3), chat(4)), (205 + 235, 0, 203));
            assert_eq!(counters[&("account", 1)].0, chat(1) + chat(2));
            // The deleted page's history counts, in the second team of its org.
            assert_eq!(counters[&("team", 3)].0, 100 + 108 + 100);
            Ok(())
        })
        .unwrap();
    }

    /// What `sqlite_master` holds for `table` (itself, its indexes and its triggers), each as
    /// "type name: sql" without whitespace or double quotes, so a rebuild compares with what it
    /// replaced whatever its layout.
    fn schema_of(conn: &Connection, table: &str) -> Vec<String> {
        conn.prepare(
            "SELECT type || ' ' || name, sql FROM sqlite_master
             WHERE tbl_name = ?1 AND sql IS NOT NULL ORDER BY type, name",
        )
        .unwrap()
        .query_map([table], |row| {
            let sql: String = row.get(1)?;
            let sql: String = sql
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '"')
                .collect();
            Ok(format!("{}: {sql}", row.get::<_, String>(0)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// Every table's row count, by name.
    fn row_counts(conn: &Connection) -> Vec<(String, i64)> {
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let count = conn
                    .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                (table, count)
            })
            .collect()
    }

    /// Migration 57 rebuilds `chat_sessions` with the new role rule and nothing else changed: every
    /// row of every table stays, the references hold (and still cascade), and the columns,
    /// indexes and triggers are as they were, the one CHECK aside. Migration 58 then makes a chat
    /// with the Director that has folders its project's manager.
    #[test]
    fn migrations_57_and_58_make_a_chat_with_folders_a_manager_and_keep_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..56] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 56).unwrap();
        conn.execute_batch(
            r#"INSERT INTO users (id, email, name, password_hash) VALUES (1, 'a@x', 'A', 'x');
               INSERT INTO orgs (id, name, personal_of) VALUES (1, 'P', 1);
               INSERT INTO teams (id, org_id, name) VALUES (1, 1, 'P');
               INSERT INTO chat_sessions (id, user_id, team_id, title, model, role, budget_nanos,
                                          parent_id, folders, starred_at)
                   VALUES (1, 1, 1, 'Project', 'a/b', 'foreman', 1, NULL, '["/w"]', 'x'),
                          (2, 1, 1, 'Hire', 'a/b', 'worker', 1, 1, '[]', NULL),
                          (3, 1, 1, 'Talk', 'a/b', 'foreman', 1, NULL, '[]', NULL),
                          (4, NULL, NULL, 'Earlier', 'a/b', NULL, NULL, NULL, '[]', NULL);
               INSERT INTO chat_entries (id, session_id, kind, text)
                   VALUES (1, 1, 'user', 'Fix it'), (2, 2, 'user', 'Brief');
               INSERT INTO chat_entries (id, session_id, kind, text, from_session_id)
                   VALUES (3, 1, 'user', 'Report', 2);
               INSERT INTO chat_queue (session_id, text, from_session_id) VALUES (1, 'More', 2);
               INSERT INTO chat_timers (session_id, due_at, note, set_at)
                   VALUES (2, 'x', 'Check', 'x');"#,
        )
        .unwrap();
        let (before, counts) = (schema_of(&conn, "chat_sessions"), row_counts(&conn));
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
        drop(conn);

        let db = Db::open(&path).unwrap();
        db.call_now(|conn| {
            // Later migrations add tables (62: files); every table that was there keeps its rows.
            let kept: Vec<(String, i64)> = row_counts(conn)
                .into_iter()
                .filter(|(table, _)| counts.iter().any(|(had, _)| had == table))
                .collect();
            assert_eq!(kept, counts);
            assert_eq!(bytes(conn), stored);
            let broken: Vec<String> = conn
                .prepare("PRAGMA foreign_key_check")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(broken.is_empty(), "{broken:?}");
            let integrity: String =
                conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
            assert_eq!(integrity, "ok");
            let on: bool = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?;
            assert!(on, "foreign keys are on again");

            let strip = |sql: &str| -> String { sql.split_whitespace().collect() };
            let rule = strip("CHECK ((parent_id IS NULL) = (role IS NULL OR role = 'foreman'))");
            let new_rule = strip(
                "CHECK (CASE role WHEN 'manager' THEN 1 WHEN 'worker' THEN parent_id IS NOT NULL
                        ELSE parent_id IS NULL END)",
            );
            // Migration 60, which runs after, lifts the archived rule (its own test is below), and
            // migrations 61, 66 and 67 add the `tasks`, `notified` and `schedule_id` columns to
            // the end of the table's SQL; 67 adds an index too.
            let archived =
                strip("archived_at TEXT CHECK (archived_at IS NULL OR parent_id IS NULL),");
            let end = "parent_idISNULL)))STRICT";
            let tasks = "parent_idISNULL)),tasksTEXTCHECK(tasksISNULLOR(json_valid(tasks)\
                         ANDjson_type(tasks)='array')),notifiedTEXT,\
                         schedule_idINTEGERREFERENCESschedules(id)ONDELETESETNULL)STRICT";
            let mut expected: Vec<String> = before
                .iter()
                .map(|entry| {
                    entry
                        .replace(&rule, &new_rule)
                        .replace(&archived, "archived_atTEXT,")
                        .replace(end, tasks)
                })
                .collect();
            expected.push(
                "index chat_sessions_by_schedule: CREATEINDEXchat_sessions_by_scheduleON\
                 chat_sessions(schedule_id)WHEREschedule_idISNOTNULL"
                    .to_owned(),
            );
            expected.sort();
            assert_ne!(expected, before, "the old rule was found");
            assert_eq!(schema_of(conn, "chat_sessions"), expected);
            let roles: Vec<(i64, Option<String>)> = conn
                .prepare("SELECT id, role FROM chat_sessions ORDER BY id")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let role = |role: &str| Some(role.to_owned());
            assert_eq!(
                roles,
                [
                    (1, role("manager")),
                    (2, role("worker")),
                    (3, role("foreman")),
                    (4, None)
                ]
            );

            // The rule: a manager at the top or hired; the Director only at the top; a worker
            // only hired.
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
            conn.execute("DELETE FROM chat_sessions WHERE id = 1", [])?;
            let left: i64 = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM chat_entries) + (SELECT COUNT(*) FROM chat_queue)
                        + (SELECT COUNT(*) FROM chat_timers)
                        + (SELECT COUNT(*) FROM chat_sessions WHERE id IN (1, 2))",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(left, 0);
            let (counted, held) = bytes(conn);
            assert_eq!(counted, held);
            Ok(())
        })
        .unwrap();
    }

    /// Migration 60 rebuilds `chat_sessions` so a hire may be archived, as 57 rebuilt it: every row
    /// of every table stays, the references hold (and still cascade), and the columns, indexes and
    /// triggers are as they were, the one CHECK aside. A hire still can't be starred or on Autopilot.
    #[test]
    fn migration_60_lets_a_hire_be_archived_and_keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("director.db");
        let mut conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..59] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 59).unwrap();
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
        let (before, counts) = (schema_of(&conn, "chat_sessions"), row_counts(&conn));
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
        // As `migrate` runs it: foreign keys off, and checked before the commit.
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute_batch(MIGRATIONS[59]).unwrap();
        tx.pragma_update(None, "user_version", 60).unwrap();
        let broken: Vec<String> = tx
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(broken.is_empty(), "{broken:?}");
        tx.commit().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();

        assert_eq!(row_counts(&conn), counts);
        assert_eq!(bytes(&conn), stored);
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        let strip = |sql: &str| -> String { sql.split_whitespace().collect() };
        let rule = strip("archived_at TEXT CHECK (archived_at IS NULL OR parent_id IS NULL),");
        let expected: Vec<String> = before
            .iter()
            .map(|entry| entry.replace(&rule, "archived_atTEXT,"))
            .collect();
        assert_ne!(expected, before, "the old rule was found");
        assert_eq!(schema_of(&conn, "chat_sessions"), expected);
        // The rows kept their marks, the starred and archived chat's included.
        let marks: Vec<(i64, Option<String>, Option<String>, i64)> = conn
            .prepare("SELECT id, starred_at, archived_at, autopilot FROM chat_sessions ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            marks,
            [
                (1, Some("x".into()), Some("y".into()), 1),
                (2, None, None, 0),
                (3, None, None, 0)
            ]
        );

        // A hire may be archived; it may not be starred, nor on Autopilot.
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
    fn migration_61_keeps_a_task_list_to_a_json_array_or_none() {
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
    fn migration_59_adds_call_times_and_the_screens_share_and_checks_them() {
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
