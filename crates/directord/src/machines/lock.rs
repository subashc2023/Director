//! A machine's lock: its owner unlocks it with a passkey, or locks it again.

use axum::Extension;
use axum::Json;
use axum::extract::Path as UrlPath;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use director_machine::lock::AccountPasskey;
use director_machine::lock::LockState;
use director_machine::protocol::Answer;
use director_machine::protocol::Op;
use serde::Deserialize;
use serde::Serialize;
use std::sync::Arc;
use ts_rs::TS;
use webauthn_rs::prelude::PublicKeyCredential;
use webauthn_rs::prelude::RequestChallengeResponse;

use super::FOLDER_TIMEOUT;
use super::Machines;
use super::OnMachine;
use super::OwnMachine;
use super::no_such_machine;
use super::unavailable;
use crate::auth::UserId;
use crate::http::ApiError;
use crate::relay::RelayError;

/// `POST /api/machines/:id/unlock`'s answer: what the owner's passkey signs.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Unlocking {
    /// For `POST /api/machines/:id/unlock/finish`, within 2 minutes.
    pub challenge: u64,
    /// For `navigator.credentials.get`, as JSON.
    #[ts(type = "{ publicKey: PublicKeyCredentialRequestOptionsJSON }")]
    pub options: RequestChallengeResponse,
}

/// `POST /api/machines/:id/unlock/finish`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct UnlockMachine {
    /// `Unlocking::challenge`.
    pub challenge: u64,
    /// What `navigator.credentials.get` signed, as JSON.
    #[ts(type = "AuthenticationResponseJSON")]
    pub credential: PublicKeyCredential,
}

