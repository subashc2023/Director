//! The models an account pins to the top of its model dropdown: a short list of provider and
//! model pairs, in the order pinned. Like the visibility rules (`visibility`), the daemon only
//! stores and checks the list; clients show it.

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::providers;

/// Most pins an account may keep. Pins are a short list by intent; the bound keeps the stored
/// list and each request small.
const MAX_PINS: usize = 200;

/// A model pinned to the top of the account's model dropdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ModelPin {
    /// A provider id (`providers::find`).
    pub provider: String,
    /// One of the provider's model ids (`providers::check_model`). Whether the provider still
    /// lists it is the client's to show.
    pub model: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ModelPins {
    /// In the order pinned.
    pub pins: Vec<ModelPin>,
}

pub fn routes() -> Router<Db> {
    Router::new().route("/models/pins", get(show).put(replace))
}

/// The signed-in account's pins; none until it saves some.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<ModelPins>, ApiError> {
    Ok(Json(db.call(move |conn| load(conn, user)).await?))
}

/// Replaces the account's whole list and answers with it. 400 for a pin that names no provider
/// we have or a model id the provider can't have, a pin listed twice, or more than 200 pins.
async fn replace(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
    Json(input): Json<ModelPins>,
) -> Result<Json<ModelPins>, ApiError> {
    check(&input.pins).map_err(ApiError::bad_request)?;
    Ok(Json(db.call(move |conn| store(conn, user, input)).await?))
}

/// `user`'s pins; none until they save some.
pub fn load(conn: &rusqlite::Connection, user: UserId) -> rusqlite::Result<ModelPins> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT pins FROM model_pins WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    let pins = match stored {
        None => Vec::new(),
        Some(json) => serde_json::from_str(&json).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, err.into())
        })?,
    };
    Ok(ModelPins { pins })
}

fn store(
    conn: &rusqlite::Connection,
    user: UserId,
    pins: ModelPins,
) -> rusqlite::Result<ModelPins> {
    let json = serde_json::to_string(&pins.pins)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.execute(
        "INSERT INTO model_pins (user_id, pins) VALUES (?1, ?2)
         ON CONFLICT (user_id) DO UPDATE
         SET pins = excluded.pins, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![user.0, json],
    )?;
    Ok(pins)
}

