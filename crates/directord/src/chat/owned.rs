//! A chat the signed-in account owns, as a value only the ownership check makes
//! (`plans/ownership-by-type.md`).
//!
//! Every `Chat` method a route calls for one chat takes a `&Mine`, so a route can't reach a chat
//! without the check: it takes `Mine` as an extractor, which reads the path's `id`. The fields are
//! private to this file, which is what keeps anything else in `chat/` from making one.

use std::ops::Deref;
use std::sync::Arc;

use axum::extract::{FromRequestParts, RawPathParams};
use axum::http::request::Parts;

use super::{Chat, SessionError};
use crate::auth::UserId;
use crate::sessions::{self, Session};

/// `user`'s chat, as it was when the check read it.
#[derive(Debug)]
pub struct Mine {
    user: UserId,
    session: Session,
}

impl Mine {
    pub fn id(&self) -> i64 {
        self.session.id
    }

    pub fn user(&self) -> UserId {
        self.user
    }

    pub fn into_session(self) -> Session {
        self.session
    }
}

impl Deref for Mine {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl Chat {
    /// `user`'s session `id`, or `NotFound`, the same for one that is someone else's.
    pub(super) async fn owned(&self, user: UserId, id: i64) -> Result<Mine, SessionError> {
        let session = self
            .db
            .call(move |conn| sessions::get(conn, user, id))
            .await?
            .ok_or(SessionError::NotFound)?;
        Ok(Mine { user, session })
    }
}

/// The path's `id`, checked as `Chat::owned` checks it, for the signed-in account the auth
/// middleware put in the request.
impl FromRequestParts<Arc<Chat>> for Mine {
    type Rejection = SessionError;

    async fn from_request_parts(parts: &mut Parts, chat: &Arc<Chat>) -> Result<Self, SessionError> {
        let user = *parts
            .extensions
            .get::<UserId>()
            .expect("the chat's routes are behind the auth middleware");
        let params = RawPathParams::from_request_parts(parts, chat)
            .await
            .map_err(|_| SessionError::NotFound)?;
        let id = params
            .iter()
            .find_map(|(name, value)| (name == "id").then_some(value))
            .ok_or(SessionError::NotFound)?
            .parse()
            .map_err(|_| SessionError::Invalid("a chat's id is a number".into()))?;
        chat.owned(user, id).await
    }
}
