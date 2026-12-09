//! The Director's settings, one set per account (`plans/director-chats.md`). Every chat an account
//! starts is a chat with its Director; what makes it the same Director in each is what they share,
//! which is kept here: the tool settings every chat uses (`sessions::settings`), and how its
//! agents ask, run and compact. What they spend draws on their team's pool (`pool`). A hire takes a copy of its hirer's at the hire, as before.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::compaction::{self, Compactor, ContextLimits};
use crate::db::Db;
use crate::http::ApiError;
use crate::memory;
use crate::sessions;
use crate::tools::{self, Policy, ToolSettings};

/// The turns agents' messages may start in a tree since the user last wrote in it, for an
/// account that hasn't set them; the next pauses the chat (`sessions::count_unattended`).
pub const DEFAULT_UNATTENDED_TURNS: u32 = 100;
/// What an account may set them to; migration 48's check on the column says the same.
pub const UNATTENDED_TURNS: RangeInclusive<u32> = 10..=10_000;

/// Who answers a hired agent's ask first (`agents::wait`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum AsksGoTo {
    /// The agent that hired it, which may allow, deny or pass it up, to the user at the top.
    #[default]
    Hirer,
    /// The user, as every ask did before.
    User,
}

impl AsksGoTo {
    /// The name stored in `director_settings.asks_go_to`.
    fn as_str(self) -> &'static str {
        match self {
            AsksGoTo::Hirer => "hirer",
            AsksGoTo::User => "user",
        }
    }
}

/// Who answers `user`'s hired agents' asks first; the hirer until they change it.
pub fn asks_go_to(conn: &Connection, user: UserId) -> rusqlite::Result<AsksGoTo> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT asks_go_to FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    stored.map_or(Ok(AsksGoTo::default()), |name| {
        [AsksGoTo::Hirer, AsksGoTo::User]
            .into_iter()
            .find(|to| to.as_str() == name)
            .ok_or_else(|| {
                crate::db::column_error(
                    0,
                    rusqlite::types::Type::Text,
                    format!("director_settings.asks_go_to: {name:?}"),
                )
            })
    })
}

/// The turns agents' messages may start in one of `user`'s trees since they last wrote in it.
pub fn unattended_turns(conn: &Connection, user: UserId) -> rusqlite::Result<u32> {
    let stored = conn
        .query_row(
            "SELECT unattended_turns FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stored.unwrap_or(DEFAULT_UNATTENDED_TURNS))
}

/// When `user`'s chats are warned that their context is filling up, and when they compact by
/// themselves: every chat of the account, hires included, from its next model call.
pub fn context_limits(conn: &Connection, user: UserId) -> rusqlite::Result<ContextLimits> {
    let stored = conn
        .query_row(
            "SELECT context_warn_tokens, context_warn_percent, context_warn_every_percent,
                    context_compact_percent, context_compact_tokens
             FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| {
                Ok(ContextLimits {
                    warn_tokens: row.get(0)?,
                    warn_percent: row.get(1)?,
                    warn_every_percent: row.get(2)?,
                    compact_percent: row.get(3)?,
                    compact_tokens: row.get(4)?,
                })
            },
        )
        .optional()?;
    Ok(stored.unwrap_or(ContextLimits::DEFAULT))
}

/// How `user`'s chats compact, hires included: from the cache until they pick the fast tier.
pub fn compactor(conn: &Connection, user: UserId) -> rusqlite::Result<Compactor> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT compaction FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    stored.map_or(Ok(Compactor::default()), |name| {
        [Compactor::Cached, Compactor::Fast]
            .into_iter()
            .find(|compactor| compactor.as_str() == name)
            .ok_or_else(|| {
                crate::db::column_error(
                    0,
                    rusqlite::types::Type::Text,
                    format!("director_settings.compaction: {name:?}"),
                )
            })
    })
}

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DirectorSettings {
    /// Ids of the toolsets no chat with the Director is offered: known toolsets and MCP servers'
    /// (`mcp__<server>`), sorted, unique. A No memory chat hides `history` and `wiki` too
    /// (`Session::memory`).
    pub hidden_toolsets: Vec<String>,
    /// What each tool does when a chat with the Director calls it: every built-in tool, unset ones
    /// as their default, and each MCP tool given one; an MCP tool not listed asks.
    pub tool_policies: BTreeMap<String, Policy>,
    /// Who answers a hired agent's ask first. Some asks go to the user either way
    /// (`agents::Ask::Protected`).
    pub asks_go_to: AsksGoTo,
    /// The turns agents' messages may start in a tree since the user last wrote in it; the next
    /// pauses the chat it would start in.
    pub unattended_turns: u32,
    /// The account's `compaction::ContextLimits`: a chat is first warned that its context is
    /// filling up at the smaller of `context_warn_tokens` and `context_warn_percent` of its
    /// model's window, then every `context_warn_every_percent` of it, and compacts by itself at
    /// the smaller of `context_compact_tokens` and `context_compact_percent` of the window, or
    /// sooner when the reply needs the room.
    pub context_warn_tokens: u32,
    pub context_warn_percent: u8,
    pub context_warn_every_percent: u8,
    pub context_compact_percent: u8,
    pub context_compact_tokens: u32,
    /// How a chat compacts: its own model from the cache, or the account's fast tier.
    pub compaction: Compactor,
    /// Whether what each chat nobody hired taught is kept in memory pages once it goes quiet
    /// (`memory`): on until they turn it off.
    pub memory: bool,
}

