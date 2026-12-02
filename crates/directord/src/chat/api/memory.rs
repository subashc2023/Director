//! Memory's routes (`plans/memory-from-chats.md`): how it stands for Settings, and Remember past
//! chats. Turning it on and off is a Director setting (`director::DirectorUpdate::memory`).

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};

use crate::auth::UserId;
use crate::chat::Chat;
use crate::http::ApiError;
use crate::memory::{self, MemoryStatus};
use crate::teams;

pub(super) fn routes() -> Router<Arc<Chat>> {
    Router::new()
        .route("/memory", get(show))
        .route("/memory/past", post(remember_past))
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

/// `user`'s memory, with the fast tier's part; 404 for an account without a personal team.
async fn status(chat: &Chat, user: UserId) -> Result<Json<MemoryStatus>, ApiError> {
    let found = chat
        .db
        .call(move |conn| match teams::personal(conn, user)? {
            Some(team) => Ok(Some((team, memory::status(conn, user, team.id)?))),
            None => Ok(None),
        })
        .await?;
    let Some((team, mut status)) = found else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "the account has no personal team",
        ));
    };
    match chat.fast_route(user, team).await? {
        Ok((_, model)) => status.model = Some(model),
        Err(why) => status.problem = Some(why),
    }
    Ok(Json(status))
}
