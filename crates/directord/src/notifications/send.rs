//! Sending a notification to an account's devices (`plans/notifications.md`, The rules 3 to 7).

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use reqwest::{Url, header};
use std::sync::Arc;

use super::Notifier;
use crate::auth::{Caller, UserId};
use crate::http::ApiError;
use crate::poison::exit_on_poison;
use crate::push::{self, Message};

/// Each push's limit.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a push service keeps a message for a device that's off: a day.
const TTL: &str = "86400";
/// A JWT is good for 12 hours (the limit is 24) and made again after 11, since Apple asks for no
/// more than one an hour.
const JWT_LIFE: Duration = Duration::from_secs(12 * 60 * 60);
const JWT_RENEW: Duration = Duration::from_secs(11 * 60 * 60);
/// The most push services whose JWT is kept: Apple's, Google's, Mozilla's and Microsoft's, with
/// room to spare.
const MAX_JWTS: usize = 32;
/// Enough of an answer to find why a push service refused.
const MAX_ANSWER: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    /// An ask: wake the phone.
    High,
    Normal,
}

/// How a send went, device by device.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sent {
    pub delivered: usize,
    /// Refused for good (404, 410, or another key): the device is gone.
    pub removed: usize,
    pub failed: usize,
}

struct Device {
    id: i64,
    endpoint: String,
    p256dh: Vec<u8>,
    auth: Vec<u8>,
}

enum Outcome {
    Delivered,
    Gone,
    Failed(String),
}

