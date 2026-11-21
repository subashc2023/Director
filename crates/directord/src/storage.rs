//! What an account's chats and an org's wiki hold (`plans/storage-limits.md`). Migration 54's
//! triggers keep the counts in the statement of every write, cascades included: a chat's
//! `stored_bytes` (its entries and reviews), an account's `chat_bytes` (its chats, hires'
//! included), a wiki page's `revision_bytes` (its history) and a team's `wiki_bytes` (its pages
//! with their history; an org's wiki is its teams' sum). A row counts its stored text in UTF-8
//! bytes, plus 200 for an entry's or a review's row and indexes and 100 for a wiki page's or
//! revision's.
//!
//! At its limit, an account starts nothing new in its chats, and its running turns stop at their
//! next model call (`chat`). The server's owner (the first account) is measured but never
//! limited: it is their disk.

use rusqlite::{Connection, params};
use serde::Serialize;
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::column_error;

/// Most chats, and most deleted pages an org, `GET /api/me/storage` lists.
const BIGGEST: i64 = 20;

/// The limits the server's owner set, in bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// What one account's chats may hold, its hires' included (`DIRECTOR_CHAT_STORAGE_MB`).
    pub chats: u64,
    /// What one org's wiki may hold, every team's pages with their history
    /// (`DIRECTOR_WIKI_STORAGE_MB`).
    pub wiki: u64,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        chats: 2_000_000_000,
        wiki: 128_000_000,
    };

    /// `DIRECTOR_CHAT_STORAGE_MB` and `DIRECTOR_WIKI_STORAGE_MB` as set, in decimal megabytes, at
    /// least 10 and 1. Empty is unset: the default. The error names the variable.
    pub fn parse(chats_mb: &str, wiki_mb: &str) -> Result<Limits, String> {
        Ok(Limits {
            chats: megabytes(
                "DIRECTOR_CHAT_STORAGE_MB",
                chats_mb,
                10,
                Self::DEFAULT.chats,
            )?,
            wiki: megabytes("DIRECTOR_WIKI_STORAGE_MB", wiki_mb, 1, Self::DEFAULT.wiki)?,
        })
    }
}

/// Variable `name`'s value `raw` in bytes: a whole number of megabytes from `least` to
/// `u32::MAX` (4 PB, which keeps the bytes far inside SQLite's integers), or `default` when empty.
fn megabytes(name: &str, raw: &str, least: u32, default: u64) -> Result<u64, String> {
    if raw.is_empty() {
        return Ok(default);
    }
    match raw.parse::<u32>() {
        Ok(mb) if mb >= least => Ok(u64::from(mb) * 1_000_000),
        _ => Err(format!(
            "{name} must be a whole number of megabytes from {least} to {}, not {raw:?}",
            u32::MAX
        )),
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What part of a limit is used, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Use {
    pub bytes: u64,
    /// `None` for the server's owner, who is never limited.
    pub limit: Option<u64>,
}

impl Use {
    /// The limit, when this is at it or past it.
    pub fn full(self) -> Option<u64> {
        self.limit.filter(|&limit| self.bytes >= limit)
    }
}

/// The chats of `user`'s account against `limits`. One read.
pub fn chats(conn: &Connection, limits: Limits, user: UserId) -> rusqlite::Result<Use> {
    conn.query_row(
        "SELECT chat_bytes,
                EXISTS (SELECT 1 FROM orgs WHERE operator = 1 AND personal_of = users.id)
         FROM users WHERE id = ?1",
        [user.0],
        |row| use_of(row, limits.chats),
    )
}

/// The same, for the account chat `session` is in: what each model call checks. The chat from
/// before accounts has none until the first sign-up adopts it, and no limit meanwhile.
pub fn chats_of(conn: &Connection, limits: Limits, session: i64) -> rusqlite::Result<Use> {
    conn.query_row(
        "SELECT COALESCE(u.chat_bytes, 0),
                u.id IS NULL
                OR EXISTS (SELECT 1 FROM orgs WHERE operator = 1 AND personal_of = u.id)
         FROM chat_sessions s LEFT JOIN users u ON u.id = s.user_id WHERE s.id = ?1",
        [session],
        |row| use_of(row, limits.chats),
    )
}

/// The wiki of `team`'s org against `limits`: the sum of its teams' bytes. The server owner's
/// personal org has no limit.
pub fn wiki_of(conn: &Connection, limits: Limits, team: i64) -> rusqlite::Result<Use> {
    conn.query_row(
        "SELECT (SELECT COALESCE(SUM(t.wiki_bytes), 0) FROM teams t WHERE t.org_id = o.id),
                o.operator
         FROM teams x JOIN orgs o ON o.id = x.org_id WHERE x.id = ?1",
        [team],
        |row| use_of(row, limits.wiki),
    )
}

/// Why a wiki write of `text` is refused: the org's wiki would pass its limit with the text's
/// two copies, the page's and its revision's (`storage::wiki_of`). A delete adds no text and
/// always goes through.
pub fn wiki_refused(used: Use, text: &str) -> Option<String> {
    let limit = used.limit?;
    let adds = 2 * (100 + text.len() as u64);
    (used.bytes + adds > limit).then(|| {
        format!(
            "This organization's wiki holds {}; this server's limit for an organization is {}. \
             Delete pages with their history in the Wiki page, or deleted pages' history in \
             Settings → Usage, to make room.",
            size(used.bytes),
            size(limit)
        )
    })
}

/// A row of bytes and whether its owner is exempt, against `limit`.
fn use_of(row: &rusqlite::Row, limit: u64) -> rusqlite::Result<Use> {
    let exempt: bool = row.get(1)?;
    Ok(Use {
        bytes: bytes_at(row, 0)?,
        limit: (!exempt).then_some(limit),
    })
}

/// What an account's chats and wikis hold (`GET /api/me/storage`).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Storage {
    /// The account's chats, hires' included.
    pub chats: Use,
    /// The `BIGGEST` chats holding the most, each with its hires, biggest first.
    pub biggest: Vec<ChatSize>,
    /// Each org the account is in, personal first.
    pub wikis: Vec<OrgWiki>,
}

/// A chat nobody hired, with what it and its hires hold.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ChatSize {
    pub session_id: i64,
    pub title: String,
    pub bytes: u64,
    pub updated_at: String,
    pub archived: bool,
}

