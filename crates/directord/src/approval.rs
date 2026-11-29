//! Sign-in requests (`plans/sign-in-anywhere.md`, piece 4): a browser whose password checked out
//! but that can't reach one of the account's passkeys asks to be let in, shows a two-digit
//! number, and waits. A full login of the account picks that number among three and taps a
//! trusted passkey, and the waiting browser gets a limited login (`auth::LoginHow::Device`). The
//! wrong number, or Deny, ends the request and counts as a failed sign-in.
//!
//! By email (piece 5), on a server that sends mail: the account gets a link that works once, and
//! whoever opens it picks the number among three; opened in the browser that's waiting, which a
//! cookie marks, it needs no number and signs that browser in (`auth::LoginHow::Email`). At most
//! 5 such emails per account an hour.
//!
//! Requests live in memory, at most 3 waiting per account and 1024 in all, for 15 minutes each;
//! a restart drops them. Approvers hear of them on `GET /api/me/events`, a stream that checks its
//! login is still signed in and full whenever it sends.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use futures_util::stream;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use ts_rs::TS;
use webauthn_rs::prelude::PublicKeyCredential;

use crate::auth::{self, Auth, Caller, LoginHow, UserId};
use crate::device;
use crate::http::ApiError;
use crate::passkeys;
use crate::poison::exit_on_poison;

/// How long a request waits for its approval.
const LASTS: Duration = Duration::from_secs(15 * 60);
/// Requests one account may have waiting: a fourth is refused rather than replacing one, so
/// someone with the password can't keep cancelling yours.
const MAX_WAITING_PER_ACCOUNT: usize = 3;
/// Requests waiting at once on the server.
const MAX_WAITING: usize = 1024;
/// How long one `wait` holds before answering that the request still waits.
const WAIT_UP_TO: Duration = Duration::from_secs(25);
/// Sign-in emails one account may be sent in an hour.
const MAX_EMAILS_PER_HOUR: usize = 5;
/// The cookie that marks the browser waiting for an email's approval (`Auth::wait_cookie`). Over
/// https it's `__Host-` prefixed, so no other subdomain can set it in that browser.
pub const WAIT_COOKIE: &str = "director_wait";
pub const WAIT_COOKIE_SECURE: &str = "__Host-director_wait";
/// How long since a full login was last used for it to count as one that may approve.
const APPROVERS_SEEN_DAYS: u32 = 30;
const EVENTS_KEEPALIVE: Duration = Duration::from_secs(15);
/// After this, `/api/me/events` sends `renew` and ends, and the page opens it again.
const EVENTS_LIFETIME: Duration = Duration::from_secs(15 * 60);
/// How often an open `/api/me/events` checks its login when nothing else happens.
const RECHECK: Duration = Duration::from_secs(60);

/// How a sign-in asks to be approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// By another of the account's logins, signed in with a passkey.
    Device,
    /// By a link in an email to the account.
    Email,
}

/// `POST /api/auth/signin/approval`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct AskApproval {
    /// `SignInAnswer::Passkey`'s `attempt`, which this uses up.
    pub attempt: String,
    pub by: By,
}

/// The answer to `AskApproval`.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct AskedApproval {
    /// For `POST /api/auth/signin/approval/wait`, within 15 minutes: the secret that collects
    /// the login, which approvers never see (they name the request by `SignInRequest::id`).
    pub request: String,
    /// What the approver picks: show it.
    pub number: u8,
}

/// `POST /api/auth/signin/approval/wait`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct WaitApproval {
    /// `AskedApproval::request`.
    pub request: String,
}

/// A request waiting for approval, as the account's full logins see it.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct SignInRequest {
    pub id: String,
    /// The device asking: "iPhone · Safari". `None`: unknown.
    pub device: Option<String>,
    /// The address it asks from, behind the server's proxy. `None` without a public URL.
    pub address: Option<String>,
    /// The waiting device's number and two others, in no order.
    pub numbers: [u8; 3],
    /// How long it has waited.
    pub waited_secs: u64,
}

/// `POST /api/me/signin-requests/:id/approve`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ApproveSignIn {
    /// The number the approver picked.
    pub number: u8,
    /// A tap of one of the account's trusted passkeys (`passkeys::PasskeyCheck`).
    pub check: String,
    #[ts(type = "AuthenticationResponseJSON")]
    pub credential: PublicKeyCredential,
}

/// `POST /api/auth/approve/look`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct LookLink {
    /// The token in the email's link, after its `#`.
    pub token: String,
}

/// A request, as its email's link shows it.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct LinkedRequest {
    /// The device asking: "iPhone · Safari". `None`: unknown.
    pub device: Option<String>,
    /// The address it asks from. `None` without a public URL.
    pub address: Option<String>,
    /// Its number and two others, in no order.
    pub numbers: [u8; 3],
    /// This is the browser that asked: Approve needs no number.
    pub same_browser: bool,
}

/// `POST /api/auth/approve`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ApproveLink {
    pub token: String,
    /// The number picked; none needed in the browser that asked.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub number: Option<u8>,
}

/// The answer to `ApproveLink`.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct ApprovedLink {
    /// This browser, the one that asked, is signed in now. Otherwise the asking browser signs
    /// in as its wait ends.
    pub signed_in: bool,
}

/// The requests waiting, and who to tell when they change.
pub struct Requests {
    waiting: Mutex<HashMap<String, Request>>,
    /// When each account was last sent sign-in emails, within the hour.
    emails: Mutex<HashMap<i64, Vec<Instant>>>,
    /// The account whose requests changed, for `/api/me/events`.
    changed: broadcast::Sender<UserId>,
    /// Set at shutdown: waits answer at once, and event streams end.
    closed: watch::Sender<bool>,
}

