//! The folder menu: listing the folders a machine (or this computer) shares, and making a new
//! one in them.

use axum::Extension;
use axum::Json;
use axum::extract::Path as UrlPath;
use axum::extract::Query;
use axum::extract::State;
use axum::http::StatusCode;
use director_machine::folders::FolderListing;
use director_machine::folders::SharedFolder;
use director_machine::protocol::Answer;
use director_machine::protocol::Op;
use serde::Deserialize;
use serde::Serialize;
use std::sync::Arc;
use ts_rs::TS;

use super::FOLDER_TIMEOUT;
use super::Machines;
use super::OnMachine;
use super::lock::locked;
use super::no_such_machine;
use super::unanswered_tool;
use super::unavailable;
use crate::auth::UserId;
use crate::http::ApiError;
use crate::relay::RelayError;

#[derive(Deserialize)]
pub(super) struct ListQuery {
    path: Option<String>,
}

/// `POST /api/folders` and `/api/machines/:id/folders`: the folder menu's New folder. Also
/// `agents_delegate`'s `new_folder`.
#[derive(Debug, PartialEq, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewFolder {
    /// The folder to make it in, as a listing names it (`FolderListing::path`); it must be
    /// shared there.
    pub parent: String,
    /// One plain part: no separator, at most 255 bytes, a name the OS creates as given.
    pub name: String,
}

/// The answer to `NewFolder`.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct MadeFolder {
    /// The new folder as the OS resolves it, ready to add to a chat's folders.
    pub path: String,
}

/// `GET /api/folders?path=`: a folder's subfolders on this computer, to pick a chat's folders
/// from; without `path`, the home folder's, which a `path` may also start with as `~`. 403 on a
/// server with a public URL and for anyone but the operator (`Machines::this_computer_refusal`);
/// 400 when the path is relative, a network share or device path, missing or not a folder, or
/// when the folder can't be read.
pub(super) async fn list_local_folder(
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
pub(super) async fn list_machine_folder(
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

/// `POST /api/folders`: New folder on this computer (`Op::MakeFolder`): 201 with the folder.
/// 403 as for `GET /api/folders`; 400 with the reason when the folder can't be made
/// (`folders::make_folder`).
pub(super) async fn make_local_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    Json(input): Json<NewFolder>,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    if let Some(why) = machines.this_computer_refusal(user).await? {
        return Err(ApiError::new(StatusCode::FORBIDDEN, why));
    }
    make_folder(&machines, None, input).await
}

/// `POST /api/machines/:id/folders`: the same on one of the caller's machines. 404 when it isn't
/// theirs; 423 while it is locked; 503 while it is offline or busy; 504 when it doesn't answer in
/// 10 s, when the folder may or may not have been made.
pub(super) async fn make_machine_folder(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<NewFolder>,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    make_folder(&machines, Some(&machine), input).await
}

async fn make_folder(
    machines: &Machines,
    machine: Option<&OnMachine>,
    input: NewFolder,
) -> Result<(StatusCode, Json<MadeFolder>), ApiError> {
    let op = Op::MakeFolder {
        parent: input.parent,
        name: input.name,
    };
    let answer = machines
        .ask(machine.map(|machine| machine.id), op, FOLDER_TIMEOUT)
        .await;
    match answer {
        Ok(Answer::Made(made)) => made
            .map(|path| (StatusCode::CREATED, Json(MadeFolder { path })))
            .map_err(ApiError::bad_request),
        Ok(Answer::Refused(why)) => Err(ApiError::bad_request(why)),
        Ok(Answer::NeedsUnlock) => Err(locked(machine)),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't a new folder",
        )),
        Err(err) => {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            let name = machine.map_or("this computer", |machine| &machine.name);
            Err(ApiError::new(status, unanswered_tool(name, &err, true)))
        }
    }
}

impl Machines {
    /// The folders machine `id` shares, as it last said while online (`Relay::shares`).
    pub fn shares(&self, id: i64) -> Vec<SharedFolder> {
        self.relay.shares(id)
    }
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

    use crate::auth::UserId;
    use crate::db::Db;
    use crate::machines::FOLDER_TIMEOUT;
    use crate::machines::Machines;
    use crate::machines::NO_THIS_COMPUTER;
    use crate::machines::routes;
    use crate::sessions::tests::insert_user;
    use axum::Extension;
    use axum::http::StatusCode;
    use axum::http::header;
    use director_machine::folders::Roots;
    use director_machine::protocol::Answer;
    use director_machine::protocol::Op;
    use director_machine::protocol::Shared;
    use rusqlite::params;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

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

    /// New folder: on this computer for the operator alone, on a machine for its owner alone,
    /// and only where that machine shares; what it refuses is a 400 with its reason.
    #[tokio::test]
    async fn new_folder_is_made_on_this_computer_or_the_callers_machine() {
        let root = tempfile::tempdir().unwrap();
        for dir in ["dev", "data", "laptop-data"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let resolved = |rel: &str| dunce::canonicalize(root.path().join(rel)).unwrap();
        let given = |rel: &str| root.path().join(rel).to_str().unwrap().to_owned();
        let db = Db::open_in_memory().unwrap();
        let (operator, other, laptop, offline) = db
            .call(|conn| {
                let ann = insert_user(conn, "ann@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        params![ann.0, name],
                        |row| row.get::<_, i64>(0),
                    )
                };
                let (laptop, offline) = (add("Laptop")?, add("Desk")?);
                Ok((ann, bob, laptop, offline))
            })
            .await
            .unwrap();
        let machines = Arc::new(Machines::new(db, Some(resolved("data").into())));
        // The laptop shares `dev` alone.
        let shared = Shared::new(resolved("laptop-data"), Roots::Under(vec![resolved("dev")]));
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
        let post_as = |user: UserId, uri: String, parent: String, name: &str| {
            let machines = Arc::clone(&machines);
            let body = serde_json::json!({ "parent": parent, "name": name }).to_string();
            async move {
                let req = Request::post(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap();
                let app = routes().layer(Extension(user)).with_state(machines);
                let res = app.oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let on_laptop = format!("/machines/{laptop}/folders");

        // This computer is the operator's alone.
        let (status, body) = post_as(other, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(!root.path().join("dev/a").exists());
        let (status, body) = post_as(operator, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["path"], resolved("dev/a").to_str().unwrap());
        let (status, body) = post_as(operator, "/folders".into(), given("dev"), "a").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("already exists"));

        // On the laptop, for its owner, inside what it shares; elsewhere, refused with why.
        let (status, body) = post_as(operator, on_laptop.clone(), given("dev"), "b").await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["path"], resolved("dev/b").to_str().unwrap());
        let (status, body) = post_as(operator, on_laptop.clone(), given(""), "c").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("isn't shared"));
        assert!(!root.path().join("c").exists());

        // Someone else's machine is a 404, and an offline one a 503; neither makes anything.
        let (status, _) = post_as(other, on_laptop, given("dev"), "d").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let uri = format!("/machines/{offline}/folders");
        let (status, body) = post_as(operator, uri, given("dev"), "d").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body["error"].as_str().unwrap().contains("Desk is offline"));
        assert!(!root.path().join("dev/d").exists());
        serving.abort();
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
            scratch: None,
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
}
