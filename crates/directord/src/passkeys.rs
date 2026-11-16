//! Passkeys (WebAuthn): an account's second step at sign-in, after its password
//! (`plans/machine-trust.md`, piece 4). Every use of webauthn-rs in the daemon is here.
//!
//! A passkey is made by the user's authenticator (Face ID, Windows Hello, a phone, a security
//! key) for this server's domain alone, and every use asks the user to verify themselves (a PIN
//! or a biometric). The server keeps its public key. A ceremony begun and not finished is kept in
//! memory (`Pending`) under a random 256-bit token, usable once within 5 minutes, at most 256 of
//! each kind at a time; a restart forgets them.
//!
//! The relying party is the server's public URL; on a server without one, `localhost` on any
//! port, which browsers treat as secure. A server reached by an IP address, a Tailscale name or
//! anything else can't use passkeys there.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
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
use crate::http::ApiError;

/// How long a ceremony may take, from its start to its finish.
const PENDING_FOR: Duration = Duration::from_secs(5 * 60);
/// Most ceremonies of one kind waiting at once; past it, 503.
const MAX_PENDING: usize = 256;
/// Longest passkey name, in characters.
const NAME_MAX_CHARS: usize = 100;

/// The server's passkeys: where they're made for, and the ceremonies in progress.
pub struct Passkeys {
    /// The relying party and its id (the domain passkeys are made for); `None` when the server's
    /// address has no domain name to make them for.
    site: Option<(Webauthn, String)>,
    adding: Mutex<Pending<Adding>>,
    signing_in: Mutex<Pending<SigningIn>>,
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
}

/// `POST /api/me/passkeys`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct AddPasskey {
    /// The account's password.
    pub password: String,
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
            adding: Mutex::new(Pending::default()),
            signing_in: Mutex::new(Pending::default()),
        }
    }

    /// Begins `user`'s sign-in step, their password having checked out: what the browser signs
    /// with one of `passkeys` (theirs, at least one), and the attempt `finish_sign_in` takes
    /// within 5 minutes. 503 where the server can no longer offer passkeys.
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
            .put(SigningIn { user, state }, Instant::now())?;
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
            .expect("the passkeys' lock is never poisoned")
    }

    fn signing_in(&self) -> MutexGuard<'_, Pending<SigningIn>> {
        self.signing_in
            .lock()
            .expect("the passkeys' lock is never poisoned")
    }
}

pub fn sign_in_refused() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "the passkey didn't verify, or the sign-in took too long; sign in again",
    )
}

/// Ceremonies begun and not finished, under random tokens.
struct Pending<T> {
    by_token: HashMap<String, (Instant, T)>,
}

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Self {
            by_token: HashMap::new(),
        }
    }
}

impl<T> Pending<T> {
    /// Keeps `value` from `now` under a new token; 503 when `MAX_PENDING` are waiting.
    fn put(&mut self, value: T, now: Instant) -> Result<String, ApiError> {
        self.by_token
            .retain(|_, (at, _)| now.duration_since(*at) < PENDING_FOR);
        if self.by_token.len() >= MAX_PENDING {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many passkey requests are waiting; try again in a few minutes",
            ));
        }
        let (token, _) = auth::new_token()?;
        self.by_token.insert(token.clone(), (now, value));
        Ok(token)
    }

    /// The value under `token`, once, if it was kept less than `PENDING_FOR` before `now`.
    fn take(&mut self, token: &str, now: Instant) -> Option<T> {
        let (at, value) = self.by_token.remove(token)?;
        (now.duration_since(at) < PENDING_FOR).then_some(value)
    }
}

pub fn routes() -> Router<Arc<Auth>> {
    Router::new()
        .route("/me/passkeys", get(list).post(start_adding))
        .route("/me/passkeys/finish", post(finish_adding))
        .route("/me/passkeys/{id}", delete(remove))
}

/// `GET /api/me/passkeys`: the caller's passkeys, oldest first.
async fn list(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<PasskeyInfo>>, ApiError> {
    let listed = auth.db().call(move |conn| infos(conn, user)).await?;
    Ok(Json(listed))
}

/// `POST /api/me/passkeys`: begins adding a passkey, once the caller's password checks out
/// (`Auth::check_password`): what the browser makes it with, and the token `finish_adding` takes.
/// 400 for a wrong password, or where the server can't offer passkeys.
async fn start_adding(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<AddPasskey>,
) -> Result<Json<AddingPasskey>, ApiError> {
    auth.check_password(user, input.password).await?;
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
    let registration = auth
        .passkeys()
        .adding()
        .put(Adding { user, state }, Instant::now())?;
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
            let inserted = tx.query_row(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                 VALUES (?1, ?2, ?3, ?4)
                 RETURNING id, name, created_at, last_used_at",
                params![user.0, name, credential_id, json],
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
            tx.commit()?;
            Ok(Some(info))
        })
        .await?
        .ok_or_else(|| ApiError::bad_request("that passkey is added already"))?;
    Ok((StatusCode::CREATED, Json(added)))
}

