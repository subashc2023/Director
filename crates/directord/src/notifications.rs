//! Notifications when Director needs you (`plans/notifications.md`): the browsers that get them
//! (a push subscription per login), Director's push key, and each account's two settings.

mod deliver;
mod presence;
mod send;
mod sweep;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use reqwest::header::HeaderValue;
use rusqlite::{Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::{Caller, UserId};
use crate::db::Db;
use crate::http::ApiError;
use crate::keys::Keys;
use crate::mail::Mailer;
use crate::push::Vapid;

/// The name the push key is sealed under (`Keys::seal_own`).
const KEY_NAME: &str = "push_key";
/// Longer than any push service's endpoint (Apple's, Google's and Mozilla's are about 200).
const MAX_ENDPOINT: usize = 1024;

pub struct Notifier {
    db: Db,
    vapid: Vapid,
    /// Who sends, for push services (VAPID's `sub`): this server's address.
    subject: String,
    /// How this server sends mail, when it does, for the email setting.
    mailer: Option<Mailer>,
    /// When each chat or schedule was last emailed about, by push topic: at most once an hour.
    emailed: Mutex<HashMap<String, Instant>>,
    /// Held to `web_fetch`'s guard (`web::guarded_client`).
    client: reqwest::Client,
    /// Pushes to loopback over http, in a test.
    allow_loopback: bool,
    /// The `Authorization` header for each push service's origin, and when it was made.
    jwts: Mutex<HashMap<String, (String, Instant)>>,
    /// Which accounts are here.
    presence: presence::Presence,
}

impl Notifier {
    /// Opens Director's push key, making one the first time. When the saved one doesn't open
    /// (`secret.key` was lost or replaced), a new one replaces it and every device goes with it:
    /// their push services would refuse the new key, so each turns notifications on again.
    pub async fn load(
        db: Db,
        keys: &Keys,
        subject: String,
        mailer: Option<Mailer>,
    ) -> Result<Self, String> {
        let sealed: Option<Vec<u8>> = db
            .call(|conn| {
                conn.query_row("SELECT sealed FROM push_key", [], |row| row.get(0))
                    .optional()
            })
            .await
            .map_err(|err| format!("reading the push key: {err}"))?;
        let opened = sealed.as_ref().map(|sealed| {
            keys.open_own(KEY_NAME, sealed)
                .and_then(|pkcs8| URL_SAFE_NO_PAD.decode(pkcs8.expose()).ok())
                .and_then(|pkcs8| Vapid::from_pkcs8(&pkcs8).ok())
        });
        let vapid = match opened {
            Some(Some(vapid)) => vapid,
            lost => {
                if lost.is_some() {
                    tracing::warn!(
                        "the push key doesn't open with secret.key: making a new one; devices turn notifications on again"
                    );
                }
                let (vapid, pkcs8) = Vapid::generate()?;
                let sealed = keys.seal_own(KEY_NAME, &URL_SAFE_NO_PAD.encode(pkcs8));
                db.call(move |conn| {
                    let tx = conn.transaction()?;
                    tx.execute("DELETE FROM push_subscriptions", [])?;
                    tx.execute(
                        "INSERT OR REPLACE INTO push_key (id, sealed) VALUES (1, ?1)",
                        [sealed],
                    )?;
                    tx.commit()
                })
                .await
                .map_err(|err| format!("saving the push key: {err}"))?;
                vapid
            }
        };
        Ok(Self::new(db, vapid, subject, mailer, false))
    }

    fn new(
        db: Db,
        vapid: Vapid,
        subject: String,
        mailer: Option<Mailer>,
        allow_loopback: bool,
    ) -> Self {
        Self {
            db,
            vapid,
            subject,
            mailer,
            emailed: Mutex::default(),
            client: crate::web::guarded_client(send::TIMEOUT, allow_loopback),
            allow_loopback,
            jwts: Mutex::default(),
            presence: presence::Presence::default(),
        }
    }

    /// A notifier with a key of its own, saved nowhere, on a server that sends no mail, that
    /// pushes to loopback over http.
    #[cfg(test)]
    pub fn for_test(db: Db) -> Self {
        let vapid = Vapid::generate().unwrap().0;
        Self::new(db, vapid, "https://director.example.com".into(), None, true)
    }
}

/// `GET /api/notifications`.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct Notifications {
    /// The key browsers subscribe with (`applicationServerKey`), base64url.
    pub key: String,
    pub devices: Vec<PushDevice>,
    /// Whether finished work sends one.
    pub finished: bool,
    /// Whether they go by email too; `None` when this server sends no mail.
    pub email: Option<bool>,
}