struct Request {
    user: UserId,
    by: By,
    /// The SHA-256 of the secret its waiting browser collects the login with.
    secret: String,
    number: u8,
    numbers: [u8; 3],
    device: Option<String>,
    address: Option<String>,
    made: Instant,
    outcome: watch::Sender<Outcome>,
    /// By email: the SHA-256 of its link's token, and of the cookie that marks the browser that
    /// asked.
    link: Option<String>,
    browser: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Waiting,
    Approved,
    Denied,
}

/// What a `wait` found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Waited {
    /// Approved: the waiting browser signs in, once.
    Approved(UserId, By),
    /// Still waiting, after up to the time asked.
    Waiting,
    /// Denied, expired, already collected, or never there.
    Gone,
}

/// An approver's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Approve(u8),
    Deny,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            waiting: Mutex::new(HashMap::new()),
            emails: Mutex::new(HashMap::new()),
            changed: broadcast::channel(64).0,
            closed: watch::channel(false).0,
        }
    }
}

impl Requests {
    /// Ends the waits and event streams, at shutdown.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    /// Opens a request by `user`'s browser on `device` at `address`, approved `by`: its id and the
    /// number it shows. 429 with 3 of theirs waiting; 503 with `MAX_WAITING` in all.
    fn open(
        &self,
        user: UserId,
        by: By,
        (device, address): (Option<String>, Option<String>),
        (link, browser): (Option<String>, Option<String>),
        now: Instant,
    ) -> Result<(String, String, u8), ApiError> {
        let mut waiting = self.lock();
        waiting.retain(|_, request| now.duration_since(request.made) < LASTS);
        let theirs = waiting
            .values()
            .filter(|request| request.user == user && request.outcome() == Outcome::Waiting)
            .count();
        if theirs >= MAX_WAITING_PER_ACCOUNT {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too many sign-in requests are waiting; someone may have your password",
            ));
        }
        if waiting.len() >= MAX_WAITING {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many sign-in requests are waiting; try again in a few minutes",
            ));
        }
        let (id, _) = auth::new_token()?;
        let (secret, secret_hash) = auth::new_token()?;
        let (number, numbers) = numbers()?;
        waiting.insert(
            id.clone(),
            Request {
                user,
                by,
                secret: secret_hash,
                number,
                numbers,
                device,
                address,
                made: now,
                outcome: watch::channel(Outcome::Waiting).0,
                link,
                browser,
            },
        );
        drop(waiting);
        let _ = self.changed.send(user);
        Ok((id, secret, number))
    }

    /// Ends `user`'s requests waiting, or only those by email: after a password change or reset,
    /// whoever started them may have used the old password, and after email is turned off,
    /// none by email should go on. Their waiting browsers hear they're gone.
    pub(crate) fn forget_user(&self, user: UserId, only_email: bool) {
        let mut waiting = self.lock();
        waiting.retain(|_, request| {
            let ends = request.user == user && (!only_email || request.by == By::Email);
            if ends {
                request.outcome.send_replace(Outcome::Denied);
            }
            !ends
        });
        drop(waiting);
        let _ = self.changed.send(user);
    }

    /// Approves request `id` from the browser that asked, through its email's link, and collects
    /// it in the same step, so no other wait can: its owner, and how it was asked.
    fn approve_here(&self, id: &str, now: Instant) -> Option<(UserId, By)> {
        let mut waiting = self.lock();
        let request = waiting.get(id).filter(|request| {
            request.outcome() == Outcome::Waiting && now.duration_since(request.made) < LASTS
        })?;
        request.outcome.send_replace(Outcome::Approved);
        let request = waiting.remove(id).expect("just found");
        drop(waiting);
        let _ = self.changed.send(request.user);
        Some((request.user, request.by))
    }

    /// `user`'s requests waiting at `now`, oldest first.
    fn pending(&self, user: UserId, now: Instant) -> Vec<SignInRequest> {
        let waiting = self.lock();
        let mut theirs: Vec<(&String, &Request)> = waiting
            .iter()
            .filter(|(_, request)| {
                request.user == user
                    && request.outcome() == Outcome::Waiting
                    && now.duration_since(request.made) < LASTS
            })
            .collect();
        theirs.sort_by_key(|(_, request)| request.made);
        theirs
            .into_iter()
            .map(|(id, request)| SignInRequest {
                id: id.clone(),
                device: request.device.clone(),
                address: request.address.clone(),
                numbers: request.numbers,
                waited_secs: now.duration_since(request.made).as_secs(),
            })
            .collect()
    }

    /// `user`'s answer to their request `id`: whether it's approved. The wrong number denies it,
    /// as Deny does. 404 for a request that isn't theirs or no longer waits.
    fn decide(
        &self,
        user: UserId,
        id: &str,
        decision: Decision,
        now: Instant,
    ) -> Result<bool, ApiError> {
        let mut waiting = self.lock();
        let request = waiting
            .get(id)
            .filter(|request| {
                request.user == user
                    && request.outcome() == Outcome::Waiting
                    && now.duration_since(request.made) < LASTS
            })
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such sign-in request"))?;
        let approved = decision == Decision::Approve(request.number);
        if approved {
            request.outcome.send_replace(Outcome::Approved);
        } else {
            request.outcome.send_replace(Outcome::Denied);
            waiting.remove(id);
        }
        drop(waiting);
        let _ = self.changed.send(user);
        Ok(approved)
    }

    /// Counts a sign-in email to `user` at `now`: 429 past `MAX_EMAILS_PER_HOUR` in the hour.
    fn take_email(&self, user: UserId, now: Instant) -> Result<(), ApiError> {
        let mut emails = self
            .emails
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the sign-in emails lock"));
        let hour = Duration::from_secs(60 * 60);
        emails.retain(|_, sent| {
            sent.retain(|at| now.duration_since(*at) < hour);
            !sent.is_empty()
        });
        let sent = emails.entry(user.0).or_default();
        if sent.len() >= MAX_EMAILS_PER_HOUR {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "5 sign-in emails went out this hour; try again later",
            ));
        }
        sent.push(now);
        Ok(())
    }

    /// The waiting request whose link's token hashes to `link`: its id, owner, and how it shows.
    fn by_link(
        &self,
        link: &str,
        now: Instant,
    ) -> Option<(String, UserId, SignInRequest, Option<String>)> {
        let waiting = self.lock();
        let (id, request) = waiting.iter().find(|(_, request)| {
            request.link.as_deref() == Some(link)
                && request.outcome() == Outcome::Waiting
                && now.duration_since(request.made) < LASTS
        })?;
        let shown = SignInRequest {
            id: id.clone(),
            device: request.device.clone(),
            address: request.address.clone(),
            numbers: request.numbers,
            waited_secs: now.duration_since(request.made).as_secs(),
        };
        Some((id.clone(), request.user, shown, request.browser.clone()))
    }

    /// Ends a request whose email couldn't be sent.
    fn drop_request(&self, id: &str) {
        self.lock().remove(id);
    }

    /// Waits up to `up_to` for the request `secret` collects to be decided. An approval is
    /// collected once.
    pub(crate) async fn wait(&self, secret: &str, up_to: Duration) -> Waited {
        let secret = auth::hash_token(secret);
        let deadline = tokio::time::Instant::now() + up_to;
        let mut closed = self.closed.subscribe();
        loop {
            let mut outcome = {
                let mut waiting = self.lock();
                let Some(id) = waiting
                    .iter()
                    .find(|(_, request)| request.secret == secret)
                    .map(|(id, _)| id.clone())
                else {
                    return Waited::Gone;
                };
                let id = id.as_str();
                let request = &waiting[id];
                if request.made.elapsed() >= LASTS {
                    waiting.remove(id);
                    return Waited::Gone;
                }
                match request.outcome() {
                    Outcome::Approved => {
                        let request = waiting.remove(id).expect("just found");
                        drop(waiting);
                        let _ = self.changed.send(request.user);
                        return Waited::Approved(request.user, request.by);
                    }
                    Outcome::Denied => return Waited::Gone,
                    Outcome::Waiting => request.outcome.subscribe(),
                }
            };
            tokio::select! {
                changed = outcome.changed() => {
                    if changed.is_err() {
                        return Waited::Gone;
                    }
                }
                () = tokio::time::sleep_until(deadline) => return Waited::Waiting,
                _ = closed.wait_for(|closed| *closed) => return Waited::Waiting,
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Request>> {
        self.waiting
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the sign-in requests lock"))
    }
}

impl Request {
    fn outcome(&self) -> Outcome {
        *self.outcome.borrow()
    }
}

/// A request's number, 10 to 99, and it with two others, all different, the right one at a
/// random place among them, so an approver has to look at the waiting screen.
fn numbers() -> Result<(u8, [u8; 3]), ApiError> {
    let mut picked: Vec<u8> = Vec::with_capacity(3);
    while picked.len() < 3 {
        let number = 10 + (random_u32()? % 90) as u8;
        if !picked.contains(&number) {
            picked.push(number);
        }
    }
    let right = picked[(random_u32()? % 3) as usize];
    Ok((right, [picked[0], picked[1], picked[2]]))
}

/// Four bytes from the OS generator. Taken modulo 90 or 3, the bias is under one in 47 million.
fn random_u32() -> Result<u32, ApiError> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|err| {
        tracing::error!(error = %err, "the OS random generator failed");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })?;
    Ok(u32::from_le_bytes(bytes))
}

