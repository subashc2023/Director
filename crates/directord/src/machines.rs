//! Machines: the computers running `director-machine` whose folders an account's chats work in.
//! A machine joins with a single-use code from its owner's Machines page, gets a token, and
//! polls this daemon for requests (`relay`); only its owner's chats use it. A chat on the
//! daemon's own disk names no machine: that is "This computer", served in process, and only on a
//! server without a public URL.
//!
//! The two routes a machine calls (`/api/machine/...`) take only its token, never a login; every
//! other route here takes only a login. `/api/machines/join` takes the join code.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use director_machine::folders::{FolderListing, Roots};
use director_machine::protocol::{self, Answer, Join, Joined, Op, Polled, Reply, Shared};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::{self, UserId};
use crate::db::Db;
use crate::http::ApiError;
use crate::relay::{Relay, RelayError};
use crate::teams;

/// How long a machine's poll waits for a request before it comes back empty.
const POLL_WAIT: Duration = Duration::from_secs(25);
/// How long the folder menu and a folder change wait for a machine to list or check folders.
pub const FOLDER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a chat waits for a machine to run a file tool.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
/// A shell's machine has the command's own timeout plus this to answer.
pub const SHELL_MARGIN: Duration = Duration::from_secs(10);
/// Longest machine name, in characters.
const MAX_NAME_CHARS: usize = 100;
/// Longest OS name a machine reports, in characters.
const MAX_OS_CHARS: usize = 32;
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
/// What this computer answers on a server with a public URL.
pub const NO_THIS_COMPUTER: &str =
    "this server offers no folders of its own; pick one of your machines";

/// Where requests for folders and file tools go: this computer, in process, or a machine
/// elsewhere through the relay.
pub struct Machines {
    db: Db,
    relay: Relay,
    /// What "This computer" serves: any local folder, but never the daemon's data directory.
    /// `None` on a server with a public URL, which never offers its own disk.
    this_computer: Option<Arc<Shared>>,
}

