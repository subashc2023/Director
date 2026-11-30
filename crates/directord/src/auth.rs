//! Accounts: sign-up, sign-in, and the logins (signed-in browsers) that prove who is calling.
//!
//! A login is a random 256-bit token in an HttpOnly cookie. The database keeps only its SHA-256,
//! so a copy of the file can't be replayed as cookies. Passwords are Argon2id hashes.
//! `http::authenticate` runs `Auth::identify` on every `/api` request and turns a valid login
//! into the `UserId` extension that handlers take.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{Error as HashError, PasswordHasher, PasswordVerifier};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, SemaphorePermit};
use ts_rs::TS;
use webauthn_rs::prelude::{PublicKeyCredential, RequestChallengeResponse};

use crate::approval;
use crate::db::Db;
use crate::http::ApiError;
use crate::keys::Keys;
use crate::machines;
use crate::mail::Mailer;
use crate::orgs;
use crate::passkeys::{self, Passkeys};
use crate::poison::exit_on_poison;
use crate::storage;
use crate::teams::{self, Team};

/// The login cookie's name on loopback, where a `__Host-` cookie can't be set: it needs `Secure`.
const COOKIE_NAME: &str = "director_login";
/// Its name over https. A browser keeps a `__Host-` cookie only when this host set it, so a page
/// on a sibling subdomain can't plant a login of its own choosing here. The plain name isn't read
/// on such a server: that would keep the hole open.
const COOKIE_NAME_SECURE: &str = "__Host-director_login";
const COOKIE_MAX_AGE_SECS: u32 = 30 * 24 * 60 * 60;
const TOKEN_BYTES: usize = 32;
const USER_AGENT_MAX_CHARS: usize = 300;

const NAME_MAX_CHARS: usize = 100;
const EMAIL_MIN_CHARS: usize = 3;
const EMAIL_MAX_CHARS: usize = 254;
/// NIST SP 800-63B-4's minimum for a password that is the only factor.
const PASSWORD_MIN_CHARS: usize = 15;
/// Caps the hashing work one request can ask for.
const PASSWORD_MAX_CHARS: usize = 256;

/// Failed sign-ins for one email from one place (`Source`) in a window.
const THROTTLE_MAX_FAILURES: u32 = 5;
/// Failed sign-ins for one email from everywhere in a window.
const THROTTLE_MAX_TOTAL: u32 = 30;
const THROTTLE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Argon2 runs in 19 MiB each; this bounds the memory and threads a burst of sign-ins can take.
const MAX_CONCURRENT_HASHES: usize = 4;
/// Requests waiting for a hash while `MAX_CONCURRENT_HASHES` run; past it, 503. Many addresses,
/// each within its own limit (`public_limit`), could otherwise queue minutes of hashing.
const MAX_WAITING_HASHES: usize = 32;

/// An Argon2id hash (default parameters) of a password nobody knows. An unknown email is
/// verified against it, so a sign-in takes as long whether or not the account exists.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$tXPKxNIkeLqFpjXpgA0Ojg$\
                          NZhaBkqNySWlsAMZsMie4iYCcAulzKP0T5cclySWPCQ";

/// SQLite expressions for "now" and its offsets, in the format the tables store.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
const IN_30_DAYS: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+30 days')";
/// How long a login made by approval lasts, however often it's used.
const IN_A_DAY: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 day')";
/// Whether the `logins` row in scope is limited: made by approval, or with a passkey that still
/// waits (`plans/sign-in-anywhere.md`, The rules).
pub(crate) const LOGIN_LIMITED: &str = "(logins.method IN ('device', 'email') OR EXISTS (
    SELECT 1 FROM passkeys WHERE passkeys.id = logins.passkey_id
        AND passkeys.waiting_since IS NOT NULL))";
/// What a limited login is told when it tries to change a security setting.
pub const NEEDS_FULL_LOGIN: &str = "sign in with a passkey on this device to change this";
const AN_HOUR_AGO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour')";
/// How long a reset link works.
const IN_24_HOURS: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+24 hours')";

/// The signed-in user. The auth middleware puts it in request extensions; handlers take
/// `Extension<UserId>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);

/// The login a request came in with, if any. The auth middleware puts it in the extensions of
/// every `/api` request, including the public ones.
#[derive(Clone, Copy, Debug)]
pub struct Caller(pub Option<LoginRef>);

#[derive(Clone, Copy, Debug)]
pub struct LoginRef {
    pub id: i64,
    pub user_id: i64,
    /// Made by approval, or with a passkey that still waits: it may do everything but change
    /// security settings (`Caller::require_full`).
    pub limited: bool,
}

impl Caller {
    /// 403 unless the request's login may change security settings: the password, the
    /// passkeys, other logins, the account itself, org admin, reset links and adding machines.
    /// A limited login (`LoginRef::limited`) may not, nor a request with no login.
    pub fn require_full(self) -> Result<(), ApiError> {
        match self.0 {
            Some(login) if !login.limited => Ok(()),
            _ => Err(ApiError::new(StatusCode::FORBIDDEN, NEEDS_FULL_LOGIN)),
        }
    }
}

/// How a login was made (`logins.method`), which decides what it may change
/// (`plans/sign-in-anywhere.md`, The rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginHow {
    /// The password: an account without passkeys, sign-up, or a reset link.
    Password,
    /// The password and the account's passkey with this id, on this device.
    Passkey(i64),
    /// The password and an approval from another of the account's logins: limited.
    Device,
    /// The password and an approval by email: limited.
    Email,
}

impl LoginHow {
    fn method(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey(_) => "passkey",
            Self::Device => "device",
            Self::Email => "email",
        }
    }

    fn passkey(self) -> Option<i64> {
        match self {
            Self::Passkey(id) => Some(id),
            _ => None,
        }
    }

    /// A login made by approval ends after a day, however often it's used.
    fn ends(self) -> bool {
        matches!(self, Self::Device | Self::Email)
    }
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct AuthState {
    /// No account exists yet: the first visitor creates the owner.
    pub needs_setup: bool,
    /// Anyone may make an account now: before the first one, and always where sign-up is open
    /// (`DIRECTOR_SIGNUP=open`). An invite makes one either way.
    pub sign_up_open: bool,
    /// The signed-in user, if this request has a valid login.
    pub user: Option<User>,
    /// The signed-in user owns this server (its first account): they see every account and make
    /// reset links (`GET /api/accounts`).
    pub server_owner: bool,
    /// The domain passkeys are made for, where the server offers them (`passkeys`): they work
    /// only on a page at that domain.
    pub passkeys: Option<String>,
    /// What the signed-in account's chats hold, against its limit: the app warns from 80%.
    pub storage: Option<storage::Use>,
    /// This login is limited: made by approval, or with a passkey that still waits. It may do
    /// everything but change security settings.
    pub limited: bool,
    /// On a server that sends mail, whether the signed-in account may sign in by approving an
    /// email (`PUT /api/me/email-sign-in`); `None` where the server sends none.
    pub email_sign_in: Option<bool>,
}

/// An account as the server's owner sees it (`GET /api/accounts`): its user's fields, and more.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct Account {
    #[serde(flatten)]
    #[ts(flatten)]
    pub user: User,
    /// What its chats hold, hires' included.
    pub chat_bytes: u64,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub name: String,
    /// UTC timestamp, RFC 3339 with milliseconds.
    pub created_at: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct SignUp {
    /// Trimmed; 1 to 100 characters.
    pub name: String,
    /// Trimmed and lowercased; 3 to 254 characters, one `@` with text on both sides.
    pub email: String,
    /// 15 to 256 characters.
    pub password: String,
    /// An invite's token (`orgs::join`). With one, the account can be made after the first, and
    /// joins the invite's org as it is made. Left out: only the first account can sign up, unless
    /// sign-up is open.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub invite: Option<String>,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct SignIn {
    pub email: String,
    pub password: String,
}

/// What a correct password gets (`POST /api/auth/signin`).
#[derive(Serialize, TS)]
#[ts(export)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum SignInAnswer {
    /// Signed in: the login cookie is set.
    SignedIn { user: User },
    /// The account has passkeys, so no cookie yet: sign `options` with one
    /// (`navigator.credentials.get`), then `POST /api/auth/signin/passkey` with `attempt`, within
    /// 10 minutes. The attempt is spent only by that post, so a cancelled passkey sheet can be
    /// tried again.
    Passkey {
        attempt: String,
        #[ts(type = "{ publicKey: PublicKeyCredentialRequestOptionsJSON }")]
        options: RequestChallengeResponse,
        /// Who keeps the account's passkeys, when their browsers said: "Bitwarden", "iCloud
        /// Keychain". For help when this device can't reach any.
        providers: Vec<String>,
        /// A full login used in the last 30 days may approve this sign-in instead
        /// (`POST /api/auth/signin/approval`).
        approve: bool,
        /// An email to the account may approve it: the server sends mail, and the account allows
        /// it (`POST /api/auth/signin/approval`, by email).
        email: bool,
    },
}

/// `POST /api/auth/signin/passkey`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct SignInPasskey {
    /// `SignInAnswer::Passkey`'s `attempt`.
    pub attempt: String,
    /// What `navigator.credentials.get` signed, as JSON.
    #[ts(type = "AuthenticationResponseJSON")]
    pub credential: PublicKeyCredential,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct UpdateProfile {
    /// Trimmed; 1 to 100 characters.
    pub name: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct ChangePassword {
    pub current_password: String,
    /// 15 to 256 characters.
    pub new_password: String,
}

/// A reset link's secret (`POST /api/accounts/:id/reset-link`), shown once: the link is
/// `/reset#<token>`.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct ResetLink {
    pub token: String,
    /// UTC timestamp, RFC 3339 with milliseconds: 24 hours after it was made.
    pub expires_at: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct DeleteAccount {
    /// The account's password.
    pub password: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct ResetPassword {
    /// The reset link's token.
    pub token: String,
    /// 15 to 256 characters.
    pub password: String,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct Login {
    pub id: i64,
    /// How it was made: `legacy` (before this was recorded), `password`, `passkey`, `device` (an
    /// approval from another login) or `email`.
    pub method: String,
    /// It may do everything but change security settings (`Caller::require_full`).
    pub limited: bool,
    pub user_agent: Option<String>,
    /// The device `user_agent` names: "iPhone · Safari". `None`: unknown.
    pub device: Option<String>,
    pub created_at: String,
    pub last_seen_at: String,
    /// The login this request was made with.
    pub current: bool,
}

/// The account service: the database, the sign-in throttle and the hashing limit, the key
/// store, which the first sign-up may give keys to, and the server's settings for accounts.
pub struct Auth {
    db: Db,
    keys: Arc<Keys>,
    config: Config,
    throttle: Mutex<Throttle>,
    hashing: Semaphore,
    /// The requests hashing or waiting to: `MAX_CONCURRENT_HASHES + MAX_WAITING_HASHES`.
    admitted: Semaphore,
    passkeys: Passkeys,
    /// Sign-ins waiting for approval (`approval`).
    requests: approval::Requests,
    /// Where approvals and notices go out by email, on a server that sends it (`mail`).
    mailer: Option<Mailer>,
}

/// The server's settings for accounts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    /// Login cookies are `Secure`, so browsers send them over https alone: set when the server
    /// has a public URL, which is https.
    pub secure_cookies: bool,
    pub sign_up: SignUpRule,
    /// What an account's chats may hold (`storage`), for `AuthState`.
    pub storage: storage::Limits,
}

/// Who may make an account without an invite (`DIRECTOR_SIGNUP`). An invite makes one either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignUpRule {
    /// `closed`: the first account alone, who becomes the operator.
    #[default]
    Closed,
    /// `open`: anyone, as on a managed host. Each account after the first has its personal org
    /// alone, and is never the operator.
    Open,
}

impl SignUpRule {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "closed" => Ok(Self::Closed),
            "open" => Ok(Self::Open),
            _ => Err("must be closed or open".to_owned()),
        }
    }
}

