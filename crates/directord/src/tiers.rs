//! An account's model tiers: `fast`, `standard` and `strong`, each a model it chose
//! (`plans/superagent.md`, Phase 3). A hirer names a tier for the caliber it wants instead of a
//! model (`agents_delegate`'s `tier`, an agent type's `model`); an unset tier is the hirer's own
//! model. Like pins (`pins`), the daemon only stores and checks them here; a hire checks the
//! model again, as it does any model it is named, since a machine can leave or a key go.

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::providers::{self, Base};
use crate::tools::ModelChoice;

/// A caliber of model, cheapest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Fast,
    Standard,
    Strong,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Fast, Tier::Standard, Tier::Strong];

    pub fn name(self) -> &'static str {
        match self {
            Tier::Fast => "fast",
            Tier::Standard => "standard",
            Tier::Strong => "strong",
        }
    }
}

/// The model each tier is; `null` for one not chosen.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ModelTiers {
    pub fast: Option<ModelChoice>,
    pub standard: Option<ModelChoice>,
    pub strong: Option<ModelChoice>,
}

impl ModelTiers {
    pub fn get(&self, tier: Tier) -> Option<&ModelChoice> {
        match tier {
            Tier::Fast => self.fast.as_ref(),
            Tier::Standard => self.standard.as_ref(),
            Tier::Strong => self.strong.as_ref(),
        }
    }
}

pub fn routes() -> Router<Db> {
    Router::new().route("/models/tiers", get(show).put(replace))
}

/// The signed-in account's tiers; none chosen until it saves some.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<ModelTiers>, ApiError> {
    Ok(Json(db.call(move |conn| load(conn, user)).await?))
}

/// Replaces the account's tiers whole and answers with them. 400 for a model that names no
/// provider we have or an id the provider can't have, or a machine (`on`) given for a provider
/// that isn't one, or missing for one that is.
async fn replace(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
    Json(input): Json<ModelTiers>,
) -> Result<Json<ModelTiers>, ApiError> {
    check(&input).map_err(ApiError::bad_request)?;
    Ok(Json(db.call(move |conn| store(conn, user, input)).await?))
}

/// `user`'s tiers; none chosen until they save some.
pub fn load(conn: &rusqlite::Connection, user: UserId) -> rusqlite::Result<ModelTiers> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT tiers FROM model_tiers WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    match stored {
        None => Ok(ModelTiers::default()),
        Some(json) => serde_json::from_str(&json).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, err.into())
        }),
    }
}

fn store(
    conn: &rusqlite::Connection,
    user: UserId,
    tiers: ModelTiers,
) -> rusqlite::Result<ModelTiers> {
    let json = serde_json::to_string(&tiers)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.execute(
        "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)
         ON CONFLICT (user_id) DO UPDATE
         SET tiers = excluded.tiers, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![user.0, json],
    )?;
    Ok(tiers)
}

/// Whether `tiers` can be stored; the error is a message for the client.
fn check(tiers: &ModelTiers) -> Result<(), String> {
    for tier in Tier::ALL {
        let Some(choice) = tiers.get(tier) else {
            continue;
        };
        let at = |why: String| format!("{}: {why}", tier.name());
        let provider = providers::check_provider(&choice.provider).map_err(at)?;
        providers::check_model(provider, &choice.model).map_err(at)?;
        match (&provider.base, &choice.on) {
            (Base::Machine, None) => {
                return Err(at("a machine's model needs on: its machine".to_owned()));
            }
            (Base::Machine, Some(on)) if on.trim().is_empty() => {
                return Err(at("on must name a machine".to_owned()));
            }
            (Base::Machine, Some(_)) | (_, None) => {}
            (_, Some(_)) => {
                return Err(at(format!(
                    "on is for a machine's model, not {}'s",
                    provider.label
                )));
            }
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

    async fn send(app: &Router, method: Method, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri("/models/tiers")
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
    async fn an_account_saves_its_tiers_whole_and_sees_only_its_own() {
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
        let none = json!({ "fast": null, "standard": null, "strong": null });
        assert_eq!(
            send(&as_ada, Method::GET, None).await,
            (StatusCode::OK, none.clone())
        );

        let saved = json!({
            "fast": { "provider": "machine", "model": "qwen3:8b", "on": "TOWER" },
            "standard": null,
            "strong": { "provider": "anthropic", "model": "claude-opus-5-5", "on": null },
        });
        assert_eq!(
            send(&as_ada, Method::PUT, Some(saved.clone())).await,
            (StatusCode::OK, saved.clone())
        );
        assert_eq!(send(&as_ada, Method::GET, None).await.1, saved);
        assert_eq!(send(&as_bob, Method::GET, None).await.1, none);

        // A new choice replaces the old whole; a tier left out of it is unset.
        let fast = json!({ "fast": { "provider": "openai", "model": "gpt-6.1-mini" } });
        assert_eq!(
            send(&as_ada, Method::PUT, Some(fast)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            send(&as_ada, Method::GET, None).await.1,
            json!({
                "fast": { "provider": "openai", "model": "gpt-6.1-mini", "on": null },
                "standard": null,
                "strong": null,
            })
        );
        let tiers = db.call(move |conn| load(conn, ada)).await.unwrap();
        assert_eq!(tiers.get(Tier::Fast).unwrap().model, "gpt-6.1-mini");
        assert_eq!(tiers.get(Tier::Strong), None);
    }

    #[tokio::test]
    async fn a_tier_that_names_no_model_it_can_be_is_refused_and_changes_nothing() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| Ok(insert_user(conn, "ada@example.com")))
            .await
            .unwrap();
        let app = routes().layer(Extension(ada)).with_state(db.clone());
        let kept = json!({ "fast": null, "standard": { "provider": "openai", "model": "gpt-6.1", "on": null }, "strong": null });
        send(&app, Method::PUT, Some(kept.clone())).await;

        for (body, says) in [
            (
                json!({ "fast": { "provider": "nope", "model": "x" } }),
                "fast: unknown provider",
            ),
            (
                json!({ "strong": { "provider": "anthropic", "model": "claude opus" } }),
                "strong: ",
            ),
            (
                json!({ "fast": { "provider": "machine", "model": "qwen3:8b" } }),
                "fast: a machine's model needs on",
            ),
            (
                json!({ "fast": { "provider": "openai", "model": "gpt-6.1", "on": "TOWER" } }),
                "fast: on is for a machine's model, not OpenAI's",
            ),
        ] {
            let (status, reply) = send(&app, Method::PUT, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            let error = reply["error"].as_str().unwrap();
            assert!(error.starts_with(says), "{body}: {error}");
        }
        for body in [
            json!({ "quick": null }),
            json!({ "fast": { "provider": "openai" } }),
        ] {
            assert_eq!(
                send(&app, Method::PUT, Some(body)).await.0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        assert_eq!(send(&app, Method::GET, None).await.1, kept);
    }
}
