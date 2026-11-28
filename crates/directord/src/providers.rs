//! The model providers Director can call, and the API for their keys and models. A small static
//! registry: a provider is where a session's model calls go and whose key pays for them.
//!
//! Keys are held by `keys::Keys` and calls are made by `inference::Inference`; this module names
//! the providers and their key slots, and checks what comes in.

use std::fmt;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use director_machine::harness::HarnessKind;

use crate::anthropic;
use crate::auth::UserId;
use crate::chat_completions::ChatError;
use crate::http::ApiError;
use crate::inference::{Inference, ProviderModels, list_failure};
use crate::machines::{self, ModelAccess};
use crate::openrouter;
use crate::pricing;
use crate::relay::RelayError;
use crate::teams::Team;

/// The provider a session starts on.
pub const DEFAULT_PROVIDER: &str = "openrouter";
/// Longest API key accepted, in characters.
const KEY_MAX_CHARS: usize = 1_000;
/// Longest model id accepted for a provider whose ids aren't `author/slug`, in characters.
pub(crate) const MODEL_MAX_CHARS: usize = 200;

pub struct ProviderDef {
    pub id: &'static str,
    pub label: &'static str,
    /// Where its API is.
    pub base: Base,
    pub keys: &'static [KeyDef],
    /// The slot whose key pays for model calls (one of `keys`). `None`: calls need no key.
    pub inference_key: Option<&'static str>,
    pub wire: Wire,
    pub pricing: Pricing,
}

pub struct KeyDef {
    /// The environment variable, which is also the slot's id in the API.
    pub name: &'static str,
    pub label: &'static str,
    pub used_for: &'static str,
    /// The request header this slot's value goes in on every call to the provider, when it is
    /// set. `None` for the inference key (each wire sends it its own way) and for keys that model
    /// calls don't use.
    pub header: Option<&'static str>,
}

/// Where a provider's API is.
#[derive(Clone, Copy)]
pub enum Base {
    /// This API root, e.g. `https://api.openai.com/v1`.
    Fixed(&'static str),
    /// The API root this environment variable sets: a model server the server's owner runs. Unset,
    /// the provider is off. When set, only the owner's teams use it (`Inference::base_for`). Only
    /// a provider with no key has one: a key must never follow a variable to another host.
    Variable(&'static str),
    /// The model server one of the caller's machines offers (`director-machine models`), reached
    /// through that machine's link; this server never learns its address. Keyless too.
    Machine,
    /// A coding CLI on the chat's own machine (`director-machine harness add`), signed in there
    /// by its owner: the chat's turns run in it (`chat::harness_turn`), not through a model API.
    Harness(HarnessKind),
}

/// Why a team can't make a provider's calls now. `Display` says what would fix it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReady {
    /// The key slot its calls need is empty (named by its variable).
    NoKey(&'static str),
    /// Its `Base::Variable` is unset on this server: the provider is off.
    Off {
        label: &'static str,
        var: &'static str,
    },
    /// It is the server owner's model server, and the team isn't one of the owner's.
    OwnersOnly { label: &'static str },
    /// Provider `machine` with no machine: the one its model was on was removed.
    NoMachine,
    /// Provider `machine`, on a machine the chat may not use now (`machines::model_access`).
    NotShared,
    /// The machine is linked but offers no model server.
    NoModels,
    /// A harness provider, which takes no model call: its turns run in the CLI on the chat's
    /// machine (`chat::harness_turn`).
    Harness { label: &'static str },
    /// The chat's machine doesn't offer this harness (`director-machine harness add <name>`).
    NoHarness {
        label: &'static str,
        name: &'static str,
    },
    /// The chat's machine offers it, with problems: not signed in, the sandbox isn't set up.
    HarnessProblem { label: &'static str },
}

impl fmt::Display for NotReady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            NotReady::NoKey(slot) => f.write_str(&missing_key_message(slot)),
            NotReady::Off { label, var } => {
                write!(f, "{label} isn't set up on this server: {var} is unset")
            }
            NotReady::OwnersOnly { label } => {
                write!(f, "{label} on this server is for the server owner's teams")
            }
            NotReady::NoMachine => f.write_str(
                "This chat's model was on a machine that was removed; pick another model",
            ),
            NotReady::NotShared => f.write_str(
                "This chat's model machine isn't shared with its team; pick another model",
            ),
            NotReady::NoModels => f.write_str(
                "the machine offers no models; run `director-machine models <url>` on it",
            ),
            NotReady::Harness { label } => write!(
                f,
                "{label} runs on a machine for a hired worker; it takes no model calls here"
            ),
            NotReady::NoHarness { label, name } => write!(
                f,
                "{label} isn't offered on this chat's machine: run `director-machine harness \
                 add {name}` there"
            ),
            NotReady::HarnessProblem { label } => write!(
                f,
                "{label} can't run on this chat's machine now: Settings → Machines says why"
            ),
        }
    }
}

/// The API a provider's model calls use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    /// OpenAI-compatible chat completions (`chat_completions`), in this provider's dialect.
    ChatCompletions(Dialect),
    /// OpenAI's Responses API (`openai`).
    OpenAiResponses,
    /// Anthropic's Messages API (`anthropic`).
    AnthropicMessages,
    /// A CLI's own protocol, over its machine's link (`harness`): no request this server builds.
    Harness,
}

/// Where OpenAI-compatible endpoints differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// Reports each call's cost, and wants its `reasoning_details` passed back.
    OpenRouter,
    /// Ollama's compatibility layer, which llama.cpp's server, vLLM and LM Studio also take:
    /// `max_tokens` rather than `max_completion_tokens`, and no key.
    Ollama,
}