/// What `Auth::identify` found for a request's cookie.
pub struct Identified {
    pub login: LoginRef,
    /// The team the request asked for, if the account may use it (`teams::usable`); without one
    /// asked for, the account's personal team (`teams::personal`), `None` only in a damaged
    /// database.
    pub team: Option<Team>,
    /// Set when this request extended the login: the cookie should be re-issued with a fresh
    /// `Max-Age`, or the browser would drop it 30 days after sign-in however often it is used.
    pub reissue_cookie: Option<String>,
}

impl Auth {
    pub fn new(db: Db, keys: Arc<Keys>, config: Config, passkeys: Passkeys) -> Self {
        Self {
            db,
            keys,
            config,
            passkeys,
            throttle: Mutex::new(Throttle::default()),
            hashing: Semaphore::new(MAX_CONCURRENT_HASHES),
            admitted: Semaphore::new(MAX_CONCURRENT_HASHES + MAX_WAITING_HASHES),
            requests: approval::Requests::default(),
            mailer: None,
        }
    }

    /// The same, sending email through `mailer`.
    pub fn with_mailer(self, mailer: Option<Mailer>) -> Self {
        Self { mailer, ..self }
    }

    pub(crate) fn mailer(&self) -> Option<&Mailer> {
        self.mailer.as_ref()
    }

    /// The login the request's cookie names, if it is valid and unexpired, and the team it works
    /// in: `team`, the one it asked for, or the account's personal team. Extends the login
    /// (`last_seen_at`, `expires_at`) when it was last extended over an hour ago.
    pub async fn identify(
        &self,
        headers: &HeaderMap,
        team: Option<i64>,
    ) -> Result<Option<Identified>, ApiError> {
        let Some(token) = cookie_token(headers, self.cookie_name()) else {
            return Ok(None);
        };
        let token_hash = hash_token(&token);
        let found = self
            .db
            .call(move |conn| {
                let row = conn
                    .query_row(
                        &format!(
                            "SELECT id, user_id, last_seen_at <= {AN_HOUR_AGO}, {LOGIN_LIMITED},
                                 CAST((julianday(ends_at) - julianday('now')) * 86400 AS INTEGER)
                             FROM logins
                             WHERE token_hash = ?1 AND expires_at > {NOW}"
                        ),
                        [&token_hash],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get::<_, bool>(2)?,
                                row.get::<_, bool>(3)?,
                                row.get::<_, Option<i64>>(4)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((id, user_id, stale, limited, ends_in)) = row else {
                    return Ok(None);
                };
                // Once an hour, a waiting passkey nobody kept may have waited long enough.
                let limited = if stale && passkeys::settle_waiting(conn, UserId(user_id))? > 0 {
                    conn.query_row(
                        &format!("SELECT {LOGIN_LIMITED} FROM logins WHERE id = ?1"),
                        [id],
                        |row| row.get(0),
                    )?
                } else {
                    limited
                };
                if stale {
                    // A login with an end is never extended past it.
                    conn.execute(
                        &format!(
                            "UPDATE logins SET last_seen_at = {NOW},
                                 expires_at = coalesce(min({IN_30_DAYS}, ends_at), {IN_30_DAYS})
                             WHERE id = ?1"
                        ),
                        [id],
                    )?;
                }
                let team = match team {
                    Some(team) => teams::usable(conn, UserId(user_id), team)?,
                    None => teams::personal(conn, UserId(user_id))?,
                };
                let login = LoginRef {
                    id,
                    user_id,
                    limited,
                };
                Ok(Some((login, team, stale, ends_in)))
            })
            .await?;
        Ok(found.map(|(login, team, stale, ends_in)| Identified {
            login,
            team,
            reissue_cookie: stale.then(|| match ends_in {
                Some(secs) => self.cookie(&token, u32::try_from(secs.max(0)).unwrap_or(0)),
                None => self.set_cookie(&token),
            }),
        }))
    }

    /// The client's address as the proxy in front of the server saw it (the rightmost
    /// `X-Forwarded-For` entry), shown with a sign-in request or a waiting passkey. `None`
    /// without a public URL (`Config::secure_cookies` is set exactly with one), where every
    /// request comes from this computer and the header is the client's to write.
    pub fn client_address(&self, headers: &HeaderMap) -> Option<String> {
        if !self.config.secure_cookies {
            return None;
        }
        crate::device::forwarded_address(headers)
    }

    /// The `Set-Cookie` value that marks the browser waiting for an email's approval, so the link
    /// opened in the same browser needs no number, for 15 minutes. Over https it's `__Host-`
    /// prefixed, which a browser keeps only when this host set it: another subdomain can't plant
    /// one with a value of its choosing.
    pub(crate) fn wait_cookie(&self, token: &str) -> String {
        let secure = if self.config.secure_cookies {
            "; Secure"
        } else {
            ""
        };
        format!(
            "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=900{secure}",
            self.wait_cookie_name()
        )
    }

    /// The name `wait_cookie` sets.
    pub(crate) fn wait_cookie_name(&self) -> &'static str {
        if self.config.secure_cookies {
            approval::WAIT_COOKIE_SECURE
        } else {
            approval::WAIT_COOKIE
        }
    }

    /// Ends `user`'s sign-ins in progress: the passkey attempts and taps begun, and the requests
    /// waiting for approval. After a password change or reset, whoever began them may have used
    /// the old password.
    pub(crate) fn forget_sign_ins(&self, user: UserId) {
        self.passkeys.forget_user(user);
        self.requests.forget_user(user, false);
    }

    /// The `Set-Cookie` value for a login made by approval, which lasts a day.
    pub(crate) fn limited_cookie(&self, token: &str) -> String {
        self.cookie(token, 24 * 60 * 60)
    }

    /// The `Set-Cookie` value that keeps `token` for 30 days.
    fn set_cookie(&self, token: &str) -> String {
        self.cookie(token, COOKIE_MAX_AGE_SECS)
    }

    /// The `Set-Cookie` value that clears the login cookie.
    fn clear_cookie(&self) -> String {
        self.cookie("", 0)
    }

    fn cookie(&self, value: &str, max_age_secs: u32) -> String {
        let secure = if self.config.secure_cookies {
            "; Secure"
        } else {
            ""
        };
        format!(
            "{}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age_secs}{secure}",
            self.cookie_name()
        )
    }

    /// The login cookie's name: `__Host-` prefixed over https.
    fn cookie_name(&self) -> &'static str {
        if self.config.secure_cookies {
            COOKIE_NAME_SECURE
        } else {
            COOKIE_NAME
        }
    }

    /// A turn at hashing, in order. 503 at once when `MAX_WAITING_HASHES` already wait: a longer
    /// queue would only keep sign-ins waiting past the point anyone still is.
    async fn hashing_turn(&self) -> Result<(SemaphorePermit<'_>, SemaphorePermit<'_>), ApiError> {
        let admitted = self.admitted.try_acquire().map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is busy with other sign-ins; try again in a few seconds",
            )
        })?;
        let hashing = self.hashing.acquire().await.expect("never closed");
        Ok((admitted, hashing))
    }

    /// Argon2id hash of `password` as a PHC string, on a blocking thread.
    async fn hash(&self, password: String) -> Result<String, ApiError> {
        let _turn = self.hashing_turn().await?;
        let hashed = tokio::task::spawn_blocking(move || {
            Argon2::default()
                .hash_password(password.as_bytes())
                .map(|hash| hash.to_string())
        })
        .await
        .map_err(internal)?;
        hashed.map_err(internal)
    }

    /// Whether `password` matches the PHC string `hash`, on a blocking thread. A hash that
    /// can't be parsed or checked is a bug or a damaged database, not a wrong password.
    async fn verify(&self, password: String, hash: String) -> Result<bool, ApiError> {
        let _turn = self.hashing_turn().await?;
        let checked = tokio::task::spawn_blocking(move || {
            let parsed = PasswordHash::new(&hash)?;
            Argon2::default().verify_password(password.as_bytes(), &parsed)
        })
        .await
        .map_err(internal)?;
        match checked {
            Ok(()) => Ok(true),
            Err(HashError::PasswordInvalid) => Ok(false),
            Err(err) => Err(internal(err)),
        }
    }

    fn throttle(&self) -> std::sync::MutexGuard<'_, Throttle> {
        self.throttle
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the sign-in throttle lock"))
    }

    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    pub(crate) fn requests(&self) -> &approval::Requests {
        &self.requests
    }

    /// Counts a failed sign-in against `user`'s email, as a wrong password does: a denied or
    /// wrongly numbered approval. It isn't from one place, so it counts in the email's total
    /// alone (`Throttle`).
    pub(crate) async fn record_failure_for(&self, user: UserId) -> Result<(), ApiError> {
        let email: Option<String> = self
            .db
            .call(move |conn| {
                conn.query_row("SELECT email FROM users WHERE id = ?1", [user.0], |row| {
                    row.get(0)
                })
                .optional()
            })
            .await?;
        if let Some(email) = email {
            self.throttle().record_failure(&email, None, Instant::now());
        }
        Ok(())
    }

    pub(crate) fn passkeys(&self) -> &Passkeys {
        &self.passkeys
    }

    /// 400 unless `password` is `user`'s, asked by `caller`'s login. A wrong one counts against
    /// the account's failures as a sign-in's does, so a stolen login can't guess it without
    /// limit: 429 once they're used up.
    pub(crate) async fn check_password(
        &self,
        caller: Caller,
        user: UserId,
        password: String,
    ) -> Result<(), ApiError> {
        let from = Source::of(caller);
        let (email, hash) = self
            .db
            .call(move |conn| {
                conn.query_row(
                    "SELECT email, password_hash FROM users WHERE id = ?1",
                    [user.0],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
            })
            .await?;
        self.check_throttle(&email, &from)?;
        if password.chars().count() > PASSWORD_MAX_CHARS || !self.verify(password, hash).await? {
            self.throttle()
                .record_failure(&email, Some(&from), Instant::now());
            return Err(ApiError::bad_request("the password is wrong"));
        }
        self.throttle().clear(&email, &from);
        Ok(())
    }

    /// 429 while `email` has used up its failures from `from`, or from everywhere, for the
    /// current window.
    fn check_throttle(&self, email: &str, from: &Source) -> Result<(), ApiError> {
        match self.throttle().blocked_for(email, from, Instant::now()) {
            None => Ok(()),
            Some(wait) => Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "too many failed attempts; try again in {} minutes",
                    wait.as_secs().div_ceil(60).max(1)
                ),
            )),
        }
    }
}

