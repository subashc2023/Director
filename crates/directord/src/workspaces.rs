//! Workspaces: named sets of directories on the daemon's machine. A chat in a workspace gets the
//! file and shell tools, held to its directories. Each account has its own: another account's
//! workspace is the same as a missing one.

use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;

/// Longest accepted workspace name, in Unicode scalar values. The web UI's input mirrors it.
const NAME_MAX_CHARS: usize = 200;
/// Most directories a workspace holds. Each tool call checks its path against every one.
const MAX_DIRS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDir {
    /// An absolute path on the daemon's machine. A workspace keeps it as the OS resolved it when
    /// the workspace was saved: links and `..` followed, in the letter case on disk.
    pub path: String,
    /// Whether the file tools may change files here. A shell command isn't held to it.
    pub writable: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
    /// In the order given; the first is where relative paths start.
    pub dirs: Vec<WorkspaceDir>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceInput {
    /// Surrounding whitespace is trimmed; the rest must be 1 to 200 characters.
    pub name: String,
    /// 1 to 16 existing local directories. Refused: a relative path, a network share or device
    /// path, a filesystem root, the same directory twice, one inside another, and the daemon's
    /// data directory, anything inside it or anything holding it.
    pub dirs: Vec<WorkspaceDir>,
}

/// What the routes need: the database, and the data directory to keep out of every workspace.
#[derive(Clone)]
pub struct Workspaces {
    db: Db,
    /// As the OS resolves it (`dunce::canonicalize`), like the stored directories.
    data_dir: Arc<Path>,
}

impl Workspaces {
    /// Fails if `data_dir` can't be resolved: it must exist.
    pub fn new(db: Db, data_dir: &Path) -> std::io::Result<Self> {
        Ok(Self {
            db,
            data_dir: dunce::canonicalize(data_dir)?.into(),
        })
    }

    /// `check` on a blocking thread, since it reads the filesystem; its refusal is a 400.
    async fn check(&self, input: WorkspaceInput) -> Result<(String, Vec<WorkspaceDir>), ApiError> {
        let data_dir = Arc::clone(&self.data_dir);
        tokio::task::spawn_blocking(move || check(&input, &data_dir))
            .await
            .expect("the directory check panicked")
            .map_err(ApiError::bad_request)
    }
}

pub fn routes() -> Router<Workspaces> {
    Router::new()
        .route("/workspaces", routing::get(list).post(create))
        .route("/workspaces/{id}", routing::put(replace).delete(remove))
}

/// The signed-in account's workspaces, oldest first.
async fn list(
    State(workspaces): State<Workspaces>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Workspace>>, ApiError> {
    Ok(Json(workspaces.db.call(move |conn| all(conn, user)).await?))
}

/// 201 and the new workspace; 400 for what `WorkspaceInput` refuses.
async fn create(
    State(workspaces): State<Workspaces>,
    Extension(user): Extension<UserId>,
    Json(input): Json<WorkspaceInput>,
) -> Result<(StatusCode, Json<Workspace>), ApiError> {
    let (name, dirs) = workspaces.check(input).await?;
    let workspace = workspaces
        .db
        .call(move |conn| insert(conn, user, &name, &dirs))
        .await?;
    tracing::info!(workspace_id = workspace.id, "workspace created");
    Ok((StatusCode::CREATED, Json(workspace)))
}

/// Replaces the workspace's name and directories; 400 as for `create`, 404 if it isn't the
/// account's. Its chats' next tool calls use the new directories.
async fn replace(
    State(workspaces): State<Workspaces>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<WorkspaceInput>,
) -> Result<Json<Workspace>, ApiError> {
    let (name, dirs) = workspaces.check(input).await?;
    workspaces
        .db
        .call(move |conn| update(conn, user, id, &name, &dirs))
        .await?
        .map(Json)
        .ok_or_else(not_found)
}

/// 204; its chats carry on in no workspace. 404 if it isn't the account's.
async fn remove(
    State(workspaces): State<Workspaces>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
) -> Result<StatusCode, ApiError> {
    let deleted = workspaces
        .db
        .call(move |conn| delete(conn, user, id))
        .await?;
    if deleted {
        tracing::info!(workspace_id = id, "workspace deleted");
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such workspace")
}

/// The name and directories to store for `input`, or why it can't be stored (a message for the
/// client): the name trimmed, and each directory as the OS resolves it. Reads the filesystem.
fn check(input: &WorkspaceInput, data_dir: &Path) -> Result<(String, Vec<WorkspaceDir>), String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("name must not be empty".to_owned());
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(format!("name must be at most {NAME_MAX_CHARS} characters"));
    }
    if input.dirs.is_empty() || input.dirs.len() > MAX_DIRS {
        return Err(format!(
            "a workspace holds 1 to {MAX_DIRS} directories, not {}",
            input.dirs.len()
        ));
    }
    let mut resolved: Vec<PathBuf> = Vec::with_capacity(input.dirs.len());
    for dir in &input.dirs {
        let path = resolve_dir(&dir.path, data_dir)?;
        for earlier in &resolved {
            if path == *earlier {
                return Err(format!("{} is listed twice", path.display()));
            }
            if path.starts_with(earlier) || earlier.starts_with(&path) {
                return Err(format!(
                    "{} and {} overlap: one is inside the other",
                    earlier.display(),
                    path.display()
                ));
            }
        }
        resolved.push(path);
    }
    let dirs = input
        .dirs
        .iter()
        .zip(resolved)
        .map(|(dir, path)| {
            let path = path.into_os_string().into_string().map_err(|_| {
                format!("{:?} resolves to a path that isn't valid Unicode", dir.path)
            })?;
            Ok(WorkspaceDir {
                path,
                writable: dir.writable,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok((name.to_owned(), dirs))
}

/// `raw` as the OS resolves it, if it is a directory a workspace may hold.
fn resolve_dir(raw: &str, data_dir: &Path) -> Result<PathBuf, String> {
    let given = Path::new(raw);
    if !given.is_absolute() {
        return Err(format!("{raw:?} is not an absolute path"));
    }
    if !is_local(given) {
        return Err(format!("{raw:?} is a network share or device path"));
    }
    let path = dunce::canonicalize(given).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => format!("{raw:?} does not exist"),
        _ => format!("{raw:?}: {err}"),
    })?;
    // Checked again as resolved: a mapped drive or a link can lead to a share.
    if !is_local(&path) {
        return Err(format!("{raw:?} leads to a network share or device path"));
    }
    if !path.is_dir() {
        return Err(format!("{raw:?} is not a directory"));
    }
    if path.parent().is_none() {
        return Err(format!("{raw:?} is a filesystem root"));
    }
    if data_dir.starts_with(&path) || path.starts_with(data_dir) {
        return Err(format!(
            "{raw:?} holds or is inside the daemon's data directory, where its keys and database \
             live"
        ));
    }
    Ok(path)
}

/// No prefix (Unix), or a drive letter (Windows); not a share (`\\server\share`) or a device.
pub fn is_local(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => true,
    }
}

const COLUMNS: &str = "id, name, dirs, created_at, updated_at";

fn workspace_from_row(row: &Row) -> rusqlite::Result<Workspace> {
    let dirs: String = row.get("dirs")?;
    Ok(Workspace {
        id: row.get("id")?,
        name: row.get("name")?,
        dirs: serde_json::from_str(&dirs).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("workspaces.dirs: {err}").into(),
            )
        })?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn dirs_json(dirs: &[WorkspaceDir]) -> String {
    serde_json::to_string(dirs).expect("strings and booleans always serialize")
}

/// All of `user`'s workspaces, oldest first.
pub fn all(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Workspace>> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM workspaces WHERE user_id = ?1 ORDER BY id"
    ))?
    .query_map([user.0], workspace_from_row)?
    .collect()
}