/// How a provider's calls get a cost.
#[derive(Clone, Copy)]
pub enum Pricing {
    /// The provider reports each call's cost (OpenRouter's `usage.cost`).
    Reported,
    /// Estimated from OpenRouter's public price list (`pricing`): a model is priced as the
    /// catalog entry `{author}/{slug(id)}`, or the entry whose dated id is `{author}/{id}`.
    Catalog {
        author: &'static str,
        slug: fn(&str) -> String,
    },
    /// Calls cost nothing here: a model server the server's owner runs, or one the caller's own
    /// machine offers.
    Free,
    /// Paid by the owner's own subscription to the CLI, signed in on their machine: nothing here,
    /// and no budget or allowance is spent.
    Subscription,
}

const REGISTRY: &[ProviderDef] = &[
    ProviderDef {
        id: DEFAULT_PROVIDER,
        label: "OpenRouter",
        base: Base::Fixed(openrouter::BASE_URL),
        keys: &[
            KeyDef {
                name: openrouter::INFERENCE_KEY_VAR,
                label: "API key",
                used_for: "For model calls.",
                header: None,
            },
            KeyDef {
                name: openrouter::MANAGEMENT_KEY_VAR,
                label: "Management key",
                used_for: "Optional. Shows the balance.",
                header: None,
            },
        ],
        inference_key: Some(openrouter::INFERENCE_KEY_VAR),
        wire: Wire::ChatCompletions(Dialect::OpenRouter),
        pricing: Pricing::Reported,
    },
    ProviderDef {
        id: "anthropic",
        label: "Anthropic",
        base: Base::Fixed(anthropic::BASE_URL),
        keys: &[
            KeyDef {
                name: anthropic::KEY_VAR,
                label: "API key",
                used_for: "For model calls.",
                header: None,
            },
            KeyDef {
                name: anthropic::WORKSPACE_VAR,
                label: "Workspace ID",
                used_for: "Only for a key not scoped to one workspace. Starts with wrkspc_.",
                header: Some(anthropic::WORKSPACE_HEADER),
            },
        ],
        inference_key: Some(anthropic::KEY_VAR),
        wire: Wire::AnthropicMessages,
        pricing: Pricing::Catalog {
            author: "anthropic",
            slug: pricing::anthropic_slug,
        },
    },
    ProviderDef {
        id: "openai",
        label: "OpenAI",
        base: Base::Fixed("https://api.openai.com/v1"),
        keys: &[KeyDef {
            name: OPENAI_KEY_VAR,
            label: "API key",
            used_for: "For model calls.",
            header: None,
        }],
        inference_key: Some(OPENAI_KEY_VAR),
        wire: Wire::OpenAiResponses,
        pricing: Pricing::Catalog {
            author: "openai",
            slug: pricing::openai_slug,
        },
    },
    ProviderDef {
        id: "ollama",
        label: "Ollama",
        base: Base::Variable("DIRECTOR_OLLAMA_URL"),
        keys: &[],
        inference_key: None,
        wire: Wire::ChatCompletions(Dialect::Ollama),
        pricing: Pricing::Free,
    },
    ProviderDef {
        id: MACHINE_PROVIDER,
        label: "Machines",
        base: Base::Machine,
        keys: &[],
        inference_key: None,
        wire: Wire::ChatCompletions(Dialect::Ollama),
        pricing: Pricing::Free,
    },
    ProviderDef {
        id: CLAUDE_CODE_PROVIDER,
        label: "Claude Code",
        base: Base::Harness(HarnessKind::Claude),
        keys: &[],
        inference_key: None,
        wire: Wire::Harness,
        pricing: Pricing::Subscription,
    },
    ProviderDef {
        id: CODEX_PROVIDER,
        label: "Codex",
        base: Base::Harness(HarnessKind::Codex),
        keys: &[],
        inference_key: None,
        wire: Wire::Harness,
        pricing: Pricing::Subscription,
    },
];