fn internal(err: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %err, "password hashing or token generation failed");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// Failed sign-ins per email, in memory (resets on restart). It limits guesses at one account:
/// `THROTTLE_MAX_FAILURES` from one place (`Source`), so a stranger who knows an email can't
/// keep its owner from signing in from theirs, and `THROTTLE_MAX_TOTAL` from all of them, so a
/// guesser spread over many addresses is still held. Guesses spread over many emails are
/// limited per client address (`public_limit`), and all together by `MAX_CONCURRENT_HASHES` and
/// `MAX_WAITING_HASHES`. Windows are pruned as failures are recorded. Each recorded failure cost
/// an Argon2 hash, so the maps can't grow faster than a few entries a second.
#[derive(Default)]
struct Throttle {
    sources: HashMap<(String, Source), Window>,
    totals: HashMap<String, Window>,
}

/// Where a password was tried from, each with its own count in `Throttle`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Source {
    /// A sign-in, from the client's address (`Auth::client_address`): `None` on loopback, where
    /// every request is this computer's.
    Address(Option<String>),
    /// A signed-in login asking for its account's password again, to change a setting.
    Login(i64),
}

impl Source {
    fn of(caller: Caller) -> Self {
        match caller.0 {
            Some(login) => Self::Login(login.id),
            None => Self::Address(None),
        }
    }
}

struct Window {
    started: Instant,
    failures: u32,
}

impl Window {
    /// How long it holds, if it is full at `most` failures.
    fn holds_for(&self, most: u32, now: Instant) -> Option<Duration> {
        let ends = self.started + THROTTLE_WINDOW;
        (self.failures >= most && now < ends).then(|| ends - now)
    }

    fn count(
        entry: std::collections::hash_map::Entry<'_, impl Eq + std::hash::Hash, Self>,
        now: Instant,
    ) {
        entry.and_modify(|w| w.failures += 1).or_insert(Window {
            started: now,
            failures: 1,
        });
    }
}

impl Throttle {
    /// How long `email` stays blocked from `from`, if it is.
    fn blocked_for(&self, email: &str, from: &Source, now: Instant) -> Option<Duration> {
        let source = self
            .sources
            .get(&(email.to_owned(), from.clone()))
            .and_then(|w| w.holds_for(THROTTLE_MAX_FAILURES, now));
        let total = self
            .totals
            .get(email)
            .and_then(|w| w.holds_for(THROTTLE_MAX_TOTAL, now));
        source.max(total)
    }

    /// Counts a failure for `email`, from `from` when it is from one place.
    fn record_failure(&mut self, email: &str, from: Option<&Source>, now: Instant) {
        let live = |w: &mut Window| now < w.started + THROTTLE_WINDOW;
        self.sources.retain(|_, w| live(w));
        self.totals.retain(|_, w| live(w));
        if let Some(from) = from {
            Window::count(self.sources.entry((email.to_owned(), from.clone())), now);
        }
        Window::count(self.totals.entry(email.to_owned()), now);
    }

    /// After a right password from `from`: its failures are forgotten, the email's total isn't.
    fn clear(&mut self, email: &str, from: &Source) {
        self.sources.remove(&(email.to_owned(), from.clone()));
    }
}

pub fn routes() -> Router<Arc<Auth>> {
    Router::new()
        .route("/auth", get(auth_state))
        .route("/auth/signup", post(sign_up))
        .route("/auth/signin", post(sign_in))
        .route("/auth/signin/passkey", post(sign_in_passkey))
        .route("/auth/signout", post(sign_out))
        .route("/me", get(me).patch(update_me).delete(delete_me))
        .route("/me/password", post(change_password))
        .route("/me/logins", get(list_logins))
        .route("/me/logins/{id}", delete(revoke_login))
        .route("/auth/reset", post(reset_password))
        .route("/accounts", get(list_accounts))
        .route("/accounts/{id}/reset-link", post(make_reset_link))
        .merge(passkeys::routes())
        .merge(approval::routes())
}

async fn auth_state(
    State(auth): State<Arc<Auth>>,
    Extension(Caller(caller)): Extension<Caller>,
) -> Result<Json<AuthState>, ApiError> {
    let open = auth.config.sign_up == SignUpRule::Open;
    let limits = auth.config.storage;
    let state = auth
        .db
        .call(move |conn| {
            let needs_setup =
                conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM users)", [], |r| r.get(0))?;
            let (user, server_owner, storage, email_sign_in) = match caller {
                Some(login) => (
                    user_by_id(conn, login.user_id)?,
                    teams::is_operator(conn, UserId(login.user_id))?,
                    Some(storage::chats(conn, limits, UserId(login.user_id))?),
                    Some(approval::email_sign_in(conn, UserId(login.user_id))?),
                ),
                None => (None, false, None, None),
            };
            Ok(AuthState {
                needs_setup,
                sign_up_open: needs_setup || open,
                user,
                server_owner,
                passkeys: None,
                storage,
                limited: caller.is_some_and(|login| login.limited),
                email_sign_in,
            })
        })
        .await?;
    Ok(Json(AuthState {
        passkeys: auth.passkeys.domain().map(str::to_owned),
        email_sign_in: state.email_sign_in.filter(|_| auth.mailer.is_some()),
        ..state
    }))
}

async fn sign_up(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<SignUp>,
) -> Result<(StatusCode, [(header::HeaderName, String); 1], Json<User>), ApiError> {
    let name = parse_name(&input.name).map_err(ApiError::bad_request)?;
    let email = parse_email(&input.email).map_err(ApiError::bad_request)?;
    parse_new_password(&input.password).map_err(ApiError::bad_request)?;

    let invite = input.invite;
    let rule = auth.config.sign_up;
    // Cheap early answers, before the password is hashed; the transaction below is the check
    // that counts. An invite is looked up before anything is said of the email.
    match invite.clone() {
        Some(token) => {
            if !auth
                .db
                .call(move |conn| orgs::invite_is_live(conn, &token))
                .await?
            {
                return Err(orgs::no_such_invite_link());
            }
        }
        None if rule == SignUpRule::Closed && any_user(&auth.db).await? => {
            return Err(sign_up_closed());
        }
        None => {}
    }
    let password_hash = auth.hash(input.password).await?;
    let (token, token_hash) = new_token()?;
    let user_agent = user_agent(&headers);
    let invited = invite.is_some();
    let made = auth
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let made = create_account(&tx, &email, &name, &password_hash, invite.as_deref(), rule)
                .and_then(|made| {
                    insert_login(
                        &tx,
                        made.user.id,
                        &token_hash,
                        user_agent.as_deref(),
                        LoginHow::Password,
                    )?;
                    Ok(made)
                });
            if made.is_ok() {
                tx.commit()?;
            }
            Ok(made)
        })
        .await??;
    if made.adopted_keys > 0 {
        auth.keys.reload().await?;
    }
    let user = made.user;
    if invited {
        tracing::info!(user_id = user.id, "account created with an invite");
    } else if made.operator {
        tracing::info!(user_id = user.id, "owner account created");
    } else {
        tracing::info!(user_id = user.id, "account created by open sign-up");
    }
    Ok((
        StatusCode::CREATED,
        [(header::SET_COOKIE, auth.set_cookie(&token))],
        Json(user),
    ))
}

/// What `create_account` made.
struct Made {
    user: User,
    /// The first account, made without an invite.
    operator: bool,
    /// How many saved keys it adopted: `Keys::reload` must then read them.
    adopted_keys: usize,
}

/// Makes an account, with its personal org. Without `invite`, it must be the first account or
/// sign-up must be open (`rule`). The first account made without an invite is the operator, and
/// adopts what nobody owns (the chat from before accounts, and keys and projects from before
/// teams). With an invite, it joins the invite's org (`orgs::join`). An invite that can't be used
/// is a 404, checked first; then an email that's taken is a 409. Run it in the sign-up transaction, so a crash can't leave an account without what it
/// adopted or joined.
fn create_account(
    conn: &Connection,
    email: &str,
    name: &str,
    password_hash: &str,
    invite: Option<&str>,
    rule: SignUpRule,
) -> Result<Made, ApiError> {
    let first: bool =
        conn.query_row("SELECT NOT EXISTS (SELECT 1 FROM users)", [], |r| r.get(0))?;
    if !first && invite.is_none() && rule == SignUpRule::Closed {
        return Err(sign_up_closed());
    }
    // A bad invite is answered before the email is looked up, so it can't be used to ask
    // whether an email has an account.
    if let Some(token) = invite
        && !orgs::invite_is_live(conn, token)?
    {
        return Err(orgs::no_such_invite_link());
    }
    let taken: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE email = ?1)",
        [email],
        |r| r.get(0),
    )?;
    if taken {
        let then = match invite {
            Some(_) => "sign in to accept the invite",
            None => "sign in instead",
        };
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("an account with this email already exists; {then}"),
        ));
    }
    let user = conn.query_row(
        "INSERT INTO users (email, name, password_hash) VALUES (?1, ?2, ?3)
         RETURNING id, email, name, created_at",
        (email, name, password_hash),
        user_from_row,
    )?;
    let id = UserId(user.id);
    let operator = first && invite.is_none();
    let adopted_keys = match invite {
        None if operator => {
            let team = teams::ensure_personal(conn, id, true)?;
            teams::adopt_unclaimed(conn, id, team)?
        }
        None => {
            teams::ensure_personal(conn, id, false)?;
            0
        }
        Some(token) => {
            teams::ensure_personal(conn, id, false)?;
            orgs::join(conn, id, token)?;
            0
        }
    };
    Ok(Made {
        user,
        operator,
        adopted_keys,
    })
}

fn sign_up_closed() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "an account already exists; sign in instead",
    )
}

async fn any_user(db: &Db) -> rusqlite::Result<bool> {
    db.call(|conn| conn.query_row("SELECT EXISTS (SELECT 1 FROM users)", [], |r| r.get(0)))
        .await
}

/// `POST /api/auth/signin`: with the right password, signs in (`SignInAnswer::SignedIn`, and the
/// cookie); for an account with passkeys, begins the second step instead
/// (`SignInAnswer::Passkey`, no cookie). 401 for a wrong email or password, 429 once an email
/// has used up its failures.
async fn sign_in(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<SignIn>,
) -> Result<Response, ApiError> {
    let wrong = || ApiError::new(StatusCode::UNAUTHORIZED, "wrong email or password");
    let email = input.email.trim().to_lowercase();
    // No account can have these, so answering early reveals nothing and skips the hash.
    if email.chars().count() > EMAIL_MAX_CHARS
        || input.password.chars().count() > PASSWORD_MAX_CHARS
    {
        return Err(wrong());
    }
    let from = Source::Address(auth.client_address(&headers));
    auth.check_throttle(&email, &from)?;

    let lookup = email.clone();
    let account = auth
        .db
        .call(move |conn| {
            conn.query_row(
                "SELECT id, password_hash FROM users WHERE email = ?1",
                [&lookup],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
        })
        .await?;
    let (user_id, hash) = match &account {
        Some((id, hash)) => (Some(*id), hash.clone()),
        None => (None, DUMMY_HASH.to_owned()),
    };
    let matches = auth.verify(input.password, hash).await?;
    let Some(user_id) = user_id.filter(|_| matches) else {
        auth.throttle()
            .record_failure(&email, Some(&from), Instant::now());
        return Err(wrong());
    };
    auth.throttle().clear(&email, &from);

    // With passkeys, the password was only the first step.
    let (passkeys, providers, approve, email_on) = auth
        .db
        .call(move |conn| {
            let user = UserId(user_id);
            Ok((
                passkeys::stored(conn, user)?,
                passkeys::providers(conn, user)?,
                approval::may_approve(conn, user)?,
                approval::email_sign_in(conn, user)?,
            ))
        })
        .await?;
    if !passkeys.is_empty() {
        let (attempt, options) = auth.passkeys.start_sign_in(UserId(user_id), &passkeys)?;
        let answer = SignInAnswer::Passkey {
            attempt,
            options,
            providers,
            approve,
            email: email_on && auth.mailer.is_some(),
        };
        return Ok(Json(answer).into_response());
    }
    let (token, token_hash) = new_token()?;
    let user_agent = user_agent(&headers);
    let user = auth
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            insert_login(
                &tx,
                user_id,
                &token_hash,
                user_agent.as_deref(),
                LoginHow::Password,
            )?;
            let user = user_by_id(&tx, user_id)?;
            tx.commit()?;
            Ok(user)
        })
        .await?
        .ok_or_else(|| internal("user vanished during sign-in"))?;
    let cookie = [(header::SET_COOKIE, auth.set_cookie(&token))];
    Ok((cookie, Json(SignInAnswer::SignedIn { user })).into_response())
}

