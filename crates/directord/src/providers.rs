//! The model providers Director can call, and the API for their keys. A small static registry:
//! a provider is where a session's model calls go and whose key pays for them.
//!
//! Keys are held by `keys::Keys`; this module only names the slots and checks what comes in.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::http::ApiError;
use crate::keys::Keys;
use crate::openrouter;

/// The provider a session starts on.
pub const DEFAULT_PROVIDER: &str = "openrouter";
/// Longest API key accepted, in characters.
const KEY_MAX_CHARS: usize = 1_000;

pub struct ProviderDef {
    pub id: &'static str,
    pub label: &'static str,
    /// The API root: model calls go to `{base_url}/chat/completions`.
    pub base_url: &'static str,
    pub keys: &'static [KeyDef],
}

pub struct KeyDef {
    /// The environment variable, which is also the slot's id in the API.
    pub name: &'static str,
    pub label: &'static str,
    pub used_for: &'static str,
}

const REGISTRY: &[ProviderDef] = &[ProviderDef {
    id: DEFAULT_PROVIDER,
    label: "OpenRouter",
    base_url: openrouter::BASE_URL,
    keys: &[
        KeyDef {
            name: openrouter::INFERENCE_KEY_VAR,
            label: "API key",
            used_for: "Model calls, and this key's own spend and limits.",
        },
        KeyDef {
            name: openrouter::MANAGEMENT_KEY_VAR,
            label: "Management key",
            used_for: "Balance, activity and provider keys on the Usage page. Read-only.",
        },
    ],
}];

pub fn all() -> &'static [ProviderDef] {
    REGISTRY
}

pub fn find(id: &str) -> Option<&'static ProviderDef> {
    REGISTRY.iter().find(|provider| provider.id == id)
}

/// The provider and slot named `name` (an environment variable), if there is one.
pub fn find_key(name: &str) -> Option<(&'static ProviderDef, &'static KeyDef)> {
    REGISTRY.iter().find_map(|provider| {
        provider
            .keys
            .iter()
            .find(|key| key.name == name)
            .map(|key| (provider, key))
    })
}

/// What to tell someone whose call needs the key in slot `name` and has none: both ways to set it.
pub fn missing_key_message(name: &str) -> String {
    match find_key(name) {
        Some((provider, key)) => format!(
            "No {} {}: add one in Settings → Providers or set {name}",
            provider.label, key.label
        ),
        None => format!("No key for {name}: add one in Settings → Providers or set {name}"),
    }
}

// ---------------------------------------------------------------------------------------------
// API types (generated to apps/web/app/bindings)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    pub keys: Vec<KeyInfo>,
}

/// A key slot as clients see it: where the key in use comes from and its last four characters,
/// never the key.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct KeyInfo {
    /// The environment variable; also the slot's id in the API.
    pub name: String,
    pub label: String,
    /// What needs this key.
    pub used_for: String,
    pub source: KeySource,
    /// The last four characters of the key in use. `None` when there is none, it is unreadable,
    /// or it is too short to show any of.
    pub last4: Option<String>,
    /// The environment also sets this slot (a saved key takes precedence over it).
    pub in_environment: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// Saved in the app.
    Saved,
    /// From the environment, or the `.env` file loaded into it.
    Environment,
    Missing,
    /// Saved in the app, but it doesn't open (`secret.key` was lost or replaced). Nothing is used
    /// for the slot until it is saved again or removed.
    Unreadable,
}

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------

/// The provider a session asks for, if it exists; the error is a message for the client.
pub fn check_provider(provider: &str) -> Result<&'static ProviderDef, String> {
    find(provider).ok_or_else(|| {
        format!(
            "unknown provider {:?}",
            provider.chars().take(60).collect::<String>()
        )
    })
}

/// The key to store: `raw` without surrounding whitespace. The error never repeats the key.
pub fn check_key(raw: &str) -> Result<&str, String> {
    let key = raw.trim();
    if key.is_empty() {
        Err("the key must not be blank".to_owned())
    } else if key.chars().count() > KEY_MAX_CHARS {
        Err(format!(
            "the key must be at most {KEY_MAX_CHARS} characters"
        ))
    } else if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Err("the key must not contain spaces or control characters".to_owned())
    } else {
        Ok(key)
    }
}

// ---------------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------------

/// The `/providers/*` routes.
///
/// Any signed-in account may manage keys. Today that is only the owner, since sign-up closes after
/// the first account; once invites exist, `save` and `remove` need an admin check.
pub fn routes() -> Router<Arc<Keys>> {
    Router::new()
        .route("/providers", get(list))
        .route("/providers/keys/{name}", put(save).delete(remove))
}

fn key_info(def: &KeyDef, keys: &Keys) -> KeyInfo {
    let state = keys.state(def.name);
    KeyInfo {
        name: def.name.to_owned(),
        label: def.label.to_owned(),
        used_for: def.used_for.to_owned(),
        source: state.source,
        last4: state.last4,
        in_environment: state.in_environment,
    }
}

fn unknown_key() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such key")
}

async fn list(State(keys): State<Arc<Keys>>) -> Json<Vec<ProviderInfo>> {
    Json(
        all()
            .iter()
            .map(|provider| ProviderInfo {
                id: provider.id.to_owned(),
                label: provider.label.to_owned(),
                keys: provider
                    .keys
                    .iter()
                    .map(|key| key_info(key, &keys))
                    .collect(),
            })
            .collect(),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveKey {
    key: String,
}

async fn save(
    State(keys): State<Arc<Keys>>,
    Path(name): Path<String>,
    Json(input): Json<SaveKey>,
) -> Result<Json<KeyInfo>, ApiError> {
    let (_, def) = find_key(&name).ok_or_else(unknown_key)?;
    let key = check_key(&input.key).map_err(ApiError::bad_request)?;
    keys.save(def.name, key).await?;
    Ok(Json(key_info(def, &keys)))
}

async fn remove(
    State(keys): State<Arc<Keys>>,
    Path(name): Path<String>,
) -> Result<Json<KeyInfo>, ApiError> {
    let (_, def) = find_key(&name).ok_or_else(unknown_key)?;
    keys.remove(def.name).await?;
    Ok(Json(key_info(def, &keys)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_trimmed_and_checked_without_echoing_them() {
        assert_eq!(check_key("  sk-abc \n"), Ok("sk-abc"));
        let too_long = "sk".repeat(501);
        for bad in ["", "  \t", "sk abc", "sk\u{0}abc", too_long.as_str()] {
            let err = check_key(bad).unwrap_err();
            assert!(!err.contains("sk"), "{err}");
        }
        assert!(check_key(&"k".repeat(KEY_MAX_CHARS)).is_ok());
    }

    #[test]
    fn only_registered_providers_pass() {
        assert_eq!(check_provider("openrouter").unwrap().label, "OpenRouter");
        assert!(
            check_provider("nope")
                .map(|provider| provider.id)
                .unwrap_err()
                .contains("unknown provider")
        );
    }

    #[test]
    fn a_missing_key_message_names_both_fixes() {
        assert_eq!(
            missing_key_message("OPENROUTER_API_KEY"),
            "No OpenRouter API key: add one in Settings → Providers or set OPENROUTER_API_KEY"
        );
        assert!(
            missing_key_message("OPENROUTER_MANAGEMENT_KEY").contains("OPENROUTER_MANAGEMENT_KEY")
        );
    }
}