/// The providers whose "model" is a coding CLI on the chat's machine (`Base::Harness`).
pub const CLAUDE_CODE_PROVIDER: &str = "claude-code";
pub const CODEX_PROVIDER: &str = "codex";

/// The harness provider `id` names, if it names one.
pub fn harness_of(id: &str) -> Option<HarnessKind> {
    match find(id)?.base {
        Base::Harness(kind) => Some(kind),
        _ => None,
    }
}

const OPENAI_KEY_VAR: &str = "OPENAI_API_KEY";
/// The provider whose models run on one of the caller's machines (`Base::Machine`).
pub const MACHINE_PROVIDER: &str = "machine";

/// A service that isn't a model provider, whose calls a tool makes with a team's key. Its slots
/// are saved, read and shown as a provider's are.
pub struct ServiceDef {
    /// Also what its spend is recorded under (`tool_spend.provider`).
    pub id: &'static str,
    pub label: &'static str,
    pub keys: &'static [KeyDef],
}

/// Tavily's search API, for `web_search` (`web`).
pub const TAVILY: &str = "tavily";
pub const TAVILY_KEY_VAR: &str = "TAVILY_API_KEY";

const SERVICES: &[ServiceDef] = &[ServiceDef {
    id: TAVILY,
    label: "Tavily",
    keys: &[KeyDef {
        name: TAVILY_KEY_VAR,
        label: "API key",
        used_for: "For web_search.",
        header: None,
    }],
}];

pub fn all() -> &'static [ProviderDef] {
    REGISTRY
}

pub fn services() -> &'static [ServiceDef] {
    SERVICES
}

pub fn find(id: &str) -> Option<&'static ProviderDef> {
    REGISTRY.iter().find(|provider| provider.id == id)
}

/// The label of provider or service `id`, as spend rows name it: the id itself for one a later
/// build dropped.
pub fn label_of(id: &str) -> &str {
    find(id)
        .map(|provider| provider.label)
        .or_else(|| {
            SERVICES
                .iter()
                .find(|service| service.id == id)
                .map(|service| service.label)
        })
        .unwrap_or(id)
}

/// Every key slot, each with the label of the provider or service it belongs to.
pub fn key_slots() -> impl Iterator<Item = (&'static str, &'static KeyDef)> {
    let providers = REGISTRY
        .iter()
        .flat_map(|provider| provider.keys.iter().map(|key| (provider.label, key)));
    let services = SERVICES
        .iter()
        .flat_map(|service| service.keys.iter().map(|key| (service.label, key)));
    providers.chain(services)
}

/// The slot named `name` (an environment variable), with the label of its provider or service, if
/// there is one.
pub fn find_key(name: &str) -> Option<(&'static str, &'static KeyDef)> {
    key_slots().find(|(_, key)| key.name == name)
}

/// What to tell someone whose call needs the key in slot `name` and has none: where to add it.
/// Not the environment variable: on a hosted server only its operator can set one, and the
/// README lists them.
pub fn missing_key_message(name: &str) -> String {
    match find_key(name) {
        Some((owner, key)) => format!("No {owner} {}: add one in Settings → Providers.", key.label),
        None => format!("No key for {name}: add one in Settings → Providers."),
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
    /// Where model calls go.
    pub base_url: String,
    /// The slot (one of `keys`) whose key pays for model calls. `None`: calls need no key.
    pub inference_key: Option<String>,
    pub pricing: ProviderPricing,
    pub keys: Vec<KeyInfo>,
}

/// A service's key slots, as Settings → Providers shows them after the providers.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ServiceInfo {
    pub id: String,
    pub label: String,
    pub keys: Vec<KeyInfo>,
}