/// Whether `user` has a full login used in the last 30 days, which may approve a sign-in.
pub fn may_approve(conn: &Connection, user: UserId) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM logins
                 WHERE user_id = ?1
                     AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     AND last_seen_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now',
                         '-{APPROVERS_SEEN_DAYS} days')
                     AND NOT {limited})",
            limited = auth::LOGIN_LIMITED
        ),
        [user.0],
        |row| row.get(0),
    )
}

/// Whether `login` is still signed in and full.
fn still_full(conn: &Connection, login: i64) -> rusqlite::Result<bool> {
    let full: Option<bool> = conn
        .query_row(
            &format!(
                "SELECT NOT {limited} FROM logins
                 WHERE id = ?1 AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                limited = auth::LOGIN_LIMITED
            ),
            [login],
            |row| row.get(0),
        )
        .optional()?;
    Ok(full == Some(true))
}

pub fn routes() -> Router<Arc<Auth>> {
    Router::new()
        .route("/auth/signin/approval", post(ask))
        .route("/auth/signin/approval/wait", post(wait))
        .route("/auth/approve/look", post(look))
        .route("/auth/approve", post(approve_link))
        .route("/me/email-sign-in", put(set_email_sign_in))
        .route("/me/signin-requests", get(list))
        .route("/me/signin-requests/{id}/approve", post(approve))
        .route("/me/signin-requests/{id}/deny", post(deny))
        .route("/me/events", get(events))
}

