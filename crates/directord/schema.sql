-- The schema a new database has. `cargo test` writes this file
-- (db.rs, `schema_sql_is_what_a_new_database_has`); don't edit it.
-- user_version 89

CREATE TABLE projects (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    , team_id INTEGER REFERENCES teams(id) ON DELETE CASCADE) STRICT;

CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        email         TEXT NOT NULL UNIQUE,
        name          TEXT NOT NULL,
        password_hash TEXT NOT NULL,
        created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    , passkey_user TEXT, chat_bytes INTEGER NOT NULL DEFAULT 0 CHECK (chat_bytes >= 0), email_sign_in INTEGER NOT NULL DEFAULT 1
        CHECK (email_sign_in IN (0, 1)), notify_finished INTEGER NOT NULL DEFAULT 1
        CHECK (notify_finished IN (0, 1)), notify_email INTEGER NOT NULL DEFAULT 0
        CHECK (notify_email IN (0, 1))) STRICT;

CREATE TABLE logins (
        id           INTEGER PRIMARY KEY,
        user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        token_hash   TEXT NOT NULL UNIQUE,
        user_agent   TEXT,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        expires_at   TEXT NOT NULL
    , method TEXT NOT NULL DEFAULT 'legacy'
        CHECK (method IN ('legacy', 'password', 'passkey', 'device', 'email')), passkey_id INTEGER REFERENCES passkeys (id) ON DELETE CASCADE, ends_at TEXT) STRICT;

CREATE INDEX logins_by_user ON logins(user_id);

