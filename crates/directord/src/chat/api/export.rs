//! The views of a chat: its state, the next request's body, the context estimate and the exports.

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use crate::agents;
use crate::auth::UserId;
use crate::chat::calls::tool_calls::on_harness;
use crate::chat::engine::prompt::{request_head, tool_chars};
use crate::chat::engine::turn_call::{
    call_options, callable, read_request, request_messages, with_default_reply_limit, with_files,
};
use crate::chat::error::SessionError;
use crate::chat::owned::{Mine, Readable};
use crate::chat::{Chat, EXPORT_FORMAT};
use crate::chat_completions::{Call, ChatError};
use crate::chat_store::{self, ChatEntry, Reader};
use crate::sentinel;
use crate::sessions::{self, Session, SessionContext, SessionState};
use crate::summaries;

/// The body the session's next model call would send (`GET /api/sessions/:id/request`).
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct NextRequest {
    /// The provider it goes to (`providers`), and the model.
    pub provider: String,
    pub model: String,
    /// The JSON body, as that provider's API takes it; the headers (the key) aren't shown.
    #[ts(type = "unknown")]
    pub body: Value,
}

/// A line of an export (`Chat::export`).
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ExportLine<'a> {
    /// The first line: which session, and the format of what follows.
    Session {
        format: u32,
        id: i64,
        title: &'a str,
        provider: &'a str,
        model: &'a str,
        created_at: &'a str,
    },
    /// An entry as `GET /api/sessions/:id` shows it, with the entry it follows (`None` for a
    /// branch's first): the entries form a tree, one branch per version of a message.
    Entry {
        parent_id: Option<i64>,
        #[serde(flatten)]
        entry: &'a ChatEntry,
    },
}

/// A line of an account's export (`Chat::export_account`) ahead of its chats', which are
/// `ExportLine`s.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AccountLine {
    /// The first line: whose account, and the format of what follows (`EXPORT_FORMAT`).
    Account {
        format: u32,
        id: i64,
        name: String,
        email: String,
        created_at: String,
    },
    /// An org the account is in, with its role there and the org's teams it is in.
    Org {
        id: i64,
        name: String,
        personal: bool,
        role: String,
        teams: Vec<TeamLine>,
    },
}

#[derive(Serialize)]
struct TeamLine {
    pub(super) id: i64,
    pub(super) name: String,
}

impl Chat {
    /// `user`'s sessions, most recently updated first.
    pub async fn sessions(&self, user: UserId) -> rusqlite::Result<Vec<Session>> {
        let mut sessions = self.db.read(move |conn| sessions::list(conn, user)).await?;
        let turns = self.lock();
        for session in &mut sessions {
            session.running = turns.is_busy(session.id);
        }
        Ok(sessions)
    }

    /// The chats shared with `user`, newest first (`sessions::shared_list`).
    pub async fn shared_sessions(&self, user: UserId) -> rusqlite::Result<Vec<Session>> {
        let mut sessions = self
            .db
            .read(move |conn| sessions::shared_list(conn, user))
            .await?;
        let turns = self.lock();
        for session in &mut sessions {
            session.running = turns.is_busy(session.id);
        }
        Ok(sessions)
    }

    /// Every agent of `user`'s, with what each is doing (`agents::board`) and its model's window,
    /// and the asks `user` holds (`agents::held_asks`).
    pub async fn agents_page(&self, user: UserId) -> rusqlite::Result<agents::AgentsPage> {
        let busy = self.lock().busy();
        let (mut page, routes) = self
            .db
            .read(move |conn| {
                let page = agents::AgentsPage {
                    board: agents::board(conn, agents::Scope::Account(user), &busy)?,
                    asks: agents::held_asks(conn, user)?,
                };
                // Where each agent with a context calls its model, for the model's window.
                let mut routes = Vec::new();
                for (index, agent) in page.board.agents.iter().enumerate() {
                    if agent.context.is_some() {
                        let settings = sessions::settings(conn, agent.id)?;
                        if let Ok(route) = callable(&settings) {
                            routes.push((index, route, settings.model));
                        }
                    }
                }
                Ok((page, routes))
            })
            .await?;
        // Each model's window once: one read per model, however many agents use it.
        let mut windows = Vec::new();
        for (index, route, model) in routes {
            let key = (
                route.provider.id,
                model.clone(),
                route.machine.as_ref().map(|on| on.id),
            );
            let window = match windows.iter().find(|(known, _)| *known == key) {
                Some((_, window)) => *window,
                None => {
                    let window = self.inference.context_window(&route, &model).await;
                    windows.push((key, window));
                    window
                }
            };
            if let Some(context) = &mut page.board.agents[index].context {
                context.window = window;
            }
        }
        Ok(page)
    }