/// `user`'s workspace `id`, or `None` if it doesn't exist or is someone else's.
pub fn get(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Workspace>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM workspaces WHERE id = ?1 AND user_id = ?2"),
        params![id, user.0],
        workspace_from_row,
    )
    .optional()
}

/// `name` and `dirs` must come from `check`.
fn insert(
    conn: &Connection,
    user: UserId,
    name: &str,
    dirs: &[WorkspaceDir],
) -> rusqlite::Result<Workspace> {
    conn.query_row(
        &format!(
            "INSERT INTO workspaces (user_id, name, dirs) VALUES (?1, ?2, ?3) RETURNING {COLUMNS}"
        ),
        params![user.0, name, dirs_json(dirs)],
        workspace_from_row,
    )
}

/// `name` and `dirs` must come from `check`. `None` if it isn't `user`'s.
fn update(
    conn: &Connection,
    user: UserId,
    id: i64,
    name: &str,
    dirs: &[WorkspaceDir],
) -> rusqlite::Result<Option<Workspace>> {
    conn.query_row(
        &format!(
            "UPDATE workspaces
             SET name = ?3, dirs = ?4, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?1 AND user_id = ?2 RETURNING {COLUMNS}"
        ),
        params![id, user.0, name, dirs_json(dirs)],
        workspace_from_row,
    )
    .optional()
}

