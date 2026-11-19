//! Which models an account's model picker shows. The account keeps a list of rules, each naming a
//! provider, optionally narrowed to a group, a family and a model (`families`), and saying
//! whether what it names is shown. The most specific rule that matches a model decides (model,
//! then family, then group, then provider); with none, the model is shown, so a rule written at
//! a family also covers models that appear later.
//!
//! The daemon stores and checks the rules, and applies them only where it chooses models itself
//! (`is_shown`, for `models_pick`). Clients apply them (the settings' tree and the picker), and
//! `/providers/{id}/models` still lists every model.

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

/// Most rules an account may keep. OpenRouter lists about 470 models, so this leaves room for a
/// rule on every one of several providers' models.
const MAX_RULES: usize = 5_000;
/// Longest group, family or model id in a rule, in characters (the longest model id a session
/// takes).
const FIELD_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct VisibilityRule {
    /// A provider id (`providers::find`).
    pub provider: String,
    /// OpenRouter's author, as `ProviderModel::group`. `None`: every group.
    pub group: Option<String>,
    /// A family, as `ProviderModel::family`. `None`: every family.
    pub family: Option<String>,
    /// A model id. `None`: every model.
    pub model: Option<String>,
    /// Whether the models the rule names are shown in the picker.
    pub shown: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ModelVisibility {
    pub rules: Vec<VisibilityRule>,
}

pub fn routes() -> Router<Db> {
    Router::new().route("/models/visibility", get(show).put(replace))
}

/// The signed-in account's rules; none until it saves some.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<ModelVisibility>, ApiError> {
    Ok(Json(db.call(move |conn| load(conn, user)).await?))
}

/// Replaces the account's whole list and answers with it. 400 for a rule that names no provider
/// we have, an empty or over-long field, a scope listed twice, or more than 5,000 rules.
async fn replace(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
    Json(input): Json<ModelVisibility>,
) -> Result<Json<ModelVisibility>, ApiError> {
    check(&input.rules).map_err(ApiError::bad_request)?;
    Ok(Json(db.call(move |conn| store(conn, user, input)).await?))
}

/// Whether `rules` show model `model` of `provider`, in `group` and `family` (`families`): what
/// the most specific rule that matches it says, and shown when none does. The browser's `isShown`
/// (apps/web/app/model-visibility.ts); the tests repeat its cases, so the two agree. `check`
/// refuses two rules with one scope, so there is no tie.
pub fn is_shown(
    rules: &[VisibilityRule],
    provider: &str,
    group: Option<&str>,
    family: &str,
    model: &str,
) -> bool {
    let matches = |rule: &&VisibilityRule| {
        rule.provider == provider
            && rule.group.as_deref().is_none_or(|g| Some(g) == group)
            && rule.family.as_deref().is_none_or(|f| f == family)
            && rule.model.as_deref().is_none_or(|m| m == model)
    };
    // Model beats family beats group beats provider.
    let specificity = |rule: &&VisibilityRule| {
        4 * u8::from(rule.model.is_some())
            + 2 * u8::from(rule.family.is_some())
            + u8::from(rule.group.is_some())
    };
    let decides = rules.iter().filter(matches).max_by_key(specificity);
    decides.is_none_or(|rule| rule.shown)
}

pub fn load(conn: &rusqlite::Connection, user: UserId) -> rusqlite::Result<ModelVisibility> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT rules FROM model_visibility WHERE user_id = ?1",
            [user.0],
            |row| row.get(0),
        )
        .optional()?;
    let rules = match stored {
        None => Vec::new(),
        Some(json) => serde_json::from_str(&json).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, err.into())
        })?,
    };
    Ok(ModelVisibility { rules })
}

fn store(
    conn: &rusqlite::Connection,
    user: UserId,
    visibility: ModelVisibility,
) -> rusqlite::Result<ModelVisibility> {
    let json = serde_json::to_string(&visibility.rules)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))?;
    conn.execute(
        "INSERT INTO model_visibility (user_id, rules) VALUES (?1, ?2)
         ON CONFLICT (user_id) DO UPDATE
         SET rules = excluded.rules, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
        params![user.0, json],
    )?;
    Ok(visibility)
}

