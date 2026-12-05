//! The team wiki (`plans/superagent.md`, Phase 4): pages a team's people and agents share and
//! keep current, in the database so every member reaches them whatever machine they use. A page
//! is a path (lowercase segments of `a-z0-9._-` joined by `/`) and its text, with every revision
//! and who made it: a person, or an agent (its chat). It is Karpathy's "LLM wiki": an `index`
//! page, pages it links to, and the model keeping them up to date; agents find things in it by
//! words, best first (`find`), or with a regex, as in code.

use std::sync::Arc;

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use director_machine::Outcome;
use director_machine::file_tools::{self, Pattern};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::notes;
use crate::storage::{self, Limits};
use crate::teams;

pub mod find;
pub mod links;

/// Longest page, in characters.
pub const MAX_PAGE_CHARS: usize = 64_000;
/// Most pages a team keeps, deleted ones not counted.
pub const MAX_PAGES: i64 = 2_000;
/// Most revisions a page keeps: the oldest go first.
pub const MAX_REVISIONS: i64 = 200;
/// Longest path, in characters.
pub const MAX_PATH_CHARS: usize = 200;
/// Most matches `wiki_search` shows.
const MAX_MATCHES: usize = 200;
/// Most pages `wiki_list` lists.
const MAX_LISTED: usize = 500;
/// The page every chat offered the wiki is told (`context::ChatContext::set_wiki_index`).
pub const INDEX: &str = "index";
/// Where the team's agent types are: page `agents/<name>` is one, in a type file's format
/// (`agent_types`).
pub const TYPES: &str = "agents/";
/// Where the team's skills are: page `skills/<name>` is one, in a `SKILL.md`'s format.
pub const SKILLS: &str = "skills/";
/// Most pages under `TYPES`, and under `SKILLS`, read for a chat (`library`), as a machine sends
/// at most 50 type files.
const MAX_LIBRARY: usize = 50;
/// Where Director's own manual is: read-only pages built into the binary (`docs/manual/*.md`),
/// which every team's wiki has, so agents read how Director works as they read the rest.
pub const MANUAL: &str = "director/";
/// The manual's pages, by path.
const MANUAL_PAGES: [(&str, &str); 10] = [
    (
        "director/agent-types",
        include_str!("../../../docs/manual/agent-types.md"),
    ),
    (
        "director/compaction-and-recall",
        include_str!("../../../docs/manual/compaction-and-recall.md"),
    ),
    (
        "director/limits",
        include_str!("../../../docs/manual/limits.md"),
    ),
    (
        "director/memory",
        include_str!("../../../docs/manual/memory.md"),
    ),
    (
        "director/papercuts",
        include_str!("../../../docs/manual/papercuts.md"),
    ),
    (
        "director/roles-and-hiring",
        include_str!("../../../docs/manual/roles-and-hiring.md"),
    ),
    (
        "director/self-fix",
        include_str!("../../../docs/manual/self-fix.md"),
    ),
    (
        "director/skills",
        include_str!("../../../docs/manual/skills.md"),
    ),
    (
        "director/tools",
        include_str!("../../../docs/manual/tools.md"),
    ),
    (
        "director/wiki",
        include_str!("../../../docs/manual/wiki.md"),
    ),
];

/// The manual's page `path`, if there is one: revision 1, and no time it changed (`updated_at`
/// is empty), since it changes only with Director.
fn manual_page(path: &str) -> Option<Page> {
    MANUAL_PAGES
        .iter()
        .find(|(at, _)| *at == path)
        .map(|(path, text)| Page {
            path: (*path).to_owned(),
            text: (*text).to_owned(),
            revision: 1,
            updated_at: String::new(),
        })
}

/// Who made a revision.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Author {
    Person(UserId),
    /// An agent, by its chat.
    Agent(i64),
}

/// A page as it is now.
#[derive(Debug, PartialEq)]
pub struct Page {
    pub path: String,
    pub text: String,
    pub revision: i64,
    pub updated_at: String,
}

/// Why a write didn't happen; each is a message for whoever asked.
#[derive(Debug, PartialEq)]
pub enum Refused {
    Invalid(String),
    /// The page is at another revision than the one the edit was made from.
    Stale {
        now: i64,
    },
}

/// Whether `path` can name a page; the error says why not.
pub fn check_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.chars().count() > MAX_PATH_CHARS {
        return Err(format!("a page's path is 1 to {MAX_PATH_CHARS} characters"));
    }
    let segment_ok = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.chars().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
            })
    };
    if !path.split('/').all(segment_ok) {
        return Err(format!(
            "{path:?} isn't a page's path: lowercase letters, digits, . _ and -, in segments joined by /"
        ));
    }
    Ok(())
}

/// Team `team`'s page `path`, the manual's included; `None` when there is none, or it was deleted.
pub fn read(conn: &Connection, team: i64, path: &str) -> rusqlite::Result<Option<Page>> {
    if let Some(page) = manual_page(path) {
        return Ok(Some(page));
    }
    conn.query_row(
        "SELECT path, text, revision, updated_at FROM wiki_pages
         WHERE team_id = ?1 AND path = ?2 AND text IS NOT NULL",
        params![team, path],
        |row| {
            Ok(Page {
                path: row.get(0)?,
                text: row.get(1)?,
                revision: row.get(2)?,
                updated_at: row.get(3)?,
            })
        },
    )
    .optional()
}

