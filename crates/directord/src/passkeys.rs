//! Passkeys (WebAuthn): an account's second step at sign-in, after its password
//! (`plans/machine-trust.md`, piece 4). Every use of webauthn-rs in the daemon is here.
//!
//! A passkey is made by the user's authenticator (Face ID, Windows Hello, a phone, a security
//! key) for this server's domain alone, and every use asks the user to verify themselves (a PIN
//! or a biometric). The server keeps its public key. A ceremony begun and not finished is kept in
//! memory (`Pending`) under a random 256-bit token, usable once within 5 minutes (10 for a
//! sign-in, which may wait while the user turns their passkey provider on), one per account and
//! at most 256 of each kind at a time; a restart forgets them.
//!
//! The relying party is the server's public URL; on a server without one, `localhost` on any
//! port, which browsers treat as secure. A server reached by an IP address, a Tailscale name or
//! anything else can't use passkeys there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use webauthn_rs::prelude::{
    AuthenticationResult, CreationChallengeResponse, Passkey, PasskeyAuthentication,
    PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse, Url, Uuid, Webauthn, WebauthnBuilder, WebauthnError,
};

use crate::auth::{self, Auth, Caller, UserId};
use crate::device;
use crate::http::ApiError;
use crate::poison::exit_on_poison;

/// How long adding a passkey may take, from its start to its finish.
const ADDING_FOR: Duration = Duration::from_secs(5 * 60);
/// How long a sign-in's passkey step may take: long enough to turn on a password manager as
/// the phone's passkey provider and come back (`plans/sign-in-anywhere.md`, piece 2).
const SIGNING_IN_FOR: Duration = Duration::from_secs(10 * 60);
/// Most ceremonies of one kind waiting at once, one per account; past it, 503.
const MAX_PENDING: usize = 256;
/// How long a passkey tap for an approval or a Keep may take.
const CHECKING_FOR: Duration = Duration::from_secs(2 * 60);
/// A passkey added from a limited login is trusted by itself after this many days in which no
/// full login of the account was used: the case of losing every other device.
const WAITS_DAYS: u32 = 7;
/// How long after signing in a limited login may add a passkey without the password again.
const FRESH_LOGIN_MINUTES: u32 = 10;
/// Longest passkey name, in characters.
const NAME_MAX_CHARS: usize = 100;
/// The columns `info_from_row` reads, in its order.
const INFO_COLUMNS: &str = "id, name, created_at, last_used_at, aaguid, synced, added_user_agent, \
     used_user_agent, phone_used_at, waiting_since IS NOT NULL, added_how";

/// Passkey providers by the AAGUID their passkeys report when they're made, for the settings'
/// labels and the sign-in help (`plans/sign-in-anywhere.md`, piece 1). From the community list,
/// passkeydeveloper/passkey-authenticator-aaguids; a provider missing here shows as "Passkey".
const PROVIDERS: [(&str, &str); 11] = [
    (
        "ea9b8d66-4d01-1d21-3ce4-b6b48cb575d4",
        "Google Password Manager",
    ),
    ("fbfc3007-154e-4ecc-8c0b-6e020557d7bd", "iCloud Keychain"),
    ("dd4ec289-e01d-41c9-bb89-70fa845d4bf2", "iCloud Keychain"),
    ("d548826e-79b4-db40-a3d8-11116f7e8349", "Bitwarden"),
    ("bada5566-a7aa-401f-bd96-45619a55120d", "1Password"),
    ("531126d6-e717-415c-9320-3d9aa6981239", "Dashlane"),
    ("53414d53-554e-4700-0000-000000000000", "Samsung Pass"),
    ("adce0002-35bc-c60a-648b-0b25f1f05503", "Chrome on Mac"),
    ("08987058-cadc-4b81-b6e1-30de50dcbe96", "Windows Hello"),
    ("9ddd1817-af5a-4672-a2b9-3e3dd95000a9", "Windows Hello"),
    ("6028b017-b1d4-4c02-b4b3-afcdafc96bb2", "Windows Hello"),
];

/// The server's passkeys: where they're made for, and the ceremonies in progress.
pub struct Passkeys {
    /// The relying party and its id (the domain passkeys are made for); `None` when the server's
    /// address has no domain name to make them for.
    site: Option<(Webauthn, String)>,
    adding: Mutex<Pending<Adding>>,
    signing_in: Mutex<Pending<SigningIn>>,
    /// Passkey taps a full login makes before it approves a sign-in or keeps a waiting passkey.
    checking: Mutex<Pending<SigningIn>>,
}

/// A passkey being added: whose, and the state webauthn-rs finishes it with.
struct Adding {
    user: UserId,
    state: PasskeyRegistration,
}

/// A sign-in whose password checked out, waiting for its passkey.
struct SigningIn {
    user: UserId,
    state: PasskeyAuthentication,
}

/// A passkey as the account's settings list it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PasskeyInfo {
    pub id: i64,
    /// What the user called it: 1 to 100 characters.
    pub name: String,
    /// UTC, RFC 3339 with milliseconds.
    pub created_at: String,
    /// When it last signed in; `None`: never.
    pub last_used_at: Option<String>,
    /// Who keeps it, as its browser said when it was made: "iCloud Keychain", "Bitwarden".
    /// `None`: unknown.
    pub provider: Option<String>,
    /// Whether it syncs to its provider's other devices (its backup flag), as of its last use.
    pub synced: bool,
    /// The device it was added on: "Mac · Safari". `None`: unknown.
    pub added_on: Option<String>,
    /// The device it last signed in on. `None`: never, or unknown.
    pub last_used_on: Option<String>,
    /// Whether it was added or has signed in on a phone or tablet.
    pub on_phone: bool,
    /// Added from a limited login, it waits: its logins are limited too, and machines don't get
    /// it, until a full login keeps it (`POST /api/me/passkeys/:id/keep`).
    pub waiting: bool,
    /// For a passkey added from a limited login: where and how, shown next to Keep: "iPhone ·
    /// Safari, from 203.0.113.4, after an email sign-in".
    pub added_how: Option<String>,
}

/// `POST /api/me/passkey-check`'s answer: a passkey tap to make before approving a sign-in or
/// keeping a waiting passkey.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct PasskeyCheck {
    /// For the request the tap is for, within 2 minutes.
    pub check: String,
    /// For `navigator.credentials.get`, over the account's trusted passkeys.
    #[ts(type = "{ publicKey: PublicKeyCredentialRequestOptionsJSON }")]
    pub options: RequestChallengeResponse,
}

/// A passkey tap, for a request that needs one (`PasskeyCheck`).
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct CheckedPasskey {
    /// `PasskeyCheck::check`.
    pub check: String,
    /// What `navigator.credentials.get` signed, as JSON.
    #[ts(type = "AuthenticationResponseJSON")]
    pub credential: PublicKeyCredential,
}

/// `POST /api/me/passkeys`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct AddPasskey {
    /// The account's password; not needed within 10 minutes of signing in, when it was just
    /// typed (`plans/sign-in-anywhere.md`, piece 3).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub password: Option<String>,
}

/// The answer to `AddPasskey`: what the browser makes the passkey with.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct AddingPasskey {
    /// For `POST /api/me/passkeys/finish`, within 5 minutes.
    pub registration: String,
    /// For `navigator.credentials.create`, as JSON (binary fields in unpadded base64url).
    #[ts(type = "{ publicKey: PublicKeyCredentialCreationOptionsJSON }")]
    pub options: CreationChallengeResponse,
}

/// `POST /api/me/passkeys/finish`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct FinishPasskey {
    /// `AddingPasskey::registration`.
    pub registration: String,
    /// Trimmed; 1 to 100 characters.
    pub name: String,
    /// What `navigator.credentials.create` made, as JSON.
    #[ts(type = "RegistrationResponseJSON")]
    pub credential: RegisterPublicKeyCredential,
    /// The AAGUID in its authenticator data, in hex, which names its provider. Only a label: a
    /// browser that gets it wrong mislabels its own passkey.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub aaguid: Option<String>,
    /// The browser says a phone made it, through its phone sheet: a cross-platform
    /// authenticator reached over hybrid. Like `aaguid`, only a label, for the phone nudge.
    #[serde(default)]
    pub on_phone: bool,
}