    /// The session and the entries `page` names (see `chat_store::entries`), as its reader is
    /// shown them: a viewer of a shared chat isn't shown its system and context entries or its
    /// queued messages (`plans/chat-sharing.md`).
    pub async fn state(
        &self,
        chat: impl Into<Readable>,
        page: chat_store::Page,
    ) -> Result<SessionState, SessionError> {
        // Read before the session and the entries: `running: false` then means the entries are
        // complete and `awaiting_approval`, which a turn sets just before it ends, is final.
        let chat = chat.into();
        let (user, id, reader) = (chat.user(), chat.id(), chat.reader());
        let running = self.lock().is_busy(id);
        // So the session is read again, after `running`.
        let mut session = self.readable(user, id).await?.into_session();
        session.running = running;
        let awaiting = session.awaiting_approval.clone();
        let (entries, has_older, awaiting_review, (queued, summaries)) = self
            .db
            .read(move |conn| {
                let review = match &awaiting {
                    Some(call) => sentinel::review_of(conn, id, call)?,
                    None => None,
                };
                let entries = chat_store::entries_for(conn, id, page, reader)?;
                // A full page may have left older entries out; a shorter one has them all. A
                // read after an id has what came before it.
                let after = matches!(page, chat_store::Page::After(_));
                let has_older = match entries.first() {
                    Some(first) if !after && entries.len() == chat_store::PAGE_LIMIT => {
                        chat_store::has_before(conn, id, first.id(), reader)?
                    }
                    _ => false,
                };
                let queued = match reader {
                    Reader::Owner => chat_store::queued(conn, id)?,
                    Reader::Viewer => Vec::new(),
                };
                let labels = summaries::of_session(conn, id)?;
                Ok((entries, has_older, review, (queued, labels)))
            })
            .await?;
        Ok(SessionState {
            session,
            entries,
            has_older,
            awaiting_review,
            queued,
            summaries,
        })
    }

    /// The exact body the session's next model call would send, built as the turn builds it
    /// (`read_request`, `Inference::request_body`), before any compaction that call finds it
    /// needs. `NotConfigured` when the team can't make the call, as for a message.
    pub async fn next_request(&self, mine: Mine) -> Result<NextRequest, SessionError> {
        let id = mine.id();
        let session = mine.into_session();
        on_harness(&session.provider, "a request view")?;
        let inference = Arc::clone(&self.inference);
        let (head, history, settings) = self
            .db
            .call(move |conn| read_request(conn, id, inference.keys()))
            .await?;
        let settings = with_default_reply_limit(&self.inference, settings).await;
        if let Err(why) = &settings.model_machine {
            return Err(SessionError::NotConfigured(*why));
        }
        let route = callable(&settings).map_err(SessionError::Invalid)?;
        let messages = request_messages(&head, history);
        let call = Call {
            model: &settings.model,
            options: call_options(id, &settings),
            messages: &messages,
            tools: &head.tools,
            on_delta: &|_| {},
        };
        // Files as the call would carry them, each shown by its type and size, not its bytes.
        let (messages, options) = with_files(self, &route, &call, false)
            .await
            .map_err(|err| SessionError::Invalid(err.to_string()))?;
        let call = Call {
            messages: &messages,
            options,
            ..call
        };
        let body = self
            .inference
            .request_body(&route, &call)
            .await
            .map_err(|err| match err {
                ChatError::NotConfigured(why) => SessionError::NotConfigured(why),
                other => SessionError::Invalid(other.to_string()),
            })?;
        Ok(NextRequest {
            provider: route.provider.id.to_owned(),
            model: settings.model.clone(),
            body,
        })
    }