/// `DELETE /api/me/passkeys/:id`: removes one of the caller's passkeys, once their password
/// checks out. Without passkeys, signing in takes the password alone again. 404 when it isn't
/// theirs.
async fn remove(
    State(auth): State<Arc<Auth>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
    Json(input): Json<RemovePasskey>,
) -> Result<StatusCode, ApiError> {
    auth.check_password(user, input.password).await?;
    let removed = auth
        .db()
        .call(move |conn| {
            conn.execute(
                "DELETE FROM passkeys WHERE id = ?1 AND user_id = ?2",
                (id, user.0),
            )
        })
        .await?;
    if removed == 0 {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "no such passkey"));
    }
    Ok(StatusCode::NO_CONTENT)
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
    conn.prepare_cached(
        "SELECT id, name, created_at, last_used_at FROM passkeys WHERE user_id = ?1 ORDER BY id",
    )?
    .query_map([user.0], info_from_row)?
    .collect()
}

fn info_from_row(row: &rusqlite::Row) -> rusqlite::Result<PasskeyInfo> {
    Ok(PasskeyInfo {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
        last_used_at: row.get(3)?,
    })
}

/// How many passkeys `user` has: with any, signing in takes one after the password.
pub fn count(conn: &Connection, user: UserId) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT count(*) FROM passkeys WHERE user_id = ?1",
        [user.0],
        |row| row.get(0),
    )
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

/// `user`'s passkeys, as webauthn-rs reads them.
pub fn stored(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Passkey>> {
    conn.prepare_cached("SELECT passkey FROM passkeys WHERE user_id = ?1 ORDER BY id")?
        .query_map([user.0], |row| {
            let json: String = row.get(0)?;
            serde_json::from_str(&json).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    err.into(),
                )
            })
        })?
        .collect()
}

/// Records that `user` signed in with the passkey `result` names: when, and its signature
/// counter when that moved. False when that passkey is gone, removed since the sign-in began.
pub fn mark_used(
    conn: &Connection,
    user: UserId,
    result: &AuthenticationResult,
) -> rusqlite::Result<bool> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, passkey FROM passkeys WHERE user_id = ?1 AND credential_id = ?2",
            params![user.0, result.cred_id()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((id, json)) = row else {
        return Ok(false);
    };
    let mut passkey: Passkey = serde_json::from_str(&json).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, err.into())
    })?;
    if passkey.update_credential(result) == Some(true) {
        let json = serde_json::to_string(&passkey).expect("a passkey always serializes");
        conn.execute(
            "UPDATE passkeys SET passkey = ?2 WHERE id = ?1",
            params![id, json],
        )?;
    }
    conn.execute(
        "UPDATE passkeys SET last_used_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now') WHERE id = ?1",
        [id],
    )?;
    Ok(true)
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

/// A software passkey for tests: plays the user's authenticator, as a browser hands its answers
/// to the server. It signs ES256 with aws-lc-rs.
#[cfg(test)]
pub mod soft {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    /// The authenticator data's flags: user present, user verified, credential data included.
    const PRESENT: u8 = 0x01;
    const VERIFIED: u8 = 0x04;
    const ATTESTED: u8 = 0x40;

    pub struct SoftPasskey {
        key: EcdsaKeyPair,
        id: Vec<u8>,
        counter: u32,
        /// The origin its browser is on, as `clientDataJSON` says.
        pub origin: String,
        /// Whether it says the user verified themselves.
        pub verifies: bool,
    }

    impl SoftPasskey {
        /// Its credential id, as the browser gives it (unpadded base64url).
        pub fn id(&self) -> String {
            URL_SAFE_NO_PAD.encode(&self.id)
        }

        /// A new passkey whose browser is on `origin`.
        pub fn new(origin: &str) -> Self {
            let mut id = vec![0u8; 16];
            getrandom::fill(&mut id).unwrap();
            Self {
                key: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap(),
                id,
                counter: 0,
                origin: origin.to_owned(),
                verifies: true,
            }
        }

