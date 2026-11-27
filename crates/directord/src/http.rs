//! HTTP surface: the JSON API under `/api`, plus the built web UI when one is available.

use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicBool};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, BodyDataStream, Bytes, HttpBody as _};
use axum::extract::{MatchedPath, Query, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::Stream;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tower_http::services::{ServeDir, ServeFile};
use ts_rs::TS;

use crate::auth::{self, Auth, Caller, UserId};
use crate::chat::{self, Chat};
use crate::db::Db;
use crate::director;
use crate::inference::Inference;
use crate::ledger;
use crate::load::Requests;
use crate::machines::{self, Machines};
use crate::notifications::{self, Notifier};
use crate::openrouter::{self, OpenRouter, OpenRouterError};
use crate::orgs::{self, Orgs};
use crate::pins;
use crate::providers;
use crate::public_limit::{Address, PublicLimit};
use crate::tiers;
use crate::visibility;
use crate::wiki;

/// The long-lived services the routes use. Each feature's routes get only the part they need.
pub struct AppState {
    pub db: Db,
    pub auth: Arc<Auth>,
    pub openrouter: Arc<OpenRouter>,
    pub chat: Arc<Chat>,
    pub inference: Arc<Inference>,
    pub machines: Arc<Machines>,
    pub orgs: Arc<Orgs>,
    pub notifier: Arc<Notifier>,
    /// Where browsers reach this server from elsewhere, if they do (`DIRECTOR_PUBLIC_URL`).
    pub public_url: Option<Arc<PublicUrl>>,
    /// Counted for the `load` line as each request is logged (`log_request`).
    pub requests: Arc<Requests>,
}

/// The address browsers reach this server at from other computers (`DIRECTOR_PUBLIC_URL`), through
/// a proxy that terminates TLS: requests may name it as well as loopback.
#[derive(Debug, PartialEq, Eq)]
pub struct PublicUrl {
    /// As a browser sends it in `Origin`: `https://director.example.com`, with a port only when it
    /// isn't 443.
    origin: String,
    /// As a request names it in `Host`: the host, and the port as above.
    host: String,
}

impl PublicUrl {
    /// `raw` must be https, since browsers send passwords and the login cookie to it, and nothing
    /// after the host and port but an optional `/`, since the web app and the API are served from
    /// the root. The message doesn't repeat `raw`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let url = Url::parse(raw).map_err(|err| format!("isn't a URL: {err}"))?;
        if url.scheme() != "https" {
            return Err("must be https: browsers send passwords and the login cookie to it".into());
        }
        let bare = url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none();
        let Some(host) = url.host_str().filter(|_| bare) else {
            return Err(
                "must be the server's address alone, such as https://director.example.com".into(),
            );
        };
        // `port` is `None` for 443, as browsers leave it out of `Host` and `Origin` then.
        let host = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            host,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }
}

/// Builds the whole HTTP app. With `web_dir`, also serves that directory (a built SPA) for
/// every non-API path, falling back to its `index.html`; fails if that file can't be read,
/// since the Content-Security-Policy is derived from it.
///
/// Every `/api` route needs a login except those `is_public` lists: `authenticate` is the one
/// check, applied to the whole app, so a route added anywhere is protected by default.
pub fn router(state: AppState, web_dir: Option<&Path>) -> io::Result<Router> {
    let csp = web_dir
        .map(content_security_policy)
        .transpose()?
        .map(|policy| HeaderValue::from_str(&policy).expect("a policy built from ASCII parts"));
    let api = Router::new()
        .route("/health", get(health).with_state(state.db.clone()))
        .merge(auth::routes().with_state(Arc::clone(&state.auth)))
        .merge(visibility::routes().with_state(state.db.clone()))
        .merge(pins::routes().with_state(state.db.clone()))
        .merge(tiers::routes().with_state(state.db.clone()))
        .merge(director::routes().with_state(state.db.clone()))
        .merge(wiki::routes().with_state(wiki::Wiki {
            db: state.db.clone(),
            limits: state.chat.storage_limits(),
        }))
        .merge(ledger::routes().with_state(state.db))
        .merge(machines::routes().with_state(state.machines))
        .merge(orgs::routes().with_state(state.orgs))
        .merge(openrouter::routes().with_state(state.openrouter))
        .merge(chat::routes().with_state(state.chat))
        .merge(notifications::routes().with_state(state.notifier))
        .merge(providers::routes().with_state(state.inference))
        // Without this, unknown /api paths would fall through to the web UI's index.html.
        .fallback(|| async { ApiError::new(StatusCode::NOT_FOUND, "no such API route") });

    let mut app = Router::new().nest("/api", api);
    if let Some(dir) = web_dir {
        // Each file goes out as the `.br` or `.gz` copy beside it when the browser accepts one
        // (apps/web/scripts/compress.mjs writes them at build time). Vite names assets by their
        // content, so a missing one is a 404 rather than index.html, which would then be cached
        // as that asset (see `security_headers`).
        let assets = ServeDir::new(dir.join("assets"))
            .precompressed_br()
            .precompressed_gzip();
        // Client-side routes such as /chat have no file on disk; index.html serves them.
        let index = ServeFile::new(dir.join("index.html"))
            .precompressed_br()
            .precompressed_gzip();
        app = app.nest_service("/assets", assets).fallback_service(
            ServeDir::new(dir)
                .precompressed_br()
                .precompressed_gzip()
                .fallback(index),
        );
    }
    let limit = Arc::new(PublicLimit::default());
    // The last layer added runs first: headers wrap everything, so refusals carry them too.
    Ok(app
        .layer(middleware::from_fn_with_state(state.auth, authenticate))
        .layer(middleware::from_fn_with_state(
            (state.public_url.clone(), limit),
            limit_public,
        ))
        .layer(middleware::from_fn_with_state(
            state.public_url.clone(),
            require_known_origin,
        ))
        .layer(middleware::from_fn_with_state(
            state.public_url,
            require_known_host,
        ))
        .layer(middleware::from_fn_with_state(csp, security_headers))
        .layer(middleware::from_fn_with_state(state.requests, log_request))
        .layer(middleware::from_fn(close_unless_body_read)))
}

/// Says `Connection: close` on an answer given before its request's body was read to the end:
/// `limit_public`'s 429 and `authenticate`'s 401, which answer before reading on purpose, a route
/// that takes no body, or a body refused partway (413). hyper can't find the next request
/// without reading past this body, so it reads on only if the rest has already arrived, and
/// otherwise drops the connection after the answer. It decides that once the answer's head is
/// out, though, so the client isn't told, and the next request it sends on the connection fails:
/// a broken pipe, or a 502 from a proxy that reused it.
async fn close_unless_body_read(req: Request, next: Next) -> Response {
    if req.body().is_end_stream() {
        return next.run(req).await;
    }
    let read = Arc::new(AtomicBool::new(false));
    let req = req.map(|body| {
        Body::from_stream(ReadToEnd {
            data: body.into_data_stream(),
            read: Arc::clone(&read),
        })
    });
    let mut res = next.run(req).await;
    if !read.load(atomic::Ordering::Relaxed) {
        res.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    res
}

/// A request body's data, noting in `read` when it has all been read. Rebuilt from a stream, the
/// body loses its size hint and trailers, which nothing reading a request here uses.
struct ReadToEnd {
    data: BodyDataStream,
    read: Arc<AtomicBool>,
}

impl Stream for ReadToEnd {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = Pin::new(&mut self.data).poll_next(cx);
        if let Poll::Ready(None) = next {
            self.read.store(true, atomic::Ordering::Relaxed);
        }
        next
    }
}

/// Logs each request at `info` once its response's head is ready, and counts it for the `load`
/// line: the method, the route's pattern, the status and the milliseconds taken. The pattern
/// (`/api/sessions/{id}`) and never the path, so ids, folder paths and queries stay out of the
/// log; every path outside `/api` is a file of the web UI and logs as `web`. An events stream or
/// a machine's link logs as it opens.
async fn log_request(State(requests): State<Arc<Requests>>, req: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = req.method().clone();
    let route = if !is_api_path(req.uri().path()) {
        "web".to_owned()
    } else {
        match req.extensions().get::<MatchedPath>() {
            Some(matched) => matched.as_str().to_owned(),
            None => "/api (no such route)".to_owned(),
        }
    };
    let response = next.run(req).await;
    let status = response.status();
    requests.count(status);
    tracing::info!(
        %method,
        route,
        status = status.as_u16(),
        ms = started.elapsed().as_secs_f64() * 1_000.0,
        "request"
    );
    response
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct Health {
    /// Version of the running directord build.
    pub version: String,
}

/// How long `/api/health` waits for the database.
const HEALTH_DEADLINE: Duration = Duration::from_secs(1);

/// 200 with the version once the database answers a query. 503 when it doesn't within
/// `HEALTH_DEADLINE` (another call holds the connection that long, or the disk hangs), or the
/// query fails, so an uptime check sees a stuck server as down.
async fn health(State(db): State<Db>) -> Result<Json<Health>, ApiError> {
    let answered = tokio::time::timeout(
        HEALTH_DEADLINE,
        db.call(|conn| conn.query_row("SELECT 1", [], |_| Ok(()))),
    )
    .await;
    match answered {
        Ok(Ok(())) => Ok(Json(Health {
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })),
        Ok(Err(err)) => {
            tracing::error!(error = %err, "the health check's query failed");
            Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the database failed a query",
            ))
        }
        Err(_) => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the database didn't answer within 1 s",
        )),
    }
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
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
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

/// Where OpenRouter's answer goes: 503 when the key isn't set, 504 on a timeout, and 502 for
/// everything else that went wrong upstream. The message is safe to show: it names the variable
/// to fix, never a key.
impl From<OpenRouterError> for ApiError {
    fn from(err: OpenRouterError) -> Self {
        let status = match err {
            OpenRouterError::NotConfigured { .. } => StatusCode::SERVICE_UNAVAILABLE,
            OpenRouterError::Timeout => StatusCode::GATEWAY_TIMEOUT,
            OpenRouterError::Rejected { .. }
            | OpenRouterError::Unavailable(_)
            | OpenRouterError::BadResponse(_) => StatusCode::BAD_GATEWAY,
        };
        Self::new(status, err.to_string())
    }
}

/// Rejects requests whose Host is neither a loopback name nor the public URL's (`main` also
/// refuses non-loopback binds, so the public URL is reached through a proxy that passes its Host
/// on). Without it, any web page could drive the API by pointing its own hostname at 127.0.0.1
/// (DNS rebinding): the browser would treat the daemon as that page's own origin and send the
/// login cookie along.
async fn require_known_host(
    State(public): State<Option<Arc<PublicUrl>>>,
    req: Request,
    next: Next,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok());
    let known = host.is_some_and(|host| {
        is_loopback_host(host)
            || public
                .as_ref()
                .is_some_and(|url| host.eq_ignore_ascii_case(&url.host))
    });
    if known {
        return next.run(req).await;
    }
    let message = match public {
        Some(url) => format!("address the server as {}", url.origin),
        None => "address the daemon as localhost, 127.0.0.1 or [::1]".to_owned(),
    };
    ApiError::new(StatusCode::FORBIDDEN, message).into_response()
}

/// True for `localhost`, `127.0.0.1` and `[::1]`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1" || name == "[::1]"
}

/// Refuses a state-changing request (anything but GET and HEAD) that a page on another site
/// sent: its `Origin` must be http(s) on a loopback name, any port (so the Vite dev server
/// works), or the public URL's. Requests without `Origin`, such as `curl`'s, pass; the browser
/// always sends it on cross-site POSTs. `SameSite=Strict` already keeps the login cookie off
/// those requests; this is the second layer. With no CORS headers anywhere, a preflight
/// (OPTIONS) from another origin is refused here too.
async fn require_known_origin(
    State(public): State<Option<Arc<PublicUrl>>>,
    req: Request,
    next: Next,
) -> Response {
    let known = |origin: &str| {
        is_loopback_origin(origin)
            || public
                .as_ref()
                .is_some_and(|url| origin.eq_ignore_ascii_case(&url.origin))
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD)
        && let Some(origin) = req.headers().get(header::ORIGIN)
        && !origin.to_str().is_ok_and(known)
    {
        return ApiError::new(StatusCode::FORBIDDEN, "cross-origin request refused")
            .into_response();
    }
    next.run(req).await
}

/// True for `http://` or `https://` followed by a loopback host and optional port, and nothing
/// else (so not `null`, and not a name with a path or credentials).
fn is_loopback_origin(origin: &str) -> bool {
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .is_some_and(is_loopback_host)
}

fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// The only `/api` requests that work without a login. Anything not listed here, including
/// paths that match no route, needs one. A machine's own routes (`/api/machine/...`) check its
/// token instead (`machines`), and joining checks the join code, as a download of
/// `director-machine` does when it comes without a login. An invite's preview shows its link's holder what it offers before
/// they sign in or up.
fn is_public(method: &Method, path: &str) -> bool {
    match path {
        "/api/health" | "/api/auth" => matches!(*method, Method::GET | Method::HEAD),
        "/api/auth/signup"
        | "/api/auth/signin"
        | "/api/auth/signin/passkey"
        | "/api/auth/signin/approval"
        | "/api/auth/signin/approval/wait"
        | "/api/auth/approve/look"
        | "/api/auth/approve"
        | "/api/auth/signout"
        | "/api/auth/reset" => *method == Method::POST,
        "/api/machines/join" | "/api/invites/lookup" => *method == Method::POST,
        "/api/machine/link" | "/api/machine/passkeys" => *method == Method::GET,
        _ => is_download(method, path) || is_one_below(method, path, "/api/machine/download/"),
    }
}

/// `GET` or `HEAD /api/machines/download/{target}`: the `director-machine` builds
/// (`machines::DownloadTarget`) for a login or a join code.
fn is_download(method: &Method, path: &str) -> bool {
    is_one_below(method, path, "/api/machines/download/")
}

/// `GET` or `HEAD` on `prefix` followed by one segment.
fn is_one_below(method: &Method, path: &str, prefix: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
        && path
            .strip_prefix(prefix)
            .is_some_and(|target| !target.is_empty() && !target.contains('/'))
}

/// The public requests `PublicLimit` counts: those that cost a password hash (sign-up, sign-in, a
/// reset) or test a secret (a reset's or an invite's token, a machine's join code, a sign-in's
/// passkey attempt, which asking for approval also tests), and downloads of `director-machine`,
/// which can test a join code and each send megabytes, so the limit also caps what one address
/// pulls. A machine's own routes, its link and its update's download among them, carry its token,
/// which is checked by a SHA-256 alone. Waiting for an approval isn't counted: it would use up the
/// limit while it waits, and its request id, 256 random bits, leaves nothing to guess.
fn is_limited(method: &Method, path: &str) -> bool {
    let posted = *method == Method::POST
        && matches!(
            path,
            "/api/auth/signup"
                | "/api/auth/signin"
                | "/api/auth/signin/passkey"
                | "/api/auth/signin/approval"
                | "/api/auth/approve/look"
                | "/api/auth/approve"
                | "/api/auth/reset"
                | "/api/invites/lookup"
                | "/api/machines/join"
        );
    posted || is_download(method, path)
}

