//! The HTTP handlers of the chat API.

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::handler::Handler as _;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use futures_util::{StreamExt, stream};
use serde::Deserialize;

use super::export::NextRequest;
use super::messages::{
    CompactRequest, Decision, NewChatMessage, Outgoing, RunAnyway, SendReply, ShowBranch,
};
use super::streams::{OpenStream, SessionsFollow};
use super::team::{TeamStreamQuery, get_team};
use crate::agents;
use crate::auth::UserId;
use crate::chat::error::SessionError;
use crate::chat::owned::{Mine, Readable};
use crate::chat::{Chat, EVENTS_KEEPALIVE, EVENTS_LIFETIME};
use crate::chat_store::{ChatEntry, Page};
use crate::files;
use crate::http::ApiError;
use crate::providers;
use crate::sessions::{
    NewSession, NewSessionReply, Session, SessionContext, SessionDefaults, SessionState,
    SessionUpdate,
};
use crate::storage;
use crate::tools::{self, ToolsetInfo};

/// Most bytes the two routes that take a message's files accept; every other route keeps axum's
/// 2 MB.
const SEND_BODY_LIMIT: usize = 36_000_000;

pub fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route(
            "/sessions",
            get(list).post(create.layer(DefaultBodyLimit::max(SEND_BODY_LIMIT))),
        )
        .route("/sessions/events", get(sessions_events))
        .route("/sessions/shared", get(shared))
        .route("/sessions/defaults", get(defaults))
        .route(
            "/sessions/{id}",
            get(show).patch(update).delete(delete_session),
        )
        // A message's files come base64 in its JSON (`plans/chat-attachments.md`, Options 2):
        // 25 MB of them is about 33 MB.
        .route(
            "/sessions/{id}/messages",
            post(send).layer(DefaultBodyLimit::max(SEND_BODY_LIMIT)),
        )
        .route("/sessions/{id}/files/{file}", get(file))
        .route("/sessions/{id}/branch", post(branch))
        .route("/sessions/{id}/decision", post(decide))
        .route("/sessions/{id}/run-anyway", post(run_anyway))
        .route("/sessions/{id}/stop", post(stop))
        .route("/sessions/{id}/compact", post(compact))
        .route("/sessions/{id}/queue/{queued}", delete(unqueue))
        .route("/sessions/{id}/timer", delete(cancel_timer))
        .route("/sessions/{id}/jobs/{job}/stop", post(stop_job))
        .route("/sessions/{id}/request", get(next_request))
        .route("/sessions/{id}/export", get(export))
        .route("/me/export", get(export_account))
        .route("/me/storage", get(my_storage))
        .route("/sessions/{id}/context", get(context))
        .route("/sessions/{id}/events", get(events))
        .route("/sessions/{id}/team", get(get_team))
        .route("/sessions/{id}/team/events", get(team_events))
        .route("/tools", get(list_tools))
        .route("/agents", get(agents_page))
        .route("/prompt", get(prompt_view))
        .merge(super::memory::routes())
        .merge(super::schedules::routes())
        .merge(super::tickets::routes())
}

/// `GET /api/prompt?kind=director|<type>&team=<id>`: what every new chat of that kind is told
/// (`PromptView`).
async fn prompt_view(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Query(query): Query<super::prompt_view::PromptQuery>,
) -> Result<Json<super::prompt_view::PromptView>, ApiError> {
    Ok(Json(chat.prompt_view(user, query).await?))
}

/// The session as it changes while its turn runs, as server-sent events (see `Follow`):
/// - `state`: a `SessionState` with the entries after the last one sent; its id is the newest
///   entry sent, which a reconnecting `EventSource` sends back as `Last-Event-ID`.
/// - `live`: a `LiveUpdate`, what's new of the call in flight.
/// - `renew`: the stream has lasted `EVENTS_LIFETIME`, and ends; open it again.
///
/// The first event is a `state`, and the stream ends after a `state` whose session isn't running
/// (at once without a running turn). `Last-Event-ID` takes precedence over `after`. A chat shared
/// with the account streams as `show` shows it.
async fn events(
    State(chat): State<Arc<Chat>>,
    readable: Readable,
    Query(query): Query<After>,
    headers: HeaderMap,
) -> Result<Response, SessionError> {
    let resumed = match headers.get("last-event-id") {
        Some(value) => Some(
            value
                .to_str()
                .ok()
                .and_then(|id| id.parse::<i64>().ok())
                .ok_or_else(|| SessionError::Invalid("Last-Event-ID must be an entry id".into()))?,
        ),
        None => None,
    };
    let follow = chat.follow(readable, resumed.or(query.after)).await?;
    let events = stream::unfold(follow, |mut follow| async move {
        let events = follow.next().await?;
        Some((
            stream::iter(events.into_iter().map(Ok::<_, Infallible>)),
            follow,
        ))
    })
    .flatten();
    Ok(Sse::new(renewing(events))
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response())
}