/// How a provider's calls get a cost: `reported` by the provider on each call (OpenRouter),
/// `estimated` from OpenRouter's public price list (Anthropic, OpenAI), or `free` (a model server
/// the server's owner runs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ProviderPricing {
    Reported,
    Estimated,
    Free,
    /// Paid by the account's own subscription to a coding CLI: nothing here.
    Subscription,
}

impl Pricing {
    fn kind(self) -> ProviderPricing {
        match self {
            Pricing::Reported => ProviderPricing::Reported,
            Pricing::Catalog { .. } => ProviderPricing::Estimated,
            Pricing::Free => ProviderPricing::Free,
            Pricing::Subscription => ProviderPricing::Subscription,
        }
    }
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
    /// it is too short to show any of, or the caller doesn't manage the team (a member of it).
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

/// Whether `model` can be one of `provider`'s model ids; the error is a message for the client.
/// OpenRouter's are `author/slug` (`openrouter::check_model_id`). The others' are 1 to 200 characters
/// of letters, digits and `._:/@+~-`, which covers `claude-haiku-5-5`, `gpt-5.4-nano` and
/// Ollama's `llama3.2:3b` or `hf.co/org/model:Q4_K_M`. Whether the model exists is the
/// provider's to say, on the first call.
pub fn check_model(provider: &ProviderDef, model: &str) -> Result<(), String> {
    if provider.id == DEFAULT_PROVIDER {
        return openrouter::check_model_id(model);
    }
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"._:/@+~-".contains(&b);
    if (1..=MODEL_MAX_CHARS).contains(&model.len()) && model.bytes().all(allowed) {
        Ok(())
    } else {
        Err(format!(
            "invalid {} model id {:?}: 1 to {MODEL_MAX_CHARS} characters of letters, digits and \
             . _ : / @ + ~ -",
            provider.label,
            model.chars().take(60).collect::<String>()
        ))
    }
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

/// The `/providers/*` routes, each about the team the request works in (`?team=`, else the
/// caller's personal team): its keys, and the models they reach. Anyone who may use the team sees
/// where each key comes from; only its org's owners and admins (`Team::managed`) save or remove
/// one, or see its last four characters. A provider the team can't use whatever key it saves (off
/// on this server, or the owner's own) isn't listed.
pub fn routes() -> Router<Arc<Inference>> {
    Router::new()
        .route("/providers", get(list))
        .route("/providers/services", get(list_services))
        .route("/providers/{id}/models", get(models))
        .route("/providers/keys/{name}", put(save).delete(remove))
        .route("/machines/{id}/models", get(machine_models))
}

fn key_info(def: &KeyDef, keys: &crate::keys::Keys, team: Team) -> KeyInfo {
    let state = keys.state(team, def.name);
    KeyInfo {
        name: def.name.to_owned(),
        label: def.label.to_owned(),
        used_for: def.used_for.to_owned(),
        source: state.source,
        // Members use a team's keys without seeing any of them.
        last4: state.last4.filter(|_| team.manages),
        in_environment: state.in_environment,
    }
}

fn unknown_key() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no such key")
}

async fn list(State(inference): State<Arc<Inference>>, team: Team) -> Json<Vec<ProviderInfo>> {
    Json(
        all()
            .iter()
            .filter_map(|provider| {
                Some(ProviderInfo {
                    id: provider.id.to_owned(),
                    label: provider.label.to_owned(),
                    base_url: inference.base_for(team, provider).ok()?.to_string(),
                    inference_key: provider.inference_key.map(str::to_owned),
                    pricing: provider.pricing.kind(),
                    keys: provider
                        .keys
                        .iter()
                        .map(|key| key_info(key, inference.keys(), team))
                        .collect(),
                })
            })
            .collect(),
    )
}

/// The services' key slots for the team, as `list` gives the providers'.
async fn list_services(
    State(inference): State<Arc<Inference>>,
    team: Team,
) -> Json<Vec<ServiceInfo>> {
    Json(
        services()
            .iter()
            .map(|service| ServiceInfo {
                id: service.id.to_owned(),
                label: service.label.to_owned(),
                keys: service
                    .keys
                    .iter()
                    .map(|key| key_info(key, inference.keys(), team))
                    .collect(),
            })
            .collect(),
    )
}

/// Every model the provider lists, with prices where known. 404 for an unknown provider, and for
/// `machine` and the harnesses, whose models are listed per machine; 503 without the key the list needs, 504 when
/// the provider doesn't answer in time, 502 for any other failure.
async fn models(
    State(inference): State<Arc<Inference>>,
    team: Team,
    Path(id): Path<String>,
) -> Result<Json<ProviderModels>, ApiError> {
    let provider = find(&id)
        .filter(|provider| !matches!(provider.base, Base::Machine | Base::Harness(_)))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such provider"))?;
    let listed = inference.models(team, provider).await;
    Ok(Json(
        listed.map_err(|err| list_error(provider.label, &err))?,
    ))
}

/// `GET /api/machines/:id/models?team=`: the models a machine offers (`director-machine models`),
/// free, each with the window its owner stated, for the caller's chats in the team (`Team`: their
/// personal team without `?team=`). 404 when those chats may not use it
/// (`machines::model_access`); 503 while it is offline or offers no models; 504 when it doesn't
/// answer in 20 s; 502 for any other failure.
async fn machine_models(
    State(inference): State<Arc<Inference>>,
    Extension(user): Extension<UserId>,
    team: Team,
    Path(id): Path<i64>,
) -> Result<Json<ProviderModels>, ApiError> {
    let machine = match inference.machines().model_access(user, team.id, id).await? {
        ModelAccess::Usable(machine) => machine,
        ModelAccess::NotShared | ModelAccess::Gone => {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such machine"));
        }
    };
    if !inference.machines().is_online(id) {
        let why = machines::unavailable(&machine.name, &RelayError::Offline);
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why));
    }
    let listed = inference.machine_models(&machine).await;
    Ok(Json(listed.map_err(|err| list_error(&machine.name, &err))?))
}