/// 429, with `Retry-After`, for an `is_limited` request past its client address's limit, before
/// anything reads its body. The address is the one the proxy saw when the server has a public URL
/// (`Address::forwarded`), else this computer: without a proxy, `X-Forwarded-For` is the client's
/// to write.
async fn limit_public(
    State((public, limit)): State<(Option<Arc<PublicUrl>>, Arc<PublicLimit>)>,
    req: Request,
    next: Next,
) -> Response {
    if !is_limited(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let address = match public {
        Some(_) => Address::forwarded(req.headers()),
        None => Address::ThisComputer,
    };
    let Err(wait) = limit.take(address, tokio::time::Instant::now()) else {
        return next.run(req).await;
    };
    let secs = u64::try_from(wait.as_millis().div_ceil(1000))
        .unwrap_or(u64::MAX)
        .max(1);
    let message = format!("too many requests from your address; try again in {secs} seconds");
    let mut res = ApiError::new(StatusCode::TOO_MANY_REQUESTS, message).into_response();
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    res
}

/// The query parameter that picks the team a request works in.
#[derive(Deserialize)]
struct TeamQuery {
    team: Option<i64>,
}

/// Finds who an `/api` request is from and puts it in the request's extensions: `Caller` for
/// every `/api` request, and `UserId` and its `Team` when there is a valid login. The team is the
/// one `?team=<id>` names, which must be one the account may use (else 404), or the account's
/// personal team. Without a login, only the `is_public` requests go on; the rest get 401. Static
/// UI paths are public.
async fn authenticate(State(auth): State<Arc<Auth>>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if !is_api_path(path) {
        return next.run(req).await;
    }
    let public = is_public(req.method(), path);
    let asked = match Query::<TeamQuery>::try_from_uri(req.uri()) {
        Ok(Query(query)) => query.team,
        Err(_) => {
            return ApiError::bad_request("team must be a team's id").into_response();
        }
    };
    let identified = match auth.identify(req.headers(), asked).await {
        Ok(identified) => identified,
        Err(err) => return err.into_response(),
    };
    let login = identified.as_ref().map(|found| found.login);
    match login {
        Some(login) => {
            req.extensions_mut().insert(UserId(login.user_id));
            match (identified.as_ref().and_then(|found| found.team), asked) {
                (Some(team), _) => {
                    req.extensions_mut().insert(team);
                }
                (None, Some(_)) => {
                    return ApiError::new(StatusCode::NOT_FOUND, "no such team").into_response();
                }
                // A route that needs it and finds none answers 500 (`teams::Team`).
                (None, None) => {}
            }
        }
        None if !public => {
            return ApiError::new(StatusCode::UNAUTHORIZED, "sign in first").into_response();
        }
        None => {}
    }
    req.extensions_mut().insert(Caller(login));

    let mut res = next.run(req).await;
    // Don't overwrite a cookie the handler set, such as the one that signs out.
    if let Some(cookie) = identified.and_then(|found| found.reissue_cookie)
        && !res.headers().contains_key(header::SET_COOKIE)
        && let Ok(value) = HeaderValue::from_str(&cookie)
    {
        res.headers_mut().insert(header::SET_COOKIE, value);
    }
    res
}

/// Headers every response gets: no content-type sniffing, no Referer, and how it may be cached.
/// API responses never are, since they hold per-user data, unless their handler says how (a chat's
/// file, whose bytes never change under its URL, is kept privately). A file under `/assets` is named by its
/// content, so a copy is good for a year. Everything else (`index.html`, the icons) is checked
/// with the server on each use (a 304 while unchanged), so a deploy shows at the next load.
/// Non-API responses also get the page policy (when a web UI is served), which only matters for
/// `index.html`.
async fn security_headers(
    State(csp): State<Option<HeaderValue>>,
    req: Request,
    next: Next,
) -> Response {
    let api = is_api_path(req.uri().path());
    let asset = req.uri().path().starts_with("/assets/");
    let mut res = next.run(req).await;
    let found = res.status().is_success() || res.status() == StatusCode::NOT_MODIFIED;
    let cache = match (api, asset && found) {
        (true, _) => "no-store",
        (false, true) => "public, max-age=31536000, immutable",
        (false, false) => "no-cache",
    };
    let headers = res.headers_mut();
    if !api || !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if !api && let Some(csp) = csp {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    res
}

/// The Content-Security-Policy for the served UI. React Router's SPA build puts inline
/// `<script>`s in `index.html`, so each is allowed by its hash, computed here from the file
/// being served; everything else must come from the daemon's own origin.
fn content_security_policy(web_dir: &Path) -> io::Result<String> {
    let html = std::fs::read_to_string(web_dir.join("index.html"))?;
    let hashes: String = inline_script_hashes(&html)
        .iter()
        .map(|hash| format!(" 'sha256-{hash}'"))
        .collect();
    Ok(format!(
        "default-src 'self'; script-src 'self'{hashes}; style-src 'self'; img-src 'self' data:; \
         connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
         frame-ancestors 'none'"
    ))
}

/// Standard base64 of the SHA-256 of each inline `<script>` body (those without a `src`), as a
/// CSP hash source wants it. The scan is for build output we serve, not for arbitrary HTML.
fn inline_script_hashes(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut hashes = Vec::new();
    let mut at = 0;
    while let Some(found) = lower[at..].find("<script") {
        let tag = at + found;
        let after_name = tag + "<script".len();
        // `<scripts` or `<script-x` is some other element.
        if !lower[after_name..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>') {
            at = after_name;
            continue;
        }
        let Some(tag_end) = lower[after_name..].find('>').map(|i| after_name + i) else {
            break;
        };
        let body_start = tag_end + 1;
        let Some(body_end) = lower[body_start..].find("</script").map(|i| body_start + i) else {
            break;
        };
        if !lower[after_name..tag_end].contains("src=") {
            let digest = Sha256::digest(&html.as_bytes()[body_start..body_end]);
            hashes.push(STANDARD.encode(digest));
        }
        at = body_end;
    }
    hashes
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::auth::SignUpRule;
    use crate::keys::Keys;
    use crate::pricing::PriceBook;

    const HOST: &str = "127.0.0.1:7777";

    async fn send(
        app: &Router,
        method: Method,
        uri: &str,
        host: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let (status, _, body) = send_with(app, method, uri, host, &[], body).await;
        (status, body)
    }

    /// `send` with extra request headers, and the response headers back.
    async fn send_with(
        app: &Router,
        method: Method,
        uri: &str,
        host: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let body = match body {
            Some(json) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn get_me(app: &Router, cookie: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        send_with(
            app,
            Method::GET,
            "/api/me",
            HOST,
            &[("cookie", cookie)],
            None,
        )
        .await
    }

    fn test_state() -> AppState {
        test_state_with_env(&[])
    }

    /// `test_state` with these key slots set in the environment.
    fn test_state_with_env(environment: &[(&str, &str)]) -> AppState {
        state_with(environment, None, SignUpRule::Closed)
    }

    /// A server reached at `PUBLIC_URL` through a proxy, as well as on loopback.
    fn hosted_state() -> AppState {
        state_with(
            &[],
            Some(PublicUrl::parse(PUBLIC_URL).unwrap()),
            SignUpRule::Closed,
        )
    }

    const PUBLIC_URL: &str = "https://director.example.com";
    const PUBLIC_HOST: &str = "director.example.com";

    fn state_with(
        environment: &[(&str, &str)],
        public_url: Option<PublicUrl>,
        sign_up: SignUpRule,
    ) -> AppState {
        state_offering(environment, public_url, sign_up, None)
    }

    /// `state_with`, offering the `director-machine` builds in `downloads`, as `main` does
    /// with a release's `downloads/` folder.
    fn state_offering(
        environment: &[(&str, &str)],
        public_url: Option<PublicUrl>,
        sign_up: SignUpRule,
        downloads: Option<&Path>,
    ) -> AppState {
        let db = Db::open_in_memory().unwrap();
        // No keys and an address nothing listens on: these tests never reach the model or
        // OpenRouter. The key store shares the app's database, so saved keys persist like real
        // ones.
        let keys = Arc::new(Keys::for_test(db.clone(), environment));
        let openrouter = Arc::new(
            OpenRouter::new(
                "http://127.0.0.1:9/api/v1".parse().unwrap(),
                Arc::clone(&keys),
            )
            .unwrap(),
        );
        // As `main` builds them for a server with or without a public URL.
        let this_computer = public_url.is_none().then(|| std::env::temp_dir().into());
        let mut machines = Machines::new(db.clone(), this_computer);
        if let Some(dir) = downloads {
            machines = machines.with_downloads(dir);
        }
        let machines = Arc::new(machines);
        let inference = Arc::new(Inference::new(
            Arc::clone(&keys),
            PriceBook::new(Arc::clone(&openrouter)),
            "test/model".to_owned(),
            Arc::clone(&machines),
            |_| Some("http://127.0.0.1:9".parse().unwrap()),
        ));
        let accounts = auth::Config {
            secure_cookies: public_url.is_some(),
            sign_up,
            storage: crate::storage::Limits::DEFAULT,
        };
        AppState {
            chat: Arc::new(Chat::new(
                db.clone(),
                Arc::clone(&inference),
                Arc::clone(&machines),
                Arc::new(crate::files::FileStore::scratch()),
                crate::chat::DEFAULT_MAX_TURNS,
                crate::storage::Limits::DEFAULT,
            )),
            auth: Arc::new(Auth::new(
                db.clone(),
                Arc::clone(&keys),
                accounts,
                crate::passkeys::Passkeys::new(public_url.as_ref().map(PublicUrl::origin)),
            )),
            orgs: Arc::new(Orgs::new(db.clone(), keys)),
            notifier: Arc::new(crate::notifications::Notifier::for_test(db.clone())),
            db,
            openrouter,
            inference,
            machines,
            public_url: public_url.map(Arc::new),
            requests: Arc::default(),
        }
    }

    /// The API with no web UI and nobody signed in.
    fn api_only() -> Router {
        router(test_state(), None).unwrap()
    }

    const EMAIL: &str = "ada@example.com";
    const PASSWORD: &str = "correct horse battery staple";

    /// The `director_login=<token>` pair from a response's `Set-Cookie`.
    fn cookie_pair(headers: &axum::http::HeaderMap) -> String {
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        set.split(';').next().unwrap().to_owned()
    }

    async fn sign_up_as(app: &Router, email: &str) -> String {
        let (status, headers, body) = send_with(
            app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": "Ada", "email": email, "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        cookie_pair(&headers)
    }

    async fn sign_in_as(app: &Router, email: &str, password: &str) -> (StatusCode, String) {
        let (status, headers, _) = send_with(
            app,
            Method::POST,
            "/api/auth/signin",
            HOST,
            &[],
            Some(json!({ "email": email, "password": password })),
        )
        .await;
        let cookie = headers
            .get(header::SET_COOKIE)
            .map(|_| cookie_pair(&headers))
            .unwrap_or_default();
        (status, cookie)
    }

    /// The API with an owner already signed up; every request carries their login cookie.
    async fn signed_in() -> Router {
        signed_in_over(api_only()).await
    }

    /// `app` with an owner signed up; every request carries their login cookie.
    async fn signed_in_over(app: Router) -> Router {
        let cookie = sign_up_as(&app, EMAIL).await;
        app.layer(middleware::from_fn(move |mut req: Request, next: Next| {
            let cookie = cookie.clone();
            async move {
                req.headers_mut()
                    .insert(header::COOKIE, HeaderValue::from_str(&cookie).unwrap());
                next.run(req).await
            }
        }))
    }

    #[tokio::test]
    async fn the_first_account_adopts_the_conversation_from_before_accounts() {
        let state = test_state();
        state
            .db
            .call(|conn| {
                conn.execute(
                    "INSERT INTO chat_sessions (user_id, title, model)
                     VALUES (NULL, 'Earlier conversation', 'test/model')",
                    [],
                )?;
                // A key no team has claimed (migration 20 found no account). These bytes don't
                // open, so once it is the first account's it shows as unreadable.
                conn.execute(
                    "INSERT INTO provider_keys (name, sealed) VALUES ('OPENAI_API_KEY', x'00')",
                    [],
                )
            })
            .await
            .unwrap();
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;

        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/providers",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let openai = json_of(&body)
            .as_array()
            .unwrap()
            .iter()
            .find(|provider| provider["id"] == "openai")
            .unwrap()["keys"][0]
            .clone();
        assert_eq!(
            openai["source"], "unreadable",
            "the key store read it again"
        );

        let (status, _, body) = send_with(
            &app,
            Method::GET,
            "/api/sessions",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sessions: Vec<Value> = serde_json::from_str(&body).unwrap();
        let titles: Vec<&str> = sessions
            .iter()
            .map(|s| s["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Earlier conversation"]);
    }

    #[tokio::test]
    async fn projects_routes_are_gone() {
        let app = signed_in().await;
        for method in [Method::GET, Method::POST] {
            let body = (method == Method::POST).then(|| json!({ "name": "Alpha" }));
            let (status, body) = send(&app, method.clone(), "/api/projects", HOST, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method}");
            assert_eq!(json_of(&body), json!({ "error": "no such API route" }));
        }
    }

    #[tokio::test]
    async fn blank_name_is_a_400_with_a_json_error() {
        let (status, body) = send(
            &signed_in().await,
            Method::POST,
            "/api/orgs",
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
        let app = router(test_state(), Some(web.path())).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;

        let (status, _, body) = send_with(
            &app,
            Method::GET,
            "/api/nope",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(serde_json::from_str::<Value>(&body).unwrap()["error"].is_string());

        let (status, body) = send(&app, Method::GET, "/chat", HOST, None).await;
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
    async fn a_request_logs_its_route_pattern_and_status_never_its_path() {
        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"), "<!doctype html>ui").unwrap();
        let state = test_state();
        let requests = Arc::clone(&state.requests);
        let app = signed_in_over(router(state, Some(web.path())).unwrap()).await;
        // The sign-up's 201.
        assert_eq!(requests.take(), [0, 1, 0, 0, 0]);
        let ((), logs) = crate::load::capture::logs(async {
            let (status, _) = send(&app, Method::GET, "/api/sessions/7?x=secret", HOST, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            send(&app, Method::GET, "/api/nope/8", HOST, None).await;
            send(&app, Method::GET, "/chat/9", HOST, None).await;
        })
        .await;
        let lines: Vec<&str> = logs.lines().filter(|l| l.contains(" request ")).collect();
        assert_eq!(lines.len(), 3, "{logs}");
        assert!(lines[0].contains("method=GET"), "{logs}");
        assert!(lines[0].contains("/api/sessions/{id}"), "{logs}");
        assert!(lines[0].contains("status=404"), "{logs}");
        assert!(lines[1].contains("/api (no such route)"), "{logs}");
        assert!(
            lines[2].contains("route=web") || lines[2].contains("route=\"web\""),
            "{logs}"
        );
        for leaked in ["sessions/7", "secret", "nope", "chat/9"] {
            assert!(!logs.contains(leaked), "{leaked}: {logs}");
        }
        // Counted for the load line: the UI's page, and the two 404s.
        assert_eq!(requests.take(), [0, 1, 0, 2, 0]);
    }

    #[tokio::test]
    async fn health_answers_while_the_database_does_and_is_a_503_while_it_doesnt() {
        let (app, db) = app_with_db();
        let health = || async {
            // Bounded, so a check that waits for the database for good fails instead of hanging.
            tokio::time::timeout(
                HEALTH_DEADLINE * 3,
                send(&app, Method::GET, "/api/health", HOST, None),
            )
            .await
            .expect("health answers within its deadline")
        };
        let (status, body) = health().await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["version"], env!("CARGO_PKG_VERSION"));

        // Another call holds the connection past the deadline.
        let (held, holding) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let holder = tokio::spawn({
            let db = db.clone();
            async move {
                db.call(move |_| {
                    held.send(()).unwrap();
                    released.recv().unwrap();
                    Ok(())
                })
                .await
                .unwrap();
            }
        });
        holding.await.unwrap();
        let (status, body) = health().await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(
            json_of(&body),
            json!({ "error": "the database didn't answer within 1 s" })
        );

        release.send(()).unwrap();
        holder.await.unwrap();
        let (status, body) = health().await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[tokio::test]
    async fn an_unset_openrouter_key_is_a_503_naming_the_variable() {
        let (status, body) = send(
            &signed_in().await,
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
                .contains("No OpenRouter Management key")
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

    fn json_of(body: &str) -> Value {
        serde_json::from_str(body).unwrap_or_else(|err| panic!("{err}: {body}"))
    }

    /// An API plus a handle on its database, for tests that must reach into it.
    fn app_with_db() -> (Router, Db) {
        let state = test_state();
        let db = state.db.clone();
        (router(state, None).unwrap(), db)
    }

    #[tokio::test]
    async fn signup_creates_the_owner_once() {
        let app = api_only();
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": true, "sign_up_open": true, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );

        let (status, headers, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": " Ada ", "email": "  Ada@Example.COM ", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let user = json_of(&body);
        assert_eq!(
            (user["name"].as_str(), user["email"].as_str()),
            (Some("Ada"), Some(EMAIL))
        );
        assert!(user.get("password_hash").is_none() && user.get("password").is_none());
        let cookie = cookie_pair(&headers);

        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let state = json_of(&body);
        assert_eq!(state["needs_setup"], false);
        assert_eq!(state["user"]["email"], EMAIL);
        // Without the cookie, the same call knows nobody.
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": false, "sign_up_open": false, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );

        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": "Eve", "email": "eve@example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let (status, _) = sign_in_as(&app, "eve@example.com", PASSWORD).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    /// Where sign-up is open, anyone makes an account without an invite. The first is still the
    /// operator; each one after it has its personal org alone and isn't. An email is still one
    /// account's.
    #[tokio::test]
    async fn open_sign_up_makes_accounts_that_are_not_the_operator() {
        let app = router(state_with(&[], None, SignUpRule::Open), None).unwrap();
        let ann = sign_up_as(&app, EMAIL).await;
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(
            json_of(&body),
            json!({ "needs_setup": false, "sign_up_open": true, "user": null, "server_owner": false,
                    "passkeys": "localhost", "storage": null, "limited": false,
                    "email_sign_in": null })
        );
        let bob = sign_up_as(&app, "bob@example.com").await;
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": "Bob", "email": " Bob@Example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(
            json_of(&body)["error"]
                .as_str()
                .unwrap()
                .ends_with("sign in instead"),
            "{body}"
        );

        // This computer is the operator's: Ann's, not Bob's.
        let (status, _) = as_account(&app, &ann, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = as_account(&app, &bob, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], crate::teams::NOT_THE_OPERATOR);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let orgs = orgs.as_array().unwrap();
        assert_eq!(orgs.len(), 1, "{orgs:?}");
        assert_eq!(orgs[0]["personal"], true);
        assert_eq!(orgs[0]["members"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_simultaneous_signups_make_one_owner() {
        let app = api_only();
        let signup = |email: &'static str| {
            send_with(
                &app,
                Method::POST,
                "/api/auth/signup",
                HOST,
                &[],
                Some(json!({ "name": "N", "email": email, "password": PASSWORD })),
            )
        };
        let (a, b) = tokio::join!(signup("a@example.com"), signup("b@example.com"));
        let mut statuses = [a.0, b.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    }

    #[tokio::test]
    async fn signup_rejects_invalid_fields() {
        let app = api_only();
        let good = json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD });
        for (field, value) in [
            ("name", "  "),
            ("email", "not-an-email"),
            ("email", "a b@c"),
            ("password", "too short"),
        ] {
            let mut input = good.clone();
            input[field] = json!(value);
            let (status, _, body) = send_with(
                &app,
                Method::POST,
                "/api/auth/signup",
                HOST,
                &[],
                Some(input),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{field}={value}: {body}");
            assert!(json_of(&body)["error"].is_string());
        }
        // None of that created an account.
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(json_of(&body)["needs_setup"], true);
    }

    #[tokio::test]
    async fn the_login_cookie_has_the_agreed_attributes_and_only_its_hash_is_stored() {
        let (app, db) = app_with_db();
        let (_, headers, _) = send_with(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[("user-agent", &"u".repeat(400))],
            Some(json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD })),
        )
        .await;
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        let token = set
            .strip_prefix("director_login=")
            .and_then(|rest| {
                rest.strip_suffix("; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000")
            })
            .unwrap_or_else(|| panic!("unexpected cookie: {set}"));
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));

        let (hash, user_agent): (String, String) = db
            .call(|conn| {
                conn.query_row("SELECT token_hash, user_agent FROM logins", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
            })
            .await
            .unwrap();
        assert_ne!(hash, token);
        assert_eq!(hash, crate::auth::hash_token(token));
        assert_eq!(user_agent.len(), 300);
    }

    #[tokio::test]
    async fn a_wrong_password_and_an_unknown_email_are_the_same_401() {
        let app = api_only();
        sign_up_as(&app, EMAIL).await;
        let attempt = |email: &'static str, password: &'static str| {
            let app = app.clone();
            async move {
                send_with(
                    &app,
                    Method::POST,
                    "/api/auth/signin",
                    HOST,
                    &[],
                    Some(json!({ "email": email, "password": password })),
                )
                .await
            }
        };
        let (wrong_status, wrong_headers, wrong_body) = attempt(EMAIL, "not the password!!").await;
        let (unknown_status, unknown_headers, unknown_body) =
            attempt("nobody@example.com", PASSWORD).await;
        assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            json_of(&wrong_body),
            json!({ "error": "wrong email or password" })
        );
        assert_eq!((wrong_status, wrong_body), (unknown_status, unknown_body));
        assert!(!wrong_headers.contains_key(header::SET_COOKIE));
        assert!(!unknown_headers.contains_key(header::SET_COOKIE));

        let (status, cookie) = sign_in_as(&app, " ADA@example.com ", PASSWORD).await;
        assert_eq!(status, StatusCode::OK);
        assert!(cookie.starts_with("director_login="));
    }

    #[tokio::test]
    async fn the_sixth_attempt_in_a_window_is_throttled_even_with_the_right_password() {
        let app = api_only();
        sign_up_as(&app, EMAIL).await;
        for _ in 0..5 {
            let (status, _) = sign_in_as(&app, EMAIL, "wrong password here").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, cookie) = sign_in_as(&app, EMAIL, PASSWORD).await;
        assert_eq!(
            (status, cookie.as_str()),
            (StatusCode::TOO_MANY_REQUESTS, "")
        );
        // The block is per email.
        let (status, _) = sign_in_as(&app, "other@example.com", "wrong password here").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn protected_routes_need_a_login_and_public_ones_do_not() {
        let app = api_only();
        let sign_in_first = json!({ "error": "sign in first" });
        for (method, uri) in [
            (Method::GET, "/api/sessions"),
            (Method::POST, "/api/sessions"),
            (Method::GET, "/api/sessions/events"),
            (Method::GET, "/api/agents"),
            (Method::GET, "/api/ledger"),
            (Method::GET, "/api/me"),
            (Method::GET, "/api/me/logins"),
            (Method::GET, "/api/openrouter/balance"),
            (Method::GET, "/api/chat"),
            (Method::GET, "/api/models/visibility"),
            (Method::PUT, "/api/models/visibility"),
            (Method::GET, "/api/models/pins"),
            (Method::PUT, "/api/models/pins"),
            (Method::GET, "/api/models/tiers"),
            (Method::PUT, "/api/models/tiers"),
            (Method::GET, "/api/teams/1/wiki"),
            (Method::GET, "/api/teams/1/wiki/page?path=index"),
            (Method::PUT, "/api/teams/1/wiki/page?path=index"),
            (
                Method::DELETE,
                "/api/teams/1/wiki/page?path=index&revision=1",
            ),
            (Method::GET, "/api/teams/1/wiki/revisions?path=index"),
            (Method::GET, "/api/folders"),
            (Method::GET, "/api/no-such-route"),
            (Method::GET, "/api/health/"),
            (Method::DELETE, "/api/health"),
        ] {
            let (status, _, body) = send_with(&app, method.clone(), uri, HOST, &[], None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(json_of(&body), sign_in_first, "{method} {uri}");
        }
        // A cookie that is well-formed but names no login is no login.
        let forged = format!("director_login={}", "ab".repeat(32));
        let (status, _, _) = send_with(
            &app,
            Method::GET,
            "/api/me",
            HOST,
            &[("cookie", &forged)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _, _) = send_with(&app, Method::GET, "/api/health", HOST, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) =
            send_with(&app, Method::POST, "/api/auth/signout", HOST, &[], None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn cross_origin_writes_are_refused_but_local_and_originless_ones_pass() {
        let app = api_only();
        let signin = |origin: Option<&'static str>| {
            let app = app.clone();
            async move {
                let headers: Vec<(&str, &str)> =
                    origin.map(|o| ("origin", o)).into_iter().collect();
                send_with(
                    &app,
                    Method::POST,
                    "/api/auth/signin",
                    HOST,
                    &headers,
                    Some(json!({ "email": EMAIL, "password": PASSWORD })),
                )
                .await
                .0
            }
        };
        for origin in [
            "http://evil.example",
            "https://localhost.evil.example",
            "http://127.0.0.1.evil.example:7777",
            "http://localhost@evil.example",
            "null",
            "tauri://localhost",
            "http://tauri.localhost",
        ] {
            assert_eq!(
                signin(Some(origin)).await,
                StatusCode::FORBIDDEN,
                "{origin}"
            );
        }
        // Not 403: these reach the handler, which has no such account.
        for origin in [
            None,
            Some("http://localhost:7778"),
            Some("http://127.0.0.1:7777"),
            Some("http://[::1]:7777"),
            Some("https://localhost"),
        ] {
            assert_eq!(signin(origin).await, StatusCode::UNAUTHORIZED, "{origin:?}");
        }
        // Reads are not subject to the check, and no CORS headers are ever sent.
        let (status, headers, _) = send_with(
            &app,
            Method::GET,
            "/api/health",
            HOST,
            &[("origin", "http://evil.example")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        let (status, headers, _) = send_with(
            &app,
            Method::OPTIONS,
            "/api/sessions",
            HOST,
            &[
                ("origin", "http://tauri.localhost"),
                ("access-control-request-method", "POST"),
            ],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }

    /// A POST of an unreadable body (each handler answers it 400, without a hash) from the client
    /// address `forwarded` says, and the reply's status and `Retry-After`.
    async fn post_unreadable(
        app: &Router,
        host: &str,
        forwarded: &str,
        uri: &str,
    ) -> (StatusCode, Option<HeaderValue>) {
        let req = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, host)
            .header("x-forwarded-for", forwarded)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{"))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        (
            res.status(),
            res.headers().get(header::RETRY_AFTER).cloned(),
        )
    }

    /// Sign-up, sign-in, an invite's lookup and a machine's join share one limit per client
    /// address, checked before the body is read. Behind the proxy the address is the rightmost
    /// `X-Forwarded-For` entry; without a public URL, every request is this computer's whatever
    /// the header says.
    #[tokio::test]
    async fn public_routes_are_limited_per_client_address_before_the_body_is_read() {
        let app = router(hosted_state(), None).unwrap();
        let limited = [
            "/api/auth/signup",
            "/api/auth/signin",
            "/api/auth/signin/passkey",
            "/api/auth/reset",
            "/api/invites/lookup",
            "/api/machines/join",
        ];
        let per_minute = crate::public_limit::PER_MINUTE as usize;
        for uri in limited.iter().cycle().take(per_minute) {
            let (status, _) = post_unreadable(&app, PUBLIC_HOST, "203.0.113.7", uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        }
        // The next from that address, on any of them, is refused before its body is read, and
        // what the client wrote to the left of the proxy's entry doesn't change who it is.
        for uri in limited {
            let forwarded = "198.51.100.1, 203.0.113.7";
            let (status, retry) = post_unreadable(&app, PUBLIC_HOST, forwarded, uri).await;
            assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{uri}");
            assert_eq!(retry, Some(HeaderValue::from(6u64)), "{uri}");
        }
        // Another address isn't held up, nor is a route the limit doesn't count.
        let (status, _) =
            post_unreadable(&app, PUBLIC_HOST, "203.0.113.8", "/api/auth/signin").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let headers = [("x-forwarded-for", "203.0.113.7")];
        let (status, _, _) =
            send_with(&app, Method::GET, "/api/auth", PUBLIC_HOST, &headers, None).await;
        assert_eq!(status, StatusCode::OK);

        // Without a public URL the header is the client's to write, so it counts for nothing.
        let app = api_only();
        for n in 0..per_minute {
            let forwarded = format!("203.0.113.{n}");
            let (status, _) = post_unreadable(&app, HOST, &forwarded, "/api/auth/signin").await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let (status, _) = post_unreadable(&app, HOST, "192.0.2.1", "/api/auth/signin").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    /// An answer given before its request's body was read to the end says `Connection: close`:
    /// `authenticate`'s 401, a route that takes no body, a body refused partway (413), the
    /// limit's 429. One whose body was read, even to refuse it, or that had none, doesn't.
    #[tokio::test]
    async fn an_answer_before_the_body_is_read_says_the_connection_closes() {
        let app = api_only();
        let connection = |headers: &axum::http::HeaderMap| headers.get(header::CONNECTION).cloned();
        let close = Some(HeaderValue::from_static("close"));

        let (status, headers, _) = send_with(
            &app,
            Method::POST,
            "/api/sessions",
            HOST,
            &[],
            Some(json!({})),
        )
        .await;
        assert_eq!(
            (status, connection(&headers)),
            (StatusCode::UNAUTHORIZED, close.clone())
        );
        let signout = "/api/auth/signout";
        let (status, headers, _) =
            send_with(&app, Method::POST, signout, HOST, &[], Some(json!({}))).await;
        assert_eq!(
            (status, connection(&headers)),
            (StatusCode::NO_CONTENT, close.clone())
        );

        // Past axum's 2 MB for a JSON body: read partway. It counts toward sign-in's limit.
        let big = Some(json!({ "email": "x".repeat(3 << 20), "password": "x" }));
        let (status, headers, _) =
            send_with(&app, Method::POST, "/api/auth/signin", HOST, &[], big).await;
        assert_eq!(
            (status, connection(&headers)),
            (StatusCode::PAYLOAD_TOO_LARGE, close.clone())
        );

        let unreadable = || {
            Request::builder()
                .method(Method::POST)
                .uri("/api/auth/signin")
                .header(header::HOST, HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{"))
                .unwrap()
        };
        for _ in 1..crate::public_limit::PER_MINUTE {
            let res = app.clone().oneshot(unreadable()).await.unwrap();
            assert_eq!(
                (res.status(), connection(res.headers())),
                (StatusCode::BAD_REQUEST, None)
            );
        }
        let res = app.clone().oneshot(unreadable()).await.unwrap();
        assert_eq!(
            (res.status(), connection(res.headers())),
            (StatusCode::TOO_MANY_REQUESTS, close)
        );

        let (status, headers, _) =
            send_with(&app, Method::GET, "/api/health", HOST, &[], None).await;
        assert_eq!((status, connection(&headers)), (StatusCode::OK, None));
    }

    /// Downloads of `director-machine` count toward the same limit, per client address: each
    /// sends megabytes, and without a login it tests a join code. It counts them before the login
    /// check, so a refused one counts too.
    #[tokio::test]
    async fn machine_downloads_count_toward_the_public_limit() {
        let app = router(hosted_state(), None).unwrap();
        let from = [("x-forwarded-for", "203.0.113.7")];
        let uri = "/api/machines/download/linux-x86_64";
        for _ in 0..crate::public_limit::PER_MINUTE {
            let (status, _, _) = send_with(&app, Method::GET, uri, PUBLIC_HOST, &from, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _, _) = send_with(&app, Method::HEAD, uri, PUBLIC_HOST, &from, None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let (status, _) =
            post_unreadable(&app, PUBLIC_HOST, "203.0.113.7", "/api/auth/signin").await;
        assert_eq!(
            status,
            StatusCode::TOO_MANY_REQUESTS,
            "one limit with sign-ins"
        );
    }

    /// A folder holding every `director-machine` build, as a release's `downloads/` does.
    fn all_builds() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let linux = dir.path().join("director-machine-linux-x86_64");
        std::fs::write(linux, "linux build").unwrap();
        let windows = dir.path().join("director-machine-windows-x86_64.exe");
        std::fs::write(windows, "windows build").unwrap();
        let mac = dir.path().join("director-machine-macos-aarch64");
        std::fs::write(mac, "mac build").unwrap();
        dir
    }

    /// A release's `director-machine` builds are listed, and download as files to save for a
    /// login. Only what the folder holds is offered. (Sign-up and each download count toward the
    /// public limit, 10 a minute, and every request here is this computer's: stay under it.)
    #[tokio::test]
    async fn machine_builds_are_listed_and_download_for_a_login() {
        let builds = all_builds();
        let state = state_offering(&[], None, SignUpRule::Closed, Some(builds.path()));
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;
        let login = [("cookie", cookie.as_str())];

        // Listed in order; each downloads under the name the join command runs.
        let (status, _, body) =
            send_with(&app, Method::GET, "/api/machines", HOST, &login, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let offered = json!(["linux-x86_64", "windows-x86_64", "macos-aarch64"]);
        assert_eq!(json_of(&body)["downloads"], offered);
        for (target, bytes, name) in [
            ("linux-x86_64", "linux build", "director-machine"),
            ("windows-x86_64", "windows build", "director-machine.exe"),
            ("macos-aarch64", "mac build", "director-machine"),
        ] {
            let uri = format!("/api/machines/download/{target}");
            let (status, headers, body) =
                send_with(&app, Method::GET, &uri, HOST, &login, None).await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, bytes), "{target}");
            assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
            let disposition = format!("attachment; filename=\"{name}\"");
            assert_eq!(headers[header::CONTENT_DISPOSITION], disposition.as_str());
        }
        let uri = "/api/machines/download/linux-x86_64";
        let (status, headers, body) = send_with(&app, Method::HEAD, uri, HOST, &login, None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, ""), "HEAD");
        assert_eq!(headers[header::CONTENT_LENGTH], "11");

        // Nothing else, whatever the name.
        for uri in [
            "/api/machines/download/macos-arm64",
            "/api/machines/download/director-machine-linux-x86_64",
            "/api/machines/download/..%2F..%2Fdirector-machine-linux-x86_64",
        ] {
            let (status, _, body) = send_with(&app, Method::GET, uri, HOST, &login, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        }

        // A folder with only the Linux build offers it alone; without the folder, none.
        let linux_only = tempfile::tempdir().unwrap();
        let linux = linux_only.path().join("director-machine-linux-x86_64");
        std::fs::write(linux, "linux build").unwrap();
        for (downloads, offered) in [
            (Some(linux_only.path()), json!(["linux-x86_64"])),
            (None, json!([])),
        ] {
            let state = state_offering(&[], None, SignUpRule::Closed, downloads);
            let app = signed_in_over(router(state, None).unwrap()).await;
            let (_, body) = send(&app, Method::GET, "/api/machines", HOST, None).await;
            assert_eq!(json_of(&body)["downloads"], offered, "{downloads:?}");
            for target in ["windows-x86_64", "macos-aarch64"] {
                let uri = format!("/api/machines/download/{target}");
                let (status, _) = send(&app, Method::GET, &uri, HOST, None).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{downloads:?} {target}");
            }
        }
    }

    /// Without a login, a build downloads only for a join code that's neither used nor expired,
    /// which the download doesn't use up: a computer with no browser fetches the program with the
    /// code it then joins with. (Under the public limit, as above.)
    #[tokio::test]
    async fn machine_builds_download_without_a_login_for_a_live_join_code() {
        let builds = all_builds();
        let state = state_offering(&[], None, SignUpRule::Closed, Some(builds.path()));
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;
        let login = [("cookie", cookie.as_str())];

        // A missing, wrong or malformed code gets nothing, not even whether a build is offered.
        let uri = "/api/machines/download/windows-x86_64";
        let wrong = format!("Bearer {}", "ab".repeat(32));
        for (uri, headers) in [
            (uri, vec![]),
            ("/api/machines/download/macos-arm64", vec![]),
            (uri, vec![("authorization", wrong.as_str())]),
            (uri, vec![("authorization", "Bearer x")]),
        ] {
            let (status, _, _) = send_with(&app, Method::GET, uri, HOST, &headers, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri} {headers:?}");
        }

        // A live code downloads, and still joins after; the join uses it up.
        let new_code = || async {
            let uri = "/api/machines/join-codes";
            let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &login, None).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            format!("Bearer {}", json_of(&body)["code"].as_str().unwrap())
        };
        let bearer = new_code().await;
        let with_code = [("authorization", bearer.as_str())];
        let (status, _, body) = send_with(&app, Method::GET, uri, HOST, &with_code, None).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "windows build"));
        let code = bearer.strip_prefix("Bearer ").unwrap();
        let join = json!({ "code": code, "name": "Laptop", "os": "windows" });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/machines/join",
            HOST,
            &[],
            Some(join),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let (status, _, _) = send_with(&app, Method::GET, uri, HOST, &with_code, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "used up");
        // An expired one gets nothing.
        let late = new_code().await;
        db.call(|conn| {
            conn.execute(
                "UPDATE machine_join_codes SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        let with_late = [("authorization", late.as_str())];
        let (status, _, _) = send_with(&app, Method::GET, uri, HOST, &with_late, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "expired");
    }

    /// A machine fetches its update with its token alone, on its own route: a login or a join
    /// code doesn't open that route, and the public limit doesn't count it, so machines behind
    /// one address don't run into sign-ins' limit.
    #[tokio::test]
    async fn a_machine_downloads_its_update_with_its_token_alone() {
        let builds = all_builds();
        let token = "cd".repeat(32);
        let add_machine = |db: Db| {
            let token_hash = auth::hash_token(&token);
            async move {
                db.call(move |conn| {
                    let user = crate::sessions::tests::insert_user(conn, "bob@example.com");
                    conn.execute(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, 'Laptop', 'linux', ?2)",
                        rusqlite::params![user.0, token_hash],
                    )
                })
                .await
                .unwrap();
            }
        };
        let bearer = format!("Bearer {token}");
        let machine = [("authorization", bearer.as_str())];

        // On a server without a public URL: the token gets each build, and nothing else does.
        let state = state_offering(&[], None, SignUpRule::Closed, Some(builds.path()));
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        // First: with sign-up closed, only the first account may sign up.
        let cookie = sign_up_as(&app, EMAIL).await;
        add_machine(db).await;
        for (target, bytes) in [
            ("linux-x86_64", "linux build"),
            ("windows-x86_64", "windows build"),
            ("macos-aarch64", "mac build"),
        ] {
            let uri = format!("/api/machine/download/{target}");
            let (status, _, body) = send_with(&app, Method::GET, &uri, HOST, &machine, None).await;
            assert_eq!((status, body.as_str()), (StatusCode::OK, bytes), "{target}");
        }
        let uri = "/api/machine/download/linux-x86_64";
        let wrong = format!("Bearer {}", "ab".repeat(32));
        let code = {
            let login = [("cookie", cookie.as_str())];
            let codes = "/api/machines/join-codes";
            let (_, _, body) = send_with(&app, Method::POST, codes, HOST, &login, None).await;
            format!("Bearer {}", json_of(&body)["code"].as_str().unwrap())
        };
        for headers in [
            vec![],
            vec![("authorization", wrong.as_str())],
            vec![("cookie", cookie.as_str())],
            vec![("authorization", code.as_str())],
        ] {
            let (status, _, _) = send_with(&app, Method::GET, uri, HOST, &headers, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{headers:?}");
        }
        for uri in [
            "/api/machine/download/linux-aarch64",
            "/api/machine/download/..%2Fdirector-machine-linux-x86_64",
        ] {
            let (status, _, _) = send_with(&app, Method::GET, uri, HOST, &machine, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }

        // Behind the proxy, one address downloads past the public limit, and its sign-ins
        // aren't held up by it.
        let hosted = Some(PublicUrl::parse(PUBLIC_URL).unwrap());
        let state = state_offering(&[], hosted, SignUpRule::Closed, Some(builds.path()));
        add_machine(state.db.clone()).await;
        let app = router(state, None).unwrap();
        let from = [
            ("authorization", bearer.as_str()),
            ("x-forwarded-for", "203.0.113.7"),
        ];
        for _ in 0..crate::public_limit::PER_MINUTE + 2 {
            let (status, _, _) = send_with(&app, Method::GET, uri, PUBLIC_HOST, &from, None).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _) =
            post_unreadable(&app, PUBLIC_HOST, "203.0.113.7", "/api/auth/signin").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// An owner's Update reaches their machine as `Op::Update` naming the build this server offers
    /// for it, and the page hears how it went: 202 once it's in place, 409 saying what it would
    /// stop, 423 locked, 400 refused or with nothing to update to; 404 for someone else's
    /// machine, 503 while it's offline.
    #[tokio::test]
    async fn an_owner_updates_their_machine_to_the_build_offered() {
        use director_machine::lock::LockState;
        use director_machine::protocol::{
            Answer, Build, FromMachine, Op, Reply, Running, ToMachine,
        };
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let builds = all_builds();
        let linux = director_machine::update::sha256_of_file(
            &builds.path().join("director-machine-linux-x86_64"),
        )
        .unwrap();
        let state = state_offering(&[], None, SignUpRule::Closed, Some(builds.path()));
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, app.clone()).into_future());
        let cookie = sign_up_as(&app, EMAIL).await;
        let token = "cd".repeat(32);
        let token_hash = auth::hash_token(&token);
        let (id, others) = db
            .call(move |conn| {
                let id = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     SELECT id, 'Laptop', 'linux', ?1 FROM users RETURNING id",
                    [token_hash],
                    |row| row.get::<_, i64>(0),
                )?;
                let bob = crate::sessions::tests::insert_user(conn, "bob@example.com");
                let others = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Desktop', 'linux', ?2) RETURNING id",
                    rusqlite::params![bob.0, auth::hash_token(&"ef".repeat(32))],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok((id, others))
            })
            .await
            .unwrap();
        let update = |machine: i64, force: bool| {
            let app = app.clone();
            let cookie = cookie.clone();
            async move {
                let uri = format!("/api/machines/{machine}/update");
                let login = [("cookie", cookie.as_str())];
                let body = Some(json!({ "force": force }));
                let (status, _, body) =
                    send_with(&app, Method::POST, &uri, HOST, &login, body).await;
                (status, body)
            }
        };
        let open = |build: Option<Build>| {
            let token = token.clone();
            async move {
                let mut request = format!("ws://{addr}/api/machine/link")
                    .into_client_request()
                    .unwrap();
                let bearer = format!("Bearer {token}").parse().unwrap();
                request.headers_mut().insert("authorization", bearer);
                let (mut link, _) = tokio_tungstenite::connect_async(request).await.unwrap();
                let hello = FromMachine::Hello {
                    models: None,
                    shares: vec![],
                    lock: LockState::Off,
                    build,
                };
                let hello = serde_json::to_string(&hello).unwrap();
                link.send(tungstenite::Message::text(hello)).await.unwrap();
                link
            }
        };
        // Until the owner's list shows the machine's program as `wanted` (`null`: offline).
        let until_program = |wanted: Value| {
            let app = app.clone();
            let cookie = cookie.clone();
            async move {
                let login = [("cookie", cookie.as_str())];
                for _ in 0..500 {
                    let (_, _, body) =
                        send_with(&app, Method::GET, "/api/machines", HOST, &login, None).await;
                    if json_of(&body)["machines"][0]["program"] == wanted {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                panic!("never {wanted}");
            }
        };

        // Someone else's machine isn't there; one of the owner's that's offline can't be asked.
        assert_eq!(update(others, false).await.0, StatusCode::NOT_FOUND);
        let (status, body) = update(id, false).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");

        // Linked with another build, each Update names the one this server offers for Linux.
        let differs = Build {
            target: "linux-x86_64".to_owned(),
            sha256: "ab".repeat(32),
        };
        let mut link = open(Some(differs)).await;
        until_program(json!("differs")).await;
        let busy = Answer::Busy(Running {
            jobs: 1,
            terminals: 2,
            ..Running::default()
        });
        for (force, answer, status, said) in [
            (
                false,
                busy,
                StatusCode::CONFLICT,
                "Laptop would stop 1 background job, 2 terminals",
            ),
            (
                true,
                Answer::NeedsUnlock,
                StatusCode::LOCKED,
                "Laptop is locked",
            ),
            (
                true,
                Answer::Refused("the shell is off".to_owned()),
                StatusCode::BAD_REQUEST,
                "Laptop said: the shell is off",
            ),
            (true, Answer::Updated, StatusCode::ACCEPTED, ""),
        ] {
            let asked = tokio::spawn(update(id, force));
            let request = loop {
                match link.next().await.unwrap().unwrap() {
                    tungstenite::Message::Text(text) => {
                        match serde_json::from_str(&text).unwrap() {
                            ToMachine::Request(request) => break request,
                            other => panic!("{other:?}"),
                        }
                    }
                    tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
                    other => panic!("{other:?}"),
                }
            };
            match &request.op {
                Op::Update {
                    sha256,
                    force: sent,
                } => {
                    assert_eq!((sha256, *sent), (&linux, force));
                }
                other => panic!("{other:?}"),
            }
            let reply = FromMachine::Reply(Reply {
                id: request.id,
                answer,
            });
            let reply = serde_json::to_string(&reply).unwrap();
            link.send(tungstenite::Message::text(reply)).await.unwrap();
            let (got, body) = asked.await.unwrap();
            assert_eq!(got, status, "{body}");
            assert!(body.contains(said), "{body}");
        }
        link.close(None).await.unwrap();
        until_program(json!(null)).await;

        // Nothing is asked of a machine that runs this build already, or can't update itself.
        for (build, program, said) in [
            (
                Some(Build {
                    target: "linux-x86_64".to_owned(),
                    sha256: linux.clone(),
                }),
                "same",
                "runs this server's build already",
            ),
            (None, "unknown", "update it by hand once"),
            (
                Some(Build {
                    target: "linux-aarch64".to_owned(),
                    sha256: linux.clone(),
                }),
                "no_build",
                "offers no build",
            ),
        ] {
            let mut link = open(build).await;
            until_program(json!(program)).await;
            let (status, body) = update(id, true).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body.contains(said), "{body}");
            link.close(None).await.unwrap();
            until_program(json!(null)).await;
        }
    }

    /// A server with a public URL answers to that name, through its proxy, and to loopback; its
    /// page may write and other sites may not. The login cookie is Secure, and this computer
    /// serves the operator no folders.
    #[tokio::test]
    async fn a_server_with_a_public_url_answers_to_it_and_keeps_its_own_disk() {
        let app = router(hosted_state(), None).unwrap();
        for host in [PUBLIC_HOST, "Director.Example.com", HOST, "localhost"] {
            let (status, _) = send(&app, Method::GET, "/api/health", host, None).await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }
        for host in [
            "evil.example",
            "director.example.com.evil.example",
            "director.example.com:8443",
            "example.com",
        ] {
            let (status, body) = send(&app, Method::GET, "/api/health", host, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host}");
            assert!(body.contains(PUBLIC_URL), "{body}");
        }

        let sign_up_from = |origin: &'static str| {
            let app = app.clone();
            async move {
                send_with(
                    &app,
                    Method::POST,
                    "/api/auth/signup",
                    PUBLIC_HOST,
                    &[("origin", origin)],
                    Some(json!({ "name": "Ada", "email": EMAIL, "password": PASSWORD })),
                )
                .await
            }
        };
        for origin in [
            "https://evil.example",
            "http://director.example.com",
            "https://director.example.com:8443",
        ] {
            assert_eq!(
                sign_up_from(origin).await.0,
                StatusCode::FORBIDDEN,
                "{origin}"
            );
        }
        let (status, headers, body) = sign_up_from(PUBLIC_URL).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.ends_with("; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000; Secure"),
            "{set}"
        );
        let cookie = cookie_pair(&headers);
        let as_ada = |method: Method, uri: &'static str, body: Option<Value>| {
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let headers = [("cookie", cookie.as_str()), ("origin", PUBLIC_URL)];
                send_with(&app, method, uri, PUBLIC_HOST, &headers, body).await
            }
        };

        // Ada is the operator, and still gets no folders here: not offered, listed or stored.
        let (status, _, body) = as_ada(Method::GET, "/api/machines", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_of(&body)["this_computer"], false);
        let (status, _, body) = as_ada(Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(json_of(&body)["error"], machines::NO_THIS_COMPUTER);
        let folder = dunce::canonicalize(std::env::temp_dir()).unwrap();
        let (status, _, body) = as_ada(
            Method::POST,
            "/api/sessions",
            Some(json!({
                "text": "hi",
                // Needs no key, so the folders are what's checked.
                "provider": "ollama",
                "model": "llama3.2:3b",
                "folders": [folder.to_str().unwrap()],
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            json_of(&body)["error"]
                .as_str()
                .unwrap()
                .contains(machines::NO_THIS_COMPUTER),
            "{body}"
        );

        let (status, headers, _) = as_ada(Method::POST, "/api/auth/signout", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            headers[header::SET_COOKIE],
            "director_login=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Secure"
        );
    }

    #[test]
    fn a_public_url_is_an_https_address_alone() {
        let parsed = |raw: &str| PublicUrl::parse(raw).map(|url| (url.origin, url.host));
        for (raw, origin, host) in [
            (PUBLIC_URL, PUBLIC_URL, PUBLIC_HOST),
            ("https://Director.Example.COM/", PUBLIC_URL, PUBLIC_HOST),
            ("https://director.example.com:443", PUBLIC_URL, PUBLIC_HOST),
            (
                "https://box.tail1234.ts.net:8443/",
                "https://box.tail1234.ts.net:8443",
                "box.tail1234.ts.net:8443",
            ),
            ("https://[::1]", "https://[::1]", "[::1]"),
        ] {
            assert_eq!(
                parsed(raw),
                Ok((origin.to_owned(), host.to_owned())),
                "{raw}"
            );
        }
        for raw in [
            "",
            "director.example.com",
            "http://director.example.com",
            "https://director.example.com/director",
            "https://director.example.com/?a=b",
            "https://director.example.com/#top",
            "https://ada:secret@director.example.com",
        ] {
            assert!(parsed(raw).is_err(), "{raw}");
        }
        // The message doesn't repeat the value, which may hold a password.
        let err = parsed("https://ada:secret@director.example.com").unwrap_err();
        assert!(!err.contains("secret"), "{err}");
    }

    #[tokio::test]
    async fn an_expired_login_is_rejected() {
        let (app, db) = app_with_db();
        let cookie = sign_up_as(&app, EMAIL).await;
        assert_eq!(get_me(&app, &cookie).await.0, StatusCode::OK);

        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 second')",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(get_me(&app, &cookie).await.0, StatusCode::UNAUTHORIZED);
        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        assert_eq!(json_of(&body)["user"], Value::Null);
    }

    #[tokio::test]
    async fn using_a_login_extends_it_at_most_once_an_hour() {
        let (app, db) = app_with_db();
        let cookie = sign_up_as(&app, EMAIL).await;
        let expiry = || async {
            db.call(|conn| {
                conn.query_row("SELECT expires_at FROM logins", [], |r| {
                    r.get::<_, String>(0)
                })
            })
            .await
            .unwrap()
        };
        // Seen two hours ago, one day from expiry.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET
                   last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours'),
                   expires_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 day')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, headers, _) = get_me(&app, &cookie).await;
        assert_eq!(status, StatusCode::OK);
        // Extended to about 30 days out, and the cookie's own lifetime renewed to match.
        let extended = expiry().await;
        let in_29_days: String = db
            .call(|c| {
                c.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+29 days')",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        assert!(extended > in_29_days, "{extended} vs {in_29_days}");
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=2592000")
        );

        // Used again right away: nothing written, no new cookie.
        let (_, headers, _) = get_me(&app, &cookie).await;
        assert_eq!(expiry().await, extended);
        assert!(!headers.contains_key(header::SET_COOKIE));
    }

    #[tokio::test]
    async fn changing_the_password_signs_out_every_other_login() {
        let app = api_only();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let as_user = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let new_password = "an entirely new passphrase";

        // A wrong current password, or a short new one, changes nothing.
        for body in [
            json!({ "current_password": "wrong wrong wrong", "new_password": new_password }),
            json!({ "current_password": PASSWORD, "new_password": "short" }),
        ] {
            let (status, _, _) =
                as_user(&first, Method::POST, "/api/me/password", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            as_user(&second, Method::GET, "/api/me", None).await.0,
            StatusCode::OK
        );

        let (status, _, _) = as_user(
            &first,
            Method::POST,
            "/api/me/password",
            Some(json!({ "current_password": PASSWORD, "new_password": new_password })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            as_user(&first, Method::GET, "/api/me", None).await.0,
            StatusCode::OK
        );
        assert_eq!(
            as_user(&second, Method::GET, "/api/me", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, EMAIL, PASSWORD).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, EMAIL, new_password).await.0,
            StatusCode::OK
        );
    }

    /// Only the server's owner sees the accounts and makes reset links, never for their own. A
    /// link sets the password once, before it expires, ends the account's other logins and signs
    /// this browser in, and a newer link replaces it. (Ten public requests: all this computer gets
    /// at once, `public_limit`.)
    #[tokio::test]
    async fn a_reset_link_from_the_servers_owner_sets_a_password_once() {
        let state = state_with(&[], None, SignUpRule::Open);
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let owner = sign_up_as(&app, EMAIL).await;
        let bob = sign_up_as(&app, "bob@example.com").await;
        let call = |cookie: &str, method: Method, uri: &str| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], None).await }
        };
        let reset = |token: &str, password: &str| {
            let body = json!({ "token": token, "password": password });
            let app = app.clone();
            async move { send_with(&app, Method::POST, "/api/auth/reset", HOST, &[], Some(body)).await }
        };

        let (status, _, body) = call(&owner, Method::GET, "/api/accounts").await;
        assert_eq!(status, StatusCode::OK);
        let emails: Vec<Value> = json_of(&body)
            .as_array()
            .unwrap()
            .iter()
            .map(|account| account["email"].clone())
            .collect();
        assert_eq!(emails, [json!(EMAIL), json!("bob@example.com")]);
        // Each with what its chats hold.
        assert_eq!(json_of(&body)[1]["chat_bytes"], 0);
        let (_, _, body) = call(&owner, Method::GET, "/api/auth").await;
        assert_eq!(json_of(&body)["server_owner"], true);
        assert_eq!(
            json_of(&body)["storage"],
            json!({ "bytes": 0, "limit": null }),
            "the owner has no limit"
        );
        let (_, _, body) = call(&bob, Method::GET, "/api/auth").await;
        assert_eq!(json_of(&body)["server_owner"], false);
        assert_eq!(
            json_of(&body)["storage"],
            json!({ "bytes": 0, "limit": crate::storage::Limits::DEFAULT.chats })
        );
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &[], None).await;
        assert_eq!(json_of(&body)["storage"], Value::Null, "signed out");
        let (status, _, body) = call(&bob, Method::GET, "/api/me/storage").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (
                &json_of(&body)["biggest"],
                &json_of(&body)["wikis"][0]["personal"]
            ),
            (&json!([]), &json!(true))
        );
        for (cookie, uri, refused) in [
            (&bob, "/api/accounts", StatusCode::FORBIDDEN),
            (&bob, "/api/accounts/1/reset-link", StatusCode::FORBIDDEN),
            (
                &owner,
                "/api/accounts/1/reset-link",
                StatusCode::BAD_REQUEST,
            ),
            (&owner, "/api/accounts/99/reset-link", StatusCode::NOT_FOUND),
        ] {
            let method = if uri.ends_with("reset-link") {
                Method::POST
            } else {
                Method::GET
            };
            assert_eq!(call(cookie, method, uri).await.0, refused, "{uri}");
        }

        let link = || async {
            let (status, _, body) = call(&owner, Method::POST, "/api/accounts/2/reset-link").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            json_of(&body)["token"].as_str().unwrap().to_owned()
        };
        let replaced = link().await;
        let token = link().await;
        let new_password = "a passphrase from the reset";
        // Bob's passkey, lost with his password, goes with the reset.
        db.call(|conn| {
            conn.execute(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                 VALUES (2, 'Lost', x'02', '{}')",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            reset(&replaced, new_password).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(reset(&token, "short").await.0, StatusCode::BAD_REQUEST);
        let (status, headers, body) = reset(&token, new_password).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["email"], "bob@example.com");
        let passkeys: i64 = db
            .call(|conn| {
                conn.query_row(
                    "SELECT count(*) FROM passkeys WHERE user_id = 2",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(passkeys, 0);
        assert_eq!(get_me(&app, &cookie_pair(&headers)).await.0, StatusCode::OK);
        assert_eq!(get_me(&app, &bob).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(
            reset(&token, "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            sign_in_as(&app, "bob@example.com", PASSWORD).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            sign_in_as(&app, "bob@example.com", new_password).await.0,
            StatusCode::OK
        );

        let expired = link().await;
        db.call(|conn| {
            conn.execute(
                "UPDATE password_resets SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            reset(&expired, "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            reset("not a token", "yet another passphrase").await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// Adds a software passkey, through the API as Settings does, to the account `cookie` is
    /// signed in as.
    async fn add_passkey(app: &Router, cookie: &str) -> director_machine::lock::soft::SoftPasskey {
        let soft = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        let headers = [("cookie", cookie)];
        let password = json!({ "password": PASSWORD });
        let (status, _, body) = send_with(
            app,
            Method::POST,
            "/api/me/passkeys",
            HOST,
            &headers,
            Some(password),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let adding = json_of(&body);
        let finish = json!({
            "registration": adding["registration"],
            "name": "Soft",
            "credential": soft.register(&adding["options"]),
            "aaguid": "d548826e79b4db40a3d811116f7e8349",
        });
        let (status, _, body) = send_with(
            app,
            Method::POST,
            "/api/me/passkeys/finish",
            HOST,
            &headers,
            Some(finish),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        soft
    }

    /// Sign-in's password step for `EMAIL`: its answer, and whether it set a cookie. Like the
    /// passkey step, it counts against the address's public limit (10 a minute), so a test
    /// makes few.
    async fn password_step(app: &Router) -> (Value, bool) {
        let input = json!({ "email": EMAIL, "password": PASSWORD });
        let (status, headers, body) = send_with(
            app,
            Method::POST,
            "/api/auth/signin",
            HOST,
            &[],
            Some(input),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (json_of(&body), headers.contains_key(header::SET_COOKIE))
    }

    /// Sign-in's passkey step: `credential` answering `attempt`.
    async fn passkey_step(
        app: &Router,
        attempt: &Value,
        credential: Value,
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let input = json!({ "attempt": attempt, "credential": credential });
        let uri = "/api/auth/signin/passkey";
        send_with(app, Method::POST, uri, HOST, &[], Some(input)).await
    }

    /// With a passkey, a right password gets an attempt and no login; the passkey's answer to it
    /// signs in. An attempt works once, and another key opens nothing. Without passkeys, the
    /// password alone signs in, as before.
    #[tokio::test]
    async fn signing_in_takes_the_passkey_after_the_password() {
        use director_machine::lock::soft::SoftPasskey;

        let app = api_only();
        let first = sign_up_as(&app, EMAIL).await;
        let (answer, cookie_set) = password_step(&app).await;
        assert_eq!(
            (&answer["step"], &answer["user"]["email"], cookie_set),
            (&json!("signed_in"), &json!(EMAIL), true)
        );

        let mut soft = add_passkey(&app, &first).await;
        let (step, cookie_set) = password_step(&app).await;
        assert_eq!((&step["step"], cookie_set), (&json!("passkey"), false));
        let options = &step["options"]["publicKey"];
        assert_eq!(
            (&options["rpId"], &options["userVerification"]),
            (&json!("localhost"), &json!("required"))
        );
        assert_eq!(options["allowCredentials"][0]["id"], soft.id());
        // For help when this device can't reach it: who keeps it, as its browser said.
        assert_eq!(step["providers"], json!(["Bitwarden"]));
        // Another passkey opens nothing, and spends the attempt.
        let stranger = SoftPasskey::new("http://localhost:7777").sign(&step["options"]);
        let (status, headers, _) = passkey_step(&app, &step["attempt"], stranger).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!headers.contains_key(header::SET_COOKIE));
        let late = soft.sign(&step["options"]);
        let (status, _, _) = passkey_step(&app, &step["attempt"], late).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the attempt was spent");

        // A fresh attempt, signed by the account's passkey: signed in.
        let (step, _) = password_step(&app).await;
        let answer = soft.sign(&step["options"]);
        let (status, headers, body) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["email"], EMAIL);
        let second = cookie_pair(&headers);
        assert_eq!(get_me(&app, &second).await.0, StatusCode::OK);
        let (_, _, body) = send_with(
            &app,
            Method::GET,
            "/api/me/passkeys",
            HOST,
            &[("cookie", &second)],
            None,
        )
        .await;
        let listed = json_of(&body);
        assert!(listed[0]["last_used_at"].is_string(), "{listed}");
    }

    /// A passkey removed after the password step opens nothing; with none left, the password
    /// alone signs in again.
    #[tokio::test]
    async fn a_removed_passkey_signs_nobody_in_and_without_one_the_password_does() {
        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let mut soft = add_passkey(&app, &first).await;
        let (step, _) = password_step(&app).await;
        db.call(|conn| conn.execute("DELETE FROM passkeys", []))
            .await
            .unwrap();
        let answer = soft.sign(&step["options"]);
        let (status, headers, _) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(!headers.contains_key(header::SET_COOKIE));
        let (answer, cookie_set) = password_step(&app).await;
        assert_eq!((&answer["step"], cookie_set), (&json!("signed_in"), true));
    }

    /// A passkey request is its account's: another account can't finish it onto itself.
    #[tokio::test]
    async fn a_passkey_request_is_finished_by_its_own_account_alone() {
        use director_machine::lock::soft::SoftPasskey;

        let state = state_with(&[], None, SignUpRule::Open);
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ann = sign_up_as(&app, EMAIL).await;
        let bob = sign_up_as(&app, "bob@example.com").await;
        let password = json!({ "password": PASSWORD });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/passkeys",
            HOST,
            &[("cookie", &ann)],
            Some(password),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let adding = json_of(&body);
        let finish = json!({
            "registration": adding["registration"],
            "name": "Not mine",
            "credential": SoftPasskey::new("http://localhost:7777").register(&adding["options"]),
        });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/passkeys/finish",
            HOST,
            &[("cookie", &bob)],
            Some(finish),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let kept: i64 = db
            .call(|conn| conn.query_row("SELECT count(*) FROM passkeys", [], |row| row.get(0)))
            .await
            .unwrap();
        assert_eq!(kept, 0);
    }

    /// On a server with a public URL, adding a machine takes a passkey on the account.
    #[tokio::test]
    async fn a_public_servers_join_codes_need_a_passkey() {
        let state = hosted_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;
        let new_code = || {
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let headers = [("cookie", cookie.as_str())];
                let uri = "/api/machines/join-codes";
                send_with(&app, Method::POST, uri, HOST, &headers, None).await
            }
        };
        let (status, _, body) = new_code().await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body.contains("add a passkey first"), "{body}");
        db.call(|conn| {
            conn.execute(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                 VALUES (1, 'Phone', x'01', '{}')",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(new_code().await.0, StatusCode::CREATED);
        // Nor from a login made by approval, without a passkey on its device.
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Email).await;
        let headers = [("cookie", limited.as_str())];
        let uri = "/api/machines/join-codes";
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &headers, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }

    /// A login for `email`'s account made `how`, as a sign-in request makes one: its cookie.
    async fn login_made(db: &Db, email: &'static str, how: crate::auth::LoginHow) -> String {
        let (token, hash) = crate::auth::new_token().unwrap();
        db.call(move |conn| {
            let user: i64 =
                conn.query_row("SELECT id FROM users WHERE email = ?1", [email], |row| {
                    row.get(0)
                })?;
            crate::auth::insert_login(conn, user, &hash, None, how)
        })
        .await
        .unwrap();
        format!("director_login={token}")
    }

    /// A login made by approval may do everything but change security settings
    /// (`plans/sign-in-anywhere.md`, The rules); it may sign itself out.
    #[tokio::test]
    async fn a_limited_login_may_do_all_but_change_security_settings() {
        use crate::auth::LoginHow;

        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, LoginHow::Email).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        for (cookie, limited_too) in [(&limited, true), (&full, false)] {
            let (_, _, body) = call(cookie, Method::GET, "/api/auth", None).await;
            assert_eq!(json_of(&body)["limited"], limited_too);
        }
        let (_, _, body) = call(&full, Method::GET, "/api/me/logins", None).await;
        let logins = json_of(&body);
        assert_eq!(
            (&logins[0]["method"], &logins[0]["limited"]),
            (&json!("email"), &json!(true))
        );
        assert_eq!(
            (&logins[1]["method"], &logins[1]["limited"]),
            (&json!("password"), &json!(false))
        );
        let (limited_id, full_id) = (&logins[0]["id"], &logins[1]["id"]);
        let (_, _, body) = call(&full, Method::GET, "/api/me/passkeys", None).await;
        let passkey = &json_of(&body)[0]["id"];

        let password = json!({ "password": PASSWORD });
        let refused = [
            (
                Method::POST,
                "/api/me/password".to_owned(),
                Some(
                    json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" }),
                ),
            ),
            (
                Method::DELETE,
                format!("/api/me/passkeys/{passkey}"),
                Some(password.clone()),
            ),
            (Method::DELETE, format!("/api/me/logins/{full_id}"), None),
            (Method::DELETE, "/api/me".to_owned(), Some(password)),
            (Method::POST, "/api/accounts/2/reset-link".to_owned(), None),
            (
                Method::POST,
                "/api/orgs/1/invites".to_owned(),
                Some(json!({ "role": "member", "team_ids": [] })),
            ),
            (Method::DELETE, "/api/orgs/1".to_owned(), None),
            (
                Method::PATCH,
                "/api/orgs/1/members/1".to_owned(),
                Some(json!({ "role": "member" })),
            ),
            (Method::DELETE, "/api/orgs/1/members/1".to_owned(), None),
            (Method::DELETE, "/api/teams/1".to_owned(), None),
            (Method::PUT, "/api/teams/1/members/2".to_owned(), None),
            (Method::DELETE, "/api/teams/1/members/1".to_owned(), None),
        ];
        for (method, uri, body) in refused {
            let (status, _, said) = call(&limited, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {said}");
            assert!(said.contains("passkey on this device"), "{said}");
        }
        // Everything else, like renaming itself, and signing itself out.
        let rename = json!({ "name": "Ada L" });
        let (status, _, body) = call(&limited, Method::PATCH, "/api/me", Some(rename)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let own = format!("/api/me/logins/{limited_id}");
        assert_eq!(
            call(&limited, Method::DELETE, &own, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(get_me(&app, &limited).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &full).await.0, StatusCode::OK);
    }

    /// Using a login made by approval never moves its end, a day after it was made, and its
    /// cookie lasts no longer.
    #[tokio::test]
    async fn a_limited_login_ends_a_day_after_it_was_made() {
        let (app, db) = app_with_db();
        sign_up_as(&app, EMAIL).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Device).await;
        let ends = |db: Db| async move {
            db.call(|conn| {
                conn.query_row(
                    "SELECT expires_at, ends_at FROM logins WHERE method = 'device'",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
            })
            .await
        };
        let (expires, ends_at) = ends(db.clone()).await.unwrap();
        assert_eq!(expires, ends_at);
        // Last used two hours ago, so this use extends it, as far as its end.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, headers, _) = send_with(
            &app,
            Method::GET,
            "/api/auth",
            HOST,
            &[("cookie", &limited)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        let max_age: u32 = set
            .split(';')
            .find_map(|part| part.trim().strip_prefix("Max-Age="))
            .unwrap()
            .parse()
            .unwrap();
        assert!((86_000..=86_400).contains(&max_age), "{set}");
        assert_eq!(ends(db).await.unwrap(), (expires, ends_at));
    }

    /// Adds a software passkey from `cookie`'s login within 10 minutes of its sign-in, without
    /// the password: the passkey's answer.
    async fn add_passkey_fresh(app: &Router, cookie: &str) -> (StatusCode, Value) {
        let soft = director_machine::lock::soft::SoftPasskey::new("http://localhost:7777");
        let headers = [("cookie", cookie)];
        let uri = "/api/me/passkeys";
        let (status, _, body) =
            send_with(app, Method::POST, uri, HOST, &headers, Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let adding = json_of(&body);
        let finish = json!({
            "registration": adding["registration"],
            "name": "Phone",
            "credential": soft.register(&adding["options"]),
        });
        let uri = "/api/me/passkeys/finish";
        let (status, _, body) =
            send_with(app, Method::POST, uri, HOST, &headers, Some(finish)).await;
        (status, json_of(&body))
    }

    /// A passkey added from a limited login waits, and so does the login, which moves onto it,
    /// until a full login keeps it with a tap of a trusted passkey.
    #[tokio::test]
    async fn a_passkey_added_from_a_limited_login_waits_until_kept() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Email).await;
        let (status, added) = add_passkey_fresh(&app, &limited).await;
        assert_eq!(status, StatusCode::CREATED, "{added}");
        assert_eq!(added["waiting"], true);
        assert!(
            added["added_how"]
                .as_str()
                .unwrap()
                .ends_with("after an email sign-in"),
            "{added}"
        );
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let limited_now = |cookie: String| {
            let call = &call;
            async move {
                json_of(&call(&cookie, Method::GET, "/api/auth", None).await.2)["limited"].clone()
            }
        };
        assert_eq!(limited_now(limited.clone()).await, true);
        let (_, _, body) = call(&full, Method::GET, "/api/me/logins", None).await;
        assert_eq!(json_of(&body)[0]["method"], "passkey", "{body}");

        // The waiting login may neither tap nor keep.
        let check = "/api/me/passkey-check";
        assert_eq!(
            call(&limited, Method::POST, check, None).await.0,
            StatusCode::FORBIDDEN
        );
        let keep = format!("/api/me/passkeys/{}/keep", added["id"]);
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let kept = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        let (status, _, _) = call(&limited, Method::POST, &keep, Some(kept.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A full login keeps it, once; then its logins are full.
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let kept = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        let (status, _, body) = call(&full, Method::POST, &keep, Some(kept.clone())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(limited_now(limited.clone()).await, false);
        let (_, _, body) = call(&full, Method::POST, check, None).await;
        let tap = json_of(&body);
        let again = json!({ "check": tap["check"], "credential": trusted.sign(&tap["options"]) });
        assert_eq!(
            call(&full, Method::POST, &keep, Some(again)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    /// "Someone has your password; change it" clears them out: a new password removes every
    /// waiting passkey, and the logins it made.
    #[tokio::test]
    async fn changing_the_password_removes_waiting_passkeys() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Device).await;
        let (status, added) = add_passkey_fresh(&app, &limited).await;
        assert_eq!(status, StatusCode::CREATED, "{added}");
        assert!(
            added["added_how"]
                .as_str()
                .unwrap()
                .ends_with("after an approval")
        );
        let headers = [("cookie", full.as_str())];
        let change =
            json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" });
        let (status, _, body) = send_with(
            &app,
            Method::POST,
            "/api/me/password",
            HOST,
            &headers,
            Some(change),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let left = json_of(&body);
        assert_eq!(left.as_array().unwrap().len(), 1, "{left}");
        assert_eq!(left[0]["waiting"], false);
        assert_eq!(get_me(&app, &limited).await.0, StatusCode::UNAUTHORIZED);
    }

    /// A password change ends the sign-ins begun with the old one: the attempts and the requests
    /// waiting for approval.
    #[tokio::test]
    async fn changing_the_password_ends_sign_ins_in_progress() {
        let app = api_only();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (begun, _) = password_step(&app).await;
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let waiting = json_of(&body)["request"].clone();
        let headers = [("cookie", full.as_str())];
        let change =
            json!({ "current_password": PASSWORD, "new_password": "a new long passphrase" });
        let uri = "/api/me/password";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &headers, Some(change)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let input = json!({ "request": waiting });
        let uri = "/api/auth/signin/approval/wait";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::GONE);
        let input = json!({ "attempt": begun["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "the attempt from before is gone"
        );
    }

    /// A sign-in that can't reach its passkey asks instead; a full login picks its number, taps
    /// its passkey, and the waiting browser gets a limited login, once. The wrong number ends a
    /// request; a limited login may neither see nor approve one.
    #[tokio::test]
    async fn a_full_login_approves_a_sign_in_that_shows_its_number() {
        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let ask = |attempt: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "attempt": attempt, "by": "device" });
                let uri = "/api/auth/signin/approval";
                let (status, _, body) =
                    send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
                (status, json_of(&body))
            }
        };
        let wait = |request: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "request": request });
                let uri = "/api/auth/signin/approval/wait";
                send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await
            }
        };
        let tap = || {
            let call = &call;
            let full = full.clone();
            async move {
                json_of(
                    &call(&full, Method::POST, "/api/me/passkey-check", None)
                        .await
                        .2,
                )
            }
        };

        let (step, _) = password_step(&app).await;
        assert_eq!(step["approve"], true, "{step}");
        let (status, asked) = ask(step["attempt"].clone()).await;
        assert_eq!(status, StatusCode::CREATED, "{asked}");
        // It used up the attempt.
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::UNAUTHORIZED
        );
        // Waiting, it says so, and works without a login.
        let waiting = tokio::spawn(wait(asked["request"].clone()));

        let (_, _, body) = call(&full, Method::GET, "/api/me/signin-requests", None).await;
        let listed = json_of(&body);
        // Approvers name it by an id of its own, not the secret that collects the login.
        assert_ne!(listed[0]["id"], asked["request"]);
        assert!(
            listed[0]["numbers"]
                .as_array()
                .unwrap()
                .contains(&asked["number"])
        );
        let uri = format!(
            "/api/me/signin-requests/{}/approve",
            listed[0]["id"].as_str().unwrap()
        );
        let tapped = tap().await;
        let approve = json!({
            "number": asked["number"],
            "check": tapped["check"],
            "credential": trusted.sign(&tapped["options"]),
        });
        let (status, _, body) = call(&full, Method::POST, &uri, Some(approve)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let (status, headers, body) = tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set.contains("Max-Age=86400"), "{set}");
        let approved = cookie_pair(&headers);
        let (_, _, body) = call(&approved, Method::GET, "/api/auth", None).await;
        assert_eq!(json_of(&body)["limited"], true);
        assert_eq!(
            wait(asked["request"].clone()).await.0,
            StatusCode::GONE,
            "collected once"
        );

        // A limited login neither sees requests nor approves them.
        let (status, _, _) = call(&approved, Method::GET, "/api/me/signin-requests", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            call(&approved, Method::GET, "/api/me/events", None).await.0,
            StatusCode::FORBIDDEN
        );

        // The wrong number ends it, and the waiting browser hears so.
        let (step, _) = password_step(&app).await;
        let (_, asked) = ask(step["attempt"].clone()).await;
        let wrong = (10..=99).find(|n| json!(n) != asked["number"]).unwrap();
        let tapped = tap().await;
        let approve = json!({
            "number": wrong,
            "check": tapped["check"],
            "credential": trusted.sign(&tapped["options"]),
        });
        let (_, _, body) = call(&full, Method::GET, "/api/me/signin-requests", None).await;
        let uri = format!(
            "/api/me/signin-requests/{}/approve",
            json_of(&body)[0]["id"].as_str().unwrap()
        );
        let (status, _, _) = call(&full, Method::POST, &uri, Some(approve)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(wait(asked["request"].clone()).await.0, StatusCode::GONE);

        // With no full login used lately, nobody may approve, and the attempt still works.
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET last_seen_at = '2000-01-01T00:00:00.000Z' WHERE method <> 'device'",
                [],
            )
        })
        .await
        .unwrap();
        let (step, _) = password_step(&app).await;
        assert_eq!(step["approve"], false);
        assert_eq!(ask(step["attempt"].clone()).await.0, StatusCode::CONFLICT);
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::OK
        );
    }

    /// `/api/me/events` sends the requests waiting at once and when they change, and ends when
    /// its login is signed out.
    #[tokio::test]
    async fn the_events_stream_tells_a_full_login_of_requests() {
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let (app, db) = app_with_db();
        let full = sign_up_as(&app, EMAIL).await;
        let mut trusted = add_passkey(&app, &full).await;
        let request = axum::http::Request::builder()
            .uri("/api/me/events")
            .header("host", HOST)
            .header("cookie", &full)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body();
        let mut buffer = String::new();
        // The next event's data, or `None` once the stream ends; 10 s at most.
        let mut next = async move || -> Option<Value> {
            loop {
                if let Some(end) = buffer.find("\n\n") {
                    let block: String = buffer.drain(..end + 2).collect();
                    if let Some(data) = block.lines().find_map(|line| line.strip_prefix("data: ")) {
                        assert!(block.contains("event: signin_requests"), "{block}");
                        return Some(serde_json::from_str(data).unwrap());
                    }
                    continue;
                }
                let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
                    .await
                    .expect("an event, or the end, within 10 s")?
                    .unwrap();
                if let Ok(data) = frame.into_data() {
                    buffer.push_str(std::str::from_utf8(&data).unwrap());
                }
            }
        };
        assert_eq!(next().await, Some(json!([])));
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let uri = "/api/auth/signin/approval";
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let sent = next().await.unwrap();
        assert_eq!(sent.as_array().unwrap().len(), 1, "{sent}");
        assert!(
            sent[0]["numbers"]
                .as_array()
                .unwrap()
                .contains(&json_of(&body)["number"])
        );
        // Signed out, it ends at its next wake: another login of the account, made with the
        // passkey, asks again.
        let (step, _) = password_step(&app).await;
        let answer = trusted.sign(&step["options"]);
        assert_eq!(
            passkey_step(&app, &step["attempt"], answer).await.0,
            StatusCode::OK
        );
        db.call(|conn| conn.execute("DELETE FROM logins WHERE method = 'password'", []))
            .await
            .unwrap();
        let (step, _) = password_step(&app).await;
        let input = json!({ "attempt": step["attempt"], "by": "device" });
        let (status, _, body) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(next().await, None);
    }

    /// The API, on a server that sends mail to a stub that keeps it.
    fn app_with_mail() -> (Router, Db, lettre::transport::stub::AsyncStubTransport) {
        let mut state = test_state();
        let (mailer, stub) = crate::mail::Mailer::stub("http://localhost:7777");
        let auth = Arc::try_unwrap(state.auth).ok().expect("the state's alone");
        state.auth = Arc::new(auth.with_mailer(Some(mailer)));
        let db = state.db.clone();
        (router(state, None).unwrap(), db, stub)
    }

    /// Asks for an email's approval with a fresh attempt: the answer, the waiting browser's
    /// cookie, and the link's token from the email sent.
    async fn ask_by_email(
        app: &Router,
        stub: &lettre::transport::stub::AsyncStubTransport,
    ) -> (Value, String, String) {
        let (step, _) = password_step(app).await;
        assert_eq!(step["email"], true, "{step}");
        let input = json!({ "attempt": step["attempt"], "by": "email" });
        let uri = "/api/auth/signin/approval";
        let (status, headers, body) =
            send_with(app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(
            set.starts_with("director_wait=") && set.contains("Path=/;"),
            "{set}"
        );
        let (_, raw) = stub.messages().await.pop().unwrap();
        // Quoted-printable breaks long lines with `=` at their ends.
        let raw = raw.replace("=\r\n", "");
        let at = raw.find("/approve#").unwrap() + "/approve#".len();
        let token = raw[at..at + 64].to_owned();
        (json_of(&body), cookie_pair(&headers), token)
    }

    /// An email's link, opened elsewhere, approves with the number the asking screen shows, once;
    /// the wrong number ends the request.
    #[tokio::test]
    async fn an_emailed_link_approves_with_the_number_once() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (asked, _, token) = ask_by_email(&app, &stub).await;
        let sent_to = stub.messages().await[0].0.to()[0].to_string();
        assert_eq!(sent_to, EMAIL);
        let post = |uri: &'static str, body: Value| {
            let app = app.clone();
            async move { send_with(&app, Method::POST, uri, HOST, &[], Some(body)).await }
        };
        let (status, _, body) = post("/api/auth/approve/look", json!({ "token": token })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shown = json_of(&body);
        assert_eq!(shown["same_browser"], false);
        assert!(
            shown["numbers"]
                .as_array()
                .unwrap()
                .contains(&asked["number"])
        );
        let wrong = (10..=99).find(|n| json!(n) != asked["number"]).unwrap();
        let (status, _, _) = post(
            "/api/auth/approve",
            json!({ "token": token, "number": wrong }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let wait = |request: Value| {
            let app = app.clone();
            async move {
                let input = json!({ "request": request });
                let uri = "/api/auth/signin/approval/wait";
                send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await
            }
        };
        assert_eq!(wait(asked["request"].clone()).await.0, StatusCode::GONE);

        let (asked, _, token) = ask_by_email(&app, &stub).await;
        let (status, _, _) = post("/api/auth/approve", json!({ "token": token })).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "elsewhere, the number is needed"
        );
        let approve = json!({ "token": token, "number": asked["number"] });
        let (status, _, body) = post("/api/auth/approve", approve.clone()).await;
        assert_eq!(
            (status, json_of(&body)["signed_in"].clone()),
            (StatusCode::OK, json!(false))
        );
        let (status, headers, body) = wait(asked["request"].clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let approved = cookie_pair(&headers);
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/logins", HOST, &headers, None).await;
        assert_eq!(json_of(&body)[0]["method"], "email");
        assert_eq!(get_me(&app, &approved).await.0, StatusCode::OK);
        let used = post("/api/auth/approve", approve).await.0;
        assert_eq!(used, StatusCode::NOT_FOUND, "a link works once");
    }

    /// Opened in the browser that asked, the link signs it in with no number; and an account
    /// that turns email off isn't offered it.
    #[tokio::test]
    async fn an_emailed_link_in_the_asking_browser_signs_it_in() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let (asked, waiting, token) = ask_by_email(&app, &stub).await;
        let here = [("cookie", waiting.as_str())];
        let uri = "/api/auth/approve/look";
        let look = json!({ "token": token });
        let (_, _, body) = send_with(&app, Method::POST, uri, HOST, &here, Some(look)).await;
        assert_eq!(json_of(&body)["same_browser"], true, "{body}");
        let approve = json!({ "token": token });
        let (status, headers, body) = send_with(
            &app,
            Method::POST,
            "/api/auth/approve",
            HOST,
            &here,
            Some(approve),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["signed_in"], true);
        assert_eq!(get_me(&app, &cookie_pair(&headers)).await.0, StatusCode::OK);
        // Its waiting tab finds it done.
        let input = json!({ "request": asked["request"] });
        let uri = "/api/auth/signin/approval/wait";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::GONE);

        // Turned off, from a full login alone.
        let off = json!({ "on": false });
        let mine = [("cookie", full.as_str())];
        let uri = "/api/me/email-sign-in";
        let (status, _, _) = send_with(&app, Method::PUT, uri, HOST, &mine, Some(off)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, _, body) = send_with(&app, Method::GET, "/api/auth", HOST, &mine, None).await;
        assert_eq!(json_of(&body)["email_sign_in"], false);
        let (step, _) = password_step(&app).await;
        assert_eq!(step["email"], false);
        let input = json!({ "attempt": step["attempt"], "by": "email" });
        let uri = "/api/auth/signin/approval";
        let (status, _, _) = send_with(&app, Method::POST, uri, HOST, &[], Some(input)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// On a server that sends mail, adding or removing a passkey tells the account by email.
    #[tokio::test]
    async fn a_passkey_added_or_removed_is_told_by_email() {
        let (app, _, stub) = app_with_mail();
        let full = sign_up_as(&app, EMAIL).await;
        add_passkey(&app, &full).await;
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let uri = format!("/api/me/passkeys/{}", json_of(&body)[0]["id"]);
        let password = json!({ "password": PASSWORD });
        let (status, _, _) =
            send_with(&app, Method::DELETE, &uri, HOST, &headers, Some(password)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // Sent in the background: within 10 s.
        let subjects = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let sent = stub.messages().await;
                if sent.len() == 2 {
                    break sent;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            subjects[0]
                .1
                .contains("Subject: A passkey was added to Director")
        );
        assert!(
            subjects[1]
                .1
                .contains("Subject: A passkey was removed from Director")
        );
        assert!(subjects[1].1.contains("Soft"), "names it");
    }

    /// A login made with a passkey goes when the passkey does.
    #[tokio::test]
    async fn removing_a_passkey_signs_out_the_logins_it_made() {
        let app = api_only();
        let full = sign_up_as(&app, EMAIL).await;
        let mut soft = add_passkey(&app, &full).await;
        let (step, _) = password_step(&app).await;
        let answer = soft.sign(&step["options"]);
        let (status, headers, body) = passkey_step(&app, &step["attempt"], answer).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let by_passkey = cookie_pair(&headers);
        let headers = [("cookie", full.as_str())];
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/logins", HOST, &headers, None).await;
        assert_eq!(json_of(&body)[0]["method"], "passkey");
        let (_, _, body) =
            send_with(&app, Method::GET, "/api/me/passkeys", HOST, &headers, None).await;
        let uri = format!("/api/me/passkeys/{}", json_of(&body)[0]["id"]);
        let password = json!({ "password": PASSWORD });
        let (status, _, body) =
            send_with(&app, Method::DELETE, &uri, HOST, &headers, Some(password)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(get_me(&app, &by_passkey).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &full).await.0, StatusCode::OK);
    }

    /// Adding a passkey takes the password; the first one signs out every other login; removing
    /// one takes the password too.
    #[tokio::test]
    async fn passkeys_are_added_and_removed_with_the_password() {
        use director_machine::lock::soft::SoftPasskey;

        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let call = |cookie: &str, method: Method, uri: &str, body: Option<Value>| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], body).await }
        };
        let (_, _, body) = call(&first, Method::GET, "/api/auth", None).await;
        assert_eq!(json_of(&body)["passkeys"], "localhost");

        // A wrong password begins nothing.
        let wrong = json!({ "password": "not the password at all" });
        let (status, _, body) = call(&first, Method::POST, "/api/me/passkeys", Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A full login is always asked for the password, however new: one it adds is trusted.
        let (status, _, body) =
            call(&second, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A limited login isn't, within 10 minutes of signing in: its passkey waits.
        let limited = login_made(&db, EMAIL, crate::auth::LoginHow::Email).await;
        let (status, _, body) =
            call(&limited, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        db.call(|conn| {
            conn.execute(
                "UPDATE logins SET created_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-11 minutes')",
                [],
            )
        })
        .await
        .unwrap();
        let (status, _, body) =
            call(&limited, Method::POST, "/api/me/passkeys", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let start = || {
            let call = &call;
            let first = first.clone();
            async move {
                let password = json!({ "password": PASSWORD });
                let (status, _, body) =
                    call(&first, Method::POST, "/api/me/passkeys", Some(password)).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                json_of(&body)
            }
        };
        let adding = start().await;
        assert_eq!(adding["options"]["publicKey"]["rp"]["id"], "localhost");
        assert_eq!(adding["options"]["publicKey"]["user"]["name"], EMAIL);
        let soft = SoftPasskey::new("http://localhost:7777");
        let finish = |adding: &Value, name: &str| {
            json!({
                "registration": adding["registration"],
                "name": name,
                "credential": soft.register(&adding["options"]),
                "aaguid": "D548826E79B4DB40A3D811116F7E8349",
                "on_phone": true,
            })
        };
        // A blank name is refused before the request is used up.
        let (status, _, _) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, " ")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, " Phone ")),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let added = json_of(&body);
        assert_eq!(
            (&added["name"], &added["last_used_at"]),
            (&json!("Phone"), &json!(null))
        );
        // The browser's AAGUID names who keeps it; a soft passkey doesn't sync; the browser
        // said a phone made it.
        assert_eq!(
            (&added["provider"], &added["synced"], &added["on_phone"]),
            (&json!("Bitwarden"), &json!(false), &json!(true))
        );
        // Used once.
        let (status, _, _) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&adding, "Phone")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The other login, made with the password alone, is signed out; this one isn't.
        assert_eq!(get_me(&app, &second).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(get_me(&app, &first).await.0, StatusCode::OK);
        let (_, _, body) = call(&first, Method::GET, "/api/me/passkeys", None).await;
        assert_eq!(json_of(&body).as_array().unwrap().len(), 1);

        // The same authenticator again: it's excluded, and refused if a browser sends it anyway.
        let again = start().await;
        assert_eq!(
            again["options"]["publicKey"]["excludeCredentials"][0]["id"],
            soft.id()
        );
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(finish(&again, "Again")),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // A credential another account holds is refused too.
        let other = SoftPasskey::new("http://localhost:7777");
        let other_id = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(other.id())
            .unwrap();
        let theirs: i64 = db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (2, 'e@x', 'E', 'x')",
                    [],
                )?;
                conn.query_row(
                    "INSERT INTO passkeys (user_id, name, credential_id, passkey)
                     VALUES (2, 'Theirs', ?1, '{}') RETURNING id",
                    [other_id],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        let taken = start().await;
        let (status, _, body) = call(
            &first,
            Method::POST,
            "/api/me/passkeys/finish",
            Some(json!({
                "registration": taken["registration"],
                "name": "Taken",
                "credential": other.register(&taken["options"]),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("added already"), "{body}");

        // Removing takes the password; someone else's passkey is a 404.
        let id = added["id"].as_i64().unwrap();
        let uri = |id: i64| format!("/api/me/passkeys/{id}");
        let wrong = json!({ "password": "not the password at all" });
        let (status, _, _) = call(&first, Method::DELETE, &uri(id), Some(wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let right = json!({ "password": PASSWORD });
        let (status, _, _) = call(&first, Method::DELETE, &uri(theirs), Some(right.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(&first, Method::DELETE, &uri(id), Some(right)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, _, body) = call(&first, Method::GET, "/api/me/passkeys", None).await;
        assert_eq!(json_of(&body), json!([]));
    }

    #[tokio::test]
    async fn logins_can_be_listed_revoked_and_signed_out() {
        let (app, db) = app_with_db();
        let first = sign_up_as(&app, EMAIL).await;
        let (_, second) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let call = |cookie: &str, method: Method, uri: &str| {
            let (app, cookie, uri) = (app.clone(), cookie.to_owned(), uri.to_owned());
            async move { send_with(&app, method, &uri, HOST, &[("cookie", &cookie)], None).await }
        };

        let (_, _, body) = call(&first, Method::GET, "/api/me/logins").await;
        let logins = json_of(&body);
        let logins = logins.as_array().unwrap();
        // Newest first; `current` marks the one this request used.
        assert_eq!(logins.len(), 2);
        assert_eq!(
            (logins[0]["current"].clone(), logins[1]["current"].clone()),
            (json!(false), json!(true))
        );
        let (newest, oldest) = (
            logins[0]["id"].as_i64().unwrap(),
            logins[1]["id"].as_i64().unwrap(),
        );
        assert!(newest > oldest);

        // Another account's login is a 404, not a deletion.
        let other_login: i64 = db
            .call(|conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (2, 'e@x', 'E', 'x')",
                    [],
                )?;
                conn.query_row(
                    "INSERT INTO logins (user_id, token_hash, expires_at)
                     VALUES (2, 'h', '9999-01-01T00:00:00.000Z') RETURNING id",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        let (status, _, _) = call(
            &first,
            Method::DELETE,
            &format!("/api/me/logins/{other_login}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = call(&first, Method::DELETE, "/api/me/logins/99999").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Revoking the other device leaves this one signed in and its cookie alone.
        let (status, headers, _) =
            call(&first, Method::DELETE, &format!("/api/me/logins/{newest}")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!headers.contains_key(header::SET_COOKIE));
        assert_eq!(
            call(&second, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(call(&first, Method::GET, "/api/me").await.0, StatusCode::OK);

        // Revoking the current one signs out and clears the cookie.
        let (status, headers, _) =
            call(&first, Method::DELETE, &format!("/api/me/logins/{oldest}")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(
            call(&first, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );

        // Sign out deletes this login and clears the cookie.
        let (_, third) = sign_in_as(&app, EMAIL, PASSWORD).await;
        let (status, headers, _) = call(&third, Method::POST, "/api/auth/signout").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("director_login=;")
        );
        assert_eq!(
            call(&third, Method::GET, "/api/me").await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn the_profile_name_can_be_changed() {
        let app = signed_in().await;
        let (status, body) = send(
            &app,
            Method::PATCH,
            "/api/me",
            HOST,
            Some(json!({ "name": " Ada L. " })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["name"], "Ada L.");
        let (_, body) = send(&app, Method::GET, "/api/me", HOST, None).await;
        assert_eq!(json_of(&body)["name"], "Ada L.");
        let (status, _) = send(
            &app,
            Method::PATCH,
            "/api/me",
            HOST,
            Some(json!({ "name": " " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn csp_allows_exactly_the_inline_scripts_in_index_html() {
        let web = tempfile::tempdir().unwrap();
        std::fs::write(
            web.path().join("index.html"),
            "<!doctype html><head><SCRIPT src=\"/a.js\"></SCRIPT><script-x>no</script-x></head>\
             <body><script>abc</script><scripts>x</scripts>\
             <script type=\"module\" async=\"\">abc2\n</script><script></script></body>",
        )
        .unwrap();
        let csp = content_security_policy(web.path()).unwrap();
        // The hash of "abc" is a published SHA-256 test vector; "" is the third (empty) script.
        let sha = |text: &str| STANDARD.encode(Sha256::digest(text.as_bytes()));
        assert_eq!(sha("abc"), "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");
        let scripts = format!(
            "script-src 'self' 'sha256-{}' 'sha256-{}' 'sha256-{}';",
            sha("abc"),
            sha("abc2\n"),
            sha("")
        );
        assert!(csp.contains(&scripts), "{csp}");
        assert!(csp.starts_with("default-src 'self'; "));
        assert!(csp.ends_with("frame-ancestors 'none'"));
        // A missing index.html is an error at startup, not a policy that blocks the UI.
        assert!(content_security_policy(&web.path().join("nope")).is_err());
    }

    #[tokio::test]
    async fn the_served_ui_gets_the_policy_built_from_its_index_html() {
        let web = tempfile::tempdir().unwrap();
        std::fs::write(
            web.path().join("index.html"),
            "<html><body><script>window.a = 1;</script><script type=\"module\" async=\"\">import \"/x.js\";</script>\
             <!--$--><script>window.b = 2;</script></body></html>",
        )
        .unwrap();
        let app = router(test_state(), Some(web.path())).unwrap();
        let (_, headers, _) = send_with(&app, Method::GET, "/", HOST, &[], None).await;
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert_eq!(csp.matches("'sha256-").count(), 3, "{csp}");
    }

    #[tokio::test]
    async fn responses_carry_the_security_headers() {
        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("index.html"), "<script>1</script>").unwrap();
        let app = router(test_state(), Some(web.path())).unwrap();

        for (uri, host) in [
            ("/api/health", HOST),
            ("/api/sessions", HOST),         // 401
            ("/api/health", "evil.example"), // 403 from the host guard
            ("/", HOST),
            ("/some/client/route", HOST),
        ] {
            let (_, headers, _) = send_with(&app, Method::GET, uri, host, &[], None).await;
            assert_eq!(
                headers[header::X_CONTENT_TYPE_OPTIONS],
                "nosniff",
                "{uri} {host}"
            );
            assert_eq!(
                headers[header::REFERRER_POLICY],
                "no-referrer",
                "{uri} {host}"
            );
            let is_api = uri.starts_with("/api");
            assert_eq!(
                headers[header::CACHE_CONTROL],
                if is_api { "no-store" } else { "no-cache" },
                "{uri} {host}"
            );
            assert_eq!(
                headers.contains_key(header::CONTENT_SECURITY_POLICY),
                !is_api,
                "{uri} {host}"
            );
        }
    }

    #[tokio::test]
    async fn an_api_response_is_kept_only_as_its_handler_says() {
        let app = Router::new()
            .route("/api/plain", get(|| async { "x" }))
            .route(
                "/api/file",
                get(|| async { ([(header::CACHE_CONTROL, "private, max-age=60")], "x") }),
            )
            .layer(middleware::from_fn_with_state(None, security_headers));
        for (uri, cache) in [
            ("/api/plain", "no-store"),
            ("/api/file", "private, max-age=60"),
        ] {
            let (_, headers, _) = send_with(&app, Method::GET, uri, HOST, &[], None).await;
            assert_eq!(headers[header::CACHE_CONTROL], cache, "{uri}");
        }
    }

    #[tokio::test]
    async fn ui_files_go_out_precompressed_and_only_assets_are_kept_for_good() {
        let web = tempfile::tempdir().unwrap();
        std::fs::create_dir(web.path().join("assets")).unwrap();
        for (name, body) in [
            ("index.html", "<script>1</script>"),
            ("index.html.br", "index, as brotli"),
            ("assets/app-1a2b.js", "plain js"),
            ("assets/app-1a2b.js.br", "js, as brotli"),
            ("assets/app-1a2b.js.gz", "js, as gzip"),
        ] {
            std::fs::write(web.path().join(name), body).unwrap();
        }
        let app = router(test_state(), Some(web.path())).unwrap();
        let get = |uri: &'static str, headers: Vec<(&'static str, String)>| {
            let app = app.clone();
            async move {
                let headers: Vec<_> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
                send_with(&app, Method::GET, uri, HOST, &headers, None).await
            }
        };
        let accepting = |encodings: &str| vec![("accept-encoding", encodings.to_owned())];

        let (status, headers, body) = get("/assets/app-1a2b.js", accepting("gzip, br")).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "js, as brotli"));
        assert_eq!(headers[header::CONTENT_ENCODING], "br");
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        assert_eq!(headers[header::VARY], "accept-encoding");
        assert_eq!(
            headers[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        let (_, headers, body) = get("/assets/app-1a2b.js", accepting("gzip")).await;
        assert_eq!(body, "js, as gzip");
        assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
        let (_, headers, body) = get("/assets/app-1a2b.js", vec![]).await;
        assert_eq!(body, "plain js");
        assert!(!headers.contains_key(header::CONTENT_ENCODING));

        // A missing asset isn't index.html, which a browser would then keep for a year.
        let (status, headers, _) = get("/assets/gone-9z.js", accepting("br")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");

        // index.html, at / and at a client route, is checked on every load: 304 while unchanged.
        for uri in ["/", "/chat"] {
            let (status, headers, body) = get(uri, accepting("br")).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::OK, "index, as brotli"),
                "{uri}"
            );
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache", "{uri}");
            let etag = headers[header::ETAG].to_str().unwrap().to_owned();
            let mut again = accepting("br");
            again.push(("if-none-match", etag));
            let (status, _, body) = get(uri, again).await;
            assert_eq!(
                (status, body.as_str()),
                (StatusCode::NOT_MODIFIED, ""),
                "{uri}"
            );
        }
    }

    // --- provider keys ---------------------------------------------------------------------

    const API_KEY_SLOT: &str = "/api/providers/keys/OPENROUTER_API_KEY";

    fn api_key_info(listing: &Value) -> &Value {
        &listing[0]["keys"][0]
    }

    #[tokio::test]
    async fn providers_list_each_key_with_its_source_and_never_the_key() {
        let app = signed_in_over(
            router(
                test_state_with_env(&[("OPENROUTER_API_KEY", "sk-env-secret-1234")]),
                None,
            )
            .unwrap(),
        )
        .await;
        let (status, body) = send(&app, Method::GET, "/api/providers", HOST, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("secret"), "{body}");
        let listing = json_of(&body);
        assert_eq!(listing[0]["id"], "openrouter");
        assert_eq!(listing[0]["label"], "OpenRouter");
        let api = api_key_info(&listing);
        assert_eq!(api["name"], "OPENROUTER_API_KEY");
        assert_eq!(api["source"], "environment");
        assert_eq!(api["last4"], "1234");
        assert_eq!(api["in_environment"], true);
        let management = &listing[0]["keys"][1];
        assert_eq!(management["name"], "OPENROUTER_MANAGEMENT_KEY");
        assert_eq!(management["source"], "missing");
        assert_eq!(management["last4"], Value::Null);
        assert_eq!(management["in_environment"], false);
        assert!(api["used_for"].as_str().unwrap().len() > 5);
    }

    #[tokio::test]
    async fn saving_a_key_overrides_the_environment_and_removing_it_falls_back() {
        let app = signed_in_over(
            router(
                test_state_with_env(&[("OPENROUTER_API_KEY", "sk-env-secret-1234")]),
                None,
            )
            .unwrap(),
        )
        .await;
        let key = "  sk-saved-secret-9876\n";
        let (status, body) = send(
            &app,
            Method::PUT,
            API_KEY_SLOT,
            HOST,
            Some(json!({ "key": key })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("secret"), "{body}");
        let saved = json_of(&body);
        assert_eq!(saved["name"], "OPENROUTER_API_KEY");
        assert_eq!(saved["source"], "saved");
        assert_eq!(saved["last4"], "9876");
        assert_eq!(saved["in_environment"], true);

        let (_, body) = send(&app, Method::GET, "/api/providers", HOST, None).await;
        assert!(!body.contains("secret"), "{body}");
        assert_eq!(api_key_info(&json_of(&body))["source"], "saved");

        let (status, body) = send(&app, Method::DELETE, API_KEY_SLOT, HOST, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("secret"), "{body}");
        let removed = json_of(&body);
        assert_eq!(removed["source"], "environment");
        assert_eq!(removed["last4"], "1234");
        // Removing again is fine: nothing is saved, the environment still applies.
        let (status, _) = send(&app, Method::DELETE, API_KEY_SLOT, HOST, None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_services_key_is_listed_after_the_providers_saved_and_removed_as_theirs() {
        let state = test_state_with_env(&[("TAVILY_API_KEY", "tvly-env-secret-1234")]);
        let inference = Arc::clone(&state.inference);
        let keys = inference.keys();
        let app = signed_in_over(router(state, None).unwrap()).await;
        let (status, body) = send(&app, Method::GET, "/api/providers/services", HOST, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listing = json_of(&body);
        assert_eq!(
            (&listing[0]["id"], &listing[0]["label"]),
            (&json!("tavily"), &json!("Tavily"))
        );
        let slot = &listing[0]["keys"][0];
        assert_eq!(
            (&slot["name"], &slot["source"]),
            (&json!("TAVILY_API_KEY"), &json!("environment"))
        );
        let (_, body) = send(&app, Method::GET, "/api/providers", HOST, None).await;
        assert!(!body.contains("TAVILY"), "not a model provider: {body}");

        let path = "/api/providers/keys/TAVILY_API_KEY";
        let saved = json!({ "key": "tvly-saved-secret-9876" });
        let (status, body) = send(&app, Method::PUT, path, HOST, Some(saved)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("secret"), "{body}");
        assert_eq!(json_of(&body)["last4"], "9876");
        assert_eq!(
            keys.get(crate::teams::Team::FIRST, providers::TAVILY_KEY_VAR)
                .unwrap()
                .expose(),
            "tvly-saved-secret-9876"
        );
        // Read back from the database as a restart would: its slot is known.
        keys.reload().await.unwrap();
        assert!(
            keys.get(crate::teams::Team::FIRST, providers::TAVILY_KEY_VAR)
                .is_some()
        );
        let (status, body) = send(&app, Method::DELETE, path, HOST, None).await;
        assert_eq!(
            (status, json_of(&body)["source"].clone()),
            (StatusCode::OK, json!("environment"))
        );
    }

    #[tokio::test]
    async fn a_saved_key_is_stored_sealed_not_as_written() {
        let state = test_state();
        let db = state.db.clone();
        let app = signed_in_over(router(state, None).unwrap()).await;
        let (status, _) = send(
            &app,
            Method::PUT,
            API_KEY_SLOT,
            HOST,
            Some(json!({ "key": "sk-saved-plain-text-9876" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let sealed: Vec<u8> = db
            .call(|conn| conn.query_row("SELECT sealed FROM provider_keys", [], |row| row.get(0)))
            .await
            .unwrap();
        assert!(
            !sealed
                .windows(b"plain-text".len())
                .any(|window| window == b"plain-text")
        );
    }

    #[tokio::test]
    async fn provider_key_requests_are_refused_cleanly_and_never_echo_the_key() {
        let app = signed_in().await;
        // Unknown slots are 404, for both methods.
        for (method, body) in [
            (Method::PUT, Some(json!({ "key": "sk-whatever-secret" }))),
            (Method::DELETE, None),
        ] {
            let (status, reply) =
                send(&app, method, "/api/providers/keys/NOPE_KEY", HOST, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
            assert!(!reply.contains("secret"), "{reply}");
        }
        let too_long = "k".repeat(1_001);
        for key in [
            "",
            "   ",
            "has a space-secret",
            "tab\tsecret",
            "nul\u{0}secret",
            too_long.as_str(),
        ] {
            let (status, reply) = send(
                &app,
                Method::PUT,
                API_KEY_SLOT,
                HOST,
                Some(json!({ "key": key })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{key:?}");
            assert!(json_of(&reply)["error"].is_string());
            assert!(!reply.contains("secret"), "{reply}");
        }
        // A misspelled field is refused, not ignored.
        let (status, _) = send(
            &app,
            Method::PUT,
            API_KEY_SLOT,
            HOST,
            Some(json!({ "key": "sk-ok-12345678", "extra": 1 })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // Nothing was saved by any of it.
        let (_, body) = send(&app, Method::GET, "/api/providers", HOST, None).await;
        assert_eq!(api_key_info(&json_of(&body))["source"], "missing");
    }

    #[tokio::test]
    async fn provider_routes_need_a_login() {
        let app = api_only();
        for (method, uri) in [
            (Method::GET, "/api/providers"),
            (Method::PUT, API_KEY_SLOT),
            (Method::DELETE, API_KEY_SLOT),
        ] {
            let (status, _) = send(
                &app,
                method,
                uri,
                HOST,
                Some(json!({ "key": "sk-x-12345678" })),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    #[tokio::test]
    async fn a_machine_joins_once_and_links_with_its_token_alone() {
        use director_machine::folders::SharedFolder;
        use director_machine::lock::LockState;
        use director_machine::protocol::{FromMachine, Op, Reply, ToMachine};
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let state = test_state();
        let db = state.db.clone();
        // No cookie layer: the owner's requests carry the login, a machine's never do.
        let app = router(state, None).unwrap();
        // Served on a real socket too: a link is a WebSocket, which needs a connection to upgrade.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, app.clone()).into_future());
        let cookie = sign_up_as(&app, EMAIL).await;
        async fn as_owner(
            app: &Router,
            cookie: &str,
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let (status, _, body) =
                send_with(app, method, uri, HOST, &[("cookie", cookie)], body).await;
            (status, body)
        }
        async fn as_machine(
            app: &Router,
            headers: &[(&str, &str)],
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let (status, _, body) = send_with(app, method, uri, HOST, headers, body).await;
            (status, body)
        }
        async fn new_code(app: &Router, cookie: &str) -> String {
            let uri = "/api/machines/join-codes";
            let (status, body) = as_owner(app, cookie, Method::POST, uri, None).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            json_of(&body)["code"].as_str().unwrap().to_owned()
        }
        async fn join(app: &Router, code: &str) -> (StatusCode, String) {
            let input = json!({ "code": code, "name": " Laptop ", "os": "linux" });
            as_machine(app, &[], Method::POST, "/api/machines/join", Some(input)).await
        }
        async fn listed(app: &Router, cookie: &str) -> Value {
            let (status, body) = as_owner(app, cookie, Method::GET, "/api/machines", None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            json_of(&body)["machines"].clone()
        }

        // A join code works once, with no login, and gives the machine a token the server
        // keeps only hashed.
        let code = new_code(&app, &cookie).await;
        let (status, body) = join(&app, &code).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let joined = json_of(&body);
        let id = joined["machine_id"].as_i64().unwrap();
        let token = joined["token"].as_str().unwrap().to_owned();
        assert_eq!(
            join(&app, &code).await.0,
            StatusCode::UNAUTHORIZED,
            "used up"
        );
        let stored: String = db
            .call(|conn| conn.query_row("SELECT token_hash FROM machines", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(stored, auth::hash_token(&token));
        // An expired code is refused too.
        let late = new_code(&app, &cookie).await;
        db.call(|conn| {
            conn.execute(
                "UPDATE machine_join_codes SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        assert_eq!(
            join(&app, &late).await.0,
            StatusCode::UNAUTHORIZED,
            "expired"
        );

        // A link takes the machine's token and nothing else, checked before any upgrade: not a
        // login, not a wrong token.
        let bearer = format!("Bearer {token}");
        let wrong = format!("Bearer {}", "ab".repeat(32));
        let machine = [("authorization", bearer.as_str())];
        let open = |headers: Vec<(&'static str, String)>| async move {
            let mut request = format!("ws://{addr}/api/machine/link")
                .into_client_request()
                .unwrap();
            for (name, value) in headers {
                request.headers_mut().insert(name, value.parse().unwrap());
            }
            tokio_tungstenite::connect_async(request).await
        };
        for headers in [
            vec![],
            vec![("authorization", wrong.clone())],
            vec![("cookie", cookie.clone())],
        ] {
            match open(headers.clone()).await {
                Err(tungstenite::Error::Http(response)) => {
                    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{headers:?}");
                }
                other => panic!("{headers:?}: {:?}", other.map(|(_, response)| response)),
            }
        }
        // And its token opens nothing an owner's login does.
        let (status, _) = as_machine(&app, &machine, Method::GET, "/api/machines", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Its owner's passkeys, for its lock, take its token, and a login opens nothing there.
        let passkeys = "/api/machine/passkeys";
        let (status, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!((status, json_of(&body)), (StatusCode::OK, json!([])));
        let soft = add_passkey(&app, &cookie).await;
        let (status, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let pins = json_of(&body);
        assert_eq!(pins[0]["name"], "Soft");
        let pinned: director_machine::lock::AccountPasskey =
            serde_json::from_value(pins[0].clone()).unwrap();
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pinned.passkey.cred_id()),
            soft.id()
        );
        // A passkey still waiting isn't pinned.
        db.call(|conn| {
            conn.execute(
                "INSERT INTO passkeys (user_id, name, credential_id, passkey, waiting_since)
                 VALUES (1, 'Waiting', x'09', '{}', '2026-01-01T00:00:00.000Z')",
                [],
            )
        })
        .await
        .unwrap();
        let (_, body) = as_machine(&app, &machine, Method::GET, passkeys, None).await;
        assert_eq!(json_of(&body).as_array().unwrap().len(), 1, "{body}");
        let (status, _) = as_owner(&app, &cookie, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let wrong = [("authorization", wrong.as_str())];
        let (status, _) = as_machine(&app, &wrong, Method::GET, passkeys, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Linked, it is online, and the folder menu's request reaches it and comes back with its
        // answer.
        let (mut link, _) = open(vec![("authorization", bearer.clone())]).await.unwrap();
        // Online once it has said what it offers, as its first message.
        let home = SharedFolder {
            path: "/home/ann".to_owned(),
            whole_drive: false,
        };
        let hello = serde_json::to_string(&FromMachine::Hello {
            models: None,
            shares: vec![
                home.clone(),
                SharedFolder {
                    path: "/".to_owned(),
                    whole_drive: true,
                },
            ],
            lock: LockState::Off,
            build: Some(director_machine::protocol::Build {
                target: "linux-x86_64".to_owned(),
                sha256: "ab".repeat(32),
            }),
        })
        .unwrap();
        assert_eq!(listed(&app, &cookie).await[0]["program"], json!(null));
        link.send(tungstenite::Message::text(hello)).await.unwrap();
        for _ in 0..500 {
            if listed(&app, &cookie).await[0]["online"] == true {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // This server offers no builds, so there's nothing to compare its program with.
        assert_eq!(listed(&app, &cookie).await[0]["program"], "no_build");
        // Its owner sees what it shares, whole drives tagged, and what it shares after a change.
        assert_eq!(
            listed(&app, &cookie).await[0]["shares"],
            json!([{ "path": "/home/ann", "whole_drive": false },
                   { "path": "/", "whole_drive": true }])
        );
        let changed = serde_json::to_string(&FromMachine::Changed {
            shares: vec![home],
            lock: LockState::Off,
        })
        .unwrap();
        link.send(tungstenite::Message::text(changed))
            .await
            .unwrap();
        for _ in 0..500 {
            if listed(&app, &cookie).await[0]["shares"]
                .as_array()
                .unwrap()
                .len()
                == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            listed(&app, &cookie).await[0]["shares"],
            json!([{ "path": "/home/ann", "whole_drive": false }])
        );
        let listing = tokio::spawn({
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let uri = format!("/api/machines/{id}/folders?path=%2Fw");
                as_owner(&app, &cookie, Method::GET, &uri, None).await
            }
        });
        let request = loop {
            match link.next().await.unwrap().unwrap() {
                tungstenite::Message::Text(text) => match serde_json::from_str(&text).unwrap() {
                    ToMachine::Request(request) => break request,
                    other => panic!("{other:?}"),
                },
                tungstenite::Message::Ping(_) | tungstenite::Message::Pong(_) => {}
                other => panic!("{other:?}"),
            }
        };
        assert!(
            matches!(&request.op, Op::ListFolder { path: Some(p) } if p == "/w"),
            "{request:?}"
        );
        let reply = |id: u64| {
            let reply: Reply = serde_json::from_value(json!({ "id": id, "answer": "folders",
                "value": { "Ok": { "path": "/w", "folders": ["src"], "truncated": false } } }))
            .unwrap();
            let json = serde_json::to_string(&FromMachine::Reply(reply)).unwrap();
            tungstenite::Message::text(json)
        };
        // An answer to a request the machine wasn't sent is skipped, and the link stays open.
        link.send(reply(request.id + 1)).await.unwrap();
        link.send(reply(request.id)).await.unwrap();
        let (status, body) = listing.await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(json_of(&body)["folders"], json!(["src"]));

        // Its owner sees it online and can rename it.
        let uri = format!("/api/machines/{id}");
        let rename = json!({ "name": "Work laptop" });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(rename)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let listed_now = listed(&app, &cookie).await;
        assert_eq!(
            (
                &listed_now[0]["name"],
                &listed_now[0]["os"],
                &listed_now[0]["online"]
            ),
            (&json!("Work laptop"), &json!("linux"), &json!(true))
        );
        // And say what it's for, its name left as it is: trimmed, at most 500 characters.
        let about = json!({ "about": "  Builds and GPU work.  " });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(about)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&json_of(&body)["name"], &json_of(&body)["about"]),
            (&json!("Work laptop"), &json!("Builds and GPU work."))
        );
        let long = json!({ "about": "x".repeat(501) });
        let (status, body) = as_owner(&app, &cookie, Method::PATCH, &uri, Some(long)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            listed(&app, &cookie).await[0]["about"],
            "Builds and GPU work."
        );

        // Someone else's machine is a 404 on every route, the About included. They have a chat whose model runs on
        // it, and one whose model runs on this one, as a teammate's can.
        let (theirs, on_theirs, on_mine): (i64, i64, i64) = db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (99, 'b@x', 'B', 'x')",
                    [],
                )?;
                let home = crate::teams::ensure_personal(conn, UserId(99), false)?.id;
                let theirs = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash) VALUES (99, 'Theirs', 'linux', 'h')
                     RETURNING id",
                    [],
                    |r| r.get(0),
                )?;
                let chat = |machine: i64| {
                    conn.query_row(
                        "INSERT INTO chat_sessions
                             (title, model, provider, model_machine_id, user_id, team_id)
                         VALUES ('c', 'qwen3:8b', 'machine', ?1, 99, ?2) RETURNING id",
                        [machine, home],
                        |r| r.get(0),
                    )
                };
                Ok((theirs, chat(theirs)?, chat(id)?))
            })
            .await
            .unwrap();
        let model_machine = |chat: i64| {
            let db = db.clone();
            async move {
                db.call(move |conn| {
                    conn.query_row(
                        "SELECT provider, model_machine_id FROM chat_sessions WHERE id = ?1",
                        [chat],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)),
                    )
                })
                .await
                .unwrap()
            }
        };
        for (method, uri) in [
            (Method::GET, format!("/api/machines/{theirs}/folders")),
            (Method::PATCH, format!("/api/machines/{theirs}")),
            (Method::DELETE, format!("/api/machines/{theirs}")),
        ] {
            let body = json!({ "name": "Mine now" });
            let (status, _) = as_owner(&app, &cookie, method.clone(), &uri, Some(body)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
        }
        let about = json!({ "about": "Mine now." });
        let uri_theirs = format!("/api/machines/{theirs}");
        let (status, _) = as_owner(&app, &cookie, Method::PATCH, &uri_theirs, Some(about)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            model_machine(on_theirs).await,
            ("machine".to_owned(), Some(theirs)),
            "a refused removal changes no chat"
        );

        // Removed, its link is closed and its token stops working at once. Every chat whose model
        // ran on it, whoever's, keeps its provider and needs another model.
        let (status, body) = as_owner(&app, &cookie, Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        assert_eq!(model_machine(on_mine).await, ("machine".to_owned(), None));
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match link.next().await {
                    Some(Ok(tungstenite::Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        });
        closed.await.expect("the link is closed");
        match open(vec![("authorization", bearer.clone())]).await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
            other => panic!("{:?}", other.map(|(_, response)| response)),
        }
        assert_eq!(listed(&app, &cookie).await, json!([]));
    }

    /// A machine's models are listed to its owner alone: free, each with the window the machine's
    /// owner stated, and without ids a session couldn't store. Offline, or linked with no model
    /// server, it is a 503.
    #[tokio::test]
    async fn a_machines_models_are_listed_free_with_its_window_to_its_owner_alone() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{FakeEndpoint, Reply as Scripted};

        let list = json!({ "data": [{ "id": "qwen3:8b" }, { "id": "not an id" }] });
        let fake = FakeEndpoint::start(vec![Scripted::json(200, list)]).await;
        let state = test_state();
        let (db, machines) = (state.db.clone(), Arc::clone(&state.machines));
        let app = router(state, None).unwrap();
        let cookie = sign_up_as(&app, EMAIL).await;
        let (mine, bare, theirs) = db
            .call(|conn| {
                let me: i64 =
                    conn.query_row("SELECT id FROM users WHERE email = ?1", [EMAIL], |r| r.get(0))?;
                conn.execute(
                    "INSERT INTO users (id, email, name, password_hash) VALUES (99, 'b@x', 'B', 'x')",
                    [],
                )?;
                let add = |user: i64, name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![user, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add(me, "gufo")?, add(me, "Laptop")?, add(99, "Theirs")?))
            })
            .await
            .unwrap();
        let get = |id: i64| {
            let (app, cookie) = (app.clone(), cookie.clone());
            async move {
                let uri = format!("/api/machines/{id}/models");
                let (status, _, body) =
                    send_with(&app, Method::GET, &uri, HOST, &[("cookie", &cookie)], None).await;
                (status, json_of(&body))
            }
        };

        let (status, body) = get(mine).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("gufo is offline"),
            "{body}"
        );
        assert_eq!(get(theirs).await.0, StatusCode::NOT_FOUND);

        let root = tempfile::tempdir().unwrap();
        let shared = || Shared::new(dunce::canonicalize(root.path()).unwrap(), Roots::All);
        let server = Arc::new(ModelServer::new(
            fake.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = [
            tokio::spawn({
                let (machines, shared) = (Arc::clone(&machines), shared());
                async move {
                    machines
                        .serve_in_process(mine, shared, Some((server, offered)), None)
                        .await;
                }
            }),
            tokio::spawn({
                let (machines, shared) = (Arc::clone(&machines), shared());
                async move { machines.serve_in_process(bare, shared, None, None).await }
            }),
        ];
        while !(machines.is_online(mine) && machines.is_online(bare)) {
            tokio::task::yield_now().await;
        }
        // The list says which offer models.
        let (_, _, listed) = send_with(
            &app,
            Method::GET,
            "/api/machines",
            HOST,
            &[("cookie", &cookie)],
            None,
        )
        .await;
        let offering: Vec<(String, bool)> = json_of(&listed)["machines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["name"].as_str().unwrap().to_owned(),
                    m["offers_models"] == true,
                )
            })
            .collect();
        assert_eq!(
            offering,
            [("gufo".to_owned(), true), ("Laptop".to_owned(), false)]
        );
        let (status, body) = get(mine).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let models = body["models"].as_array().unwrap();
        assert_eq!(models.len(), 1, "{body}");
        assert_eq!(
            (&models[0]["id"], &models[0]["context_length"]),
            (&json!("qwen3:8b"), &json!(32_768))
        );
        assert!(models[0]["prices"].is_object(), "{body}");
        let (status, body) = get(bare).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("offers no models"),
            "{body}"
        );
        for task in serving {
            task.abort();
        }
    }

    /// A machine's owner shares its models with a team of an org; its owner or the team's
    /// managers stop sharing, and nobody else does either.
    #[tokio::test]
    async fn a_machines_owner_shares_its_models_and_the_owner_or_the_teams_managers_stop() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        let ada_home = team_id(&orgs[0], "Personal");
        let (gufo, bobs) = db
            .call(move |conn| {
                let add = |user: i64, name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![user, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add(1, "gufo")?, add(bob_id, "box")?))
            })
            .await
            .unwrap();
        let share = |cookie: &str, method: Method, machine: i64, team: i64| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            let uri = format!("/api/machines/{machine}/model-teams/{team}");
            async move { as_account(&app, &cookie, method, &uri, None).await.0 }
        };
        let model_teams = |cookie: &str| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            async move {
                let (_, list) = as_account(&app, &cookie, Method::GET, "/api/machines", None).await;
                list["machines"][0]["model_teams"].clone()
            }
        };

        // Only its owner shares it, with a team of an org they may use.
        assert_eq!(
            share(&bob, Method::PUT, gufo, everyone).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            share(&ada, Method::PUT, gufo, 9_999).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            share(&ada, Method::PUT, gufo, ada_home).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            share(&bob, Method::PUT, bobs, ada_home).await,
            StatusCode::NOT_FOUND
        );
        for _ in 0..2 {
            assert_eq!(
                share(&ada, Method::PUT, gufo, everyone).await,
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(model_teams(&ada).await, json!([everyone]));

        // A member of the team who doesn't manage it can't stop it; a stranger to both sees
        // neither.
        assert_eq!(
            share(&bob, Method::DELETE, gufo, everyone).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            share(&bob, Method::DELETE, gufo, ada_home).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(model_teams(&ada).await, json!([everyone]));
        // The team's manager stops a member's share, and the owner their own.
        assert_eq!(
            share(&bob, Method::PUT, bobs, backend).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(model_teams(&bob).await, json!([backend]));
        assert_eq!(
            share(&ada, Method::DELETE, bobs, backend).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(model_teams(&bob).await, json!([]));
        for _ in 0..2 {
            assert_eq!(
                share(&ada, Method::DELETE, gufo, everyone).await,
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(model_teams(&ada).await, json!([]));
    }

    /// A team's members see the machines shared with it, by name and owner and nothing else of
    /// them, and list a shared machine's models for that team alone, while it is shared.
    #[tokio::test]
    async fn a_teams_members_see_the_machines_shared_with_it_and_their_models_there() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{FakeEndpoint, Reply as Scripted};

        let list = || Scripted::json(200, json!({ "data": [{ "id": "qwen3:8b" }] }));
        let fake = FakeEndpoint::start(vec![list(), list()]).await;
        let state = test_state();
        let (db, machines) = (state.db.clone(), Arc::clone(&state.machines));
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, _, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        let ada_home = team_id(&orgs[0], "Personal");
        let gufo: i64 = db
            .call(|conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (1, 'gufo', 'linux', 'gufo') RETURNING id",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let shared = Shared::new(dunce::canonicalize(root.path()).unwrap(), Roots::All);
        let server = Arc::new(ModelServer::new(
            fake.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move {
                machines
                    .serve_in_process(gufo, shared, Some((server, offered)), None)
                    .await;
            }
        });
        while !machines.is_online(gufo) {
            tokio::task::yield_now().await;
        }
        let get = |cookie: &str, uri: String| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            async move { as_account(&app, &cookie, Method::GET, &uri, None).await }
        };
        let team_machines = |team: i64| format!("/api/teams/{team}/machines");
        let models = |team: Option<i64>| match team {
            Some(team) => format!("/api/machines/{gufo}/models?team={team}"),
            None => format!("/api/machines/{gufo}/models"),
        };

        // Not shared yet: Bob sees no machine, nor its models.
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, models(Some(everyone))).await.0,
            StatusCode::NOT_FOUND
        );
        let share = format!("/api/machines/{gufo}/model-teams/{everyone}");
        let (status, _) = as_account(&app, &ada, Method::PUT, &share, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Shared with Everyone: its name, its owner, and whether it serves; nothing else of it.
        let shared_one = |mine: bool| {
            json!([{ "id": gufo, "name": "gufo", "owner": "Ada", "mine": mine,
                     "online": true, "offers_models": true }])
        };
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, shared_one(false))
        );
        assert_eq!(
            get(&ada, team_machines(everyone)).await,
            (StatusCode::OK, shared_one(true))
        );
        assert_eq!(
            get(&bob, team_machines(backend)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, team_machines(ada_home)).await.0,
            StatusCode::NOT_FOUND
        );
        // Its models, for Everyone alone: not for Bob's personal team, nor Backend.
        let (status, body) = get(&bob, models(Some(everyone))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["models"][0]["id"], "qwen3:8b");
        assert_eq!(get(&bob, models(None)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            get(&bob, models(Some(backend))).await.0,
            StatusCode::NOT_FOUND
        );
        // Its owner's own, in any team.
        let (status, body) = get(&ada, models(None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Unshared, it's gone from Everyone's list and its models with it.
        let (status, _) = as_account(&app, &ada, Method::DELETE, &share, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, models(Some(everyone))).await.0,
            StatusCode::NOT_FOUND
        );
        serving.abort();
    }

    /// Two accounts that share no org: the operator signed up, and another with a team of its
    /// own (made here directly; an invite would put it in one of the operator's orgs). Whatever the other account asks, it sees nothing of the
    /// operator's chats, keys or machines, can change none of them, and spends none of
    /// the deployment's keys, nor uses the server's own model server.
    #[tokio::test]
    async fn another_account_sees_and_spends_nothing_of_the_operators() {
        let state = test_state_with_env(&[
            ("OPENROUTER_API_KEY", "sk-env-inference-1234"),
            ("OPENROUTER_MANAGEMENT_KEY", "sk-env-management-1234"),
        ]);
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let operator = sign_up_as(&app, EMAIL).await;
        let other_token = "cd".repeat(32);
        let other = format!("director_login={other_token}");
        let (session, machine, bob) = db
            .call(move |conn| {
                let operator = UserId(1);
                let session = crate::sessions::create(
                    conn,
                    crate::sessions::tests::owner(conn, operator),
                    "the operator's",
                    "test/model",
                    &Default::default(),
                    "openrouter",
                    Default::default(),
                )?;
                let machine: i64 = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (1, 'Studio', 'linux', 'h') RETURNING id",
                    [],
                    |r| r.get(0),
                )?;
                let bob = crate::sessions::tests::insert_user(conn, "bob@example.com");
                conn.execute(
                    "INSERT INTO logins (user_id, token_hash, expires_at)
                     VALUES (?1, ?2, '9999-01-01T00:00:00.000Z')",
                    rusqlite::params![bob.0, auth::hash_token(&other_token)],
                )?;
                Ok((session.id, machine, bob))
            })
            .await
            .unwrap();
        async fn as_user(
            app: &Router,
            cookie: &str,
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let (status, _, body) =
                send_with(app, method, uri, HOST, &[("cookie", cookie)], body).await;
            (status, body)
        }
        let saved_key = "/api/providers/keys/OPENAI_API_KEY";
        let (status, _) = as_user(
            &app,
            &operator,
            Method::PUT,
            saved_key,
            Some(json!({ "key": "sk-operator-saved-5678" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Every route that names the operator's chat or machine is a 404 to the other account.
        for (method, uri, body) in [
            (Method::GET, format!("/api/sessions/{session}"), None),
            (
                Method::PATCH,
                format!("/api/sessions/{session}"),
                Some(json!({ "model": "x/y" })),
            ),
            (
                Method::POST,
                format!("/api/sessions/{session}/messages"),
                Some(json!({ "text": "hi" })),
            ),
            (
                Method::POST,
                format!("/api/sessions/{session}/branch"),
                Some(json!({ "entry_id": 1 })),
            ),
            (
                Method::POST,
                format!("/api/sessions/{session}/decision"),
                Some(json!({ "call_id": "a", "allow": false })),
            ),
            (
                Method::POST,
                format!("/api/sessions/{session}/stop"),
                Some(json!({})),
            ),
            (
                Method::GET,
                format!("/api/sessions/{session}/context"),
                None,
            ),
            (Method::GET, format!("/api/sessions/{session}/events"), None),
            (
                Method::GET,
                format!("/api/machines/{machine}/folders"),
                None,
            ),
            (
                Method::PATCH,
                format!("/api/machines/{machine}"),
                Some(json!({ "name": "Mine" })),
            ),
            (Method::DELETE, format!("/api/machines/{machine}"), None),
        ] {
            let (status, reply) = as_user(&app, &other, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {reply}");
        }
        // Its lists hold none of the operator's things, and This computer isn't offered to it.
        let (status, reply) = as_user(&app, &other, Method::GET, "/api/sessions", None).await;
        assert_eq!((status, reply.as_str()), (StatusCode::OK, "[]"));
        let (status, reply) = as_user(&app, &other, Method::GET, "/api/machines", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            json_of(&reply),
            json!({ "this_computer": false, "machines": [], "downloads": [] })
        );
        // Its keys are its own: the operator's saved key and the deployment's keys don't show,
        // not even as being in the environment.
        let (_, reply) = as_user(&app, &other, Method::GET, "/api/providers", None).await;
        assert!(
            !reply.contains("1234") && !reply.contains("5678"),
            "{reply}"
        );
        let listing = json_of(&reply);
        for provider in listing.as_array().unwrap() {
            for key in provider["keys"].as_array().unwrap() {
                assert_eq!(key["source"], "missing", "{key}");
                assert_eq!(key["in_environment"], false, "{key}");
            }
        }
        // Nor the server's own model server: it isn't listed, and no chat starts on it or moves
        // to it.
        let ids: Vec<&Value> = listing
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["id"])
            .collect();
        assert_eq!(
            ids,
            [&json!("openrouter"), &json!("anthropic"), &json!("openai")]
        );
        let on_ollama = json!({
            "text": "hi",
            "provider": "ollama", "model": "llama3.2:3b",
        });
        let (status, reply) =
            as_user(&app, &other, Method::POST, "/api/sessions", Some(on_ollama)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
        assert!(reply.contains("for the server owner's teams"), "{reply}");
        let theirs = db
            .call(move |conn| {
                let owner = crate::sessions::tests::owner(conn, bob);
                let settings = Default::default();
                crate::sessions::create(
                    conn,
                    owner,
                    "its",
                    "gpt-5.4-nano",
                    &settings,
                    "openai",
                    Default::default(),
                )
            })
            .await
            .unwrap()
            .id;
        let to_ollama = Some(json!({ "provider": "ollama", "model": "llama3.2:3b" }));
        let theirs_uri = format!("/api/sessions/{theirs}");
        let (status, reply) = as_user(&app, &other, Method::PATCH, &theirs_uri, to_ollama).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert!(reply.contains("for the server owner's teams"), "{reply}");
        // So it can't spend them: no chat on OpenRouter, and no OpenRouter account to read.
        let (status, reply) = as_user(
            &app,
            &other,
            Method::POST,
            "/api/sessions",
            Some(json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
        assert!(reply.contains("No OpenRouter API key"), "{reply}");
        let (status, _) = as_user(&app, &other, Method::GET, "/api/openrouter/balance", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        // The operator's balance is asked for with the deployment's key (and the address
        // nothing listens on fails it), so the key reached the operator alone.
        let (status, _) = as_user(
            &app,
            &operator,
            Method::GET,
            "/api/openrouter/balance",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        // Nor this computer's disk, which is the operator's alone.
        let (status, _) = as_user(&app, &other, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = as_user(&app, &operator, Method::GET, "/api/folders", None).await;
        assert_eq!(status, StatusCode::OK);

        // What it saves and makes is its own, and changes nothing of the operator's.
        let (status, _) = as_user(
            &app,
            &other,
            Method::PUT,
            saved_key,
            Some(json!({ "key": "sk-other-saved-9999" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Even with a key of its own, a chat of its can't use this computer's folders.
        let on_this_computer = json!({
            "text": "hi",
            "provider": "openai", "model": "gpt-5.4-nano",
            "folders": [std::env::temp_dir().to_str().unwrap()],
        });
        let (status, reply) = as_user(
            &app,
            &other,
            Method::POST,
            "/api/sessions",
            Some(on_this_computer),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert!(reply.contains("first account"), "{reply}");
        let (status, _) = as_user(&app, &other, Method::DELETE, saved_key, None).await;
        assert_eq!(status, StatusCode::OK);
        let (_, reply) = as_user(&app, &operator, Method::GET, "/api/providers", None).await;
        let openai = json_of(&reply)
            .as_array()
            .unwrap()
            .iter()
            .find(|provider| provider["id"] == "openai")
            .unwrap()["keys"][0]
            .clone();
        assert_eq!(
            (&openai["source"], &openai["last4"]),
            (&json!("saved"), &json!("5678"))
        );
        // The operator's team has the server's own model server.
        let listing = json_of(&reply);
        let ids: Vec<&Value> = listing
            .as_array()
            .unwrap()
            .iter()
            .map(|p| &p["id"])
            .collect();
        assert!(ids.contains(&&json!("ollama")), "{ids:?}");
        let (status, reply) = as_user(
            &app,
            &operator,
            Method::GET,
            &format!("/api/sessions/{session}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json_of(&reply)["session"]["model"], "test/model");
        let (_, reply) = as_user(&app, &operator, Method::GET, "/api/machines", None).await;
        let listed = json_of(&reply);
        assert_eq!(
            (&listed["this_computer"], &listed["machines"][0]["name"]),
            (&json!(true), &json!("Studio"))
        );
    }

    /// A request as the account whose login `cookie` is, and the reply as JSON (`Null` when empty).
    async fn as_account(
        app: &Router,
        cookie: &str,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let headers: &[(&str, &str)] = if cookie.is_empty() {
            &[]
        } else {
            &[("cookie", cookie)]
        };
        let (status, _, body) = send_with(app, method, uri, HOST, headers, body).await;
        let reply = if body.is_empty() {
            Value::Null
        } else {
            json_of(&body)
        };
        (status, reply)
    }

    /// Signs up with `invite`, as `name` <`email`>; the status, and the login cookie on success.
    async fn sign_up_invited(
        app: &Router,
        email: &str,
        invite: &str,
    ) -> (StatusCode, Value, String) {
        let (status, headers, body) = send_with(
            app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            &[],
            Some(json!({ "name": email, "email": email, "password": PASSWORD, "invite": invite })),
        )
        .await;
        let cookie = headers
            .get(header::SET_COOKIE)
            .map(|_| cookie_pair(&headers))
            .unwrap_or_default();
        (status, json_of(&body), cookie)
    }

    /// The org named `name` in a `GET /api/orgs` reply.
    fn org_named<'a>(orgs: &'a Value, name: &str) -> &'a Value {
        orgs.as_array()
            .unwrap()
            .iter()
            .find(|org| org["name"] == name)
            .unwrap_or_else(|| panic!("no org {name} in {orgs}"))
    }

    /// The id of the team named `name` in an org of a `GET /api/orgs` reply.
    fn team_id(org: &Value, name: &str) -> i64 {
        org["teams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|team| team["name"] == name)
            .unwrap_or_else(|| panic!("no team {name} in {org}"))["id"]
            .as_i64()
            .unwrap()
    }

    /// The operator makes org "Acme" with a second team, "Backend", and an invite to both for
    /// `role`; its id, its teams' ids (Everyone, Backend), and the invite's token.
    async fn acme_with_invite(app: &Router, operator: &str, role: &str) -> (i64, [i64; 2], String) {
        let (status, org) = as_account(
            app,
            operator,
            Method::POST,
            "/api/orgs",
            Some(json!({ "name": " Acme " })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{org}");
        let id = org["id"].as_i64().unwrap();
        let (status, _) = as_account(
            app,
            operator,
            Method::POST,
            &format!("/api/orgs/{id}/teams"),
            Some(json!({ "name": "Backend" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(app, operator, Method::GET, "/api/orgs", None).await;
        let acme = org_named(&orgs, "Acme");
        let teams = [team_id(acme, "Everyone"), team_id(acme, "Backend")];
        let (status, created) = as_account(
            app,
            operator,
            Method::POST,
            &format!("/api/orgs/{id}/invites"),
            Some(json!({ "role": role, "team_ids": [teams[1], teams[0], teams[1]] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        (id, teams, created["token"].as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn an_invite_link_brings_a_second_account_into_an_org_once() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;

        // The maker owns the new org and is in its first team.
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        assert_eq!(orgs[0]["personal"], true, "personal first: {orgs}");
        let org = org_named(&orgs, "Acme");
        assert_eq!(
            (&org["role"], &org["personal"]),
            (&json!("owner"), &json!(false))
        );
        assert_eq!(org["teams"][1]["members"], json!([1]), "{org}");
        // A team's name is its org's alone.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/teams"),
            Some(json!({ "name": "Backend" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Its holder sees what it offers before signing in, without a login.
        let lookup = json!({ "token": token });
        let (status, preview) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(lookup.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(
            preview,
            json!({
                "org": "Acme", "role": "member", "teams": ["Backend", "Everyone"],
                "invited_by": "Ada", "expires_at": preview["expires_at"],
            })
        );
        // Its admins see it, and never its token again.
        let (_, invites) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/orgs/{acme}/invites"),
            None,
        )
        .await;
        assert_eq!(invites[0]["team_ids"], json!([everyone, backend]));
        assert!(!invites.to_string().contains(&token));

        // Sign-up stays closed without an invite, and an invite doesn't take a used email.
        let (status, _) = send(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            Some(json!({ "name": "Bob", "email": "bob@example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, reply, _) = sign_up_invited(&app, EMAIL, &token).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");

        // With it, the new account joins the org, in the invite's teams, with the invite's role.
        let (status, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        assert_eq!(status, StatusCode::CREATED, "{user}");
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        assert_eq!(orgs.as_array().unwrap().len(), 2, "{orgs}");
        assert_eq!(orgs[0]["personal"], true);
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["role"], "member");
        let bob_id = user["id"].as_i64().unwrap();
        for team in org["teams"].as_array().unwrap() {
            assert!(
                team["members"].as_array().unwrap().contains(&json!(bob_id)),
                "{team}"
            );
        }
        // It isn't the operator.
        let operator: bool = db
            .call(move |conn| crate::teams::is_operator(conn, UserId(bob_id)))
            .await
            .unwrap();
        assert!(!operator);

        // Used, the invite is gone.
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(lookup.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = sign_up_invited(&app, "carol@example.com", &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, invites) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/orgs/{acme}/invites"),
            None,
        )
        .await;
        assert_eq!(invites, json!([]));

        // Accepting while already in the org is refused, and leaves the invite for someone else.
        let (status, created) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/invites"),
            Some(json!({ "role": "admin", "team_ids": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let second = json!({ "token": created["token"] });
        let (status, _) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/invites/accept",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Expired, it does nothing.
        db.call(|conn| {
            conn.execute(
                "UPDATE invites SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = sign_up_invited(
            &app,
            "carol@example.com",
            created["token"].as_str().unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A minute later, so this computer's ten public requests are back (`public_limit`): a
        // token that isn't one, and no login on accepting.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        tokio::time::resume();
        for token in ["", "not-a-token", &"ab".repeat(32)] {
            let (status, _) = as_account(
                &app,
                "",
                Method::POST,
                "/api/invites/lookup",
                Some(json!({ "token": token })),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token}");
        }
        let (status, _) =
            as_account(&app, "", Method::POST, "/api/invites/accept", Some(second)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_org_has_at_most_100_unused_invites_and_expired_ones_dont_count() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, _, _) = acme_with_invite(&app, &ada, "member").await;
        db.call(move |conn| {
            for n in 0..99 {
                conn.execute(
                    "INSERT INTO invites (org_id, role, token_hash, created_by, expires_at)
                     VALUES (?1, 'member', ?2, 1, '9999-01-01T00:00:00.000Z')",
                    rusqlite::params![acme, format!("hash {n}")],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let uri = format!("/api/orgs/{acme}/invites");
        let invite = || {
            as_account(
                &app,
                &ada,
                Method::POST,
                &uri,
                Some(json!({ "role": "member", "team_ids": [] })),
            )
        };
        let (status, reply) = invite().await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert!(reply.to_string().contains("100 unused"), "{reply}");
        db.call(|conn| {
            conn.execute(
                "UPDATE invites SET expires_at = '2000-01-01T00:00:00.000Z' WHERE token_hash = 'hash 0'",
                [],
            )
        })
        .await
        .unwrap();
        let (status, reply) = invite().await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }

    #[tokio::test]
    async fn roles_decide_who_changes_an_org_and_an_org_keeps_an_owner() {
        let app = api_only();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let ada_id = 1;
        let manage = |id: i64| -> Vec<(Method, String, Option<Value>)> {
            vec![
                (
                    Method::PATCH,
                    format!("/api/orgs/{acme}"),
                    Some(json!({ "name": "Mine" })),
                ),
                (
                    Method::POST,
                    format!("/api/orgs/{acme}/teams"),
                    Some(json!({ "name": "New" })),
                ),
                (
                    Method::POST,
                    format!("/api/orgs/{acme}/invites"),
                    Some(json!({ "role": "member", "team_ids": [] })),
                ),
                (Method::GET, format!("/api/orgs/{acme}/invites"), None),
                (
                    Method::PATCH,
                    format!("/api/teams/{backend}"),
                    Some(json!({ "name": "Ops" })),
                ),
                (Method::DELETE, format!("/api/teams/{backend}"), None),
                (
                    Method::PUT,
                    format!("/api/teams/{backend}/members/{id}"),
                    None,
                ),
                (
                    Method::DELETE,
                    format!("/api/teams/{everyone}/members/{id}"),
                    None,
                ),
                (
                    Method::PATCH,
                    format!("/api/orgs/{acme}/members/{id}"),
                    Some(json!({ "role": "member" })),
                ),
                (
                    Method::DELETE,
                    format!("/api/orgs/{acme}/members/{id}"),
                    None,
                ),
                (Method::DELETE, format!("/api/orgs/{acme}"), None),
            ]
        };

        // A member changes nothing of the org's, or of anyone else's place in it: an owner's
        // (Ada's) or another member's (Dave's).
        let (_, invite) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/invites"),
            Some(json!({ "role": "member", "team_ids": [everyone] })),
        )
        .await;
        let (_, dave, _) =
            sign_up_invited(&app, "dave@example.com", invite["token"].as_str().unwrap()).await;
        let dave_id = dave["id"].as_i64().unwrap();
        for target in [ada_id, dave_id] {
            for (method, uri, body) in manage(target) {
                let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {reply}");
            }
        }
        // An account outside it can't tell it exists.
        let (_, carol_user, carol) = {
            let (_, created) = as_account(
                &app,
                &ada,
                Method::POST,
                "/api/orgs",
                Some(json!({ "name": "Carol's way in" })),
            )
            .await;
            let (_, invite) = as_account(
                &app,
                &ada,
                Method::POST,
                &format!("/api/orgs/{}/invites", created["id"]),
                Some(json!({ "role": "member", "team_ids": [] })),
            )
            .await;
            sign_up_invited(&app, "carol@example.com", invite["token"].as_str().unwrap()).await
        };
        for (method, uri, body) in manage(bob_id) {
            let (status, reply) = as_account(&app, &carol, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {reply}");
        }
        let (status, _) = as_account(
            &app,
            &carol,
            Method::POST,
            "/api/invites/accept",
            Some(json!({ "token": token })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the invite was used");

        // A member can leave a team.
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["teams"][0]["name"], "Backend");
        assert_eq!(org["teams"][0]["members"], json!([]));

        // An admin manages members and teams, but not owners.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &format!("/api/orgs/{acme}/members/{bob_id}"),
            Some(json!({ "role": "admin" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PUT,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{bob_id}"),
                Some(json!({ "role": "owner" })),
            ),
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                Some(json!({ "role": "member" })),
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                None,
            ),
            (Method::DELETE, format!("/api/orgs/{acme}"), None),
        ] {
            let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {reply}");
        }
        // An account must be in the org to join one of its teams. An invite can't make an owner,
        // nor join a team of another org (team 1 is Ada's personal one).
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PUT,
            &format!("/api/teams/{backend}/members/{}", carol_user["id"]),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for body in [
            json!({ "role": "owner", "team_ids": [] }),
            json!({ "role": "member", "team_ids": [backend, 1] }),
        ] {
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::POST,
                &format!("/api/orgs/{acme}/invites"),
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        }

        // The last owner can neither stop being one nor leave.
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                Some(json!({ "role": "admin" })),
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                None,
            ),
        ] {
            let (status, reply) = as_account(&app, &ada, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {reply}");
            assert!(reply.to_string().contains("one owner"), "{reply}");
        }
        // With a second owner, the first can leave, and the org and its teams are gone for them.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &format!("/api/orgs/{acme}/members/{bob_id}"),
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/orgs/{acme}/members/{ada_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        assert!(!orgs.to_string().contains("Acme"), "{orgs}");
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["members"].as_array().unwrap().len(), 2, "{org}");
        assert_eq!(
            org["teams"][1]["members"],
            json!([bob_id, dave_id]),
            "{org}"
        );

        // A personal org doesn't change.
        let personal = orgs[0]["id"].as_i64().unwrap();
        let mine = orgs[0]["teams"][0]["id"].as_i64().unwrap();
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{personal}"),
                Some(json!({ "name": "X" })),
            ),
            (
                Method::POST,
                format!("/api/orgs/{personal}/teams"),
                Some(json!({ "name": "X" })),
            ),
            (
                Method::POST,
                format!("/api/orgs/{personal}/invites"),
                Some(json!({ "role": "member", "team_ids": [] })),
            ),
            (Method::DELETE, format!("/api/teams/{mine}"), None),
            (
                Method::DELETE,
                format!("/api/teams/{mine}/members/{bob_id}"),
                None,
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{personal}/members/{bob_id}"),
                None,
            ),
            (Method::DELETE, format!("/api/orgs/{personal}"), None),
        ] {
            let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {reply}");
        }
    }

    /// Bob is a member of Acme, in its team Everyone but not Backend; Ada owns it.
    #[tokio::test]
    async fn a_member_chats_in_a_team_it_may_use_and_never_sees_or_changes_its_keys() {
        let app = api_only();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let bobs_own = orgs[0]["teams"][0]["id"].as_i64().unwrap();

        // Only the org's owners and admins save or remove a team's keys.
        let key = |team: i64| format!("/api/providers/keys/OPENROUTER_API_KEY?team={team}");
        let save = json!({ "key": "sk-or-team-key-1234" });
        let (status, _) =
            as_account(&app, &bob, Method::PUT, &key(everyone), Some(save.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = as_account(&app, &ada, Method::PUT, &key(everyone), Some(save)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = as_account(&app, &bob, Method::DELETE, &key(everyone), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A member sees that the team has one, but none of it; Ada, its last four characters.
        let openrouter_key = |listing: &Value| listing[0]["keys"][0].clone();
        let providers = format!("/api/providers?team={everyone}");
        let (_, listing) = as_account(&app, &bob, Method::GET, &providers, None).await;
        assert!(!listing.to_string().contains("1234"), "{listing}");
        assert_eq!(openrouter_key(&listing)["source"], "saved", "{listing}");
        let (_, listing) = as_account(&app, &ada, Method::GET, &providers, None).await;
        assert_eq!(openrouter_key(&listing)["last4"], "1234");
        // The team's OpenRouter account is for its managers to read (with the key, the address
        // nothing listens on fails it).
        let status_of_key = format!("/api/openrouter/key?team={everyone}");
        let (status, _) = as_account(&app, &bob, Method::GET, &status_of_key, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = as_account(&app, &ada, Method::GET, &status_of_key, None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        // A team the member left, or never could use, is no team to work in.
        for uri in [
            format!("/api/providers?team={backend}"),
            "/api/providers?team=1".to_owned(),
            "/api/providers?team=999".to_owned(),
        ] {
            let (status, _) = as_account(&app, &bob, Method::GET, &uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
        let (status, _) = as_account(&app, &bob, Method::GET, "/api/providers?team=x", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Its owner may use a team without being in it.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/providers?team={backend}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // A chat runs in a team its account may use: the one it names, else its personal team,
        // which has no key here.
        let chat = |team: Option<i64>| json!({ "text": "hi", "team_id": team });
        let (status, reply) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/sessions",
            Some(chat(Some(everyone))),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["team_id"], everyone);
        let session = reply["session"]["id"].as_i64().unwrap();
        let (status, reply) =
            as_account(&app, &bob, Method::POST, "/api/sessions", Some(chat(None))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
        for team in [backend, 1] {
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::POST,
                "/api/sessions",
                Some(chat(Some(team))),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::PATCH,
                &format!("/api/sessions/{session}"),
                Some(json!({ "team_id": team })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        }
        // It can move to another of them.
        let (status, reply) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/sessions/{session}"),
            Some(json!({ "team_id": bobs_own })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["team_id"], bobs_own);
    }

    #[tokio::test]
    async fn a_teams_spend_is_the_calls_it_paid_for_and_only_its_managers_see_it() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        // Bob's chat in Everyone made calls now, just before midnight, and long ago, one of them
        // unpriced; then it moved to Backend, which paid for one more and for two sentinel
        // reviews, one of which failed unpriced. A user message costs nothing.
        let session = db
            .call(move |conn| {
                let session: i64 = conn.query_row(
                    "INSERT INTO chat_sessions (user_id, team_id, title, model)
                 VALUES (?1, ?2, 't', 'a/b') RETURNING id",
                    rusqlite::params![bob_id, everyone],
                    |r| r.get(0),
                )?;
                for (team, cost, at) in [
                    (everyone, Some(1), "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                    (
                        everyone,
                        Some(10),
                        "strftime('%Y-%m-%dT%H:%M:%fZ', date('now'), '-1 second')",
                    ),
                    (everyone, Some(100), "'2000-01-01T00:00:00.000Z'"),
                    (everyone, None, "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                    (backend, Some(1000), "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                ] {
                    conn.execute(
                        &format!(
                            "INSERT INTO chat_entries (session_id, kind, model, tool_calls,
                                                   cost_nanos, team_id, created_at)
                         VALUES (?1, 'assistant', 'a/b', '[]', ?2, ?3, {at})"
                        ),
                        rusqlite::params![session, cost, team],
                    )?;
                }
                for (cost, unpriced) in [(10_000, 0), (0, 1)] {
                    conn.execute(
                    "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, team_id,
                                               stage, verdict, reason, cost_nanos, model_calls,
                                               unpriced_calls, ms)
                     VALUES (?1, 'c', 'shell', '{}', ?2, 'review', 'allow', 'r', ?3, 1, ?4, 5)",
                    rusqlite::params![session, backend, cost, unpriced],
                )?;
                }
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'user', 'hi')",
                    [session],
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET team_id = ?2 WHERE id = ?1",
                    rusqlite::params![session, backend],
                )?;
                Ok(session)
            })
            .await
            .unwrap();

        let spend = |team: i64| format!("/api/teams/{team}/spend");
        let (status, reply) = as_account(&app, &ada, Method::GET, &spend(everyone), None).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let periods = &reply["spend"];
        assert_eq!(
            (&periods["today"], &periods["all_time"]),
            (&json!(1), &json!(111))
        );
        // Yesterday's call counts this week and month unless one began today.
        for period in ["this_week", "this_month"] {
            assert!([json!(1), json!(11)].contains(&periods[period]), "{reply}");
        }
        assert_eq!(
            (&reply["model_calls"], &reply["unpriced_calls"]),
            (&json!(4), &json!(1))
        );
        let everyones = reply;
        let (_, reply) = as_account(&app, &ada, Method::GET, &spend(backend), None).await;
        assert_eq!(
            (
                &reply["spend"]["all_time"],
                &reply["model_calls"],
                &reply["unpriced_calls"]
            ),
            (&json!(11_000), &json!(3), &json!(1))
        );
        // Bob deletes his chat: each team still spent what it paid for, in every period.
        let chat = format!("/api/sessions/{session}");
        let (status, _) = as_account(&app, &bob, Method::DELETE, &chat, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(&app, &bob, Method::GET, &chat, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            as_account(&app, &ada, Method::GET, &spend(everyone), None)
                .await
                .1,
            everyones
        );
        assert_eq!(
            as_account(&app, &ada, Method::GET, &spend(backend), None)
                .await
                .1,
            reply
        );
        // A member doesn't see it, and an account outside the org can't tell the team exists;
        // everyone sees their personal team's.
        let (status, _) = as_account(&app, &bob, Method::GET, &spend(everyone), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let bobs_own = orgs[0]["teams"][0]["id"].as_i64().unwrap();
        let (status, reply) = as_account(&app, &bob, Method::GET, &spend(bobs_own), None).await;
        assert_eq!((status, &reply["model_calls"]), (StatusCode::OK, &json!(0)));
        let (status, _) = as_account(&app, &ada, Method::GET, &spend(bobs_own), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// Deleting an account needs its password, and is refused for the server's owner, while a chat
    /// of the account runs a turn, and while it is an org's only owner with others in it. Then its
    /// chats, machines and saved keys are gone, and the key store forgets them; an org it alone was
    /// in goes, and another account's chat left in one of its teams moves home; an org it shared
    /// stays.
    #[tokio::test]
    async fn deleting_an_account_takes_what_was_its_alone() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [acme_everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        let new_org = |name: &'static str| {
            let (app, bob) = (app.clone(), bob.clone());
            async move {
                let (status, org) = as_account(
                    &app,
                    &bob,
                    Method::POST,
                    "/api/orgs",
                    Some(json!({ "name": name })),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{org}");
                let id = org["id"].as_i64().unwrap();
                let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
                (id, team_id(org_named(&orgs, name), "Everyone"))
            }
        };
        // Bobco is Bob's alone; Shared he owns, and Ada is in it.
        let (bobco, bobco_everyone) = new_org("Bobco").await;
        let (shared, shared_everyone) = new_org("Shared").await;
        let (status, invite) = as_account(
            &app,
            &bob,
            Method::POST,
            &format!("/api/orgs/{shared}/invites"),
            Some(json!({ "role": "member", "team_ids": [shared_everyone] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{invite}");
        let accept = json!({ "token": invite["token"] });
        let (status, _) = as_account(
            &app,
            &ada,
            Method::POST,
            "/api/invites/accept",
            Some(accept),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Bob's chats at home and in Acme, his machine and a saved key; and a chat of Ada's left
        // in Bobco's team, whose model runs on Bob's machine.
        let bob_home = db
            .call(move |conn| crate::teams::personal(conn, bob_id))
            .await
            .unwrap()
            .unwrap()
            .id;
        let (bobs_chat, adas_chat) = db
            .call(move |conn| {
                let chat = |user, team_id| {
                    crate::sessions::create(
                        conn,
                        crate::sessions::Owner {
                            user,
                            team: team(team_id),
                        },
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )
                    .map(|session| session.id)
                };
                let bobs = chat(bob_id, bob_home)?;
                chat(bob_id, acme_everyone)?;
                let adas = chat(UserId(1), bobco_everyone)?;
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash) VALUES (?1, 'M', 'linux', 'h')",
                    [bob_id.0],
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET provider = 'machine', model_machine_id = ?2
                     WHERE id = ?1",
                    [adas, conn.last_insert_rowid()],
                )?;
                Ok((bobs, adas))
            })
            .await
            .unwrap();
        keys.save(team(bob_home), "OPENAI_API_KEY", "sk-bob-key-1234")
            .await
            .unwrap();
        let delete = |cookie: &str, password: &str| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            let body = json!({ "password": password });
            async move { as_account(&app, &cookie, Method::DELETE, "/api/me", Some(body)).await }
        };

        assert_eq!(delete(&ada, PASSWORD).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            delete(&bob, "not the password at all").await.0,
            StatusCode::BAD_REQUEST
        );
        let marking = db.clone();
        let mark = move |turn: Option<&'static str>| {
            let db = marking.clone();
            async move {
                db.call(move |conn| {
                    conn.execute(
                        "UPDATE chat_sessions SET turn = ?2 WHERE id = ?1",
                        rusqlite::params![bobs_chat, turn],
                    )
                })
                .await
                .unwrap();
            }
        };
        mark(Some("messages")).await;
        let (status, refused) = delete(&bob, PASSWORD).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            refused["error"].as_str().unwrap().contains("running"),
            "{refused}"
        );
        mark(None).await;
        let (status, refused) = delete(&bob, PASSWORD).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            refused["error"].as_str().unwrap().contains("Shared"),
            "{refused}"
        );
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/orgs/{shared}/members/1"),
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, headers, _) = send_with(
            &app,
            Method::DELETE,
            "/api/me",
            HOST,
            &[("cookie", &bob)],
            Some(json!({ "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(
            headers[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(get_me(&app, &bob).await.0, StatusCode::UNAUTHORIZED);
        assert!(keys.get(team(bob_home), "OPENAI_API_KEY").is_none());
        let (left, orgs, adas_now, ada_home) = db
            .call(move |conn| {
                let count = |sql: &str| conn.query_row(sql, [bob_id.0], |r| r.get::<_, i64>(0));
                let left = [
                    count("SELECT count(*) FROM users WHERE id = ?1")?,
                    count("SELECT count(*) FROM chat_sessions WHERE user_id = ?1")?,
                    count("SELECT count(*) FROM machines WHERE user_id = ?1")?,
                    count("SELECT count(*) FROM org_members WHERE user_id = ?1")?,
                ];
                let orgs: Vec<i64> = conn
                    .prepare("SELECT id FROM orgs WHERE personal_of IS NULL ORDER BY id")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                let adas_now: (i64, String, Option<i64>) = conn.query_row(
                    "SELECT team_id, provider, model_machine_id FROM chat_sessions WHERE id = ?1",
                    [adas_chat],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let ada_home = crate::teams::personal(conn, UserId(1))?.unwrap().id;
                Ok((left, orgs, adas_now, ada_home))
            })
            .await
            .unwrap();
        assert_eq!(left, [0, 0, 0, 0]);
        assert_eq!(orgs, [acme, shared], "Bobco ({bobco}) is gone");
        // Her chat is at home, and needs another model.
        assert_eq!(adas_now, (ada_home, "machine".to_owned(), None));
    }

    /// The export is the account, the orgs it is in with its role and its teams there, then its
    /// chats as each chat's own export writes them, and nobody else's chat. No stored secret is in
    /// it: searched for the password hash, every login's token hash, the machine's token hash, and
    /// the saved key both as written and as stored.
    #[tokio::test]
    async fn an_accounts_export_has_its_orgs_and_chats_and_no_secret() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        // Ada makes Acme's Backend team without being in it.
        let (acme, [everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, _) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        let ada_home = db
            .call(|conn| crate::teams::personal(conn, UserId(1)))
            .await
            .unwrap()
            .unwrap()
            .id;
        let key = "sk-ada-secret-key-5678";
        keys.save(team(ada_home), "OPENAI_API_KEY", key)
            .await
            .unwrap();
        let chat = db
            .call(move |conn| {
                let mut chats = Vec::new();
                for (user, team_id, text) in [
                    (UserId(1), everyone, "hello from the export"),
                    (bob, everyone, "bob's private words"),
                ] {
                    let owner = crate::sessions::Owner {
                        user,
                        team: team(team_id),
                    };
                    let chat = crate::sessions::create(
                        conn,
                        owner,
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )?;
                    crate::chat_store::insert_user(conn, chat.id, text, None)?;
                    chats.push(chat.id);
                }
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (1, 'M', 'linux', 'machine-token-hash-0123456789')",
                    [],
                )?;
                Ok(chats[0])
            })
            .await
            .unwrap();

        let (status, headers, body) = send_with(
            &app,
            Method::GET,
            "/api/me/export",
            HOST,
            &[("cookie", &ada)],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/x-ndjson");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"director-account-1.jsonl\""
        );
        let lines: Vec<Value> = body.lines().map(json_of).collect();
        assert_eq!(
            (&lines[0]["type"], &lines[0]["format"], &lines[0]["email"]),
            (&json!("account"), &json!(2), &json!(EMAIL))
        );
        let orgs: Vec<(Value, Value, Vec<Value>)> = lines
            .iter()
            .filter(|line| line["type"] == "org")
            .map(|org| {
                let teams = org["teams"].as_array().unwrap();
                (
                    org["personal"].clone(),
                    org["role"].clone(),
                    teams.iter().map(|team| team["id"].clone()).collect(),
                )
            })
            .collect();
        assert_eq!(
            orgs,
            [
                (json!(true), json!("owner"), vec![json!(ada_home)]),
                (json!(false), json!("owner"), vec![json!(everyone)]),
            ]
        );
        assert!(
            lines
                .iter()
                .any(|line| line["type"] == "org" && line["id"] == acme)
        );
        let sessions: Vec<&Value> = lines
            .iter()
            .filter(|line| line["type"] == "session")
            .collect();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], chat);
        assert!(body.contains("hello from the export"));
        assert!(!body.contains("bob's private words"));

        let secrets: Vec<String> = db
            .call(|conn| {
                let mut secrets: Vec<String> = conn
                    .prepare(
                        "SELECT password_hash FROM users WHERE id = 1
                         UNION ALL SELECT token_hash FROM logins WHERE user_id = 1
                         UNION ALL SELECT token_hash FROM machines WHERE user_id = 1
                         UNION ALL SELECT hex(sealed) FROM provider_keys",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<Result<_, _>>()?;
                secrets.retain(|secret| !secret.is_empty());
                Ok(secrets)
            })
            .await
            .unwrap();
        assert!(secrets.len() >= 4, "{secrets:?}");
        for secret in secrets.iter().map(String::as_str).chain([key]) {
            assert!(!body.contains(secret), "the export holds {secret}");
            assert!(!body.to_lowercase().contains(&secret.to_lowercase()));
        }
    }

    #[tokio::test]
    async fn deleting_a_team_moves_its_chats_home_and_takes_its_keys_and_projects() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, _) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        // Bob's chats in both teams, and a project and a saved key in each.
        let chats = db
            .call(move |conn| {
                let mut chats = Vec::new();
                for id in [everyone, backend] {
                    let chat = crate::sessions::create(
                        conn,
                        crate::sessions::Owner {
                            user: bob,
                            team: team(id),
                        },
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )?;
                    chats.push(chat.id);
                    // The table outlived the Projects feature (migration 28).
                    conn.execute(
                        "INSERT INTO projects (team_id, name) VALUES (?1, 'A project')",
                        [id],
                    )?;
                }
                Ok(chats)
            })
            .await
            .unwrap();
        for id in [everyone, backend] {
            keys.save(team(id), "OPENAI_API_KEY", "sk-team-key-1234")
                .await
                .unwrap();
        }

        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/teams/{backend}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let bobs_personal = db
            .call(move |conn| crate::teams::personal(conn, bob))
            .await
            .unwrap()
            .unwrap()
            .id;
        let chat_teams = |db: Db| {
            let chats = chats.clone();
            async move {
                db.call(move |conn| {
                    chats
                        .iter()
                        .map(|id| {
                            conn.query_row(
                                "SELECT team_id FROM chat_sessions WHERE id = ?1",
                                [id],
                                |r| r.get::<_, i64>(0),
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(chat_teams(db.clone()).await, [everyone, bobs_personal]);
        assert!(keys.get(team(backend), "OPENAI_API_KEY").is_none());
        assert!(keys.get(team(everyone), "OPENAI_API_KEY").is_some());
        let projects: i64 = db
            .call(|conn| conn.query_row("SELECT count(*) FROM projects", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(projects, 1);

        // Deleting the org does the same for each of its teams, and only its owner may.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/orgs/{acme}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(chat_teams(db.clone()).await, [bobs_personal, bobs_personal]);
        assert!(keys.get(team(everyone), "OPENAI_API_KEY").is_none());
        let left: (i64, i64, i64) = db
            .call(|conn| {
                conn.query_row(
                    "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM invites),
                            (SELECT count(*) FROM orgs)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(left, (0, 0, 2), "the two personal orgs stay");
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

    #[tokio::test]
    async fn an_account_owns_at_most_five_orgs_and_an_org_has_at_most_twenty_teams() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        // Ada owns the server; Bob joins her Acme as an admin.
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, _, token) = acme_with_invite(&app, &ada, "admin").await;
        let (status, bob_user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        assert_eq!(status, StatusCode::CREATED, "{bob_user}");
        let bob_id = bob_user["id"].as_i64().unwrap();
        let new_org = |name: String| Some(json!({ "name": name }));

        // Five orgs of his own, besides his personal one; the sixth is refused.
        let mut first = None;
        for n in 1..=5 {
            let (status, org) = as_account(
                &app,
                &bob,
                Method::POST,
                "/api/orgs",
                new_org(format!("Bob {n}")),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{org}");
            first = first.or(org["id"].as_i64());
        }
        let (status, body) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/orgs",
            new_org("Bob 6".into()),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("you own 5 organizations, the most an account may; delete one first")
            )
        );
        // Nor can he be made the owner of a sixth.
        let member = format!("/api/orgs/{acme}/members/{bob_id}");
        let (status, body) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &member,
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("that account owns 5 organizations, the most an account may")
            )
        );
        // The server's owner has no such cap.
        for n in 1..=6 {
            let (status, _) = as_account(
                &app,
                &ada,
                Method::POST,
                "/api/orgs",
                new_org(format!("Ada {n}")),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }

        // Twenty teams an org: Everyone and 19 more; the 21st is refused.
        let first = first.unwrap();
        let teams = format!("/api/orgs/{first}/teams");
        let team = |name: String| Some(json!({ "name": name }));
        for n in 2..=20 {
            let (status, body) =
                as_account(&app, &bob, Method::POST, &teams, team(format!("T{n}"))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        let (status, body) = as_account(&app, &bob, Method::POST, &teams, team("T21".into())).await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("this organization has 20 teams, the most it may have; delete one first")
            )
        );
        // An org already past it, as one made before the cap, keeps working and doesn't grow.
        let old: i64 = db
            .call(move |conn| {
                conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Old') RETURNING id",
                    [first],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        let renamed = Some(json!({ "name": "Older" }));
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/teams/{old}"),
            renamed,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(&app, &bob, Method::POST, &teams, team("T22".into())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{old}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // In an org of hers, the server's owner adds teams past it.
        let acme_teams = format!("/api/orgs/{acme}/teams");
        for n in 3..=21 {
            let (status, _) =
                as_account(&app, &ada, Method::POST, &acme_teams, team(format!("A{n}"))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "A{n}");
        }
    }
}