/// A machine a session's folders are on.
#[derive(Debug, Clone, PartialEq)]
pub struct OnMachine {
    pub id: i64,
    pub name: String,
    /// As the machine reported it when it joined (`std::env::consts::OS`).
    pub os: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Machine {
    pub id: i64,
    pub name: String,
    /// As the machine reported it when it joined: `windows`, `macos`, `linux`, ...
    pub os: String,
    /// Whether it has polled in the last 40 seconds, so requests reach it.
    pub online: bool,
    /// When it last polled, to the minute. UTC, RFC 3339 with milliseconds.
    pub last_seen_at: String,
    pub created_at: String,
}

/// `GET /api/machines`: where the caller's chats can have folders.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MachineList {
    /// Whether "This computer", the daemon's own disk, is one of the places
    /// (`Machines::this_computer_refusal`).
    pub this_computer: bool,
    /// The caller's machines, by name.
    pub machines: Vec<Machine>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct JoinCode {
    /// For `director-machine join <server> <code>`: works once, until `expires_at`.
    pub code: String,
    pub expires_at: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct MachineUpdate {
    /// 1 to 100 characters, trimmed.
    pub name: String,
}

#[derive(Deserialize)]
struct ListQuery {
    path: Option<String>,
}

impl Machines {
    /// With `this_computer`, the daemon's data directory, resolved (`dunce::canonicalize`), this
    /// computer serves any other folder; without, it serves nothing.
    pub fn new(db: Db, this_computer: Option<Arc<Path>>) -> Self {
        Self {
            db,
            relay: Relay::default(),
            this_computer: this_computer
                .map(|data_dir| Arc::new(Shared::new(data_dir.to_path_buf(), Roots::All))),
        }
    }

    /// Asks `machine` (`None`: this computer) `op`. A machine elsewhere has `timeout` to answer;
    /// this computer answers in process, on a blocking thread, and never fails. Where it serves
    /// nothing, it refuses everything.
    pub async fn ask(
        &self,
        machine: Option<i64>,
        op: Op,
        timeout: Duration,
    ) -> Result<Answer, RelayError> {
        match machine {
            None => {
                let Some(shared) = self.this_computer.clone() else {
                    return Ok(Answer::Refused(NO_THIS_COMPUTER.to_owned()));
                };
                Ok(
                    tokio::task::spawn_blocking(move || protocol::serve(op, &shared))
                        .await
                        .expect("serving a request panicked"),
                )
            }
            Some(id) => self.relay.call(id, op, timeout).await,
        }
    }

    /// Why `user` may not use this computer, if they may not: it serves nothing on a server with
    /// a public URL, and otherwise only the operator (`teams::is_operator`).
    pub async fn this_computer_refusal(
        &self,
        user: UserId,
    ) -> rusqlite::Result<Option<&'static str>> {
        if self.this_computer.is_none() {
            return Ok(Some(NO_THIS_COMPUTER));
        }
        let operator = self
            .db
            .call(move |conn| teams::is_operator(conn, user))
            .await?;
        Ok((!operator).then_some(teams::NOT_THE_OPERATOR))
    }

    /// `user`'s machine `id`, or `None` if there is none or it is someone else's.
    pub async fn find(&self, user: UserId, id: i64) -> rusqlite::Result<Option<OnMachine>> {
        self.db.call(move |conn| find(conn, user, id)).await
    }

    /// Whether machine `id` has polled in the last 40 seconds, so requests reach it.
    pub fn is_online(&self, id: i64) -> bool {
        self.relay.is_online(id)
    }

    /// Ends every machine's poll and fails every waiting call: the daemon is shutting down.
    pub fn close(&self) {
        self.relay.close();
    }

    /// Stands in for `director-machine` on machine `id`: answers its requests in process with
    /// `serve`, on this disk, from `shared`, until the task is dropped.
    #[cfg(test)]
    pub async fn serve_in_process(&self, id: i64, shared: Shared) {
        let shared = Arc::new(shared);
        while let Some(requests) = self.relay.take(id, POLL_WAIT).await {
            for request in requests {
                let shared = Arc::clone(&shared);
                let answer =
                    tokio::task::spawn_blocking(move || protocol::serve(request.op, &shared))
                        .await
                        .unwrap();
                let reply = Reply {
                    id: request.id,
                    answer,
                };
                assert!(self.relay.answer(id, reply));
            }
        }
    }

    /// The machine whose token the request carries (`Authorization: Bearer <token>`). Marks it
    /// seen, at most once a minute.
    async fn authenticate(&self, headers: &HeaderMap) -> Result<i64, ApiError> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| auth::is_token_shaped(token));
        let Some(token) = token else {
            return Err(unauthorized());
        };
        let token_hash = auth::hash_token(token);
        let machine = self
            .db
            .call(move |conn| {
                let id: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM machines WHERE token_hash = ?1",
                        [&token_hash],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(id) = id {
                    conn.execute(
                        &format!(
                            "UPDATE machines SET last_seen_at = {NOW}
                             WHERE id = ?1
                               AND last_seen_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 minute')"
                        ),
                        [id],
                    )?;
                }
                Ok(id)
            })
            .await?;
        machine.ok_or_else(unauthorized)
    }
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "this machine's token isn't valid: it was removed, or never joined; join it again",
    )
}