/// Fields left out stay as they are. Each change applies to every chat with the Director from its
/// next model call.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct DirectorUpdate {
    /// Replaces the list; known toolset ids and MCP servers' only.
    #[ts(optional)]
    pub hidden_toolsets: Option<Vec<String>>,
    /// Merged into the stored policies: tools left out keep theirs. Known tools and MCP tools'
    /// names only.
    #[ts(optional)]
    pub tool_policies: Option<BTreeMap<String, Policy>>,
    /// Applies to asks made from now on; one already waiting stays with whoever holds it.
    #[ts(optional)]
    pub asks_go_to: Option<AsksGoTo>,
    /// 10 to 10,000. Applies from the next turn an agent's message would start, against the
    /// turns each tree has run already.
    #[ts(optional)]
    pub unattended_turns: Option<u32>,
    /// 10,000 to 10,000,000. This and the four below apply from each chat's next model call.
    #[ts(optional)]
    pub context_warn_tokens: Option<u32>,
    /// 10 to 90.
    #[ts(optional)]
    pub context_warn_percent: Option<u8>,
    /// 5 to 50.
    #[ts(optional)]
    pub context_warn_every_percent: Option<u8>,
    /// 50 to 100.
    #[ts(optional)]
    pub context_compact_percent: Option<u8>,
    /// 50,000 to 10,000,000; the most leaves the share of the window to decide.
    #[ts(optional)]
    pub context_compact_tokens: Option<u32>,
    /// Applies from each chat's next compaction.
    #[ts(optional)]
    pub compaction: Option<Compactor>,
    /// Off: no chat is read for memory from now on; the pages stay. Back on, what was said
    /// meanwhile is never read (`memory::skip_to_now`).
    #[ts(optional)]
    pub memory: Option<bool>,
}

/// A 400 naming `field`'s range when `value` is outside it.
fn check_range<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: Option<T>,
    range: &RangeInclusive<T>,
) -> Result<(), ApiError> {
    match value {
        Some(value) if !range.contains(&value) => Err(ApiError::bad_request(format!(
            "{field} must be {} to {}",
            range.start(),
            range.end()
        ))),
        _ => Ok(()),
    }
}

pub fn routes() -> Router<Db> {
    Router::new().route("/director", get(show).patch(update))
}

/// The signed-in account's Director settings: the defaults until it changes them.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<DirectorSettings>, ApiError> {
    Ok(Json(db.call(move |conn| load(conn, user)).await?))
}