/// A browser that gets this account's notifications.
#[derive(Serialize, TS)]
#[ts(export)]
pub struct PushDevice {
    pub id: i64,
    /// Its login's browser, as it named itself.
    pub user_agent: Option<String>,
    /// A short name for it ("iPhone · Safari"), when its browser is one `device::label` knows.
    pub device: Option<String>,
    pub created_at: String,
    /// The browser asking.
    pub this_device: bool,
}

/// `POST /api/notifications/devices`: a browser's push subscription, as `toJSON` gives it.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewPushDevice {
    pub endpoint: String,
    /// The browser's public key and secret, base64url.
    pub p256dh: String,
    pub auth: String,
}

/// `PATCH /api/notifications`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NotificationsPatch {
    #[ts(optional)]
    pub finished: Option<bool>,
    #[ts(optional)]
    pub email: Option<bool>,
}

pub fn routes() -> Router<Arc<Notifier>> {
    Router::new()
        .route("/notifications", get(show).patch(change))
        .route("/notifications/devices", post(add_device))
        .route("/notifications/devices/{id}", delete(remove_device))
        .route("/notifications/test", post(send::test))
        .route("/presence", post(presence::beat))
}

async fn show(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Notifications>, ApiError> {
    let login = caller.0.map(|login| login.id);
    let (devices, finished, email) = notifier
        .db
        .call(move |conn| {
            let (finished, email) = conn.query_row(
                "SELECT notify_finished, notify_email FROM users WHERE id = ?1",
                [user.0],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((devices(conn, user, login)?, finished, email))
        })
        .await?;
    Ok(Json(Notifications {
        key: notifier.vapid.public_key(),
        devices,
        finished,
        email: notifier.mailer.is_some().then_some(email),
    }))
}

fn devices(
    conn: &Connection,
    user: UserId,
    login: Option<i64>,
) -> rusqlite::Result<Vec<PushDevice>> {
    conn.prepare(
        "SELECT s.id, l.user_agent, s.created_at, s.login_id IS ?2
         FROM push_subscriptions s JOIN logins l ON l.id = s.login_id
         WHERE l.user_id = ?1 ORDER BY s.id",
    )?
    .query_map((user.0, login), |row| {
        let user_agent: Option<String> = row.get(1)?;
        Ok(PushDevice {
            id: row.get(0)?,
            device: user_agent.as_deref().and_then(crate::device::label),
            user_agent,
            created_at: row.get(2)?,
            this_device: row.get(3)?,
        })
    })?
    .collect()
}

/// `PATCH /api/notifications`: 204.
async fn change(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Json(patch): Json<NotificationsPatch>,
) -> Result<StatusCode, ApiError> {
    notifier
        .db
        .call(move |conn| {
            conn.execute(
                "UPDATE users SET notify_finished = COALESCE(?2, notify_finished),
                                  notify_email = COALESCE(?3, notify_email)
                 WHERE id = ?1",
                (user.0, patch.finished, patch.email),
            )
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/notifications/devices`: saves the browser's subscription for this login, in place
/// of the one it had and of any other with the same endpoint. 201 with the device; 400 for an
/// endpoint that isn't a public https URL or keys that aren't a browser's.
async fn add_device(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(device): Json<NewPushDevice>,
) -> Result<(StatusCode, Json<PushDevice>), ApiError> {
    let login = caller
        .0
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "sign in first"))?;
    let (endpoint, p256dh, auth) = check(&device).map_err(ApiError::bad_request)?;
    let saved = notifier
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM push_subscriptions WHERE login_id = ?1 OR endpoint = ?2",
                (login.id, endpoint.as_str()),
            )?;
            tx.execute(
                "INSERT INTO push_subscriptions (login_id, endpoint, p256dh, auth) VALUES (?1, ?2, ?3, ?4)",
                (login.id, endpoint.as_str(), p256dh, auth),
            )?;
            let id = tx.last_insert_rowid();
            let saved = devices(&tx, user, Some(login.id))?.into_iter().find(|device| device.id == id);
            tx.commit()?;
            Ok(saved)
        })
        .await?;
    tracing::info!(
        user_id = user.0,
        login_id = login.id,
        "notifications on for a device"
    );
    let saved = saved.expect("the device was just saved for this account");
    Ok((StatusCode::CREATED, Json(saved)))
}

/// The endpoint and the keys, decoded, if they are a browser's: an https URL whose host isn't a
/// private address (a name is checked when it's resolved, at each send), a P-256 point and a
/// 16-byte secret.
fn check(device: &NewPushDevice) -> Result<(String, Vec<u8>, Vec<u8>), String> {
    let url = Url::parse(&device.endpoint).map_err(|_| "the endpoint isn't a URL")?;
    if url.scheme() != "https"
        || device.endpoint.len() > MAX_ENDPOINT
        || HeaderValue::from_str(url.as_str()).is_err()
    {
        return Err("the endpoint must be an https URL".into());
    }
    let host = url.host_str().unwrap_or_default();
    let private = match host.trim_start_matches('[').trim_end_matches(']').parse() {
        Ok(ip) => !crate::web::public(ip),
        Err(_) => host.is_empty(),
    };
    if private {
        return Err("the endpoint must be on the public internet".into());
    }
    let decode = |text: &str| URL_SAFE_NO_PAD.decode(text.trim_end_matches('='));
    let p256dh = decode(&device.p256dh)
        .ok()
        .filter(|key| key.len() == 65 && key[0] == 4);
    let auth = decode(&device.auth).ok().filter(|auth| auth.len() == 16);
    let (Some(p256dh), Some(auth)) = (p256dh, auth) else {
        return Err("the subscription's keys aren't a browser's".into());
    };
    Ok((url.to_string(), p256dh, auth))
}

/// `DELETE /api/notifications/devices/:id`: 204, or 404 unless it's this account's.
async fn remove_device(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let removed = notifier
        .db
        .call(move |conn| {
            conn.execute(
                "DELETE FROM push_subscriptions
                 WHERE id = ?2 AND login_id IN (SELECT id FROM logins WHERE user_id = ?1)",
                (user.0, id),
            )
        })
        .await?;
    match removed {
        0 => Err(ApiError::new(StatusCode::NOT_FOUND, "no such device")),
        _ => Ok(StatusCode::NO_CONTENT),
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::auth::LoginRef;
    use crate::sessions::tests::insert_user;

    const ENDPOINT: &str = "https://web.push.apple.com/QGuQyavXutnMH";
    const SUBJECT: &str = "https://director.example.com";
    // RFC 8291's example browser.
    const P256DH: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    fn insert_login(conn: &Connection, user: UserId) -> LoginRef {
        conn.execute(
            "INSERT INTO logins (user_id, token_hash, user_agent, expires_at)
             VALUES (?1, hex(randomblob(16)), 'Safari', '2999-01-01')",
            [user.0],
        )
        .unwrap();
        LoginRef {
            id: conn.last_insert_rowid(),
            user_id: user.0,
            limited: false,
        }
    }

    /// Ada with two logins and Bob with one.
    async fn setup(sends_mail: bool) -> (Db, Arc<Notifier>, [LoginRef; 3]) {
        let db = Db::open_in_memory().unwrap();
        let logins = db
            .call(|conn| {
                let (ada, bob) = (
                    insert_user(conn, "ada@example.com"),
                    insert_user(conn, "bob@example.com"),
                );
                Ok([
                    insert_login(conn, ada),
                    insert_login(conn, ada),
                    insert_login(conn, bob),
                ])
            })
            .await
            .unwrap();
        let keys = Keys::for_test(db.clone(), &[]);
        let notifier = Arc::new(
            Notifier::load(
                db.clone(),
                &keys,
                SUBJECT.into(),
                sends_mail.then(|| Mailer::stub(SUBJECT).0),
            )
            .await
            .unwrap(),
        );
        (db, notifier, logins)
    }

    async fn send(
        notifier: &Arc<Notifier>,
        login: LoginRef,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let app = routes()
            .layer(Extension(UserId(login.user_id)))
            .layer(Extension(Caller(Some(login))))
            .with_state(Arc::clone(notifier));
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        let body = body.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn device(endpoint: &str) -> Option<Value> {
        Some(json!({ "endpoint": endpoint, "p256dh": P256DH, "auth": AUTH }))
    }

    async fn listed(notifier: &Arc<Notifier>, login: LoginRef) -> Vec<(i64, bool)> {
        let (status, body) = send(notifier, login, Method::GET, "/notifications", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let devices = body["devices"].as_array().unwrap();
        devices
            .iter()
            .map(|device| {
                (
                    device["id"].as_i64().unwrap(),
                    device["this_device"].as_bool().unwrap(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn a_device_belongs_to_its_login_and_goes_with_it() {
        let (db, notifier, [phone, laptop, _]) = setup(false).await;
        let (status, saved) = send(
            &notifier,
            phone,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{saved}");
        assert_eq!(
            (saved["user_agent"].as_str(), saved["this_device"].as_bool()),
            (Some("Safari"), Some(true))
        );
        let id = saved["id"].as_i64().unwrap();
        assert_eq!(listed(&notifier, laptop).await, [(id, false)]);

        // Subscribing again replaces the login's device.
        let (status, again) = send(
            &notifier,
            phone,
            Method::POST,
            "/notifications/devices",
            device(&format!("{ENDPOINT}2")),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            listed(&notifier, phone).await,
            [(again["id"].as_i64().unwrap(), true)]
        );

        // Signing out ends it.
        db.call(move |conn| conn.execute("DELETE FROM logins WHERE id = ?1", [phone.id]))
            .await
            .unwrap();
        assert_eq!(listed(&notifier, laptop).await, []);
    }

    #[tokio::test]
    async fn another_account_cant_list_or_remove_a_device() {
        let (_db, notifier, [ada, _, bob]) = setup(false).await;
        let (_, saved) = send(
            &notifier,
            ada,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        let uri = format!("/notifications/devices/{}", saved["id"]);
        assert_eq!(listed(&notifier, bob).await, []);
        assert_eq!(
            send(&notifier, bob, Method::DELETE, &uri, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(listed(&notifier, ada).await.len(), 1);
        assert_eq!(
            send(&notifier, ada, Method::DELETE, &uri, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(listed(&notifier, ada).await, []);

        // The same browser signed in to Bob's account moves its subscription there.
        send(
            &notifier,
            ada,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        send(
            &notifier,
            bob,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        assert_eq!(
            (
                listed(&notifier, ada).await.len(),
                listed(&notifier, bob).await.len()
            ),
            (0, 1)
        );
    }

    #[tokio::test]
    async fn only_a_public_https_endpoint_and_a_browsers_keys_are_saved() {
        let (_db, notifier, [ada, ..]) = setup(false).await;
        let refused = [
            device("http://web.push.apple.com/x"),
            device("https://10.0.0.1/x"),
            device("https://127.0.0.1:8443/x"),
            device("https://[::1]/x"),
            device("https://169.254.169.254/latest"),
            device(&format!("{ENDPOINT}/{}", "x".repeat(MAX_ENDPOINT))),
            device("not a url"),
            Some(json!({ "endpoint": ENDPOINT, "p256dh": &P256DH[1..], "auth": AUTH })),
            Some(json!({ "endpoint": ENDPOINT, "p256dh": P256DH, "auth": "BTBZMqHH6r4Tts7J" })),
        ];
        for body in refused {
            let (status, answer) = send(
                &notifier,
                ada,
                Method::POST,
                "/notifications/devices",
                body.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}: {answer}");
        }
        assert_eq!(listed(&notifier, ada).await, []);
        let padded = json!({ "endpoint": "https://fcm.googleapis.com/fcm/send/abc", "p256dh": P256DH, "auth": "BTBZMqHH6r4Tts7J_aSIgg==" });
        assert_eq!(
            send(
                &notifier,
                ada,
                Method::POST,
                "/notifications/devices",
                Some(padded)
            )
            .await
            .0,
            StatusCode::CREATED
        );
    }

    #[tokio::test]
    async fn finished_work_starts_on_and_email_off_shown_only_when_mail_is_set_up() {
        let (_db, notifier, [ada, ..]) = setup(false).await;
        let (_, body) = send(&notifier, ada, Method::GET, "/notifications", None).await;
        assert_eq!(
            (body["finished"].as_bool(), body["email"].is_null()),
            (Some(true), true)
        );
        assert_eq!(
            URL_SAFE_NO_PAD
                .decode(body["key"].as_str().unwrap())
                .unwrap()
                .len(),
            65
        );

        let (_db, notifier, [ada, ..]) = setup(true).await;
        let (_, body) = send(&notifier, ada, Method::GET, "/notifications", None).await;
        assert_eq!(body["email"], false);
        let (status, _) = send(
            &notifier,
            ada,
            Method::PATCH,
            "/notifications",
            Some(json!({ "email": true })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        send(
            &notifier,
            ada,
            Method::PATCH,
            "/notifications",
            Some(json!({ "finished": false })),
        )
        .await;
        let (_, body) = send(&notifier, ada, Method::GET, "/notifications", None).await;
        assert_eq!(
            (body["finished"].as_bool(), body["email"].as_bool()),
            (Some(false), Some(true))
        );
    }

    #[tokio::test]
    async fn the_push_key_is_kept_and_one_that_no_longer_opens_is_replaced_with_its_devices() {
        let (db, notifier, [ada, ..]) = setup(false).await;
        send(
            &notifier,
            ada,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        let keys = Keys::for_test(db.clone(), &[]);
        let first = Notifier::load(db.clone(), &keys, SUBJECT.into(), None)
            .await
            .unwrap();
        assert_ne!(
            first.vapid.public_key(),
            notifier.vapid.public_key(),
            "another secret.key"
        );
        let first = Arc::new(first);
        assert_eq!(listed(&first, ada).await, []);

        send(
            &first,
            ada,
            Method::POST,
            "/notifications/devices",
            device(ENDPOINT),
        )
        .await;
        let again = Arc::new(
            Notifier::load(db, &keys, SUBJECT.into(), None)
                .await
                .unwrap(),
        );
        assert_eq!(again.vapid.public_key(), first.vapid.public_key());
        assert_eq!(listed(&again, ada).await.len(), 1);
    }
}