/// An org's wiki: its teams' pages with their history, against its limit.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct OrgWiki {
    pub org_id: i64,
    pub name: String,
    /// The account's own org, which every account has.
    pub personal: bool,
    pub wiki: Use,
    /// Each of its teams, biggest first.
    pub teams: Vec<TeamWiki>,
    /// For the org's owners and admins, who manage its teams: its deleted pages, whose history
    /// still counts, the `BIGGEST` first. Empty for anyone else.
    pub deleted: Vec<DeletedPage>,
}

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct TeamWiki {
    pub team_id: i64,
    pub name: String,
    pub bytes: u64,
}

/// A deleted page, which a manager deletes with its history (`wiki::purge`) to make room.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DeletedPage {
    pub team_id: i64,
    pub path: String,
    /// The deletion's, the page's newest: what the purge is made from.
    pub revision: i64,
    /// What the purge frees: the page's row and its history.
    pub bytes: u64,
    pub deleted_at: String,
}

/// What `user`'s chats and wikis hold, against `limits`. Its walk of the account's chat trees
/// runs only when someone looks (Settings, Usage).
pub fn storage(conn: &Connection, limits: Limits, user: UserId) -> rusqlite::Result<Storage> {
    let biggest = conn
        .prepare(
            "WITH RECURSIVE tree(root, id) AS (
                 SELECT id, id FROM chat_sessions WHERE user_id = ?1 AND parent_id IS NULL
                 UNION ALL
                 SELECT tree.root, s.id FROM chat_sessions s JOIN tree ON s.parent_id = tree.id
             )
             SELECT r.id, r.title, SUM(s.stored_bytes) AS bytes, r.updated_at,
                    r.archived_at IS NOT NULL
             FROM tree JOIN chat_sessions s ON s.id = tree.id
                       JOIN chat_sessions r ON r.id = tree.root
             GROUP BY tree.root ORDER BY bytes DESC, r.id LIMIT ?2",
        )?
        .query_map(params![user.0, BIGGEST], |row| {
            Ok(ChatSize {
                session_id: row.get(0)?,
                title: row.get(1)?,
                bytes: bytes_at(row, 2)?,
                updated_at: row.get(3)?,
                archived: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let orgs: Vec<(i64, String, bool, bool)> = conn
        .prepare(
            "SELECT o.id, o.name, o.personal_of IS NOT NULL, m.role IN ('owner', 'admin')
             FROM orgs o JOIN org_members m ON m.org_id = o.id AND m.user_id = ?1
             ORDER BY o.personal_of IS NULL, o.name, o.id",
        )?
        .query_map([user.0], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut wikis = Vec::with_capacity(orgs.len());
    for (org_id, name, personal, manages) in orgs {
        let teams: Vec<TeamWiki> = conn
            .prepare(
                "SELECT id, name, wiki_bytes FROM teams WHERE org_id = ?1
                 ORDER BY wiki_bytes DESC, name",
            )?
            .query_map([org_id], |row| {
                Ok(TeamWiki {
                    team_id: row.get(0)?,
                    name: row.get(1)?,
                    bytes: bytes_at(row, 2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let operator: bool =
            conn.query_row("SELECT operator FROM orgs WHERE id = ?1", [org_id], |row| {
                row.get(0)
            })?;
        let deleted = if manages {
            conn.prepare(
                "SELECT p.team_id, p.path, p.revision, 100 + p.revision_bytes, p.updated_at
                 FROM wiki_pages p JOIN teams t ON t.id = p.team_id
                 WHERE t.org_id = ?1 AND p.text IS NULL
                 ORDER BY p.revision_bytes DESC, p.id LIMIT ?2",
            )?
            .query_map(params![org_id, BIGGEST], |row| {
                Ok(DeletedPage {
                    team_id: row.get(0)?,
                    path: row.get(1)?,
                    revision: row.get(2)?,
                    bytes: bytes_at(row, 3)?,
                    deleted_at: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?
        } else {
            Vec::new()
        };
        wikis.push(OrgWiki {
            org_id,
            name,
            personal,
            wiki: Use {
                bytes: teams.iter().map(|team| team.bytes).sum(),
                limit: (!operator).then_some(limits.wiki),
            },
            teams,
            deleted,
        });
    }
    Ok(Storage {
        chats: chats(conn, limits, user)?,
        biggest,
        wikis,
    })
}

/// Column `i` of `row`, a count of bytes, never below 0 by its CHECK.
fn bytes_at(row: &rusqlite::Row, i: usize) -> rusqlite::Result<u64> {
    let bytes: i64 = row.get(i)?;
    u64::try_from(bytes).map_err(|err| column_error(i, rusqlite::types::Type::Integer, err))
}

/// Why something the user starts in their chats is refused, while those are full.
pub fn chats_refused(used: Use) -> Option<String> {
    used.full().map(|limit| {
        format!(
            "Your chats hold {}; this server's limit for an account is {}. Delete some in \
             Settings → Usage.",
            size(used.bytes),
            size(limit)
        )
    })
}

/// The notice a turn stops with before a model call, while its account's chats are full.
pub fn chats_stopped(used: Use) -> Option<String> {
    used.full().map(|limit| {
        format!(
            "Stopped: your chats hold {}; this server's limit for an account is {}. Delete chats \
             in Settings → Usage, then send a message to go on.",
            size(used.bytes),
            size(limit)
        )
    })
}

/// `bytes` for people, in decimal units: "2.0 GB", "1.5 KB", "900 bytes".
pub fn size(bytes: u64) -> String {
    for (unit, name) in [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "KB")] {
        if bytes >= unit {
            return format!("{:.1} {name}", bytes as f64 / unit as f64);
        }
    }
    format!("{bytes} bytes")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use rusqlite::{Connection, params};

    use super::*;
    use crate::chat_store;
    use crate::db::Db;
    use crate::files::{Attach, FileKind, NewStored, Sha256};
    use crate::sessions;
    use crate::sessions::tests::insert_user;
    use crate::teams;
    use crate::wiki::{self, Author};

    /// The counter `(what, id)` as stored and as this test recounts it from the rows, with Rust's
    /// UTF-8 lengths rather than SQL's, for every chat, account, wiki page and team.
    pub(crate) type Counters = BTreeMap<(&'static str, i64), (i64, i64)>;

    /// Every counter, stored and recounted.
    pub(crate) fn recount(conn: &Connection) -> rusqlite::Result<Counters> {
        fn sum(columns: &[Option<String>]) -> i64 {
            columns.iter().flatten().map(|c| c.len() as i64).sum()
        }
        let mut chats: BTreeMap<i64, i64> = BTreeMap::new();
        let mut entries = conn.prepare(
            "SELECT session_id, text, tool_calls, reasoning_details, thinking, context_json
             FROM chat_entries",
        )?;
        let mut rows = entries.query([])?;
        while let Some(row) = rows.next()? {
            let columns: Vec<Option<String>> = (1..=5)
                .map(|i| row.get(i))
                .collect::<rusqlite::Result<_>>()?;
            *chats.entry(row.get(0)?).or_default() += 200 + sum(&columns);
        }
        let mut reviews =
            conn.prepare("SELECT session_id, arguments, summary, reason FROM tool_reviews")?;
        let mut rows = reviews.query([])?;
        while let Some(row) = rows.next()? {
            let columns: Vec<Option<String>> = (1..=3)
                .map(|i| row.get(i))
                .collect::<rusqlite::Result<_>>()?;
            *chats.entry(row.get(0)?).or_default() += 200 + sum(&columns);
        }
        let mut files = conn.prepare("SELECT session_id, name, bytes FROM chat_files")?;
        let mut rows = files.query([])?;
        while let Some(row) = rows.next()? {
            let bytes: i64 = row.get(2)?;
            *chats.entry(row.get(0)?).or_default() += 200 + sum(&[row.get(1)?]) + bytes;
        }
        let mut counters = Counters::new();
        let mut accounts: BTreeMap<i64, i64> = BTreeMap::new();
        let mut sessions = conn.prepare("SELECT id, user_id, stored_bytes FROM chat_sessions")?;
        let mut rows = sessions.query([])?;
        while let Some(row) = rows.next()? {
            let (id, user, stored): (i64, Option<i64>, i64) =
                (row.get(0)?, row.get(1)?, row.get(2)?);
            let counted = chats.get(&id).copied().unwrap_or(0);
            counters.insert(("chat", id), (stored, counted));
            if let Some(user) = user {
                *accounts.entry(user).or_default() += counted;
            }
        }
        let mut users = conn.prepare("SELECT id, chat_bytes FROM users")?;
        let mut rows = users.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let counted = accounts.get(&id).copied().unwrap_or(0);
            counters.insert(("account", id), (row.get(1)?, counted));
        }
        let mut history: BTreeMap<i64, i64> = BTreeMap::new();
        let mut revisions = conn.prepare("SELECT page_id, text FROM wiki_revisions")?;
        let mut rows = revisions.query([])?;
        while let Some(row) = rows.next()? {
            *history.entry(row.get(0)?).or_default() += 100 + sum(&[row.get(1)?]);
        }
        let mut teams: BTreeMap<i64, i64> = BTreeMap::new();
        let mut pages = conn.prepare("SELECT id, team_id, text, revision_bytes FROM wiki_pages")?;
        let mut rows = pages.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let counted = history.get(&id).copied().unwrap_or(0);
            counters.insert(("page", id), (row.get(3)?, counted));
            *teams.entry(row.get(1)?).or_default() += 100 + sum(&[row.get(2)?]) + counted;
        }
        let mut stored = conn.prepare("SELECT id, wiki_bytes FROM teams")?;
        let mut rows = stored.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let counted = teams.get(&id).copied().unwrap_or(0);
            counters.insert(("team", id), (row.get(1)?, counted));
        }
        Ok(counters)
    }

    /// The counters whose stored value isn't what the rows add up to.
    fn miscounted(conn: &Connection) -> Counters {
        let mut counters = recount(conn).unwrap();
        counters.retain(|_, (stored, counted)| stored != counted);
        counters
    }

    /// Fails unless every counter equals its recount; `after` names the write it follows.
    pub(crate) fn assert_counted(conn: &Connection, after: &str) {
        let wrong = miscounted(conn);
        assert!(
            wrong.is_empty(),
            "after {after}: (what, id) → (stored, recounted): {wrong:?}"
        );
    }

    /// A chat of `user`'s in their personal team: the Director's, or a worker `parent` hired.
    fn new_chat(conn: &Connection, user: UserId, parent: Option<i64>) -> rusqlite::Result<i64> {
        let team = teams::personal(conn, user)?.unwrap().id;
        conn.query_row(
            "INSERT INTO chat_sessions (user_id, team_id, title, model, role, budget_nanos,
                                        parent_id)
             VALUES (?1, ?2, 'Chat', 'a/b', IIF(?3 IS NULL, 'foreman', 'worker'), 1, ?3)
             RETURNING id",
            params![user.0, team, parent],
            |row| row.get(0),
        )
    }

    /// One of each kind of entry in `chat`, the multi-byte text in each counted column, and a
    /// review; `check` after each. Returns the review's id.
    fn every_entry(
        conn: &Connection,
        chat: i64,
        check: &mut dyn FnMut(&Connection, &str),
    ) -> rusqlite::Result<i64> {
        chat_store::insert_user(conn, chat, "héllo 👋", None)?;
        check(conn, "a user message");
        chat_store::insert_notice(conn, chat, "Stopped: ünder budget")?;
        check(conn, "a notice");
        let context = r#"{"breaks":[120,480],"tool_specs":[{"name":"wiki_read","description":"Rëads"}],"machines":"TOWER — Windows"}"#;
        for kind in ["system", "context"] {
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, context_json)
                 VALUES (?1, ?2, 'You are Director — ✓', ?3)",
                params![chat, kind, context],
            )?;
            check(conn, kind);
        }
        conn.execute(
            r#"INSERT INTO chat_entries (session_id, kind, text, tool_calls, reasoning_details,
                                         thinking, model)
               VALUES (?1, 'assistant', 'Lët me look', '[{"id":"c1","name":"wiki_read","arguments":"{\"path\":\"ä\"}"}]',
                       '[{"type":"reasoning.text","text":"…"}]', 'Thinking 🤔', 'a/b')"#,
            [chat],
        )?;
        check(conn, "a reply");
        conn.execute(
            "INSERT INTO chat_entries (session_id, kind, text, tool_call_id, tool_name, is_error)
             VALUES (?1, 'tool_result', 'Pägé text', 'c1', 'wiki_read', 0)",
            [chat],
        )?;
        check(conn, "a tool result");
        let review = conn.query_row(
            "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, stage, verdict,
                                       summary, reason, ms)
             VALUES (?1, 'c1', 'shell_run', '{\"command\":\"ls ü\"}', 'review', 'allow',
                     'Lists — files', 'Häs no effect', 3)
             RETURNING id",
            [chat],
            |row| row.get(0),
        )?;
        check(conn, "a review");
        let first: i64 = conn.query_row(
            "SELECT MIN(id) FROM chat_entries WHERE session_id = ?1",
            [chat],
            |row| row.get(0),
        )?;
        conn.execute(
            "INSERT INTO chat_entries (session_id, kind, text, model, first_kept_id,
                                       tokens_before)
             VALUES (?1, 'compaction', 'Summary: ✓ done', 'a/b', ?2, 9000)",
            params![chat, first],
        )?;
        conn.execute(
            "INSERT INTO chat_entries (session_id, kind, text, context_json)
             VALUES (?1, 'system', 'Fresh — prompt', ?2)",
            params![chat, context],
        )?;
        check(conn, "a compaction and its system entry");
        Ok(review)
    }

    /// Every way the counted rows change, in order, with `check` after each: what the server
    /// writes, the cascades of its deletes, and the changes only a repair by hand makes, which
    /// the triggers count all the same. The first error a statement gives ends it (a counter
    /// that would go below 0 is one, by its CHECK).
    fn every_path(
        conn: &Connection,
        check: &mut dyn FnMut(&Connection, &str),
    ) -> rusqlite::Result<()> {
        let ann = insert_user(conn, "ann@example.com");
        let bob = insert_user(conn, "bob@example.com");
        let chat = new_chat(conn, bob, None)?;
        let review = every_entry(conn, chat, check)?;
        let first: i64 = conn.query_row(
            "SELECT MIN(id) FROM chat_entries WHERE session_id = ?1",
            [chat],
            |row| row.get(0),
        )?;
        let old_leaf: i64 = conn.query_row(
            "SELECT head_id FROM chat_sessions WHERE id = ?1",
            [chat],
            |row| row.get(0),
        )?;
        chat_store::insert_user(conn, chat, "héllo again", Some(first))?;
        check(conn, "an edit's branch");
        let hire = new_chat(conn, bob, Some(chat))?;
        chat_store::insert_user(conn, hire, "Brief: ✓ fix it", None)?;
        check(conn, "a hire's brief");
        chat_store::queue_from(conn, chat, hire, "Report: dönë")?;
        chat_store::deliver_queued(conn, chat)?;
        check(conn, "a queued message's delivery");
        let file = |name: &str| {
            Attach::New(NewStored {
                name: name.into(),
                kind: FileKind::Text,
                sha256: Sha256::of(name.as_bytes()),
                bytes: 1_000,
                tokens: 250,
            })
        };
        conn.execute(
            "UPDATE chat_sessions SET turn = 'messages' WHERE id = ?1",
            [chat],
        )?;
        chat_store::queue(conn, chat, "fïles", &[file("ä.md"), file("b.md")])?;
        chat_store::deliver_queued(conn, chat)?;
        check(conn, "a message with files");
        let taken = chat_store::queue(conn, chat, "", &[file("c.md")])?.unwrap();
        check(conn, "a queued message with a file");
        chat_store::unqueue(conn, chat, taken.id)?;
        check(conn, "a queued message taken back with its file");
        conn.execute("UPDATE chat_sessions SET turn = NULL WHERE id = ?1", [chat])?;
        conn.execute(
            "UPDATE chat_entries
             SET context_json = json_set(context_json, '$.tool_specs[0].description', 'Óld.')
             WHERE kind = 'system' AND session_id = ?1",
            [chat],
        )?;
        check(conn, "a system entry's prompt changed");
        conn.execute(
            "UPDATE tool_reviews SET summary = 'A longer summary — by hand' WHERE id = ?1",
            [review],
        )?;
        check(conn, "a review changed by hand");
        conn.execute("DELETE FROM chat_entries WHERE id = ?1", [old_leaf])?;
        check(conn, "an entry off the branch deleted by hand");
        conn.execute("DELETE FROM tool_reviews WHERE id = ?1", [review])?;
        check(conn, "a review deleted by hand");

        // The wiki.
        let bobs = teams::personal(conn, bob)?.unwrap().id;
        let write = |path: &str, text: Option<&str>, by: Author| {
            wiki::write(conn, Limits::DEFAULT, bobs, path, text, by, None)
                .map(|written| written.unwrap())
        };
        write("notes/e", Some("Fïrst"), Author::Person(bob))?;
        check(conn, "a page written");
        write("notes/e", Some("Second, longer — ✓"), Author::Agent(hire))?;
        check(conn, "a page rewritten by an agent");
        for n in 0..=wiki::MAX_REVISIONS {
            write(
                "plans/x",
                Some(&"ü".repeat(n as usize)),
                Author::Person(bob),
            )?;
        }
        check(conn, "the revision trim");
        write("plans/x", None, Author::Person(bob))?;
        check(conn, "a page deleted");
        conn.execute(
            "UPDATE wiki_revisions SET text = 'By hand: ✓'
             WHERE page_id = (SELECT id FROM wiki_pages WHERE path = 'notes/e') AND revision = 1",
            [],
        )?;
        check(conn, "a revision changed by hand");
        conn.execute("DELETE FROM wiki_pages WHERE path = 'plans/x'", [])?;
        check(conn, "a page removed with its history");

        sessions::delete(conn, bob, chat)?;
        check(conn, "a chat deleted with its hire, whose revision stays");

        // A chat nobody had, given to the first account.
        conn.execute(
            "INSERT INTO chat_sessions (id, title, model) VALUES (90, 'Earlier', 'a/b')",
            [],
        )?;
        chat_store::insert_user(conn, 90, "Bëfore accounts", None)?;
        check(conn, "a chat with no account");
        teams::adopt_unclaimed(conn, ann, teams::personal(conn, ann)?.unwrap())?;
        check(conn, "a chat given an account");

        // An account deleted by hand leaves its chats; the account that gets its id has them.
        let carl = insert_user(conn, "carl@example.com");
        let carls = new_chat(conn, carl, None)?;
        chat_store::insert_user(conn, carls, "Cärl's", None)?;
        conn.pragma_update(None, "foreign_keys", false)?;
        conn.execute("DELETE FROM users WHERE id = ?1", [carl.0])?;
        conn.pragma_update(None, "foreign_keys", true)?;
        check(conn, "an account deleted by hand");
        let again = insert_user(conn, "carl.again@example.com");
        assert_eq!(again, carl, "the newest id is given again");
        check(conn, "an account that got a deleted one's id");

        // An org of bob's with two teams, a chat and pages, deleted a team, then the org.
        conn.execute("INSERT INTO orgs (id, name) VALUES (50, 'Acme')", [])?;
        conn.execute(
            "INSERT INTO org_members (org_id, user_id, role) VALUES (50, ?1, 'owner')",
            [bob.0],
        )?;
        conn.execute(
            "INSERT INTO teams (id, org_id, name) VALUES (60, 50, 'One'), (61, 50, 'Two')",
            [],
        )?;
        conn.execute(
            "INSERT INTO team_members (team_id, user_id) VALUES (60, ?1), (61, ?1)",
            [bob.0],
        )?;
        for team in [60, 61] {
            wiki::write(
                conn,
                Limits::DEFAULT,
                team,
                "index",
                Some("Ïndex"),
                Author::Person(bob),
                None,
            )?
            .unwrap();
        }
        let acme = conn.query_row(
            "INSERT INTO chat_sessions (user_id, team_id, title, model, role, budget_nanos)
             VALUES (?1, 60, 'Acme chat', 'a/b', 'foreman', 1) RETURNING id",
            [bob.0],
            |row| row.get::<_, i64>(0),
        )?;
        chat_store::insert_user(conn, acme, "Ïn Acme", None)?;
        check(conn, "an org's pages and chat");
        wiki::write(
            conn,
            Limits::DEFAULT,
            60,
            "moved",
            Some("Mövë me"),
            Author::Person(bob),
            None,
        )?
        .unwrap();
        conn.execute(
            "UPDATE wiki_pages SET team_id = 61 WHERE team_id = 60 AND path = 'moved'",
            [],
        )?;
        check(conn, "a page moved to another team by hand");
        teams::move_chats_home(conn, 60)?;
        conn.execute("DELETE FROM teams WHERE id = 60", [])?;
        check(conn, "a team deleted");
        conn.execute("DELETE FROM orgs WHERE id = 50", [])?;
        check(conn, "an org deleted");

        // Bob's account, with a chat, a hire and pages left, deleted whole.
        let last = new_chat(conn, bob, None)?;
        every_entry(conn, last, check)?;
        let last_hire = new_chat(conn, bob, Some(last))?;
        chat_store::insert_user(conn, last_hire, "Brïef", None)?;
        write("index", Some("Bob's ïndex"), Author::Agent(last_hire))?;
        conn.execute("DELETE FROM users WHERE id = ?1", [bob.0])?;
        check(conn, "an account deleted");
        Ok(())
    }

    #[test]
    fn every_counter_equals_a_recount_after_every_write() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let mut counted = std::collections::BTreeSet::new();
            every_path(conn, &mut |conn, after| {
                assert_counted(conn, after);
                for ((what, _), (stored, _)) in recount(conn).unwrap() {
                    if stored > 0 {
                        counted.insert(what);
                    }
                }
            })?;
            // Something was counted at every level along the way.
            assert_eq!(
                counted.into_iter().collect::<Vec<_>>(),
                ["account", "chat", "page", "team"]
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn text_counts_its_utf8_bytes_and_a_row_its_overhead() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let chat = new_chat(conn, ann, None)?;
            // é is 2 bytes and 👋 4: 1 + 2 + 4 = 7.
            chat_store::insert_user(conn, chat, "aé👋", None)?;
            let (stored, account): (i64, i64) = conn.query_row(
                "SELECT s.stored_bytes, u.chat_bytes FROM chat_sessions s
                 JOIN users u ON u.id = s.user_id WHERE s.id = ?1",
                [chat],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!((stored, account), (207, 207));
            let team = teams::personal(conn, ann)?.unwrap().id;
            wiki::write(
                conn,
                Limits::DEFAULT,
                team,
                "p",
                Some("aé"),
                Author::Person(ann),
                None,
            )?
            .unwrap();
            // The page's text and its one revision, 3 bytes and 100 each.
            let wiki: i64 = conn.query_row(
                "SELECT wiki_bytes FROM teams WHERE id = ?1",
                [team],
                |row| row.get(0),
            )?;
            assert_eq!(wiki, 206);
            Ok(())
        })
        .unwrap();
    }

    /// The next of a fixed sequence (Knuth's MMIX LCG), below `n`.
    fn next(state: &mut u64, n: usize) -> usize {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((*state >> 33) as usize) % n
    }

    #[test]
    fn counters_hold_over_two_thousand_random_writes() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let mut state = 54;
            let texts = ["a", "é", "👋 hi", "", "Lönger text — ✓ with more in it"];
            let mut users = vec![insert_user(conn, "u0@example.com")];
            let mut chats: Vec<(UserId, i64)> = Vec::new();
            for step in 0..2_000 {
                let text = texts[next(&mut state, texts.len())];
                let user = users[next(&mut state, users.len())];
                let chat = (!chats.is_empty()).then(|| chats[next(&mut state, chats.len())]);
                let team = teams::personal(conn, user)?.unwrap().id;
                let path = format!("p{}", next(&mut state, 4));
                let what = match (next(&mut state, 10), chat) {
                    (0, _) if users.len() < 6 => {
                        users.push(insert_user(conn, &format!("u{step}@example.com")));
                        "an account"
                    }
                    (1, _) | (_, None) => {
                        let parent = chats
                            .iter()
                            .find(|(owner, _)| *owner == user)
                            .filter(|_| next(&mut state, 2) == 0)
                            .map(|&(_, id)| id);
                        chats.push((user, new_chat(conn, user, parent)?));
                        "a chat"
                    }
                    (2, Some((_, chat))) => {
                        chat_store::insert_user(conn, chat, text, None)?;
                        "a message"
                    }
                    (3, Some((_, chat))) => {
                        conn.execute(
                            "INSERT INTO chat_entries (session_id, kind, text, context_json)
                             VALUES (?1, 'system', ?2, json_object('t', ?2))",
                            params![chat, text],
                        )?;
                        "a system entry"
                    }
                    (4, Some((_, chat))) => {
                        conn.execute(
                            "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments,
                                                       stage, verdict, reason, ms)
                             VALUES (?1, 'c', 't', ?2, 'rule', 'allow', ?2, 0)",
                            params![chat, text],
                        )?;
                        "a review"
                    }
                    (5, Some((owner, chat))) => {
                        sessions::delete(conn, owner, chat)?;
                        let alive: Vec<i64> = conn
                            .prepare("SELECT id FROM chat_sessions")?
                            .query_map([], |row| row.get(0))?
                            .collect::<rusqlite::Result<_>>()?;
                        chats.retain(|(_, id)| alive.contains(id));
                        "a chat deleted"
                    }
                    (6 | 7, _) => {
                        wiki::write(
                            conn,
                            Limits::DEFAULT,
                            team,
                            &path,
                            Some(text),
                            Author::Person(user),
                            None,
                        )?
                        .unwrap();
                        "a page written"
                    }
                    (8, _) => {
                        let _ = wiki::write(
                            conn,
                            Limits::DEFAULT,
                            team,
                            &path,
                            None,
                            Author::Person(user),
                            None,
                        )?;
                        "a page deleted, or not there"
                    }
                    (_, Some((_, chat))) => {
                        conn.execute(
                            "UPDATE chat_entries SET context_json = json_object('t', ?2)
                             WHERE session_id = ?1 AND kind = 'system'",
                            params![chat, text],
                        )?;
                        "a system entry changed"
                    }
                };
                assert_counted(conn, &format!("step {step}, {what}"));
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn each_trigger_is_what_keeps_its_counter() {
        let names: Vec<String> = Db::open_in_memory()
            .unwrap()
            .call_now(|conn| {
                conn.prepare(
                    "SELECT name FROM sqlite_master
                     WHERE type = 'trigger' AND name LIKE '%\\_stored\\_%' ESCAPE '\\'
                     ORDER BY name",
                )?
                .query_map([], |row| row.get(0))?
                .collect()
            })
            .unwrap();
        // Migration 54's 16, and 62's two for files.
        assert_eq!(names.len(), 18);
        for name in names {
            let db = Db::open_in_memory().unwrap();
            db.call_now(|conn| conn.execute_batch(&format!("DROP TRIGGER {name}")))
                .unwrap();
            let mut first_wrong = None;
            let ran = db.call_now(|conn| {
                every_path(conn, &mut |conn, after| {
                    if first_wrong.is_none() && !miscounted(conn).is_empty() {
                        first_wrong = Some(after.to_owned());
                    }
                })
            });
            assert!(
                ran.is_err() || first_wrong.is_some(),
                "nothing noticed {name} was gone"
            );
        }
    }

    #[test]
    fn limits_are_whole_megabytes_from_their_least_and_the_default_when_empty() {
        assert_eq!(Limits::parse("", ""), Ok(Limits::DEFAULT));
        assert_eq!(
            Limits::parse("10", "1"),
            Ok(Limits {
                chats: 10_000_000,
                wiki: 1_000_000
            })
        );
        assert_eq!(
            Limits::parse("4294967295", "").map(|limits| limits.chats),
            Ok(4_294_967_295_000_000)
        );
        for bad in ["9", "-10", "1.5", "2GB", " 10", "4294967296"] {
            let err = Limits::parse(bad, "").unwrap_err();
            assert!(
                err.starts_with("DIRECTOR_CHAT_STORAGE_MB must be"),
                "{bad:?}"
            );
        }
        let err = Limits::parse("", "0").unwrap_err();
        assert!(
            err.starts_with("DIRECTOR_WIKI_STORAGE_MB must be a whole number of megabytes from 1")
        );
    }

    #[test]
    fn a_size_is_in_decimal_units_and_a_use_is_full_at_its_limit() {
        let sizes = [0, 999, 1_000, 1_550, 2_000_000_000, 128_000_000].map(size);
        assert_eq!(
            sizes,
            [
                "0 bytes",
                "999 bytes",
                "1.0 KB",
                "1.6 KB",
                "2.0 GB",
                "128.0 MB"
            ]
        );
        let used = |bytes, limit| Use { bytes, limit };
        assert_eq!(used(9, Some(10)).full(), None);
        assert_eq!(used(10, Some(10)).full(), Some(10));
        assert_eq!(used(11, Some(10)).full(), Some(10));
        assert_eq!(used(u64::MAX, None).full(), None, "the owner is never full");
        assert_eq!(
            chats_refused(used(2_100_000_000, Some(2_000_000_000))).unwrap(),
            "Your chats hold 2.1 GB; this server's limit for an account is 2.0 GB. Delete some \
             in Settings → Usage."
        );
    }

    #[test]
    fn an_account_is_limited_unless_it_owns_the_server_and_a_chat_with_none_never_is() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let limits = Limits {
                chats: 10_000_000,
                wiki: 1_000_000,
            };
            let ann = insert_user(conn, "ann@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let bobs = new_chat(conn, bob, None)?;
            chat_store::insert_user(conn, bobs, "hi", None)?;
            let used = |bytes, limit| Use { bytes, limit };
            assert_eq!(chats(conn, limits, ann)?, used(0, None));
            assert_eq!(chats(conn, limits, bob)?, used(202, Some(10_000_000)));
            assert_eq!(chats_of(conn, limits, bobs)?, used(202, Some(10_000_000)));
            conn.execute(
                "INSERT INTO chat_sessions (id, title, model) VALUES (90, 'Earlier', 'a/b')",
                [],
            )?;
            assert_eq!(chats_of(conn, limits, 90)?, used(0, None));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn storage_lists_the_biggest_chats_with_their_hires_and_each_orgs_wiki_personal_first() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let limits = Limits {
                chats: 10_000_000,
                wiki: 1_000_000,
            };
            insert_user(conn, "owner@example.com");
            let bob = insert_user(conn, "bob@example.com");
            // 22 chats of growing size; the 22nd's hire holds more than any chat alone.
            let mut ids = Vec::new();
            for n in 1..=22 {
                let chat = new_chat(conn, bob, None)?;
                chat_store::insert_user(conn, chat, &"x".repeat(n * 10), None)?;
                ids.push(chat);
            }
            let hire = new_chat(conn, bob, Some(ids[21]))?;
            chat_store::insert_user(conn, hire, &"y".repeat(1_000), None)?;
            conn.execute(
                "UPDATE chat_sessions SET archived_at = updated_at WHERE id = ?1",
                [ids[20]],
            )?;
            // An org of Bob's whose two teams hold pages.
            conn.execute_batch(
                "INSERT INTO orgs (id, name) VALUES (50, 'Acme');
                 INSERT INTO teams (id, org_id, name) VALUES (60, 50, 'One'), (61, 50, 'Two');",
            )?;
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role) VALUES (50, ?1, 'owner')",
                [bob.0],
            )?;
            wiki::write(
                conn,
                limits,
                61,
                "p",
                Some("abc"),
                Author::Person(bob),
                None,
            )?
            .unwrap();

            let got = storage(conn, limits, bob)?;
            assert_eq!(got.chats, chats(conn, limits, bob)?);
            assert_eq!(got.chats.limit, Some(10_000_000));
            assert_eq!(got.biggest.len(), 20);
            let first = &got.biggest[0];
            assert_eq!(
                (first.session_id, first.bytes),
                (ids[21], 200 + 220 + 200 + 1_000)
            );
            assert_eq!(
                (got.biggest[1].session_id, got.biggest[1].archived),
                (ids[20], true)
            );
            assert!(got.biggest.windows(2).all(|w| w[0].bytes >= w[1].bytes));
            let orgs: Vec<(&str, bool, u64, Option<u64>)> = got
                .wikis
                .iter()
                .map(|org| {
                    (
                        org.name.as_str(),
                        org.personal,
                        org.wiki.bytes,
                        org.wiki.limit,
                    )
                })
                .collect();
            assert_eq!(
                orgs,
                [
                    ("Personal", true, 0, Some(1_000_000)),
                    ("Acme", false, 206, Some(1_000_000))
                ]
            );
            let teams: Vec<(&str, u64)> = got.wikis[1]
                .teams
                .iter()
                .map(|team| (team.name.as_str(), team.bytes))
                .collect();
            assert_eq!(teams, [("Two", 206), ("One", 0)]);
            // The server's owner sees theirs with no limit.
            let owner = storage(conn, limits, UserId(1))?;
            assert_eq!((owner.chats.limit, owner.wikis[0].wiki.limit), (None, None));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn an_orgs_managers_see_its_deleted_pages_biggest_first_and_a_purge_frees_what_one_holds() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let conn: &Connection = conn;
            let limits = Limits {
                chats: 10_000_000,
                wiki: 1_000_000,
            };
            insert_user(conn, "owner@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let cat = insert_user(conn, "cat@example.com");
            conn.execute_batch(
                "INSERT INTO orgs (id, name) VALUES (50, 'Acme');
                 INSERT INTO teams (id, org_id, name) VALUES (60, 50, 'One'), (61, 50, 'Two');",
            )?;
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role)
                 VALUES (50, ?1, 'admin'), (50, ?2, 'member')",
                params![bob.0, cat.0],
            )?;
            let write = |team: i64, path: &str, text: Option<&str>| {
                wiki::write(conn, limits, team, path, text, Author::Person(bob), None)
                    .map(|written| written.unwrap())
            };
            // One deleted page more than are listed, across both teams, each written a character
            // longer than the last; and a live page.
            for n in 0..=BIGGEST {
                let path = format!("p{n}");
                let text = "x".repeat(usize::try_from(n).unwrap() + 1);
                write(60 + n % 2, &path, Some(&text))?;
                write(60 + n % 2, &path, None)?;
            }
            write(60, "live", Some("abc"))?;
            let acme = |user| -> rusqlite::Result<OrgWiki> {
                let wikis = storage(conn, limits, user)?.wikis;
                Ok(wikis.into_iter().find(|org| org.org_id == 50).unwrap())
            };

            let seen = acme(bob)?;
            assert_eq!(seen.deleted.len(), 20);
            let first = &seen.deleted[0];
            // Its row, its revision of 21 characters, and the deletion's.
            assert_eq!(
                (
                    first.team_id,
                    first.path.as_str(),
                    first.revision,
                    first.bytes
                ),
                (60, "p20", 2, 100 + (100 + 21) + 100)
            );
            assert!(seen.deleted.windows(2).all(|w| w[0].bytes >= w[1].bytes));
            assert!(
                seen.deleted
                    .iter()
                    .all(|page| !["p0", "live"].contains(&page.path.as_str())),
                "past the 20th, and live pages, aren't listed"
            );
            assert_eq!(acme(cat)?.deleted, [], "a member sees none");

            // A purge from the revision listed frees what the list said, and the next one shows.
            assert_eq!(
                wiki::purge(conn, first.team_id, &first.path, first.revision)?,
                Some(Ok(()))
            );
            let after = acme(bob)?;
            assert_eq!(after.wiki.bytes, seen.wiki.bytes - first.bytes);
            assert_eq!(after.deleted.len(), 20);
            assert_eq!(
                after.deleted.last().map(|page| page.path.as_str()),
                Some("p0")
            );
            Ok(())
        })
        .unwrap();
    }
}