/// Changes the settings it names and answers with all of them. 400 for turns or a context limit outside its range, or a toolset or tool that doesn't exist;
/// nothing is changed then.
async fn update(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
    Json(input): Json<DirectorUpdate>,
) -> Result<Json<DirectorSettings>, ApiError> {
    check_range(
        "unattended_turns",
        input.unattended_turns,
        &UNATTENDED_TURNS,
    )?;
    let warn_tokens = input.context_warn_tokens;
    let warn_percent = input.context_warn_percent;
    let every_percent = input.context_warn_every_percent;
    let compact_percent = input.context_compact_percent;
    let compact_tokens = input.context_compact_tokens;
    check_range("context_warn_tokens", warn_tokens, &compaction::WARN_TOKENS)?;
    check_range(
        "context_warn_percent",
        warn_percent,
        &compaction::WARN_PERCENT,
    )?;
    check_range(
        "context_warn_every_percent",
        every_percent,
        &compaction::WARN_EVERY_PERCENT,
    )?;
    check_range(
        "context_compact_percent",
        compact_percent,
        &compaction::COMPACT_PERCENT,
    )?;
    check_range(
        "context_compact_tokens",
        compact_tokens,
        &compaction::COMPACT_TOKENS,
    )?;
    let hidden = input
        .hidden_toolsets
        .map(|ids| tools::parse_hidden(&ids))
        .transpose()
        .map_err(ApiError::bad_request)?;
    if let Some(policies) = &input.tool_policies {
        tools::check_policies(policies).map_err(ApiError::bad_request)?;
    }
    let policies = input.tool_policies;
    let asks_go_to = input.asks_go_to.map(AsksGoTo::as_str);
    let turns = input.unattended_turns;
    let compaction = input.compaction.map(Compactor::as_str);
    let memory = input.memory;
    Ok(Json(
        db.call(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO director_settings (user_id) VALUES (?1) ON CONFLICT DO NOTHING",
                [user.0],
            )?;
            if memory == Some(true) && !memory_on(&tx, user)? {
                memory::skip_to_now(&tx, user)?;
            }
            tx.execute(
                "UPDATE director_settings
                 SET hidden_toolsets = COALESCE(?2, hidden_toolsets),
                     tool_policies = CASE WHEN ?3 IS NULL THEN tool_policies
                                          ELSE json_patch(tool_policies, ?3) END,
                     asks_go_to = COALESCE(?4, asks_go_to),
                     unattended_turns = COALESCE(?5, unattended_turns),
                     context_warn_tokens = COALESCE(?6, context_warn_tokens),
                     context_warn_percent = COALESCE(?7, context_warn_percent),
                     context_warn_every_percent = COALESCE(?8, context_warn_every_percent),
                     context_compact_percent = COALESCE(?9, context_compact_percent),
                     compaction = COALESCE(?10, compaction),
                     memory = COALESCE(?11, memory),
                     context_compact_tokens = COALESCE(?12, context_compact_tokens)
                 WHERE user_id = ?1",
                params![
                    user.0,
                    hidden.as_deref().map(sessions::list_json),
                    policies.as_ref().map(sessions::policies_patch),
                    asks_go_to,
                    turns,
                    warn_tokens,
                    warn_percent,
                    every_percent,
                    compact_percent,
                    compaction,
                    memory,
                    compact_tokens
                ],
            )?;
            let settings = load(&tx, user)?;
            tx.commit()?;
            Ok(settings)
        })
        .await?,
    ))
}

/// `user`'s Director settings; the defaults until they change them.
pub fn load(conn: &Connection, user: UserId) -> rusqlite::Result<DirectorSettings> {
    let tools = stored(conn, user)?;
    let context = context_limits(conn, user)?;
    Ok(DirectorSettings {
        tool_policies: tools.all_policies(),
        hidden_toolsets: tools.hidden_toolsets,
        asks_go_to: asks_go_to(conn, user)?,
        unattended_turns: unattended_turns(conn, user)?,
        context_warn_tokens: context.warn_tokens,
        context_warn_percent: context.warn_percent,
        context_warn_every_percent: context.warn_every_percent,
        context_compact_percent: context.compact_percent,
        context_compact_tokens: context.compact_tokens,
        compaction: compactor(conn, user)?,
        memory: memory_on(conn, user)?,
    })
}

