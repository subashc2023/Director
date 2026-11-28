//! `SessionError`: what a chat request can fail with, and the text and status each gets.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::chat::MAX_USER_CHARS;
use crate::http::{ApiError, ApiErrorBody};
use crate::providers::NotReady;

/// Why a session request was refused. Nothing was stored, except for `Db`, which may have been.
#[derive(Debug)]
pub enum SessionError {
    /// No such session, or it is someone else's.
    NotFound,
    Blank,
    TooLong,
    /// The request names a provider, model, tool or toolset that doesn't exist; the message says
    /// which.
    Invalid(String),
    /// The session's team can't make its provider's calls: no key, or the provider is off or not
    /// the team's to use (providers::NotReady).
    NotConfigured(NotReady),
    /// This session's turn is already running.
    Busy,
    /// The session isn't waiting for a decision on that tool call.
    NotWaiting,
    /// The session is waiting for a decision on a tool call, which must come first.
    AwaitingDecision,
    /// The queued message was already stored by its turn, or taken back.
    NotQueued,
    /// No such job runs in the session.
    NoSuchJob,
    /// A delete stopped the chat's tree, and a turn in it hadn't ended within `DELETE_WAIT`.
    StillStopping,
    /// The session's machine couldn't check its folders: offline, busy, no answer in time, or a
    /// wrong answer. The message says which.
    Machine(String),
    /// The server is shutting down, so no turn starts (`Chat::shutdown`).
    ShuttingDown,
    /// The session's machine is locked, as it last reported: no turn starts until its owner
    /// unlocks it.
    Locked,
    /// The account's chats hold its storage limit or more (`storage::chats_refused`, whose text
    /// it carries): nothing new starts until it deletes some.
    StorageFull(String),
    /// No such file in the session (`GET /api/sessions/:id/files/:file`, or a `keep` id).
    NoSuchFile,
    /// The file store couldn't write or read a file: the server's to fix. Why.
    FileStore(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for SessionError {
    fn from(err: rusqlite::Error) -> Self {
        SessionError::Db(err)
    }
}

impl IntoResponse for SessionError {
    fn into_response(self) -> Response {
        match self.status_and_message() {
            Ok((status, message)) => {
                (status, Json(ApiErrorBody { error: message })).into_response()
            }
            Err(err) => ApiError::from(err).into_response(),
        }
    }
}

impl SessionError {
    /// What a client is told, with its status; a database error is the server's (`ApiError`).
    pub(super) fn status_and_message(self) -> rusqlite::Result<(StatusCode, String)> {
        Ok(match self {
            SessionError::NotFound => (StatusCode::NOT_FOUND, "no such session".to_owned()),
            SessionError::Blank => (StatusCode::BAD_REQUEST, "text must not be blank".to_owned()),
            SessionError::TooLong => (
                StatusCode::BAD_REQUEST,
                format!("text must be at most {MAX_USER_CHARS} characters"),
            ),
            SessionError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            SessionError::NotConfigured(why) => (StatusCode::SERVICE_UNAVAILABLE, why.to_string()),
            SessionError::Busy => (
                StatusCode::CONFLICT,
                "this chat is still working on the previous message".to_owned(),
            ),
            SessionError::NotWaiting => (
                StatusCode::CONFLICT,
                "the session isn't waiting for a decision on that tool call".to_owned(),
            ),
            SessionError::AwaitingDecision => (
                StatusCode::CONFLICT,
                "a tool call is waiting for your decision; allow or deny it first".to_owned(),
            ),
            SessionError::NotQueued => (
                StatusCode::NOT_FOUND,
                "that message isn't queued any more: its turn took it, or it was taken back"
                    .to_owned(),
            ),
            SessionError::NoSuchJob => (
                StatusCode::NOT_FOUND,
                "no such job runs in this chat: it ended, or never ran here".to_owned(),
            ),
            SessionError::StillStopping => (
                StatusCode::CONFLICT,
                "it's still stopping; delete it again in a moment".to_owned(),
            ),
            SessionError::Machine(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
            SessionError::ShuttingDown => (
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is shutting down; send it again once it's back".to_owned(),
            ),
            SessionError::Locked => (
                StatusCode::LOCKED,
                "this chat's machine is locked; unlock it with your passkey, then send again"
                    .to_owned(),
            ),
            // Not 507: the account's to fix, and the `load` line counts 5xx as the server's.
            SessionError::StorageFull(message) => (StatusCode::CONFLICT, message),
            SessionError::NoSuchFile => (
                StatusCode::NOT_FOUND,
                "no such file in this chat".to_owned(),
            ),
            SessionError::FileStore(why) => (StatusCode::INTERNAL_SERVER_ERROR, why),
            SessionError::Db(err) => return Err(err),
        })
    }
}

/// What a check that refused an agent's tool call tells the model: what a client would be told.
/// A database error isn't the model's to read: the turn stops on it.
pub(super) fn told(err: SessionError) -> rusqlite::Result<String> {
    err.status_and_message().map(|(_, message)| message)
}

/// `version_of` or `entry_id` names no user message of the session.
pub(super) fn no_such_message(entry: i64) -> SessionError {
    SessionError::Invalid(format!("no user message {entry} in this session"))
}

/// The text of a first or later message, checked; it may be blank when the message has files.
/// Doesn't change it: it is stored as written.
pub(super) fn check_text(text: &str, has_files: bool) -> Result<(), SessionError> {
    if text.trim().is_empty() && !has_files {
        return Err(SessionError::Blank);
    }
    if text.chars().count() > MAX_USER_CHARS {
        return Err(SessionError::TooLong);
    }
    Ok(())
}