/// `POST /api/auth/signin/approval`: asks to be let in, in place of the passkey. 201 with the
/// request and its number. 401 for an unknown or expired attempt; 409 when no full login may
/// approve (the attempt then still works with a passkey); 429 with 3 waiting. Public, and
/// limited per address as sign-in is.
async fn ask(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<AskApproval>,
) -> Result<Response, ApiError> {
    let user = auth
        .passkeys()
        .attempt_user(&input.attempt)
        .ok_or_else(passkeys::sign_in_refused)?;
    // Checked before the attempt is used, so a refusal leaves the passkey to try.
    let to = match input.by {
        By::Device => {
            if !auth.db().call(move |conn| may_approve(conn, user)).await? {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "no signed-in device can approve; use your passkey, or sign in another way",
                ));
            }
            None
        }
        By::Email => {
            if auth.mailer().is_none() {
                return Err(ApiError::bad_request("this server doesn't send email"));
            }
            let (email, on) = auth
                .db()
                .call(move |conn| {
                    conn.query_row(
                        "SELECT email, email_sign_in FROM users WHERE id = ?1",
                        [user.0],
                        |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                    )
                })
                .await?;
            if !on {
                return Err(ApiError::bad_request(
                    "this account doesn't sign in by email",
                ));
            }
            auth.requests().take_email(user, Instant::now())?;
            Some(email)
        }
    };
    let user = auth
        .passkeys()
        .take_attempt(&input.attempt)
        .ok_or_else(passkeys::sign_in_refused)?;
    let device = auth::user_agent(&headers)
        .as_deref()
        .and_then(device::label);
    let address = auth.client_address(&headers);
    let (link, browser) = match &to {
        Some(_) => (Some(auth::new_token()?), Some(auth::new_token()?)),
        None => (None, None),
    };
    let hashes = (
        link.as_ref().map(|(_, hash)| hash.clone()),
        browser.as_ref().map(|(_, hash)| hash.clone()),
    );
    let (request, secret, number) = auth.requests().open(
        user,
        input.by,
        (device.clone(), address.clone()),
        hashes,
        Instant::now(),
    )?;
    let asked = Json(AskedApproval {
        request: secret,
        number,
    });
    let (Some(to), Some((link, _)), Some((browser, _))) = (to, link, browser) else {
        return Ok((StatusCode::CREATED, asked).into_response());
    };
    let mailer = auth.mailer().expect("checked above");
    let body = sign_in_email(
        device.as_deref(),
        address.as_deref(),
        &mailer.link(&format!("/approve#{link}")),
    );
    // Why it failed is in the log (`Mailer::send`), not for a caller who isn't signed in.
    if mailer
        .send(&to, "Sign in to Director?", body)
        .await
        .is_err()
    {
        auth.requests().drop_request(&request);
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the email wasn't sent; use another way in",
        ));
    }
    let cookie = [(header::SET_COOKIE, auth.wait_cookie(&browser))];
    Ok((StatusCode::CREATED, cookie, asked).into_response())
}

/// The email that approves a sign-in: who's asking, and the link.
fn sign_in_email(device: Option<&str>, address: Option<&str>, link: &str) -> String {
    let from = address
        .map(|address| format!(" from {address}"))
        .unwrap_or_default();
    format!(
        "Someone with your password is signing in to Director on {device}{from}.\n\n\
         If it's you, open this link and pick the number that screen shows:\n{link}\n\n\
         It works once, within 15 minutes.\n\n\
         If it's not you, someone has your password: change it in Settings, Security.\n",
        device = device.unwrap_or("an unknown device"),
    )
}

/// `POST /api/auth/approve/look`: the request an email's link names, to show before approving.
/// 404 when it's used, expired or unknown. Public, and limited per address: it tests a token.
async fn look(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<LookLink>,
) -> Result<Json<LinkedRequest>, ApiError> {
    let link = auth::hash_token(&input.token);
    let (_, _, shown, browser) = auth
        .requests()
        .by_link(&link, Instant::now())
        .ok_or_else(link_gone)?;
    Ok(Json(LinkedRequest {
        device: shown.device,
        address: shown.address,
        numbers: shown.numbers,
        same_browser: same_browser(&headers, auth.wait_cookie_name(), browser.as_deref()),
    }))
}

/// `POST /api/auth/approve`: approves the request an email's link names, once. In the browser
/// that asked, with no number, and signs it in; elsewhere, with its number, and the asking
/// browser signs in as its wait ends. The wrong number ends the request as a failed sign-in: 400.
/// 404 when it's used, expired or unknown. Public, and limited per address.
async fn approve_link(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<ApproveLink>,
) -> Result<Response, ApiError> {
    let link = auth::hash_token(&input.token);
    let now = Instant::now();
    let (id, user, _, browser) = auth.requests().by_link(&link, now).ok_or_else(link_gone)?;
    let here = same_browser(&headers, auth.wait_cookie_name(), browser.as_deref());
    if here {
        // This browser asked: it signs in now, whether or not its waiting tab is still open, and
        // no other wait can collect it first.
        let (user, by) = auth
            .requests()
            .approve_here(&id, now)
            .ok_or_else(link_gone)?;
        let (cookie, _) = sign_in_approved(&auth, &headers, user, by).await?;
        return Ok((cookie, Json(ApprovedLink { signed_in: true })).into_response());
    }
    let Some(number) = input.number else {
        return Err(ApiError::bad_request(
            "pick the number the other screen shows",
        ));
    };
    if !auth
        .requests()
        .decide(user, &id, Decision::Approve(number), now)?
    {
        auth.record_failure_for(user).await?;
        return Err(ApiError::bad_request(
            "that's not its number, so the request is ended",
        ));
    }
    Ok(Json(ApprovedLink { signed_in: false }).into_response())
}

fn link_gone() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "this link was used, or is over 15 minutes old",
    )
}

/// Whether the request carries the cookie `name` whose SHA-256 is `browser`: the browser that
/// asked.
fn same_browser(headers: &HeaderMap, name: &str, browser: Option<&str>) -> bool {
    let Some(browser) = browser else {
        return false;
    };
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
        .any(|token| auth::hash_token(token) == browser)
}

/// Whether `user` allows signing in by email (`users.email_sign_in`).
pub fn email_sign_in(conn: &Connection, user: UserId) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT email_sign_in FROM users WHERE id = ?1",
        [user.0],
        |row| row.get(0),
    )
    .optional()
    .map(|on| on.unwrap_or(false))
}

/// `PUT /api/me/email-sign-in`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct EmailSignIn {
    pub on: bool,
}

