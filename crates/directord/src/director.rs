//! The Director's settings, one set per account (`plans/director-chats.md`). Every chat an account
//! starts is a chat with its Director; what makes it the same Director in each is what they share,
//! which is kept here. For now that is the allowance a new chat starts with.

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::money::UsdNanos;
use crate::sessions;

/// The allowance of an account that hasn't set one: $5, in nanodollars. Migration 41 gave every
/// chat it made a Director's the same.
pub const DEFAULT_ALLOWANCE_NANOS: i64 = 5_000_000_000;

#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct DirectorSettings {
    /// What a new chat and the agents it hires may spend between the user's messages, in
    /// nanodollars: each message the user sends in its tree starts a fresh allowance
    /// (`budget`). Copied into each new chat as its budget, which its Config can change.
    pub allowance: UsdNanos,
}

/// Fields left out stay as they are.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct DirectorUpdate {
    /// More than 0. Applies to chats started from now on.
    #[ts(optional)]
    pub allowance: Option<UsdNanos>,
}

pub fn routes() -> Router<Db> {
    Router::new().route("/director", get(show).patch(update))
}

/// The signed-in account's Director settings: the defaults until it changes them.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<DirectorSettings>, ApiError> {
    Ok(Json(db.call(move |conn| load(conn, user)).await?))
}

/// Changes the settings it names and answers with all of them. 400 for an allowance of $0 or less.
async fn update(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
    Json(input): Json<DirectorUpdate>,
) -> Result<Json<DirectorSettings>, ApiError> {
    if let Some(allowance) = input.allowance {
        sessions::check_budget(allowance)
            .map_err(|_| ApiError::bad_request("allowance must be more than 0"))?;
    }
    Ok(Json(
        db.call(move |conn| {
            if let Some(allowance) = input.allowance {
                conn.execute(
                    "INSERT INTO director_settings (user_id, allowance_nanos) VALUES (?1, ?2)
                     ON CONFLICT (user_id) DO UPDATE SET allowance_nanos = excluded.allowance_nanos",
                    params![user.0, allowance.nanos()],
                )?;
            }
            load(conn, user)
        })
        .await?,
    ))
}

/// `user`'s Director settings; the defaults until they change them.
pub fn load(conn: &Connection, user: UserId) -> rusqlite::Result<DirectorSettings> {
    let allowance = conn.query_row(
        "SELECT COALESCE((SELECT allowance_nanos FROM director_settings WHERE user_id = ?1), ?2)",
        params![user.0, DEFAULT_ALLOWANCE_NANOS],
        |row| row.get(0),
    )?;
    Ok(DirectorSettings {
        allowance: sessions::money_from_nanos(allowance)?,
    })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;

    async fn send(app: &Router, method: Method, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri("/director")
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

    #[tokio::test]
    async fn an_account_sets_its_allowance_and_sees_only_its_own() {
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
        let as_ada = routes().layer(Extension(ada)).with_state(db.clone());
        let as_bob = routes().layer(Extension(bob)).with_state(db.clone());
        let five = json!({ "allowance": 5_000_000_000_i64 });
        assert_eq!(
            send(&as_ada, Method::GET, None).await,
            (StatusCode::OK, five.clone())
        );

        let two = json!({ "allowance": 2_000_000_000_i64 });
        assert_eq!(
            send(&as_ada, Method::PATCH, Some(two.clone())).await,
            (StatusCode::OK, two.clone())
        );
        assert_eq!(send(&as_ada, Method::GET, None).await.1, two);
        assert_eq!(send(&as_bob, Method::GET, None).await.1, five);
        // An update that names nothing changes nothing.
        assert_eq!(send(&as_ada, Method::PATCH, Some(json!({}))).await.1, two);

        for zero in [json!({ "allowance": 0 }), json!({ "allowance": -1 })] {
            let (status, reply) = send(&as_ada, Method::PATCH, Some(zero)).await;
            assert_eq!(
                (status, reply["error"].as_str()),
                (
                    StatusCode::BAD_REQUEST,
                    Some("allowance must be more than 0")
                )
            );
        }
        assert_eq!(
            send(&as_ada, Method::PATCH, Some(json!({ "budget": 1 })))
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(send(&as_ada, Method::GET, None).await.1, two);
    }
}