/// `user`'s machine `id`, or `None` if there is none or it is someone else's.
pub fn find(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<OnMachine>> {
    conn.query_row(
        "SELECT name, os FROM machines WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
        |row| {
            Ok(OnMachine {
                id,
                name: row.get(0)?,
                os: row.get(1)?,
            })
        },
    )
    .optional()
}

/// What a folder change or the folder menu says when `machine` gave no answer.
pub fn unavailable(machine: &str, err: &RelayError) -> String {
    match err {
        RelayError::Offline => {
            format!("{machine} is offline; start director-machine there, or pick another machine")
        }
        RelayError::Busy => format!("{machine} has too many requests waiting; try again shortly"),
        RelayError::NoAnswer => format!("{machine} didn't answer in time"),
    }
}

/// The result of a tool call `machine` gave no answer to. A call that `writes` and was handed
/// over may have run: its outcome is unknown, and the model must check before trying again.
pub fn unanswered_tool(machine: &str, err: &RelayError, writes: bool) -> String {
    match err {
        RelayError::NoAnswer if writes => format!(
            "outcome unknown: {machine} didn't answer in time, so this may have run in part or in \
             full; check before trying again"
        ),
        RelayError::NoAnswer => unavailable(machine, err),
        RelayError::Offline | RelayError::Busy => format!("not run: {}", unavailable(machine, err)),
    }
}

pub fn routes() -> Router<Arc<Machines>> {
    Router::new()
        .route("/folders", get(list_local_folder))
        .route("/machines", get(list))
        .route("/machines/join-codes", post(new_join_code))
        .route("/machines/join", post(join))
        .route("/machines/{id}", patch(rename).delete(remove))
        .route("/machines/{id}/folders", get(list_machine_folder))
        .route("/machine/requests", get(poll))
        .route("/machine/replies", post(reply))
}

/// `GET /api/folders?path=`: a folder's subfolders on this computer, to pick a chat's folders
/// from; without `path`, the home folder's, which a `path` may also start with as `~`. 403 on a
/// server with a public URL and for anyone but the operator (`Machines::this_computer_refusal`);
/// 400 when the path is relative, a network share or device path, missing or not a folder, or
/// when the folder can't be read.
async fn list_local_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    Query(query): Query<ListQuery>,
) -> Result<Json<FolderListing>, ApiError> {
    if let Some(why) = machines.this_computer_refusal(user).await? {
        return Err(ApiError::new(StatusCode::FORBIDDEN, why));
    }
    list_folder(&machines, None, query.path).await
}

/// `GET /api/machines/:id/folders?path=`: the same, on one of the caller's machines. 404 when it
/// isn't theirs; 503 while it is offline or busy, 504 when it doesn't answer in 10 s.
async fn list_machine_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Query(query): Query<ListQuery>,
) -> Result<Json<FolderListing>, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    list_folder(&machines, Some(&machine), query.path).await
}

async fn list_folder(
    machines: &Machines,
    machine: Option<&OnMachine>,
    path: Option<String>,
) -> Result<Json<FolderListing>, ApiError> {
    let answer = machines
        .ask(
            machine.map(|machine| machine.id),
            Op::ListFolder { path },
            FOLDER_TIMEOUT,
        )
        .await;
    match answer {
        Ok(Answer::Folders(listing)) => listing.map(Json).map_err(ApiError::bad_request),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't a listing",
        )),
        Err(err) => {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            let name = machine.map_or("this computer", |machine| &machine.name);
            Err(ApiError::new(status, unavailable(name, &err)))
        }
    }
}