        /// `navigator.credentials.create`'s answer to `options` (`AddingPasskey::options`).
        pub fn register(&self, options: &Value) -> Value {
            let public_key = &options["publicKey"];
            let rp_id = public_key["rp"]["id"].as_str().unwrap();
            let client_data = self.client_data("webauthn.create", public_key);
            let point = self.key.public_key().as_ref();
            assert_eq!(
                (point.len(), point[0]),
                (65, 4),
                "an uncompressed P-256 point"
            );
            // The COSE key: {1: 2 (EC2), 3: -7 (ES256), -1: 1 (P-256), -2: x, -3: y}.
            let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01];
            cose.extend([0x21, 0x58, 32]);
            cose.extend(&point[1..33]);
            cose.extend([0x22, 0x58, 32]);
            cose.extend(&point[33..]);
            let mut auth_data = self.auth_data(rp_id, ATTESTED);
            auth_data.extend([0u8; 16]);
            auth_data.extend(u16::try_from(self.id.len()).unwrap().to_be_bytes());
            auth_data.extend(&self.id);
            auth_data.extend(cose);
            // {"fmt": "none", "attStmt": {}, "authData": auth_data}
            let mut attestation = vec![0xa3];
            attestation.extend(cbor_text("fmt"));
            attestation.extend(cbor_text("none"));
            attestation.extend(cbor_text("attStmt"));
            attestation.push(0xa0);
            attestation.extend(cbor_text("authData"));
            attestation.extend(cbor_bytes(&auth_data));
            json!({
                "id": URL_SAFE_NO_PAD.encode(&self.id),
                "rawId": URL_SAFE_NO_PAD.encode(&self.id),
                "type": "public-key",
                "response": {
                    "attestationObject": URL_SAFE_NO_PAD.encode(attestation),
                    "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data),
                    "transports": ["internal"],
                },
                "clientExtensionResults": {},
            })
        }

        /// `navigator.credentials.get`'s answer to `options` (`{ publicKey: ... }`), signed.
        pub fn sign(&mut self, options: &Value) -> Value {
            let public_key = &options["publicKey"];
            let rp_id = public_key["rpId"].as_str().unwrap();
            self.counter += 1;
            let client_data = self.client_data("webauthn.get", public_key);
            let auth_data = self.auth_data(rp_id, 0);
            let mut signed = auth_data.clone();
            signed.extend(Sha256::digest(&client_data));
            let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
            json!({
                "id": URL_SAFE_NO_PAD.encode(&self.id),
                "rawId": URL_SAFE_NO_PAD.encode(&self.id),
                "type": "public-key",
                "response": {
                    "authenticatorData": URL_SAFE_NO_PAD.encode(auth_data),
                    "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data),
                    "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
                    "userHandle": null,
                },
                "clientExtensionResults": {},
            })
        }

        fn client_data(&self, kind: &str, public_key: &Value) -> Vec<u8> {
            serde_json::to_vec(&json!({
                "type": kind,
                "challenge": public_key["challenge"],
                "origin": self.origin,
                "crossOrigin": false,
            }))
            .unwrap()
        }

        /// The RP id's hash, the flags (with `extra`), and the counter.
        fn auth_data(&self, rp_id: &str, extra: u8) -> Vec<u8> {
            let verified = if self.verifies { VERIFIED } else { 0 };
            let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
            data.push(PRESENT | verified | extra);
            data.extend(self.counter.to_be_bytes());
            data
        }
    }

    fn cbor_text(text: &str) -> Vec<u8> {
        let mut out = vec![0x60 | u8::try_from(text.len()).unwrap()];
        out.extend(text.as_bytes());
        out
    }

    fn cbor_bytes(bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![0x59];
        out.extend(u16::try_from(bytes.len()).unwrap().to_be_bytes());
        out.extend(bytes);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_ceremony_works_once_within_five_minutes_and_at_most_256_wait() {
        let mut pending = Pending::default();
        let start = Instant::now();
        let token = pending.put(1, start).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(pending.take(&token, start), Some(1));
        assert_eq!(pending.take(&token, start), None, "used once");
        let late = pending.put(2, start).unwrap();
        assert_eq!(pending.take(&late, start + PENDING_FOR), None, "expired");
        let just_in_time = pending.put(3, start).unwrap();
        assert_eq!(
            pending.take(
                &just_in_time,
                start + PENDING_FOR - Duration::from_millis(1)
            ),
            Some(3)
        );
        for n in 0..MAX_PENDING {
            pending.put(n, start).unwrap();
        }
        let full = pending.put(0, start).unwrap_err();
        assert_eq!(
            axum::response::IntoResponse::into_response(full).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Expired ones make room.
        assert!(pending.put(0, start + PENDING_FOR).is_ok());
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
        let soft = soft::SoftPasskey::new("http://localhost:7787");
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
        let mut forged = soft::SoftPasskey::new("http://localhost:7787").sign(&options);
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
            let mut soft = soft::SoftPasskey::new(origin);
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
        let soft = soft::SoftPasskey::new("http://localhost:7777");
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
        let (used, not_theirs, last_used) = db
            .call(move |conn| {
                let used = mark_used(conn, ann, &result)?;
                let not_theirs = mark_used(conn, bob, &result)?;
                let last_used: Option<String> =
                    conn.query_row("SELECT last_used_at FROM passkeys", [], |row| row.get(0))?;
                Ok((used, not_theirs, last_used))
            })
            .await
            .unwrap();
        assert!(used && !not_theirs);
        assert!(last_used.is_some());
    }
}