/// Whether `user` had workspace `id`. Its sessions' `workspace_id` becomes null (the foreign key).
fn delete(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<bool> {
    let deleted = conn.execute(
        "DELETE FROM workspaces WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
    )?;
    Ok(deleted > 0)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "127.0.0.1:7777");
        let body = match body {
            Some(json) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Two accounts, and a temporary tree: `root/data` is the daemon's data directory, and
    /// `root/a`, `root/b` and `root/a/inner` are directories to put in workspaces.
    struct World {
        workspaces: Workspaces,
        ada: UserId,
        bob: UserId,
        root: tempfile::TempDir,
    }

    impl World {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for dir in ["data", "a/inner", "b"] {
                std::fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            std::fs::write(root.path().join("a/file.txt"), "not a directory").unwrap();
            let db = Db::open_in_memory().unwrap();
            let (ada, bob) = db
                .call(|conn| {
                    Ok((
                        insert_user(conn, "ada@example.com"),
                        insert_user(conn, "bob@example.com"),
                    ))
                })
                .await
                .unwrap();
            let workspaces = Workspaces::new(db, &root.path().join("data")).unwrap();
            Self {
                workspaces,
                ada,
                bob,
                root,
            }
        }

        fn app_as(&self, user: UserId) -> Router {
            routes()
                .layer(Extension(user))
                .with_state(self.workspaces.clone())
        }

        /// `rel` under the tree, as given (not resolved).
        fn path(&self, rel: &str) -> String {
            self.root.path().join(rel).to_str().unwrap().to_owned()
        }

        /// `rel` under the tree, as a stored workspace shows it.
        fn resolved(&self, rel: &str) -> String {
            dunce::canonicalize(self.root.path().join(rel))
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        }
    }

    fn input(name: &str, dirs: &[(&str, bool)]) -> Value {
        let dirs: Vec<Value> = dirs
            .iter()
            .map(|(path, writable)| json!({ "path": path, "writable": writable }))
            .collect();
        json!({ "name": name, "dirs": dirs })
    }

    #[tokio::test]
    async fn an_account_creates_lists_replaces_and_deletes_its_workspaces() {
        let world = World::new().await;
        let app = world.app_as(world.ada);
        assert_eq!(
            send(&app, Method::GET, "/workspaces", None).await,
            (StatusCode::OK, json!([]))
        );

        // A path with `..` in it is stored resolved, and the name trimmed.
        let roundabout = format!("{}/../b", world.path("a"));
        let body = input("  Site ", &[(&world.path("a"), true), (&roundabout, false)]);
        let (status, created) = send(&app, Method::POST, "/workspaces", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(created["name"], "Site");
        assert_eq!(
            created["dirs"],
            json!([
                { "path": world.resolved("a"), "writable": true },
                { "path": world.resolved("b"), "writable": false },
            ])
        );
        let id = created["id"].as_i64().unwrap();
        let (_, listed) = send(&app, Method::GET, "/workspaces", None).await;
        assert_eq!(listed, json!([created]));

        let uri = format!("/workspaces/{id}");
        let body = input("Docs", &[(&world.path("b"), true)]);
        let (status, replaced) = send(&app, Method::PUT, &uri, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{replaced}");
        assert_eq!(
            (
                replaced["id"].as_i64(),
                &replaced["name"],
                &replaced["dirs"]
            ),
            (
                Some(id),
                &json!("Docs"),
                &json!([{ "path": world.resolved("b"), "writable": true }])
            )
        );
        assert_eq!(replaced["created_at"], created["created_at"]);

        assert_eq!(
            send(&app, Method::DELETE, &uri, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            send(&app, Method::GET, "/workspaces", None).await.1,
            json!([])
        );
        assert_eq!(
            send(&app, Method::DELETE, &uri, None).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn each_account_sees_and_changes_only_its_own_workspaces() {
        let world = World::new().await;
        let (as_ada, as_bob) = (world.app_as(world.ada), world.app_as(world.bob));
        let body = input("Ada's", &[(&world.path("a"), true)]);
        let (_, adas) = send(&as_ada, Method::POST, "/workspaces", Some(body)).await;
        let uri = format!("/workspaces/{}", adas["id"]);

        assert_eq!(
            send(&as_bob, Method::GET, "/workspaces", None).await.1,
            json!([])
        );
        let body = input("Bob's now", &[(&world.path("b"), true)]);
        assert_eq!(
            send(&as_bob, Method::PUT, &uri, Some(body)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&as_bob, Method::DELETE, &uri, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&as_ada, Method::GET, "/workspaces", None).await.1,
            json!([adas])
        );
    }

    #[tokio::test]
    async fn every_refused_input_is_a_400_and_changes_nothing() {
        let world = World::new().await;
        let app = world.app_as(world.ada);
        let body = input("Kept", &[(&world.path("a"), true)]);
        let (_, kept) = send(&app, Method::POST, "/workspaces", Some(body)).await;
        let uri = format!("/workspaces/{}", kept["id"]);

        let a = world.path("a");
        let root = world.root.path().ancestors().last().unwrap();
        let root = root.to_str().unwrap();
        let seventeen: Vec<(String, bool)> = (0..=MAX_DIRS)
            .map(|i| {
                let dir = world.root.path().join(format!("many/{i}"));
                std::fs::create_dir_all(&dir).unwrap();
                (dir.to_str().unwrap().to_owned(), false)
            })
            .collect();
        let seventeen: Vec<(&str, bool)> =
            seventeen.iter().map(|(p, w)| (p.as_str(), *w)).collect();
        let mut refused = vec![
            ("a blank name", input("  ", &[(&a, true)])),
            (
                "a long name",
                input(&"n".repeat(NAME_MAX_CHARS + 1), &[(&a, true)]),
            ),
            ("no directories", input("W", &[])),
            ("17 directories", input("W", &seventeen)),
            ("a relative path", input("W", &[("a", true)])),
            (
                "a missing directory",
                input("W", &[(&world.path("nope"), true)]),
            ),
            ("a file", input("W", &[(&world.path("a/file.txt"), true)])),
            ("a filesystem root", input("W", &[(root, true)])),
            (
                "the same directory twice",
                input("W", &[(&a, true), (&format!("{a}/."), false)]),
            ),
            (
                "one inside another",
                input("W", &[(&a, true), (&world.path("a/inner"), true)]),
            ),
            (
                "one holding another",
                input("W", &[(&world.path("a/inner"), true), (&a, true)]),
            ),
            (
                "the data directory",
                input("W", &[(&world.path("data"), true)]),
            ),
            (
                "one holding the data directory",
                input("W", &[(&world.path(""), true)]),
            ),
        ];
        std::fs::create_dir_all(world.root.path().join("data/inside")).unwrap();
        refused.push((
            "one inside the data directory",
            input("W", &[(&world.path("data/inside"), true)]),
        ));
        if cfg!(windows) {
            refused.push((
                "a network share",
                input("W", &[(r"\\server\share\dir", true)]),
            ));
            refused.push((
                "a device path",
                input("W", &[(r"\\.\PhysicalDrive0", true)]),
            ));
        }
        for (why, body) in refused {
            for (method, uri) in [(Method::POST, "/workspaces"), (Method::PUT, uri.as_str())] {
                let (status, reply) = send(&app, method, uri, Some(body.clone())).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{why}: {reply}");
                assert!(reply["error"].is_string(), "{why}");
            }
        }
        // Not JSON of this shape: refused by the extractor.
        for body in [
            json!({ "name": "W", "dirs": [{ "path": a }] }),
            json!({ "name": "W", "dirs": [{ "path": a, "writable": true, "extra": 1 }] }),
            json!({ "name": "W", "dirs": a }),
            json!({ "dirs": [] }),
        ] {
            let (status, _) = send(&app, Method::POST, "/workspaces", Some(body)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert_eq!(
            send(&app, Method::GET, "/workspaces", None).await.1,
            json!([kept])
        );
    }

    #[test]
    fn the_limits_are_inclusive() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let dirs: Vec<WorkspaceDir> = (0..MAX_DIRS)
            .map(|i| {
                let dir = root.path().join(i.to_string());
                std::fs::create_dir(&dir).unwrap();
                WorkspaceDir {
                    path: dir.to_str().unwrap().to_owned(),
                    writable: false,
                }
            })
            .collect();
        let name = "🦀".repeat(NAME_MAX_CHARS);
        let input = WorkspaceInput {
            name: name.clone(),
            dirs,
        };
        let (stored, dirs) = check(&input, &dunce::canonicalize(&data).unwrap()).unwrap();
        assert_eq!((stored, dirs.len()), (name, MAX_DIRS));
    }

    #[tokio::test]
    async fn deleting_an_account_deletes_its_workspaces() {
        let world = World::new().await;
        let (ada, bob) = (world.ada, world.bob);
        let dirs = vec![WorkspaceDir {
            path: world.resolved("a"),
            writable: true,
        }];
        let left = world
            .workspaces
            .db
            .call(move |conn| {
                insert(conn, ada, "Ada's", &dirs)?;
                insert(conn, bob, "Bob's", &dirs)?;
                conn.execute("DELETE FROM users WHERE id = ?1", [ada.0])?;
                Ok((all(conn, ada)?.len(), all(conn, bob)?.len()))
            })
            .await
            .unwrap();
        assert_eq!(left, (0, 1));
    }
}