CREATE TABLE model_visibility (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        rules      TEXT NOT NULL CHECK (json_valid(rules) AND json_type(rules) = 'array'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;

CREATE TABLE model_pins (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        pins       TEXT NOT NULL CHECK (json_valid(pins) AND json_type(pins) = 'array'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;

CREATE TABLE machines (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        name         TEXT NOT NULL,
        os           TEXT NOT NULL,
        token_hash   TEXT NOT NULL UNIQUE,
        created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        last_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    , mcp_json TEXT
        CHECK (mcp_json IS NULL OR (json_valid(mcp_json) AND json_type(mcp_json) = 'array')), harnesses_json TEXT
        CHECK (harnesses_json IS NULL
               OR (json_valid(harnesses_json) AND json_type(harnesses_json) = 'array')), about TEXT NOT NULL DEFAULT ''
        CHECK (length(about) <= 500)) STRICT;

CREATE INDEX machines_by_user ON machines(user_id);

CREATE TABLE machine_join_codes (
        code_hash  TEXT PRIMARY KEY,
        user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL
    ) STRICT;

CREATE TABLE orgs (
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
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')), wiki_bytes INTEGER NOT NULL DEFAULT 0 CHECK (wiki_bytes >= 0),
        UNIQUE (org_id, name)
    ) STRICT;

CREATE TABLE team_members (
        team_id INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        PRIMARY KEY (team_id, user_id)
    ) STRICT;

CREATE INDEX team_members_by_user ON team_members(user_id);

CREATE INDEX projects_by_team ON projects(team_id);

CREATE TABLE "provider_keys" (
        team_id    INTEGER REFERENCES teams(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        sealed     BLOB NOT NULL,
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        UNIQUE (team_id, name)
    ) STRICT;

CREATE TABLE invites (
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

CREATE INDEX invite_teams_by_team ON invite_teams(team_id);

CREATE TABLE tool_reviews (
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
    , screen_nanos INTEGER
        CHECK (screen_nanos IS NULL OR screen_nanos BETWEEN 0 AND cost_nanos)) STRICT;

CREATE INDEX tool_reviews_by_call ON tool_reviews(session_id, call_id);

CREATE INDEX tool_reviews_by_team ON tool_reviews(team_id);

CREATE TABLE "chat_entries" (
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
        parent_id          INTEGER REFERENCES "chat_entries"(id),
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
        first_kept_id      INTEGER REFERENCES "chat_entries"(id)
            CHECK (first_kept_id IS NULL OR kind = 'compaction'),
        tokens_before      INTEGER
            CHECK (tokens_before IS NULL OR (kind = 'compaction' AND tokens_before >= 0)), from_session_id INTEGER
        REFERENCES chat_sessions(id) ON DELETE SET NULL, model_machine_id INTEGER
        REFERENCES machines(id) ON DELETE SET NULL
        CHECK (model_machine_id IS NULL OR provider = 'machine'), context_note_tokens INTEGER
        CHECK (context_note_tokens IS NULL
               OR (kind = 'tool_result' AND context_note_tokens BETWEEN 1 AND 4294967295)), call_ms INTEGER
        CHECK (call_ms IS NULL OR (kind IN ('assistant', 'compaction')
                                   AND call_ms BETWEEN 0 AND 4294967295)), budget_note_nanos INTEGER
         CHECK (budget_note_nanos IS NULL
                OR (kind = 'tool_result' AND budget_note_nanos > 0)), to_user INTEGER
         CHECK (to_user IS NULL OR (to_user = 1 AND kind = 'assistant')),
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

CREATE INDEX chat_entries_by_session ON chat_entries(session_id, id);

CREATE INDEX chat_entries_by_parent ON chat_entries(session_id, parent_id);

CREATE INDEX chat_entries_by_team ON chat_entries(team_id);

CREATE TRIGGER chat_entries_become_head AFTER INSERT ON chat_entries
    BEGIN
        UPDATE chat_sessions SET head_id = NEW.id WHERE id = NEW.session_id;
    END;

CREATE TABLE chat_queue (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
        text       TEXT NOT NULL,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    , from_session_id INTEGER
        REFERENCES chat_sessions(id) ON DELETE SET NULL) STRICT;

CREATE INDEX chat_queue_by_session ON chat_queue(session_id, id);

CREATE TABLE password_resets (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        token_hash TEXT NOT NULL UNIQUE,
        created_by INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        expires_at TEXT NOT NULL
    ) STRICT;

CREATE INDEX password_resets_by_creator ON password_resets(created_by);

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
    , aaguid TEXT, synced INTEGER NOT NULL DEFAULT 0 CHECK (synced IN (0, 1)), added_user_agent TEXT, used_user_agent TEXT, phone_used_at TEXT, waiting_since TEXT, added_how TEXT);

CREATE INDEX passkeys_user ON passkeys (user_id);

CREATE TABLE machine_model_teams (
        machine_id INTEGER NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
        team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        PRIMARY KEY (machine_id, team_id)
    ) STRICT;

CREATE INDEX machine_model_teams_by_team ON machine_model_teams (team_id);

CREATE TABLE model_tiers (
        user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        tiers      TEXT NOT NULL CHECK (json_valid(tiers) AND json_type(tiers) = 'object'),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    ) STRICT;

CREATE TABLE wiki_pages (
        id         INTEGER PRIMARY KEY,
        team_id    INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
        path       TEXT NOT NULL CHECK (length(path) BETWEEN 1 AND 200),
        text       TEXT,
        revision   INTEGER NOT NULL CHECK (revision >= 1),
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')), revision_bytes INTEGER NOT NULL DEFAULT 0
        CHECK (revision_bytes >= 0),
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
    ) STRICT;

CREATE TABLE director_settings (
        user_id         INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        allowance_nanos INTEGER NOT NULL DEFAULT 5000000000 CHECK (allowance_nanos > 0),
        hidden_toolsets TEXT NOT NULL DEFAULT '[]'
            CHECK (json_valid(hidden_toolsets) AND json_type(hidden_toolsets) = 'array'),
        tool_policies   TEXT NOT NULL DEFAULT '{}'
            CHECK (json_valid(tool_policies) AND json_type(tool_policies) = 'object')
    , asks_go_to TEXT NOT NULL DEFAULT 'hirer'
        CHECK (asks_go_to IN ('hirer', 'user')), unattended_turns INTEGER NOT NULL DEFAULT 100
        CHECK (unattended_turns BETWEEN 10 AND 10000), context_warn_tokens INTEGER NOT NULL DEFAULT 300000
        CHECK (context_warn_tokens BETWEEN 10000 AND 10000000), context_warn_percent INTEGER NOT NULL DEFAULT 50
        CHECK (context_warn_percent BETWEEN 10 AND 90), context_warn_every_percent INTEGER NOT NULL DEFAULT 10
        CHECK (context_warn_every_percent BETWEEN 5 AND 50), context_compact_percent INTEGER NOT NULL DEFAULT 75
        CHECK (context_compact_percent BETWEEN 50 AND 100), compaction TEXT NOT NULL DEFAULT 'cached'
        CHECK (compaction IN ('cached', 'fast')), memory INTEGER NOT NULL DEFAULT 1
         CHECK (memory IN (0, 1)), memory_from TEXT, context_compact_tokens INTEGER NOT NULL
         DEFAULT 10000000 CHECK (context_compact_tokens BETWEEN 50000 AND 10000000)) STRICT;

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

CREATE INDEX deleted_spend_by_user ON deleted_spend (user_id, day);

CREATE TABLE chat_timers (
        session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
        due_at     TEXT NOT NULL,
        note       TEXT NOT NULL CHECK (length(note) BETWEEN 1 AND 2000),
        set_at     TEXT NOT NULL
    , page TEXT
         CHECK (page IS NULL OR length(page) BETWEEN 1 AND 200), changed TEXT CHECK (changed IS NULL OR page IS NOT NULL)) STRICT;

CREATE INDEX chat_timers_by_due ON chat_timers (due_at);

CREATE TABLE shell_jobs (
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

CREATE TABLE tool_spend (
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

CREATE INDEX tool_spend_by_team ON tool_spend (team_id);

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
    END;

CREATE INDEX chat_entries_by_parent_id ON chat_entries (parent_id)
        WHERE parent_id IS NOT NULL;

CREATE INDEX chat_entries_by_first_kept ON chat_entries (first_kept_id)
        WHERE first_kept_id IS NOT NULL;

CREATE INDEX chat_entries_by_review ON chat_entries (review_id) WHERE review_id IS NOT NULL;

CREATE INDEX chat_entries_by_sender ON chat_entries (from_session_id)
        WHERE from_session_id IS NOT NULL;

CREATE INDEX chat_queue_by_sender ON chat_queue (from_session_id)
        WHERE from_session_id IS NOT NULL;

CREATE INDEX wiki_revisions_by_session ON wiki_revisions (session_id)
        WHERE session_id IS NOT NULL;

CREATE INDEX shell_jobs_by_session ON shell_jobs (session_id);

CREATE TABLE "chat_sessions" (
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
    , tasks TEXT
        CHECK (tasks IS NULL OR (json_valid(tasks) AND json_type(tasks) = 'array')), notified TEXT, schedule_id INTEGER
        REFERENCES schedules(id) ON DELETE SET NULL, shared_at TEXT
         CHECK (shared_at IS NULL OR parent_id IS NULL), rules TEXT
         CHECK (rules IS NULL OR (parent_id IS NULL AND length(rules) BETWEEN 1 AND 8000)), pages TEXT NOT NULL DEFAULT '[]'
         CHECK (json_valid(pages) AND json_type(pages) = 'array'), asks_hirer TEXT
         CHECK (asks_hirer IS NULL
                OR (parent_id IS NOT NULL AND length(asks_hirer) BETWEEN 1 AND 4000))) STRICT;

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
    END;

CREATE TABLE chat_files (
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
    END;

CREATE INDEX logins_passkey ON logins (passkey_id) WHERE passkey_id IS NOT NULL;

CREATE TABLE push_subscriptions (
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

CREATE TABLE schedules (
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

CREATE INDEX chat_sessions_by_schedule ON chat_sessions (schedule_id)
        WHERE schedule_id IS NOT NULL;

CREATE TABLE summaries (
        entry_id    INTEGER PRIMARY KEY REFERENCES chat_entries(id) ON DELETE CASCADE,
        summary     TEXT CHECK (summary IS NULL OR length(summary) BETWEEN 1 AND 60),
        model       TEXT NOT NULL,
        attempts    INTEGER NOT NULL CHECK (attempts >= 1),
        error       TEXT,
        retry_at    TEXT,
        updated_at  TEXT NOT NULL
    ) STRICT;

CREATE INDEX chat_entries_spend ON chat_entries (session_id, created_at)
         WHERE kind IN ('assistant', 'compaction');

CREATE INDEX tool_reviews_by_session ON tool_reviews (session_id, created_at);

CREATE VIEW wiki_live AS
         SELECT id, 't' || team_id AS team, path, text FROM wiki_pages WHERE text IS NOT NULL;

CREATE VIRTUAL TABLE wiki_fts USING fts5(team, path, text, content = 'wiki_live',
         content_rowid = 'id', tokenize = 'porter unicode61 remove_diacritics 2');

CREATE TABLE 'wiki_fts_data'(id INTEGER PRIMARY KEY, block BLOB);

CREATE TABLE 'wiki_fts_idx'(segid, term, pgno, PRIMARY KEY(segid, term)) WITHOUT ROWID;

CREATE TABLE 'wiki_fts_docsize'(id INTEGER PRIMARY KEY, sz BLOB);

CREATE TABLE 'wiki_fts_config'(k PRIMARY KEY, v) WITHOUT ROWID;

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

CREATE TABLE wiki_links (
        page_id INTEGER NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
        target  TEXT NOT NULL CHECK (length(target) BETWEEN 1 AND 200),
        PRIMARY KEY (page_id, target)
    ) STRICT, WITHOUT ROWID;

CREATE INDEX wiki_links_to ON wiki_links (target, page_id);

CREATE TABLE memory_runs (
        session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
        through_id INTEGER CHECK (through_id IS NULL OR through_id > 0),
        attempts   INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
        error      TEXT,
        retry_at   TEXT,
        updated_at TEXT NOT NULL
    ) STRICT;

CREATE TABLE memory_imports (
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
    ) STRICT, WITHOUT ROWID;

CREATE INDEX chat_sessions_shared ON chat_sessions (team_id) WHERE shared_at IS NOT NULL;

CREATE TRIGGER chat_sessions_unshare AFTER UPDATE OF team_id ON chat_sessions
         WHEN NEW.shared_at IS NOT NULL AND NEW.team_id IS NOT OLD.team_id
     BEGIN
         UPDATE chat_sessions SET shared_at = NULL WHERE id = NEW.id;
     END;

CREATE TABLE this_server (
         id        INTEGER PRIMARY KEY CHECK (id = 1),
         random_id TEXT NOT NULL CHECK (length(random_id) = 12)
     ) STRICT;

CREATE TABLE pools (
         team_id     INTEGER PRIMARY KEY REFERENCES teams(id) ON DELETE CASCADE,
         spent_nanos INTEGER NOT NULL DEFAULT 0 CHECK (spent_nanos >= 0)
     , hourly_nanos INTEGER NOT NULL DEFAULT 5000000000
         CHECK (hourly_nanos > 0), go_on_hour TEXT, refill_to_nanos INTEGER
         CHECK (refill_to_nanos IS NULL OR refill_to_nanos > 0), refilled_week TEXT, keep_full_most_nanos INTEGER
         CHECK (keep_full_most_nanos IS NULL OR keep_full_most_nanos > 0)) STRICT;

CREATE TABLE pool_entries (
         id           INTEGER PRIMARY KEY,
         team_id      INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         amount_nanos INTEGER NOT NULL CHECK (amount_nanos > 0),
         kind         TEXT NOT NULL CHECK (kind IN ('start', 'added', 'refill')),
         user_id      INTEGER REFERENCES users(id) ON DELETE SET NULL,
         created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
     ) STRICT;

CREATE INDEX pool_entries_by_team ON pool_entries (team_id, id);

CREATE TRIGGER teams_have_a_pool AFTER INSERT ON teams BEGIN
         INSERT INTO pools (team_id) VALUES (NEW.id);
         INSERT INTO pool_entries (team_id, amount_nanos, kind) VALUES (NEW.id, 5000000000, 'start');
     END;

CREATE TABLE pool_waits (
         session_id INTEGER PRIMARY KEY REFERENCES chat_sessions(id) ON DELETE CASCADE,
         since      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
     ) STRICT;

CREATE TABLE pool_hours (
         team_id     INTEGER NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
         hour        TEXT NOT NULL,
         spent_nanos INTEGER NOT NULL CHECK (spent_nanos >= 0),
         PRIMARY KEY (team_id, hour)
     ) STRICT;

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
     END;

CREATE TABLE tickets (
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

CREATE INDEX tickets_by_adder ON tickets (added_by);

CREATE TABLE key_balances (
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
     END;