/// `POST /api/auth/signin/passkey`: sign-in's second step. Signs in when the passkey signed the
/// attempt's challenge, here, with the user verified, and is still the account's. 401
/// otherwise, the attempt used up either way. Public, and limited per address as sign-in is.
async fn sign_in_passkey(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<SignInPasskey>,
) -> Result<([(header::HeaderName, String); 1], Json<User>), ApiError> {
    let (user_id, result) = auth
        .passkeys
        .finish_sign_in(&input.attempt, &input.credential)?;
    let (token, token_hash) = new_token()?;
    let user_agent = user_agent(&headers);
    let user = auth
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            // Removed since the sign-in began: it opens nothing.
            let Some(passkey) = passkeys::mark_used(&tx, user_id, &result, user_agent.as_deref())?
            else {
                return Ok(None);
            };
            insert_login(
                &tx,
                user_id.0,
                &token_hash,
                user_agent.as_deref(),
                LoginHow::Passkey(passkey),
            )?;
            let user = user_by_id(&tx, user_id.0)?;
            tx.commit()?;
            Ok(user)
        })
        .await?
        .ok_or_else(passkeys::sign_in_refused)?;
    tracing::info!(user_id = user.id, "signed in with a passkey");
    Ok(([(header::SET_COOKIE, auth.set_cookie(&token))], Json(user)))
}

async fn sign_out(
    State(auth): State<Arc<Auth>>,
    Extension(Caller(caller)): Extension<Caller>,
) -> Result<(StatusCode, [(header::HeaderName, String); 1]), ApiError> {
    if let Some(login) = caller {
        auth.db
            .call(move |conn| conn.execute("DELETE FROM logins WHERE id = ?1", [login.id]))
            .await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth.clear_cookie())],
    ))
}

async fn me(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
) -> Result<Json<User>, ApiError> {
    Ok(Json(current_user(&auth.db, user_id).await?))
}

async fn update_me(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Json(input): Json<UpdateProfile>,
) -> Result<Json<User>, ApiError> {
    let name = parse_name(&input.name).map_err(ApiError::bad_request)?;
    let user = auth
        .db
        .call(move |conn| {
            conn.query_row(
                "UPDATE users SET name = ?1 WHERE id = ?2
                 RETURNING id, email, name, created_at",
                (&name, user_id.0),
                user_from_row,
            )
        })
        .await?;
    Ok(Json(user))
}

async fn change_password(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Extension(Caller(caller)): Extension<Caller>,
    Json(input): Json<ChangePassword>,
) -> Result<StatusCode, ApiError> {
    Caller(caller).require_full()?;
    parse_new_password(&input.new_password).map_err(ApiError::bad_request)?;
    let (email, hash) = auth
        .db
        .call(move |conn| {
            conn.query_row(
                "SELECT email, password_hash FROM users WHERE id = ?1",
                [user_id.0],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
        })
        .await?;
    // A stolen login must not be able to guess the current password without limit.
    let from = Source::of(Caller(caller));
    auth.check_throttle(&email, &from)?;
    if input.current_password.chars().count() > PASSWORD_MAX_CHARS
        || !auth.verify(input.current_password, hash).await?
    {
        auth.throttle()
            .record_failure(&email, Some(&from), Instant::now());
        return Err(ApiError::bad_request("the current password is wrong"));
    }
    auth.throttle().clear(&email, &from);

    let new_hash = auth.hash(input.new_password).await?;
    // Every other login may belong to whoever knew the old password.
    let keep = caller.map_or(-1, |login| login.id);
    auth.db
        .call(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                (&new_hash, user_id.0),
            )?;
            // A passkey still waiting may be whoever knew the old password's: it goes, and the
            // logins it made with it (`plans/sign-in-anywhere.md`, The rules).
            tx.execute(
                "DELETE FROM passkeys WHERE user_id = ?1 AND waiting_since IS NOT NULL",
                [user_id.0],
            )?;
            tx.execute(
                "DELETE FROM logins WHERE user_id = ?1 AND id <> ?2",
                (user_id.0, keep),
            )?;
            tx.commit()
        })
        .await?;
    auth.forget_sign_ins(user_id);
    Ok(StatusCode::NO_CONTENT)
}

async fn list_logins(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Extension(Caller(caller)): Extension<Caller>,
) -> Result<Json<Vec<Login>>, ApiError> {
    let current = caller.map(|login| login.id);
    let logins = auth
        .db
        .call(move |conn| {
            conn.prepare(&format!(
                "SELECT id, user_agent, created_at, last_seen_at, method, {LOGIN_LIMITED}
                 FROM logins
                 WHERE user_id = ?1 AND expires_at > {NOW} ORDER BY id DESC"
            ))?
            .query_map([user_id.0], |row| login_from_row(row, current))?
            .collect()
        })
        .await?;
    Ok(Json(logins))
}

/// Signs out one of the user's devices. Revoking the login this request uses also clears the
/// cookie.
async fn revoke_login(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Extension(Caller(caller)): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    // Signing itself out is always allowed; another login, only from a full one.
    if !caller.is_some_and(|login| login.id == id) {
        Caller(caller).require_full()?;
    }
    let deleted = auth
        .db
        .call(move |conn| {
            conn.execute(
                "DELETE FROM logins WHERE id = ?1 AND user_id = ?2",
                (id, user_id.0),
            )
        })
        .await?;
    if deleted == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such sign-in"));
    }
    let mut headers = HeaderMap::new();
    if caller.is_some_and(|login| login.id == id) {
        let clear = HeaderValue::from_str(&auth.clear_cookie()).expect("a cookie of ASCII parts");
        headers.insert(header::SET_COOKIE, clear);
    }
    Ok((StatusCode::NO_CONTENT, headers))
}

/// Deletes the signed-in account, given its password (`delete_account`), and clears its cookie.
/// The server's owner can't: their org marks which teams use the deployment's keys, and removing
/// the server is how that account ends.
async fn delete_me(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<DeleteAccount>,
) -> Result<(StatusCode, [(header::HeaderName, String); 1]), ApiError> {
    caller.require_full()?;
    let (email, hash, owner) = auth
        .db
        .call(move |conn| {
            let (email, hash) = conn.query_row(
                "SELECT email, password_hash FROM users WHERE id = ?1",
                [user_id.0],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            Ok((email, hash, teams::is_operator(conn, user_id)?))
        })
        .await?;
    if owner {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "the server's owner can't delete their account",
        ));
    }
    // As for a password change: a stolen login must not guess the password without limit.
    let from = Source::of(caller);
    auth.check_throttle(&email, &from)?;
    if input.password.chars().count() > PASSWORD_MAX_CHARS
        || !auth.verify(input.password, hash).await?
    {
        auth.throttle()
            .record_failure(&email, Some(&from), Instant::now());
        return Err(ApiError::bad_request("the password is wrong"));
    }
    auth.throttle().clear(&email, &from);
    auth.db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let deleted = delete_account(&tx, user_id);
            if deleted.is_ok() {
                tx.commit()?;
            }
            Ok(deleted)
        })
        .await??;
    // Its saved keys went with its teams.
    auth.keys.reload().await?;
    tracing::info!(user_id = user_id.0, "account deleted");
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth.clear_cookie())],
    ))
}

/// Deletes `user`'s account, in the transaction `conn` holds: its chats everywhere (their spend
/// goes with them), then the orgs it alone is in, with their teams, saved keys and projects
/// (another account's chat still in one of those teams moves to that account's personal team, as
/// when an org is deleted), then the account, which takes its logins, machines, memberships,
/// invites and reset links with it. Other accounts' chats whose model ran on one of its machines
/// keep provider `machine` with no model machine, as when a machine is removed. Refused (409) while a chat of its runs a turn, and while it is
/// the only owner of an org that others are in, which are named.
fn delete_account(conn: &Connection, user: UserId) -> Result<(), ApiError> {
    let running: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM chat_sessions WHERE user_id = ?1 AND turn IS NOT NULL)",
        [user.0],
        |row| row.get(0),
    )?;
    if running {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a chat of yours is running; stop it or let it finish first",
        ));
    }
    let held: Vec<String> = conn
        .prepare(
            "SELECT o.name FROM orgs o JOIN org_members m ON m.org_id = o.id
             WHERE m.user_id = ?1 AND m.role = 'owner'
               AND NOT EXISTS (SELECT 1 FROM org_members x
                               WHERE x.org_id = o.id AND x.role = 'owner' AND x.user_id <> ?1)
               AND EXISTS (SELECT 1 FROM org_members x WHERE x.org_id = o.id AND x.user_id <> ?1)
             ORDER BY o.name",
        )?
        .query_map([user.0], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !held.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "you are the only owner of {}, which others are in: make one of them an owner, \
                 or delete it, first",
                held.join(", ")
            ),
        ));
    }
    conn.execute("DELETE FROM chat_sessions WHERE user_id = ?1", [user.0])?;
    let alone: Vec<i64> = conn
        .prepare(
            "SELECT org_id FROM org_members m
             WHERE user_id = ?1
               AND NOT EXISTS (SELECT 1 FROM org_members x
                               WHERE x.org_id = m.org_id AND x.user_id <> ?1)",
        )?
        .query_map([user.0], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for org in alone {
        let team_ids: Vec<i64> = conn
            .prepare("SELECT id FROM teams WHERE org_id = ?1")?
            .query_map([org], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for team in team_ids {
            teams::move_chats_home(conn, team)?;
        }
        conn.execute("DELETE FROM orgs WHERE id = ?1", [org])?;
    }
    let owned: Vec<i64> = conn
        .prepare("SELECT id FROM machines WHERE user_id = ?1")?
        .query_map([user.0], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for machine in owned {
        machines::clear_model_machine(conn, machine)?;
    }
    conn.execute("DELETE FROM users WHERE id = ?1", [user.0])?;
    Ok(())
}

/// 403 unless `user` owns this server (`teams::is_operator`).
async fn require_server_owner(db: &Db, user: UserId) -> Result<(), ApiError> {
    if db.call(move |conn| teams::is_operator(conn, user)).await? {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only the server's owner can do this",
        ))
    }
}

/// Every account on the server, oldest first, with what its chats hold: the server owner's alone
/// to see.
async fn list_accounts(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
) -> Result<Json<Vec<Account>>, ApiError> {
    require_server_owner(&auth.db, user_id).await?;
    let accounts = auth
        .db
        .call(|conn| {
            conn.prepare("SELECT id, email, name, created_at, chat_bytes FROM users ORDER BY id")?
                .query_map([], |row| {
                    let chat_bytes: i64 = row.get(4)?;
                    Ok(Account {
                        user: user_from_row(row)?,
                        chat_bytes: u64::try_from(chat_bytes).map_err(|err| {
                            crate::db::column_error(4, rusqlite::types::Type::Integer, err)
                        })?,
                    })
                })?
                .collect()
        })
        .await?;
    Ok(Json(accounts))
}

