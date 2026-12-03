//! The route tests' harness and helpers, shared by the `mod tests` of the files whose routes they test.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::{Router, middleware};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

use crate::auth;
use crate::auth::{Auth, SignUpRule};
use crate::chat::Chat;
use crate::db::Db;
use crate::http::{AppState, PublicUrl, router};
use crate::inference::Inference;
use crate::keys::Keys;
use crate::machines::Machines;
use crate::openrouter::OpenRouter;
use crate::orgs::Orgs;
use crate::pricing::PriceBook;

pub(crate) const HOST: &str = "127.0.0.1:7777";

pub(crate) async fn send(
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
pub(crate) async fn send_with(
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

pub(crate) async fn get_me(
    app: &Router,
    cookie: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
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

pub(crate) fn test_state() -> AppState {
    test_state_with_env(&[])
}

/// `test_state` with these key slots set in the environment.
pub(crate) fn test_state_with_env(environment: &[(&str, &str)]) -> AppState {
    state_with(environment, None, SignUpRule::Closed)
}

/// A server reached at `PUBLIC_URL` through a proxy, as well as on loopback.
pub(crate) fn hosted_state() -> AppState {
    state_with(
        &[],
        Some(PublicUrl::parse(PUBLIC_URL).unwrap()),
        SignUpRule::Closed,
    )
}

pub(crate) const PUBLIC_URL: &str = "https://director.example.com";

pub(crate) const PUBLIC_HOST: &str = "director.example.com";

pub(crate) fn state_with(
    environment: &[(&str, &str)],
    public_url: Option<PublicUrl>,
    sign_up: SignUpRule,
) -> AppState {
    state_offering(environment, public_url, sign_up, None)
}

/// `state_with`, offering the `director-machine` builds in `downloads`, as `main` does
/// with a release's `downloads/` folder.
pub(crate) fn state_offering(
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
            crate::chat::TurnSlots::DEFAULT,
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
        // The port `HOST` names.
        loopback: crate::http::LoopbackOrigins {
            port: 7777,
            dev: None,
        },
        requests: Arc::default(),
    }
}

/// The API with no web UI and nobody signed in.
pub(crate) fn api_only() -> Router {
    router(test_state(), None).unwrap()
}

pub(crate) const EMAIL: &str = "ada@example.com";

pub(crate) const PASSWORD: &str = "correct horse battery staple";

/// The `director_login=<token>` (or `__Host-` one) pair from a response's `Set-Cookie`.
pub(crate) fn cookie_pair(headers: &axum::http::HeaderMap) -> String {
    let set = headers[header::SET_COOKIE].to_str().unwrap();
    set.split(';').next().unwrap().to_owned()
}

pub(crate) async fn sign_up_as(app: &Router, email: &str) -> String {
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

pub(crate) async fn sign_in_as(app: &Router, email: &str, password: &str) -> (StatusCode, String) {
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
pub(crate) async fn signed_in() -> Router {
    signed_in_over(api_only()).await
}

/// `app` with an owner signed up; every request carries their login cookie.
pub(crate) async fn signed_in_over(app: Router) -> Router {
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

pub(crate) fn json_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|err| panic!("{err}: {body}"))
}

/// An API plus a handle on its database, for tests that must reach into it.
pub(crate) fn app_with_db() -> (Router, Db) {
    let state = test_state();
    let db = state.db.clone();
    (router(state, None).unwrap(), db)
}

/// A POST of an unreadable body (each handler answers it 400, without a hash) from the client
/// address `forwarded` says, and the reply's status and `Retry-After`.
pub(crate) async fn post_unreadable(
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

/// Adds a software passkey, through the API as Settings does, to the account `cookie` is
/// signed in as.
pub(crate) async fn add_passkey(
    app: &Router,
    cookie: &str,
) -> director_machine::lock::soft::SoftPasskey {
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
pub(crate) async fn password_step(app: &Router) -> (Value, bool) {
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
pub(crate) async fn passkey_step(
    app: &Router,
    attempt: &Value,
    credential: Value,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let input = json!({ "attempt": attempt, "credential": credential });
    let uri = "/api/auth/signin/passkey";
    send_with(app, Method::POST, uri, HOST, &[], Some(input)).await
}

/// A login for `email`'s account made `how`, as a sign-in request makes one: its cookie.
pub(crate) async fn login_made(db: &Db, email: &'static str, how: crate::auth::LoginHow) -> String {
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

/// The API, on a server that sends mail to a stub that keeps it.
pub(crate) fn app_with_mail() -> (Router, Db, lettre::transport::stub::AsyncStubTransport) {
    let mut state = test_state();
    let (mailer, stub) = crate::mail::Mailer::stub("http://localhost:7777");
    let auth = Arc::try_unwrap(state.auth).ok().expect("the state's alone");
    state.auth = Arc::new(auth.with_mailer(Some(mailer)));
    let db = state.db.clone();
    (router(state, None).unwrap(), db, stub)
}

/// A request as the account whose login `cookie` is, and the reply as JSON (`Null` when empty).
pub(crate) async fn as_account(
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
pub(crate) async fn sign_up_invited(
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
pub(crate) fn org_named<'a>(orgs: &'a Value, name: &str) -> &'a Value {
    orgs.as_array()
        .unwrap()
        .iter()
        .find(|org| org["name"] == name)
        .unwrap_or_else(|| panic!("no org {name} in {orgs}"))
}

/// The id of the team named `name` in an org of a `GET /api/orgs` reply.
pub(crate) fn team_id(org: &Value, name: &str) -> i64 {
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
pub(crate) async fn acme_with_invite(
    app: &Router,
    operator: &str,
    role: &str,
) -> (i64, [i64; 2], String) {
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
