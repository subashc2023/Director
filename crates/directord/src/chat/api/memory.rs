//! Memory's routes (`plans/memory-from-chats.md`): how it stands for Settings, Remember past
//! chats, and imports from machines' Claude Code and Codex sessions. Turning it on and off is a
//! Director setting (`director::DirectorUpdate::memory`).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::{Value, json};

use crate::auth::UserId;
use crate::chat::Chat;
use crate::chat_completions::CallOptions;
use crate::chat_store;
use crate::director;
use crate::http::ApiError;
use crate::memory::import::{self, MachineSessions, NewImport};
use crate::memory::{self, MemoryStatus};
use crate::sessions::{self, Owner};
use crate::teams::{self, Team};

pub(super) fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/memory", get(show))
        .route("/memory/past", post(remember_past))
        .route("/memory/machines", get(machine_sessions))
        .route("/memory/imports", post(start_import))
}

/// The signed-in account's memory: on or off, the fast tier it runs on or why it can't, its
/// pages, the chats from before it, this month's cost and the newest run's problem.
async fn show(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<MemoryStatus>, ApiError> {
    status(&chat, user).await
}

/// Lets the chats from before memory be read, starting now; answers as `show` does.
async fn remember_past(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<MemoryStatus>, ApiError> {
    chat.db
        .call(move |conn| memory::remember_past(conn, user))
        .await?;
    chat.memory_due();
    status(&chat, user).await
}

/// Each of the account's machines with the Claude Code and Codex sessions it could import, and
/// about what the new ones would cost.
async fn machine_sessions(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<MachineSessions>>, ApiError> {
    let team = personal(&chat, user).await?;
    Ok(Json(chat.machine_sessions(user, team).await?))
}

/// Starts an import from the account's machine: a chat of its own, on the account's fast tier,
/// with `budget` to spend. 201 with its chat. 400: a budget of $0 or less, or a fast tier that
/// can't run it; 404: no such machine; 409: an import from it is going.
async fn start_import(
    State(chat): State<Arc<Chat>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<NewImport>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    sessions::check_budget(input.budget)
        .map_err(|_| ApiError::bad_request("budget must be more than 0"))?;
    let Some(machine) = chat.env.machines.find(user, input.machine).await? else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such machine"));
    };
    let team = personal(&chat, user).await?;
    let (route, model) = chat
        .fast_route(user, team)
        .await?
        .map_err(|why| ApiError::bad_request(format!("memory runs on your fast tier: {why}")))?;
    let (machine, name) = (machine.id, machine.name.clone());
    let budget = input.budget;
    let made = chat
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            if import::going(&tx, machine)?.is_some() {
                return Ok(None);
            }
            let tools = director::tools(&tx, user)?;
            let owner = Owner { user, team };
            let title = import::title(&name);
            let options = CallOptions::default();
            let made = sessions::create(
                &tx,
                owner,
                &title,
                &model,
                &tools,
                route.provider.id,
                options,
            )?;
            sessions::make_director(&tx, user, made.id)?;
            tx.execute(
                "UPDATE chat_sessions SET budget_nanos = ?2 WHERE id = ?1",
                rusqlite::params![made.id, budget.nanos()],
            )?;
            import::start(&tx, made.id, machine)?;
            let notice = format!(
                "Reading the Claude Code and Codex sessions on {name} into memory, on your fast \
                 tier, {model}."
            );
            chat_store::insert_notice(&tx, made.id, &notice)?;
            tx.commit()?;
            Ok(Some(made.id))
        })
        .await?;
    let Some(session) = made else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "an import from that machine is going",
        ));
    };
    chat.list_changed();
    chat.memory_due();
    Ok((StatusCode::CREATED, Json(json!({ "session": session }))))
}

/// `user`'s memory, with the fast tier's part; 404 for an account without a personal team.
async fn status(chat: &Chat, user: UserId) -> Result<Json<MemoryStatus>, ApiError> {
    let team = personal(chat, user).await?;
    let mut status = chat
        .db
        .call(move |conn| memory::status(conn, user, team.id))
        .await?;
    match chat.fast_route(user, team).await? {
        Ok((_, model)) => status.model = Some(model),
        Err(why) => status.problem = Some(why),
    }
    Ok(Json(status))
}

/// `user`'s personal team; 404 for an account without one.
async fn personal(chat: &Chat, user: UserId) -> Result<Team, ApiError> {
    chat.db
        .call(move |conn| teams::personal(conn, user))
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the account has no personal team"))
}
