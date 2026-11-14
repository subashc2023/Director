//! Folders: the directories on the daemon's machine a chat works in. A chat that holds one gets
//! the file tools, held to its folders (`fs_scope`). This module checks a chat's folders before
//! they are stored, and lists a folder's subfolders for the web UI's folder menu.

use std::path::{Component, Path, PathBuf, Prefix};

use axum::extract::Query;
use axum::{Json, Router, routing};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::http::ApiError;

/// Most folders a chat holds. Each tool call checks its path against every one.
pub const MAX_FOLDERS: usize = 16;
/// Most subfolder names one listing returns.
const MAX_LISTED: usize = 1000;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FolderListing {
    /// The folder as the OS resolves it: links and `..` followed, in the letter case on disk.
    pub path: String,
    /// The names of its subfolders and of its links to folders, sorted ignoring case; at most
    /// 1,000. A name that isn't valid Unicode is left out: a chat can't hold such a folder.
    pub folders: Vec<String>,
    /// Whether subfolders after the first 1,000 were left out.
    pub truncated: bool,
}

#[derive(Deserialize)]
struct ListQuery {
    path: Option<String>,
}

pub fn routes() -> Router {
    Router::new().route("/folders", routing::get(list))
}

/// `GET /api/folders?path=`: the folder's subfolders, to pick a chat's folders from; without
/// `path`, the home folder's. 400 when the path is relative, a network share or device path,
/// missing or not a folder, or when the folder can't be read.
async fn list(Query(query): Query<ListQuery>) -> Result<Json<FolderListing>, ApiError> {
    tokio::task::spawn_blocking(move || list_folder(query.path.as_deref()))
        .await
        .expect("listing a folder panicked")
        .map(Json)
        .map_err(ApiError::bad_request)
}

/// See `list`; the error is the message for the client.
fn list_folder(raw: Option<&str>) -> Result<FolderListing, String> {
    let home;
    let raw = match raw {
        Some(raw) => raw,
        None => {
            home = std::env::home_dir().ok_or("the daemon's user has no home folder")?;
            home.to_str()
                .ok_or("the home folder's path isn't valid Unicode")?
        }
    };
    let path = resolve_folder(raw)?;
    let cant_read = |err: std::io::Error| format!("{} can't be read: {err}", path.display());
    let mut folders = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(cant_read)? {
        let entry = entry.map_err(cant_read)?;
        let kind = entry.file_type().map_err(cant_read)?;
        // A link is followed, as a file manager shows it; a chat that picks one stores where it
        // leads (`check`).
        if !(kind.is_dir() || (kind.is_symlink() && entry.path().is_dir())) {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            folders.push(name);
        }
    }
    folders.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    let truncated = folders.len() > MAX_LISTED;
    folders.truncate(MAX_LISTED);
    Ok(FolderListing {
        path: unicode(path, raw)?,
        folders,
        truncated,
    })
}