/// A link that sets a new password for account `id`, for the server's owner to hand over: it
/// works once, for 24 hours, and replaces any earlier one. Not for the owner's own account, whose
/// password they change knowing the current one (`/me/password`).
async fn make_reset_link(
    State(auth): State<Arc<Auth>>,
    Extension(user_id): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<ResetLink>, ApiError> {
    caller.require_full()?;
    require_server_owner(&auth.db, user_id).await?;
    if id == user_id.0 {
        return Err(ApiError::bad_request(
            "change your own password under Settings, Security",
        ));
    }
    let (token, token_hash) = new_token()?;
    let expires_at = auth
        .db
        .call(move |conn| {
            conn.query_row(
                &format!(
                    "INSERT INTO password_resets (user_id, token_hash, created_by, expires_at)
                     SELECT id, ?2, ?3, {IN_24_HOURS} FROM users WHERE id = ?1
                     ON CONFLICT (user_id) DO UPDATE SET token_hash = excluded.token_hash,
                         created_by = excluded.created_by, expires_at = excluded.expires_at
                     RETURNING expires_at"
                ),
                (id, &token_hash, user_id.0),
                |row| row.get::<_, String>(0),
            )
            .optional()
        })
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such account"))?;
    tracing::info!(account = id, "reset link made");
    Ok(Json(ResetLink { token, expires_at }))
}

/// Sets a new password with a reset link's token, which then works no more, and signs this
/// browser in and every other one out: whoever lost the password may not be the only one who has
/// it. It also removes the account's passkeys, which may be lost with it. A token that isn't one,
/// or was used, replaced or expired, is a 404 before any hash.
async fn reset_password(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<ResetPassword>,
) -> Result<([(header::HeaderName, String); 1], Json<User>), ApiError> {
    parse_new_password(&input.password).map_err(ApiError::bad_request)?;
    let gone = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "this reset link doesn't work any more; ask for a new one",
        )
    };
    if !is_token_shaped(&input.token) {
        return Err(gone());
    }
    let token_hash = hash_token(&input.token);
    let lookup = token_hash.clone();
    let valid: bool = auth
        .db
        .call(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM password_resets
                                    WHERE token_hash = ?1 AND expires_at > {NOW})"
                ),
                [&lookup],
                |row| row.get(0),
            )
        })
        .await?;
    if !valid {
        return Err(gone());
    }
    let password_hash = auth.hash(input.password).await?;
    let (token, login_hash) = new_token()?;
    let user_agent = user_agent(&headers);
    let user = auth
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            // Taken by the statement that checks it, so of two uses only one counts.
            let account: Option<i64> = tx
                .query_row(
                    &format!(
                        "DELETE FROM password_resets WHERE token_hash = ?1 AND expires_at > {NOW}
                         RETURNING user_id"
                    ),
                    [&token_hash],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(account) = account else {
                return Ok(None);
            };
            tx.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                (&password_hash, account),
            )?;
            tx.execute("DELETE FROM logins WHERE user_id = ?1", [account])?;
            // A reset is for someone who lost access: their passkeys may be lost too. They add
            // them again, which the reset page says.
            tx.execute("DELETE FROM passkeys WHERE user_id = ?1", [account])?;
            insert_login(
                &tx,
                account,
                &login_hash,
                user_agent.as_deref(),
                LoginHow::Password,
            )?;
            let user = user_by_id(&tx, account)?;
            tx.commit()?;
            Ok(user)
        })
        .await?
        .ok_or_else(gone)?;
    auth.forget_sign_ins(UserId(user.id));
    tracing::info!(user_id = user.id, "password set with a reset link");
    Ok(([(header::SET_COOKIE, auth.set_cookie(&token))], Json(user)))
}

async fn current_user(db: &Db, user_id: UserId) -> Result<User, ApiError> {
    db.call(move |conn| user_by_id(conn, user_id.0))
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "sign in first"))
}

pub(crate) fn user_by_id(conn: &Connection, id: i64) -> rusqlite::Result<Option<User>> {
    conn.query_row(
        "SELECT id, email, name, created_at FROM users WHERE id = ?1",
        [id],
        user_from_row,
    )
    .optional()
}

fn user_from_row(row: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        created_at: row.get(3)?,
    })
}

fn login_from_row(row: &Row, current: Option<i64>) -> rusqlite::Result<Login> {
    let id = row.get(0)?;
    let user_agent: Option<String> = row.get(1)?;
    Ok(Login {
        id,
        method: row.get(4)?,
        limited: row.get(5)?,
        device: user_agent.as_deref().and_then(crate::device::label),
        user_agent,
        created_at: row.get(2)?,
        last_seen_at: row.get(3)?,
        current: current == Some(id),
    })
}

/// Stores a login for `user_id` made `how`, which lasts 30 days from its last use, or a day in
/// all for one made by approval; drops logins that have already expired.
pub(crate) fn insert_login(
    conn: &Connection,
    user_id: i64,
    token_hash: &str,
    user_agent: Option<&str>,
    how: LoginHow,
) -> rusqlite::Result<()> {
    conn.execute(&format!("DELETE FROM logins WHERE expires_at <= {NOW}"), [])?;
    let ends = how.ends();
    conn.execute(
        &format!(
            "INSERT INTO logins
                 (user_id, token_hash, user_agent, method, passkey_id, ends_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, CASE WHEN ?6 THEN {IN_A_DAY} END,
                 CASE WHEN ?6 THEN {IN_A_DAY} ELSE {IN_30_DAYS} END)"
        ),
        params![
            user_id,
            token_hash,
            user_agent,
            how.method(),
            how.passkey(),
            ends
        ],
    )?;
    Ok(())
}

/// 32 bytes from the OS generator, as the cookie value (64 hex characters) and the SHA-256 the
/// database stores. Machines' tokens and join codes are made the same way.
pub(crate) fn new_token() -> Result<(String, String), ApiError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(internal)?;
    let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let hash = hash_token(&token);
    Ok((token, hash))
}

pub(crate) fn hash_token(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// The login token in the request's cookie called `name`, if one is present and shaped like a
/// token.
fn cookie_token(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
        .find(|token| is_token_shaped(token))
        .map(str::to_owned)
}

/// Whether `token` is shaped like one `new_token` makes: 64 hex characters.
pub(crate) fn is_token_shaped(token: &str) -> bool {
    token.len() == TOKEN_BYTES * 2 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The User-Agent header cut to 300 characters, for the lists of signed-in devices and passkeys.
pub(crate) fn user_agent(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::USER_AGENT)?.to_str().ok()?;
    Some(value.chars().take(USER_AGENT_MAX_CHARS).collect())
}

/// `raw` trimmed, 1 to 100 characters. The error is the reason, ready to show. Org and team
/// names follow the same rule (`orgs`).
pub(crate) fn parse_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("name must not be empty".to_owned());
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(format!("name must be at most {NAME_MAX_CHARS} characters"));
    }
    Ok(name.to_owned())
}

/// `raw` trimmed and lowercased: 3 to 254 characters, one `@` with text on both sides, no
/// whitespace or control characters. Nothing is emailed, so this is only an identifier.
fn parse_email(raw: &str) -> Result<String, String> {
    let email = raw.trim().to_lowercase();
    let length = email.chars().count();
    if !(EMAIL_MIN_CHARS..=EMAIL_MAX_CHARS).contains(&length) {
        return Err(format!(
            "email must be {EMAIL_MIN_CHARS} to {EMAIL_MAX_CHARS} characters"
        ));
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("email must not contain spaces or control characters".to_owned());
    }
    match email.split_once('@') {
        Some((local, domain))
            if !local.is_empty() && !domain.is_empty() && !domain.contains('@') =>
        {
            Ok(email)
        }
        _ => Err("email must look like name@example.com".to_owned()),
    }
}