/// `POST /api/machines/:id/unlock`: begins unlocking one of the caller's machines
/// (`Op::UnlockStart`): what one of their passkeys pinned there must sign. 404 when it isn't
/// theirs; 400 when it has no lock, or too many unlocks wait; 503 while it's offline or busy;
/// 504 when it doesn't answer in 10 s.
pub(super) async fn start_unlock(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<Unlocking>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    match ask_lock(&machines, &machine, Op::UnlockStart).await? {
        Answer::Challenge(Ok(challenge)) => Ok(Json(Unlocking {
            challenge: challenge.id,
            options: challenge.options,
        })),
        Answer::Challenge(Err(why)) | Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `POST /api/machines/:id/unlock/finish`: the passkey's answer to the machine's challenge,
/// which the machine checks itself. 200 with its lock now; 400 with why when it refused; the
/// rest as for `start_unlock`.
pub(super) async fn finish_unlock(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<UnlockMachine>,
) -> Result<Json<LockState>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    let op = Op::UnlockFinish {
        challenge: input.challenge,
        credential: Box::new(input.credential),
    };
    match ask_lock(&machines, &machine, op).await? {
        Answer::Lock(lock) => {
            tracing::info!(machine_id = machine.id, ?lock, "machine unlocked");
            Ok(Json(lock))
        }
        Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `POST /api/machines/:id/lock`: Lock now, on one of the caller's machines. 200 with its lock
/// now (`off` when it has none); the rest as for `start_unlock`.
pub(super) async fn lock_machine(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<Json<LockState>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    match ask_lock(&machines, &machine, Op::Lock).await? {
        Answer::Lock(lock) => Ok(Json(lock)),
        Answer::Refused(why) => Err(ApiError::bad_request(why)),
        _ => Err(not_a_lock_answer()),
    }
}

/// `op`'s answer from `machine`; an unreachable machine as for the folder menu.
async fn ask_lock(machines: &Machines, machine: &OwnMachine, op: Op) -> Result<Answer, ApiError> {
    machines
        .ask(Some(machine.id), op, FOLDER_TIMEOUT)
        .await
        .map_err(|err| {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            ApiError::new(status, unavailable(&machine.name, &err))
        })
}

fn not_a_lock_answer() -> ApiError {
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "the machine's answer isn't its lock's; update director-machine there",
    )
}

/// 423: `machine` is locked.
pub(super) fn locked(machine: Option<&OnMachine>) -> ApiError {
    let name = machine.map_or("this computer", |machine| &machine.name);
    ApiError::new(
        StatusCode::LOCKED,
        format!("{name} is locked; unlock it with your passkey first"),
    )
}

/// `GET /api/machine/passkeys`, with a machine's token (`Authorization: Bearer`), never a login:
/// its owner's trusted passkeys, oldest first, for `director-machine lock on` to pin: never one
/// still waiting (`plans/sign-in-anywhere.md`, The rules). Public keys only.
/// 401 for a token that isn't a machine's.
pub(super) async fn account_passkeys(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
) -> Result<Json<Vec<AccountPasskey>>, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    let rows = machines
        .db
        .call(move |conn| {
            conn.prepare_cached(
                "SELECT p.name, p.created_at, p.passkey
                 FROM passkeys p JOIN machines m ON m.user_id = p.user_id
                 WHERE m.id = ?1 AND p.waiting_since IS NULL ORDER BY p.id",
            )?
            .query_map([machine], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await?;
    let passkeys = rows
        .into_iter()
        .map(|(name, created_at, json)| {
            let passkey = serde_json::from_str(&json).map_err(|err| {
                tracing::error!(error = %err, "a stored passkey can't be read");
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
            })?;
            Ok(AccountPasskey {
                name,
                created_at,
                passkey,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    Ok(Json(passkeys))
}

impl Machines {
    /// How machine `id`'s lock stands, by its last report (`Relay::lock_state`).
    pub fn lock_state(&self, id: i64) -> LockState {
        self.relay.lock_state(id)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::auth::UserId;
    use crate::db::Db;
    use crate::machines::Machines;
    use crate::machines::routes;
    use crate::sessions::tests::insert_user;
    use axum::Extension;
    use axum::http::StatusCode;
    use axum::http::header;
    use director_machine::folders::Roots;
    use director_machine::lock::LockState;
    use director_machine::protocol::Shared;
    use std::sync::Arc;
    use std::time::Duration;

    /// Unlock, its finish and Lock now go to the owner's machine, which checks the passkey
    /// itself; the list shows its lock; New folder on it while locked is a 423.
    #[tokio::test]
    async fn a_machine_is_unlocked_and_locked_through_its_owner_alone() {
        use director_machine::lock::Lock;
        use director_machine::lock::soft::SoftPasskey;
        use director_machine::protocol::Limits;

        let root = tempfile::tempdir().unwrap();
        for dir in ["dev", "laptop-data"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
        let db = Db::open_in_memory().unwrap();
        let (owner, other, laptop) = db
            .call(|conn| {
                let ann = insert_user(conn, "ann@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let laptop = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [ann.0],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((ann, bob, laptop))
            })
            .await
            .unwrap();
        let server = "http://localhost:7777";
        let (mut soft, passkey) = SoftPasskey::enroll(server);
        let shared = Shared::with_limits(
            resolved("laptop-data"),
            Roots::Under(vec![resolved("dev")]),
            Limits {
                shell: true,
                lock: Some(Arc::new(Lock::new(server, vec![passkey], 12, 0).unwrap())),
            },
        );
        let machines = Arc::new(Machines::new(db, None));
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop links");
        let post_as = |user: UserId, uri: String, body: Option<Value>| {
            let machines = Arc::clone(&machines);
            async move {
                let mut req = Request::post(uri).header(header::HOST, "127.0.0.1:7777");
                let body = match body {
                    Some(body) => {
                        req = req.header(header::CONTENT_TYPE, "application/json");
                        Body::from(body.to_string())
                    }
                    None => Body::empty(),
                };
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let uri = |path: &str| format!("/machines/{laptop}{path}");
        let new_folder = || {
            let dev = root.path().join("dev").to_str().unwrap().to_owned();
            post_as(
                owner,
                uri("/folders"),
                Some(serde_json::json!({ "parent": dev, "name": "repo" })),
            )
        };

        // Someone else's machine: 404 on each.
        for path in ["/unlock", "/lock"] {
            assert_eq!(
                post_as(other, uri(path), None).await.0,
                StatusCode::NOT_FOUND
            );
        }
        // Locked: New folder is a 423, and the list shows it locked once the machine said so.
        let (status, body) = new_folder().await;
        assert_eq!(status, StatusCode::LOCKED, "{body}");
        assert_eq!(machines.lock_state(laptop), LockState::Locked);

        // Unlock: the challenge, then the passkey's answer, which the machine checks.
        let (status, body) = post_as(owner, uri("/unlock"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["options"]["publicKey"]["rpId"], "localhost");
        let finish = serde_json::json!({
            "challenge": body["challenge"],
            "credential": soft.sign(&body["options"]),
        });
        // Someone else's answer is a 404, and leaves the challenge for the owner's.
        let (status, _) = post_as(other, uri("/unlock/finish"), Some(finish.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, answer) = post_as(owner, uri("/unlock/finish"), Some(finish.clone())).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["state"], "unlocked");
        assert_eq!(answer["for_secs"], 12 * 3600);
        // The same answer again is refused by the machine.
        let (status, _) = post_as(owner, uri("/unlock/finish"), Some(finish)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(matches!(
            machines.lock_state(laptop),
            LockState::Unlocked { .. }
        ));
        assert_eq!(new_folder().await.0, StatusCode::CREATED);

        // Lock now.
        let (status, answer) = post_as(owner, uri("/lock"), None).await;
        assert_eq!(
            (status, &answer["state"]),
            (StatusCode::OK, &serde_json::json!("locked"))
        );
        assert_eq!(machines.lock_state(laptop), LockState::Locked);
        serving.abort();
    }
}
