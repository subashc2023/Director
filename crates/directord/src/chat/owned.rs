//! A chat the signed-in account owns, as a value only the ownership check makes
//! (`plans/ownership-by-type.md`), and a chat it may read, its own or one shared with it
//! (`plans/chat-sharing.md`).
//!
//! Every `Chat` method a route calls for one chat takes a `Mine` or a `Readable`, so a route can't
//! reach a chat without the check: it takes one as an extractor, which reads the path's `id`. The
//! fields are private to this file, which is what keeps anything else in `chat/` from making one.
//! A `Mine` is a `Readable`, never the other way: a route that writes takes a `Mine`.

use std::ops::Deref;
use std::sync::Arc;

use axum::extract::{FromRequestParts, RawPathParams};
use axum::http::request::Parts;

use super::{Chat, SessionError};
use crate::auth::UserId;
use crate::chat_store::Reader;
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

/// A chat `user` may read, as it was when the check read it: their own, or one shared with a team
/// they may use, whose `Session` then leaves out the owner's tool settings and names who shared it
/// (`sessions::shared_with`).
#[derive(Debug)]
pub struct Readable {
    user: UserId,
    session: Session,
    reader: Reader,
}

impl Readable {
    pub fn id(&self) -> i64 {
        self.session.id
    }

    /// The account reading it, which owns it only when `reader` is `Owner`.
    pub fn user(&self) -> UserId {
        self.user
    }

    pub fn reader(&self) -> Reader {
        self.reader
    }

    pub fn into_session(self) -> Session {
        self.session
    }
}

impl Deref for Readable {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl From<Mine> for Readable {
    fn from(mine: Mine) -> Self {
        Readable {
            user: mine.user,
            session: mine.session,
            reader: Reader::Owner,
        }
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

    /// Session `id` as `user` may read it: their own, or one shared with them. `NotFound`
    /// otherwise, the same as a missing one.
    pub(super) async fn readable(&self, user: UserId, id: i64) -> Result<Readable, SessionError> {
        let (session, reader) =
            self.db
                .call(move |conn| match sessions::get(conn, user, id)? {
                    Some(session) => Ok(Some((session, Reader::Owner))),
                    None => Ok(sessions::shared_with(conn, user, id)?
                        .map(|session| (session, Reader::Viewer))),
                })
                .await?
                .ok_or(SessionError::NotFound)?;
        Ok(Readable {
            user,
            session,
            reader,
        })
    }
}

/// The signed-in account the auth middleware put in the request, and the path's `id`.
async fn path_chat(parts: &mut Parts, chat: &Arc<Chat>) -> Result<(UserId, i64), SessionError> {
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
    Ok((user, id))
}

/// The path's `id`, checked as `Chat::owned` checks it, for the signed-in account the auth
/// middleware put in the request.
impl FromRequestParts<Arc<Chat>> for Mine {
    type Rejection = SessionError;

    async fn from_request_parts(parts: &mut Parts, chat: &Arc<Chat>) -> Result<Self, SessionError> {
        let (user, id) = path_chat(parts, chat).await?;
        chat.owned(user, id).await
    }
}

/// The path's `id`, checked as `Chat::readable` checks it.
impl FromRequestParts<Arc<Chat>> for Readable {
    type Rejection = SessionError;

    async fn from_request_parts(parts: &mut Parts, chat: &Arc<Chat>) -> Result<Self, SessionError> {
        let (user, id) = path_chat(parts, chat).await?;
        chat.readable(user, id).await
    }
}