/// `DELETE /api/me/passkeys/:id`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct RemovePasskey {
    /// The account's password.
    pub password: String,
}

impl Passkeys {
    /// For a server whose browsers come to `public_origin` (its https URL), or, without one, to
    /// `http://localhost` on any port. Off, with a warning, when that origin has no domain name.
    pub fn new(public_origin: Option<&str>) -> Self {
        let (origin, any_port) = match public_origin {
            Some(origin) => (origin, false),
            None => ("http://localhost", true),
        };
        let site = Url::parse(origin).ok().and_then(|url| {
            let rp_id = url.domain()?.to_owned();
            let webauthn = WebauthnBuilder::new(&rp_id, &url)
                .ok()?
                .rp_name("Director")
                .allow_any_port(any_port)
                .build()
                .ok()?;
            Some((webauthn, rp_id))
        });
        if site.is_none() {
            tracing::warn!(
                origin,
                "passkeys are off: the server's address has no domain name"
            );
        }
        Self {
            site,
            adding: Mutex::new(Pending::new(ADDING_FOR)),
            signing_in: Mutex::new(Pending::new(SIGNING_IN_FOR)),
            checking: Mutex::new(Pending::new(CHECKING_FOR)),
        }
    }

    /// Begins `user`'s sign-in step, their password having checked out: what the browser signs
    /// with one of `passkeys` (theirs, at least one), and the attempt `finish_sign_in` takes
    /// within 10 minutes. 503 where the server can no longer offer passkeys.
    pub fn start_sign_in(
        &self,
        user: UserId,
        passkeys: &[Passkey],
    ) -> Result<(String, RequestChallengeResponse), ApiError> {
        let webauthn = self.site.as_ref().map(|(webauthn, _)| webauthn).ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "this account signs in with a passkey, which this server's address can't offer; \
                 the server's owner can turn its passkeys off with `directord passkeys-off`",
            )
        })?;
        let (options, state) = webauthn
            .start_passkey_authentication(passkeys)
            .map_err(failed)?;
        let attempt = self
            .signing_in()
            .put(user, SigningIn { user, state }, Instant::now())?;
        Ok((attempt, options))
    }

    /// Whose sign-in `attempt` was, if `credential` answers it: signed here, by one of the
    /// passkeys it began with, with the user verified. An attempt is used once, right or
    /// wrong. 401 otherwise.
    pub fn finish_sign_in(
        &self,
        attempt: &str,
        credential: &PublicKeyCredential,
    ) -> Result<(UserId, AuthenticationResult), ApiError> {
        let signing_in = self
            .signing_in()
            .take(attempt, Instant::now())
            .ok_or_else(sign_in_refused)?;
        let webauthn = self.webauthn()?;
        let result = webauthn
            .finish_passkey_authentication(credential, &signing_in.state)
            .map_err(|err| {
                tracing::info!(error = ?err, "a passkey's sign-in answer was refused");
                sign_in_refused()
            })?;
        Ok((signing_in.user, result))
    }

    /// Begins a passkey tap by `user`, from a full login, before it approves a sign-in or keeps a
    /// waiting passkey: what the browser signs with one of `passkeys` (their trusted ones), and
    /// the check `finish_check` takes within 2 minutes.
    pub fn start_check(
        &self,
        user: UserId,
        passkeys: &[Passkey],
    ) -> Result<(String, RequestChallengeResponse), ApiError> {
        if passkeys.is_empty() {
            return Err(ApiError::bad_request("this account has no trusted passkey"));
        }
        let (options, state) = self
            .webauthn()?
            .start_passkey_authentication(passkeys)
            .map_err(failed)?;
        let check = self
            .checking()
            .put(user, SigningIn { user, state }, Instant::now())?;
        Ok((check, options))
    }

    /// The passkey that answered `user`'s `check` with `credential`: signed here, by one of the
    /// passkeys it began with, with the user verified. A check is used once, right or wrong. 403
    /// otherwise.
    pub fn finish_check(
        &self,
        user: UserId,
        check: &str,
        credential: &PublicKeyCredential,
    ) -> Result<AuthenticationResult, ApiError> {
        let refused = || {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "the passkey didn't verify, or took too long; try again",
            )
        };
        let checking = self
            .checking()
            .take(check, Instant::now())
            .filter(|checking| checking.user == user)
            .ok_or_else(refused)?;
        self.webauthn()?
            .finish_passkey_authentication(credential, &checking.state)
            .map_err(|err| {
                tracing::info!(error = ?err, "a passkey check was refused");
                refused()
            })
    }

    /// Drops `user`'s ceremonies in progress: adding, signing in and taps.
    pub fn forget_user(&self, user: UserId) {
        self.adding().forget(user);
        self.signing_in().forget(user);
        self.checking().forget(user);
    }

    /// Whose sign-in `attempt` is, while it's good.
    pub fn attempt_user(&self, attempt: &str) -> Option<UserId> {
        self.signing_in().peek(attempt, Instant::now())
    }

    /// Whose sign-in `attempt` was, using it up: for a sign-in approved instead of signed with a
    /// passkey (`approval`).
    pub fn take_attempt(&self, attempt: &str) -> Option<UserId> {
        self.signing_in()
            .take(attempt, Instant::now())
            .map(|signing_in| signing_in.user)
    }

    /// The domain passkeys are made for, when the server offers them.
    pub fn domain(&self) -> Option<&str> {
        self.site.as_ref().map(|(_, domain)| domain.as_str())
    }

    fn webauthn(&self) -> Result<&Webauthn, ApiError> {
        self.site
            .as_ref()
            .map(|(webauthn, _)| webauthn)
            .ok_or_else(|| {
                ApiError::bad_request(
                    "this server can't offer passkeys: its address needs a domain name (its https \
                 public URL, or localhost)",
                )
            })
    }

    fn adding(&self) -> MutexGuard<'_, Pending<Adding>> {
        self.adding
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the passkeys lock"))
    }

    fn signing_in(&self) -> MutexGuard<'_, Pending<SigningIn>> {
        self.signing_in
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the passkeys lock"))
    }

    fn checking(&self) -> MutexGuard<'_, Pending<SigningIn>> {
        self.checking
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the passkeys lock"))
    }
}

pub fn sign_in_refused() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "the passkey didn't verify, or the sign-in took too long; sign in again",
    )
}

/// Ceremonies begun and not finished, under random tokens: the newest of each account's, for
/// `lasts` each.
struct Pending<T> {
    by_token: HashMap<String, (Instant, UserId, T)>,
    lasts: Duration,
}

impl<T> Pending<T> {
    fn new(lasts: Duration) -> Self {
        Self {
            by_token: HashMap::new(),
            lasts,
        }
    }

    /// Keeps `user`'s `value` from `now` under a new token, in place of any earlier one of
    /// theirs, so one account can't use up every place; 503 when `MAX_PENDING` are waiting.
    fn put(&mut self, user: UserId, value: T, now: Instant) -> Result<String, ApiError> {
        let lasts = self.lasts;
        self.by_token
            .retain(|_, (at, of, _)| *of != user && now.duration_since(*at) < lasts);
        if self.by_token.len() >= MAX_PENDING {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many passkey requests are waiting; try again in a few minutes",
            ));
        }
        let (token, _) = auth::new_token()?;
        self.by_token.insert(token.clone(), (now, user, value));
        Ok(token)
    }

    /// Drops `user`'s value.
    fn forget(&mut self, user: UserId) {
        self.by_token.retain(|_, (_, of, _)| *of != user);
    }

    /// Whose value is under `token`, if it was kept less than `lasts` before `now`; it stays.
    fn peek(&self, token: &str, now: Instant) -> Option<UserId> {
        let (at, user, _) = self.by_token.get(token)?;
        (now.duration_since(*at) < self.lasts).then_some(*user)
    }

    /// The value under `token`, once, if it was kept less than `lasts` before `now`.
    fn take(&mut self, token: &str, now: Instant) -> Option<T> {
        let (at, _, value) = self.by_token.remove(token)?;
        (now.duration_since(at) < self.lasts).then_some(value)
    }
}