impl Notifier {
    /// Sends `message` to each device of `user`'s whose login is still signed in, or to
    /// `login`'s alone. `topic` names what it's about (a chat), so a newer message replaces one
    /// a push service still holds; at most 32 characters of `[A-Za-z0-9_-]`.
    pub async fn push(
        &self,
        user: UserId,
        login: Option<i64>,
        message: &Message,
        urgency: Urgency,
        topic: &str,
    ) -> Result<Sent, rusqlite::Error> {
        let devices = self
            .db
            .call(move |conn| {
                conn.prepare(
                    "SELECT s.id, s.endpoint, s.p256dh, s.auth
                     FROM push_subscriptions s JOIN logins l ON l.id = s.login_id
                     WHERE l.user_id = ?1 AND (?2 IS NULL OR l.id = ?2)
                       AND l.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                     ORDER BY s.id",
                )?
                .query_map((user.0, login), |row| {
                    Ok(Device {
                        id: row.get(0)?,
                        endpoint: row.get(1)?,
                        p256dh: row.get(2)?,
                        auth: row.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await?;
        let plaintext = message.encode();
        let urgency = match urgency {
            Urgency::High => "high",
            Urgency::Normal => "normal",
        };
        // Every device at once, so one push service that doesn't answer delays the rest by at
        // most its own time limit.
        let mut posts = tokio::task::JoinSet::new();
        let mut outcomes = Vec::new();
        for device in devices {
            let id = device.id;
            match self.prepare(&device, &plaintext) {
                Ok((url, body, authorization)) => {
                    let request = self
                        .client
                        .post(url)
                        .header("TTL", TTL)
                        .header("Urgency", urgency)
                        .header("Topic", topic)
                        .header(header::CONTENT_ENCODING, "aes128gcm")
                        .header(header::CONTENT_TYPE, "application/octet-stream")
                        .header(header::AUTHORIZATION, authorization)
                        .body(body);
                    posts.spawn(async move { (id, post(request).await) });
                }
                Err(why) => outcomes.push((id, Outcome::Failed(why))),
            }
        }
        while let Some(done) = posts.join_next().await {
            match done {
                Ok(outcome) => outcomes.push(outcome),
                Err(err) => tracing::error!(%err, "a push's task failed"),
            }
        }
        let mut sent = Sent::default();
        for (id, outcome) in outcomes {
            match outcome {
                Outcome::Delivered => {
                    sent.delivered += 1;
                    self.db
                        .call(move |conn| {
                            conn.execute(
                                "UPDATE push_subscriptions
                                 SET last_sent_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                                 WHERE id = ?1",
                                [id],
                            )
                        })
                        .await?;
                }
                Outcome::Gone => {
                    sent.removed += 1;
                    tracing::info!(
                        user_id = user.0,
                        device = id,
                        "a push service ended a device"
                    );
                    self.db
                        .call(move |conn| {
                            conn.execute("DELETE FROM push_subscriptions WHERE id = ?1", [id])
                        })
                        .await?;
                }
                Outcome::Failed(why) => {
                    sent.failed += 1;
                    tracing::warn!(user_id = user.0, device = id, why, "a push didn't go");
                }
            }
        }
        Ok(sent)
    }

    /// Where a push to `device` goes, its body, and its `Authorization` header.
    fn prepare(&self, device: &Device, plaintext: &[u8]) -> Result<(Url, Vec<u8>, String), String> {
        let url = self.check(&device.endpoint)?;
        let body = push::encrypt(&device.p256dh, &device.auth, plaintext)?;
        let authorization = self.authorization(&url)?;
        Ok((url, body, authorization))
    }

    /// The endpoint, if a push may go to it now: https, and not to an address that isn't
    /// public (rule 3). A name's addresses are checked as it's resolved (`web::guarded_client`).
    fn check(&self, endpoint: &str) -> Result<Url, String> {
        let url = Url::parse(endpoint).map_err(|err| format!("the endpoint: {err}"))?;
        if url.scheme() != "https" && !self.allow_loopback {
            return Err("the endpoint isn't https".into());
        }
        crate::web::check_url(&url, self.allow_loopback)?;
        Ok(url)
    }

    /// The `Authorization` header for a push to `url`, made again after `JWT_RENEW`.
    fn authorization(&self, url: &Url) -> Result<String, String> {
        let origin = url.origin().ascii_serialization();
        let mut jwts = self
            .jwts
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the push JWTs"));
        if let Some((header, made)) = jwts.get(&origin)
            && made.elapsed() < JWT_RENEW
        {
            return Ok(header.clone());
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let expires = (now + JWT_LIFE).as_secs();
        let header = self
            .vapid
            .authorization(url.as_str(), &self.subject, expires)?;
        // Old ones go, and past `MAX_JWTS` the oldest: an endpoint's origin is a user's to pick.
        jwts.retain(|_, (_, made)| made.elapsed() < JWT_RENEW);
        while jwts.len() >= MAX_JWTS {
            let oldest = jwts
                .iter()
                .min_by_key(|(_, (_, made))| *made)
                .map(|(origin, _)| origin.clone());
            jwts.remove(&oldest.expect("more than none"));
        }
        jwts.insert(origin, (header.clone(), Instant::now()));
        Ok(header)
    }
}

/// Sends one push and reads what the push service answered (rule 4).
async fn post(request: reqwest::RequestBuilder) -> Outcome {
    let mut answer = match request.send().await {
        Ok(answer) => answer,
        Err(err) => return Outcome::Failed(err.without_url().to_string()),
    };
    let status = answer.status();
    if status.is_success() {
        return Outcome::Delivered;
    }
    // Read only for why: a few kilobytes at most.
    let mut text = Vec::new();
    while let Ok(Some(chunk)) = answer.chunk().await {
        text.extend_from_slice(&chunk);
        if text.len() >= MAX_ANSWER {
            break;
        }
    }
    let text = String::from_utf8_lossy(&text[..text.len().min(MAX_ANSWER)]).into_owned();
    match status.as_u16() {
        404 | 410 => Outcome::Gone,
        // Apple: the device subscribed under another key.
        403 if text.contains("VapidPkHashMismatch") => Outcome::Gone,
        _ => Outcome::Failed(format!("{status}: {}", push::cut(text.trim(), 200))),
    }
}

/// `POST /api/notifications/test`: a test to this browser's device. 204 when its push service
/// took it; 404 with no device here; 502 with why it didn't go.
pub async fn test(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
) -> Result<StatusCode, ApiError> {
    let login = caller
        .0
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "sign in first"))?;
    let message = Message {
        title: "Director".into(),
        body: "Notifications are on".into(),
        url: "/".into(),
        count: None,
    };
    let sent = notifier
        .push(user, Some(login.id), &message, Urgency::Normal, "test")
        .await?;
    match sent {
        Sent { delivered: 1.., .. } => Ok(StatusCode::NO_CONTENT),
        Sent { failed: 1.., .. } => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the push service didn't take it",
        )),
        _ => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "notifications aren't on here",
        )),
    }
}

#[cfg(test)]
pub mod tests {
    use std::sync::Mutex;