/// Whether `rules` can be stored; the error is a message for the client.
fn check(rules: &[VisibilityRule]) -> Result<(), String> {
    if rules.len() > MAX_RULES {
        return Err(format!("at most {MAX_RULES} rules, got {}", rules.len()));
    }
    for (i, rule) in rules.iter().enumerate() {
        providers::check_provider(&rule.provider)?;
        for (name, value) in [
            ("group", &rule.group),
            ("family", &rule.family),
            ("model", &rule.model),
        ] {
            let Some(value) = value else { continue };
            if !(1..=FIELD_MAX_CHARS).contains(&value.chars().count()) {
                return Err(format!(
                    "rule {}: {name} must be 1 to {FIELD_MAX_CHARS} characters",
                    i + 1
                ));
            }
        }
        // Two rules with one scope would leave the winner to their order.
        if rules[..i].iter().any(|earlier| {
            (
                &earlier.provider,
                &earlier.group,
                &earlier.family,
                &earlier.model,
            ) == (&rule.provider, &rule.group, &rule.family, &rule.model)
        }) {
            return Err(format!(
                "rule {} repeats the scope of an earlier rule",
                i + 1
            ));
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

    fn rule(provider: &str, family: Option<&str>, shown: bool) -> VisibilityRule {
        VisibilityRule {
            provider: provider.to_owned(),
            group: None,
            family: family.map(str::to_owned),
            model: None,
            shown,
        }
    }

    async fn send(app: &Router, method: Method, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri("/models/visibility")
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
    async fn an_account_starts_with_no_rules_and_gets_back_what_it_saved() {
        let (db, ada, _) = two_users().await;
        let app = app_as(&db, ada);
        let (status, body) = send(&app, Method::GET, None).await;
        assert_eq!((status, body), (StatusCode::OK, json!({ "rules": [] })));

        let saved = json!({ "rules": [
            { "provider": "openai", "group": null, "family": "GPT 6.1", "model": null, "shown": true },
            { "provider": "openrouter", "group": "anthropic", "family": null, "model": null, "shown": false },
            { "provider": "openai", "group": null, "family": "GPT 6.1", "model": "gpt-6.1-terra", "shown": false },
        ] });
        let (status, body) = send(&app, Method::PUT, Some(saved.clone())).await;
        assert_eq!((status, &body), (StatusCode::OK, &saved));
        let (_, body) = send(&app, Method::GET, None).await;
        assert_eq!(body, saved);

        // A new list replaces the old one whole.
        let (status, _) = send(&app, Method::PUT, Some(json!({ "rules": [] }))).await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = send(&app, Method::GET, None).await;
        assert_eq!(body, json!({ "rules": [] }));
    }

    #[tokio::test]
    async fn each_account_sees_and_replaces_only_its_own_rules() {
        let (db, ada, bob) = two_users().await;
        let (as_ada, as_bob) = (app_as(&db, ada), app_as(&db, bob));
        let adas = json!({ "rules": [
            { "provider": "ollama", "group": null, "family": null, "model": null, "shown": false },
        ] });
        let bobs = json!({ "rules": [
            { "provider": "openai", "group": null, "family": null, "model": null, "shown": false },
        ] });
        assert_eq!(
            send(&as_ada, Method::PUT, Some(adas.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(
            send(&as_bob, Method::GET, None).await.1,
            json!({ "rules": [] })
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
        let kept = json!({ "rules": [
            { "provider": "ollama", "group": null, "family": null, "model": null, "shown": false },
        ] });
        send(&app, Method::PUT, Some(kept.clone())).await;

        let rule_with = |field: &str, value: Value| {
            let mut rule = json!({ "provider": "openai", "group": null, "family": null,
                                   "model": null, "shown": true });
            rule[field] = value;
            json!({ "rules": [rule] })
        };
        let too_long = "m".repeat(FIELD_MAX_CHARS + 1);
        let repeated = json!({ "rules": [
            { "provider": "openai", "group": null, "family": "GPT 6", "model": null, "shown": true },
            { "provider": "openai", "group": null, "family": "GPT 6", "model": null, "shown": false },
        ] });
        let many: Vec<Value> = (0..=MAX_RULES)
            .map(|i| {
                json!({ "provider": "openai", "group": null, "family": null,
                             "model": format!("model-{i}"), "shown": true })
            })
            .collect();
        for (why, body) in [
            ("unknown provider", rule_with("provider", json!("nope"))),
            ("empty family", rule_with("family", json!(""))),
            ("empty model", rule_with("model", json!(""))),
            ("long group", rule_with("group", json!(too_long))),
            ("long model", rule_with("model", json!(too_long))),
            ("repeated scope", repeated),
            ("too many", json!({ "rules": many })),
        ] {
            let (status, reply) = send(&app, Method::PUT, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
            assert!(reply["error"].is_string(), "{why}");
        }
        // Not JSON of this shape: refused by the extractor, not stored.
        for body in [
            json!({ "rules": [{ "shown": true }] }),
            json!({ "rules": [{ "provider": "openai", "group": null, "family": null,
                               "model": null, "shown": true, "extra": 1 }] }),
            json!({ "rules": "all" }),
        ] {
            let (status, _) = send(&app, Method::PUT, Some(body)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert_eq!(send(&app, Method::GET, None).await.1, kept);
    }

    #[test]
    fn the_limits_are_inclusive() {
        let max_len = VisibilityRule {
            model: Some("m".repeat(FIELD_MAX_CHARS)),
            ..rule("ollama", None, true)
        };
        assert!(check(&[max_len]).is_ok());
        let many: Vec<VisibilityRule> = (0..MAX_RULES)
            .map(|i| VisibilityRule {
                model: Some(format!("m{i}")),
                ..rule("openai", None, true)
            })
            .collect();
        assert!(check(&many).is_ok());
    }

    #[tokio::test]
    async fn deleting_an_account_deletes_its_rules() {
        let (db, ada, bob) = two_users().await;
        let kept = db
            .call(move |conn| {
                for user in [ada, bob] {
                    let rules = vec![rule("ollama", None, false)];
                    store(conn, user, ModelVisibility { rules })?;
                }
                conn.execute("DELETE FROM users WHERE id = ?1", [ada.0])?;
                Ok((load(conn, ada)?.rules.len(), load(conn, bob)?.rules.len()))
            })
            .await
            .unwrap();
        assert_eq!(kept, (0, 1));
    }

    /// A rule as `apps/web/scripts/check-model-visibility.mjs` writes one.
    fn scoped(
        provider: &str,
        group: Option<&str>,
        family: Option<&str>,
        model: Option<&str>,
        shown: bool,
    ) -> VisibilityRule {
        VisibilityRule {
            provider: provider.into(),
            group: group.map(str::to_owned),
            family: family.map(str::to_owned),
            model: model.map(str::to_owned),
            shown,
        }
    }

    // The cases of `isShown` in apps/web/scripts/check-model-visibility.mjs, in its order.

    #[test]
    fn with_no_rule_a_model_is_shown() {
        assert!(is_shown(&[], "openai", None, "GPT 6", "gpt-6"));
    }

    #[test]
    fn a_provider_rule_covers_all_its_models_and_no_other_providers() {
        let rules = [scoped("openai", None, None, None, false)];
        assert!(!is_shown(&rules, "openai", None, "GPT 6", "gpt-6"));
        let haiku = "claude-haiku-5-5";
        assert!(is_shown(&rules, "anthropic", None, "Claude 5.5", haiku));
    }

    #[test]
    fn the_most_specific_rule_wins_whatever_the_order() {
        let provider = scoped("openrouter", None, None, None, false);
        let group = scoped("openrouter", Some("openai"), None, None, true);
        let family = scoped("openrouter", Some("openai"), Some("GPT 6"), None, false);
        let luna = "openai/gpt-6-luna";
        let model = scoped(
            "openrouter",
            Some("openai"),
            Some("GPT 6"),
            Some(luna),
            true,
        );
        let openai = Some("openai");
        for rules in [
            [&provider, &group, &family, &model],
            [&model, &family, &group, &provider],
            [&family, &provider, &model, &group],
        ] {
            let rules: Vec<VisibilityRule> = rules.into_iter().cloned().collect();
            assert!(is_shown(&rules, "openrouter", openai, "GPT 6", luna));
            let terra = "openai/gpt-6-terra";
            assert!(!is_shown(&rules, "openrouter", openai, "GPT 6", terra));
            assert!(is_shown(
                &rules,
                "openrouter",
                openai,
                "GPT 5",
                "openai/gpt-5"
            ));
            let gemini = "google/gemini-3.5-pro";
            let google = Some("google");
            assert!(!is_shown(
                &rules,
                "openrouter",
                google,
                "Gemini 3.5",
                gemini
            ));
        }
    }

    #[test]
    fn a_family_rule_covers_a_model_that_appears_later() {
        let only55 = [
            scoped("anthropic", None, None, None, false),
            scoped("anthropic", None, Some("Claude 5.5"), None, true),
        ];
        let opus55 = "claude-opus-5-5";
        assert!(is_shown(&only55, "anthropic", None, "Claude 5.5", opus55));
        let opus45 = "claude-opus-4-5";
        assert!(!is_shown(&only55, "anthropic", None, "Claude 4.5", opus45));
    }

    #[test]
    fn a_family_rule_names_a_group_only_when_the_rule_does() {
        let rules = [scoped("openrouter", None, Some("GPT 6"), None, false)];
        let (openai, azure) = (Some("openai"), Some("azure"));
        assert!(!is_shown(
            &rules,
            "openrouter",
            openai,
            "GPT 6",
            "openai/gpt-6"
        ));
        assert!(!is_shown(
            &rules,
            "openrouter",
            azure,
            "GPT 6",
            "azure/gpt-6"
        ));
        let in_group = [scoped(
            "openrouter",
            Some("openai"),
            Some("GPT 6"),
            None,
            false,
        )];
        assert!(is_shown(
            &in_group,
            "openrouter",
            azure,
            "GPT 6",
            "azure/gpt-6"
        ));
    }
}
