//! The folder menu's route: lists a folder on the daemon's own disk (`Op::ListFolder`).

use std::path::Path;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Json, Router, routing};
use director_machine::folders::FolderListing;
use director_machine::protocol::{self, Answer, Op};
use serde::Deserialize;

use crate::http::ApiError;

#[derive(Deserialize)]
struct ListQuery {
    path: Option<String>,
}

/// The state is the daemon's data directory, resolved.
pub fn routes() -> Router<Arc<Path>> {
    Router::new().route("/folders", routing::get(list))
}

/// `GET /api/folders?path=`: the folder's subfolders, to pick a chat's folders from; without
/// `path`, the home folder's. 400 when the path is relative, a network share or device path,
/// missing or not a folder, or when the folder can't be read.
async fn list(
    State(data_dir): State<Arc<Path>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<FolderListing>, ApiError> {
    let op = Op::ListFolder { path: query.path };
    let answer = tokio::task::spawn_blocking(move || protocol::serve(op, &data_dir))
        .await
        .expect("listing a folder panicked");
    match answer {
        Answer::Folders(listing) => listing.map(Json).map_err(ApiError::bad_request),
        _ => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't a listing",
        )),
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

    #[tokio::test]
    async fn the_route_takes_the_path_from_the_query() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("b/with space & more")).unwrap();
        fs::create_dir_all(root.path().join("data")).unwrap();
        let data_dir: Arc<Path> = dunce::canonicalize(root.path().join("data"))
            .unwrap()
            .into();
        let given = |rel: &str| root.path().join(rel).to_str().unwrap().to_owned();
        let get = |path: String| {
            let data_dir = Arc::clone(&data_dir);
            async move {
                let url =
                    Url::parse_with_params("http://127.0.0.1/folders", [("path", path)]).unwrap();
                let uri = format!("{}?{}", url.path(), url.query().unwrap());
                let req = Request::get(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap();
                let res = routes().with_state(data_dir).oneshot(req).await.unwrap();
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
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
}