    use aws_lc_rs::agreement::{ECDH_P256, PrivateKey};
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::Path;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use rusqlite::Connection;
    use serde_json::Value;

    use super::*;
    use crate::db::Db;
    use crate::push::Vapid;
    use crate::sessions::tests::insert_user;

    /// What the stand-in push service got: the device's path, the headers and the body.
    pub type Got = Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>;

    /// A push service on loopback. `/gone` answers 410, `/apple` 403 naming the key, `/denied`
    /// another 403, `/busy` 429, and anything else 201.
    pub async fn push_service() -> (String, Got) {
        let got: Got = Arc::default();
        let kept = Arc::clone(&got);
        let answer = move |Path(device): Path<String>, headers: HeaderMap, body: Bytes| {
            let kept = Arc::clone(&kept);
            async move {
                let status = match device.as_str() {
                    "gone" => (StatusCode::GONE, ""),
                    "apple" => (StatusCode::FORBIDDEN, r#"{"reason":"VapidPkHashMismatch"}"#),
                    "denied" => (StatusCode::FORBIDDEN, r#"{"reason":"BadJwtToken"}"#),
                    "busy" => (StatusCode::TOO_MANY_REQUESTS, "slow down"),
                    _ => (StatusCode::CREATED, ""),
                };
                kept.lock().unwrap().push((device, headers, body));
                status
            }
        };
        let app = Router::new().route("/{device}", post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, got)
    }

    /// A browser: its key, and its subscription's two values.
    fn browser() -> (PrivateKey, Vec<u8>, Vec<u8>) {
        let key = PrivateKey::generate(&ECDH_P256).unwrap();
        let p256dh = key.compute_public_key().unwrap().as_ref().to_vec();
        (key, p256dh, vec![5u8; 16])
    }

    fn login(conn: &Connection, user: UserId, expires: &str) -> i64 {
        conn.execute(
            "INSERT INTO logins (user_id, token_hash, expires_at)
             VALUES (?1, hex(randomblob(16)), ?2)",
            (user.0, expires),
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// Ada, with a signed-in login subscribed at `base` + each of `paths`, and one more whose
    /// login has expired (`/expired`).
    pub async fn setup(base: &str, paths: &[&str]) -> (Db, UserId, Vec<i64>, PrivateKey) {
        let db = Db::open_in_memory().unwrap();
        let (key, p256dh, auth) = browser();
        let endpoints: Vec<String> = paths.iter().map(|path| format!("{base}/{path}")).collect();
        let expired = format!("{base}/expired");
        let (ada, logins) = db
            .call(move |conn| {
                let ada = insert_user(conn, "ada@example.com");
                let mut logins = Vec::new();
                let all = endpoints
                    .iter()
                    .map(|e| (e, "2999-01-01"))
                    .chain([(&expired, "2000-01-01")]);
                for (endpoint, expires) in all {
                    let login = login(conn, ada, expires);
                    conn.execute(
                        "INSERT INTO push_subscriptions (login_id, endpoint, p256dh, auth)
                         VALUES (?1, ?2, ?3, ?4)",
                        (login, endpoint, &p256dh, &auth),
                    )?;
                    logins.push(login);
                }
                Ok((ada, logins))
            })
            .await
            .unwrap();
        (db, ada, logins, key)
    }

    fn message() -> Message {
        Message {
            title: "Fix the build".into(),
            body: "Waits for your OK: shell_run".into(),
            url: "/chat/7".into(),
            count: Some(1),
        }
    }

    async fn endpoints(db: &Db) -> Vec<String> {
        db.call(|conn| {
            conn.prepare("SELECT endpoint FROM push_subscriptions ORDER BY id")?
                .query_map([], |row| row.get(0))?
                .collect()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_push_carries_its_headers_and_opens_for_the_browser_alone() {
        let (base, got) = push_service().await;
        let (db, ada, _, key) = setup(&base, &["phone"]).await;
        let notifier = Notifier::for_test(db.clone());
        let sent = notifier
            .push(ada, None, &message(), Urgency::High, "chat-7")
            .await
            .unwrap();
        assert_eq!(
            sent,
            Sent {
                delivered: 1,
                ..Sent::default()
            }
        );

        let got = got.lock().unwrap().drain(..).collect::<Vec<_>>();
        let [(device, headers, body)] = &got[..] else {
            panic!("{} pushes", got.len())
        };
        assert_eq!(device, "phone", "the expired login's device gets nothing");
        let header = |name: &str| headers[name].to_str().unwrap().to_owned();
        assert_eq!(
            [
                header("ttl"),
                header("urgency"),
                header("topic"),
                header("content-encoding")
            ],
            ["86400", "high", "chat-7", "aes128gcm"]
        );
        let opened = crate::push::decrypt(&key, &[5u8; 16], body).unwrap();
        let opened: Value = serde_json::from_slice(&opened).unwrap();
        assert_eq!(opened, serde_json::to_value(message()).unwrap());

        // The JWT names the push service's origin and this server, with the key browsers know.
        let authorization = header("authorization");
        let (token, key) = authorization
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, notifier.vapid.public_key());
        let claims = token.split('.').nth(1).unwrap();
        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).unwrap()).unwrap();
        assert_eq!(
            (claims["aud"].as_str(), claims["sub"].as_str()),
            (Some(base.as_str()), Some("https://director.example.com"))
        );
        let left = claims["exp"].as_u64().unwrap()
            - SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
        assert!((11 * 3600..=12 * 3600).contains(&left), "{left}");

        // The next push to the same service reuses it.
        notifier
            .push(ada, None, &message(), Urgency::Normal, "chat-7")
            .await
            .unwrap();
        let again = got_header(&notifier, &base).await;
        assert_eq!(again, authorization);
        let sent_at: Option<String> = db
            .call(|conn| {
                conn.query_row(
                    "SELECT last_sent_at FROM push_subscriptions LIMIT 1",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert!(sent_at.is_some());
    }

    async fn got_header(notifier: &Notifier, base: &str) -> String {
        notifier.authorization(&Url::parse(base).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_410_or_apples_key_mismatch_removes_the_device_and_a_429_keeps_it() {
        let (base, _got) = push_service().await;
        let paths = ["gone", "apple", "denied", "busy", "phone"];
        let (db, ada, _, _) = setup(&base, &paths).await;
        let notifier = Notifier::for_test(db.clone());
        let sent = notifier
            .push(ada, None, &message(), Urgency::Normal, "chat-7")
            .await
            .unwrap();
        assert_eq!(
            sent,
            Sent {
                delivered: 1,
                removed: 2,
                failed: 2
            }
        );
        let left: Vec<String> = ["denied", "busy", "phone", "expired"]
            .iter()
            .map(|path| format!("{base}/{path}"))
            .collect();
        assert_eq!(endpoints(&db).await, left);
    }

    #[tokio::test]
    async fn a_push_to_one_login_reaches_it_alone_and_a_private_address_is_refused() {
        let (base, got) = push_service().await;
        let (db, ada, logins, _) = setup(&base, &["phone", "laptop"]).await;
        let notifier = Notifier::for_test(db.clone());
        let sent = notifier
            .push(ada, Some(logins[1]), &message(), Urgency::Normal, "test")
            .await
            .unwrap();
        assert_eq!(sent.delivered, 1);
        assert_eq!(
            got.lock()
                .unwrap()
                .drain(..)
                .map(|(device, ..)| device)
                .collect::<Vec<_>>(),
            ["laptop"]
        );

        // Outside a test, loopback and http are refused before anything is sent, and kept.
        let vapid = Vapid::generate().unwrap().0;
        let guarded = Notifier::new(
            db.clone(),
            vapid,
            "https://director.example.com".into(),
            None,
            false,
        );
        let sent = guarded
            .push(ada, None, &message(), Urgency::Normal, "test")
            .await
            .unwrap();
        assert_eq!(
            sent,
            Sent {
                failed: 2,
                ..Sent::default()
            }
        );
        assert!(got.lock().unwrap().is_empty());
        assert_eq!(endpoints(&db).await.len(), 3);
        assert!(
            guarded
                .check("https://127.0.0.1/x")
                .unwrap_err()
                .contains("isn't public")
        );
        assert!(
            guarded
                .check("https://[fd00::1]/x")
                .unwrap_err()
                .contains("isn't public")
        );
        assert!(guarded.check("https://web.push.apple.com/x").is_ok());
    }
}