/// `GET /api/machines`: whether the caller may use this computer, and their machines.
async fn list(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<MachineList>, ApiError> {
    let this_computer = machines.this_computer_refusal(user).await?.is_none();
    let rows = machines
        .db
        .call(move |conn| {
            conn.prepare_cached(
                "SELECT id, name, os, last_seen_at, created_at FROM machines
                 WHERE user_id = ?1 ORDER BY name COLLATE NOCASE, id",
            )?
            .query_map([user.0], |row| {
                Ok(Machine {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    os: row.get(2)?,
                    online: false,
                    last_seen_at: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<Machine>>>()
        })
        .await?;
    let listed = rows
        .into_iter()
        .map(|machine| Machine {
            online: machines.is_online(machine.id),
            ..machine
        })
        .collect();
    Ok(Json(MachineList {
        this_computer,
        machines: listed,
    }))
}

/// `POST /api/machines/join-codes`: a code that joins one machine to the caller's account, for
/// 10 minutes. Expired codes are dropped.
async fn new_join_code(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
) -> Result<(StatusCode, Json<JoinCode>), ApiError> {
    let (code, code_hash) = auth::new_token()?;
    let expires_at = machines
        .db
        .call(move |conn| {
            conn.execute(
                &format!("DELETE FROM machine_join_codes WHERE expires_at <= {NOW}"),
                [],
            )?;
            conn.query_row(
                "INSERT INTO machine_join_codes (code_hash, user_id, expires_at)
                 VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+10 minutes'))
                 RETURNING expires_at",
                params![code_hash, user.0],
                |row| row.get(0),
            )
        })
        .await?;
    Ok((StatusCode::CREATED, Json(JoinCode { code, expires_at })))
}

/// `POST /api/machines/join`, with no login: a machine joins the account whose code it has. The
/// code is used up; the token in the answer is the machine's from then on. 401 for a code that
/// is wrong, used or expired, 400 for a bad name or OS.
async fn join(
    State(machines): State<Arc<Machines>>,
    Json(input): Json<Join>,
) -> Result<(StatusCode, Json<Joined>), ApiError> {
    let name = check_name(&input.name)?;
    let os = input.os.trim().to_owned();
    if os.is_empty() || os.chars().count() > MAX_OS_CHARS {
        return Err(ApiError::bad_request(format!(
            "os must be 1 to {MAX_OS_CHARS} characters"
        )));
    }
    let bad_code = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "that join code is wrong, used or expired; make a new one on the Machines page",
        )
    };
    if !auth::is_token_shaped(&input.code) {
        return Err(bad_code());
    }
    let code_hash = auth::hash_token(&input.code);
    let (token, token_hash) = auth::new_token()?;
    let joined = machines
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            let user: Option<i64> = tx
                .query_row(
                    &format!(
                        "DELETE FROM machine_join_codes WHERE code_hash = ?1 AND expires_at > {NOW}
                         RETURNING user_id"
                    ),
                    [&code_hash],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(user) = user else {
                return Ok(None);
            };
            let id: i64 = tx.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash) VALUES (?1, ?2, ?3, ?4)
                 RETURNING id",
                params![user, name, os, token_hash],
                |row| row.get(0),
            )?;
            tx.commit()?;
            Ok(Some(id))
        })
        .await?;
    let machine_id = joined.ok_or_else(bad_code)?;
    tracing::info!(machine_id, "machine joined");
    Ok((StatusCode::CREATED, Json(Joined { machine_id, token })))
}

