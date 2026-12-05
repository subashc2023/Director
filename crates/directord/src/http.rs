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
    /// Which loopback pages may change state (`require_known_origin`).
    pub loopback: LoopbackOrigins,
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
            timers: state.chat.timer_nudge(),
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
    let hsts = state.public_url.is_some();
    // The last layer added runs first: headers wrap everything, so refusals carry them too.
    Ok(app
        .layer(middleware::from_fn_with_state(state.auth, authenticate))
        .layer(middleware::from_fn_with_state(
            (state.public_url.clone(), limit),
            limit_public,
        ))
        .layer(middleware::from_fn_with_state(
            (state.public_url.clone(), Arc::new(state.loopback)),
            require_known_origin,
        ))
        .layer(middleware::from_fn_with_state(
            state.public_url,
            require_known_host,
        ))
        .layer(middleware::from_fn_with_state(
            PageHeaders { csp, hsts },
            security_headers,
        ))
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
/// sent: its `Origin` must be one `LoopbackOrigins` allows or the public URL's. Requests without
/// `Origin`, such as `curl`'s, pass; the browser always sends it on cross-site POSTs.
/// `SameSite=Strict` keeps the login cookie off those requests, but not off one from another
/// loopback port, which is the same site to a browser: this check is what refuses that. With no
/// CORS headers anywhere, a preflight (OPTIONS) from another origin is refused here too.
async fn require_known_origin(
    State((public, loopback)): State<(Option<Arc<PublicUrl>>, Arc<LoopbackOrigins>)>,
    req: Request,
    next: Next,
) -> Response {
    let known = |origin: &str| {
        loopback.allows(origin)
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

/// The loopback pages that may change state: the daemon's own, on the port it listens on, and
/// the dev server's if one is named (`DIRECTOR_DEV_ORIGIN`). A page another program serves on
/// another local port gets the login cookie too, since cookies aren't held to a port.
#[derive(Clone, Debug, Default)]
pub struct LoopbackOrigins {
    /// The port the daemon listens on (`DIRECTOR_ADDR`).
    pub port: u16,
    /// The Vite dev server's origin, `http://localhost:7778`, while the web app is worked on.
    pub dev: Option<String>,
}

impl LoopbackOrigins {
    /// True for `http://`, a loopback host and the daemon's port (80 when none is written), and
    /// nothing else (so not `null`, and not a name with a path or credentials); or the dev
    /// origin, exactly.
    fn allows(&self, origin: &str) -> bool {
        if self.dev.as_deref() == Some(origin) {
            return true;
        }
        origin
            .strip_prefix("http://")
            .is_some_and(|host| is_loopback_host(host) && port_of(host) == Some(self.port))
    }
}

/// The port a loopback `host` names, 80 when it names none.
fn port_of(host: &str) -> Option<u16> {
    match host.rsplit_once(':') {
        Some((_, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            port.parse().ok()
        }
        _ => Some(80),
    }
}

/// True for `http://` or `https://` followed by a loopback host and optional port, and nothing
/// else: what `DIRECTOR_DEV_ORIGIN` may be.
pub fn is_loopback_origin(origin: &str) -> bool {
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
/// `index.html`. A server with a public URL says to reach it over https alone for a year
/// (`PageHeaders::hsts`).
async fn security_headers(
    State(PageHeaders { csp, hsts }): State<PageHeaders>,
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
    if hsts {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}

/// What `security_headers` adds beyond the headers every response gets.
#[derive(Clone, Default)]
struct PageHeaders {
    /// The page policy, when a web UI is served.
    csp: Option<HeaderValue>,
    /// `Strict-Transport-Security`, on a server with a public URL, which is https. Without
    /// `includeSubDomains`: the names beside it aren't Director's to bind.
    hsts: bool,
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
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderValue, Method, StatusCode, header};
    use axum::{Router, middleware};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::{Value, json};
    use sha2::Sha256;
    use std::sync::Arc;
    use tower::ServiceExt;

    use super::*;
    use crate::auth::UserId;
    use crate::http::test_support::{
        EMAIL, HOST, PASSWORD, PUBLIC_HOST, PUBLIC_URL, api_only, app_with_db, cookie_pair,
        hosted_state, json_of, post_unreadable, send, send_with, sign_up_as, signed_in,
        signed_in_over, test_state, test_state_with_env,
    };
    use crate::http::{ApiError, PublicUrl, router};
    use crate::openrouter::OpenRouterError;
    use crate::{auth, machines};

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

    #[tokio::test]
    async fn protected_routes_need_a_login_and_public_ones_do_not() {
        let app = api_only();
        let sign_in_first = json!({ "error": "sign in first" });
        for (method, uri) in [
            (Method::GET, "/api/sessions"),
            (Method::POST, "/api/sessions"),
            (Method::GET, "/api/sessions/events"),
            (Method::GET, "/api/sessions/shared"),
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

    /// A page on another loopback port is another site: cookies aren't held to a port, so only
    /// the daemon's own port (7777 here), and the dev server's when one is named, may write.
    #[tokio::test]
    async fn cross_origin_writes_are_refused_but_local_and_originless_ones_pass() {
        let app = api_only();
        let mut dev_state = test_state();
        dev_state.loopback.dev = Some("http://localhost:7778".to_owned());
        let dev = router(dev_state, None).unwrap();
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
            "http://localhost:7778",
            "http://127.0.0.1:8080",
            "http://localhost",
            "https://localhost",
            "https://localhost:7777",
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
            Some("http://127.0.0.1:7777"),
            Some("http://[::1]:7777"),
            Some("http://localhost:7777"),
        ] {
            assert_eq!(signin(origin).await, StatusCode::UNAUTHORIZED, "{origin:?}");
        }
        // The dev server's origin, when it is named, and still no other port.
        for (origin, status) in [
            ("http://localhost:7778", StatusCode::UNAUTHORIZED),
            ("http://127.0.0.1:7777", StatusCode::UNAUTHORIZED),
            ("http://127.0.0.1:7778", StatusCode::FORBIDDEN),
            ("http://localhost:7779", StatusCode::FORBIDDEN),
        ] {
            let headers = [("origin", origin)];
            let body = Some(json!({ "email": EMAIL, "password": PASSWORD }));
            let uri = "/api/auth/signin";
            let (got, _, _) = send_with(&dev, Method::POST, uri, HOST, &headers, body).await;
            assert_eq!(got, status, "{origin}");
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

    /// A server with a public URL answers to that name, through its proxy, and to loopback; its
    /// page may write and other sites may not. The login cookie is Secure and `__Host-`, and this
    /// computer serves the operator no folders.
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
        assert_eq!(
            headers[header::STRICT_TRANSPORT_SECURITY],
            "max-age=31536000",
            "a browser that reached it once keeps to https"
        );
        let set = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(set.starts_with("__Host-director_login="), "{set}");
        assert!(
            set.ends_with("; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000; Secure"),
            "{set}"
        );
        let cookie = cookie_pair(&headers);
        // The name without the prefix is one another subdomain could have set: not read here.
        let unprefixed = cookie.trim_start_matches("__Host-").to_owned();
        let headers = [("cookie", unprefixed.as_str()), ("origin", PUBLIC_URL)];
        let (status, _, _) =
            send_with(&app, Method::GET, "/api/me", PUBLIC_HOST, &headers, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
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
            "__Host-director_login=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Secure"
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
            // Loopback is plain http, where the header means nothing.
            assert!(!headers.contains_key(header::STRICT_TRANSPORT_SECURITY));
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
            .layer(middleware::from_fn_with_state(
                PageHeaders::default(),
                security_headers,
            ));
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