pub fn routes() -> Router<Arc<Auth>> {
    Router::new()
        .route("/me/passkeys", get(list).post(start_adding))
        .route("/me/passkeys/finish", post(finish_adding))
        .route("/me/passkeys/{id}", delete(remove))
        .route("/me/passkeys/{id}/keep", post(keep))
        .route("/me/passkey-check", post(start_check))
}

/// `GET /api/me/passkeys`: the caller's passkeys, oldest first.
async fn list(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<PasskeyInfo>>, ApiError> {
    let listed = auth
        .db()
        .call(move |conn| {
            settle_waiting(conn, user)?;
            infos(conn, user)
        })
        .await?;
    Ok(Json(listed))
}

/// `POST /api/me/passkeys`: begins adding a passkey, once the caller's password checks out
/// (`Auth::check_password`), or without it from a limited login made in the last 10 minutes:
/// what the browser makes it with, and the token `finish_adding` takes. 400 for a wrong or
/// missing password, or where the server can't offer passkeys.
async fn start_adding(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(Caller(caller)): Extension<Caller>,
    Json(input): Json<AddPasskey>,
) -> Result<Json<AddingPasskey>, ApiError> {
    match input.password {
        Some(password) => auth.check_password(Caller(caller), user, password).await?,
        // Only a limited login skips it, whose passkey then waits: a full login's would be
        // trusted at once, so a stolen fresh cookie mustn't make one.
        None if caller.is_some_and(|login| login.limited) => {
            let login = caller.map(|login| login.id);
            let fresh = auth
                .db()
                .call(move |conn| signed_in_lately(conn, login))
                .await?;
            if !fresh {
                return Err(ApiError::bad_request("enter your password"));
            }
        }
        None => return Err(ApiError::bad_request("enter your password")),
    }
    let webauthn = auth.passkeys().webauthn()?;
    let (handle, email, name, existing) = auth
        .db()
        .call(move |conn| {
            let handle = user_handle(conn, user)?;
            let (email, name) = conn.query_row(
                "SELECT email, name FROM users WHERE id = ?1",
                [user.0],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?;
            let existing = conn
                .prepare_cached("SELECT credential_id FROM passkeys WHERE user_id = ?1")?
                .query_map([user.0], |row| row.get::<_, Vec<u8>>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((handle, email, name, existing))
        })
        .await?;
    // An authenticator that holds one of these already makes no second passkey.
    let (options, state) = webauthn
        .start_passkey_registration(handle, &email, &name, Some(existing))
        .map_err(failed)?;
    let registration =
        auth.passkeys()
            .adding()
            .put(user, Adding { user, state }, Instant::now())?;
    Ok(Json(AddingPasskey {
        registration,
        options,
    }))
}

/// `POST /api/me/passkeys/finish`: keeps the passkey the browser made, under its name. 201 with
/// it. The account's first passkey signs out its other logins, which only a password made. 400
/// when the token is unknown, expired, used or another account's, or the answer doesn't verify.
async fn finish_adding(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(Caller(caller)): Extension<Caller>,
    headers: HeaderMap,
    Json(input): Json<FinishPasskey>,
) -> Result<(StatusCode, Json<PasskeyInfo>), ApiError> {
    let name = parse_name(&input.name)?;
    let webauthn = auth.passkeys().webauthn()?;
    let adding = auth
        .passkeys()
        .adding()
        .take(&input.registration, Instant::now())
        .filter(|adding| adding.user == user)
        .ok_or_else(|| {
            ApiError::bad_request("that passkey request expired or was used; add the passkey again")
        })?;
    let passkey = webauthn
        .finish_passkey_registration(&input.credential, &adding.state)
        .map_err(refused)?;
    let json = serde_json::to_string(&passkey).expect("a passkey always serializes");
    let credential_id = passkey.cred_id().clone();
    let synced = backed_up(&passkey);
    let aaguid = input.aaguid.as_deref().and_then(parse_aaguid);
    let user_agent = auth::user_agent(&headers);
    let on_phone = input.on_phone;
    // From a limited login, the passkey waits, and says where it came from.
    let waits = caller.is_some_and(|login| login.limited);
    let (device, address) = (
        user_agent.as_deref().and_then(device::label),
        auth.client_address(&headers),
    );
    // The login this request came with stays: it just proved the password and the passkey.
    let keep = caller.map_or(-1, |login| login.id);
    let added = auth
        .db()
        .call(move |conn| {
            let tx = conn.transaction()?;
            let first = !tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM passkeys WHERE user_id = ?1)",
                [user.0],
                |row| row.get::<_, bool>(0),
            )?;
            // A login made by approval says so; one made with a waiting passkey, by it.
            let method: Option<String> = tx
                .query_row("SELECT method FROM logins WHERE id = ?1", [keep], |row| {
                    row.get(0)
                })
                .optional()?;
            let added_how = waits.then(|| added_how(device, address, method.as_deref()));
            let inserted = tx.query_row(
                &format!(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey, aaguid, synced,
                         added_user_agent, phone_used_at, waiting_since, added_how)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                         CASE WHEN ?8 THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END,
                         CASE WHEN ?9 THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END, ?10)
                     RETURNING {INFO_COLUMNS}"
                ),
                params![
                    user.0,
                    name,
                    credential_id,
                    json,
                    aaguid,
                    synced,
                    user_agent,
                    on_phone,
                    waits,
                    added_how
                ],
                info_from_row,
            );
            let info = match inserted {
                Ok(info) => info,
                Err(rusqlite::Error::SqliteFailure(err, _))
                    if err.code == ErrorCode::ConstraintViolation =>
                {
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
            if first {
                tx.execute(
                    "DELETE FROM logins WHERE user_id = ?1 AND id <> ?2",
                    (user.0, keep),
                )?;
            }
            // A login made by approval moves onto the passkey it added: no longer a day's, it
            // lasts as any other, limited while the passkey waits.
            if matches!(method.as_deref(), Some("device" | "email")) {
                tx.execute(
                    "UPDATE logins SET method = 'passkey', passkey_id = ?2, ends_at = NULL,
                         expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+30 days')
                     WHERE id = ?1",
                    (keep, info.id),
                )?;
            }
            tx.commit()?;
            Ok(Some(info))
        })
        .await?
        .ok_or_else(|| ApiError::bad_request("that passkey is added already"))?;
    let mut said = format!(
        "A passkey named {} was added to your Director account{}.",
        added.name,
        added
            .added_on
            .as_deref()
            .map(|device| format!(" on {device}"))
            .unwrap_or_default()
    );
    if added.waiting {
        said.push_str(
            " It came from a sign-in without a passkey, so it waits until you keep it from a \
             device you're signed in on.",
        );
    }
    said.push_str(
        "\n\nIf it wasn't you, remove it in Settings, Security, and change your password.\n",
    );
    notify(&auth, user, "A passkey was added to Director", said);
    Ok((StatusCode::CREATED, Json(added)))
}

/// `DELETE /api/me/passkeys/:id`: removes one of the caller's passkeys, once their password
/// checks out, and signs out the logins it made. Without passkeys, signing in takes the password
/// alone again. 403 from a limited login; 404 when it isn't theirs.
async fn remove(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<RemovePasskey>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    auth.check_password(caller, user, input.password).await?;
    let removed: Option<String> = auth
        .db()
        .call(move |conn| {
            conn.query_row(
                "DELETE FROM passkeys WHERE id = ?1 AND user_id = ?2 RETURNING name",
                (id, user.0),
                |row| row.get(0),
            )
            .optional()
        })
        .await?;
    let Some(name) = removed else {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such passkey"));
    };
    notify(
        &auth,
        user,
        "A passkey was removed from Director",
        format!(
            "The passkey {name} was removed from your Director account, and the sign-ins made \
             with it ended.\n\nIf it wasn't you, change your password in Settings, Security.\n"
        ),
    );
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/me/passkey-check`: a passkey tap the caller's device makes before approving a
/// sign-in or keeping a waiting passkey, over the account's trusted passkeys. 403 from a limited
/// login.
async fn start_check(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<PasskeyCheck>, ApiError> {
    caller.require_full()?;
    let passkeys = auth.db().call(move |conn| trusted(conn, user)).await?;
    let (check, options) = auth.passkeys().start_check(user, &passkeys)?;
    Ok(Json(PasskeyCheck { check, options }))
}

/// `POST /api/me/passkeys/:id/keep`: trusts one of the caller's waiting passkeys, with a tap of a
/// trusted one (`PasskeyCheck`), so its logins are full. 403 from a limited login, or for a tap
/// that didn't verify; 404 when no such passkey waits.
async fn keep(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CheckedPasskey>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    let tapped = auth
        .passkeys()
        .finish_check(user, &input.check, &input.credential)?;
    let user_agent = auth::user_agent(&headers);
    let kept = auth
        .db()
        .call(move |conn| {
            let tx = conn.transaction()?;
            // The tapping passkey, removed since: it proves nothing.
            if mark_used(&tx, user, &tapped, user_agent.as_deref())?.is_none() {
                return Ok(None);
            }
            let kept = tx.execute(
                "UPDATE passkeys SET waiting_since = NULL
                 WHERE id = ?1 AND user_id = ?2 AND waiting_since IS NOT NULL",
                (id, user.0),
            )?;
            tx.commit()?;
            Ok(Some(kept))
        })
        .await?;
    match kept {
        None => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "that passkey was removed; try again",
        )),
        Some(0) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no such passkey is waiting",
        )),
        Some(_) => Ok(StatusCode::NO_CONTENT),
    }
}

/// Emails `user` a security notice, on a server that sends mail, without holding up the request:
/// a failure is logged (`mail::Mailer::send`).
fn notify(auth: &Arc<Auth>, user: UserId, subject: &'static str, body: String) {
    if auth.mailer().is_none() {
        return;
    }
    let auth = Arc::clone(auth);
    tokio::spawn(async move {
        let to: rusqlite::Result<String> = auth
            .db()
            .call(move |conn| {
                conn.query_row("SELECT email FROM users WHERE id = ?1", [user.0], |row| {
                    row.get(0)
                })
            })
            .await;
        if let (Ok(to), Some(mailer)) = (to, auth.mailer()) {
            let _ = mailer.send(&to, subject, body).await;
        }
    });
}

/// Where and how a passkey added from a limited login came: "iPhone · Safari, from
/// 203.0.113.4, after an email sign-in", for the full logins deciding whether to keep it.
fn added_how(device: Option<String>, address: Option<String>, method: Option<&str>) -> String {
    let mut said = device.unwrap_or_else(|| "An unknown device".to_owned());
    if let Some(address) = address {
        said.push_str(&format!(", from {address}"));
    }
    said.push_str(match method {
        Some("email") => ", after an email sign-in",
        Some("device") => ", after an approval",
        _ => ", from a login whose passkey waits",
    });
    said
}

/// Trusts `user`'s passkeys that have waited `WAITS_DAYS` while no full login of theirs was
/// used: whoever added them has lost every other device. While any full login is in use, a
/// waiting passkey waits until it's kept or removed. How many it trusted.
pub fn settle_waiting(conn: &Connection, user: UserId) -> rusqlite::Result<usize> {
    conn.execute(
        &format!(
            "UPDATE passkeys SET waiting_since = NULL
             WHERE user_id = ?1 AND waiting_since IS NOT NULL
                 AND waiting_since <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-{WAITS_DAYS} days')
                 AND NOT EXISTS (
                     SELECT 1 FROM logins
                     WHERE logins.user_id = ?1 AND logins.last_seen_at > passkeys.waiting_since
                         AND NOT {limited})",
            limited = auth::LOGIN_LIMITED
        ),
        [user.0],
    )
}

/// Whether `login` was made within `FRESH_LOGIN_MINUTES`, its password just typed.
fn signed_in_lately(conn: &Connection, login: Option<i64>) -> rusqlite::Result<bool> {
    let Some(login) = login else {
        return Ok(false);
    };
    let fresh: Option<bool> = conn
        .query_row(
            "SELECT created_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?2) FROM logins
             WHERE id = ?1",
            params![login, format!("-{FRESH_LOGIN_MINUTES} minutes")],
            |row| row.get(0),
        )
        .optional()?;
    Ok(fresh == Some(true))
}

/// `user`'s WebAuthn user handle, made the first time it's needed.
fn user_handle(conn: &Connection, user: UserId) -> rusqlite::Result<Uuid> {
    let stored: Option<String> = conn.query_row(
        "SELECT passkey_user FROM users WHERE id = ?1",
        [user.0],
        |row| row.get(0),
    )?;
    if let Some(handle) = stored.and_then(|handle| Uuid::parse_str(&handle).ok()) {
        return Ok(handle);
    }
    let handle = Uuid::new_v4();
    conn.execute(
        "UPDATE users SET passkey_user = ?2 WHERE id = ?1",
        params![user.0, handle.to_string()],
    )?;
    Ok(handle)
}

/// `user`'s passkeys as the settings list them, oldest first.
fn infos(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<PasskeyInfo>> {
    conn.prepare_cached(&format!(
        "SELECT {INFO_COLUMNS} FROM passkeys WHERE user_id = ?1 ORDER BY id"
    ))?
    .query_map([user.0], info_from_row)?
    .collect()
}

fn info_from_row(row: &rusqlite::Row) -> rusqlite::Result<PasskeyInfo> {
    let aaguid: Option<String> = row.get(4)?;
    let added_user_agent: Option<String> = row.get(6)?;
    let used_user_agent: Option<String> = row.get(7)?;
    let phone_used_at: Option<String> = row.get(8)?;
    Ok(PasskeyInfo {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
        last_used_at: row.get(3)?,
        provider: aaguid.as_deref().and_then(provider).map(str::to_owned),
        synced: row.get(5)?,
        added_on: added_user_agent.as_deref().and_then(device::label),
        last_used_on: used_user_agent.as_deref().and_then(device::label),
        waiting: row.get(9)?,
        added_how: row.get(10)?,
        on_phone: phone_used_at.is_some()
            || added_user_agent.as_deref().is_some_and(device::is_phone),
    })
}

/// The provider whose passkeys report `aaguid` (as `parse_aaguid` writes it), when it's one
/// `PROVIDERS` knows.
pub fn provider(aaguid: &str) -> Option<&'static str> {
    PROVIDERS
        .iter()
        .find(|(known, _)| *known == aaguid)
        .map(|(_, name)| *name)
}

/// An AAGUID as the browser sends it, 32 hex digits with or without dashes, lowercase and dashed;
/// `None` for anything else, or all zeros (no provider said).
fn parse_aaguid(raw: &str) -> Option<String> {
    let hex: String = raw.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32
        || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        || hex.bytes().all(|b| b == b'0')
    {
        return None;
    }
    let hex = hex.to_ascii_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Whether `passkey` said it's backed up or synced when it was made. webauthn-rs keeps the flag
/// in the credential, which only its serialized form shows.
fn backed_up(passkey: &Passkey) -> bool {
    serde_json::to_value(passkey).expect("a passkey always serializes")["cred"]["backup_state"]
        .as_bool()
        .unwrap_or(false)
}

/// How many passkeys `user` has: with any, signing in takes one after the password.
pub fn count(conn: &Connection, user: UserId) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT count(*) FROM passkeys WHERE user_id = ?1",
        [user.0],
        |row| row.get(0),
    )
}

/// The providers `user`'s passkeys are in, as far as their browsers said, each once, oldest
/// passkey first: for the sign-in help (`plans/sign-in-anywhere.md`, piece 2).
pub fn providers(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<String>> {
    let aaguids = conn
        .prepare_cached("SELECT aaguid FROM passkeys WHERE user_id = ?1 ORDER BY id")?
        .query_map([user.0], |row| row.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut names: Vec<String> = Vec::new();
    for name in aaguids
        .iter()
        .flatten()
        .filter_map(|aaguid| provider(aaguid))
    {
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// `directord passkeys-off <email>`: the way back in for an account that lost every passkey,
/// the server's owner above all (a reset link is for other accounts). Removes the account's
/// passkeys and its logins, so it signs in with its password alone. How many of each it
/// removed; `None` when no account has `email` (trimmed, lowercased).
pub fn turn_off(conn: &mut Connection, email: &str) -> rusqlite::Result<Option<(usize, usize)>> {
    let email = email.trim().to_lowercase();
    let tx = conn.transaction()?;
    let user: Option<i64> = tx
        .query_row("SELECT id FROM users WHERE email = ?1", [&email], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(user) = user else {
        return Ok(None);
    };
    let passkeys = tx.execute("DELETE FROM passkeys WHERE user_id = ?1", [user])?;
    let logins = tx.execute("DELETE FROM logins WHERE user_id = ?1", [user])?;
    tx.commit()?;
    Ok(Some((passkeys, logins)))
}

/// `user`'s passkeys, as webauthn-rs reads them: every one signs in, a waiting one to a limited
/// login.
pub fn stored(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Passkey>> {
    read_passkeys(conn, user, "")
}

/// `user`'s trusted passkeys, which alone may approve a sign-in or keep a waiting passkey.
pub fn trusted(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Passkey>> {
    read_passkeys(conn, user, "AND waiting_since IS NULL")
}

fn read_passkeys(conn: &Connection, user: UserId, only: &str) -> rusqlite::Result<Vec<Passkey>> {
    conn.prepare_cached(&format!(
        "SELECT passkey FROM passkeys WHERE user_id = ?1 {only} ORDER BY id"
    ))?
    .query_map([user.0], |row| {
        let json: String = row.get(0)?;
        serde_json::from_str(&json)
            .map_err(|err| crate::db::column_error(0, rusqlite::types::Type::Text, err))
    })?
    .collect()
}

/// Records that `user` signed in with the passkey `result` names, from `user_agent`: when, from
/// where, whether it syncs now, and its signature counter when that moved. Its id; `None` when
/// that passkey is gone, removed since the sign-in began.
pub fn mark_used(
    conn: &Connection,
    user: UserId,
    result: &AuthenticationResult,
    user_agent: Option<&str>,
) -> rusqlite::Result<Option<i64>> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, passkey FROM passkeys WHERE user_id = ?1 AND credential_id = ?2",
            params![user.0, result.cred_id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((id, json)) = row else {
        return Ok(None);
    };
    let mut passkey: Passkey = serde_json::from_str(&json)
        .map_err(|err| crate::db::column_error(1, rusqlite::types::Type::Text, err))?;
    if passkey.update_credential(result) == Some(true) {
        let json = serde_json::to_string(&passkey).expect("a passkey always serializes");
        conn.execute(
            "UPDATE passkeys SET passkey = ?2 WHERE id = ?1",
            params![id, json],
        )?;
    }
    let phone = user_agent.is_some_and(device::is_phone);
    conn.execute(
        "UPDATE passkeys SET last_used_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
             synced = ?2, used_user_agent = ?3,
             phone_used_at = CASE WHEN ?4 THEN strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 ELSE phone_used_at END
         WHERE id = ?1",
        params![id, result.backup_state(), user_agent, phone],
    )?;
    Ok(Some(id))
}

/// A passkey's name, trimmed: 1 to 100 characters.
fn parse_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
        return Err(ApiError::bad_request(format!(
            "a passkey's name is 1 to {NAME_MAX_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

/// webauthn-rs couldn't start a ceremony: a bug or a misconfiguration, not the user's doing.
fn failed(err: WebauthnError) -> ApiError {
    tracing::error!(error = ?err, "starting a passkey ceremony failed");
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

/// The browser's answer didn't verify. Why stays in the log.
fn refused(err: WebauthnError) -> ApiError {
    tracing::info!(error = ?err, "a passkey's answer was refused");
    ApiError::bad_request("your passkey's answer didn't verify; try again")
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::{Method, StatusCode, header};
    use base64::Engine;
    use serde_json::{Value, json};
    use std::time::Duration;

    use super::*;
    use crate::auth::SignUpRule;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, PASSWORD, add_passkey, api_only, app_with_db, app_with_mail, cookie_pair,
        get_me, json_of, login_made, passkey_step, password_step, send_with, sign_in_as,
        sign_up_as, state_with,
    };

    #[test]
    fn a_pending_ceremony_works_once_within_its_time_and_at_most_256_wait() {
        let mut pending = Pending::new(ADDING_FOR);
        let start = Instant::now();
        let ann = UserId(1);
        let token = pending.put(ann, 1, start).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(pending.take(&token, start), Some(1));
        assert_eq!(pending.take(&token, start), None, "used once");
        let late = pending.put(ann, 2, start).unwrap();
        assert_eq!(pending.take(&late, start + ADDING_FOR), None, "expired");
        let just_in_time = pending.put(ann, 3, start).unwrap();
        assert_eq!(
            pending.take(&just_in_time, start + ADDING_FOR - Duration::from_millis(1)),
            Some(3)
        );
        // One account's newest alone waits, so it can't fill every place.
        let older = pending.put(ann, 4, start).unwrap();
        for n in 0..MAX_PENDING {
            pending.put(ann, n, start).unwrap();
        }
        assert_eq!(pending.take(&older, start), None, "replaced");
        assert_eq!(pending.by_token.len(), 1);
        // Ann's, and one each for 255 others.
        for n in 1..MAX_PENDING {
            pending.put(UserId(n as i64 + 100), n, start).unwrap();
        }
        let full = pending.put(UserId(99), 0, start).unwrap_err();
        assert_eq!(
            axum::response::IntoResponse::into_response(full).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Expired ones make room.
        assert!(pending.put(UserId(99), 0, start + ADDING_FOR).is_ok());
    }

    #[test]
    fn passkeys_are_for_the_public_urls_domain_or_localhost() {
        assert_eq!(
            Passkeys::new(Some("https://director.example.com")).domain(),
            Some("director.example.com")
        );
        assert_eq!(Passkeys::new(None).domain(), Some("localhost"));
        // An address without a domain name can't have passkeys.
        assert_eq!(Passkeys::new(Some("https://203.0.113.5")).domain(), None);
    }

    #[test]
    fn a_soft_passkey_registers_and_its_stored_form_reads_back() {
        let passkeys = Passkeys::new(None);
        let webauthn = passkeys.webauthn().unwrap();
        let (options, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "a@example.com", "Ada", None)
            .unwrap();
        let soft = director_machine::lock::soft::SoftPasskey::new("http://localhost:7787");
        let answer = soft.register(&serde_json::to_value(&options).unwrap());
        let credential: RegisterPublicKeyCredential = serde_json::from_value(answer).unwrap();
        let passkey = webauthn
            .finish_passkey_registration(&credential, &state)
            .unwrap();
        let json = serde_json::to_string(&passkey).unwrap();
        let back: Passkey = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cred_id(), passkey.cred_id());
        // It signs in, verified; another key with its id doesn't.
        let mut soft = soft;
        let (options, state) = webauthn
            .start_passkey_authentication(std::slice::from_ref(&back))
            .unwrap();
        let options = serde_json::to_value(&options).unwrap();
        let answer: PublicKeyCredential = serde_json::from_value(soft.sign(&options)).unwrap();
        let result = webauthn
            .finish_passkey_authentication(&answer, &state)
            .unwrap();
        assert!(result.user_verified());
        assert_eq!(result.cred_id(), passkey.cred_id());
        let (options, state) = webauthn
            .start_passkey_authentication(std::slice::from_ref(&back))
            .unwrap();
        let options = serde_json::to_value(&options).unwrap();
        let mut forged =
            director_machine::lock::soft::SoftPasskey::new("http://localhost:7787").sign(&options);
        forged["id"] = soft.id().into();
        forged["rawId"] = soft.id().into();
        let forged: PublicKeyCredential = serde_json::from_value(forged).unwrap();
        assert!(
            webauthn
                .finish_passkey_authentication(&forged, &state)
                .is_err()
        );

        // From another origin, or without the user verifying: refused.
        for (origin, verifies) in [
            ("http://localhost.evil.example:7787", true),
            ("http://localhost:7787", false),
        ] {
            let (options, state) = webauthn
                .start_passkey_registration(Uuid::new_v4(), "a@example.com", "Ada", None)
                .unwrap();
            let mut soft = director_machine::lock::soft::SoftPasskey::new(origin);
            soft.verifies = verifies;
            let answer = soft.register(&serde_json::to_value(&options).unwrap());
            let credential: RegisterPublicKeyCredential = serde_json::from_value(answer).unwrap();
            assert!(
                webauthn
                    .finish_passkey_registration(&credential, &state)
                    .is_err(),
                "{origin} {verifies}"
            );
        }
    }

    #[tokio::test]
    async fn passkeys_off_removes_an_accounts_passkeys_and_logins_alone() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let removed = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                let bob = crate::sessions::tests::insert_user(conn, "bob@example.com");
                for (user, id) in [(ann, 1u8), (ann, 2), (bob, 3)] {
                    conn.execute(
                        "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                         VALUES (?1, 'Key', ?2, '{}')",
                        params![user.0, vec![id]],
                    )?;
                    conn.execute(
                        "INSERT INTO logins (user_id, token_hash, expires_at)
                         VALUES (?1, ?2, '9999-01-01T00:00:00.000Z')",
                        params![user.0, format!("h{id}")],
                    )?;
                }
                let removed = turn_off(conn, " Ann@Example.com ")?;
                let missing = turn_off(conn, "nobody@example.com")?;
                let left = (count(conn, ann)?, count(conn, bob)?);
                Ok((removed, missing, left))
            })
            .await
            .unwrap();
        assert_eq!(removed, (Some((2, 2)), None, (0, 1)));
    }

    #[test]
    fn a_name_is_trimmed_and_1_to_100_characters() {
        assert_eq!(parse_name("  Phone ").unwrap(), "Phone");
        assert_eq!(parse_name(&"é".repeat(100)).unwrap().chars().count(), 100);
        for bad in ["", "   ", &"x".repeat(101)] {
            assert!(parse_name(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_stored_passkey_is_its_owners_alone() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (ann, bob) = db
            .call(|conn| {
                Ok((
                    crate::sessions::tests::insert_user(conn, "ann@example.com"),
                    crate::sessions::tests::insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let passkeys = Passkeys::new(None);
        let webauthn = passkeys.webauthn().unwrap();
        let (options, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "ann@example.com", "Ann", None)
            .unwrap();
        let soft = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        let credential =
            serde_json::from_value(soft.register(&serde_json::to_value(&options).unwrap()))
                .unwrap();
        let passkey = webauthn
            .finish_passkey_registration(&credential, &state)
            .unwrap();
        let json = serde_json::to_string(&passkey).unwrap();
        let id = passkey.cred_id().clone();
        let (handle, again) = db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                     VALUES (?1, 'Phone', ?2, ?3)",
                    params![ann.0, id, json],
                )?;
                Ok((user_handle(conn, ann)?, user_handle(conn, ann)?))
            })
            .await
            .unwrap();
        assert_eq!(handle, again, "made once, then kept");
        let (mine, theirs, counted) = db
            .call(move |conn| {
                Ok((
                    stored(conn, ann)?,
                    stored(conn, bob)?,
                    (count(conn, ann)?, count(conn, bob)?),
                ))
            })
            .await
            .unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].cred_id(), passkey.cred_id());
        assert!(theirs.is_empty());
        assert_eq!(counted, (1, 0));

        // Signing in with it: each attempt once, and its use recorded for its owner alone.
        let mut soft = soft;
        let (attempt, options) = passkeys.start_sign_in(ann, &mine).unwrap();
        let options = serde_json::to_value(&options).unwrap();
        let answer: PublicKeyCredential = serde_json::from_value(soft.sign(&options)).unwrap();
        let (who, result) = passkeys.finish_sign_in(&attempt, &answer).unwrap();
        assert_eq!(who, ann);
        assert!(
            passkeys.finish_sign_in(&attempt, &answer).is_err(),
            "used once"
        );
        let (used, not_theirs, listed) = db
            .call(move |conn| {
                let used = mark_used(conn, ann, &result, Some(IPHONE))?.is_some();
                let not_theirs = mark_used(conn, bob, &result, Some(IPHONE))?.is_some();
                Ok((used, not_theirs, infos(conn, ann)?))
            })
            .await
            .unwrap();
        assert!(used && !not_theirs);
        let info = &listed[0];
        assert!(info.last_used_at.is_some());
        assert_eq!(info.last_used_on.as_deref(), Some("iPhone · Safari"));
        assert!(info.on_phone && !info.synced);
        assert_eq!(
            (info.provider.as_deref(), info.added_on.as_deref()),
            (None, None)
        );
    }

    const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) \
        AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";

    #[test]
    fn an_aaguid_names_its_provider() {
        let bitwarden = "d548826e-79b4-db40-a3d8-11116f7e8349";
        for raw in [bitwarden, "D548826E79B4DB40A3D811116F7E8349"] {
            assert_eq!(parse_aaguid(raw).as_deref(), Some(bitwarden), "{raw}");
        }
        assert_eq!(provider(bitwarden), Some("Bitwarden"));
        let unknown = parse_aaguid("0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(provider(&unknown), None);
        let zeros = "0".repeat(32);
        for bad in [
            "",
            "not hex",
            "d548826e",
            &zeros,
            "g548826e79b4db40a3d811116f7e8349",
        ] {
            assert_eq!(parse_aaguid(bad), None, "{bad:?}");
        }
        // The table is written as `parse_aaguid` writes, once each.
        for (aaguid, _) in PROVIDERS {
            assert_eq!(parse_aaguid(aaguid).as_deref(), Some(aaguid));
            assert_eq!(PROVIDERS.iter().filter(|(a, _)| *a == aaguid).count(), 1);
        }
    }

    #[tokio::test]
    async fn a_waiting_passkey_is_trusted_after_seven_days_without_a_full_login() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let settled = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                conn.execute(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey, waiting_since)
                     VALUES (?1, 'Phone', x'01', '{}',
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-8 days'))",
                    [ann.0],
                )?;
                // Its own login is limited, so it doesn't count.
                conn.execute(
                    "INSERT INTO logins (user_id, token_hash, method, passkey_id, last_seen_at,
                         expires_at)
                     VALUES (?1, 'own', 'passkey', 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
                         '9999-01-01T00:00:00.000Z')",
                    [ann.0],
                )?;
                // A full login, used in the last day: it waits.
                conn.execute(
                    "INSERT INTO logins (user_id, token_hash, method, last_seen_at, expires_at)
                     VALUES (?1, 'laptop', 'password',
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day'),
                         '9999-01-01T00:00:00.000Z')",
                    [ann.0],
                )?;
                let while_used = settle_waiting(conn, ann)?;
                // Not used since it was added: trusted.
                conn.execute(
                    "UPDATE logins SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now',
                         '-9 days') WHERE token_hash = 'laptop'",
                    [],
                )?;
                let unused = settle_waiting(conn, ann)?;
                Ok((while_used, unused, infos(conn, ann)?[0].waiting))
            })
            .await
            .unwrap();
        assert_eq!(settled, (0, 1, false));
    }

    #[tokio::test]
    async fn the_sign_in_help_names_each_known_provider_once() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let named = db
            .call(|conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                let bob = crate::sessions::tests::insert_user(conn, "bob@example.com");
                let keys = [
                    (ann, Some("d548826e-79b4-db40-a3d8-11116f7e8349")),
                    (ann, None),
                    (ann, Some("fbfc3007-154e-4ecc-8c0b-6e020557d7bd")),
                    (ann, Some("d548826e-79b4-db40-a3d8-11116f7e8349")),
                    (ann, Some("01234567-89ab-cdef-0123-456789abcdef")),
                    (bob, Some("bada5566-a7aa-401f-bd96-45619a55120d")),
                ];
                for (n, (user, aaguid)) in keys.into_iter().enumerate() {
                    conn.execute(
                        "INSERT INTO passkeys (user_id, name, credential_id, passkey, aaguid)
                         VALUES (?1, 'Key', ?2, '{}', ?3)",
                        params![user.0, vec![n as u8], aaguid],
                    )?;
                }
                providers(conn, ann)
            })
            .await
            .unwrap();
        assert_eq!(named, ["Bitwarden", "iCloud Keychain"]);
    }

    #[tokio::test]
    async fn a_synced_passkey_says_so_when_added_and_when_used() {
        let passkeys = Passkeys::new(None);
        let webauthn = passkeys.webauthn().unwrap();
        let mut synced = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        synced.synced = true;
        let device_bound = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        let mut made = Vec::new();
        for soft in [&synced, &device_bound] {
            let (options, state) = webauthn
                .start_passkey_registration(Uuid::new_v4(), "ann@example.com", "Ann", None)
                .unwrap();
            let credential =
                serde_json::from_value(soft.register(&serde_json::to_value(&options).unwrap()))
                    .unwrap();
            made.push(
                webauthn
                    .finish_passkey_registration(&credential, &state)
                    .unwrap(),
            );
        }
        assert!(backed_up(&made[0]) && !backed_up(&made[1]));

        // Its use refreshes the column, which a passkey added before migration 63 starts without.
        let db = crate::db::Db::open_in_memory().unwrap();
        let json = serde_json::to_string(&made[0]).unwrap();
        let id = made[0].cred_id().clone();
        let ann = db
            .call(move |conn| {
                let ann = crate::sessions::tests::insert_user(conn, "ann@example.com");
                conn.execute(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                     VALUES (?1, 'Phone', ?2, ?3)",
                    params![ann.0, id, json],
                )?;
                Ok(ann)
            })
            .await
            .unwrap();
        let (attempt, options) = passkeys.start_sign_in(ann, &made[..1]).unwrap();
        let options = serde_json::to_value(&options).unwrap();
        let answer: PublicKeyCredential = serde_json::from_value(synced.sign(&options)).unwrap();
        let (_, result) = passkeys.finish_sign_in(&attempt, &answer).unwrap();
        let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 \
                   (KHTML, like Gecko) Version/18.1 Safari/605.1.15";
        let listed = db
            .call(move |conn| {
                assert!(mark_used(conn, ann, &result, Some(mac))?.is_some());
                infos(conn, ann)
            })
            .await
            .unwrap();
        assert!(listed[0].synced);
        assert_eq!(listed[0].last_used_on.as_deref(), Some("Mac · Safari"));
        assert!(!listed[0].on_phone, "a Mac isn't a phone");
    }

    /// With a passkey, a right password gets an attempt and no login; the passkey's answer to it
    /// signs in. An attempt works once, and another key opens nothing. Without passkeys, the
    /// password alone signs in, as before.
    #[tokio::test]
    async fn signing_in_takes_the_passkey_after_the_password() {
        use director_machine::lock::soft::SoftPasskey;

        let app = api_only();
        let first = sign_up_as(&app, EMAIL).await;
        let (answer, cookie_set) = password_step(&app).await;
        assert_eq!(
            (&answer["step"], &answer["user"]["email"], cookie_set),
            (&json!("signed_in"), &json!(EMAIL), true)
        );

        let mut soft = add_passkey(&app, &first).await;
        let (step, cookie_set) = password_step(&app).await;
        assert_eq!((&step["step"], cookie_set), (&json!("passkey"), false));
        let options = &step["options"]["publicKey"];
        assert_eq!(
            (&options["rpId"], &options["userVerification"]),
            (&json!("localhost"), &json!("required"))
        );
        assert_eq!(options["allowCredentials"][0]["id"], soft.id());
        // For help when this device can't reach it: who keeps it, as its browser said.
        assert_eq!(step["providers"], json!(["Bitwarden"]));
        // Another passkey opens nothing, and spends the attempt.
        let stranger = SoftPasskey::new("http://localhost:7777").sign(&step["options"]);
        let (status, headers, _) = passkey_step(&app, &step["attempt"], stranger).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!headers.contains_key(header::SET_COOKIE));
        let late = soft.sign(&step["options"]);
        let (status, _, _) = passkey_step(&app, &step["attempt"], late).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the attempt was spent");

        // A fresh attempt, signed by the account's passkey: signed in.
        let (step, _) = password_step(&app).await;
        let answer = soft.sign(&step["options"]);
        let (status, headers, body) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["email"], EMAIL);
        let second = cookie_pair(&headers);
        assert_eq!(get_me(&app, &second).await.0, StatusCode::OK);
        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/me/passkeys",
            HOST,
            &[("cookie", &second)],
            None,
        )
        .await;
        let listed = json_of(&body);
        assert!(listed[0]["last_used_at"].is_string(), "{listed}");
    }

    /// A passkey removed after the password step opens nothing; with none left, the password
    /// alone signs in again.
    #[tokio::test]
    async fn a_removed_passkey_signs_nobody_in_and_without_one_the_password_does() {
        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let mut soft = add_passkey(&app, &first).await;
        let (step, _) = password_step(&app).await;
        db.call(|conn| conn.execute("DELETE FROM passkeys", []))
            .await
            .unwrap();
        let answer = soft.sign(&step["options"]);
        let (status, headers, _) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!headers.contains_key(header::SET_COOKIE));
        let (answer, cookie_set) = password_step(&app).await;
        assert_eq!((&answer["step"], cookie_set), (&json!("signed_in"), true));
    }

    /// A passkey request is its account's: another account can't finish it onto itself.
    #[tokio::test]
    async fn a_passkey_request_is_finished_by_its_own_account_alone() {
        use director_machine::lock::soft::SoftPasskey;

        let state = state_with(&[], None, SignUpRule::Open);
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ann = sign_up_as(&app, EMAIL).await;
        let bob = sign_up_as(&app, "bob@example.com").await;
        let password = json!({ "password": PASSWORD });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/passkeys",
            HOST,
            &[("cookie", &ann)],
            Some(password),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let adding = json_of(&body);
        let finish = json!({
            "registration": adding["registration"],
            "name": "Not mine",
            "credential": SoftPasskey::new("http://localhost:7777").register(&adding["options"]),
        });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/passkeys/finish",
            HOST,
            &[("cookie", &bob)],
            Some(finish),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let kept: i64 = db
            .call(|conn| conn.query_row("SELECT count(*) FROM passkeys", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(kept, 0);
    }

    /// Adds a software passkey from `cookie`'s login within 10 minutes of its sign-in, without
    /// the password: the passkey's answer.
    async fn add_passkey_fresh(app: &Router, cookie: &str) -> (StatusCode, Value) {
        let soft = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        let headers = [("cookie", cookie)];
        let uri = "/api/me/passkeys";
        let (status, _, body) =
            send_with(app, Method::POST, uri, HOST, &headers, Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let adding = json_of(&body);
        let finish = json!({
            "registration": adding["registration"],
            "name": "Phone",
            "credential": soft.register(&adding["options"]),
        });
        let uri = "/api/me/passkeys/finish";
        let (status, _, body) =
            send_with(app, Method::POST, uri, HOST, &headers, Some(finish)).await;
        (status, json_of(&body))
    }

    /// A passkey added from a limited login waits, and so does the login, which moves onto it,
    /// until a full login keeps it with a tap of a trusted passkey.
    #[tokio::test]
    async fn a_passkey_added_from_a_limited_login_waits_until_kept() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Email).await;
        let (status, added) = add_passkey_fresh(&app, &limited).await;
        assert_eq!(status, StatusCode::CREATED, "{added}");
        assert_eq!(added["waiting"], true);
        assert!(
            added["added_how"]
                .as_str()
                .unwrap()
                .ends_with("after an email sign-in"),
            "{added}"
        );
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let limited_now = |cookie: String| {
            let call = &call;
            async move {
                json_of(&call(&cookie, Method::GET, "/api/auth", None).await.2)["limited"].clone()
            }
        };
        assert_eq!(limited_now(limited.clone()).await, true);
        let (_, _, body) = call(&full, Method::GET, "/api/me/logins", None).await;
        assert_eq!(json_of(&body)[0]["method"], "passkey", "{body}");

        // The waiting login may neither tap nor keep.
        let check = "/api/me/passkey-check";
        assert_eq!(
            call(&limited, Method::POST, check, None).await.0,
            StatusCode::FORBIDDEN
        );
        let keep = format!("/api/me/passkeys/{}/keep", added["id"]);
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let kept = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        let (status, _, _) = call(&limited, Method::POST, &keep, Some(kept.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A full login keeps it, once; then its logins are full.
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let kept = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        let (status, _, body) = call(&full, Method::POST, &keep, Some(kept.clone())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(limited_now(limited.clone()).await, false);
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let again = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        assert_eq!(
            call(&full, Method::POST, &keep, Some(again)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// "Someone has your password; change it" clears them out: a new password removes every
    /// waiting passkey, and the logins it made.
    #[tokio::test]
    async fn changing_the_password_removes_waiting_passkeys() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Device).await;
        let (status, added) = add_passkey_fresh(&app, &limited).await;
        assert_eq!(status, StatusCode::CREATED, "{added}");
        assert!(
            added["added_how"]
                .as_str()
                .unwrap()
                .ends_with("after an approval")
        );
        let headers = [("cookie", full.as_str())];
        let change =
            json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/password",
            HOST,
            &headers,
            Some(change),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let left = json_of(&body);
        assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
        assert_eq!(left[0]["waiting"], false);
        assert_eq!(get_me(&app, &limited).await.0, StatusCode::UNAUTHORIZED);
    }

    /// On a server that sends mail, adding or removing a passkey tells the account by email.
    #[tokio::test]
    async fn a_passkey_added_or_removed_is_told_by_email() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let uri = format!("/api/me/passkeys/{}", json_of(&body)[0]["id"]);
        let password = json!({ "password": PASSWORD });
        let (status, _, _) =
            send_with(&app, Method::DELETE, &uri, HOST, &headers, Some(password)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // Sent in the background: within 10 s.
        let subjects = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let sent = stub.messages().await;
                if sent.len() == 2 {
                    break sent;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            subjects[0]
                .1
                .contains("Subject: A passkey was added to Director")
        );
        assert!(
            subjects[1]
                .1
                .contains("Subject: A passkey was removed from Director")
        );
        assert!(subjects[1].1.contains("Soft"), "names it");
    }

    /// A login made with a passkey goes when the passkey does.
    #[tokio::test]
    async fn removing_a_passkey_signs_out_the_logins_it_made() {
        let app = api_only();
        let full = sign_up_as(&app, EMAIL).await;
        let mut soft = add_passkey(&app, &full).await;
        let (step, _) = password_step(&app).await;
        let answer = soft.sign(&step["options"]);
        let (status, headers, body) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let by_passkey = cookie_pair(&headers);
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/logins", HOST, &headers, None).await;
        assert_eq!(json_of(&body)[0]["method"], "passkey");
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let uri = format!("/api/me/passkeys/{}", json_of(&body)[0]["id"]);
        let password = json!({ "password": PASSWORD });
        let (status, _, body) =
            send_with(&app, Method::DELETE, &uri, HOST, &headers, Some(password)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(get_me(&app, &by_passkey).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &full).await.0, StatusCode::OK);
    }

    /// Adding a passkey takes the password; the first one signs out every other login; removing
    /// one takes the password too.
    #[tokio::test]
    async fn passkeys_are_added_and_removed_with_the_password() {
        use director_machine::lock::soft::SoftPasskey;

        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let (_, _, body) = call(&first, Method::GET, "/api/auth", None).await;
        assert_eq!(json_of(&body)["passkeys"], "localhost");

        // A wrong password begins nothing.
        let wrong = json!({ "password": "not the password at all" });
        let (status, _, body) = call(&first, Method::POST, "/api/me/passkeys", Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A full login is always asked for the password, however new: one it adds is trusted.
        let (status, _, body) =
            call(&second, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A limited login isn't, within 10 minutes of signing in: its passkey waits.
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Email).await;
        let (status, _, body) =
            call(&limited, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-11 minutes')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, _, body) =
            call(&limited, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let start = || {
            let call = &call;
            let first = first.clone();
            async move {
                let password = json!({ "password": PASSWORD });
                let (status, _, body) =
                    call(&first, Method::POST, "/api/me/passkeys", Some(password)).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                json_of(&body)
            }
        };
        let adding = start().await;
        assert_eq!(adding["options"]["publicKey"]["rp"]["id"], "localhost");
        assert_eq!(adding["options"]["publicKey"]["user"]["name"], EMAIL);
        let soft = SoftPasskey::new("http://localhost:7777");
        let finish = |adding: &Value, name: &str| {
            json!({
                "registration": adding["registration"],
                "name": name,
                "credential": soft.register(&adding["options"]),
                "aaguid": "D548826E79B4DB40A3D811116F7E8349",
                "on_phone": true,
            })
        };
        // A blank name is refused before the request is used up.
        let (status, _, _) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, " ")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, " Phone ")),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let added = json_of(&body);
        assert_eq!(
            (&added["name"], &added["last_used_at"]),
            (&json!("Phone"), &json!(null))
        );
        // The browser's AAGUID names who keeps it; a soft passkey doesn't sync; the browser
        // said a phone made it.
        assert_eq!(
            (&added["provider"], &added["synced"], &added["on_phone"]),
            (&json!("Bitwarden"), &json!(false), &json!(true))
        );
        // Used once.
        let (status, _, _) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, "Phone")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The other login, made with the password alone, is signed out; this one isn't.
        assert_eq!(get_me(&app, &second).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &first).await.0, StatusCode::OK);
        let (_, _, body) = call(&first, Method::GET, "/api/me/passkeys", None).await;
        assert_eq!(json_of(&body).as_array().unwrap().len(), 1);

        // The same authenticator again: it's excluded, and refused if a browser sends it anyway.
        let again = start().await;
        assert_eq!(
            again["options"]["publicKey"]["excludeCredentials"][0]["id"],
            soft.id()
        );
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&again, "Again")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A credential another account holds is refused too.
        let other = SoftPasskey::new("http://localhost:7777");
        let other_id = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(other.id())
            .unwrap();
        let theirs: i64 = db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (2, 'e@x', 'E', 'x')",
                    [],
                )?;
                conn.query_row(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                     VALUES (2, 'Theirs', ?1, '{}') RETURNING id",
                    [other_id],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        let taken = start().await;
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(json!({
                "registration": taken["registration"],
                "name": "Taken",
                "credential": other.register(&taken["options"]),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("added already"), "{body}");

        // Removing takes the password; someone else's passkey is a 404.
        let id = added["id"].as_i64().unwrap();
        let uri = |id: i64| format!("/api/me/passkeys/{id}");
        let wrong = json!({ "password": "not the password at all" });
        let (status, _, _) = call(&first, Method::DELETE, &uri(id), Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let right = json!({ "password": PASSWORD });
        let (status, _, _) = call(&first, Method::DELETE, &uri(theirs), Some(right.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(&first, Method::DELETE, &uri(id), Some(right)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, _, body) = call(&first, Method::GET, "/api/me/passkeys", None).await;
        assert_eq!(json_of(&body), json!([]));
    }
}