/// `PUT /api/me/email-sign-in`: whether the caller's account may sign in by approving an email.
/// 204. 403 from a limited login.
async fn set_email_sign_in(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<EmailSignIn>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    auth.db()
        .call(move |conn| {
            conn.execute(
                "UPDATE users SET email_sign_in = ?2 WHERE id = ?1",
                (user.0, input.on),
            )
        })
        .await?;
    if !input.on {
        auth.requests().forget_user(user, true);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Makes the limited login an approval gives `user` (`by`), from this request's browser: its
/// cookie, and the user.
async fn sign_in_approved(
    auth: &Auth,
    headers: &HeaderMap,
    user: UserId,
    by: By,
) -> Result<([(header::HeaderName, String); 1], crate::auth::User), ApiError> {
    let how = match by {
        By::Device => LoginHow::Device,
        By::Email => LoginHow::Email,
    };
    let (token, token_hash) = auth::new_token()?;
    let user_agent = auth::user_agent(headers);
    let signed_in = auth
        .db()
        .call(move |conn| {
            let tx = conn.transaction()?;
            auth::insert_login(&tx, user.0, &token_hash, user_agent.as_deref(), how)?;
            let user = auth::user_by_id(&tx, user.0)?;
            tx.commit()?;
            Ok(user)
        })
        .await?
        .ok_or_else(passkeys::sign_in_refused)?;
    tracing::info!(user_id = signed_in.id, ?by, "signed in by approval");
    Ok((
        [(header::SET_COOKIE, auth.limited_cookie(&token))],
        signed_in,
    ))
}

/// `POST /api/auth/signin/approval/wait`: waits up to 25 seconds for the request's approval.
/// Approved: 200 with the user and a cookie for a limited login, once. Still waiting: 202. Denied
/// or expired: 410. Public, and outside the per-address limit: a request id is 256 random bits.
async fn wait(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<WaitApproval>,
) -> Result<Response, ApiError> {
    let (user, by) = match auth.requests().wait(&input.request, WAIT_UP_TO).await {
        Waited::Approved(user, by) => (user, by),
        Waited::Waiting => {
            return Ok((StatusCode::ACCEPTED, Json(serde_json::json!({}))).into_response());
        }
        Waited::Gone => {
            return Err(ApiError::new(
                StatusCode::GONE,
                "the request was denied or expired; sign in again",
            ));
        }
    };
    let (cookie, signed_in) = sign_in_approved(&auth, &headers, user, by).await?;
    Ok((cookie, Json(signed_in)).into_response())
}

/// `GET /api/me/signin-requests`: the caller's requests waiting for approval. 403 from a limited
/// login.
async fn list(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Vec<SignInRequest>>, ApiError> {
    caller.require_full()?;
    Ok(Json(auth.requests().pending(user, Instant::now())))
}

/// `POST /api/me/signin-requests/:id/approve`: lets the waiting browser in, given its number and
/// a tap of a trusted passkey. 204. The wrong number ends the request and counts as a failed
/// sign-in: 400. 403 from a limited login or for a tap that didn't verify; 404 when no such
/// request of the caller's waits.
async fn approve(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<ApproveSignIn>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    let tapped = auth
        .passkeys()
        .finish_check(user, &input.check, &input.credential)?;
    let user_agent = auth::user_agent(&headers);
    let still = auth
        .db()
        .call(move |conn| passkeys::mark_used(conn, user, &tapped, user_agent.as_deref()))
        .await?;
    if still.is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that passkey was removed; try again",
        ));
    }
    let approved =
        auth.requests()
            .decide(user, &id, Decision::Approve(input.number), Instant::now())?;
    if !approved {
        auth.record_failure_for(user).await?;
        return Err(ApiError::bad_request(
            "that's not its number, so the request is ended",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/me/signin-requests/:id/deny`: ends the request, as a failed sign-in. 204. 403 from a
/// limited login; 404 when no such request of the caller's waits.
async fn deny(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    auth.requests()
        .decide(user, &id, Decision::Deny, Instant::now())?;
    auth.record_failure_for(user).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Server-sent events for a full login: `signin_requests`, the list `GET /api/me/signin-requests`
/// gives, at once and whenever it changes. The stream checks its login each time, and at least
/// each minute, and ends when it's signed out or limited; after 15 minutes a `renew` ends it, and
/// it ends at shutdown. 403 from a limited login.
async fn events(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
) -> Result<Response, ApiError> {
    caller.require_full()?;
    let login = caller.0.map_or(-1, |login| login.id);
    let follow = Follow {
        changed: auth.requests().changed.subscribe(),
        closed: auth.requests().closed.subscribe(),
        recheck: tokio::time::interval(RECHECK),
        ends: Box::pin(tokio::time::sleep(EVENTS_LIFETIME)),
        auth,
        user,
        login,
        sent: None,
        done: false,
    };
    let events = stream::unfold(follow, |mut follow| async move {
        let event = follow.next().await?;
        Some((Ok::<_, Infallible>(event), follow))
    });
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::new().interval(EVENTS_KEEPALIVE))
        .into_response())
}

/// An open `/api/me/events`: what it last sent, and what wakes it.
struct Follow {
    auth: Arc<Auth>,
    user: UserId,
    login: i64,
    changed: broadcast::Receiver<UserId>,
    closed: watch::Receiver<bool>,
    recheck: tokio::time::Interval,
    ends: std::pin::Pin<Box<tokio::time::Sleep>>,
    sent: Option<Vec<SignInRequest>>,
    done: bool,
}

impl Follow {
    /// The next event, or `None` to end the stream.
    async fn next(&mut self) -> Option<Event> {
        loop {
            if self.done || *self.closed.borrow() {
                return None;
            }
            if self.sent.is_some() {
                tokio::select! {
                    _ = self.closed.wait_for(|closed| *closed) => return None,
                    () = &mut self.ends => {
                        self.done = true;
                        return Some(Event::default().event("renew").data("{}"));
                    }
                    changed = self.changed.recv() => match changed {
                        Ok(user) if user != self.user => continue,
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => return None,
                    },
                    _ = self.recheck.tick() => {}
                }
            }
            let login = self.login;
            let full = self
                .auth
                .db()
                .call(move |conn| still_full(conn, login))
                .await
                .unwrap_or(false);
            if !full {
                return None;
            }
            let now = self.auth.requests().pending(self.user, Instant::now());
            if self.sent.as_ref() == Some(&now) {
                continue;
            }
            self.sent = Some(now.clone());
            return Some(
                Event::default()
                    .event("signin_requests")
                    .json_data(&now)
                    .expect("requests always serialize"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{Method, StatusCode, header};
    use serde_json::{Value, json};
    use std::time::Duration;

    use super::*;
    use crate::http::test_support::{
        EMAIL, HOST, add_passkey, app_with_db, app_with_mail, cookie_pair, get_me, json_of,
        passkey_step, password_step, send_with, sign_up_as,
    };

    #[test]
    fn a_request_shows_one_of_three_different_numbers_at_any_place() {
        let mut places = [0; 3];
        for _ in 0..300 {
            let (number, numbers) = numbers().unwrap();
            assert!((10..=99).contains(&number));
            assert!(
                numbers[0] != numbers[1] && numbers[1] != numbers[2] && numbers[0] != numbers[2]
            );
            places[numbers.iter().position(|n| *n == number).unwrap()] += 1;
        }
        // About 100 at each place; under 50 at any is a chance below one in a billion.
        assert!(places.iter().all(|count| *count >= 50), "{places:?}");
    }

    #[test]
    fn an_account_has_three_requests_waiting_at_most_each_for_fifteen_minutes() {
        let requests = Requests::default();
        let (ann, bob) = (UserId(1), UserId(2));
        let start = Instant::now();
        for _ in 0..3 {
            requests
                .open(ann, By::Device, (None, None), (None, None), start)
                .unwrap();
        }
        let full = requests
            .open(ann, By::Device, (None, None), (None, None), start)
            .unwrap_err();
        assert_eq!(
            axum::response::IntoResponse::into_response(full).status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        // Another account's are its own; and expired ones make room.
        assert!(
            requests
                .open(bob, By::Device, (None, None), (None, None), start)
                .is_ok()
        );
        assert_eq!(requests.pending(ann, start).len(), 3);
        assert!(
            requests
                .open(ann, By::Device, (None, None), (None, None), start + LASTS)
                .is_ok()
        );
        assert_eq!(requests.pending(ann, start + LASTS).len(), 1);
    }

    #[test]
    fn an_account_is_sent_five_sign_in_emails_an_hour_at_most() {
        let requests = Requests::default();
        let (ann, bob) = (UserId(1), UserId(2));
        let start = Instant::now();
        for _ in 0..MAX_EMAILS_PER_HOUR {
            requests.take_email(ann, start).unwrap();
        }
        assert!(requests.take_email(ann, start).is_err());
        assert!(requests.take_email(bob, start).is_ok());
        let later = start + Duration::from_secs(60 * 60);
        assert!(requests.take_email(ann, later).is_ok());
    }

    #[test]
    fn only_the_owner_decides_and_the_wrong_number_denies() {
        let requests = Requests::default();
        let (ann, bob) = (UserId(1), UserId(2));
        let now = Instant::now();
        let (id, _, number) = requests
            .open(ann, By::Device, (None, None), (None, None), now)
            .unwrap();
        let wrong = (10..=99).find(|n| *n != number).unwrap();
        assert!(
            requests
                .decide(bob, &id, Decision::Approve(number), now)
                .is_err()
        );
        assert!(
            !requests
                .decide(ann, &id, Decision::Approve(wrong), now)
                .unwrap()
        );
        // Ended: neither the right number nor Deny finds it.
        assert!(
            requests
                .decide(ann, &id, Decision::Approve(number), now)
                .is_err()
        );
        assert!(requests.pending(ann, now).is_empty());
        let (id, _, number) = requests
            .open(ann, By::Device, (None, None), (None, None), now)
            .unwrap();
        assert!(
            requests
                .decide(ann, &id, Decision::Approve(number), now)
                .unwrap()
        );
        assert!(
            requests.pending(ann, now).is_empty(),
            "approved, it waits no more"
        );
    }

    #[tokio::test]
    async fn a_wait_ends_when_decided_and_an_approval_is_collected_once() {
        let requests = Arc::new(Requests::default());
        let ann = UserId(1);
        let open = || {
            requests
                .open(ann, By::Device, (None, None), (None, None), Instant::now())
                .unwrap()
        };
        let (id, secret, number) = open();
        // Nothing decided: it says so after the time asked. The public id collects nothing.
        let short = Duration::from_millis(20);
        assert_eq!(requests.wait(&secret, short).await, Waited::Waiting);
        assert_eq!(requests.wait(&id, short).await, Waited::Gone);
        let waiting = {
            let (requests, secret) = (Arc::clone(&requests), secret.clone());
            tokio::spawn(async move { requests.wait(&secret, Duration::from_secs(5)).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        requests
            .decide(ann, &id, Decision::Approve(number), Instant::now())
            .unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(waited, Waited::Approved(ann, By::Device));
        assert_eq!(
            requests.wait(&secret, short).await,
            Waited::Gone,
            "collected once"
        );

        // Denied, it's gone; and a closed server answers a wait at once.
        let (denied, denied_secret, _) = open();
        requests
            .decide(ann, &denied, Decision::Deny, Instant::now())
            .unwrap();
        assert_eq!(requests.wait(&denied_secret, short).await, Waited::Gone);
        let (_, still, _) = open();
        requests.close();
        let waited = tokio::time::timeout(
            Duration::from_secs(1),
            requests.wait(&still, Duration::from_secs(30)),
        )
        .await
        .unwrap();
        assert_eq!(waited, Waited::Waiting);
    }

    #[tokio::test]
    async fn a_password_change_ends_an_accounts_requests_and_email_off_ends_emails() {
        let requests = Requests::default();
        let (ann, bob) = (UserId(1), UserId(2));
        let now = Instant::now();
        let open = |user, by| {
            requests
                .open(user, by, (None, None), (None, None), now)
                .unwrap()
        };
        let (_, by_device, _) = open(ann, By::Device);
        let (_, by_email, _) = open(ann, By::Email);
        let (_, bobs, _) = open(bob, By::Email);
        let short = Duration::from_millis(10);
        requests.forget_user(ann, true);
        assert_eq!(requests.wait(&by_email, short).await, Waited::Gone);
        assert_eq!(requests.wait(&by_device, short).await, Waited::Waiting);
        requests.forget_user(ann, false);
        assert_eq!(requests.wait(&by_device, short).await, Waited::Gone);
        assert_eq!(
            requests.wait(&bobs, short).await,
            Waited::Waiting,
            "not Bob's"
        );
    }

    #[tokio::test]
    async fn the_asking_browser_collects_its_own_approval_and_no_wait_can_first() {
        let requests = Requests::default();
        let ann = UserId(1);
        let now = Instant::now();
        let (id, secret, _) = requests
            .open(ann, By::Email, (None, None), (None, None), now)
            .unwrap();
        assert_eq!(requests.approve_here(&id, now), Some((ann, By::Email)));
        assert_eq!(requests.approve_here(&id, now), None, "once");
        let short = Duration::from_millis(10);
        assert_eq!(requests.wait(&secret, short).await, Waited::Gone);
    }

    /// A sign-in that can't reach its passkey asks instead; a full login picks its number, taps
    /// its passkey, and the waiting browser gets a limited login, once. The wrong number ends a
    /// request; a limited login may neither see nor approve one.
    #[tokio::test]
    async fn a_full_login_approves_a_sign_in_that_shows_its_number() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let ask = |attempt: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "attempt": attempt, "by": "device" });
                let uri = "/api/auth/signin/approval";
                let (status, _, body) =
                    send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
                (status, json_of(&body))
            }
        };
        let wait = |request: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "request": request });
                let uri = "/api/auth/signin/approval/wait";
                send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await
            }
        };
        let tap = || {
            let call = &call;
            let full = full.clone();
            async move {
                json_of(
                    &call(&full, Method::POST, "/api/me/passkey-check", None)
                        .await
                        .2,
                )
            }
        };

        let (step, _) = password_step(&app).await;
        assert_eq!(step["approve"], true, "{step}");
        let (status, asked) = ask(step["attempt"].clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{asked}");
        // It used up the attempt.
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Waiting, it says so, and works without a login.
        let waiting = tokio::spawn(wait(asked["request"].clone()));

        let (_, _, body) = call(&full, Method::GET, "/api/me/signin-requests", None).await;
        let listed = json_of(&body);
        // Approvers name it by an id of its own, not the secret that collects the login.
        assert_ne!(listed[0]["id"], asked["request"]);
        assert!(
            listed[0]["numbers"]
                .as_array()
                .unwrap()
                .contains(&asked["number"])
        );
        let uri = format!(
            "/api/me/signin-requests/{}/approve",
            listed[0]["id"].as_str().unwrap()
        );
        let tapped = tap().await;
        let approve = json!({
            "number": asked["number"],
            "check": tapped["check"],
            "credential": trusted.sign(&tapped["options"]),
        });
        let (status, _, body) = call(&full, Method::POST, &uri, Some(approve)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, headers, body) = tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set.contains("Max-Age=86400"), "{set}");
        let approved = cookie_pair(&headers);
        let (_, _, body) = call(&approved, Method::GET, "/api/auth", None).await;
        assert_eq!(json_of(&body)["limited"], true);
        assert_eq!(
            wait(asked["request"].clone()).await.0,
            StatusCode::GONE,
            "collected once"
        );

        // A limited login neither sees requests nor approves them.
        let (status, _, _) = call(&approved, Method::GET, "/api/me/signin-requests", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            call(&approved, Method::GET, "/api/me/events", None).await.0,
            StatusCode::FORBIDDEN
        );

        // The wrong number ends it, and the waiting browser hears so.
        let (step, _) = password_step(&app).await;
        let (_, asked) = ask(step["attempt"].clone()).await;
        let wrong = (10..=99).find(|n| json!(n) != asked["number"]).unwrap();
        let tapped = tap().await;
        let approve = json!({
            "number": wrong,
            "check": tapped["check"],
            "credential": trusted.sign(&tapped["options"]),
        });
        let (_, _, body) = call(&full, Method::GET, "/api/me/signin-requests", None).await;
        let uri = format!(
            "/api/me/signin-requests/{}/approve",
            json_of(&body)[0]["id"].as_str().unwrap()
        );
        let (status, _, _) = call(&full, Method::POST, &uri, Some(approve)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(wait(asked["request"].clone()).await.0, StatusCode::GONE);

        // With no full login used lately, nobody may approve, and the attempt still works.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET last_seen_at = '2000-01-01T00:00:00.000Z' WHERE method <> 'device'",
                [],
            )
        })
        .await
        .unwrap();
        let (step, _) = password_step(&app).await;
        assert_eq!(step["approve"], false);
        assert_eq!(ask(step["attempt"].clone()).await.0, StatusCode::CONFLICT);
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::OK
        );
    }

    /// `/api/me/events` sends the requests waiting at once and when they change, and ends when
    /// its login is signed out.
    #[tokio::test]
    async fn the_events_stream_tells_a_full_login_of_requests() {
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let request = axum::http::Request::builder()
            .uri("/api/me/events")
            .header("host", HOST)
            .header("cookie", &full)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body();
        let mut buffer = String::new();
        // The next event's data, or `None` once the stream ends; 10 s at most.
        let mut next = async move || -> Option<Value> {
            loop {
                if let Some(end) = buffer.find("\n\n") {
                    let block: String = buffer.drain(..end + 2).collect();
                    if let Some(data) = block.lines().find_map(|line| line.strip_prefix("data: ")) {
                        assert!(block.contains("event: signin_requests"), "{block}");
                        return Some(serde_json::from_str(data).unwrap());
                    }
                    continue;
                }
                let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
                    .await
                    .expect("an event, or the end, within 10 s")?
                    .unwrap();
                if let Ok(data) = frame.into_data() {
                    buffer.push_str(std::str::from_utf8(&data).unwrap());
                }
            }
        };
        assert_eq!(next().await, Some(json!([])));
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let sent = next().await.unwrap();
        assert_eq!(sent.as_array().unwrap().len(), 1, "{sent}");
        assert!(
            sent[0]["numbers"]
                .as_array()
                .unwrap()
                .contains(&json_of(&body)["number"])
        );
        // Signed out, it ends at its next wake: another login of the account, made with the
        // passkey, asks again.
        let (step, _) = password_step(&app).await;
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::OK
        );
        db.call(|conn| conn.execute("DELETE FROM logins WHERE method = 'password'", []))
            .await
            .unwrap();
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(next().await, None);
    }

    /// Asks for an email's approval with a fresh attempt: the answer, the waiting browser's
    /// cookie, and the link's token from the email sent.
    async fn ask_by_email(
        app: &Router,
        stub: &lettre::transport::stub::AsyncStubTransport,
    ) -> (Value, String, String) {
        let (step, _) = password_step(app).await;
        assert_eq!(step["email"], true, "{step}");
        let input = json!({ "attempt": step["attempt"], "by": "email" });
        let uri = "/api/auth/signin/approval";
        let (status, headers, body) =
            send_with(app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.starts_with("director_wait=") && set.contains("Path=/;"),
            "{set}"
        );
        let (_, raw) = stub.messages().await.pop().unwrap();
        // Quoted-printable breaks long lines with `=` at their ends.
        let raw = raw.replace("=\r\n", "");
        let at = raw.find("/approve#").unwrap() + "/approve#".len();
        let token = raw[at..at + 64].to_owned();
        (json_of(&body), cookie_pair(&headers), token)
    }

    /// An email's link, opened elsewhere, approves with the number the asking screen shows, once;
    /// the wrong number ends the request.
    #[tokio::test]
    async fn an_emailed_link_approves_with_the_number_once() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (asked, _, token) = ask_by_email(&app, &stub).await;
        let sent_to = stub.messages().await[0].0.to()[0].to_string();
        assert_eq!(sent_to, EMAIL);
        let post = |uri: &'static str, body: Value| {
            let app = app.clone();
            async move { send_with(&app, Method::POST, uri, HOST, &[], Some(body)).await }
        };
        let (status, _, body) = post("/api/auth/approve/look", json!({ "token": token })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shown = json_of(&body);
        assert_eq!(shown["same_browser"], false);
        assert!(
            shown["numbers"]
                .as_array()
                .unwrap()
                .contains(&asked["number"])
        );
        let wrong = (10..=99).find(|n| json!(n) != asked["number"]).unwrap();
        let (status, _, _) = post(
            "/api/auth/approve",
            json!({ "token": token, "number": wrong }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let wait = |request: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "request": request });
                let uri = "/api/auth/signin/approval/wait";
                send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await
            }
        };
        assert_eq!(wait(asked["request"].clone()).await.0, StatusCode::GONE);

        let (asked, _, token) = ask_by_email(&app, &stub).await;
        let (status, _, _) = post("/api/auth/approve", json!({ "token": token })).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "elsewhere, the number is needed"
        );
        let approve = json!({ "token": token, "number": asked["number"] });
        let (status, _, body) = post("/api/auth/approve", approve.clone()).await;
        assert_eq!(
            (status, json_of(&body)["signed_in"].clone()),
            (StatusCode::OK, json!(false))
        );
        let (status, headers, body) = wait(asked["request"].clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let approved = cookie_pair(&headers);
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/logins", HOST, &headers, None).await;
        assert_eq!(json_of(&body)[0]["method"], "email");
        assert_eq!(get_me(&app, &approved).await.0, StatusCode::OK);
        let used = post("/api/auth/approve", approve).await.0;
        assert_eq!(used, StatusCode::NOT_FOUND, "a link works once");
    }

    /// Opened in the browser that asked, the link signs it in with no number; and an account
    /// that turns email off isn't offered it.
    #[tokio::test]
    async fn an_emailed_link_in_the_asking_browser_signs_it_in() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (asked, waiting, token) = ask_by_email(&app, &stub).await;
        let here = [("cookie", waiting.as_str())];
        let uri = "/api/auth/approve/look";
        let look = json!({ "token": token });
        let (_, _, body) = send_with(&app, Method::POST, uri, HOST, &here, Some(look)).await;
        assert_eq!(json_of(&body)["same_browser"], true, "{body}");
        let approve = json!({ "token": token });
        let (status, headers, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/approve",
            HOST,
            &here,
            Some(approve),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["signed_in"], true);
        assert_eq!(get_me(&app, &cookie_pair(&headers)).await.0, StatusCode::OK);
        // Its waiting tab finds it done.
        let input = json!({ "request": asked["request"] });
        let uri = "/api/auth/signin/approval/wait";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::GONE);

        // Turned off, from a full login alone.
        let off = json!({ "on": false });
        let mine = [("cookie", full.as_str())];
        let uri = "/api/me/email-sign-in";
        let (status, _, _) = send_with(&app, Method::PUT, uri, HOST, &mine, Some(off)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &mine, None).await;
        assert_eq!(json_of(&body)["email_sign_in"], false);
        let (step, _) = password_step(&app).await;
        assert_eq!(step["email"], false);
        let input = json!({ "attempt": step["attempt"], "by": "email" });
        let uri = "/api/auth/signin/approval";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