/// Whether `user`'s chats are read for memory: yes until they turn it off.
pub fn memory_on(conn: &Connection, user: UserId) -> rusqlite::Result<bool> {
    let stored = conn
        .query_row(
            "SELECT memory FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stored.unwrap_or(true))
}

/// The tool settings of `user`'s chats with the Director, as stored: hidden toolsets, and only the
/// policies that aren't their tool's default.
pub fn tools(conn: &Connection, user: UserId) -> rusqlite::Result<ToolSettings> {
    stored(conn, user)
}

/// The tool settings, as stored or by default.
fn stored(conn: &Connection, user: UserId) -> rusqlite::Result<ToolSettings> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT hidden_toolsets, tool_policies FROM director_settings WHERE user_id = ?1",
            [user.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((hidden, policies)) = row else {
        return Ok(ToolSettings::default());
    };
    Ok(ToolSettings {
        hidden_toolsets: parse("hidden_toolsets", &hidden)?,
        tool_policies: parse("tool_policies", &policies)?,
    })
}

/// A stored value that can't be what this build wrote: a bug or a hand-edited database.
fn parse<T: DeserializeOwned>(column: &str, json: &str) -> rusqlite::Result<T> {
    serde_json::from_str(json).map_err(|err| {
        crate::db::column_error(
            0,
            rusqlite::types::Type::Text,
            format!("director_settings.{column}: {err}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;

    async fn send(app: &Router, method: Method, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri("/director")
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
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// What chats spend comes from their team's pool (`pool`): the Director has no allowance to
    /// show or set any more.
    #[tokio::test]
    async fn the_director_has_no_allowance() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| Ok(insert_user(conn, "ada@example.com")))
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        assert_eq!(send(&app, Method::GET, None).await.1.get("allowance"), None);
        for field in ["allowance", "budget"] {
            let (status, _) = send(&app, Method::PATCH, Some(json!({ field: 1 }))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
        }
    }

    /// Hidden toolsets are replaced and policies merged, as a chat's are; a tool's default removes
    /// its entry, and an unknown name changes nothing.
    #[tokio::test]
    async fn the_directors_tool_settings_are_replaced_and_merged_as_a_chats_are() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| Ok(insert_user(conn, "ada@example.com")))
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let (_, start) = send(&app, Method::GET, None).await;
        assert_eq!(start["hidden_toolsets"], json!([]));
        assert_eq!(start["tool_policies"]["shell_run"], "allow");

        let (status, body) = send(
            &app,
            Method::PATCH,
            Some(
                json!({ "hidden_toolsets": ["wake", "mcp__github", "wake"],
                         "tool_policies": { "shell_run": "ask", "mcp__github__search": "allow" } }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["hidden_toolsets"], json!(["mcp__github", "wake"]));
        assert_eq!(body["tool_policies"]["shell_run"], "ask");
        assert_eq!(body["tool_policies"]["mcp__github__search"], "allow");
        assert_eq!(body.get("allowance"), None);

        let (_, body) = send(
            &app,
            Method::PATCH,
            Some(json!({ "tool_policies": { "files_write": "deny", "shell_run": "allow" } })),
        )
        .await;
        assert_eq!(body["hidden_toolsets"], json!(["mcp__github", "wake"]));
        assert_eq!(
            (
                &body["tool_policies"]["files_write"],
                &body["tool_policies"]["shell_run"]
            ),
            (&json!("deny"), &json!("allow"))
        );
        let stored = db.call(move |conn| tools(conn, ada)).await.unwrap();
        assert_eq!(
            stored.tool_policies,
            BTreeMap::from([
                ("files_write".to_owned(), Policy::Deny),
                ("mcp__github__search".to_owned(), Policy::Allow),
            ])
        );

        for bad in [
            json!({ "hidden_toolsets": ["frobnicate"] }),
            json!({ "tool_policies": { "frobnicate": "deny" } }),
            json!({ "asks_go_to": "user", "hidden_toolsets": ["shell", "frobnicate"] }),
        ] {
            let (status, _) = send(&app, Method::PATCH, Some(bad.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
        let (_, after) = send(&app, Method::GET, None).await;
        assert_eq!(after, body);
    }

    /// Who answers asks and the turns without the user start at the hirer and 100; turns outside
    /// 10 to 10,000, or an unknown answerer, change nothing.
    #[tokio::test]
    async fn an_account_sets_who_answers_asks_and_its_turns_without_it() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| Ok(insert_user(conn, "ada@example.com")))
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let (_, start) = send(&app, Method::GET, None).await;
        assert_eq!(
            (&start["asks_go_to"], &start["unattended_turns"]),
            (&json!("hirer"), &json!(100))
        );

        let set = json!({ "asks_go_to": "user", "unattended_turns": 10 });
        let (status, body) = send(&app, Method::PATCH, Some(set)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["asks_go_to"], &body["unattended_turns"]),
            (&json!("user"), &json!(10))
        );
        let stored = db
            .call(move |conn| Ok((asks_go_to(conn, ada)?, unattended_turns(conn, ada)?)))
            .await
            .unwrap();
        assert_eq!(stored, (AsksGoTo::User, 10));

        for turns in [9, 10_001] {
            let (status, reply) = send(
                &app,
                Method::PATCH,
                Some(json!({ "asks_go_to": "hirer", "unattended_turns": turns })),
            )
            .await;
            assert_eq!(
                (status, reply["error"].as_str()),
                (
                    StatusCode::BAD_REQUEST,
                    Some("unattended_turns must be 10 to 10000")
                )
            );
        }
        let (status, _) = send(&app, Method::PATCH, Some(json!({ "asks_go_to": "anyone" }))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, after) = send(&app, Method::GET, None).await;
        assert_eq!(after, body);
    }

    /// The context limits start at the defaults, change one by one, and refuse values outside
    /// their ranges, changing nothing; another account keeps its own.
    #[tokio::test]
    async fn an_account_sets_its_context_limits_within_their_ranges() {
        let db = Db::open_in_memory().unwrap();
        let (ada, bob) = db
            .call(|conn| {
                Ok((
                    insert_user(conn, "ada@example.com"),
                    insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let limits = |body: &Value| {
            [
                "context_warn_tokens",
                "context_warn_percent",
                "context_warn_every_percent",
                "context_compact_percent",
                "context_compact_tokens",
            ]
            .map(|field| body[field].clone())
        };
        let (_, start) = send(&app, Method::GET, None).await;
        assert_eq!(
            limits(&start),
            [
                json!(300_000),
                json!(50),
                json!(10),
                json!(75),
                json!(10_000_000)
            ]
        );

        let set = json!({ "context_warn_tokens": 10_000, "context_warn_percent": 90,
                          "context_warn_every_percent": 5, "context_compact_percent": 100,
                          "context_compact_tokens": 200_000 });
        let (status, body) = send(&app, Method::PATCH, Some(set)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            limits(&body),
            [
                json!(10_000),
                json!(90),
                json!(5),
                json!(100),
                json!(200_000)
            ]
        );
        let (_, body) = send(
            &app,
            Method::PATCH,
            Some(json!({ "context_compact_percent": 50 })),
        )
        .await;
        assert_eq!(
            limits(&body),
            [
                json!(10_000),
                json!(90),
                json!(5),
                json!(50),
                json!(200_000)
            ]
        );
        let stored = db
            .call(move |conn| context_limits(conn, ada))
            .await
            .unwrap();
        assert_eq!(
            stored,
            ContextLimits {
                warn_tokens: 10_000,
                warn_percent: 90,
                warn_every_percent: 5,
                compact_percent: 50,
                compact_tokens: 200_000,
            }
        );

        for (field, outside, range) in [
            ("context_warn_tokens", 9_999, "10000 to 10000000"),
            ("context_warn_tokens", 10_000_001, "10000 to 10000000"),
            ("context_warn_percent", 9, "10 to 90"),
            ("context_warn_percent", 91, "10 to 90"),
            ("context_warn_every_percent", 4, "5 to 50"),
            ("context_warn_every_percent", 51, "5 to 50"),
            ("context_compact_percent", 49, "50 to 100"),
            ("context_compact_percent", 101, "50 to 100"),
            ("context_compact_tokens", 49_999, "50000 to 10000000"),
            ("context_compact_tokens", 10_000_001, "50000 to 10000000"),
        ] {
            let (status, reply) = send(
                &app,
                Method::PATCH,
                Some(json!({ "asks_go_to": "user", field: outside })),
            )
            .await;
            assert_eq!(
                (status, reply["error"].as_str()),
                (
                    StatusCode::BAD_REQUEST,
                    Some(format!("{field} must be {range}").as_str())
                ),
                "{field} {outside}"
            );
        }
        let (_, after) = send(&app, Method::GET, None).await;
        assert_eq!(after, body, "nothing changed, who answers asks included");
        let bobs = db
            .call(move |conn| context_limits(conn, bob))
            .await
            .unwrap();
        assert_eq!(bobs, ContextLimits::DEFAULT);
    }

    #[tokio::test]
    async fn an_account_picks_how_its_chats_compact() {
        let db = Db::open_in_memory().unwrap();
        let (ada, bob) = db
            .call(|conn| {
                Ok((
                    insert_user(conn, "ada@example.com"),
                    insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let (_, start) = send(&app, Method::GET, None).await;
        assert_eq!(start["compaction"], "cached");

        let fast = json!({ "compaction": "fast" });
        let (status, body) = send(&app, Method::PATCH, Some(fast)).await;
        assert_eq!(
            (status, &body["compaction"]),
            (StatusCode::OK, &json!("fast"))
        );
        let (_, body) = send(&app, Method::PATCH, Some(json!({ "asks_go_to": "hirer" }))).await;
        assert_eq!(body["compaction"], "fast", "left out, it stays");
        let (status, _) = send(&app, Method::PATCH, Some(json!({ "compaction": "cheap" }))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let stored = db
            .call(move |conn| Ok((compactor(conn, ada)?, compactor(conn, bob)?)))
            .await
            .unwrap();
        assert_eq!(stored, (Compactor::Fast, Compactor::Cached));
    }

    #[tokio::test]
    async fn memory_is_on_until_an_account_turns_it_off() {
        let db = Db::open_in_memory().unwrap();
        let (ada, bob) = db
            .call(|conn| {
                Ok((
                    insert_user(conn, "ada@example.com"),
                    insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let (_, start) = send(&app, Method::GET, None).await;
        assert_eq!(start["memory"], true);

        let (status, body) = send(&app, Method::PATCH, Some(json!({ "memory": false }))).await;
        assert_eq!((status, &body["memory"]), (StatusCode::OK, &json!(false)));
        let (_, body) = send(&app, Method::PATCH, Some(json!({ "asks_go_to": "hirer" }))).await;
        assert_eq!(body["memory"], false, "left out, it stays");
        let stored = db
            .call(move |conn| Ok((memory_on(conn, ada)?, memory_on(conn, bob)?)))
            .await
            .unwrap();
        assert_eq!(stored, (false, true));

        // Back on, what Ada said meanwhile is never read; on already, nothing moves.
        let said = |text: &'static str| {
            db.call(move |conn| {
                let team = crate::teams::personal(conn, ada)?.unwrap().id;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos)
                     VALUES (9, ?1, ?2, 'c', 'a/b', 'foreman', 10) ON CONFLICT DO NOTHING",
                    rusqlite::params![ada.0, team],
                )?;
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text) VALUES (9, 'user', ?1)",
                    [text],
                )?;
                conn.query_row(
                    "SELECT head_id, (SELECT through_id FROM memory_runs WHERE session_id = 9)
                     FROM chat_sessions WHERE id = 9",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
            })
        };
        let (head, through) = said("A secret.").await.unwrap();
        assert_eq!(through, None);
        send(&app, Method::PATCH, Some(json!({ "memory": true }))).await;
        let (_, through) = said("Back on.").await.unwrap();
        assert_eq!(through, Some(head));
        send(&app, Method::PATCH, Some(json!({ "memory": true }))).await;
        let (_, through) = said("Still on.").await.unwrap();
        assert_eq!(through, Some(head));
    }
}