/// Team `team`'s pages under `prefix` (all with `""`), the manual's included, by path: each
/// page's path, length in characters, revision and last change (empty for the manual's).
/// Deleted pages are left out.
pub fn list(
    conn: &Connection,
    team: i64,
    prefix: &str,
) -> rusqlite::Result<Vec<(String, i64, i64, String)>> {
    let mut pages = conn
        .prepare_cached(
            "SELECT path, length(text), revision, updated_at FROM wiki_pages
             WHERE team_id = ?1 AND text IS NOT NULL AND substr(path, 1, length(?2)) = ?2
             ORDER BY path",
        )?
        .query_map(params![team, prefix], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let manual = MANUAL_PAGES
        .iter()
        .filter(|(path, _)| path.starts_with(prefix))
        .filter_map(|(path, _)| manual_page(path))
        .map(|page| {
            let chars = i64::try_from(page.text.chars().count()).unwrap_or(i64::MAX);
            (page.path, chars, page.revision, page.updated_at)
        });
    pages.extend(manual);
    // Byte order, as SQLite's binary collation sorts the rest.
    pages.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(pages)
}

/// Pages of the team's library, its agent types (`TYPES`) or skills (`SKILLS`), as read for a chat.
#[derive(Debug, Default)]
pub struct Library {
    /// By path, each its path and text: the first `MAX_LIBRARY`.
    pub pages: Vec<(String, String)>,
    /// When there are more, a problem saying so, for the user.
    pub more: Option<String>,
}

/// Team `team`'s pages under `prefix` (`TYPES` or `SKILLS`).
pub fn library(conn: &Connection, team: i64, prefix: &str) -> rusqlite::Result<Library> {
    // Rows are stepped lazily in the unique index's order, so only those taken are read.
    let mut pages = conn
        .prepare_cached(
            "SELECT path, text FROM wiki_pages
             WHERE team_id = ?1 AND text IS NOT NULL AND substr(path, 1, length(?2)) = ?2
             ORDER BY path",
        )?
        .query_map(params![team, prefix], |row| Ok((row.get(0)?, row.get(1)?)))?
        .take(MAX_LIBRARY + 1)
        .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
    let more = (pages.len() > MAX_LIBRARY).then(|| {
        pages.truncate(MAX_LIBRARY);
        format!("the team wiki: only the first {MAX_LIBRARY} pages under {prefix} are read")
    });
    Ok(Library { pages, more })
}

/// Makes `text` (`None`: deleted) page `path` of team `team`, by `author`, as a new revision; the
/// newest `MAX_REVISIONS` are kept. `from`: the revision the change was made from, when the caller
/// edited one (a person's editor; 0 for a page that didn't exist): another one now is `Stale`.
/// Run inside the caller's transaction, so the page and its revision land together. Text
/// that would take the team's org past its wiki limit (`limits`) is refused; a delete always
/// goes through. The team's chats waiting on the page are made due (`timers::page_written`):
/// the caller nudges the timer task (`Chat::timer_set`), or they fire within a minute.
pub fn write(
    conn: &Connection,
    limits: Limits,
    team: i64,
    path: &str,
    text: Option<&str>,
    author: Author,
    from: Option<i64>,
) -> rusqlite::Result<Result<Page, Refused>> {
    if let Err(why) = check_path(path) {
        return Ok(Err(Refused::Invalid(why)));
    }
    if path.starts_with(MANUAL) {
        return Ok(Err(Refused::Invalid(format!(
            "{MANUAL} is Director's own manual, built in: it can't be changed; write your own page \
             outside it"
        ))));
    }
    if let Some(text) = text
        && text.chars().count() > MAX_PAGE_CHARS
    {
        return Ok(Err(Refused::Invalid(format!(
            "a page is at most {MAX_PAGE_CHARS} characters"
        ))));
    }
    let now: Option<(i64, i64, bool)> = conn
        .query_row(
            "SELECT id, revision, text IS NOT NULL FROM wiki_pages WHERE team_id = ?1 AND path = ?2",
            params![team, path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let current = now.and_then(|(_, revision, live)| live.then_some(revision));
    // A page that doesn't exist, or was deleted, is at revision 0 to an edit.
    if let Some(from) = from
        && from != current.unwrap_or(0)
    {
        return Ok(Err(Refused::Stale {
            now: current.unwrap_or(0),
        }));
    }
    if text.is_none() && current.is_none() {
        return Ok(Err(Refused::Invalid(format!("there is no page {path}"))));
    }
    if text.is_some() && current.is_none() {
        let pages: i64 = conn.query_row(
            "SELECT COUNT(*) FROM wiki_pages WHERE team_id = ?1 AND text IS NOT NULL",
            [team],
            |row| row.get(0),
        )?;
        if pages >= MAX_PAGES {
            return Ok(Err(Refused::Invalid(format!(
                "the team has {MAX_PAGES} pages, the most it keeps; delete one first"
            ))));
        }
    }
    if let Some(text) = text
        && let Some(why) = storage::wiki_refused(storage::wiki_of(conn, limits, team)?, text)
    {
        return Ok(Err(Refused::Invalid(why)));
    }
    let (id, revision): (i64, i64) = conn.query_row(
        "INSERT INTO wiki_pages (team_id, path, text, revision) VALUES (?1, ?2, ?3, 1)
         ON CONFLICT (team_id, path) DO UPDATE
         SET text = excluded.text, revision = revision + 1,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         RETURNING id, revision",
        params![team, path, text],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    links::keep(conn, id, path, text)?;
    let (user, agent) = match author {
        Author::Person(user) => (Some(user.0), None),
        Author::Agent(session) => (None, Some(session)),
    };
    conn.execute(
        "INSERT INTO wiki_revisions (page_id, revision, text, user_id, session_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, revision, text, user, agent],
    )?;
    conn.execute(
        "DELETE FROM wiki_revisions WHERE page_id = ?1 AND revision <= ?2",
        params![id, revision - MAX_REVISIONS],
    )?;
    crate::timers::page_written(conn, team, (path, revision, text.is_some()), author)?;
    let updated_at = conn.query_row(
        "SELECT updated_at FROM wiki_pages WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    Ok(Ok(Page {
        path: path.to_owned(),
        text: text.unwrap_or_default().to_owned(),
        revision,
        updated_at,
    }))
}

/// Removes page `path` of team `team` with every revision, freeing what it held (`storage`):
/// Delete with history. `from`: the revision the change was made from, which must be the page's
/// newest (its deletion's, for a page already deleted), else it is `Stale`. `None` when the team
/// has no such page, which is so for the manual's. Run inside the caller's transaction.
pub fn purge(
    conn: &Connection,
    team: i64,
    path: &str,
    from: i64,
) -> rusqlite::Result<Option<Result<(), Refused>>> {
    let now: Option<i64> = conn
        .query_row(
            "SELECT revision FROM wiki_pages WHERE team_id = ?1 AND path = ?2",
            params![team, path],
            |row| row.get(0),
        )
        .optional()?;
    let Some(now) = now else {
        return Ok(None);
    };
    if now != from {
        return Ok(Some(Err(Refused::Stale { now })));
    }
    conn.execute(
        "DELETE FROM wiki_pages WHERE team_id = ?1 AND path = ?2",
        params![team, path],
    )?;
    Ok(Some(Ok(())))
}

/// One of a page's revisions: its number, its text (`None`: the page was deleted), who made it
/// (`by`: the person's name, or the agent chat's title) and when.
#[derive(Debug, PartialEq)]
pub struct Revision {
    pub revision: i64,
    pub text: Option<String>,
    pub author: Option<Author>,
    pub by: Option<String>,
    pub created_at: String,
}

/// Page `path`'s revisions, newest first; empty when the team has no such page.
pub fn revisions(conn: &Connection, team: i64, path: &str) -> rusqlite::Result<Vec<Revision>> {
    conn.prepare_cached(
        "SELECT r.revision, r.text, r.user_id, r.session_id, r.created_at,
                COALESCE(u.name, s.title) AS by
         FROM wiki_revisions r JOIN wiki_pages p ON p.id = r.page_id
         LEFT JOIN users u ON u.id = r.user_id
         LEFT JOIN chat_sessions s ON s.id = r.session_id
         WHERE p.team_id = ?1 AND p.path = ?2 ORDER BY r.revision DESC",
    )?
    .query_map(params![team, path], |row| {
        let user: Option<i64> = row.get(2)?;
        let agent: Option<i64> = row.get(3)?;
        Ok(Revision {
            revision: row.get(0)?,
            text: row.get(1)?,
            author: match (user, agent) {
                (Some(user), _) => Some(Author::Person(UserId(user))),
                (None, Some(agent)) => Some(Author::Agent(agent)),
                (None, None) => None,
            },
            by: row.get("by")?,
            created_at: row.get(4)?,
        })
    })?
    .collect()
}

/// A page as the web app lists it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WikiPageInfo {
    pub path: String,
    /// Its length, in characters.
    pub chars: i64,
    pub revision: i64,
    /// Empty for a page of the manual.
    pub updated_at: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WikiPages {
    /// By path.
    pub pages: Vec<WikiPageInfo>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WikiPage {
    pub path: String,
    pub text: String,
    pub revision: i64,
    /// Empty for a page of the manual.
    pub updated_at: String,
    /// A page of Director's manual (`MANUAL`): it can't be changed, and has no history.
    pub read_only: bool,
    /// The pages that link to it, by path (`links`).
    pub linked_from: Vec<String>,
    /// The pages it links to that don't exist.
    pub missing: Vec<String>,
}

impl WikiPage {
    /// `page` of team `team`, with its links.
    fn of(conn: &Connection, team: i64, page: Page) -> rusqlite::Result<WikiPage> {
        let mut targets = links::targets(&page.text);
        targets.remove(&page.path);
        Ok(WikiPage {
            read_only: page.path.starts_with(MANUAL),
            linked_from: links::linked_from(conn, team, &page.path)?,
            missing: links::missing(conn, team, &targets)?,
            path: page.path,
            text: page.text,
            revision: page.revision,
            updated_at: page.updated_at,
        })
    }
}

/// A person's change to a page (`PUT .../wiki/page?path=`).
#[derive(Debug, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct WikiWrite {
    pub text: String,
    /// The revision the change was made from; `null` for a new page. Another one now is a 409, so
    /// two people's changes never overwrite each other unseen.
    pub revision: Option<i64>,
}

/// A revision as the web app shows it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WikiRevision {
    pub revision: i64,
    /// `null`: the page was deleted.
    pub text: Option<String>,
    /// The person's name, or the agent chat's title; `null` once they're gone.
    pub by: Option<String>,
    /// The agent's chat, when an agent made it.
    pub agent: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct WikiRevisions {
    /// Newest first.
    pub revisions: Vec<WikiRevision>,
}

#[derive(Deserialize)]
struct PrefixQuery {
    prefix: Option<String>,
}

#[derive(Deserialize)]
struct FindQuery {
    q: String,
    prefix: Option<String>,
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
    /// For a delete: the revision it was made from.
    revision: Option<i64>,
    /// For a delete: remove the page with its history (`purge`), for the team's managers.
    #[serde(default)]
    purge: bool,
}

/// What the wiki's routes need: the database, and the limits writes are held to.
#[derive(Clone)]
pub struct Wiki {
    pub db: Db,
    pub limits: Limits,
    /// The chats' timer task's nudge (`Chat::timer_set`): a person's write may wake a chat that
    /// waits on the page (`timers::page_written`).
    pub timers: Arc<Notify>,
}

pub fn routes() -> Router<Wiki> {
    Router::new()
        .route("/teams/{id}/wiki", get(list_pages))
        .route("/teams/{id}/wiki/find", get(find_pages))
        .route("/teams/{id}/wiki/graph", get(page_graph))
        .route(
            "/teams/{id}/wiki/page",
            get(get_page).put(put_page).delete(delete_page),
        )
        .route("/teams/{id}/wiki/revisions", get(page_revisions))
}

fn no_page(path: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("there is no page {path}"))
}

/// Runs `f` on team `team`'s wiki for `user`, a member of it, with the team the check found: `f`
/// reads its id from that, not from the path. A team they may not use is told as one that doesn't
/// exist.
async fn as_member<T: Send + 'static>(
    db: &Db,
    user: UserId,
    team: i64,
    f: impl FnOnce(&mut Connection, i64) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    db.call(move |conn| match teams::usable(conn, user, team)? {
        Some(found) => f(conn, found.id).map(Some),
        None => Ok(None),
    })
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))
}