fn parse_new_password(password: &str) -> Result<(), String> {
    let length = password.chars().count();
    if (PASSWORD_MIN_CHARS..=PASSWORD_MAX_CHARS).contains(&length) {
        Ok(())
    } else {
        Err(format!(
            "password must be {PASSWORD_MIN_CHARS} to {PASSWORD_MAX_CHARS} characters"
        ))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode, header};
    use serde_json::{Value, json};
    use std::sync::Arc;

    use super::*;
    use crate::auth::{SignUpRule, UserId};
    use crate::db::Db;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, PASSWORD, acme_with_invite, add_passkey, api_only, app_with_db, as_account,
        cookie_pair, get_me, json_of, login_made, org_named, password_step, send, send_with,
        sign_in_as, sign_up_as, sign_up_invited, signed_in, state_with, team_id, test_state,
    };

    #[tokio::test]
    async fn hashes_verify_and_the_dummy_hash_is_a_valid_default_argon2id_hash() {
        let auth = Auth::new(
            Db::open_in_memory().unwrap(),
            Keys::detached(&[]),
            Config::default(),
            Passkeys::new(None),
        );
        let hash = auth.hash("correct horse battery".to_owned()).await.unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(
            auth.verify("correct horse battery".into(), hash.clone())
                .await
                .unwrap()
        );
        assert!(
            !auth
                .verify("correct horse batterz".into(), hash)
                .await
                .unwrap()
        );

        // Same cost as a real hash, and it verifies (as false) instead of failing to parse.
        assert!(DUMMY_HASH.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(
            !auth
                .verify("anything".into(), DUMMY_HASH.to_owned())
                .await
                .unwrap()
        );
        // A damaged stored hash is an error, not a wrong password.
        assert!(auth.verify("x".into(), "not a hash".into()).await.is_err());
    }

    #[tokio::test]
    async fn past_the_hashes_that_may_wait_a_hash_is_refused_at_once() {
        let auth = Arc::new(Auth::new(
            Db::open_in_memory().unwrap(),
            Keys::detached(&[]),
            Config::default(),
            Passkeys::new(None),
        ));
        // Hashing held up, as by four slow hashes.
        let held = auth
            .hashing
            .acquire_many(MAX_CONCURRENT_HASHES as u32)
            .await
            .unwrap();
        let verify = |auth: Arc<Auth>| async move {
            auth.verify("anything".into(), DUMMY_HASH.to_owned()).await
        };
        let waiting: Vec<_> = (0..MAX_CONCURRENT_HASHES + MAX_WAITING_HASHES)
            .map(|_| tokio::spawn(verify(Arc::clone(&auth))))
            .collect();
        tokio::time::timeout(Duration::from_secs(10), async {
            while auth.admitted.available_permits() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("every one is let in to wait");

        let refused = tokio::time::timeout(Duration::from_secs(1), verify(Arc::clone(&auth)))
            .await
            .expect("refused without waiting")
            .unwrap_err();
        let status = axum::response::IntoResponse::into_response(refused).status();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

        // Once the queue moves, hashes are let in again.
        for task in &waiting {
            task.abort();
        }
        for task in waiting {
            assert!(task.await.unwrap_err().is_cancelled());
        }
        drop(held);
        assert!(!verify(auth).await.unwrap());
    }

    #[test]
    fn names_emails_and_passwords_are_validated() {
        assert_eq!(parse_name("  Ada \n").unwrap(), "Ada");
        assert!(parse_name("  ").is_err());
        assert!(parse_name(&"a".repeat(NAME_MAX_CHARS)).is_ok());
        assert!(parse_name(&"a".repeat(NAME_MAX_CHARS + 1)).is_err());

        assert_eq!(
            parse_email("  Ada@Example.COM ").unwrap(),
            "ada@example.com"
        );
        for bad in [
            "",
            "a@",
            "@b",
            "ab",
            "a@b@c",
            "a b@c",
            "a@b\u{7}",
            "no-at-sign",
        ] {
            assert!(parse_email(bad).is_err(), "{bad:?}");
        }
        assert!(parse_email("a@b").is_ok());
        let local = |n: usize| format!("{}@b", "a".repeat(n));
        assert!(parse_email(&local(EMAIL_MAX_CHARS - 2)).is_ok());
        assert!(parse_email(&local(EMAIL_MAX_CHARS - 1)).is_err());

        assert!(parse_new_password(&"p".repeat(PASSWORD_MIN_CHARS - 1)).is_err());
        assert!(parse_new_password(&"p".repeat(PASSWORD_MIN_CHARS)).is_ok());
        // Length counts characters, not bytes.
        assert!(parse_new_password(&"é".repeat(PASSWORD_MAX_CHARS)).is_ok());
        assert!(parse_new_password(&"é".repeat(PASSWORD_MAX_CHARS + 1)).is_err());
    }

    #[test]
    fn throttle_blocks_the_sixth_attempt_until_the_window_passes() {
        let mut throttle = Throttle::default();
        let here = Source::Address(None);
        let start = Instant::now();
        for _ in 0..THROTTLE_MAX_FAILURES - 1 {
            throttle.record_failure("a@b", Some(&here), start);
        }
        assert!(throttle.blocked_for("a@b", &here, start).is_none());
        throttle.record_failure("a@b", Some(&here), start);
        assert!(throttle.blocked_for("a@b", &here, start).is_some());
        assert!(throttle.blocked_for("other@b", &here, start).is_none());

        let almost = start + THROTTLE_WINDOW - Duration::from_secs(1);
        assert!(throttle.blocked_for("a@b", &here, almost).is_some());
        let after = start + THROTTLE_WINDOW;
        assert!(throttle.blocked_for("a@b", &here, after).is_none());
        // A failure after the window starts a new one rather than extending the old.
        throttle.record_failure("a@b", Some(&here), after);
        assert!(throttle.blocked_for("a@b", &here, after).is_none());

        throttle.clear("a@b", &here);
        assert!(throttle.sources.is_empty());
    }

    /// One address's failures hold that address alone, so a stranger who knows an email can't
    /// keep its owner from signing in; failures from every address together hold all of them, so
    /// a guesser spread over many is still held.
    #[test]
    fn the_throttle_counts_by_email_and_where_from() {
        let mut throttle = Throttle::default();
        let address = |n: u8| Source::Address(Some(format!("203.0.113.{n}")));
        let start = Instant::now();
        for _ in 0..THROTTLE_MAX_FAILURES {
            throttle.record_failure("a@b", Some(&address(1)), start);
        }
        assert!(throttle.blocked_for("a@b", &address(1), start).is_some());
        assert!(throttle.blocked_for("a@b", &address(2), start).is_none());
        assert!(
            throttle
                .blocked_for("a@b", &Source::Login(7), start)
                .is_none()
        );
        // A success from the owner's address clears theirs, not the total.
        throttle.clear("a@b", &address(2));
        assert_eq!(throttle.totals["a@b"].failures, THROTTLE_MAX_FAILURES);

        // Four at a time from enough addresses fill the email's total: then every one is held.
        let mut n = 2;
        let mut failures = THROTTLE_MAX_FAILURES;
        while failures < THROTTLE_MAX_TOTAL {
            for _ in 0..4 {
                throttle.record_failure("a@b", Some(&address(n)), start);
            }
            failures += 4;
            n += 1;
        }
        assert!(throttle.blocked_for("a@b", &address(200), start).is_some());
        assert!(
            throttle
                .blocked_for("other@b", &address(200), start)
                .is_none()
        );
        // A failure from no one place, a denied approval, counts in the total alone.
        throttle.record_failure("c@d", None, start);
        assert!(throttle.sources.keys().all(|(email, _)| email != "c@d"));
        assert_eq!(throttle.totals["c@d"].failures, 1);
        let after = start + THROTTLE_WINDOW;
        assert!(throttle.blocked_for("a@b", &address(200), after).is_none());
    }

    /// Over the proxy, wrong passwords from one address leave the right one working from another.
    #[tokio::test]
    async fn wrong_passwords_from_one_address_leave_the_owner_signing_in_from_theirs() {
        use crate::http::router;
        use crate::http::test_support::{PUBLIC_HOST, PUBLIC_URL, hosted_state};

        let app = router(hosted_state(), None).unwrap();
        let sign_in = |from: &'static str, password: &'static str| {
            let app = app.clone();
            async move {
                let headers = [("origin", PUBLIC_URL), ("x-forwarded-for", from)];
                let body = json!({ "email": EMAIL, "password": password });
                let uri = "/api/auth/signin";
                send_with(&app, Method::POST, uri, PUBLIC_HOST, &headers, Some(body)).await
            }
        };
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            PUBLIC_HOST,
            &[("origin", PUBLIC_URL), ("x-forwarded-for", "198.51.100.1")],
            Some(json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        for _ in 0..THROTTLE_MAX_FAILURES {
            let (status, _, _) = sign_in("203.0.113.9", "a wrong password, guessed").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _, _) = sign_in("203.0.113.9", PASSWORD).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let (status, _, body) = sign_in("198.51.100.1", PASSWORD).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[test]
    fn sign_up_is_closed_or_open_and_nothing_else() {
        assert_eq!(SignUpRule::parse("closed"), Ok(SignUpRule::Closed));
        assert_eq!(SignUpRule::parse("open"), Ok(SignUpRule::Open));
        for raw in ["", "Open", "yes", "true", "invite"] {
            assert!(SignUpRule::parse(raw).is_err(), "{raw}");
        }
    }

    /// On a closed server, a sign-up with an invite that isn't one is answered as a bad invite
    /// whether or not the email has an account, so it can't be used to ask. A real invite still
    /// says the email is taken: its holder was given that link.
    #[tokio::test]
    async fn a_made_up_invite_says_nothing_of_the_email() {
        let app = api_only();
        sign_up_as(&app, EMAIL).await;
        let made_up = "ab".repeat(32);
        let mut answers = Vec::new();
        for email in [EMAIL, "nobody@example.com"] {
            for invite in [made_up.as_str(), "not-a-token"] {
                let (status, reply, cookie) = sign_up_invited(&app, email, invite).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{email} {invite}: {reply}");
                assert!(cookie.is_empty());
                answers.push(reply);
            }
        }
        assert!(
            answers.windows(2).all(|pair| pair[0] == pair[1]),
            "{answers:?}"
        );
    }

    #[test]
    fn cookie_token_needs_a_64_hex_value_under_our_name() {
        let token = "ab".repeat(32);
        let headers = |cookie: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::COOKIE, cookie.parse().unwrap());
            headers
        };
        let found = headers(&format!("theme=dark; director_login={token}; other=1"));
        assert_eq!(cookie_token(&found, COOKIE_NAME), Some(token.clone()));
        assert_eq!(cookie_token(&found, COOKIE_NAME_SECURE), None);
        let found = headers(&format!("{COOKIE_NAME_SECURE}={token}"));
        assert_eq!(
            cookie_token(&found, COOKIE_NAME_SECURE),
            Some(token.clone())
        );
        assert_eq!(cookie_token(&found, COOKIE_NAME), None);

        for bad in [
            format!("director_login={}", &token[..63]),
            format!("director_login={}", "zz".repeat(32)),
            format!("xdirector_login={token}"),
            format!("director_login_{token}"),
            String::new(),
        ] {
            assert_eq!(cookie_token(&headers(&bad), COOKIE_NAME), None, "{bad}");
        }
    }

    #[test]
    fn tokens_are_random_and_stored_as_their_sha256() {
        let (token, hash) = new_token().unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(hash, hash_token(&token));
        assert_eq!(hash.len(), 64);
        assert_ne!(token, hash);
        assert_ne!(token, new_token().unwrap().0);
        // SHA-256("abc"), FIPS 180-2 test vector.
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn user_agent_is_cut_to_300_characters() {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, "u".repeat(400).parse().unwrap());
        assert_eq!(
            user_agent(&headers).unwrap().chars().count(),
            USER_AGENT_MAX_CHARS
        );
        assert_eq!(user_agent(&HeaderMap::new()), None);
    }

    #[tokio::test]
    async fn the_first_account_adopts_the_conversation_from_before_accounts() {
        let state = test_state();
        state
            .db
            .call(|conn| {
                conn.execute(
                    "INSERT INTO chat_sessions (user_id, title, model)
                     VALUES (NULL, 'Earlier conversation', 'test/model')",
                    [],
                )?;
                // A key no team has claimed (migration 20 found no account). These bytes don't
                // open, so once it is the first account's it shows as unreadable.
                conn.execute(
                    "INSERT INTO provider_keys (name, sealed) VALUES ('OPENAI_API_KEY', x'00')",
                    [],
                )
            })
            .await
            .unwrap();
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;

        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/providers",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let openai = json_of(&body)
            .as_array()
            .unwrap()
            .iter()
            .find(|provider| provider["id"] == "openai")
            .unwrap()["keys"][0]
            .clone();
        assert_eq!(
            openai["source"], "unreadable",
            "the key store read it again"
        );

        let (status, _, body) = send_with(
            &app,
            Method::GET,
            "/api/sessions",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sessions: Vec<Value> = serde_json::from_str(&body).unwrap();
        let titles: Vec<&str> = sessions
            .iter()
            .map(|s| s["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Earlier conversation"]);
    }

    #[tokio::test]
    async fn signup_creates_the_owner_once() {
        let app = api_only();
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": true, "sign_up_open": true, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );

        let (status, headers, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": " Ada ", "email": "  Ada@Example.COM ", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let user = json_of(&body);
        assert_eq!(
            (user["name"].as_str(), user["email"].as_str()),
            (Some("Ada"), Some(EMAIL))
        );
        assert!(user.get("password_hash").is_none() && user.get("password").is_none());
        let cookie = cookie_pair(&headers);

        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let state = json_of(&body);
        assert_eq!(state["needs_setup"], false);
        assert_eq!(state["user"]["email"], EMAIL);
        // Without the cookie, the same call knows nobody.
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": false, "sign_up_open": false, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );

        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": "Eve", "email": "eve@example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = sign_in_as(&app, "eve@example.com", PASSWORD).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// Where sign-up is open, anyone makes an account without an invite. The first is still the
    /// operator; each one after it has its personal org alone and isn't. An email is still one
    /// account's.
    #[tokio::test]
    async fn open_sign_up_makes_accounts_that_are_not_the_operator() {
        let app = router(state_with(&[], None, SignUpRule::Open), None).unwrap();
        let ann = sign_up_as(&app, EMAIL).await;
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": false, "sign_up_open": true, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );
        let bob = sign_up_as(&app, "bob@example.com").await;
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": "Bob", "email": " Bob@Example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            json_of(&body)["error"]
                .as_str()
                .unwrap()
                .ends_with("sign in instead"),
            "{body}"
        );

        // This computer is the operator's: Ann's, not Bob's.
        let (status, _) = as_account(&app, &ann, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = as_account(&app, &bob, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], crate::teams::NOT_THE_OPERATOR);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let orgs = orgs.as_array().unwrap();
        assert_eq!(orgs.len(), 1, "{orgs:?}");
        assert_eq!(orgs[0]["personal"], true);
        assert_eq!(orgs[0]["members"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_simultaneous_signups_make_one_owner() {
        let app = api_only();
        let signup = |email: &'static str| {
            send_with(
                &app,
                Method::POST,
                "/api/auth/signup",
                HOST,
                &[],
                Some(json!({ "name": "N", "email": email, "password": PASSWORD })),
            )
        };
        let (a, b) = tokio::join!(signup("a@example.com"), signup("b@example.com"));
        let mut statuses = [a.0, b.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    }

    #[tokio::test]
    async fn signup_rejects_invalid_fields() {
        let app = api_only();
        let good = json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD });
        for (field, value) in [
            ("name", "  "),
            ("email", "not-an-email"),
            ("email", "a b@c"),
            ("password", "too short"),
        ] {
            let mut input = good.clone();
            input[field] = json!(value);
            let (status, _, body) = send_with(
                &app,
                Method::POST,
                "/api/auth/signup",
                HOST,
                &[],
                Some(input),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}={value}: {body}");
            assert!(json_of(&body)["error"].is_string());
        }
        // None of that created an account.
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(json_of(&body)["needs_setup"], true);
    }

    #[tokio::test]
    async fn the_login_cookie_has_the_agreed_attributes_and_only_its_hash_is_stored() {
        let (app, db) = app_with_db();
        let (_, headers, _) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[("user-agent", &"u".repeat(400))],
            Some(json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD })),
        )
        .await;
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        let token = set
            .strip_prefix("director_login=")
            .and_then(|rest| {
                rest.strip_suffix("; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000")
            })
            .unwrap_or_else(|| panic!("unexpected cookie: {set}"));
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));

        let (hash, user_agent): (String, String) = db
            .call(|conn| {
                conn.query_row("SELECT token_hash, user_agent FROM logins", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
            })
            .await
            .unwrap();
        assert_ne!(hash, token);
        assert_eq!(hash, crate::auth::hash_token(token));
        assert_eq!(user_agent.len(), 300);
    }

    #[tokio::test]
    async fn a_wrong_password_and_an_unknown_email_are_the_same_401() {
        let app = api_only();
        sign_up_as(&app, EMAIL).await;
        let attempt = |email: &'static str, password: &'static str| {
            let app = app.clone();
            async move {
                send_with(
                    &app,
                    Method::POST,
                    "/api/auth/signin",
                    HOST,
                    &[],
                    Some(json!({ "email": email, "password": password })),
                )
                .await
            }
        };
        let (wrong_status, wrong_headers, wrong_body) = attempt(EMAIL, "not the password!!").await;
        let (unknown_status, unknown_headers, unknown_body) =
            attempt("nobody@example.com", PASSWORD).await;
        assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_of(&wrong_body),
            json!({ "error": "wrong email or password" })
        );
        assert_eq!((wrong_status, wrong_body), (unknown_status, unknown_body));
        assert!(!wrong_headers.contains_key(header::SET_COOKIE));
        assert!(!unknown_headers.contains_key(header::SET_COOKIE));

        let (status, cookie) = sign_in_as(&app, " ADA@example.com ", PASSWORD).await;
        assert_eq!(status, StatusCode::OK);
        assert!(cookie.starts_with("director_login="));
    }

    #[tokio::test]
    async fn the_sixth_attempt_in_a_window_is_throttled_even_with_the_right_password() {
        let app = api_only();
        sign_up_as(&app, EMAIL).await;
        for _ in 0..5 {
            let (status, _) = sign_in_as(&app, EMAIL, "wrong password here").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, cookie) = sign_in_as(&app, EMAIL, PASSWORD).await;
        assert_eq!(
            (status, cookie.as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "")
        );
        // The block is per email.
        let (status, _) = sign_in_as(&app, "other@example.com", "wrong password here").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_expired_login_is_rejected() {
        let (app, db) = app_with_db();
        let cookie = sign_up_as(&app, EMAIL).await;
        assert_eq!(get_me(&app, &cookie).await.0, StatusCode::OK);

        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 second')",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(get_me(&app, &cookie).await.0, StatusCode::UNAUTHORIZED);
        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(json_of(&body)["user"], Value::Null);
    }

    #[tokio::test]
    async fn using_a_login_extends_it_at_most_once_an_hour() {
        let (app, db) = app_with_db();
        let cookie = sign_up_as(&app, EMAIL).await;
        let expiry = || async {
            db.call(|conn| {
                conn.query_row("SELECT expires_at FROM logins", [], |r| {
                    r.get::<_, String>(0)
                })
            })
            .await
            .unwrap()
        };
        // Seen two hours ago, one day from expiry.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET
                   last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours'),
                   expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 day')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, headers, _) = get_me(&app, &cookie).await;
        assert_eq!(status, StatusCode::OK);
        // Extended to about 30 days out, and the cookie's own lifetime renewed to match.
        let extended = expiry().await;
        let in_29_days: String = db
            .call(|c| {
                c.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+29 days')",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert!(extended > in_29_days, "{extended} vs {in_29_days}");
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=2592000")
        );

        // Used again right away: nothing written, no new cookie.
        let (_, headers, _) = get_me(&app, &cookie).await;
        assert_eq!(expiry().await, extended);
        assert!(!headers.contains_key(header::SET_COOKIE));
    }

    #[tokio::test]
    async fn changing_the_password_signs_out_every_other_login() {
        let app = api_only();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let as_user = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let new_password = "an entirely new passphrase";

        // A wrong current password, or a short new one, changes nothing.
        for body in [
            json!({ "current_password": "wrong wrong wrong", "new_password": new_password }),
            json!({ "current_password": PASSWORD, "new_password": "short" }),
        ] {
            let (status, _, _) =
                as_user(&first, Method::POST, "/api/me/password", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            as_user(&second, Method::GET, "/api/me", None).await.0,
            StatusCode::OK
        );

        let (status, _, _) = as_user(
            &first,
            Method::POST,
            "/api/me/password",
            Some(json!({ "current_password": PASSWORD, "new_password": new_password })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            as_user(&first, Method::GET, "/api/me", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            as_user(&second, Method::GET, "/api/me", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, EMAIL, PASSWORD).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, EMAIL, new_password).await.0,
            StatusCode::OK
        );
    }

    /// Only the server's owner sees the accounts and makes reset links, never for their own. A
    /// link sets the password once, before it expires, ends the account's other logins and signs
    /// this browser in, and a newer link replaces it. (Ten public requests: all this computer gets
    /// at once, `public_limit`.)
    #[tokio::test]
    async fn a_reset_link_from_the_servers_owner_sets_a_password_once() {
        let state = state_with(&[], None, SignUpRule::Open);
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let owner = sign_up_as(&app, EMAIL).await;
        let bob = sign_up_as(&app, "bob@example.com").await;
        let call = |cookie: &str, method: Method, uri: &str| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], None).await }
        };
        let reset = |token: &str, password: &str| {
            let body = json!({ "token": token, "password": password });
            let app = app.clone();
            async move { send_with(&app, Method::POST, "/api/auth/reset", HOST, &[], Some(body)).await }
        };

        let (status, _, body) = call(&owner, Method::GET, "/api/accounts").await;
        assert_eq!(status, StatusCode::OK);
        let emails: Vec<Value> = json_of(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|account| account["email"].clone())
            .collect();
        assert_eq!(emails, [json!(EMAIL), json!("bob@example.com")]);
        // Each with what its chats hold.
        assert_eq!(json_of(&body)[1]["chat_bytes"], 0);
        let (_, _, body) = call(&owner, Method::GET, "/api/auth").await;
        assert_eq!(json_of(&body)["server_owner"], true);
        assert_eq!(
            json_of(&body)["storage"],
            json!({ "bytes": 0, "limit": null }),
            "the owner has no limit"
        );
        let (_, _, body) = call(&bob, Method::GET, "/api/auth").await;
        assert_eq!(json_of(&body)["server_owner"], false);
        assert_eq!(
            json_of(&body)["storage"],
            json!({ "bytes": 0, "limit": crate::storage::Limits::DEFAULT.chats })
        );
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(json_of(&body)["storage"], Value::Null, "signed out");
        let (status, _, body) = call(&bob, Method::GET, "/api/me/storage").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (
                &json_of(&body)["biggest"],
                &json_of(&body)["wikis"][0]["personal"]
            ),
            (&json!([]), &json!(true))
        );
        for (cookie, uri, refused) in [
            (&bob, "/api/accounts", StatusCode::FORBIDDEN),
            (&bob, "/api/accounts/1/reset-link", StatusCode::FORBIDDEN),
            (
                &owner,
                "/api/accounts/1/reset-link",
                StatusCode::BAD_REQUEST,
            ),
            (&owner, "/api/accounts/99/reset-link", StatusCode::NOT_FOUND),
        ] {
            let method = if uri.ends_with("reset-link") {
                Method::POST
            } else {
                Method::GET
            };
            assert_eq!(call(cookie, method, uri).await.0, refused, "{uri}");
        }

        let link = || async {
            let (status, _, body) = call(&owner, Method::POST, "/api/accounts/2/reset-link").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            json_of(&body)["token"].as_str().unwrap().to_owned()
        };
        let replaced = link().await;
        let token = link().await;
        let new_password = "a passphrase from the reset";
        // Bob's passkey, lost with his password, goes with the reset.
        db.call(|conn| {
            conn.execute(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                 VALUES (2, 'Lost', x'02', '{}')",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            reset(&replaced, new_password).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(reset(&token, "short").await.0, StatusCode::BAD_REQUEST);
        let (status, headers, body) = reset(&token, new_password).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["email"], "bob@example.com");
        let passkeys: i64 = db
            .call(|conn| {
                conn.query_row(
                    "SELECT count(*) FROM passkeys WHERE user_id = 2",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(passkeys, 0);
        assert_eq!(get_me(&app, &cookie_pair(&headers)).await.0, StatusCode::OK);
        assert_eq!(get_me(&app, &bob).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            reset(&token, "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            sign_in_as(&app, "bob@example.com", PASSWORD).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, "bob@example.com", new_password).await.0,
            StatusCode::OK
        );

        let expired = link().await;
        db.call(|conn| {
            conn.execute(
                "UPDATE password_resets SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            reset(&expired, "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            reset("not a token", "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// A login made by approval may do everything but change security settings
    /// (`plans/sign-in-anywhere.md`, The rules); it may sign itself out.
    #[tokio::test]
    async fn a_limited_login_may_do_all_but_change_security_settings() {
        use crate::auth::LoginHow;

        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, LoginHow::Email).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        for (cookie, limited_too) in [(&limited, true), (&full, false)] {
            let (_, _, body) = call(cookie, Method::GET, "/api/auth", None).await;
            assert_eq!(json_of(&body)["limited"], limited_too);
        }
        let (_, _, body) = call(&full, Method::GET, "/api/me/logins", None).await;
        let logins = json_of(&body);
        assert_eq!(
            (&logins[0]["method"], &logins[0]["limited"]),
            (&json!("email"), &json!(true))
        );
        assert_eq!(
            (&logins[1]["method"], &logins[1]["limited"]),
            (&json!("password"), &json!(false))
        );
        let (limited_id, full_id) = (&logins[0]["id"], &logins[1]["id"]);
        let (_, _, body) = call(&full, Method::GET, "/api/me/passkeys", None).await;
        let passkey = &json_of(&body)[0]["id"];

        let password = json!({ "password": PASSWORD });
        let refused = [
            (
                Method::POST,
                "/api/me/password".to_owned(),
                Some(
                    json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" }),
                ),
            ),
            (
                Method::DELETE,
                format!("/api/me/passkeys/{passkey}"),
                Some(password.clone()),
            ),
            (Method::DELETE, format!("/api/me/logins/{full_id}"), None),
            (Method::DELETE, "/api/me".to_owned(), Some(password)),
            (Method::POST, "/api/accounts/2/reset-link".to_owned(), None),
            (
                Method::POST,
                "/api/orgs/1/invites".to_owned(),
                Some(json!({ "role": "member", "team_ids": [] })),
            ),
            (Method::DELETE, "/api/orgs/1".to_owned(), None),
            (
                Method::PATCH,
                "/api/orgs/1/members/1".to_owned(),
                Some(json!({ "role": "member" })),
            ),
            (Method::DELETE, "/api/orgs/1/members/1".to_owned(), None),
            (Method::DELETE, "/api/teams/1".to_owned(), None),
            (Method::PUT, "/api/teams/1/members/2".to_owned(), None),
            (Method::DELETE, "/api/teams/1/members/1".to_owned(), None),
        ];
        for (method, uri, body) in refused {
            let (status, _, said) = call(&limited, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {said}");
            assert!(said.contains("passkey on this device"), "{said}");
        }
        // Everything else, like renaming itself, and signing itself out.
        let rename = json!({ "name": "Ada L" });
        let (status, _, body) = call(&limited, Method::PATCH, "/api/me", Some(rename)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let own = format!("/api/me/logins/{limited_id}");
        assert_eq!(
            call(&limited, Method::DELETE, &own, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(get_me(&app, &limited).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &full).await.0, StatusCode::OK);
    }

    /// Using a login made by approval never moves its end, a day after it was made, and its
    /// cookie lasts no longer.
    #[tokio::test]
    async fn a_limited_login_ends_a_day_after_it_was_made() {
        let (app, db) = app_with_db();
        sign_up_as(&app, EMAIL).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Device).await;
        let ends = |db: Db| async move {
            db.call(|conn| {
                conn.query_row(
                    "SELECT expires_at, ends_at FROM logins WHERE method = 'device'",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
            })
            .await
        };
        let (expires, ends_at) = ends(db.clone()).await.unwrap();
        assert_eq!(expires, ends_at);
        // Last used two hours ago, so this use extends it, as far as its end.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, headers, _) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &limited)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        let max_age: u32 = set
            .split(';')
            .find_map(|part| part.trim().strip_prefix("Max-Age="))
            .unwrap()
            .parse()
            .unwrap();
        assert!((86_000..=86_400).contains(&max_age), "{set}");
        assert_eq!(ends(db).await.unwrap(), (expires, ends_at));
    }

    /// A password change ends the sign-ins begun with the old one: the attempts and the requests
    /// waiting for approval.
    #[tokio::test]
    async fn changing_the_password_ends_sign_ins_in_progress() {
        let app = api_only();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (begun, _) = password_step(&app).await;
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let waiting = json_of(&body)["request"].clone();
        let headers = [("cookie", full.as_str())];
        let change =
            json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" });
        let uri = "/api/me/password";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &headers, Some(change)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let input = json!({ "request": waiting });
        let uri = "/api/auth/signin/approval/wait";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::GONE);
        let input = json!({ "attempt": begun["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "the attempt from before is gone"
        );
    }

    #[tokio::test]
    async fn logins_can_be_listed_revoked_and_signed_out() {
        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let call = |cookie: &str, method: Method, uri: &str| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], None).await }
        };

        let (_, _, body) = call(&first, Method::GET, "/api/me/logins").await;
        let logins = json_of(&body);
        let logins = logins.as_array().unwrap();
        // Newest first; `current` marks the one this request used.
        assert_eq!(logins.len(), 2);
        assert_eq!(
            (logins[0]["current"].clone(), logins[1]["current"].clone()),
            (json!(false), json!(true))
        );
        let (newest, oldest) = (
            logins[0]["id"].as_i64().unwrap(),
            logins[1]["id"].as_i64().unwrap(),
        );
        assert!(newest > oldest);

        // Another account's login is a 404, not a deletion.
        let other_login: i64 = db
            .call(|conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (2, 'e@x', 'E', 'x')",
                    [],
                )?;
                conn.query_row(
                    "INSERT INTO logins (user_id, token_hash, expires_at)
                     VALUES (2, 'h', '9999-01-01T00:00:00.000Z') RETURNING id",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        let (status, _, _) = call(
            &first,
            Method::DELETE,
            &format!("/api/me/logins/{other_login}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(&first, Method::DELETE, "/api/me/logins/99999").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Revoking the other device leaves this one signed in and its cookie alone.
        let (status, headers, _) =
            call(&first, Method::DELETE, &format!("/api/me/logins/{newest}")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!headers.contains_key(header::SET_COOKIE));
        assert_eq!(
            call(&second, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(call(&first, Method::GET, "/api/me").await.0, StatusCode::OK);

        // Revoking the current one signs out and clears the cookie.
        let (status, headers, _) =
            call(&first, Method::DELETE, &format!("/api/me/logins/{oldest}")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(
            call(&first, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );

        // Sign out deletes this login and clears the cookie.
        let (_, third) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let (status, headers, _) = call(&third, Method::POST, "/api/auth/signout").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("director_login=;")
        );
        assert_eq!(
            call(&third, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn the_profile_name_can_be_changed() {
        let app = signed_in().await;
        let (status, body) = send(
            &app,
            Method::PATCH,
            "/api/me",
            HOST,
            Some(json!({ "name": " Ada L. " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["name"], "Ada L.");
        let (_, body) = send(&app, Method::GET, "/api/me", HOST, None).await;
        assert_eq!(json_of(&body)["name"], "Ada L.");
        let (status, _) = send(
            &app,
            Method::PATCH,
            "/api/me",
            HOST,
            Some(json!({ "name": " " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// Deleting an account needs its password, and is refused for the server's owner, while a chat
    /// of the account runs a turn, and while it is an org's only owner with others in it. Then its
    /// chats, machines and saved keys are gone, and the key store forgets them; an org it alone was
    /// in goes, and another account's chat left in one of its teams moves home; an org it shared
    /// stays.
    #[tokio::test]
    async fn deleting_an_account_takes_what_was_its_alone() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [acme_everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        let new_org = |name: &'static str| {
            let (app, bob) = (app.clone(), bob.clone());
            async move {
                let (status, org) = as_account(
                    &app,
                    &bob,
                    Method::POST,
                    "/api/orgs",
                    Some(json!({ "name": name })),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{org}");
                let id = org["id"].as_i64().unwrap();
                let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
                (id, team_id(org_named(&orgs, name), "Everyone"))
            }
        };
        // Bobco is Bob's alone; Shared he owns, and Ada is in it.
        let (bobco, bobco_everyone) = new_org("Bobco").await;
        let (shared, shared_everyone) = new_org("Shared").await;
        let (status, invite) = as_account(
            &app,
            &bob,
            Method::POST,
            &format!("/api/orgs/{shared}/invites"),
            Some(json!({ "role": "member", "team_ids": [shared_everyone] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{invite}");
        let accept = json!({ "token": invite["token"] });
        let (status, _) = as_account(
            &app,
            &ada,
            Method::POST,
            "/api/invites/accept",
            Some(accept),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Bob's chats at home and in Acme, his machine and a saved key; and a chat of Ada's left
        // in Bobco's team, whose model runs on Bob's machine.
        let bob_home = db
            .call(move |conn| crate::teams::personal(conn, bob_id))
            .await
            .unwrap()
            .unwrap()
            .id;
        let (bobs_chat, adas_chat) = db
            .call(move |conn| {
                let chat = |user, team_id| {
                    crate::sessions::create(
                        conn,
                        crate::sessions::Owner {
                            user,
                            team: team(team_id),
                        },
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )
                    .map(|session| session.id)
                };
                let bobs = chat(bob_id, bob_home)?;
                chat(bob_id, acme_everyone)?;
                let adas = chat(UserId(1), bobco_everyone)?;
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash) VALUES (?1, 'M', 'linux', 'h')",
                    [bob_id.0],
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET provider = 'machine', model_machine_id = ?2
                     WHERE id = ?1",
                    [adas, conn.last_insert_rowid()],
                )?;
                Ok((bobs, adas))
            })
            .await
            .unwrap();
        keys.save(team(bob_home), "OPENAI_API_KEY", "sk-bob-key-1234")
            .await
            .unwrap();
        let delete = |cookie: &str, password: &str| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            let body = json!({ "password": password });
            async move { as_account(&app, &cookie, Method::DELETE, "/api/me", Some(body)).await }
        };

        assert_eq!(delete(&ada, PASSWORD).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            delete(&bob, "not the password at all").await.0,
            StatusCode::BAD_REQUEST
        );
        let marking = db.clone();
        let mark = move |turn: Option<&'static str>| {
            let db = marking.clone();
            async move {
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE chat_sessions SET turn = ?2 WHERE id = ?1",
                        rusqlite::params![bobs_chat, turn],
                    )
                })
                .await
                .unwrap();
            }
        };
        mark(Some("messages")).await;
        let (status, refused) = delete(&bob, PASSWORD).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            refused["error"].as_str().unwrap().contains("running"),
            "{refused}"
        );
        mark(None).await;
        let (status, refused) = delete(&bob, PASSWORD).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            refused["error"].as_str().unwrap().contains("Shared"),
            "{refused}"
        );
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/orgs/{shared}/members/1"),
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, headers, _) = send_with(
            &app,
            Method::DELETE,
            "/api/me",
            HOST,
            &[("cookie", &bob)],
            Some(json!({ "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(get_me(&app, &bob).await.0, StatusCode::UNAUTHORIZED);
        assert!(keys.get(team(bob_home), "OPENAI_API_KEY").is_none());
        let (left, orgs, adas_now, ada_home) = db
            .call(move |conn| {
                let count = |sql: &str| conn.query_row(sql, [bob_id.0], |r| r.get::<_, i64>(0));
                let left = [
                    count("SELECT count(*) FROM users WHERE id = ?1")?,
                    count("SELECT count(*) FROM chat_sessions WHERE user_id = ?1")?,
                    count("SELECT count(*) FROM machines WHERE user_id = ?1")?,
                    count("SELECT count(*) FROM org_members WHERE user_id = ?1")?,
                ];
                let orgs: Vec<i64> = conn
                    .prepare("SELECT id FROM orgs WHERE personal_of IS NULL ORDER BY id")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                let adas_now: (i64, String, Option<i64>) = conn.query_row(
                    "SELECT team_id, provider, model_machine_id FROM chat_sessions WHERE id = ?1",
                    [adas_chat],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let ada_home = crate::teams::personal(conn, UserId(1))?.unwrap().id;
                Ok((left, orgs, adas_now, ada_home))
            })
            .await
            .unwrap();
        assert_eq!(left, [0, 0, 0, 0]);
        assert_eq!(orgs, [acme, shared], "Bobco ({bobco}) is gone");
        // Her chat is at home, and needs another model.
        assert_eq!(adas_now, (ada_home, "machine".to_owned(), None));
    }
}