/// Whether `pins` can be stored; the error is a message for the client.
fn check(pins: &[ModelPin]) -> Result<(), String> {
    if pins.len() > MAX_PINS {
        return Err(format!("at most {MAX_PINS} pins, got {}", pins.len()));
    }
    for (i, pin) in pins.iter().enumerate() {
        let provider = providers::check_provider(&pin.provider)?;
        providers::check_model(provider, &pin.model)?;
        if pins[..i].contains(pin) {
            return Err(format!("pin {} repeats an earlier pin", i + 1));
        }
    }
    Ok(())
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

    fn pin(provider: &str, model: &str) -> ModelPin {
        ModelPin {
            provider: provider.to_owned(),
            model: model.to_owned(),
        }
    }

    async fn send(app: &Router, method: Method, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri("/models/pins")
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

    /// The routes as signed in `user`, over `db`.
    fn app_as(db: &Db, user: UserId) -> Router {
        routes().layer(Extension(user)).with_state(db.clone())
    }

    async fn two_users() -> (Db, UserId, UserId) {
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
        (db, ada, bob)
    }

    #[tokio::test]
    async fn an_account_starts_with_no_pins_and_gets_back_what_it_saved_in_order() {
        let (db, ada, _) = two_users().await;
        let app = app_as(&db, ada);
        let (status, body) = send(&app, Method::GET, None).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "pins": [] })));

        let saved = json!({ "pins": [
            { "provider": "openrouter", "model": "google/gemini-3.5-flash" },
            { "provider": "anthropic", "model": "claude-opus-5-5" },
            // The same model from another provider is another pin.
            { "provider": "openrouter", "model": "anthropic/claude-opus-5.5" },
            { "provider": "ollama", "model": "hf.co/org/model:Q4_K_M" },
        ] });
        let (status, body) = send(&app, Method::PUT, Some(saved.clone())).await;
        assert_eq!((status, &body), (StatusCode::OK, &saved));
        let (_, body) = send(&app, Method::GET, None).await;
        assert_eq!(body, saved);

        // A new list replaces the old one whole.
        let (status, _) = send(&app, Method::PUT, Some(json!({ "pins": [] }))).await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = send(&app, Method::GET, None).await;
        assert_eq!(body, json!({ "pins": [] }));
    }

    #[tokio::test]
    async fn each_account_sees_and_replaces_only_its_own_pins() {
        let (db, ada, bob) = two_users().await;
        let (as_ada, as_bob) = (app_as(&db, ada), app_as(&db, bob));
        let adas = json!({ "pins": [{ "provider": "ollama", "model": "llama3.2:3b" }] });
        let bobs = json!({ "pins": [{ "provider": "openai", "model": "gpt-6.1" }] });
        assert_eq!(
            send(&as_ada, Method::PUT, Some(adas.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(
            send(&as_bob, Method::GET, None).await.1,
            json!({ "pins": [] })
        );

        assert_eq!(
            send(&as_bob, Method::PUT, Some(bobs.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(send(&as_ada, Method::GET, None).await.1, adas);
        assert_eq!(send(&as_bob, Method::GET, None).await.1, bobs);
    }

    #[tokio::test]
    async fn a_list_that_breaks_a_limit_is_refused_and_changes_nothing() {
        let (db, ada, _) = two_users().await;
        let app = app_as(&db, ada);
        let kept = json!({ "pins": [{ "provider": "ollama", "model": "llama3.2:3b" }] });
        send(&app, Method::PUT, Some(kept.clone())).await;

        let one = |provider: &str, model: &str| json!({ "pins": [{ "provider": provider, "model": model }] });
        let repeated = json!({ "pins": [
            { "provider": "openai", "model": "gpt-6.1" },
            { "provider": "openai", "model": "gpt-6.1" },
        ] });
        let many: Vec<Value> = (0..=MAX_PINS)
            .map(|i| json!({ "provider": "openai", "model": format!("model-{i}") }))
            .collect();
        for (why, body) in [
            ("unknown provider", one("nope", "gpt-6.1")),
            ("empty model", one("openai", "")),
            ("a space in a model id", one("anthropic", "claude opus")),
            (
                "an OpenRouter id without an author",
                one("openrouter", "gemini"),
            ),
            (
                "a long model id",
                one("openai", &"m".repeat(providers::MODEL_MAX_CHARS + 1)),
            ),
            ("repeated pin", repeated),
            ("too many", json!({ "pins": many })),
        ] {
            let (status, reply) = send(&app, Method::PUT, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
            assert!(reply["error"].is_string(), "{why}");
        }
        // Not JSON of this shape: refused by the extractor, not stored.
        for body in [
            json!({ "pins": [{ "provider": "openai" }] }),
            json!({ "pins": [{ "provider": "openai", "model": "gpt-6.1", "extra": 1 }] }),
            json!({ "pins": "all" }),
            json!({ "pins": [], "rules": [] }),
        ] {
            let (status, _) = send(&app, Method::PUT, Some(body)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert_eq!(send(&app, Method::GET, None).await.1, kept);
    }

    #[test]
    fn the_limits_are_inclusive() {
        let max_len = pin("openai", &"m".repeat(providers::MODEL_MAX_CHARS));
        assert!(check(&[max_len]).is_ok());
        let many: Vec<ModelPin> = (0..MAX_PINS)
            .map(|i| pin("openai", &format!("m{i}")))
            .collect();
        assert!(check(&many).is_ok());
    }

    #[tokio::test]
    async fn deleting_an_account_deletes_its_pins() {
        let (db, ada, bob) = two_users().await;
        let kept = db
            .call(move |conn| {
                for user in [ada, bob] {
                    let pins = vec![pin("ollama", "llama3.2:3b")];
                    store(conn, user, ModelPins { pins })?;
                }
                conn.execute("DELETE FROM users WHERE id = ?1", [ada.0])?;
                Ok((load(conn, ada)?.pins.len(), load(conn, bob)?.pins.len()))
            })
            .await
            .unwrap();
        assert_eq!(kept, (0, 1));
    }
}