/// The folders to store for a chat asked to hold `raw`, or why they can't be (a message for
/// the client): each as the OS resolves it, in the order given. Refused: more than 16, a
/// relative path, a network share or device path, a missing folder or not a folder, a
/// filesystem root, the same folder twice, one inside another, and the daemon's `data_dir`
/// (resolved), anything inside it or anything holding it. Reads the filesystem.
pub fn check(raw: &[String], data_dir: &Path) -> Result<Vec<String>, String> {
    if raw.len() > MAX_FOLDERS {
        return Err(format!(
            "a chat holds at most {MAX_FOLDERS} folders, not {}",
            raw.len()
        ));
    }
    let mut resolved: Vec<PathBuf> = Vec::with_capacity(raw.len());
    for given in raw {
        let path = resolve_folder(given)?;
        if path.parent().is_none() {
            return Err(format!("{given} is a filesystem root"));
        }
        if data_dir.starts_with(&path) || path.starts_with(data_dir) {
            return Err(format!(
                "{given} holds or is inside the daemon's data directory, where its keys and \
                 database live"
            ));
        }
        for earlier in &resolved {
            if path == *earlier {
                return Err(format!("{} is chosen twice", path.display()));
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
    resolved
        .into_iter()
        .zip(raw)
        .map(|(path, given)| unicode(path, given))
        .collect()
}

/// `raw` as the OS resolves it, if it is an existing local folder; otherwise why not.
fn resolve_folder(raw: &str) -> Result<PathBuf, String> {
    let given = Path::new(raw);
    if !given.is_absolute() {
        return Err(format!("{raw} is not an absolute path"));
    }
    // Before anything touches the disk: opening `\\host\share` makes Windows sign in to `host`.
    if !is_local(given) {
        return Err(format!("{raw} is a network share or device path"));
    }
    let path = dunce::canonicalize(given).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => format!("{raw} does not exist"),
        _ => format!("{raw}: {err}"),
    })?;
    // Checked again as resolved: a mapped drive or a link can lead to a share.
    if !is_local(&path) {
        return Err(format!("{raw} leads to a network share or device path"));
    }
    if !path.is_dir() {
        return Err(format!("{raw} is not a folder"));
    }
    Ok(path)
}

/// `path` as a string, for the API and the database.
fn unicode(path: PathBuf, given: &str) -> Result<String, String> {
    path.into_os_string()
        .into_string()
        .map_err(|_| format!("{given} resolves to a path that isn't valid Unicode"))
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

#[cfg(test)]
mod tests {
    use std::fs;

    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use reqwest::Url;
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;

    /// A temporary tree: `root/data` stands in for the daemon's data directory, and `root/a`,
    /// `root/a/inner` and `root/b` are folders a chat may hold.
    struct Tree {
        root: tempfile::TempDir,
        data: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for dir in ["data/inside", "a/inner", "b"] {
                fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            fs::write(root.path().join("a/file.txt"), "not a folder").unwrap();
            let data = dunce::canonicalize(root.path().join("data")).unwrap();
            Self { root, data }
        }

        /// `rel` under the tree, as given (not resolved).
        fn given(&self, rel: &str) -> String {
            self.root.path().join(rel).to_str().unwrap().to_owned()
        }

        /// `rel` under the tree, as a chat stores it.
        fn resolved(&self, rel: &str) -> String {
            dunce::canonicalize(self.root.path().join(rel))
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned()
        }

        fn check(&self, folders: &[String]) -> Result<Vec<String>, String> {
            check(folders, &self.data)
        }
    }

    #[test]
    fn folders_are_stored_resolved_in_the_order_given() {
        let tree = Tree::new();
        let roundabout = format!("{}/../b", tree.given("a"));
        assert_eq!(
            tree.check(&[roundabout, tree.given("a")]),
            Ok(vec![tree.resolved("b"), tree.resolved("a")])
        );
        assert_eq!(tree.check(&[]), Ok(vec![]));
    }

    #[test]
    fn every_refused_folder_says_why() {
        let tree = Tree::new();
        let a = tree.given("a");
        let root = tree.root.path().ancestors().last().unwrap();
        let mut refused = vec![
            (
                "a relative path",
                vec!["a".to_owned()],
                "not an absolute path",
            ),
            (
                "a missing folder",
                vec![tree.given("nope")],
                "does not exist",
            ),
            ("a file", vec![tree.given("a/file.txt")], "not a folder"),
            (
                "a filesystem root",
                vec![root.to_str().unwrap().to_owned()],
                "filesystem root",
            ),
            (
                "the same folder twice",
                vec![a.clone(), format!("{a}/.")],
                "chosen twice",
            ),
            (
                "one inside another",
                vec![a.clone(), tree.given("a/inner")],
                "one is inside the other",
            ),
            (
                "one holding another",
                vec![tree.given("a/inner"), a.clone()],
                "one is inside the other",
            ),
            (
                "the data directory",
                vec![tree.given("data")],
                "data directory",
            ),
            (
                "one inside the data directory",
                vec![tree.given("data/inside")],
                "data directory",
            ),
            (
                "one holding the data directory",
                vec![tree.given("")],
                "data directory",
            ),
        ];
        if cfg!(windows) {
            refused.push((
                "a network share",
                vec![r"\\server\share\dir".to_owned()],
                "network share or device path",
            ));
            refused.push((
                "a device path",
                vec![r"\\.\PhysicalDrive0".to_owned()],
                "network share or device path",
            ));
        }
        for (why, folders, says) in refused {
            let err = tree.check(&folders).unwrap_err();
            assert!(err.contains(says), "{why}: {err}");
        }
    }

    #[test]
    fn a_chat_holds_at_most_16_folders() {
        let tree = Tree::new();
        let many: Vec<String> = (0..=MAX_FOLDERS)
            .map(|i| {
                let rel = format!("many/{i}");
                fs::create_dir_all(tree.root.path().join(&rel)).unwrap();
                tree.given(&rel)
            })
            .collect();
        assert_eq!(
            tree.check(&many[..MAX_FOLDERS]).map(|stored| stored.len()),
            Ok(MAX_FOLDERS)
        );
        let err = tree.check(&many).unwrap_err();
        assert!(err.contains("at most 16"), "{err}");
    }

    #[test]
    fn a_listing_has_the_subfolders_sorted_ignoring_case() {
        let tree = Tree::new();
        for dir in ["b/Zeta", "b/alpha", "b/Beta"] {
            fs::create_dir(tree.root.path().join(dir)).unwrap();
        }
        fs::write(tree.root.path().join("b/file.txt"), "not a folder").unwrap();
        let listing = list_folder(Some(&format!("{}/../b", tree.given("a")))).unwrap();
        assert_eq!(listing.path, tree.resolved("b"));
        assert_eq!(listing.folders, ["alpha", "Beta", "Zeta"]);
        assert!(!listing.truncated);
        // A root can be listed, though a chat can't hold it.
        let root = tree.root.path().ancestors().last().unwrap();
        assert!(list_folder(Some(root.to_str().unwrap())).is_ok());
    }

    #[test]
    fn a_listing_stops_at_1000_and_says_so() {
        let tree = Tree::new();
        for i in 0..=MAX_LISTED {
            fs::create_dir(tree.root.path().join(format!("b/{i:04}"))).unwrap();
        }
        let listing = list_folder(Some(&tree.given("b"))).unwrap();
        assert_eq!(listing.folders.len(), MAX_LISTED);
        assert_eq!(listing.folders.last().map(String::as_str), Some("0999"));
        assert!(listing.truncated);
    }

    #[test]
    fn without_a_path_the_home_folder_is_listed() {
        let home = dunce::canonicalize(std::env::home_dir().unwrap()).unwrap();
        assert_eq!(
            list_folder(None).unwrap().path,
            home.to_str().unwrap().to_owned()
        );
    }

    #[test]
    fn a_listing_refuses_what_isnt_a_local_folder() {
        let tree = Tree::new();
        let mut refused = vec![
            ("a".to_owned(), "not an absolute path"),
            (tree.given("nope"), "does not exist"),
            (tree.given("a/file.txt"), "not a folder"),
        ];
        if cfg!(windows) {
            refused.push((r"\\server\share".to_owned(), "network share"));
        }
        for (path, says) in refused {
            let err = list_folder(Some(&path)).unwrap_err();
            assert!(err.contains(says), "{path}: {err}");
        }
    }

    #[tokio::test]
    async fn the_route_takes_the_path_from_the_query() {
        let tree = Tree::new();
        fs::create_dir(tree.root.path().join("b/with space & more")).unwrap();
        let get = |path: String| async move {
            let url = Url::parse_with_params("http://127.0.0.1/folders", [("path", path)]).unwrap();
            let uri = format!("{}?{}", url.path(), url.query().unwrap());
            let req = Request::get(uri)
                .header(header::HOST, "127.0.0.1:7777")
                .body(Body::empty())
                .unwrap();
            let res = routes().oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        };
        let (status, body) = get(tree.given("b")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["path"], tree.resolved("b"));
        assert_eq!(body["folders"], serde_json::json!(["with space & more"]));
        assert_eq!(body["truncated"], false);
        let (status, body) = get(tree.given("nope")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("does not exist"));
    }
}