/// A failed model list as the API answers it, `source` being what was asked.
fn list_error(source: &str, err: &ChatError) -> ApiError {
    let status = match err {
        ChatError::NotConfigured(_) => StatusCode::SERVICE_UNAVAILABLE,
        ChatError::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, list_failure(source, err))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveKey {
    key: String,
}

async fn save(
    State(inference): State<Arc<Inference>>,
    team: Team,
    Path(name): Path<String>,
    Json(input): Json<SaveKey>,
) -> Result<Json<KeyInfo>, ApiError> {
    let team = team.managed()?;
    let (_, def) = find_key(&name).ok_or_else(unknown_key)?;
    let key = check_key(&input.key).map_err(ApiError::bad_request)?;
    inference.keys().save(team, def.name, key).await?;
    Ok(Json(key_info(def, inference.keys(), team)))
}

async fn remove(
    State(inference): State<Arc<Inference>>,
    team: Team,
    Path(name): Path<String>,
) -> Result<Json<KeyInfo>, ApiError> {
    let team = team.managed()?;
    let (_, def) = find_key(&name).ok_or_else(unknown_key)?;
    inference.keys().remove(team, def.name).await?;
    Ok(Json(key_info(def, inference.keys(), team)))
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::{Value, json};
    use std::sync::Arc;

    use super::*;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, api_only, json_of, send, send_with, sign_up_as, signed_in, signed_in_over,
        test_state, test_state_with_env,
    };
    use crate::{openrouter, providers};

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
    fn the_registry_is_consistent() {
        for (i, provider) in all().iter().enumerate() {
            assert!(
                all()[..i].iter().all(|other| other.id != provider.id),
                "{} twice",
                provider.id
            );
            // The key that pays for calls is one of the provider's own slots.
            if let Some(slot) = provider.inference_key {
                assert!(provider.keys.iter().any(|key| key.name == slot), "{slot}");
            }
            // A key only ever goes to a fixed https root, never where a variable points nor to
            // a machine.
            let keyless = provider.inference_key.is_none() && provider.keys.is_empty();
            match provider.base {
                Base::Fixed(url) => assert!(url.starts_with("https://") || keyless, "{url}"),
                Base::Variable(var) => assert!(keyless, "{var}"),
                // Reached through a machine, which forwards chat completions alone.
                Base::Machine => assert!(
                    keyless && matches!(provider.wire, Wire::ChatCompletions(_)),
                    "{}",
                    provider.id
                ),
                // A CLI on a machine, signed in there: no key here, and no request this server
                // builds.
                Base::Harness(_) => assert!(
                    keyless
                        && provider.wire == Wire::Harness
                        && matches!(provider.pricing, Pricing::Subscription),
                    "{}",
                    provider.id
                ),
            }
        }
        let slots: Vec<&str> = all()
            .iter()
            .flat_map(|provider| provider.keys.iter().map(|key| key.name))
            .collect();
        for (i, slot) in slots.iter().enumerate() {
            assert!(!slots[..i].contains(slot), "{slot} twice");
        }
    }

    #[test]
    fn model_ids_are_checked_against_their_provider() {
        let provider = |id| find(id).unwrap();
        assert!(check_model(provider("openrouter"), "anthropic/claude-haiku-5.5").is_ok());
        // OpenRouter's ids need an author; the others' don't.
        assert!(check_model(provider("openrouter"), "claude-haiku-5-5").is_err());
        for (id, model) in [
            ("anthropic", "claude-haiku-5-5"),
            ("openai", "gpt-5.4-nano-2026-03-17"),
            ("ollama", "llama3.2:3b"),
            ("ollama", "hf.co/org/model:Q4_K_M"),
        ] {
            assert!(check_model(provider(id), model).is_ok(), "{model}");
        }
        let too_long = "m".repeat(MODEL_MAX_CHARS + 1);
        for bad in ["", "has space", "a\"b", "x\ny", too_long.as_str()] {
            let err = check_model(provider("anthropic"), bad).unwrap_err();
            assert!(err.contains("Anthropic"), "{err}");
        }
        assert!(check_model(provider("anthropic"), &"m".repeat(MODEL_MAX_CHARS)).is_ok());
    }

    #[tokio::test]
    async fn the_owners_model_server_is_listed_only_when_set_and_only_to_the_owners_teams() {
        let keys = crate::keys::Keys::detached(&[]);
        let listed = |ollama: Option<reqwest::Url>, team: Team| {
            let nowhere: reqwest::Url = "http://127.0.0.1:9".parse().unwrap();
            let openrouter = openrouter::OpenRouter::new(nowhere.clone(), Arc::clone(&keys));
            let machines =
                crate::machines::Machines::new(crate::db::Db::open_in_memory().unwrap(), None);
            let inference = Inference::new(
                Arc::clone(&keys),
                pricing::PriceBook::new(Arc::new(openrouter.unwrap())),
                "vendor/model".into(),
                Arc::new(machines),
                move |provider| match provider.base {
                    Base::Fixed(_) => Some(nowhere.clone()),
                    Base::Variable(_) => ollama.clone(),
                    Base::Machine | Base::Harness(_) => None,
                },
            );
            async move {
                let Json(listing) = list(State(Arc::new(inference)), team).await;
                listing.into_iter().map(|info| info.id).collect::<Vec<_>>()
            }
        };
        let other = Team {
            id: 2,
            deployment_keys: false,
            manages: true,
        };
        let fixed = ["openrouter", "anthropic", "openai"];
        for team in [Team::FIRST, other] {
            assert_eq!(listed(None, team).await, fixed);
        }
        let set: reqwest::Url = "http://models.example:8080/v1".parse().unwrap();
        let with_it = [&fixed[..], &["ollama"]].concat();
        assert_eq!(listed(Some(set.clone()), Team::FIRST).await, with_it);
        assert_eq!(listed(Some(set), other).await, fixed);
    }

    #[test]
    fn a_missing_key_message_says_where_to_add_one_and_names_no_variable() {
        assert_eq!(
            missing_key_message("OPENROUTER_API_KEY"),
            "No OpenRouter API key: add one in Settings → Providers."
        );
        assert_eq!(
            missing_key_message("OPENROUTER_MANAGEMENT_KEY"),
            "No OpenRouter Management key: add one in Settings → Providers."
        );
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
}