/// `events` until they end, or until they have lasted `EVENTS_LIFETIME`: then a `renew` event
/// ends them. Its data is `{}`, since a browser drops an event with no data.
fn renewing<S>(events: S) -> impl futures_util::Stream<Item = Result<Event, Infallible>> + Send
where
    S: futures_util::Stream<Item = Result<Event, Infallible>> + Send + 'static,
{
    let due = Box::pin(tokio::time::sleep(EVENTS_LIFETIME));
    stream::unfold(Some((Box::pin(events), due)), |state| async move {
        let (mut events, mut due) = state?;
        tokio::select! {
            biased;
            () = &mut due => Some((Ok(Event::default().event("renew").data("{}")), None)),
            event = events.next() => Some((event?, Some((events, due)))),
        }
    })
}

async fn list(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Session>>, ApiError> {
    Ok(Json(chat.sessions(user).await?))
}

/// `GET /api/sessions/shared`: the chats shared with the signed-in account, newest first, as it
/// is shown them; archived ones are left out (`plans/chat-sharing.md`).
async fn shared(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Session>>, ApiError> {
    Ok(Json(chat.shared_sessions(user).await?))
}

/// `GET /api/agents`: every agent of the signed-in account's, with what each is doing, and the
/// asks that wait for the user.
async fn agents_page(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<agents::AgentsPage>, ApiError> {
    Ok(Json(chat.agents_page(user).await?))
}

/// Server-sent events: `sessions`, the whole list as `GET /api/sessions` gives it, and `shared`,
/// as `GET /api/sessions/shared` does, each at once and then whenever it changes
/// (`SessionsFollow`), until a `renew` ends them (`renewing`).
async fn sessions_events(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Response {
    let follow = SessionsFollow {
        _open: OpenStream::new(&chat.streams),
        changed: chat.list_changed.subscribe(),
        closed: chat.closed.subscribe(),
        chat,
        user,
        sent: None,
        sent_shared: None,
    };
    let events = stream::unfold(follow, |mut follow| async move {
        let events = follow.next().await?;
        Some((
            stream::iter(events.into_iter().map(Ok::<_, Infallible>)),
            follow,
        ))
    })
    .flatten();
    Sse::new(renewing(events))
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response()
}

/// Server-sent events: `team`, the tree session `id` is in as `GET /api/sessions/:id/team` gives
/// it, at once and then whenever it changes (`TeamFollow` says what each carries), until a
/// `renew` ends it (`renewing`). 404 for another account's session, unless it is shared with
/// this one.
async fn team_events(
    State(chat): State<Arc<Chat>>,
    readable: Readable,
    Query(query): Query<TeamStreamQuery>,
) -> Result<Response, SessionError> {
    let follow = chat.follow_team(readable, query.window).await?;
    let events = stream::unfold(follow, |mut follow| async move {
        let event = follow.next().await?;
        Some((Ok::<_, Infallible>(event), follow))
    });
    Ok(Sse::new(renewing(events))
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response())
}

/// 202 with the new session and its stored first message; the first turn runs on. Takes JSON
/// only, which is what keeps a web page on another origin from starting a paid turn with a form
/// post.
async fn create(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<NewSession>,
) -> Result<(StatusCode, Json<NewSessionReply>), SessionError> {
    Ok((StatusCode::ACCEPTED, Json(chat.create(user, input).await?)))
}

#[derive(Deserialize)]
struct After {
    after: Option<i64>,
}

#[derive(Deserialize)]
struct Paging {
    after: Option<i64>,
    before: Option<i64>,
}

/// The session with entries with `id > after`, oldest first, at most 500; with `before`, the
/// newest 500 older than it (the page above what's on screen); without either, the newest 500.
/// 400 for both. A chat shared with the account comes as it may read it (`Chat::state`).
async fn show(
    State(chat): State<Arc<Chat>>,
    readable: Readable,
    Query(query): Query<Paging>,
) -> Result<Json<SessionState>, SessionError> {
    let page = match (query.after, query.before) {
        (None, None) => Page::Newest,
        (Some(after), None) => Page::After(after),
        (None, Some(before)) => Page::Before(before),
        (Some(_), Some(_)) => {
            return Err(SessionError::Invalid(
                "give after or before, not both".into(),
            ));
        }
    };
    Ok(Json(chat.state(readable, page).await?))
}

async fn update(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<SessionUpdate>,
) -> Result<Json<Session>, SessionError> {
    Ok(Json(chat.update(mine, input).await?))
}

/// 204 once the chat and its hires are gone (`Chat::delete`); 400 for a hire, 409 while its tree
/// is still stopping.
async fn delete_session(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
) -> Result<StatusCode, SessionError> {
    chat.delete(mine).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 202 with the stored user entry and the turn running on, or, while a turn runs, with the
/// message queued for it. JSON only, like `create`.
async fn send(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<NewChatMessage>,
) -> Result<(StatusCode, Json<SendReply>), SessionError> {
    let message = Outgoing {
        text: input.text,
        version_of: input.version_of,
        files: input.files,
        keep: input.keep,
    };
    let reply = chat.send_message(mine, message).await?;
    Ok((StatusCode::ACCEPTED, Json(reply)))
}

/// File `file` of session `id`, as stored: an image shown inline, a PDF or text file as a
/// download. Same-origin, so it is sandboxed and never sniffed: its kind came from its bytes,
/// SVG is refused, and the web app shows images only through `<img>`. 404 for a file that isn't
/// that chat's, or a chat the account may not read.
async fn file(
    State(chat): State<Arc<Chat>>,
    readable: Readable,
    Path((_, file)): Path<(i64, i64)>,
) -> Result<Response, SessionError> {
    let (info, bytes) = chat.file(readable, file).await?;
    let disposition = match info.kind.is_image() {
        true => "inline",
        false => "attachment",
    };
    let headers = [
        (header::CONTENT_TYPE, info.kind.media_type().to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("{disposition}; {}", files::disposition_name(&info.name)),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; sandbox".to_owned(),
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        // A file's bytes never change under its id.
        (
            header::CACHE_CONTROL,
            "private, max-age=31536000, immutable".to_owned(),
        ),
    ];
    Ok((headers, axum::body::Bytes::from_owner(bytes)).into_response())
}

/// The exact body of the session's next model call; 503 without the key it needs.
async fn next_request(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
) -> Result<Json<NextRequest>, SessionError> {
    Ok(Json(chat.next_request(mine).await?))
}

/// The session as a JSON Lines download, as its reader is shown it (`Chat::export`).
async fn export(
    State(chat): State<Arc<Chat>>,
    readable: Readable,
) -> Result<Response, SessionError> {
    let id = readable.id();
    let lines = chat.export(readable).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/x-ndjson".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"director-chat-{id}.jsonl\""),
        ),
    ];
    Ok((headers, lines).into_response())
}

/// Everything the account has here, as a JSON Lines download (`Chat::export_account`).
async fn export_account(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Response, SessionError> {
    let lines = chat.export_account(user).await?;
    let headers = [
        (header::CONTENT_TYPE, "application/x-ndjson".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"director-account-{}.jsonl\"", user.0),
        ),
    ];
    Ok((headers, lines).into_response())
}

/// What the account's chats and wikis hold, against this server's limits.
async fn my_storage(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<storage::Storage>, ApiError> {
    let limits = chat.storage;
    Ok(Json(
        chat.db
            .call(move |conn| storage::storage(conn, limits, user))
            .await?,
    ))
}

/// 204 once job `job` is told to stop: its end comes as a message, as any job's does. 404 for a
/// job that isn't running in that chat.
async fn stop_job(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Path((_, job)): Path<(i64, i64)>,
) -> Result<StatusCode, SessionError> {
    chat.stop_job_for(mine, job).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 204 once the session has no timer, whether or not it had one.
async fn cancel_timer(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
) -> Result<StatusCode, SessionError> {
    chat.cancel_timer(mine).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 204 once queued message `queued` is taken back; 404 when its turn already took it.
async fn unqueue(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Path((_, queued)): Path<(i64, i64)>,
) -> Result<StatusCode, SessionError> {
    chat.unqueue(mine, queued).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The session with the newest 500 entries of the branch now on screen. 409 while a turn runs
/// or a tool call waits for a decision; 400 for an entry that isn't a user message here.
async fn branch(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<ShowBranch>,
) -> Result<Json<SessionState>, SessionError> {
    Ok(Json(chat.show_branch(mine, input.entry_id).await?))
}

/// 202 when the call was allowed and the turn runs on, 204 when it was denied. JSON only, like
/// `send`: an allow spends money.
async fn decide(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<Decision>,
) -> Result<StatusCode, SessionError> {
    let allow = input.allow;
    chat.decide(mine, input).await?;
    Ok(if allow {
        StatusCode::ACCEPTED
    } else {
        StatusCode::NO_CONTENT
    })
}

/// 202 with the stored message asking the model to make the denied call again; the turn runs on.
/// JSON only, like `send`. 400 when the call has no denial to run anyway on the branch on screen.
async fn run_anyway(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<RunAnyway>,
) -> Result<(StatusCode, Json<ChatEntry>), SessionError> {
    let entry = chat.run_anyway(mine, input.call_id).await?;
    Ok((StatusCode::ACCEPTED, Json(entry)))
}

/// 202 when the compaction turn has started; 409 while a turn runs or a call waits for a
/// decision. JSON only, like `send`: it spends money.
async fn compact(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(input): Json<CompactRequest>,
) -> Result<StatusCode, SessionError> {
    chat.compact(mine, input.focus).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopRequest {}

async fn stop(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
    Json(_): Json<StopRequest>,
) -> Result<StatusCode, SessionError> {
    chat.stop(mine).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn context(
    State(chat): State<Arc<Chat>>,
    mine: Mine,
) -> Result<Json<SessionContext>, SessionError> {
    Ok(Json(chat.context(mine).await?))
}

/// What a draft shows before its first message creates the session.
async fn defaults(State(chat): State<Arc<Chat>>) -> Json<SessionDefaults> {
    Json(SessionDefaults {
        model: chat.inference.default_model().to_owned(),
        provider: providers::DEFAULT_PROVIDER.to_owned(),
    })
}

async fn list_tools() -> Json<Vec<ToolsetInfo>> {
    Json(tools::toolsets())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::chat::test_support::{
        EventStream, SESSION, app, app_as, awaiting, call, decision_uri, family, harness,
        messages_uri, text_reply, wait_on,
    };
    use crate::sessions::tests::insert_user;

    #[tokio::test]
    async fn posts_need_a_json_content_type() {
        let h = harness(vec![]).await;
        let request = Request::builder()
            .method(Method::POST)
            .uri(messages_uri(SESSION))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("text=hi"))
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(h.transcript().await.is_empty());
        let request = Request::builder()
            .method(Method::POST)
            .uri("/sessions")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(Body::from("{}"))
            .unwrap();
        let response = app(&h).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    /// Each method and path of `routes()` under `/sessions/{id}`, read from this file's source,
    /// with its handler: a route added later is in `another_users_session_is_404_everywhere…`
    /// without anyone listing it.
    fn session_routes() -> Vec<(Method, String, &'static str)> {
        let source = include_str!("routes.rs");
        let start = source.find("pub fn routes()").unwrap();
        let routes = &source[start..start + source[start..].find("\n}\n").unwrap()];
        let mut found = Vec::new();
        for block in routes.split(".route(").skip(1) {
            let path = block.split('"').nth(1).unwrap();
            if !path.starts_with("/sessions/{id}") {
                continue;
            }
            for (name, method) in [
                ("get(", Method::GET),
                ("post(", Method::POST),
                ("patch(", Method::PATCH),
                ("put(", Method::PUT),
                ("delete(", Method::DELETE),
            ] {
                for (at, _) in block.match_indices(name) {
                    let rest = &block[at + name.len()..];
                    let handler = &rest[..rest.find([')', '.']).unwrap()];
                    found.push((method.clone(), path.to_owned(), handler));
                }
            }
        }
        found
    }

    /// A route's path for chat `session`, with 1 for any other part (a file, a job, a queued
    /// message).
    fn uri_of(path: &str, session: i64) -> String {
        path.split('/')
            .map(|part| match part {
                "{id}" => session.to_string(),
                _ if part.starts_with('{') => "1".to_owned(),
                _ => part.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// A body each handler would take from the owner, so a 404 isn't a 400 or a 422.
    fn body_for(handler: &str) -> Value {
        match handler {
            "update" => json!({ "model": "a/b" }),
            "send" => json!({ "text": "hello" }),
            "branch" => json!({ "entry_id": 1 }),
            "decide" => json!({ "call_id": "c", "allow": true }),
            "run_anyway" => json!({ "call_id": "c" }),
            _ => json!({}),
        }
    }

    #[tokio::test]
    async fn another_users_session_is_404_everywhere_and_nothing_happens() {
        let h = harness(vec![text_reply("never sent")]).await;
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let theirs = app_as(&h, bob);

        let routes = session_routes();
        assert!(routes.len() >= 19, "{routes:?}");
        for (method, path, handler) in routes {
            let body = match method {
                Method::GET | Method::DELETE => None,
                _ => Some(body_for(handler)),
            };
            for session in [SESSION, 999] {
                let uri = uri_of(&path, session);
                let (status, reply) = call(&theirs, method.clone(), &uri, body.clone()).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{handler}: {method} {uri}");
                assert_eq!(
                    reply["error"], "no such session",
                    "{handler}: {method} {uri}"
                );
            }
        }
        let (status, listed) = call(&theirs, Method::GET, "/sessions", None).await;
        assert_eq!((status, listed), (StatusCode::OK, json!([])));

        // Nothing started, stored or changed for the owner either.
        assert!(h.fake.seen().is_empty());
        assert!(h.transcript().await.is_empty());
        let uri = format!("/sessions/{SESSION}");
        let (_, mine) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(mine["session"]["model"], "vendor/model");
        let (_, listed) = call(&app(&h), Method::GET, "/sessions", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
    }

    /// A chat shared with its team: a member reads it, its stream, its team and its export,
    /// without its system entry, and every other route is a 404 that changes nothing
    /// (`plans/chat-sharing.md`).
    #[tokio::test]
    async fn a_shared_chat_is_read_only_to_its_team_and_hides_the_prompt() {
        let h = harness(vec![text_reply("Hello!")]).await;
        let user = h.user;
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.ended(SESSION).await;
        // A chat with the Director, as every chat the user starts is: the team view reads agents.
        h.db.call(move |conn| crate::sessions::make_director(conn, user, SESSION))
            .await
            .unwrap();
        let (_, cousin) = family(&h).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET shared_at = 'now' WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
        let theirs = app_as(&h, cousin);

        for (method, path, handler) in session_routes() {
            let uri = uri_of(&path, SESSION);
            let reads = method == Method::GET && !matches!(handler, "next_request" | "context");
            match (reads, handler) {
                // The streams don't end: their status is enough.
                (true, "events" | "team_events") => {
                    let request = Request::get(&uri).body(Body::empty()).unwrap();
                    let response = theirs.clone().oneshot(request).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK, "{handler}");
                }
                (true, _) => {
                    let (status, reply) = call(&theirs, method, &uri, None).await;
                    match handler {
                        "file" => assert_eq!(reply["error"], "no such file in this chat"),
                        _ => assert_eq!(status, StatusCode::OK, "{handler}: {reply}"),
                    }
                }
                (false, _) => {
                    let body = (method != Method::GET && method != Method::DELETE)
                        .then(|| body_for(handler));
                    let (status, reply) = call(&theirs, method.clone(), &uri, body).await;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{handler}: {method} {uri}");
                    assert_eq!(reply["error"], "no such session", "{handler}");
                }
            }
        }

        let kinds = |state: &Value| -> Vec<String> {
            state["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["kind"].as_str().unwrap().to_owned())
                .collect()
        };
        let uri = format!("/sessions/{SESSION}");
        let (_, owners) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(kinds(&owners), ["user", "system", "assistant"]);
        assert_eq!(
            (
                &owners["session"]["shared"],
                &owners["session"]["shared_by"]
            ),
            (&json!(true), &Value::Null)
        );
        let (_, shown) = call(&theirs, Method::GET, &uri, None).await;
        assert_eq!(kinds(&shown), ["user", "assistant"]);
        assert_eq!(shown["session"]["shared_by"], "Test");
        let mut stream = EventStream::open(&theirs, "", &[]).await;
        let state = stream.next().await.unwrap();
        assert_eq!(kinds(&state.data), ["user", "assistant"]);
        let export = theirs
            .clone()
            .oneshot(
                Request::get(format!("{uri}/export"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let export = export.into_body().collect().await.unwrap().to_bytes();
        let export = std::str::from_utf8(&export).unwrap();
        assert_eq!(export.lines().count(), 3, "{export}");
        assert!(!export.contains(r#""kind":"system""#), "{export}");

        // Nothing started, stored or changed for the owner.
        assert_eq!(h.fake.seen().len(), 1);
        let (_, again) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(again, owners);
    }

    #[tokio::test]
    async fn the_defaults_route_names_the_model_and_provider_a_new_session_gets() {
        let h = harness(vec![]).await;
        let (status, body) = call(&app(&h), Method::GET, "/sessions/defaults", None).await;
        assert_eq!(
            (status, body),
            (
                StatusCode::OK,
                json!({ "model": "vendor/model", "provider": "openrouter" })
            )
        );
    }

    #[tokio::test]
    async fn the_tools_route_lists_each_toolset_with_its_tools_and_whether_they_write() {
        let h = harness(vec![]).await;
        let (status, body) = call(&app(&h), Method::GET, "/tools", None).await;
        assert_eq!(status, StatusCode::OK);
        let sets: Vec<(&str, &str)> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["id"].as_str().unwrap(), s["label"].as_str().unwrap()))
            .collect();
        assert_eq!(
            sets,
            [
                ("history", "History"),
                ("wiki", "Wiki"),
                ("notes", "Notes"),
                ("files", "Files"),
                ("shell", "Shell"),
                ("agents", "Agents"),
                ("wake", "Wake"),
                ("context", "Context"),
                ("web", "Web"),
                ("llm", "LLM"),
                ("python", "Python"),
                ("terminal", "Terminal"),
                ("tasks", "Tasks"),
                ("rules", "Rules"),
                ("user", "User"),
                ("hirer", "Hirer"),
                ("tickets", "Tickets")
            ]
        );
        let needs: Vec<(bool, bool, bool)> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["needs_folder"].as_bool().unwrap(),
                    s["hirers_only"].as_bool().unwrap(),
                    s["directors_only"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            needs,
            [
                (false, false, false),
                (false, false, false),
                (false, false, true),
                (true, false, false),
                (true, false, false),
                (false, true, false),
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (false, false, false),
                (true, false, false),
                (true, false, false),
                // tasks
                (false, false, false),
                // rules
                (false, false, true),
                // user
                (false, false, true),
                // hirer, for hires alone (`hired_only`)
                (false, false, false),
                // tickets
                (false, true, false)
            ]
        );
        let tools: Vec<&Value> = body
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["tools"].as_array().unwrap())
            .collect();
        let summary: Vec<(&str, bool)> = tools
            .iter()
            .map(|t| (t["name"].as_str().unwrap(), t["writes"].as_bool().unwrap()))
            .collect();
        assert_eq!(
            summary,
            [
                ("history_search", false),
                ("history_read", false),
                ("wiki_list", false),
                ("wiki_read", false),
                ("wiki_search", false),
                ("wiki_find", false),
                ("wiki_write", true),
                ("wiki_edit", true),
                ("wiki_delete", true),
                ("notes_read", false),
                ("notes_find", false),
                ("notes_write", true),
                ("notes_edit", true),
                ("files_list", false),
                ("files_read", false),
                ("files_search", false),
                ("files_write", true),
                ("files_edit", true),
                ("shell_run", true),
                ("shell_start", true),
                ("shell_stop", true),
                ("agents_delegate", true),
                ("agents_overview", false),
                ("agents_decide", true),
                ("wake_after", true),
                ("context_compact", false),
                ("web_search", false),
                ("web_fetch", false),
                ("llm_map", true),
                ("python_run", true),
                ("terminal_send", true),
                ("tasks_update", true),
                ("rules_set", true),
                ("user_tell", true),
                ("hirer_ask", true),
                ("tickets_add", true)
            ]
        );
        assert_eq!(body[3]["tools"].as_array().unwrap().len(), 5);
        assert!(
            tools
                .iter()
                .all(|t| !t["summary"].as_str().unwrap().is_empty())
        );
    }

    #[tokio::test]
    async fn a_decision_takes_only_json_with_exactly_its_fields() {
        let h = harness(vec![]).await;
        wait_on(&h, SESSION, "a").await;
        let app = app(&h);
        for body in [
            json!({ "call_id": "a" }),
            json!({ "allow": true }),
            json!({ "call_id": "a", "allow": true, "extra": 1 }),
            json!({ "call_id": "a", "allow": "yes" }),
        ] {
            let (status, _) = call(
                &app,
                Method::POST,
                &decision_uri(SESSION),
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        }
        let request = Request::builder()
            .method(Method::POST)
            .uri(decision_uri(SESSION))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("call_id=a&allow=true"))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));
    }

    // Foremen and budgets.
}
