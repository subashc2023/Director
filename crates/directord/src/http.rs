//! HTTP surface: the JSON API under `/api`, plus the built web UI when one is available.

use std::path::Path;
use std::sync::Arc;

use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;
use ts_rs::TS;

use crate::chat::{self, Chat};
use crate::db::Db;
use crate::openrouter::{self, OpenRouter, OpenRouterError};
use crate::projects;

/// The long-lived services the routes use. Each feature's routes get only the part they need.
pub struct AppState {
    pub db: Db,
    pub openrouter: Arc<OpenRouter>,
    pub chat: Arc<Chat>,
}

/// Builds the whole HTTP app. With `web_dir`, also serves that directory (a built SPA) for
/// every non-API path, falling back to its `index.html`.
pub fn router(state: AppState, web_dir: Option<&Path>) -> Router {
    let api = Router::new()
        .route("/health", get(health))
        .merge(projects::routes().with_state(state.db))
        .merge(openrouter::routes().with_state(state.openrouter))
        .merge(chat::routes().with_state(state.chat))
        // Without this, unknown /api paths would fall through to the web UI's index.html.
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "no such API route") });

    let mut app = Router::new().nest("/api", api);
    if let Some(dir) = web_dir {
        // Client-side routes such as /projects have no file on disk; index.html serves them.
        app = app
            .fallback_service(ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html"))));
    }
    app.layer(middleware::from_fn(require_loopback_host))
        .layer(desktop_cors())
        .layer(TraceLayer::new_for_http())
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct Health {
    /// Version of the running directord build.
    pub version: String,
}

async fn health() -> Json<Health> {
    Json(Health {
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// An error response: `status` with the JSON body `ApiErrorBody`.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct ApiErrorBody {
    pub error: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: self.message,
            }),
        )
            .into_response()
    }
}