/// `as_member` for a read that decides nothing written after it, on a read connection.
async fn reading_as_member<T: Send + 'static>(
    db: &Db,
    user: UserId,
    team: i64,
    f: impl FnOnce(&Connection, i64) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    db.read(move |conn| match teams::usable(conn, user, team)? {
        Some(found) => f(conn, found.id).map(Some),
        None => Ok(None),
    })
    .await?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))
}

/// The team's pages about the words of `q`, best first, under `prefix` when one is given
/// (`find`). A query without words finds nothing.
async fn find_pages(
    State(Wiki { db, .. }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<FindQuery>,
) -> Result<Json<find::WikiFound>, ApiError> {
    let terms = find::terms(&query.q);
    let prefix = query.prefix.unwrap_or_default();
    let found = reading_as_member(&db, user, team, move |conn, team| {
        find::find(conn, team, &terms, &prefix)
    })
    .await?;
    Ok(Json(found))
}

/// The team's pages and the links between them (`links::graph`).
async fn page_graph(
    State(Wiki { db, .. }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
) -> Result<Json<links::WikiGraph>, ApiError> {
    Ok(Json(
        reading_as_member(&db, user, team, links::graph).await?,
    ))
}

/// The team's pages, under `prefix` when one is given.
async fn list_pages(
    State(Wiki { db, .. }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<PrefixQuery>,
) -> Result<Json<WikiPages>, ApiError> {
    let prefix = query.prefix.unwrap_or_default();
    let pages = as_member(&db, user, team, move |conn, team| list(conn, team, &prefix)).await?;
    let pages = pages
        .into_iter()
        .map(|(path, chars, revision, updated_at)| WikiPageInfo {
            path,
            chars,
            revision,
            updated_at,
        })
        .collect();
    Ok(Json(WikiPages { pages }))
}

async fn get_page(
    State(Wiki { db, .. }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<PathQuery>,
) -> Result<Json<WikiPage>, ApiError> {
    let path = query.path.clone();
    let page = reading_as_member(&db, user, team, move |conn, team| {
        read(conn, team, &path)?
            .map(|page| WikiPage::of(conn, team, page))
            .transpose()
    })
    .await?;
    Ok(Json(page.ok_or_else(|| no_page(&query.path))?))
}

/// Writes a page as `user` made it. 400 for a path or text it can't have, 409 when the page is
/// at another revision than the one the change was made from.
async fn put_page(
    State(Wiki { db, limits, timers }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<PathQuery>,
    Json(input): Json<WikiWrite>,
) -> Result<Json<WikiPage>, ApiError> {
    let path = query.path;
    let written = as_member(&db, user, team, move |conn, team| {
        // A new page's change was made from no revision: one that exists now is stale.
        let from = Some(input.revision.unwrap_or(0));
        let tx = conn.transaction()?;
        let written = write(
            &tx,
            limits,
            team,
            &path,
            Some(&input.text),
            Author::Person(user),
            from,
        )?;
        let written = match written {
            Ok(page) => Ok(WikiPage::of(&tx, team, page)?),
            Err(refused) => Err(refused),
        };
        tx.commit()?;
        Ok(written)
    })
    .await?;
    timers.notify_one();
    Ok(Json(written.map_err(refusal)?))
}

/// Deletes a page as of the revision named; its history stays. 404 for none, 409 as `put_page`.
/// With `purge`, the page goes with its history (`purge`), freeing what it held: the team's
/// managers' alone (403 for anyone else), and also for a page already deleted.
async fn delete_page(
    State(Wiki { db, limits, timers }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<PathQuery>,
) -> Result<StatusCode, ApiError> {
    let Some(from) = query.revision else {
        return Err(ApiError::bad_request(
            "revision is needed: the one the delete was made from",
        ));
    };
    let path = query.path.clone();
    if query.purge {
        let done = db
            .call(move |conn| {
                let Some(found) = teams::usable(conn, user, team)? else {
                    return Ok(Err(ApiError::new(StatusCode::NOT_FOUND, "no such team")));
                };
                if !found.manages {
                    return Ok(Err(ApiError::new(
                        StatusCode::FORBIDDEN,
                        "only the team's managers can delete a page with its history",
                    )));
                }
                let tx = conn.transaction()?;
                let purged = purge(&tx, found.id, &path, from)?;
                tx.commit()?;
                Ok(Ok(purged))
            })
            .await??;
        return match done {
            None => Err(no_page(&query.path)),
            Some(purged) => purged.map(|()| StatusCode::NO_CONTENT).map_err(refusal),
        };
    }
    let done = as_member(&db, user, team, move |conn, team| {
        let tx = conn.transaction()?;
        if read(&tx, team, &path)?.is_none() {
            return Ok(None);
        }
        let written = write(
            &tx,
            limits,
            team,
            &path,
            None,
            Author::Person(user),
            Some(from),
        )?;
        tx.commit()?;
        Ok(Some(written))
    })
    .await?;
    timers.notify_one();
    match done {
        None => Err(no_page(&query.path)),
        Some(written) => written.map(|_| StatusCode::NO_CONTENT).map_err(refusal),
    }
}

async fn page_revisions(
    State(Wiki { db, .. }): State<Wiki>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
    Query(query): Query<PathQuery>,
) -> Result<Json<WikiRevisions>, ApiError> {
    let path = query.path;
    let revisions = as_member(&db, user, team, move |conn, team| {
        revisions(conn, team, &path)
    })
    .await?;
    let revisions = revisions
        .into_iter()
        .map(|done| WikiRevision {
            revision: done.revision,
            text: done.text,
            by: done.by,
            agent: match done.author {
                Some(Author::Agent(session)) => Some(session),
                _ => None,
            },
            created_at: done.created_at,
        })
        .collect();
    Ok(Json(WikiRevisions { revisions }))
}

fn refusal(refused: Refused) -> ApiError {
    match refused {
        Refused::Invalid(why) => ApiError::bad_request(why),
        Refused::Stale { now } => ApiError::new(
            StatusCode::CONFLICT,
            format!("the page changed meanwhile, to revision {now}: load it again"),
        ),
    }
}

/// A wiki tool's call, checked when parsed (`tools::Tool::Wiki`).
#[derive(Debug, PartialEq)]
pub enum WikiCall {
    List {
        prefix: String,
    },
    Read {
        path: String,
        offset: usize,
        limit: usize,
    },
    Search {
        pattern: Pattern,
        prefix: String,
    },
    /// The pages about some words, best first (`find`).
    Find {
        terms: Vec<find::Term>,
        prefix: String,
    },
    Write {
        path: String,
        content: String,
    },
    Edit {
        path: String,
        old_text: String,
        new_text: String,
        replace_all: bool,
    },
    /// Deletes the page as it is now; its history keeps every revision.
    Delete {
        path: String,
    },
}

impl WikiCall {
    /// Whether it only reads, so it decides nothing written after it and runs on a read
    /// connection (`Db::read`).
    pub fn reads(&self) -> bool {
        matches!(
            self,
            WikiCall::List { .. }
                | WikiCall::Read { .. }
                | WikiCall::Search { .. }
                | WikiCall::Find { .. }
        )
    }

    /// Whether it changes a page that shapes every agent in the team: the index every chat is
    /// told, or the team's agent types and skills (`TYPES`, `SKILLS`); or one of the user's own
    /// notes, which shape every chat with their Director (`notes::is_the_users`). A model's change
    /// to one, a delete included, asks the user first (`chat::run_tool`); people edit them freely.
    pub fn guarded(&self) -> bool {
        match self {
            WikiCall::Write { path, .. }
            | WikiCall::Edit { path, .. }
            | WikiCall::Delete { path } => {
                path == INDEX
                    || path.starts_with(TYPES)
                    || path.starts_with(SKILLS)
                    || notes::is_the_users(path)
            }
            _ => false,
        }
    }
}

/// Runs `call` on team `team`'s wiki for agent `session`, in the caller's transaction, its
/// writes held to `limits`.
pub fn run(
    conn: &Connection,
    limits: Limits,
    team: i64,
    session: i64,
    call: &WikiCall,
) -> rusqlite::Result<Outcome> {
    let author = Author::Agent(session);
    Ok(match call {
        WikiCall::List { prefix } => {
            // Never empty without a prefix: the manual's pages are listed too.
            let pages = list(conn, team, prefix)?;
            if pages.is_empty() {
                return Ok(Outcome::ok(format!("No pages start with {prefix}.")));
            }
            let mut text: Vec<String> = pages
                .iter()
                .take(MAX_LISTED)
                .map(
                    |(path, chars, revision, updated)| match path.starts_with(MANUAL) {
                        true => {
                            format!("{path} ({chars} characters, Director's manual, read only)")
                        }
                        false => {
                            format!("{path} ({chars} characters, revision {revision}, {updated})")
                        }
                    },
                )
                .collect();
            if pages.len() > MAX_LISTED {
                text.push(format!(
                    "[{} more: give a prefix to see them]",
                    pages.len() - MAX_LISTED
                ));
            }
            Outcome::ok(text.join("\n"))
        }
        WikiCall::Read {
            path,
            offset,
            limit,
        } => match read(conn, team, path)? {
            None => Outcome::error(missing(path)),
            Some(page) => {
                let mut read = numbered(&page.text, path, *offset, *limit);
                if !read.is_error {
                    let from = links::linked_from(conn, team, path)?;
                    read.output.push_str(&links::linked_from_line(&from));
                }
                read
            }
        },
        WikiCall::Search { pattern, prefix } => {
            let mut shown = Vec::new();
            let mut found = 0;
            let mut search = |path: &str, text: &str| {
                let mut lines = Vec::new();
                for (n, line) in text.lines().enumerate() {
                    if pattern.regex().is_match(line.as_bytes()) {
                        found += 1;
                        if found <= MAX_MATCHES {
                            lines.push(format!("{}: {line}", n + 1));
                        }
                    }
                }
                if !lines.is_empty() {
                    shown.push((path.to_owned(), lines.join("\n")));
                }
            };
            // One query, its rows read one at a time, so only the matching lines are kept.
            let mut pages = conn.prepare_cached(
                "SELECT path, text FROM wiki_pages
                 WHERE team_id = ?1 AND text IS NOT NULL AND substr(path, 1, length(?2)) = ?2",
            )?;
            let mut rows = pages.query(params![team, prefix])?;
            while let Some(row) = rows.next()? {
                search(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?);
            }
            for (path, text) in MANUAL_PAGES
                .iter()
                .filter(|(path, _)| path.starts_with(prefix))
            {
                search(path, text);
            }
            // By path, as `list` sorts them.
            shown.sort();
            let shown: Vec<String> = shown
                .into_iter()
                .map(|(path, lines)| format!("{path}\n{lines}"))
                .collect();
            if found == 0 {
                Outcome::ok("No page matches.".to_owned())
            } else {
                let mut text = shown.join("\n\n");
                if found > MAX_MATCHES {
                    text.push_str(&format!(
                        "\n[{MAX_MATCHES} of {found} matches shown: narrow the pattern or the prefix]"
                    ));
                }
                Outcome::ok(text)
            }
        }
        WikiCall::Find { terms, prefix } => {
            Outcome::ok(find::text(&find::find(conn, team, terms, prefix)?))
        }
        WikiCall::Write { path, content } => {
            match write(conn, limits, team, path, Some(content), author, None)? {
                Ok(page) => Outcome::ok(format!(
                    "wrote {path}: revision {}{}",
                    page.revision,
                    links::missing_note(conn, team, path, content)?
                )),
                Err(refused) => Outcome::error(refused_text(refused)),
            }
        }
        WikiCall::Edit {
            path,
            old_text,
            new_text,
            replace_all,
        } => {
            let Some(page) = read(conn, team, path)? else {
                return Ok(Outcome::error(missing(path)));
            };
            let replaced = file_tools::replace_text(
                &page.text,
                (old_text, new_text, *replace_all),
                ("page", path),
            );
            match replaced {
                Err(why) => Outcome::error(why),
                Ok((text, done)) => {
                    match write(
                        conn,
                        limits,
                        team,
                        path,
                        Some(&text),
                        author,
                        Some(page.revision),
                    )? {
                        Ok(page) => Outcome::ok(format!(
                            "edited {path}: {done}; revision {}{}",
                            page.revision,
                            links::missing_note(conn, team, path, &text)?
                        )),
                        Err(refused) => Outcome::error(refused_text(refused)),
                    }
                }
            }
        }
        // Read first: the result names the revision the history keeps, and a missing page gets
        // the same text as a read; a manual page gets a write's refusal.
        WikiCall::Delete { path } => {
            let Some(page) = read(conn, team, path)? else {
                return Ok(Outcome::error(missing(path)));
            };
            match write(conn, limits, team, path, None, author, Some(page.revision))? {
                Ok(_) => Outcome::ok(format!(
                    "deleted {path}; its history keeps revision {}",
                    page.revision
                )),
                Err(refused) => Outcome::error(refused_text(refused)),
            }
        }
    })
}

fn missing(path: &str) -> String {
    format!("there is no page {path}; wiki_list shows the team's pages")
}

fn refused_text(refused: Refused) -> String {
    match refused {
        Refused::Invalid(why) => why,
        Refused::Stale { now } => {
            format!("the page changed meanwhile, to revision {now}: read it again")
        }
    }
}

/// `text`'s lines `offset` on, numbered as `files_read` numbers a file's, at most `limit`, then
/// where to read on.
fn numbered(text: &str, path: &str, offset: usize, limit: usize) -> Outcome {
    let lines: Vec<&str> = text.lines().collect();
    if text.is_empty() {
        return Outcome::ok(format!("{path} is empty"));
    }
    if offset > lines.len() {
        return Outcome::error(format!(
            "offset {offset} is past the end: the page has {} lines",
            lines.len()
        ));
    }
    let end = (offset - 1 + limit).min(lines.len());
    let mut out: String = lines[offset - 1..end]
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{:>6}\t{line}\n", offset + i))
        .collect();
    if end < lines.len() {
        out.push_str(&format!(
            "[lines {offset} to {end} shown; the page goes on: read again with offset {}]\n",
            end + 1
        ));
    }
    Outcome::ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::{insert_user, owner};

    /// Ann, her team, and her chat 7, an agent's for the revisions it makes.
    fn page(conn: &Connection) -> rusqlite::Result<(i64, UserId)> {
        let ann = insert_user(conn, "ann@example.com");
        let team = owner(conn, ann).team.id;
        conn.execute(
            "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
             VALUES (7, ?1, ?2, 'a', 'm')",
            params![ann.0, team],
        )?;
        Ok((team, ann))
    }

    async fn send(
        app: &Router,
        method: axum::http::Method,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        use axum::body::Body;
        use axum::http::{Request, header};
        use http_body_util::BodyExt;
        use tower::ServiceExt;
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:7777");
        let body = match body {
            Some(json) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn the_api_reads_and_writes_a_teams_pages_for_its_members_only() {
        use axum::http::Method;
        use serde_json::{Value, json};
        let db = Db::open_in_memory().unwrap();
        let (team, ann, bob) = db
            .call(|conn| {
                let (team, ann) = page(conn)?;
                Ok((team, ann, insert_user(conn, "bob@example.com")))
            })
            .await
            .unwrap();
        let timers = Arc::new(Notify::new());
        let as_ann = routes().layer(Extension(ann)).with_state(Wiki {
            db: db.clone(),
            limits: Limits::DEFAULT,
            timers: Arc::clone(&timers),
        });
        let as_bob = routes().layer(Extension(bob)).with_state(Wiki {
            db: db.clone(),
            limits: Limits::DEFAULT,
            timers: Default::default(),
        });
        let uri = format!("/teams/{team}/wiki/page?path=how/build");

        let new = json!({ "text": "One.", "revision": null });
        let (status, body) = send(&as_ann, Method::PUT, &uri, Some(new)).await;
        assert_eq!((status, &body["revision"]), (StatusCode::OK, &json!(1)));
        // A chat may wait on the page: the timers' task is told to look.
        let told = tokio::time::timeout(std::time::Duration::from_secs(1), timers.notified());
        told.await.expect("a person's write nudges the timers");
        // An agent changes it while Ann's editor still holds revision 1: hers is refused.
        db.call(move |conn| {
            write(
                conn,
                Limits::DEFAULT,
                team,
                "how/build",
                Some("Two."),
                Author::Agent(7),
                None,
            )
            .map(|_| ())
        })
        .await
        .unwrap();
        let stale = json!({ "text": "Mine.", "revision": 1 });
        assert_eq!(
            send(&as_ann, Method::PUT, &uri, Some(stale)).await.0,
            StatusCode::CONFLICT
        );
        let (status, body) = send(&as_ann, Method::GET, &uri, None).await;
        assert_eq!(
            (status, &body["text"], &body["revision"]),
            (StatusCode::OK, &json!("Two."), &json!(2))
        );
        // The history names the agent's chat and the person.
        let history = format!("/teams/{team}/wiki/revisions?path=how/build");
        let (_, history) = send(&as_ann, Method::GET, &history, None).await;
        let made: Vec<(&Value, &Value)> = history["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (&r["by"], &r["agent"]))
            .collect();
        assert_eq!(made[0], (&json!("a"), &json!(7)));
        assert!(made[1].0.is_string() && made[1].1.is_null(), "{made:?}");
        let (_, listed) = send(&as_ann, Method::GET, &format!("/teams/{team}/wiki"), None).await;
        let paths: Vec<&str> = listed["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|page| page["path"].as_str().unwrap())
            .filter(|path| !path.starts_with(MANUAL))
            .collect();
        assert_eq!(paths, ["how/build"]);
        // A delete names the revision too.
        let deleted = |revision| format!("{uri}&revision={revision}");
        assert_eq!(
            send(&as_ann, Method::DELETE, &deleted(1), None).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            send(&as_ann, Method::DELETE, &deleted(2), None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            send(&as_ann, Method::GET, &uri, None).await.0,
            StatusCode::NOT_FOUND
        );
        // A person changes a page every agent is told without asking anyone: only a model's
        // change waits (`WikiCall::guarded`).
        let library = format!("/teams/{team}/wiki/page?path=agents/reviewer");
        let new = json!({ "text": "Review.", "revision": null });
        assert_eq!(
            send(&as_ann, Method::PUT, &library, Some(new)).await.0,
            StatusCode::OK
        );
        // Bob isn't in Ann's team: to him it doesn't exist.
        let write = json!({ "text": "x", "revision": null });
        for (method, path, body) in [
            (Method::GET, format!("/teams/{team}/wiki"), None),
            (Method::GET, uri.clone(), None),
            (Method::PUT, uri.clone(), Some(write)),
        ] {
            assert_eq!(
                send(&as_bob, method, &path, body).await.0,
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn the_api_finds_a_teams_pages_for_its_members_only() {
        use axum::http::Method;
        let db = Db::open_in_memory().unwrap();
        let (team, ann, bob) = db
            .call(|conn| {
                let (team, ann) = page(conn)?;
                write(
                    conn,
                    Limits::DEFAULT,
                    team,
                    "how/release",
                    Some("Deploying a release."),
                    Author::Person(ann),
                    None,
                )?
                .unwrap();
                Ok((team, ann, insert_user(conn, "bob@example.com")))
            })
            .await
            .unwrap();
        let app = |user: UserId| {
            routes().layer(Extension(user)).with_state(Wiki {
                db: db.clone(),
                limits: Limits::DEFAULT,
                timers: Default::default(),
            })
        };
        let uri = format!("/teams/{team}/wiki/find?q=deploy%20relase&prefix=how/");
        let (status, body) = send(&app(ann), Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["hits"][0]["path"], "how/release");
        assert_eq!(body["close_to"], serde_json::json!(["relase"]));
        let marked: Vec<&str> = body["hits"][0]["snippet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["marked"] == true)
            .map(|part| part["text"].as_str().unwrap())
            .collect();
        assert_eq!(marked, ["Deploying", "release"]);
        let (status, _) = send(&app(bob), Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = send(
            &app(ann),
            Method::GET,
            &format!("/teams/{team}/wiki/find?q=%20-%20"),
            None,
        )
        .await;
        assert_eq!(
            (status, &body["hits"]),
            (StatusCode::OK, &serde_json::json!([]))
        );
    }

    #[tokio::test]
    async fn the_api_shows_a_pages_links() {
        use axum::http::Method;
        use serde_json::json;
        let db = Db::open_in_memory().unwrap();
        let (team, ann) = db.call(|conn| page(conn)).await.unwrap();
        let app = routes().layer(Extension(ann)).with_state(Wiki {
            db: db.clone(),
            limits: Limits::DEFAULT,
            timers: Default::default(),
        });
        let uri = |path: &str| format!("/teams/{team}/wiki/page?path={path}");
        let index = json!({ "text": "[[how/release]] and [[ops/rollback]]", "revision": null });
        let (status, body) = send(&app, Method::PUT, &uri("index"), Some(index)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["missing"], json!(["how/release", "ops/rollback"]));
        let release = json!({ "text": "Run it.", "revision": null });
        send(&app, Method::PUT, &uri("how/release"), Some(release)).await;
        let (_, body) = send(&app, Method::GET, &uri("how/release"), None).await;
        assert_eq!(
            (&body["linked_from"], &body["missing"]),
            (&json!(["index"]), &json!([]))
        );
        let (_, body) = send(&app, Method::GET, &uri("index"), None).await;
        assert_eq!(body["missing"], json!(["ops/rollback"]));
        let graph = format!("/teams/{team}/wiki/graph");
        let (status, body) = send(&app, Method::GET, &graph, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["links"]
                .as_array()
                .unwrap()
                .contains(&json!({ "from": "index", "to": "ops/rollback" }))
        );
        let bob = db
            .call(|conn| Ok(insert_user(conn, "bob@example.com")))
            .await
            .unwrap();
        let as_bob = routes().layer(Extension(bob)).with_state(Wiki {
            db: db.clone(),
            limits: Limits::DEFAULT,
            timers: Default::default(),
        });
        assert_eq!(
            send(&as_bob, Method::GET, &graph, None).await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// The paths of team `team`'s pages the search index has for `word`, after FTS5's integrity
    /// check, which compares the index with every live page.
    fn indexed(conn: &Connection, team: i64, word: &str) -> Vec<String> {
        conn.execute(
            "INSERT INTO wiki_fts (wiki_fts, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .unwrap();
        conn.prepare(
            "SELECT p.path FROM wiki_fts JOIN wiki_pages p ON p.id = wiki_fts.rowid
             WHERE wiki_fts MATCH ?1 ORDER BY p.path",
        )
        .unwrap()
        .query_map([format!("team : \"t{team}\" AND \"{word}\"")], |row| {
            row.get(0)
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// Migration 70's index follows a page as it is written, changed, deleted and purged, and as
    /// its team is deleted; an update of its history's size leaves it be.
    #[test]
    fn the_search_index_follows_every_change_to_a_page() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let (team, _) = page(conn)?;
            let at = |path: &str, text: Option<&str>| {
                write(
                    conn,
                    Limits::DEFAULT,
                    team,
                    path,
                    text,
                    Author::Agent(7),
                    None,
                )
                .unwrap()
                .unwrap()
            };
            at("how/release", Some("Deploying a release."));
            at("how/build", Some("Build first."));
            assert_eq!(indexed(conn, team, "deploy"), ["how/release"]);
            at("how/build", Some("Build, then deploy."));
            assert_eq!(indexed(conn, team, "deploy"), ["how/build", "how/release"]);
            assert_eq!(indexed(conn, team, "first"), Vec::<String>::new());
            at("how/build", None);
            assert_eq!(indexed(conn, team, "deploy"), ["how/release"]);
            assert_eq!(purge(conn, team, "how/build", 3)?, Some(Ok(())));
            assert_eq!(indexed(conn, team, "deploy"), ["how/release"]);

            let other: i64 = conn.query_row(
                "INSERT INTO teams (org_id, name) SELECT org_id, 'other' FROM teams WHERE id = ?1
                 RETURNING id",
                [team],
                |row| row.get(0),
            )?;
            write(
                conn,
                Limits::DEFAULT,
                other,
                "ops",
                Some("Deploy on Fridays."),
                Author::Agent(7),
                None,
            )?
            .unwrap();
            assert_eq!(indexed(conn, other, "deploy"), ["ops"]);
            assert_eq!(indexed(conn, team, "friday"), Vec::<String>::new());
            conn.execute("DELETE FROM teams WHERE id = ?1", [other])?;
            assert_eq!(indexed(conn, other, "deploy"), Vec::<String>::new());
            assert_eq!(indexed(conn, team, "deploy"), ["how/release"]);
            Ok(())
        })
        .unwrap();
    }

    /// A model's change to a page that shapes every agent, or to the user's own notes, waits for
    /// the user; reading never does.
    #[test]
    fn a_models_change_to_a_page_every_agent_is_told_is_guarded() {
        let write = |path: &str| WikiCall::Write {
            path: path.to_owned(),
            content: String::new(),
        };
        let edit = |path: &str| WikiCall::Edit {
            path: path.to_owned(),
            old_text: "a".into(),
            new_text: "b".into(),
            replace_all: false,
        };
        let delete = |path: &str| WikiCall::Delete {
            path: path.to_owned(),
        };
        let changes = |path: &str| [write(path), edit(path), delete(path)];
        for path in [
            "index",
            "agents/reviewer",
            "skills/release",
            "notes/agents",
            "notes/soul",
        ] {
            assert!(changes(path).iter().all(WikiCall::guarded), "{path}");
        }
        for path in [
            "how/build",
            "notes/memory",
            "notes/build",
            "index/more",
            "papercuts/x",
        ] {
            assert!(!changes(path).iter().any(WikiCall::guarded), "{path}");
        }
        let read = WikiCall::Read {
            path: "index".into(),
            offset: 1,
            limit: 10,
        };
        assert!(!read.guarded());
    }

    #[tokio::test]
    async fn a_page_keeps_every_revision_and_who_made_it() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (team, ann) = page(conn)?;
            let first = write(
                conn,
                Limits::DEFAULT,
                team,
                "notes/build",
                Some("one"),
                Author::Person(ann),
                None,
            )?;
            assert_eq!(first.as_ref().map(|p| p.revision), Ok(1));
            write(
                conn,
                Limits::DEFAULT,
                team,
                "notes/build",
                Some("two"),
                Author::Agent(7),
                None,
            )?
            .unwrap();
            // A person's editor names the revision it edited: an older one is refused.
            assert_eq!(
                write(
                    conn,
                    Limits::DEFAULT,
                    team,
                    "notes/build",
                    Some("x"),
                    Author::Person(ann),
                    Some(1)
                )?,
                Err(Refused::Stale { now: 2 })
            );
            write(
                conn,
                Limits::DEFAULT,
                team,
                "notes/build",
                None,
                Author::Person(ann),
                Some(2),
            )?
            .unwrap();
            assert_eq!(read(conn, team, "notes/build")?, None, "deleted");
            let history: Vec<(i64, Option<String>, Option<Author>)> =
                revisions(conn, team, "notes/build")?
                    .into_iter()
                    .map(|r| (r.revision, r.text, r.author))
                    .collect();
            assert_eq!(
                history,
                [
                    (3, None, Some(Author::Person(ann))),
                    (2, Some("two".into()), Some(Author::Agent(7))),
                    (1, Some("one".into()), Some(Author::Person(ann))),
                ]
            );
            // Written again after a delete, it goes on from its last revision.
            let again = write(
                conn,
                Limits::DEFAULT,
                team,
                "notes/build",
                Some("back"),
                Author::Agent(7),
                None,
            )?;
            assert_eq!(again.map(|p| p.revision), Ok(4));
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_limits_hold_and_only_the_newest_revisions_stay() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (team, ann) = page(conn)?;
            let by = Author::Person(ann);
            for bad in [
                "",
                "Index",
                "a//b",
                "../x",
                "a/./b",
                "/a",
                "a b",
                &"a".repeat(201),
            ] {
                let refused = write(conn, Limits::DEFAULT, team, bad, Some("x"), by, None)?;
                assert!(matches!(refused, Err(Refused::Invalid(_))), "{bad:?}");
            }
            assert!(
                write(
                    conn,
                    Limits::DEFAULT,
                    team,
                    "ok/a-b_c.d/9",
                    Some("x"),
                    by,
                    None
                )?
                .is_ok()
            );
            let long = "é".repeat(MAX_PAGE_CHARS + 1);
            assert!(matches!(
                write(conn, Limits::DEFAULT, team, "big", Some(&long), by, None)?,
                Err(Refused::Invalid(_))
            ));
            for _ in 0..MAX_REVISIONS + 5 {
                write(conn, Limits::DEFAULT, team, "busy", Some("x"), by, None)?.unwrap();
            }
            let kept = revisions(conn, team, "busy")?;
            assert_eq!(kept.len() as i64, MAX_REVISIONS);
            assert_eq!(kept.last().unwrap().revision, 6, "the oldest went");
            // The page count: deleted pages don't count, and a full wiki takes no new page.
            conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2)
                 INSERT INTO wiki_pages (team_id, path, text, revision)
                 SELECT ?1, 'p' || i, 'x', 1 FROM n",
                params![team, MAX_PAGES - 2],
            )?;
            assert!(matches!(
                write(conn, Limits::DEFAULT, team, "one-more", Some("x"), by, None)?,
                Err(Refused::Invalid(_))
            ));
            assert!(
                write(conn, Limits::DEFAULT, team, "busy", Some("still"), by, None)?.is_ok(),
                "an edit isn't a new page"
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_tools_list_read_search_write_and_edit_as_the_file_tools_do() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (team, _) = page(conn)?;
            let call = |call: WikiCall| {
                run(conn, Limits::DEFAULT, team, 7, &call).map(|o| (o.output, o.is_error))
            };
            let written = call(WikiCall::Write {
                path: "how/build".into(),
                content: "Build with pnpm check.\r\nIt takes 2 minutes.\r\n".into(),
            })?;
            assert_eq!(written, ("wrote how/build: revision 1".into(), false));
            // The edit matches as files_edit does: CRLF text, an LF old_text.
            let edited = call(WikiCall::Edit {
                path: "how/build".into(),
                old_text: "2 minutes.\n".into(),
                new_text: "3 minutes.\n".into(),
                replace_all: false,
            })?;
            assert_eq!(
                edited,
                (
                    "edited how/build: replaced 1 occurrence, at line 2; revision 2".into(),
                    false
                )
            );
            let missing = call(WikiCall::Edit {
                path: "how/build".into(),
                old_text: "nope".into(),
                new_text: "x".into(),
                replace_all: false,
            })?;
            assert!(
                missing.1 && missing.0.contains("read the page again"),
                "{missing:?}"
            );
            assert_eq!(
                call(WikiCall::Read {
                    path: "how/build".into(),
                    offset: 2,
                    limit: 1
                })?,
                ("     2\tIt takes 3 minutes.\n".into(), false)
            );
            let first = call(WikiCall::Read {
                path: "how/build".into(),
                offset: 1,
                limit: 1,
            })?
            .0;
            assert!(first.ends_with("read again with offset 2]\n"), "{first}");
            let found = call(WikiCall::Search {
                pattern: Pattern::parse("(?i)PNPM").unwrap(),
                prefix: "how/".into(),
            })?;
            assert_eq!(
                found,
                ("how/build\n1: Build with pnpm check.".into(), false)
            );
            let listed = call(WikiCall::List {
                prefix: String::new(),
            })?
            .0;
            // The manual's pages are listed too (`MANUAL`).
            assert!(
                listed.lines().any(|line| line.starts_with("how/build (")
                    && line.contains(" characters, revision 2, ")),
                "{listed}"
            );
            let none = call(WikiCall::Read {
                path: "nope".into(),
                offset: 1,
                limit: 10,
            })?;
            assert!(
                none.1 && none.0.starts_with("there is no page nope"),
                "{none:?}"
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    /// An agent deletes a page as a person does: it's gone from reads and the list, and its
    /// history keeps every revision, the delete last.
    #[tokio::test]
    async fn the_delete_tool_removes_a_page_and_its_history_stays() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(|conn| {
            let (team, ann) = page(conn)?;
            write(
                conn,
                Limits::DEFAULT,
                team,
                "papercuts/x",
                Some("Slow."),
                Author::Person(ann),
                None,
            )?
            .unwrap();
            let call = |call: WikiCall| {
                run(conn, Limits::DEFAULT, team, 7, &call).map(|o| (o.output, o.is_error))
            };
            let delete = |path: &str| WikiCall::Delete {
                path: path.to_owned(),
            };
            assert_eq!(
                call(delete("papercuts/x"))?,
                (
                    "deleted papercuts/x; its history keeps revision 1".into(),
                    false
                )
            );
            assert_eq!(read(conn, team, "papercuts/x")?, None);
            assert!(list(conn, team, "papercuts/")?.is_empty());
            let history: Vec<(i64, Option<String>, Option<Author>)> =
                revisions(conn, team, "papercuts/x")?
                    .into_iter()
                    .map(|r| (r.revision, r.text, r.author))
                    .collect();
            assert_eq!(
                history,
                [
                    (2, None, Some(Author::Agent(7))),
                    (1, Some("Slow.".into()), Some(Author::Person(ann))),
                ]
            );
            let again = call(delete("papercuts/x"))?;
            assert_eq!(again, (missing("papercuts/x"), true));
            let manual = call(delete("director/tools"))?;
            assert!(
                manual.1 && manual.0.contains("Director's own manual"),
                "{manual:?}"
            );
            assert!(read(conn, team, "director/tools")?.is_some());
            Ok(())
        })
        .await
        .unwrap();
    }

    /// Every team's wiki has the manual: its pages list, read and search as the team's do, and
    /// neither an agent nor a person can change them.
    #[tokio::test]
    async fn the_manual_reads_as_the_teams_pages_and_cant_be_written() {
        use axum::http::Method;
        use serde_json::json;
        let db = crate::db::Db::open_in_memory().unwrap();
        let (team, ann) = db.call(|conn| page(conn)).await.unwrap();
        db.call(move |conn| {
            let call = |call: WikiCall| {
                run(conn, Limits::DEFAULT, team, 7, &call).map(|o| (o.output, o.is_error))
            };
            let listed = call(WikiCall::List {
                prefix: MANUAL.into(),
            })?;
            let paths: Vec<&str> = listed
                .0
                .lines()
                .map(|line| line.split(' ').next().unwrap())
                .collect();
            let built_in: Vec<&str> = MANUAL_PAGES.iter().map(|(path, _)| *path).collect();
            assert_eq!(paths, built_in);
            assert!(
                listed
                    .0
                    .lines()
                    .all(|line| line.ends_with(" characters, Director's manual, read only)")),
                "{listed:?}"
            );
            let read = call(WikiCall::Read {
                path: "director/tools".into(),
                offset: 1,
                limit: 1,
            })?;
            assert!(read.0.starts_with("     1\t# Tools\n"), "{read:?}");
            let found = call(WikiCall::Search {
                pattern: Pattern::parse("shell_run runs a command").unwrap(),
                prefix: String::new(),
            })?;
            assert!(found.0.starts_with("director/tools\n"), "{found:?}");
            for change in [
                WikiCall::Write {
                    path: "director/tools".into(),
                    content: "Mine.".into(),
                },
                WikiCall::Write {
                    path: "director/new".into(),
                    content: "Mine.".into(),
                },
                WikiCall::Edit {
                    path: "director/tools".into(),
                    old_text: "# Tools".into(),
                    new_text: "# Mine".into(),
                    replace_all: false,
                },
            ] {
                let refused = call(change)?;
                assert!(
                    refused.1 && refused.0.contains("Director's own manual"),
                    "{refused:?}"
                );
            }
            assert!(read_page(conn, team, "director/tools")?.contains("# Tools"));
            Ok(())
        })
        .await
        .unwrap();

        let as_ann = routes().layer(Extension(ann)).with_state(Wiki {
            db: db.clone(),
            limits: Limits::DEFAULT,
            timers: Default::default(),
        });
        let uri = format!("/teams/{team}/wiki/page?path=director/tools");
        let (status, body) = send(&as_ann, Method::GET, &uri, None).await;
        assert_eq!((status, &body["read_only"]), (StatusCode::OK, &json!(true)));
        let change = json!({ "text": "Mine.", "revision": 1 });
        let (status, body) = send(&as_ann, Method::PUT, &uri, Some(change)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let deleted = format!("{uri}&revision=1");
        assert_eq!(
            send(&as_ann, Method::DELETE, &deleted, None).await.0,
            StatusCode::BAD_REQUEST
        );
        let own = format!("/teams/{team}/wiki/page?path=how/x");
        let (_, own) = send(
            &as_ann,
            Method::PUT,
            &own,
            Some(json!({ "text": "x", "revision": null })),
        )
        .await;
        assert_eq!(own["read_only"], json!(false));
    }

    /// The text of team `team`'s page `path`.
    fn read_page(conn: &Connection, team: i64, path: &str) -> rusqlite::Result<String> {
        Ok(read(conn, team, path)?.expect("the page").text)
    }

    /// The web app shows a single newline as a line break, so a page wrapped at a column shows
    /// ragged lines in a narrow window: each paragraph and list item of the manual is one line.
    /// A line continues the one above it unless one of them is blank, it starts a block (a
    /// heading, list item, table row, quote or fence), or the one above is a heading, table row
    /// or fence. Fenced examples keep their lines.
    #[test]
    fn the_manual_keeps_each_paragraph_on_one_line() {
        let starts_block = |line: &str| {
            let line = line.trim_start();
            let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let heading = line.starts_with('#') && line.trim_start_matches('#').starts_with(' ');
            let numbered = digits > 0 && [". ", ") "].iter().any(|p| line[digits..].starts_with(p));
            heading
                || numbered
                || ["- ", "* ", "+ ", "|", ">", "```"]
                    .iter()
                    .any(|p| line.starts_with(p))
        };
        let ends_block = |line: &str| {
            let line = line.trim_start();
            line.starts_with('#') || line.starts_with('|') || line.starts_with("```")
        };
        for (path, text) in MANUAL_PAGES {
            let mut fenced = false;
            let mut above = "";
            for (at, line) in text.lines().enumerate() {
                let fence = line.trim_start().starts_with("```");
                fenced ^= fence;
                let continues = !fenced
                    && !fence
                    && !line.trim().is_empty()
                    && !above.trim().is_empty()
                    && !starts_block(line)
                    && !ends_block(above);
                assert!(
                    !continues,
                    "{path} line {}: join it to the line above",
                    at + 1
                );
                above = line;
            }
        }
    }

    /// Agents read the manual as the binary holds it, so a checkout with CRLF line ends would
    /// put carriage returns in every page. `.gitattributes` checks the pages out with LF; a
    /// checkout made before that keeps CRLF until they're checked out again.
    #[test]
    fn the_manual_has_lf_line_ends() {
        for (path, text) in MANUAL_PAGES {
            assert!(
                !text.contains('\r'),
                "{path} has CR in it: delete docs/manual/*.md and check them out again \
                 (git checkout -- docs/manual)"
            );
        }
    }

    /// A hire's tools are never wider than its hirer's (`agent_types::narrowed`), and Director
    /// answers a Claude Code worker's own file changes by `files_write` too. So a papercut-fixer
    /// whose type leaves out the file-writing tools leaves no worker under it able to make the
    /// fix, on a model or on Claude Code, as the first paid run found.
    #[test]
    fn the_papercut_fixers_workers_can_write_files() {
        use crate::agent_types;
        use crate::tools::{Policy, ToolSettings};

        let text = manual_page("director/self-fix").expect("the page").text;
        let body = text
            .split("```agent-type\n")
            .nth(1)
            .and_then(|rest| rest.split("\n```").next())
            .expect("the page holds the type");
        let (fixer, _) = agent_types::parse(body, "director/self-fix").unwrap();
        let fixers = agent_types::narrowed(&ToolSettings::default(), fixer.tools.as_deref(), &[]);
        // The built-in worker type names no tools: it gets its hirer's.
        let workers = agent_types::narrowed(&fixers, None, &[]);
        assert!(!workers.is_hidden("files"));
        for tool in ["files_write", "files_edit"] {
            assert_ne!(workers.policy(tool), Policy::Deny, "{tool}");
        }
    }

    /// The manual can't drift from the code: each example in it parses with the parser Director
    /// reads its kind with, each snake_case word in it is a tool, a tool's old name or a word of a
    /// tool's parameters, its tools page names every tool, it names each built-in type, and the
    /// limits it states are the constants'.
    #[test]
    fn the_manual_holds_to_the_code() {
        use director_machine::context as machine;

        use crate::tools::{self, Tool};
        use crate::{agent_types, agents, chat, compaction, context, director};

        // The words a snake_case word in the manual may be besides a tool's name, so a tool that
        // is gone fails below whatever its toolset was: each tool's parameter names and the
        // values its lists hold (an enum's).
        fn words_of(value: &serde_json::Value, words: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(fields) => {
                    for (name, value) in fields {
                        words.push(name.clone());
                        words_of(value, words);
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        match item {
                            serde_json::Value::String(text) => words.push(text.clone()),
                            other => words_of(other, words),
                        }
                    }
                }
                _ => {}
            }
        }
        let mut parameter_words = Vec::new();
        for spec in tools::specs() {
            words_of(&spec.parameters, &mut parameter_words);
        }

        for (path, text) in MANUAL_PAGES {
            // Every fenced block is an example, its info string naming what reads it.
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                let Some(kind) = line.strip_prefix("```") else {
                    continue;
                };
                let body = lines
                    .by_ref()
                    .take_while(|line| *line != "```")
                    .collect::<Vec<_>>()
                    .join("\n");
                let parsed = match kind {
                    "agent-type" => agent_types::parse(&body, path).and_then(|(_, notes)| {
                        notes.is_empty().then_some(()).ok_or(notes.join("; "))
                    }),
                    "skill" => machine::frontmatter_name_and_description(&body).map(|_| ()),
                    tool if tools::toolset_of(tool).is_some() => {
                        Tool::parse(tool, &body).map(|_| ())
                    }
                    other => Err(format!("nothing here checks an example of {other:?}")),
                };
                assert_eq!(parsed, Ok(()), "{path}:\n{body}");
            }
            for word in text.split(|c: char| !(c.is_ascii_lowercase() || c == '_')) {
                let word = word.trim_matches('_');
                if word.contains('_') {
                    assert!(
                        tools::toolset_of(word).is_some()
                            || tools::canonical(word) != word
                            || parameter_words.iter().any(|known| known == word),
                        "{path} names {word}, which isn't a tool, a tool's old name or a word of \
                         a tool's parameters"
                    );
                }
            }
        }
        let page = |path: &str| {
            let text = manual_page(path).expect("a page of the manual").text;
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let listed = page("director/tools");
        for spec in tools::specs() {
            assert!(listed.contains(&spec.name), "director/tools: {}", spec.name);
        }
        let kinds = page("director/agent-types");
        for kind in agent_types::built_ins() {
            assert!(
                kinds.contains(&kind.name),
                "director/agent-types: {}",
                kind.name
            );
        }

        let thousands = |n: usize| {
            let digits = n.to_string();
            let mut out = String::new();
            for (i, digit) in digits.chars().enumerate() {
                if i > 0 && (digits.len() - i).is_multiple_of(3) {
                    out.push(',');
                }
                out.push(digit);
            }
            out
        };
        let usize_of = |n: u32| usize::try_from(n).unwrap();
        let depth = format!("at most {} levels below the Director", agents::MAX_DEPTH);
        let unattended = format!(
            "at most {} turns by default",
            director::DEFAULT_UNATTENDED_TURNS
        );
        let description = format!(
            "the first {} characters are kept",
            thousands(machine::MAX_DESCRIPTION_CHARS)
        );
        let library = format!("the first {MAX_LIBRARY} by path");
        let limits = compaction::ContextLimits::DEFAULT;
        // The limits page says a report is as long as a user message.
        assert_eq!(agents::MAX_REPORT_CHARS, chat::MAX_USER_CHARS);
        for (path, says) in [
            ("director/roles-and-hiring", depth.clone()),
            ("director/roles-and-hiring", unattended.clone()),
            ("director/limits", depth),
            ("director/limits", unattended),
            (
                "director/limits",
                format!(
                    "1 minute to {} hours ahead, with a note of at most {} characters",
                    crate::timers::MAX_MINUTES / 60,
                    thousands(crate::timers::MAX_NOTE_CHARS)
                ),
            ),
            (
                "director/limits",
                format!(
                    "Each runs up to {} hours ({} minutes by default)",
                    director_machine::jobs::MAX_TIMEOUT_MINUTES / 60,
                    director_machine::jobs::DEFAULT_TIMEOUT_MINUTES
                ),
            ),
            (
                "director/limits",
                format!(
                    "A user message is at most {} characters, and so is a report",
                    thousands(chat::MAX_USER_CHARS)
                ),
            ),
            (
                "director/limits",
                format!(
                    "at most {} characters each and {} in all",
                    thousands(machine::MAX_FILE_CHARS),
                    thousands(machine::MAX_TOTAL_CHARS)
                ),
            ),
            (
                "director/agent-types",
                format!(
                    "digits and -, at most {} characters",
                    agent_types::MAX_NAME_CHARS
                ),
            ),
            ("director/agent-types", description.clone()),
            (
                "director/agent-types",
                format!(
                    "The body, at most {} characters",
                    thousands(agent_types::MAX_PROMPT_CHARS)
                ),
            ),
            (
                "director/agent-types",
                format!(
                    "at most {} files of {} KB each",
                    machine::MAX_TYPES,
                    machine::MAX_TYPE_BYTES / 1024
                ),
            ),
            ("director/agent-types", library.clone()),
            ("director/skills", description),
            ("director/skills", library),
            (
                "director/tools",
                format!(
                    "each at most {} characters",
                    thousands(notes::MAX_NOTE_CHARS)
                ),
            ),
            (
                "director/tools",
                format!(
                    "at most {} tasks, each a title (at most {} characters)",
                    crate::tasks::MAX_TASKS,
                    crate::tasks::MAX_TITLE_CHARS
                ),
            ),
            (
                "director/tools",
                format!(
                    "an optional note (at most {} characters)",
                    crate::tasks::MAX_NOTE_CHARS
                ),
            ),
            (
                "director/wiki",
                format!("at most {MAX_PATH_CHARS} characters, such as"),
            ),
            (
                "director/wiki",
                format!("A page is at most {} characters", thousands(MAX_PAGE_CHARS)),
            ),
            (
                "director/wiki",
                format!(
                    "keeps at most {} pages",
                    thousands(usize::try_from(MAX_PAGES).unwrap())
                ),
            ),
            (
                "director/wiki",
                format!("its newest {MAX_REVISIONS} revisions"),
            ),
            (
                "director/wiki",
                format!(
                    "at most {} characters of it",
                    thousands(context::MAX_INDEX_CHARS)
                ),
            ),
            (
                "director/compaction-and-recall",
                format!(
                    "within {} tokens of the window",
                    thousands(usize_of(compaction::MIN_RESERVE_TOKENS))
                ),
            ),
            (
                "director/compaction-and-recall",
                format!(
                    "all but the newest {} tokens",
                    thousands(usize_of(compaction::KEEP_RECENT_TOKENS))
                ),
            ),
            (
                "director/compaction-and-recall",
                format!("past {}% of the model's window", limits.compact_percent),
            ),
            (
                "director/compaction-and-recall",
                format!(
                    "at {} tokens or {}% of the window, whichever comes first, then every {}%",
                    thousands(usize_of(limits.warn_tokens)),
                    limits.warn_percent,
                    limits.warn_every_percent
                ),
            ),
        ] {
            assert!(page(path).contains(&says), "{path} doesn't say {says:?}");
        }
    }

    /// What a write is refused with at a 1 MB wiki limit, whose org holds `held`.
    fn wiki_full(held: &str) -> String {
        format!(
            "This organization's wiki holds {held}; this server's limit for an organization is \
             1.0 MB. Delete pages with their history in the Wiki page, or deleted pages' history \
             in Settings → Usage, to make room."
        )
    }

    #[tokio::test]
    async fn an_orgs_teams_share_its_wiki_limit_and_a_manager_purges_a_page_to_make_room() {
        use axum::http::Method;
        use serde_json::json;
        let limits = Limits {
            wiki: 1_000_000,
            ..Limits::DEFAULT
        };
        let db = Db::open_in_memory().unwrap();
        // Ann owns the server. Bob owns Acme, with teams One and Two; Cat is a member of One.
        let (bob, cat) = db
            .call(|conn| {
                insert_user(conn, "ann@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let cat = insert_user(conn, "cat@example.com");
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (50, 'Acme');
                     INSERT INTO teams (id, org_id, name) VALUES (60, 50, 'One'), (61, 50, 'Two');",
                )?;
                conn.execute(
                    "INSERT INTO org_members (org_id, user_id, role)
                     VALUES (50, ?1, 'owner'), (50, ?2, 'member')",
                    params![bob.0, cat.0],
                )?;
                conn.execute(
                    "INSERT INTO team_members (team_id, user_id) VALUES (60, ?1), (61, ?1), (60, ?2)",
                    params![bob.0, cat.0],
                )?;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                     VALUES (7, ?1, 61, 'a', 'm')",
                    [bob.0],
                )?;
                Ok((bob, cat))
            })
            .await
            .unwrap();
        let state = Wiki {
            db: db.clone(),
            limits,
            timers: Default::default(),
        };
        let as_bob = routes().layer(Extension(bob)).with_state(state.clone());
        let as_cat = routes().layer(Extension(cat)).with_state(state);
        // 240,000 bytes a page, twice with its revision: two pages of One fill most of Acme's.
        let big = json!({ "text": "👋".repeat(60_000), "revision": null });
        let page = |team: i64, path: &str| format!("/teams/{team}/wiki/page?path={path}");
        for path in ["a", "b"] {
            let (status, _) = send(&as_bob, Method::PUT, &page(60, path), Some(big.clone())).await;
            assert_eq!(status, StatusCode::OK);
        }

        // Team Two shares the limit: a person's write is a 400, a model's an error result.
        let (status, body) = send(&as_bob, Method::PUT, &page(61, "c"), Some(big.clone())).await;
        assert_eq!(
            (status, body["error"].as_str().unwrap()),
            (StatusCode::BAD_REQUEST, wiki_full("960.4 KB").as_str())
        );
        let content = "👋".repeat(60_000);
        let by_model = db
            .call(move |conn| {
                run(
                    conn,
                    limits,
                    61,
                    7,
                    &WikiCall::Write {
                        path: "c".into(),
                        content,
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(
            (by_model.output.as_str(), by_model.is_error),
            (wiki_full("960.4 KB").as_str(), true)
        );
        // A delete always goes through, but its history keeps what it held.
        let (status, _) = send(
            &as_bob,
            Method::DELETE,
            &format!("{}&revision=1", page(60, "b")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&as_bob, Method::PUT, &page(61, "c"), Some(big.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Delete with history: for the team's managers, from the page's newest revision.
        let purge = |revision: i64| format!("{}&revision={revision}&purge=true", page(60, "b"));
        let (status, body) = send(&as_cat, Method::DELETE, &purge(2), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _) = send(&as_bob, Method::DELETE, &purge(1), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "the delete made revision 2");
        let (status, _) = send(&as_bob, Method::DELETE, &purge(2), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&as_bob, Method::DELETE, &purge(2), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "nothing of it is left");
        let (status, _) = send(&as_bob, Method::PUT, &page(61, "c"), Some(big)).await;
        assert_eq!(status, StatusCode::OK, "the purge made room");
        db.call(|conn| {
            crate::storage::tests::assert_counted(conn, "a purge");
            let left: i64 = conn.query_row(
                "SELECT COUNT(*) FROM wiki_revisions r JOIN wiki_pages p ON p.id = r.page_id
                 WHERE p.path = 'b'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(left, 0);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_server_owners_own_wiki_is_never_held_to_the_limit() {
        let limits = Limits {
            wiki: 1_000_000,
            ..Limits::DEFAULT
        };
        let db = Db::open_in_memory().unwrap();
        db.call(move |conn| {
            let (team, ann) = page(conn)?;
            let text = "👋".repeat(60_000);
            for path in ["a", "b", "c", "d"] {
                let written = write(
                    conn,
                    limits,
                    team,
                    path,
                    Some(&text),
                    Author::Person(ann),
                    None,
                )?;
                assert!(written.is_ok(), "{path}");
            }
            Ok(())
        })
        .await
        .unwrap();
    }
}