/// `PATCH /api/machines/:id`: renames one of the caller's machines.
async fn rename(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(update): Json<MachineUpdate>,
) -> Result<Json<Machine>, ApiError> {
    let name = check_name(&update.name)?;
    let renamed = machines
        .db
        .call(move |conn| {
            conn.query_row(
                "UPDATE machines SET name = ?3 WHERE id = ?1 AND user_id = ?2
                 RETURNING id, name, os, last_seen_at, created_at",
                params![id, user.0, name],
                |row| {
                    Ok(Machine {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        os: row.get(2)?,
                        online: false,
                        last_seen_at: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                },
            )
            .optional()
        })
        .await?
        .ok_or_else(no_such_machine)?;
    Ok(Json(Machine {
        online: machines.is_online(renamed.id),
        ..renamed
    }))
}

/// `DELETE /api/machines/:id`: removes one of the caller's machines. Its token stops working at
/// once, its poll ends, calls waiting on it fail, and the caller's chats on it lose their
/// folders.
async fn remove(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let removed = machines
        .db
        .call(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE chat_sessions SET machine_id = NULL, folders = '[]'
                 WHERE machine_id = ?1 AND user_id = ?2",
                params![id, user.0],
            )?;
            let removed = tx.execute(
                "DELETE FROM machines WHERE id = ?1 AND user_id = ?2",
                params![id, user.0],
            )?;
            tx.commit()?;
            Ok(removed)
        })
        .await?;
    if removed == 0 {
        return Err(no_such_machine());
    }
    machines.relay.remove(id);
    tracing::info!(machine_id = id, "machine removed");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/machine/requests`, with the machine's token: requests for it, waiting up to 25 s
/// for one. 503 when its poll was ended (the machine was removed, or the daemon is stopping):
/// poll again after a pause, and a removed machine's next poll gets 401.
async fn poll(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
) -> Result<Json<Polled>, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    match machines.relay.take(machine, POLL_WAIT).await {
        Some(requests) => Ok(Json(Polled { requests })),
        None => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this poll was ended; poll again shortly",
        )),
    }
}

/// `POST /api/machine/replies`, with the machine's token: the answer to one of its requests.
/// 404 when none of its requests waits for that id (answered already, or given up on). The body
/// is read only after the token is checked.
async fn reply(
    State(machines): State<Arc<Machines>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let machine = machines.authenticate(&headers).await?;
    let reply: Reply = serde_json::from_slice(&body)
        .map_err(|err| ApiError::bad_request(format!("invalid reply: {err}")))?;
    if machines.relay.answer(machine, reply) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no request with that id waits for this machine's answer",
        ))
    }
}

fn check_name(name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "name must be 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn no_such_machine() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such machine")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use reqwest::Url;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;

    #[tokio::test]
    async fn the_route_takes_the_path_from_the_query_for_the_operator_alone() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("b/with space & more")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let data_dir: Arc<Path> = dunce::canonicalize(root.path().join("data"))
            .unwrap()
            .into();
        let db = Db::open_in_memory().unwrap();
        let (operator, other) = db
            .call(|conn| {
                Ok((
                    insert_user(conn, "ann@example.com"),
                    insert_user(conn, "bob@example.com"),
                ))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, Some(data_dir)));
        let given = |rel: &str| root.path().join(rel).to_str().unwrap().to_owned();
        let get_as = |user: UserId, path: String| {
            let machines = Arc::clone(&machines);
            async move {
                let url =
                    Url::parse_with_params("http://127.0.0.1/folders", [("path", path)]).unwrap();
                let uri = format!("{}?{}", url.path(), url.query().unwrap());
                let req = Request::get(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap();
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let get = |path: String| get_as(operator, path);
        // This computer is the operator's alone.
        let (status, body) = get_as(other, given("b")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, body) = get(given("b")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let resolved = dunce::canonicalize(root.path().join("b")).unwrap();
        assert_eq!(body["path"], resolved.to_str().unwrap());
        assert_eq!(body["folders"], serde_json::json!(["with space & more"]));
        assert_eq!(body["truncated"], false);
        let (status, body) = get(given("nope")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("does not exist"));
    }

    /// A server with a public URL: the operator's folder menu is refused, and so is anything else
    /// asked of this computer, a write included, however the chat's folders got stored.
    #[tokio::test]
    async fn without_this_computer_its_disk_serves_nobody() {
        let root = tempfile::tempdir().unwrap();
        let ws = dunce::canonicalize(root.path()).unwrap();
        let db = Db::open_in_memory().unwrap();
        let operator = db
            .call(|conn| Ok(insert_user(conn, "ann@example.com")))
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, None));
        assert_eq!(
            machines.this_computer_refusal(operator).await.unwrap(),
            Some(NO_THIS_COMPUTER)
        );

        let req = Request::get("/folders")
            .header(header::HOST, "127.0.0.1:7777")
            .body(Body::empty())
            .unwrap();
        let app = routes()
            .layer(Extension(operator))
            .with_state(Arc::clone(&machines));
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], NO_THIS_COMPUTER);

        let folders = vec![ws.to_str().unwrap().to_owned()];
        let write = Op::Run {
            call_id: "c1".to_owned(),
            folders: folders.clone(),
            tool: "write_file".to_owned(),
            arguments: serde_json::json!({ "path": "a.txt", "content": "x" }).to_string(),
            ask: false,
            approved: true,
        };
        for op in [
            write,
            Op::CheckFolders { folders },
            Op::ListFolder { path: None },
        ] {
            match machines.ask(None, op, FOLDER_TIMEOUT).await {
                Ok(Answer::Refused(why)) => assert_eq!(why, NO_THIS_COMPUTER),
                other => panic!("{other:?}"),
            }
        }
        assert!(!ws.join("a.txt").exists());
    }

    #[test]
    fn an_unanswered_write_is_outcome_unknown_and_an_undelivered_call_not_run() {
        let says = |err, writes| unanswered_tool("Laptop", &err, writes);
        assert!(says(RelayError::NoAnswer, true).starts_with("outcome unknown: Laptop"));
        assert_eq!(
            says(RelayError::NoAnswer, false),
            "Laptop didn't answer in time"
        );
        for (err, writes) in [
            (RelayError::Offline, false),
            (RelayError::Offline, true),
            (RelayError::Busy, false),
            (RelayError::Busy, true),
        ] {
            assert!(says(err, writes).starts_with("not run: Laptop "));
        }
    }
}