    /// The session as JSON Lines, to take elsewhere: a header line, then every entry on every
    /// branch its reader is shown (`Reader::sees`), oldest first, each with its `parent_id`
    /// (`ExportLine`). Providers' native content (thinking signatures) is left out: it means
    /// nothing outside the provider that made it.
    pub async fn export(&self, chat: impl Into<Readable>) -> Result<String, SessionError> {
        let chat = chat.into();
        let (id, reader) = (chat.id(), chat.reader());
        let session = chat.into_session();
        let mut entries = self
            .db
            .read(move |conn| chat_store::all_entries(conn, id))
            .await?;
        entries.retain(|(_, entry)| reader.sees(entry));
        let header = ExportLine::Session {
            format: EXPORT_FORMAT,
            id,
            title: &session.title,
            provider: &session.provider,
            model: &session.model,
            created_at: &session.created_at,
        };
        let mut lines = vec![header];
        lines.extend(entries.iter().map(|(parent_id, entry)| ExportLine::Entry {
            parent_id: *parent_id,
            entry,
        }));
        let lines: Vec<String> = lines
            .iter()
            .map(|line| serde_json::to_string(line).expect("an export line always serializes"))
            .collect();
        Ok(lines.join("\n") + "\n")
    }

    /// Everything `user` has here, as JSON Lines, to take elsewhere (`GET /api/me/export`): the
    /// account, then each org it is in with its role and the teams it is in (`AccountLine`), then
    /// each of its chats, oldest first, as `export` writes it. Nothing secret is in it: no password
    /// hash, login, saved key or token, and no machine (a machine is its token).
    pub async fn export_account(&self, user: UserId) -> Result<String, SessionError> {
        let (head, chats) = self
            .db
            .read(move |conn| {
                let mut head = vec![conn.query_row(
                    "SELECT id, name, email, created_at FROM users WHERE id = ?1",
                    [user.0],
                    |row| {
                        Ok(AccountLine::Account {
                            format: EXPORT_FORMAT,
                            id: row.get(0)?,
                            name: row.get(1)?,
                            email: row.get(2)?,
                            created_at: row.get(3)?,
                        })
                    },
                )?];
                let orgs: Vec<(i64, String, bool, String)> = conn
                    .prepare(
                        "SELECT o.id, o.name, o.personal_of IS NOT NULL, m.role
                         FROM orgs o JOIN org_members m ON m.org_id = o.id
                         WHERE m.user_id = ?1 ORDER BY o.id",
                    )?
                    .query_map([user.0], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (id, name, personal, role) in orgs {
                    let teams = conn
                        .prepare(
                            "SELECT t.id, t.name FROM teams t
                             JOIN team_members m ON m.team_id = t.id AND m.user_id = ?2
                             WHERE t.org_id = ?1 ORDER BY t.id",
                        )?
                        .query_map([id, user.0], |row| {
                            Ok(TeamLine {
                                id: row.get(0)?,
                                name: row.get(1)?,
                            })
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                    head.push(AccountLine::Org {
                        id,
                        name,
                        personal,
                        role,
                        teams,
                    });
                }
                let chats: Vec<i64> = conn
                    .prepare("SELECT id FROM chat_sessions WHERE user_id = ?1 ORDER BY id")?
                    .query_map([user.0], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((head, chats))
            })
            .await?;
        let mut out = String::new();
        for line in &head {
            out.push_str(&serde_json::to_string(line).expect("an export line always serializes"));
            out.push('\n');
        }
        for id in chats {
            let mine = match self.owned(user, id).await {
                Ok(mine) => mine,
                // Deleted since it was listed.
                Err(SessionError::NotFound) => continue,
                Err(err) => return Err(err),
            };
            match self.export(mine).await {
                Ok(lines) => out.push_str(&lines),
                // Deleted since it was listed.
                Err(SessionError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(out)
    }

    /// What the session's next model call would carry and what its calls have cost so far.
    pub async fn context(&self, mine: Mine) -> Result<SessionContext, SessionError> {
        let id = mine.id();
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, id))
            .await?;
        let settings = with_default_reply_limit(&self.inference, settings).await;
        let window = match callable(&settings) {
            Ok(route) => self.inference.context_window(&route, &settings.model).await,
            Err(_) => None,
        };
        let inference = Arc::clone(&self.inference);
        let context = self
            .db
            .call(move |conn| {
                let frozen = chat_store::frozen(conn, id)?;
                let head = request_head(conn, &settings, frozen, inference.keys())?;
                sessions::context(
                    conn,
                    id,
                    settings.model,
                    head.system.chars().count(),
                    tool_chars(&head.tools),
                    settings.options.output_limit(),
                    window,
                )
            })
            .await?;
        Ok(context)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::auth::UserId;
    use crate::chat::test_support::{
        SEARCH, SESSION, app, call, calls_reply, gated, harness, harness_on_file, make_foreman,
        text_reply, text_reply_with_tokens,
    };
    use crate::chat_completions::fake::Reply;
    use crate::compaction;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, acme_with_invite, json_of, send_with, sign_up_as, sign_up_invited, test_state,
    };

    #[tokio::test]
    async fn the_next_request_view_is_the_body_the_call_sends() {
        let g = gated(vec![
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("1."),
        ]);
        let h = harness(g.replies).await;
        let uri = format!("/sessions/{SESSION}/request");
        h.chat
            .send(h.user, SESSION, "work it out".into(), None)
            .await
            .unwrap();
        // Held at the fake: the branch is as it was when the call was made.
        g.arrived.wait(0).await;
        let (status, view) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&view["provider"], &view["model"]),
            (&json!("openrouter"), &json!("vendor/model"))
        );
        assert_eq!(view["body"], h.fake.seen()[0].body);
        // And again after the tool ran, for the call that comes next.
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        let (_, view) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(view["body"], h.fake.seen()[1].body);
        g.gates[1].notify_one();
        h.chat.wait_for_turn(SESSION).await;
    }

    #[tokio::test]
    async fn the_reads_on_read_connections_see_a_finished_turn() {
        let h = harness_on_file(vec![]).await;
        make_foreman(&h, SESSION, 10_000_000).await;
        h.say("first").await;
        let session = format!("/sessions/{SESSION}");
        for uri in [
            "/sessions",
            "/agents",
            session.as_str(),
            &format!("{session}/export"),
            &format!("{session}/team?window=all"),
            "/me/export",
        ] {
            let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
            let response = app(&h).oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            assert_eq!(status, StatusCode::OK, "{uri}: {text}");
            let expected = match uri {
                "/sessions" => "\"title\":\"test\"",
                "/agents" => "\"board\"",
                _ => "\"first\"",
            };
            assert!(text.contains(expected), "{uri}: {text}");
        }
        let user = h.user;
        let ledger =
            h.db.read(move |conn| crate::ledger::ledger(conn, user))
                .await
                .unwrap();
        assert_eq!(ledger.since.len(), "2026-12-01".len());
        assert!(h.db.take_read_waits().calls() >= 7);
    }

    #[tokio::test]
    async fn the_export_holds_every_entry_of_every_branch_with_its_parent() {
        let h = harness(vec![text_reply("one"), text_reply("one, again")]).await;
        h.say("first").await; // 1, its system prompt 2, reply 3
        h.chat
            .send(h.user, SESSION, "first, edited".into(), Some(1))
            .await
            .unwrap(); // 4, its branch's system prompt 5, reply 6
        h.chat.wait_for_turn(SESSION).await;

        let request = Request::builder()
            .uri(format!("/sessions/{SESSION}/export"))
            .body(Body::empty())
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-ndjson");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"director-chat-1.jsonl\""
        );
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["format"], 2);
        assert_eq!(lines[0]["model"], "vendor/model");
        let entries: Vec<(i64, Value, &str)> = lines[1..]
            .iter()
            .map(|line| {
                assert_eq!(line["type"], "entry");
                assert!(line.get("reasoning_details").is_none());
                (
                    line["id"].as_i64().unwrap(),
                    line["parent_id"].clone(),
                    line["kind"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            entries,
            [
                (1, Value::Null, "user"),
                (2, json!(1), "system"),
                (3, json!(2), "assistant"),
                (4, Value::Null, "user"),
                (5, json!(4), "system"),
                (6, json!(5), "assistant"),
            ]
        );
    }

    #[tokio::test]
    async fn after_pages_the_transcript_and_stop_when_idle_is_204() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        let app = app(&h);
        h.say("a").await;
        h.say("b").await;
        let uri = format!("/sessions/{SESSION}");

        let (_, all) = call(&app, Method::GET, &uri, None).await;
        let entries = all["entries"].as_array().unwrap();
        // The first message, its system prompt and its answer; the second and its answer.
        assert_eq!(entries.len(), 5);
        let last_of_first_turn = entries[2]["id"].as_i64().unwrap();
        let (_, rest) = call(
            &app,
            Method::GET,
            &format!("{uri}?after={last_of_first_turn}"),
            None,
        )
        .await;
        let kinds: Vec<&str> = rest["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["user", "assistant"]);
        // `before` reads the other way: what came before the second message.
        let second = entries[3]["id"].as_i64().unwrap();
        let (_, above) = call(&app, Method::GET, &format!("{uri}?before={second}"), None).await;
        assert_eq!(above["entries"], json!(entries[..3]));
        let (status, _) = call(&app, Method::GET, &format!("{uri}?after=nope"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let both = format!("{uri}?after=1&before={second}");
        let (status, _) = call(&app, Method::GET, &both, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(&app, Method::POST, &format!("{uri}/stop"), Some(json!({}))).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn context_is_estimated_before_a_call_and_reported_after_it() {
        let h = harness(vec![text_reply_with_tokens("Hello!", 5_000, 20)]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}/context");
        h.db.call(|conn| chat_store::insert_user(conn, SESSION, "hi", None))
            .await
            .unwrap();

        let (status, before) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(before["model"], "vendor/model");
        assert_eq!(before["last_call"], Value::Null);
        assert_eq!(
            before["message_tokens"], 1,
            "two characters round up to one token"
        );
        // The fake's models aren't in any list the harness can read: the window is assumed.
        assert_eq!(before["window_tokens"], compaction::UNKNOWN_WINDOW);
        assert_eq!(before["window_known"], false);
        // Three quarters of it, by the default limits, and the warnings below that.
        assert_eq!(before["compact_at_tokens"], 96_000);
        assert_eq!(before["warn_at_tokens"], json!([64_000, 76_800, 89_600]));
        assert_eq!(before["output_reserve_tokens"], 8_192);
        assert_eq!(before["spend"]["model_calls"], 0);
        assert_eq!(before["spend"]["total"], 0);
        let sys_before = before["system_prompt_tokens"].as_u64().unwrap();
        let tools_before = before["tool_tokens"].as_u64().unwrap();
        assert!(sys_before > 0 && tools_before > 0);

        // Send, and compare with what the model was really sent.
        h.say("hello").await;
        let (_, after) = call(&app, Method::GET, &uri, None).await;
        let (sys_chars, tool_chars) = {
            let seen = h.fake.seen();
            let request = &seen[0].body;
            (
                request["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count(),
                request["tools"].to_string().chars().count(),
            )
        };
        assert_eq!(after["system_prompt_tokens"], sys_chars.div_ceil(4) as u64);
        assert_eq!(after["tool_tokens"], tool_chars.div_ceil(4) as u64);
        assert_eq!(
            after["last_call"],
            json!({ "prompt_tokens": 5_000, "completion_tokens": 20 })
        );
        // The reported total, less the two estimates.
        assert_eq!(
            after["message_tokens"],
            5_020
                - after["system_prompt_tokens"].as_u64().unwrap()
                - after["tool_tokens"].as_u64().unwrap()
        );
        assert_eq!(
            after["spend"],
            json!({
                "total": 12_500, "model_calls": 1, "unpriced_calls": 0,
                "prompt_tokens": 5_000, "completion_tokens": 20, "cached_tokens": 0,
            })
        );

        // Denying a tool keeps it offered, and hiding every toolset keeps them in the request the
        // system entry froze: the estimate stays.
        call(
            &app,
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "tool_policies": { "wiki_list": "deny" } })),
        )
        .await;
        let (_, denied) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(denied["tool_tokens"], after["tool_tokens"]);
        call(
            &app,
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "hidden_toolsets": ["history", "wake", "wiki"] })),
        )
        .await;
        let (_, hidden) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(hidden["tool_tokens"], after["tool_tokens"]);
    }

    #[tokio::test]
    async fn context_lists_each_model_call_newest_first_with_tools_cache_and_cost() {
        let with_cache = |message: Value, finish: &str, cached: u32, written: Option<u32>| {
            let mut details = json!({ "cached_tokens": cached });
            if let Some(written) = written {
                details["cache_write_tokens"] = json!(written);
            }
            Reply::json(
                200,
                json!({
                    "model": "vendor/model-answered",
                    "choices": [{ "index": 0, "finish_reason": finish, "message": message }],
                    "usage": { "prompt_tokens": 100, "completion_tokens": 20, "cost": 0.000_012_5,
                               "prompt_tokens_details": details },
                }),
            )
        };
        let calls = json!([
            { "id": "a", "type": "function", "function": { "name": "wiki_list", "arguments": "{}" } },
            { "id": "b", "type": "function", "function": { "name": "history_search", "arguments": SEARCH } },
        ]);
        let h = harness(vec![
            with_cache(
                json!({ "role": "assistant", "content": null, "tool_calls": calls }),
                "tool_calls",
                60,
                Some(10),
            ),
            with_cache(
                json!({ "role": "assistant", "content": "done" }),
                "stop",
                80,
                None,
            ),
        ])
        .await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}/context");
        let (_, before) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(before["calls"], json!([]));

        h.say("go").await;
        let (_, after) = call(&app, Method::GET, &uri, None).await;
        let listed = after["calls"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed[0]["id"].as_i64() > listed[1]["id"].as_i64());
        let expect = |cached: u32, written: Value, tools: Value| {
            json!({
                "model": "vendor/model-answered", "provider": "openrouter", "prompt_tokens": 100,
                "completion_tokens": 20, "cached_tokens": cached, "cache_write_tokens": written,
                "cost": 12_500, "tools": tools, "summary": false,
            })
        };
        let strip = |call: &Value| {
            let mut call = call.clone();
            let object = call.as_object_mut().unwrap();
            object.remove("id");
            object.remove("created_at");
            call
        };
        assert_eq!(strip(&listed[0]), expect(80, Value::Null, json!([])));
        assert_eq!(
            strip(&listed[1]),
            expect(60, json!(10), json!(["wiki_list", "history_search"]))
        );
        assert!(listed[0]["created_at"].is_string());
        assert_eq!(after["spend"]["cached_tokens"], 140);
    }

    #[tokio::test]
    async fn spend_sums_per_session_and_counts_unpriced_calls() {
        let unpriced = Reply::json(
            200,
            json!({
                "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "free" } }],
                "usage": { "prompt_tokens": 7, "completion_tokens": 3 },
            }),
        );
        let h = harness(vec![
            text_reply("a"),
            calls_reply(&[("c", "history_search", SEARCH)]),
            text_reply("b"),
            unpriced,
        ])
        .await;
        let other = h.new_session("vendor/model").await;
        let app = app(&h);

        h.say("one").await; // 1 call: 12,500
        h.say("two").await; // 2 calls: 25,000
        h.say_in(other, "three").await; // unpriced, 7 + 3 tokens
        let (_, mine) = call(
            &app,
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        let (_, theirs) = call(
            &app,
            Method::GET,
            &format!("/sessions/{other}/context"),
            None,
        )
        .await;
        assert_eq!(
            mine["spend"],
            json!({
                "total": 37_500, "model_calls": 3, "unpriced_calls": 0,
                "prompt_tokens": 300, "completion_tokens": 60, "cached_tokens": 0,
            })
        );
        assert_eq!(
            theirs["spend"],
            json!({
                "total": 0, "model_calls": 1, "unpriced_calls": 1,
                "prompt_tokens": 7, "completion_tokens": 3, "cached_tokens": 0,
            })
        );
    }

    // Tool policies and approvals.

    #[tokio::test]
    async fn a_chat_past_a_page_says_it_has_older_entries() {
        let h = harness(vec![]).await;
        let session = h.new_session("vendor/model").await;
        let add = move |count: usize| {
            move |conn: &mut rusqlite::Connection| {
                for i in 0..count {
                    chat_store::insert_notice(conn, session, &format!("n{i}"))?;
                }
                Ok(())
            }
        };
        // A page's worth: all of it is shown.
        h.db.call(add(chat_store::PAGE_LIMIT)).await.unwrap();
        let state = h
            .chat
            .state(h.mine(session).await, chat_store::Page::Newest)
            .await
            .unwrap();
        assert_eq!(
            (state.entries.len(), state.has_older),
            (chat_store::PAGE_LIMIT, false)
        );
        // One more: the oldest is left out, and the state says so. A read after an id has
        // what came before it, so it never does.
        h.db.call(add(1)).await.unwrap();
        let state = h
            .chat
            .state(h.mine(session).await, chat_store::Page::Newest)
            .await
            .unwrap();
        assert_eq!(
            (state.entries.len(), state.has_older),
            (chat_store::PAGE_LIMIT, true)
        );
        let after = h
            .chat
            .state(h.mine(session).await, chat_store::Page::After(0))
            .await
            .unwrap();
        assert!(!after.has_older);
        // The page above the first one shown has what it left out, and nothing older.
        let first = state.entries[0].id();
        let above = h
            .chat
            .state(h.mine(session).await, chat_store::Page::Before(first))
            .await
            .unwrap();
        let ids: Vec<i64> = above.entries.iter().map(|entry| entry.id()).collect();
        let all = h
            .chat
            .state(h.mine(session).await, chat_store::Page::After(0))
            .await
            .unwrap();
        assert_eq!(ids, vec![all.entries[0].id()]);
        assert!(!above.has_older);
    }

    /// The export is the account, the orgs it is in with its role and its teams there, then its
    /// chats as each chat's own export writes them, and nobody else's chat. No stored secret is in
    /// it: searched for the password hash, every login's token hash, the machine's token hash, and
    /// the saved key both as written and as stored.
    #[tokio::test]
    async fn an_accounts_export_has_its_orgs_and_chats_and_no_secret() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        // Ada makes Acme's Backend team without being in it.
        let (acme, [everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, _) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        let ada_home = db
            .call(|conn| crate::teams::personal(conn, UserId(1)))
            .await
            .unwrap()
            .unwrap()
            .id;
        let key = "sk-ada-secret-key-5678";
        keys.save(team(ada_home), "OPENAI_API_KEY", key)
            .await
            .unwrap();
        let chat = db
            .call(move |conn| {
                let mut chats = Vec::new();
                for (user, team_id, text) in [
                    (UserId(1), everyone, "hello from the export"),
                    (bob, everyone, "bob's private words"),
                ] {
                    let owner = crate::sessions::Owner {
                        user,
                        team: team(team_id),
                    };
                    let chat = crate::sessions::create(
                        conn,
                        owner,
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )?;
                    crate::chat_store::insert_user(conn, chat.id, text, None)?;
                    chats.push(chat.id);
                }
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (1, 'M', 'linux', 'machine-token-hash-0123456789')",
                    [],
                )?;
                Ok(chats[0])
            })
            .await
            .unwrap();

        let (status, headers, body) = send_with(
            &app,
            Method::GET,
            "/api/me/export",
            HOST,
            &[("cookie", &ada)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-ndjson");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"director-account-1.jsonl\""
        );
        let lines: Vec<Value> = body.lines().map(json_of).collect();
        assert_eq!(
            (&lines[0]["type"], &lines[0]["format"], &lines[0]["email"]),
            (&json!("account"), &json!(2), &json!(EMAIL))
        );
        let orgs: Vec<(Value, Value, Vec<Value>)> = lines
            .iter()
            .filter(|line| line["type"] == "org")
            .map(|org| {
                let teams = org["teams"].as_array().unwrap();
                (
                    org["personal"].clone(),
                    org["role"].clone(),
                    teams.iter().map(|team| team["id"].clone()).collect(),
                )
            })
            .collect();
        assert_eq!(
            orgs,
            [
                (json!(true), json!("owner"), vec![json!(ada_home)]),
                (json!(false), json!("owner"), vec![json!(everyone)]),
            ]
        );
        assert!(
            lines
                .iter()
                .any(|line| line["type"] == "org" && line["id"] == acme)
        );
        let sessions: Vec<&Value> = lines
            .iter()
            .filter(|line| line["type"] == "session")
            .collect();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], chat);
        assert!(body.contains("hello from the export"));
        assert!(!body.contains("bob's private words"));

        let secrets: Vec<String> = db
            .call(|conn| {
                let mut secrets: Vec<String> = conn
                    .prepare(
                        "SELECT password_hash FROM users WHERE id = 1
                         UNION ALL SELECT token_hash FROM logins WHERE user_id = 1
                         UNION ALL SELECT token_hash FROM machines WHERE user_id = 1
                         UNION ALL SELECT hex(sealed) FROM provider_keys",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<_, _>>()?;
                secrets.retain(|secret| !secret.is_empty());
                Ok(secrets)
            })
            .await
            .unwrap();
        assert!(secrets.len() >= 4, "{secrets:?}");
        for secret in secrets.iter().map(String::as_str).chain([key]) {
            assert!(!body.contains(secret), "the export holds {secret}");
            assert!(!body.to_lowercase().contains(&secret.to_lowercase()));
        }
    }
}