/// A failed query is a bug or a broken disk, never the caller's fault: log the detail and
/// answer with a bare 500.
impl From<rusqlite::Error> for ApiError {
    fn from(err: rusqlite::Error) -> Self {
        tracing::error!(error = %err, "database query failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

/// Where OpenRouter's answer goes: 503 when the key isn't set, 504 on a timeout, 404 for an
/// unknown model, and 502 for everything else that went wrong upstream. The message is safe to
/// show: it names the variable to fix, never a key.
impl From<OpenRouterError> for ApiError {
    fn from(err: OpenRouterError) -> Self {
        let status = match err {
            OpenRouterError::NotConfigured { .. } => StatusCode::SERVICE_UNAVAILABLE,
            OpenRouterError::NotFound => StatusCode::NOT_FOUND,
            OpenRouterError::Timeout => StatusCode::GATEWAY_TIMEOUT,
            OpenRouterError::Rejected { .. }
            | OpenRouterError::Unavailable(_)
            | OpenRouterError::BadResponse(_) => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, err.to_string())
    }
}

/// The permission check for every route. Until the daemon has authentication, its permission
/// model is "can reach the loopback socket": `main` refuses non-loopback binds, and this rejects
/// requests whose Host isn't a loopback name. Without it, any web page could drive the API by
/// pointing its own hostname at 127.0.0.1 (DNS rebinding), since the browser would then treat
/// the daemon as that page's own origin.
async fn require_loopback_host(req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    if host.is_some_and(is_loopback_host) {
        next.run(req).await
    } else {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "address the daemon as localhost, 127.0.0.1 or [::1]",
        )
        .into_response()
    }
}

/// True for `localhost`, `127.0.0.1` and `[::1]`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "[::1]"
}

/// The packaged desktop app loads its UI from a Tauri origin and calls the daemon cross-origin.
/// (In development its UI comes from the Vite dev server, which proxies /api: same origin.)
fn desktop_cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("tauri://localhost"), // macOS, Linux
            HeaderValue::from_static("http://tauri.localhost"), // Windows
        ])
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::chat_completions::ChatCompletions;

    const HOST: &str = "127.0.0.1:7777";

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        host: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host);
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
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn test_state() -> AppState {
        let db = Db::open_in_memory().unwrap();
        // No key and an address nothing listens on: these tests never reach the model.
        let completions = ChatCompletions::new(
            "http://127.0.0.1:9".parse().unwrap(),
            None,
            "test/model".to_owned(),
        );
        // No keys, and a base URL nothing listens on: tests here never reach OpenRouter.
        let openrouter = Arc::new(
            OpenRouter::new("http://127.0.0.1:9/api/v1".parse().unwrap(), None, None).unwrap(),
        );
        AppState {
            chat: Arc::new(Chat::new(
                db.clone(),
                Arc::new(completions),
                Arc::clone(&openrouter),
            )),
            db,
            openrouter,
        }
    }

    fn api_only() -> Router {
        router(test_state(), None)
    }

    #[tokio::test]
    async fn created_projects_are_listed_in_order() {
        let app = api_only();
        let (status, body) = send(&app, Method::GET, "/api/projects", HOST, None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "[]"));

        for name in ["  Alpha ", "Beta"] {
            let (status, _) = send(
                &app,
                Method::POST,
                "/api/projects",
                HOST,
                Some(json!({ "name": name })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }

        let (status, body) = send(&app, Method::GET, "/api/projects", HOST, None).await;
        assert_eq!(status, StatusCode::OK);
        let projects: Vec<Value> = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> = projects
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Alpha", "Beta"]);
        assert!(projects[0]["created_at"].as_str().unwrap().ends_with('Z'));
    }

    #[tokio::test]
    async fn blank_name_is_a_400_with_a_json_error() {
        let (status, body) = send(
            &api_only(),
            Method::POST,
            "/api/projects",
            HOST,
            Some(json!({ "name": "   " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(body["error"].is_string());
    }

    #[tokio::test]
    async fn unknown_api_paths_404_while_other_paths_serve_the_ui() {
        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"), "<!doctype html>ui").unwrap();
        let app = router(test_state(), Some(web.path()));

        let (status, body) = send(&app, Method::GET, "/api/nope", HOST, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_string());

        let (status, body) = send(&app, Method::GET, "/projects", HOST, None).await;
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::OK, "<!doctype html>ui")
        );
    }

    #[tokio::test]
    async fn non_loopback_host_is_forbidden() {
        let app = api_only();
        for host in [
            "evil.example",
            "evil.example:7777",
            "127.0.0.1.evil.example",
        ] {
            let (status, _) = send(&app, Method::GET, "/api/health", host, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "host {host}");
        }
        let (status, _) = send(&app, Method::GET, "/api/health", "localhost:7777", None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn an_unset_openrouter_key_is_a_503_naming_the_variable() {
        let (status, body) = send(
            &api_only(),
            Method::GET,
            "/api/openrouter/balance",
            HOST,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("OPENROUTER_MANAGEMENT_KEY")
        );
    }

    #[test]
    fn openrouter_errors_map_to_distinct_statuses() {
        let status = |err: OpenRouterError| ApiError::from(err).status;
        assert_eq!(
            status(OpenRouterError::NotConfigured { env_var: "K" }),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            status(OpenRouterError::Rejected {
                env_var: "K",
                message: "m".into()
            }),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(status(OpenRouterError::NotFound), StatusCode::NOT_FOUND);
        assert_eq!(
            status(OpenRouterError::Timeout),
            StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            status(OpenRouterError::Unavailable("x".into())),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            status(OpenRouterError::BadResponse("x".into())),
            StatusCode::BAD_GATEWAY
        );
    }

    #[test]
    fn loopback_host_names() {
        for host in [
            "localhost",
            "LOCALHOST:7777",
            "127.0.0.1",
            "127.0.0.1:1",
            "[::1]",
            "[::1]:7777",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "",
            ":7777",
            "localhost.evil.example",
            "127.0.0.2",
            "[::2]:7777",
            "localhost:abc",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}
