//! OpenRouter's account and catalog API, read-only. This is the only module that talks to it;
//! inference goes through a different client. Every call is a GET with a timeout, a body cap and
//! no retries (the UI has a Retry button), and every answer is parsed into the types below once,
//! here.
//!
//! Keys come from the key store (`keys`): `OPENROUTER_API_KEY` for inference, and
//! `OPENROUTER_MANAGEMENT_KEY` for account calls, each saved in the app or set in the
//! environment. Each call sends only the key it needs, and only to the fixed base URL. Nothing is
//! cached: every call reads OpenRouter live.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use reqwest::{Client, Url};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::chat_completions::Effort;
use crate::http::ApiError;
use crate::keys::Keys;
use crate::money::UsdNanos;
use crate::providers::missing_key_message;
use crate::secret::Secret;
use crate::teams::Team;

/// OpenRouter's API root. The chat's model calls go to `{BASE_URL}/chat/completions`.
pub const BASE_URL: &str = "https://openrouter.ai/api/v1";
/// The key slots (see `keys`), named by their environment variables.
pub const INFERENCE_KEY_VAR: &str = "OPENROUTER_API_KEY";
pub const MANAGEMENT_KEY_VAR: &str = "OPENROUTER_MANAGEMENT_KEY";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The whole of a request, from connecting to the last byte of the body.
pub(crate) const TOTAL_TIMEOUT: Duration = Duration::from_secs(20);
/// The catalog is under 1 MiB today.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Longest piece of OpenRouter's own error text passed on to the UI.
const UPSTREAM_MESSAGE_CHARS: usize = 300;
/// Provider keys fetched per call; the UI shows `ByokKeys::total` so a longer list is visible.
const BYOK_PAGE_LIMIT: u32 = 100;
/// A price in dollars per token times 10^15 is nanodollars per million tokens (1e9 * 1e6).
const PRICE_DECIMAL_SHIFT: i32 = 15;

// ---------------------------------------------------------------------------------------------
// API types (generated to apps/web/app/bindings)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct KeyStatus {
    /// OpenRouter's masked form of the key, e.g. `sk-or-v1-au7...890`.
    pub label: String,
    pub is_free_tier: bool,
    /// Spend in OpenRouter credits.
    pub spend: PeriodSpend,
    /// Spend charged by the provider on your own key (BYOK).
    pub byok_spend: PeriodSpend,
    /// The key's own limit. `None`: no limit on this key.
    pub limit: Option<KeyLimit>,
    /// Every budget layer, in the order OpenRouter enforces them.
    pub budgets: Vec<Budget>,
    /// The budget that blocks requests first. `None`: nothing is budgeted.
    pub effective_budget: Option<Budget>,
    pub free_model_requests_today: FreeModelRequests,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PeriodSpend {
    pub today: UsdNanos,
    pub this_week: UsdNanos,
    pub this_month: UsdNanos,
    pub all_time: UsdNanos,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct KeyLimit {
    pub limit: UsdNanos,
    pub remaining: UsdNanos,
    /// How often the limit resets (`daily`, `weekly`, `monthly`). `None`: never.
    pub reset: Option<String>,
    pub includes_byok: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Budget {
    /// Whose budget this is, e.g. `member`, `key`. OpenRouter adds values over time.
    pub scope: String,
    pub limit: UsdNanos,
    pub spent: UsdNanos,
    pub remaining: UsdNanos,
    /// Reset interval, e.g. `weekly`. `None`: never.
    pub reset: Option<String>,
    /// UTC time of the next reset, as OpenRouter sends it.
    pub resets_at: Option<String>,
    pub includes_byok: bool,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct FreeModelRequests {
    pub used: u32,
    pub limit: u32,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Balance {
    pub purchased: UsdNanos,
    pub used: UsdNanos,
    pub remaining: UsdNanos,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ActivitySummary {
    /// First and last UTC day (`YYYY-MM-DD`) that has activity. `None` when there is none.
    pub first_day: Option<String>,
    pub last_day: Option<String>,
    /// One entry per model over the whole window, highest spend first.
    pub by_model: Vec<ModelUsage>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModelUsage {
    pub model: String,
    pub spend: UsdNanos,
    pub byok_spend: UsdNanos,
    pub requests: u64,
    pub byok_requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ByokKeys {
    /// How many provider keys the account has; `keys` holds at most the first 100.
    pub total: u32,
    pub keys: Vec<ByokKey>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ByokKey {
    pub provider: String,
    /// The name given when the key was attached. OpenRouter doesn't require one.
    pub name: Option<String>,
    /// OpenRouter's masked form of the provider key.
    pub label: String,
    pub disabled: bool,
    pub created_at: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModelCatalog {
    pub models: Vec<ModelSummary>,
    /// Entries the daemon couldn't parse; they are left out of `models`.
    pub skipped: Vec<SkippedModel>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SkippedModel {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, TS)]
#[ts(export)]
pub struct ModelSummary {
    /// A valid `ModelId`: `author/slug`.
    pub id: String,
    pub name: String,
    pub context_length: u32,
    /// Most tokens a reply may use, as the endpoint OpenRouter routes to first allows
    /// (`top_provider.max_completion_tokens`); `None` when the catalog doesn't say.
    pub max_output_tokens: Option<u32>,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    /// `"tools"` is in the model's `supported_parameters`: it can be offered tools. A model
    /// whose entry lists no parameters is reported as not supporting them.
    pub supports_tools: bool,
    pub prices: TokenPrices,
    /// The thinking levels it takes (`reasoning.supported_efforts`), strongest first. Just `none`
    /// when thinking is only on or off, and empty when it doesn't think or there is nothing to
    /// pick (see `RawReasoning::efforts`).
    pub efforts: Vec<Effort>,
    /// The level OpenRouter uses when a request names none (`reasoning.default_effort`).
    pub default_effort: Option<Effort>,
}

#[derive(Clone, Debug, Serialize, TS)]
#[ts(export)]
pub struct TokenPrices {
    pub prompt: Price,
    pub completion: Price,
    pub cache_read: Option<Price>,
    pub cache_write: Option<Price>,
    /// Prompts longer than this many tokens cost more (OpenRouter's price `overrides`; the
    /// lowest threshold if there are several). `None`: one price at every length.
    pub higher_above_prompt_tokens: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind")]
pub enum Price {
    /// Nanodollars per million tokens. Zero is free.
    PerMillionTokens { usd_nanos: UsdNanos },
    /// OpenRouter reports `-1`: the price depends on the model the router picks.
    Variable,
}

/// A catalog entry with what estimating a call's cost needs (`pricing`). Not sent to clients.
#[derive(Clone, Debug)]
pub struct PricedModel {
    pub summary: ModelSummary,
    /// Prices for longer prompts, lowest threshold first.
    pub tiers: Vec<PriceTier>,
}

/// What a call costs once its prompt has more than `above_prompt_tokens` tokens. Each price the
/// catalog's override leaves out is the base price.
#[derive(Clone, Debug, PartialEq)]
pub struct PriceTier {
    pub above_prompt_tokens: u32,
    pub prompt: Price,
    pub completion: Price,
    pub cache_read: Option<Price>,
    pub cache_write: Option<Price>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModelEndpoint {
    pub provider: String,
    pub tag: String,
    pub quantization: Option<String>,
    pub context_length: u32,
    pub max_completion_tokens: Option<u32>,
    pub prices: TokenPrices,
    /// OpenRouter's endpoint status code; 0 is healthy.
    pub status: i32,
    /// Percent of requests that succeeded. `None`: no traffic in the window.
    pub uptime_30m: Option<f64>,
    pub uptime_1d: Option<f64>,
    /// Median time to first token and median output speed over the last 30 minutes. OpenRouter
    /// reports them only to callers with a key, and only when there was traffic.
    pub latency_ms_p50: Option<f64>,
    pub throughput_tps_p50: Option<f64>,
}

// ---------------------------------------------------------------------------------------------
// Model IDs
// ---------------------------------------------------------------------------------------------

/// `author/slug`: exactly one `/`, each side 1 to 128 characters of `[A-Za-z0-9._:~-]` and
/// neither `.` nor `..`. Aliases start with `~` (`~anthropic/claude-sonnet-latest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelId(String);

impl ModelId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let valid = raw.split_once('/').is_some_and(|(author, slug)| {
            [author, slug].iter().all(|seg| {
                (1..=128).contains(&seg.len())
                    && *seg != "."
                    && *seg != ".."
                    && seg.bytes().all(
                        |b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b':' | b'~' | b'-'),
                    )
            })
        });
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(format!(
                "invalid model ID {:?}: expected author/slug",
                raw.chars().take(60).collect::<String>()
            ))
        }
    }

    fn author(&self) -> &str {
        self.0.split_once('/').map_or("", |(author, _)| author)
    }

    fn slug(&self) -> &str {
        self.0.split_once('/').map_or("", |(_, slug)| slug)
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
pub enum OpenRouterError {
    /// The environment variable holding the key this call needs isn't set. Nothing was sent.
    NotConfigured {
        env_var: &'static str,
    },
    /// OpenRouter answered 401 or 403 to the key from `env_var`.
    Rejected {
        env_var: &'static str,
        message: String,
    },
    NotFound,
    /// The request didn't finish within its total timeout.
    Timeout,
    /// Network failure (a connection not made within `CONNECT_TIMEOUT` included), 429, 5xx, or
    /// any other unexpected status.
    Unavailable(String),
    /// The body was too large or didn't parse.
    BadResponse(String),
}

impl fmt::Display for OpenRouterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured { env_var } => f.write_str(&missing_key_message(env_var)),
            Self::Rejected { env_var, message } => {
                write!(f, "OpenRouter rejected {env_var}: {message}")
            }
            Self::NotFound => f.write_str("OpenRouter doesn't know that model"),
            Self::Timeout => f.write_str("OpenRouter didn't answer in time"),
            Self::Unavailable(why) => write!(f, "OpenRouter is unavailable: {why}"),
            Self::BadResponse(why) => write!(f, "unexpected answer from OpenRouter: {why}"),
        }
    }
}

impl std::error::Error for OpenRouterError {}

fn bad_response(what: &str, err: impl fmt::Display) -> OpenRouterError {
    OpenRouterError::BadResponse(format!("{what}: {err}"))
}

// ---------------------------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------------------------

/// A key and the variable it came from, for one call.
struct Auth {
    secret: Secret,
    env_var: &'static str,
}

pub struct OpenRouter {
    http: Client,
    base: Url,
    /// The keys are read from here on every call, so one saved in Settings applies at once.
    keys: Arc<Keys>,
    max_body_bytes: usize,
}

impl OpenRouter {
    /// A client for the API at `base` (`BASE_URL`; tests point it at a fake server). A call whose
    /// key slot in `keys` is empty answers `NotConfigured` without sending anything.
    pub(crate) fn new(base: Url, keys: Arc<Keys>) -> Result<Self, String> {
        Self::with_timeout(base, keys, TOTAL_TIMEOUT)
    }

    /// `new` with a shorter total timeout, so a test needn't wait 20 s to see one.
    fn with_timeout(base: Url, keys: Arc<Keys>, total_timeout: Duration) -> Result<Self, String> {
        let http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(total_timeout)
            // A redirect could carry the key to another host.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("directord/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| format!("building the OpenRouter HTTP client: {err}"))?;
        Ok(Self {
            http,
            base,
            keys,
            max_body_bytes: MAX_BODY_BYTES,
        })
    }

    /// The spend, limits and budgets of `team`'s key. Needs its `OPENROUTER_API_KEY`.
    pub async fn key_status(&self, team: Team) -> Result<KeyStatus, OpenRouterError> {
        let auth = self.require(team, INFERENCE_KEY_VAR)?;
        let raw: Envelope<RawKey> = self.get_json(self.url(&["key"]), Some(auth)).await?;
        key_status(raw.data)
    }

    /// Credits purchased and used, on `team`'s account. Needs its `OPENROUTER_MANAGEMENT_KEY`.
    pub async fn balance(&self, team: Team) -> Result<Balance, OpenRouterError> {
        let auth = self.require(team, MANAGEMENT_KEY_VAR)?;
        let raw: Envelope<RawCredits> = self.get_json(self.url(&["credits"]), Some(auth)).await?;
        let purchased = money(raw.data.total_credits, "total_credits")?;
        let used = money(raw.data.total_usage, "total_usage")?;
        let remaining = purchased
            .checked_sub(used)
            .ok_or_else(|| bad_response("balance", "out of range"))?;
        Ok(Balance {
            purchased,
            used,
            remaining,
        })
    }

    /// Spend and tokens per model over OpenRouter's last 30 completed UTC days, on `team`'s
    /// account. Needs its `OPENROUTER_MANAGEMENT_KEY`.
    pub async fn activity(&self, team: Team) -> Result<ActivitySummary, OpenRouterError> {
        let auth = self.require(team, MANAGEMENT_KEY_VAR)?;
        let raw: Envelope<Vec<RawActivityRow>> =
            self.get_json(self.url(&["activity"]), Some(auth)).await?;
        let rows = raw
            .data
            .into_iter()
            .map(ActivityRow::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        summarize_activity(rows).map_err(|why| bad_response("activity", why))
    }

    /// The provider keys attached to `team`'s account (the first 100). Needs its
    /// `OPENROUTER_MANAGEMENT_KEY`.
    pub async fn byok_keys(&self, team: Team) -> Result<ByokKeys, OpenRouterError> {
        let auth = self.require(team, MANAGEMENT_KEY_VAR)?;
        let mut url = self.url(&["byok"]);
        url.query_pairs_mut()
            .append_pair("limit", &BYOK_PAGE_LIMIT.to_string());
        let raw: RawByokList = self.get_json(url, Some(auth)).await?;
        Ok(ByokKeys {
            total: raw.total_count,
            keys: raw
                .data
                .into_iter()
                .map(|key| ByokKey {
                    provider: key.provider,
                    name: key.name,
                    label: key.label,
                    disabled: key.disabled,
                    created_at: key.created_at,
                })
                .collect(),
        })
    }

    /// The public model catalog. Needs no key. An entry that doesn't parse is reported in
    /// `skipped`; the rest are returned.
    pub async fn models(&self) -> Result<ModelCatalog, OpenRouterError> {
        let envelope: Envelope<Vec<serde_json::Value>> =
            self.get_json(self.url(&["models"]), None).await?;
        let (models, skipped) = parse_catalog(envelope.data);
        Ok(ModelCatalog {
            models: models.into_iter().map(|model| model.summary).collect(),
            skipped,
        })
    }

    /// The public model catalog with each entry's prompt-size price tiers. Needs no key.
    /// Entries that don't parse are left out (and logged).
    pub async fn priced_models(&self) -> Result<Vec<PricedModel>, OpenRouterError> {
        let envelope: Envelope<Vec<serde_json::Value>> =
            self.get_json(self.url(&["models"]), None).await?;
        Ok(parse_catalog(envelope.data).0)
    }

    /// Every provider serving `model`, with price, uptime and (when OpenRouter reports them)
    /// latency and throughput. Needs no key, but sends `team`'s inference key when it has one,
    /// because OpenRouter reports latency and throughput only to callers with a key.
    pub async fn endpoints(
        &self,
        team: Team,
        model: &ModelId,
    ) -> Result<Vec<ModelEndpoint>, OpenRouterError> {
        let auth = self.keys.get(team, INFERENCE_KEY_VAR).map(|secret| Auth {
            secret,
            env_var: INFERENCE_KEY_VAR,
        });
        let url = self.url(&["models", model.author(), model.slug(), "endpoints"]);
        let raw: Envelope<RawEndpointList> = self.get_json(url, auth).await?;
        raw.data
            .endpoints
            .into_iter()
            .map(model_endpoint)
            .collect::<Result<_, String>>()
            .map_err(|why| bad_response("endpoints", why))
    }

    fn require(&self, team: Team, env_var: &'static str) -> Result<Auth, OpenRouterError> {
        self.keys
            .get(team, env_var)
            .map(|secret| Auth { secret, env_var })
            .ok_or(OpenRouterError::NotConfigured { env_var })
    }

    /// `segments` are appended to the base path, each percent-encoded as one path segment, so a
    /// value can't change the path.
    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("the base URL is http(s)")
            .pop_if_empty()
            .extend(segments);
        url
    }

    async fn get_json<T: DeserializeOwned>(
        &self,
        url: Url,
        auth: Option<Auth>,
    ) -> Result<T, OpenRouterError> {
        let started = Instant::now();
        let result = match self.fetch(&url, auth, started).await {
            Ok(body) => serde_json::from_slice(&body).map_err(|err| bad_response(url.path(), err)),
            Err(err) => Err(err),
        };
        if let Err(err) = &result {
            tracing::warn!(
                path = url.path(),
                ms = started.elapsed().as_millis() as u64,
                error = %err,
                "OpenRouter call failed"
            );
        }
        result
    }

    /// The body of a 200 answer; any other outcome is mapped to an `OpenRouterError`.
    async fn fetch(
        &self,
        url: &Url,
        auth: Option<Auth>,
        started: Instant,
    ) -> Result<Vec<u8>, OpenRouterError> {
        let mut request = self.http.get(url.clone());
        if let Some(auth) = &auth {
            request = request.bearer_auth(auth.secret.expose());
        }
        let response = request.send().await.map_err(transport_error)?;
        let status = response.status();
        tracing::debug!(
            path = url.path(),
            status = status.as_u16(),
            ms = started.elapsed().as_millis() as u64,
            "OpenRouter answered"
        );
        let body = read_capped(response, self.max_body_bytes).await?;
        if status.is_success() {
            return Ok(body);
        }
        let message = upstream_message(&body, auth.as_ref().map(|a| &a.secret));
        match (status.as_u16(), auth) {
            (401 | 403, Some(auth)) => Err(OpenRouterError::Rejected {
                env_var: auth.env_var,
                message,
            }),
            (404, _) => Err(OpenRouterError::NotFound),
            (code, _) => Err(OpenRouterError::Unavailable(format!(
                "HTTP {code}: {message}"
            ))),
        }
    }
}

/// reqwest counts a connection not made within `CONNECT_TIMEOUT` as a timeout too; that one is a
/// network failure, named by its own limit rather than the request's.
fn transport_error(err: reqwest::Error) -> OpenRouterError {
    if err.is_connect() && err.is_timeout() {
        OpenRouterError::Unavailable(format!(
            "couldn't connect within {} seconds",
            CONNECT_TIMEOUT.as_secs()
        ))
    } else if err.is_timeout() {
        OpenRouterError::Timeout
    } else {
        OpenRouterError::Unavailable(crate::chat_completions::network_failure(err))
    }
}

/// The whole body, or `BadResponse` once it passes `max` bytes.
async fn read_capped(
    mut response: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, OpenRouterError> {
    let too_large = || OpenRouterError::BadResponse(format!("body is larger than {max} bytes"));
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > max {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// OpenRouter's own error text, for diagnosis: `error.message` when the body has one, else the
/// body. Cut to 300 characters, with the key blanked out in case it was echoed.
fn upstream_message(body: &[u8], key: Option<&Secret>) -> String {
    let text = String::from_utf8_lossy(body);
    let mut message = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| text.into_owned());
    if let Some(key) = key {
        message = message.replace(key.expose(), "[redacted]");
    }
    message.chars().take(UPSTREAM_MESSAGE_CHARS).collect()
}

// ---------------------------------------------------------------------------------------------
// Parsing: OpenRouter's JSON -> our types
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct RawKey {
    label: String,
    is_free_tier: bool,
    usage: f64,
    usage_daily: f64,
    usage_weekly: f64,
    usage_monthly: f64,
    byok_usage: f64,
    byok_usage_daily: f64,
    byok_usage_weekly: f64,
    byok_usage_monthly: f64,
    include_byok_in_limit: bool,
    limit: Option<f64>,
    limit_remaining: Option<f64>,
    limit_reset: Option<String>,
    budgets: Vec<RawBudget>,
    effective_budget: Option<RawBudget>,
    free_model_daily_requests: RawFreeRequests,
}

#[derive(Deserialize)]
struct RawBudget {
    scope: String,
    limit_usd: f64,
    spend_usd: f64,
    remaining_usd: f64,
    reset_interval: Option<String>,
    resets_at: Option<String>,
    include_byok: bool,
}

#[derive(Deserialize)]
struct RawFreeRequests {
    used: u32,
    limit: u32,
}

#[derive(Deserialize)]
struct RawCredits {
    total_credits: f64,
    total_usage: f64,
}

#[derive(Deserialize)]
struct RawActivityRow {
    date: String,
    model: String,
    usage: f64,
    byok_usage_inference: f64,
    requests: u64,
    byok_requests: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
}

#[derive(Deserialize)]
struct RawByokList {
    data: Vec<RawByokKey>,
    total_count: u32,
}

#[derive(Deserialize)]
struct RawByokKey {
    provider: String,
    name: Option<String>,
    label: String,
    disabled: bool,
    created_at: String,
}

#[derive(Deserialize)]
struct RawModel {
    id: String,
    name: String,
    context_length: u32,
    architecture: RawArchitecture,
    pricing: RawPricing,
    /// Request parameters the model accepts. Optional: not every entry has it.
    supported_parameters: Option<Vec<String>>,
    /// Absent for models that don't think.
    reasoning: Option<RawReasoning>,
    /// The endpoint OpenRouter routes to first.
    top_provider: Option<RawTopProvider>,
}

#[derive(Deserialize)]
struct RawTopProvider {
    max_completion_tokens: Option<u32>,
}

/// Only what the model picker needs; `mandatory` (thinking can't be turned off) shows as `none`
/// missing from the levels.
#[derive(Deserialize)]
struct RawReasoning {
    supported_efforts: Option<Vec<String>>,
    default_effort: Option<String>,
    #[serde(default)]
    mandatory: bool,
}

impl RawReasoning {
    /// The levels to offer, strongest first. A model that thinks without levels to pick (only on
    /// or off) is offered `none`, unless its thinking can't be turned off: calls without a level
    /// ask it to think (`chat_completions::request_body`), so off is the one choice left.
    fn efforts(&self) -> Vec<Effort> {
        let listed = Effort::strongest_first(
            self.supported_efforts
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(String::as_str),
        );
        if listed.is_empty() && !self.mandatory {
            vec![Effort::None]
        } else {
            listed
        }
    }
}

#[derive(Deserialize)]
struct RawArchitecture {
    input_modalities: Vec<String>,
    output_modalities: Vec<String>,
}

#[derive(Deserialize)]
struct RawPricing {
    prompt: String,
    completion: String,
    input_cache_read: Option<String>,
    input_cache_write: Option<String>,
    #[serde(default)]
    overrides: Vec<RawPriceOverride>,
}

/// Either a prompt-size tier (`min_prompt_tokens`) or a time-of-day price (`utc_start`,
/// `utc_end`, `utc_days`, for off-peak discounts). Only the first kind is modelled. A price it
/// leaves out is the base price.
#[derive(Deserialize)]
struct RawPriceOverride {
    min_prompt_tokens: Option<u32>,
    prompt: Option<String>,
    completion: Option<String>,
    input_cache_read: Option<String>,
    input_cache_write: Option<String>,
    utc_start: Option<IgnoredAny>,
    utc_end: Option<IgnoredAny>,
    utc_days: Option<IgnoredAny>,
}

impl RawPriceOverride {
    /// The prompt size above which this override applies. `None` for a time-of-day price.
    fn prompt_threshold(&self) -> Option<u32> {
        let timed = self.utc_start.is_some() || self.utc_end.is_some() || self.utc_days.is_some();
        self.min_prompt_tokens.filter(|_| !timed)
    }
}

#[derive(Deserialize)]
struct RawEndpointList {
    endpoints: Vec<RawEndpoint>,
}

#[derive(Deserialize)]
struct RawEndpoint {
    provider_name: String,
    tag: String,
    quantization: Option<String>,
    context_length: u32,
    max_completion_tokens: Option<u32>,
    pricing: RawPricing,
    status: i32,
    uptime_last_30m: Option<f64>,
    uptime_last_1d: Option<f64>,
    latency_last_30m: Option<RawPercentiles>,
    throughput_last_30m: Option<RawPercentiles>,
}

#[derive(Deserialize)]
struct RawPercentiles {
    p50: Option<f64>,
}

/// An account figure that arrived as a JSON double. The error names the field, never the value.
fn money(usd: f64, field: &str) -> Result<UsdNanos, OpenRouterError> {
    UsdNanos::from_usd(usd).map_err(|_| bad_response(field, "not a representable dollar amount"))
}

fn key_status(raw: RawKey) -> Result<KeyStatus, OpenRouterError> {
    let limit = match (raw.limit, raw.limit_remaining) {
        (Some(limit), Some(remaining)) => Some(KeyLimit {
            limit: money(limit, "limit")?,
            remaining: money(remaining, "limit_remaining")?,
            reset: raw.limit_reset,
            includes_byok: raw.include_byok_in_limit,
        }),
        (None, _) => None,
        (Some(_), None) => return Err(bad_response("key", "limit without limit_remaining")),
    };
    Ok(KeyStatus {
        label: raw.label,
        is_free_tier: raw.is_free_tier,
        spend: PeriodSpend {
            today: money(raw.usage_daily, "usage_daily")?,
            this_week: money(raw.usage_weekly, "usage_weekly")?,
            this_month: money(raw.usage_monthly, "usage_monthly")?,
            all_time: money(raw.usage, "usage")?,
        },
        byok_spend: PeriodSpend {
            today: money(raw.byok_usage_daily, "byok_usage_daily")?,
            this_week: money(raw.byok_usage_weekly, "byok_usage_weekly")?,
            this_month: money(raw.byok_usage_monthly, "byok_usage_monthly")?,
            all_time: money(raw.byok_usage, "byok_usage")?,
        },
        limit,
        budgets: raw
            .budgets
            .into_iter()
            .map(budget)
            .collect::<Result<_, _>>()?,
        effective_budget: raw.effective_budget.map(budget).transpose()?,
        free_model_requests_today: FreeModelRequests {
            used: raw.free_model_daily_requests.used,
            limit: raw.free_model_daily_requests.limit,
        },
    })
}

fn budget(raw: RawBudget) -> Result<Budget, OpenRouterError> {
    Ok(Budget {
        scope: raw.scope,
        limit: money(raw.limit_usd, "limit_usd")?,
        spent: money(raw.spend_usd, "spend_usd")?,
        remaining: money(raw.remaining_usd, "remaining_usd")?,
        reset: raw.reset_interval,
        resets_at: raw.resets_at,
        includes_byok: raw.include_byok,
    })
}

/// One day of activity for one model and provider, with money already in nanodollars.
struct ActivityRow {
    date: String,
    model: String,
    spend: UsdNanos,
    byok_spend: UsdNanos,
    requests: u64,
    byok_requests: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
}

impl TryFrom<RawActivityRow> for ActivityRow {
    type Error = OpenRouterError;

    fn try_from(raw: RawActivityRow) -> Result<Self, Self::Error> {
        Ok(Self {
            spend: money(raw.usage, "usage")?,
            byok_spend: money(raw.byok_usage_inference, "byok_usage_inference")?,
            date: day(&raw.date)?,
            model: raw.model,
            requests: raw.requests,
            byok_requests: raw.byok_requests,
            prompt_tokens: raw.prompt_tokens,
            completion_tokens: raw.completion_tokens,
            reasoning_tokens: raw.reasoning_tokens,
        })
    }
}

/// The `YYYY-MM-DD` at the start of an activity date. OpenRouter documents a bare day but sends
/// `2026-10-13 00:00:00`; both are accepted, anything else is a bad response.
fn day(date: &str) -> Result<String, OpenRouterError> {
    let day = date.get(..10).filter(|day| {
        day.bytes().enumerate().all(|(i, b)| match i {
            4 | 7 => b == b'-',
            _ => b.is_ascii_digit(),
        })
    });
    match (day, date.len()) {
        (Some(day), 10) => Ok(day.to_owned()),
        (Some(day), _) if date.as_bytes()[10] == b' ' => Ok(day.to_owned()),
        _ => Err(bad_response("activity date", "not a YYYY-MM-DD day")),
    }
}

/// Sums rows per model, highest spend first (ties by model name, so the order is stable), and
/// finds the first and last day. A sum that overflows is an error.
fn summarize_activity(rows: Vec<ActivityRow>) -> Result<ActivitySummary, String> {
    let mut first_day: Option<String> = None;
    let mut last_day: Option<String> = None;
    let mut by_model: HashMap<String, ModelUsage> = HashMap::new();
    for row in rows {
        // ISO dates order the same as strings.
        if first_day.as_deref().is_none_or(|d| row.date.as_str() < d) {
            first_day = Some(row.date.clone());
        }
        if last_day.as_deref().is_none_or(|d| row.date.as_str() > d) {
            last_day = Some(row.date.clone());
        }
        let usage = by_model
            .entry(row.model.clone())
            .or_insert_with(|| ModelUsage {
                model: row.model.clone(),
                spend: UsdNanos::ZERO,
                byok_spend: UsdNanos::ZERO,
                requests: 0,
                byok_requests: 0,
                prompt_tokens: 0,
                completion_tokens: 0,
                reasoning_tokens: 0,
            });
        let overflow = || format!("totals for {} overflow", row.model);
        usage.spend = usage.spend.checked_add(row.spend).ok_or_else(overflow)?;
        usage.byok_spend = usage
            .byok_spend
            .checked_add(row.byok_spend)
            .ok_or_else(overflow)?;
        usage.requests = usage
            .requests
            .checked_add(row.requests)
            .ok_or_else(overflow)?;
        usage.byok_requests = usage
            .byok_requests
            .checked_add(row.byok_requests)
            .ok_or_else(overflow)?;
        usage.prompt_tokens = usage
            .prompt_tokens
            .checked_add(row.prompt_tokens)
            .ok_or_else(overflow)?;
        usage.completion_tokens = usage
            .completion_tokens
            .checked_add(row.completion_tokens)
            .ok_or_else(overflow)?;
        usage.reasoning_tokens = usage
            .reasoning_tokens
            .checked_add(row.reasoning_tokens)
            .ok_or_else(overflow)?;
    }
    let mut by_model: Vec<ModelUsage> = by_model.into_values().collect();
    by_model.sort_by(|a, b| {
        (Reverse(a.spend.nanos()), &a.model).cmp(&(Reverse(b.spend.nanos()), &b.model))
    });
    Ok(ActivitySummary {
        first_day,
        last_day,
        by_model,
    })
}

/// Parses each catalog entry on its own, so one bad entry doesn't hide the other 470: the
/// entries that parse, and the ones that don't (each logged).
fn parse_catalog(entries: Vec<serde_json::Value>) -> (Vec<PricedModel>, Vec<SkippedModel>) {
    let mut models = Vec::with_capacity(entries.len());
    let mut skipped = Vec::new();
    for entry in &entries {
        match priced_model(entry) {
            Ok(model) => models.push(model),
            Err(reason) => {
                let id: String = entry["id"]
                    .as_str()
                    .unwrap_or("(no id)")
                    .chars()
                    .take(100)
                    .collect();
                tracing::warn!(model = %id, %reason, "skipping a catalog entry that doesn't parse");
                skipped.push(SkippedModel { id, reason });
            }
        }
    }
    (models, skipped)
}

fn priced_model(entry: &serde_json::Value) -> Result<PricedModel, String> {
    let raw = RawModel::deserialize(entry).map_err(|err| err.to_string())?;
    ModelId::parse(&raw.id)?;
    let prices = token_prices(&raw.pricing)?;
    let tiers = price_tiers(&raw.pricing, &prices)?;
    let reasoning = raw.reasoning.as_ref();
    Ok(PricedModel {
        summary: ModelSummary {
            prices,
            efforts: reasoning.map(RawReasoning::efforts).unwrap_or_default(),
            default_effort: reasoning
                .and_then(|r| r.default_effort.as_deref())
                .and_then(Effort::parse),
            id: raw.id,
            name: raw.name,
            context_length: raw.context_length,
            max_output_tokens: raw.top_provider.and_then(|top| top.max_completion_tokens),
            input_modalities: raw.architecture.input_modalities,
            output_modalities: raw.architecture.output_modalities,
            supports_tools: raw
                .supported_parameters
                .is_some_and(|parameters| parameters.iter().any(|p| p == "tools")),
        },
        tiers,
    })
}

fn model_endpoint(raw: RawEndpoint) -> Result<ModelEndpoint, String> {
    Ok(ModelEndpoint {
        prices: token_prices(&raw.pricing)?,
        provider: raw.provider_name,
        tag: raw.tag,
        quantization: raw.quantization,
        context_length: raw.context_length,
        max_completion_tokens: raw.max_completion_tokens,
        status: raw.status,
        uptime_30m: raw.uptime_last_30m,
        uptime_1d: raw.uptime_last_1d,
        latency_ms_p50: raw.latency_last_30m.and_then(|p| p.p50),
        throughput_tps_p50: raw.throughput_last_30m.and_then(|p| p.p50),
    })
}

fn token_prices(raw: &RawPricing) -> Result<TokenPrices, String> {
    Ok(TokenPrices {
        prompt: parse_price(&raw.prompt).map_err(|err| format!("prompt: {err}"))?,
        completion: parse_price(&raw.completion).map_err(|err| format!("completion: {err}"))?,
        cache_read: optional_price(&raw.input_cache_read, "input_cache_read")?,
        cache_write: optional_price(&raw.input_cache_write, "input_cache_write")?,
        higher_above_prompt_tokens: raw
            .overrides
            .iter()
            .filter_map(RawPriceOverride::prompt_threshold)
            .min(),
    })
}

/// The prompt-size tiers of `raw`, lowest threshold first, each price defaulting to `base`'s.
fn price_tiers(raw: &RawPricing, base: &TokenPrices) -> Result<Vec<PriceTier>, String> {
    let mut tiers = Vec::new();
    for tier in &raw.overrides {
        let Some(threshold) = tier.prompt_threshold() else {
            continue;
        };
        let price = |text: &Option<String>, field: &str| {
            optional_price(text, &format!("overrides.{field}"))
        };
        tiers.push(PriceTier {
            above_prompt_tokens: threshold,
            prompt: price(&tier.prompt, "prompt")?.unwrap_or(base.prompt),
            completion: price(&tier.completion, "completion")?.unwrap_or(base.completion),
            cache_read: price(&tier.input_cache_read, "input_cache_read")?.or(base.cache_read),
            cache_write: price(&tier.input_cache_write, "input_cache_write")?.or(base.cache_write),
        });
    }
    tiers.sort_by_key(|tier| tier.above_prompt_tokens);
    Ok(tiers)
}

fn optional_price(text: &Option<String>, field: &str) -> Result<Option<Price>, String> {
    text.as_deref()
        .map(|p| parse_price(p).map_err(|err| format!("{field}: {err}")))
        .transpose()
}

/// A price OpenRouter sends as a decimal string in dollars per token, e.g. `"0.000003"`, as
/// nanodollars per million tokens. `"-1"` is `Variable`. Other negatives, empty and non-numeric
/// strings are errors. Rounds half up to the nanodollar, using integer digits only: these
/// strings run to 22 decimal places, more than a double holds.
fn parse_price(text: &str) -> Result<Price, String> {
    if text == "-1" {
        return Ok(Price::Variable);
    }
    let nanos = per_token_to_nanos_per_million(text)?;
    let usd_nanos = UsdNanos::from_nanos(nanos).map_err(|err| err.to_string())?;
    Ok(Price::PerMillionTokens { usd_nanos })
}

/// `text` (digits, an optional fraction, an optional `e` exponent) times 1e15, rounded half up.
fn per_token_to_nanos_per_million(text: &str) -> Result<i64, String> {
    let not_a_price = || {
        format!(
            "{:?} is not a price",
            text.chars().take(40).collect::<String>()
        )
    };
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (
            mantissa,
            exponent.parse::<i32>().map_err(|_| not_a_price())?,
        ),
        None => (text, 0),
    };
    if exponent.abs() > 400 {
        return Err(not_a_price());
    }
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let has_point = mantissa.contains('.');
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int_part.is_empty()
        || !all_digits(int_part)
        || !all_digits(frac_part)
        || (has_point && frac_part.is_empty())
    {
        return Err(not_a_price());
    }

    let digits = format!("{int_part}{frac_part}");
    let digits = digits.trim_start_matches('0');
    // value = digits * 10^(exponent - frac_len), so the result is digits * 10^shift.
    let shift = PRICE_DECIMAL_SHIFT + exponent - frac_part.len() as i32;
    let too_large = || {
        format!(
            "{:?} is too large",
            text.chars().take(40).collect::<String>()
        )
    };
    if digits.is_empty() {
        return Ok(0);
    }
    if shift >= 0 {
        if digits.len() as i32 + shift > 18 {
            return Err(too_large());
        }
        let value: i64 = digits.parse().map_err(|_| not_a_price())?;
        return Ok(value * 10i64.pow(shift as u32));
    }
    let dropped = (-shift) as usize;
    if dropped > digits.len() {
        return Ok(0); // below 0.1 nanodollar
    }
    let (kept, rest) = digits.split_at(digits.len() - dropped);
    if kept.len() > 18 {
        return Err(too_large());
    }
    let kept: i64 = if kept.is_empty() {
        0
    } else {
        kept.parse().map_err(|_| not_a_price())?
    };
    let round_up = rest.as_bytes()[0] >= b'5';
    Ok(kept + i64::from(round_up))
}

// ---------------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------------

/// The `/openrouter/*` routes. The account routes read the account of the caller's team's keys;
/// the catalog routes are OpenRouter's public data.
pub fn routes() -> Router<Arc<OpenRouter>> {
    Router::new()
        .route("/openrouter/key", get(key))
        .route("/openrouter/balance", get(balance))
        .route("/openrouter/activity", get(activity))
        .route("/openrouter/byok", get(byok))
        .route("/openrouter/models", get(models))
        .route(
            "/openrouter/models/{author}/{slug}/endpoints",
            get(endpoints),
        )
}

// The OpenRouter page's sections read the OpenRouter account behind the team's keys: its spend,
// balance and limits are for the team's org's owners and admins (`Team::managed`).

async fn key(
    State(openrouter): State<Arc<OpenRouter>>,
    team: Team,
) -> Result<Json<KeyStatus>, ApiError> {
    Ok(Json(openrouter.key_status(team.managed()?).await?))
}

async fn balance(
    State(openrouter): State<Arc<OpenRouter>>,
    team: Team,
) -> Result<Json<Balance>, ApiError> {
    Ok(Json(openrouter.balance(team.managed()?).await?))
}

async fn activity(
    State(openrouter): State<Arc<OpenRouter>>,
    team: Team,
) -> Result<Json<ActivitySummary>, ApiError> {
    Ok(Json(openrouter.activity(team.managed()?).await?))
}

async fn byok(
    State(openrouter): State<Arc<OpenRouter>>,
    team: Team,
) -> Result<Json<ByokKeys>, ApiError> {
    Ok(Json(openrouter.byok_keys(team.managed()?).await?))
}

async fn models(State(openrouter): State<Arc<OpenRouter>>) -> Result<Json<ModelCatalog>, ApiError> {
    Ok(Json(openrouter.models().await?))
}

async fn endpoints(
    State(openrouter): State<Arc<OpenRouter>>,
    team: Team,
    Path((author, slug)): Path<(String, String)>,
) -> Result<Json<Vec<ModelEndpoint>>, ApiError> {
    let model = ModelId::parse(&format!("{author}/{slug}")).map_err(ApiError::bad_request)?;
    Ok(Json(openrouter.endpoints(team, &model).await?))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderMap, StatusCode, Uri, header};
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    const INFERENCE: &str = "test-inference-key";
    const MANAGEMENT: &str = "test-management-key";

    const KEY_JSON: &str = include_str!("../fixtures/openrouter/key.json");
    const CREDITS_JSON: &str = include_str!("../fixtures/openrouter/credits.json");
    const ACTIVITY_JSON: &str = include_str!("../fixtures/openrouter/activity.json");
    const BYOK_JSON: &str = include_str!("../fixtures/openrouter/byok.json");
    const MODELS_JSON: &str = include_str!("../fixtures/openrouter/models.json");
    const ENDPOINTS_JSON: &str = include_str!("../fixtures/openrouter/endpoints.json");

    // --- prices ---------------------------------------------------------------------------

    fn per_million(text: &str) -> i64 {
        match parse_price(text).unwrap() {
            Price::PerMillionTokens { usd_nanos } => usd_nanos.nanos(),
            Price::Variable => panic!("{text} parsed as variable"),
        }
    }

    #[test]
    fn prices_become_nanodollars_per_million_tokens() {
        assert_eq!(per_million("0.000003"), 3_000_000_000); // $3/M
        assert_eq!(per_million("0"), 0);
        assert_eq!(per_million("0.0"), 0);
        assert_eq!(per_million("1e-7"), 100_000_000); // $0.10/M
        assert_eq!(per_million("1E-7"), 100_000_000);
        assert_eq!(per_million("3e-6"), 3_000_000_000);
        assert_eq!(per_million("0.00003"), 30_000_000_000);
        assert_eq!(per_million("2"), 2_000_000_000_000_000); // $2 per token
        // 22 decimal places, as OpenRouter sends some cache-write prices.
        assert_eq!(per_million("0.0000000833333333333333"), 83_333_333);
        assert_eq!(per_million("0.0000000833333335000000"), 83_333_334);
    }

    #[test]
    fn prices_round_half_up_to_the_nanodollar() {
        // 1e-15 $/token = 1e-9 $/M = exactly 1 nanodollar per million.
        assert_eq!(per_million("0.000000000000001"), 1);
        assert_eq!(per_million("0.0000000000000005"), 1);
        assert_eq!(per_million("0.0000000000000004999"), 0);
        assert_eq!(per_million("0.00000000000000000000000001"), 0);
    }

    #[test]
    fn minus_one_is_variable_and_other_junk_is_rejected() {
        assert_eq!(parse_price("-1").unwrap(), Price::Variable);
        for bad in [
            "",
            "abc",
            "-2",
            "-0",
            "-0.5",
            "+1",
            " 1",
            "1 ",
            ".5",
            "5.",
            "1e",
            "e5",
            "1e-",
            "0x10",
            "NaN",
            "inf",
            "1.2.3",
            "1e999",
            "1e2147483648",
            "1__0",
        ] {
            assert!(parse_price(bad).is_err(), "{bad:?} should be rejected");
        }
        // Past the ceiling of what UsdNanos holds ($9M per million tokens).
        assert!(parse_price("10").is_err());
        assert!(parse_price("99999999999999999999").is_err());
    }

    /// Law: a price written with `n` as its trailing digits agrees with plain integer math.
    #[test]
    fn price_parsing_agrees_with_integer_arithmetic() {
        for n in (0u64..100_000).step_by(37).chain([999_999_999_999, 1]) {
            // "0.000000000000" + n at 12 decimals: n * 1e-12 $/token = n * 1000 nanodollars/M.
            let text = format!("0.{n:012}");
            assert_eq!(per_million(&text), n as i64 * 1000, "{text}");
        }
    }

    // --- model IDs ------------------------------------------------------------------------

    #[test]
    fn model_ids_are_one_author_and_one_slug() {
        for ok in [
            "anthropic/claude-sonnet-4.5",
            "~anthropic/claude-sonnet-latest",
            "baidu/ernie-5.5-flash-preview:free",
            "a/b",
            &format!("{0}/{0}", "x".repeat(128)),
        ] {
            let id = ModelId::parse(ok).unwrap();
            assert_eq!(format!("{}/{}", id.author(), id.slug()), ok);
        }
        for bad in [
            "",
            "x",
            "/",
            "a/",
            "/b",
            "a/b/c",
            "../x",
            "x/..",
            "./x",
            "x/.",
            "a b/c",
            "a/b?c",
            "a/b#c",
            "a/b%2Fc",
            "a\\b/c",
            "é/x",
            "a/b\n",
            &format!("{}/y", "x".repeat(129)),
        ] {
            assert!(ModelId::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_model_id_cannot_change_the_request_path() {
        let client =
            OpenRouter::new(Url::parse("http://h/api/v1").unwrap(), Keys::detached(&[])).unwrap();
        let id = ModelId::parse("~a/b:c").unwrap();
        let url = client.url(&["models", id.author(), id.slug(), "endpoints"]);
        assert_eq!(url.path(), "/api/v1/models/~a/b:c/endpoints");
        // Even a raw segment with a slash or a dot-dot stays one segment.
        let url = client.url(&["models", "a/b", "..", "endpoints"]);
        assert!(
            url.path().starts_with("/api/v1/models/a%2Fb/"),
            "{}",
            url.path()
        );
        assert!(!url.path().contains(".."), "{}", url.path());
    }

    // --- activity -------------------------------------------------------------------------

    fn row(date: &str, model: &str, spend: f64, requests: u64) -> ActivityRow {
        ActivityRow {
            date: date.to_owned(),
            model: model.to_owned(),
            spend: UsdNanos::from_usd(spend).unwrap(),
            byok_spend: UsdNanos::from_usd(spend / 2.0).unwrap(),
            requests,
            byok_requests: 1,
            prompt_tokens: 10,
            completion_tokens: 20,
            reasoning_tokens: 30,
        }
    }

    #[test]
    fn no_activity_is_an_empty_summary() {
        let summary = summarize_activity(vec![]).unwrap();
        assert_eq!(summary.first_day, None);
        assert_eq!(summary.last_day, None);
        assert!(summary.by_model.is_empty());
    }

    #[test]
    fn one_row_is_one_model() {
        let summary = summarize_activity(vec![row("2026-11-09", "a/x", 0.5, 4)]).unwrap();
        assert_eq!(summary.first_day.as_deref(), Some("2026-11-09"));
        assert_eq!(summary.last_day.as_deref(), Some("2026-11-09"));
        let [usage] = &summary.by_model[..] else {
            panic!("one model expected")
        };
        assert_eq!(usage.spend.nanos(), 500_000_000);
        assert_eq!(usage.byok_spend.nanos(), 250_000_000);
        assert_eq!(
            (usage.requests, usage.byok_requests, usage.prompt_tokens),
            (4, 1, 10)
        );
        assert_eq!((usage.completion_tokens, usage.reasoning_tokens), (20, 30));
    }

    #[test]
    fn rows_for_one_model_are_summed_and_models_sort_by_spend() {
        let summary = summarize_activity(vec![
            row("2026-11-10", "a/cheap", 0.1, 1),
            row("2026-11-11", "b/big", 1.0, 2),
            row("2026-11-09", "a/cheap", 0.1, 1),
            row("2026-11-08", "b/big", 0.25, 3),
            row("2026-11-10", "c/tie", 0.2, 1), // ties with a/cheap's 0.2 total
        ])
        .unwrap();
        assert_eq!(summary.first_day.as_deref(), Some("2026-11-08"));
        assert_eq!(summary.last_day.as_deref(), Some("2026-11-11"));
        let seen: Vec<(&str, i64, u64, u64)> = summary
            .by_model
            .iter()
            .map(|u| {
                (
                    u.model.as_str(),
                    u.spend.nanos(),
                    u.requests,
                    u.prompt_tokens,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("b/big", 1_250_000_000, 5, 20),
                ("a/cheap", 200_000_000, 2, 20),
                ("c/tie", 200_000_000, 1, 10),
            ]
        );
    }

    #[test]
    fn totals_that_overflow_are_an_error() {
        let mut a = row("2026-11-09", "a/x", 8_000_000.0, 1);
        let b = row("2026-11-09", "a/x", 8_000_000.0, 1);
        assert!(summarize_activity(vec![a, b]).is_err());
        a = row("2026-11-09", "a/x", 0.0, u64::MAX);
        let b = row("2026-11-10", "a/x", 0.0, 1);
        assert!(summarize_activity(vec![a, b]).is_err());
    }

    // --- a fake OpenRouter ----------------------------------------------------------------

    /// What the fake saw: the request path with its query, and whether it carried `Authorization`
    /// (and with which value).
    type Seen = (String, Option<String>);

    #[derive(Clone)]
    struct Fake {
        /// Path below `/api/v1` -> (status, body).
        answers: Arc<HashMap<String, (u16, String)>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    /// The key a path needs, as the real API demands: `None` means "no key at all".
    fn required_auth(path: &str) -> Option<&'static str> {
        match path {
            "/key" => Some(INFERENCE),
            "/credits" | "/activity" | "/byok" => Some(MANAGEMENT),
            _ => None,
        }
    }

    async fn fake_handler(
        State(fake): State<Fake>,
        uri: Uri,
        headers: HeaderMap,
    ) -> axum::response::Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .map(|v| v.to_str().unwrap().to_owned());
        fake.seen
            .lock()
            .unwrap()
            .push((uri.to_string(), auth.clone()));
        let path = uri.path().strip_prefix("/api/v1").unwrap();
        // Like the real API, the account paths reject any key but their own, and the catalog
        // rejects a request that sends a key it has no use for.
        let allowed = match required_auth(path) {
            Some(key) => auth.as_deref() == Some(&format!("Bearer {key}")),
            None if path == "/models" => auth.is_none(),
            None => true,
        };
        if !allowed {
            return (
                StatusCode::UNAUTHORIZED,
                json!({"error": {"code": 401, "message": "wrong key for this call"}}).to_string(),
            )
                .into_response();
        }
        match fake.answers.get(path) {
            Some((status, body)) => {
                let mut response = (
                    StatusCode::from_u16(*status).unwrap(),
                    [(header::CONTENT_TYPE, "application/json")],
                    body.clone(),
                )
                    .into_response();
                if (300..400).contains(status) {
                    let location = header::HeaderValue::from_static("/api/v1/models");
                    response.headers_mut().insert(header::LOCATION, location);
                }
                response
            }
            None => (
                StatusCode::NOT_FOUND,
                json!({"error": {"code": 404, "message": "no such thing"}}).to_string(),
            )
                .into_response(),
        }
    }

    /// Serves `answers` on a loopback port until the test ends.
    async fn fake_openrouter(answers: &[(&str, u16, &str)]) -> (Url, Arc<Mutex<Vec<Seen>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            answers: Arc::new(
                answers
                    .iter()
                    .map(|(path, status, body)| ((*path).to_owned(), (*status, (*body).to_owned())))
                    .collect(),
            ),
            seen: seen.clone(),
        };
        let app = Router::new().fallback(fake_handler).with_state(fake);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base =
            Url::parse(&format!("http://{}/api/v1", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    fn client(base: Url, inference: bool, management: bool) -> OpenRouter {
        let mut environment = Vec::new();
        if inference {
            environment.push((INFERENCE_KEY_VAR, INFERENCE));
        }
        if management {
            environment.push((MANAGEMENT_KEY_VAR, MANAGEMENT));
        }
        OpenRouter::new(base, Keys::detached(&environment)).unwrap()
    }

    fn all_answers() -> Vec<(&'static str, u16, &'static str)> {
        vec![
            ("/key", 200, KEY_JSON),
            ("/credits", 200, CREDITS_JSON),
            ("/activity", 200, ACTIVITY_JSON),
            ("/byok", 200, BYOK_JSON),
            ("/models", 200, MODELS_JSON),
            (
                "/models/anthropic/claude-sonnet-4.5/endpoints",
                200,
                ENDPOINTS_JSON,
            ),
        ]
    }

    fn json_of<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap()
    }

    // --- client: field mapping ------------------------------------------------------------

    #[tokio::test]
    async fn key_status_maps_every_field() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let status = client(base, true, false)
            .key_status(Team::FIRST)
            .await
            .unwrap();
        let budget = |scope: &str,
                      limit: i64,
                      spent: i64,
                      remaining: i64,
                      reset: Value,
                      at: Value,
                      byok: bool| {
            json!({"scope": scope, "limit": limit, "spent": spent, "remaining": remaining,
                   "reset": reset, "resets_at": at, "includes_byok": byok})
        };
        let weekly = budget(
            "member",
            50_000_000_000,
            32_500_000_000,
            17_500_000_000,
            json!("weekly"),
            json!("2026-12-14T00:00:00.000Z"),
            false,
        );
        assert_eq!(
            json_of(&status),
            json!({
                "label": "sk-or-v1-abc...xyz",
                "is_free_tier": false,
                "spend": {"today": 1_250_000_000, "this_week": 7_125_000_000i64,
                          "this_month": 25_500_000_000i64, "all_time": 25_500_000_000i64},
                "byok_spend": {"today": 0, "this_week": 2_500_000_000i64,
                               "this_month": 17_380_000_000i64, "all_time": 17_380_000_000i64},
                "limit": {"limit": 100_000_000_000i64, "remaining": 74_500_000_000i64,
                          "reset": "monthly", "includes_byok": false},
                "budgets": [weekly.clone(),
                            budget("key", 100_000_000_000, 25_500_000_000, 74_500_000_000,
                                   Value::Null, Value::Null, true)],
                "effective_budget": weekly,
                "free_model_requests_today": {"used": 12, "limit": 50},
            })
        );
    }

    #[tokio::test]
    async fn a_key_without_a_limit_has_none() {
        let mut key: Value = serde_json::from_str(KEY_JSON).unwrap();
        key["data"]["limit"] = Value::Null;
        key["data"]["limit_remaining"] = Value::Null;
        key["data"]["limit_reset"] = Value::Null;
        key["data"]["budgets"] = json!([]);
        key["data"]["effective_budget"] = Value::Null;
        let body = key.to_string();
        let (base, _) = fake_openrouter(&[("/key", 200, &body)]).await;
        let status = json_of(
            &client(base, true, false)
                .key_status(Team::FIRST)
                .await
                .unwrap(),
        );
        assert_eq!(status["limit"], Value::Null);
        assert_eq!(status["budgets"], json!([]));
        assert_eq!(status["effective_budget"], Value::Null);
    }

    #[tokio::test]
    async fn balance_is_purchased_minus_used() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let balance = client(base, false, true)
            .balance(Team::FIRST)
            .await
            .unwrap();
        assert_eq!(
            json_of(&balance),
            json!({"purchased": 100_000_000_000i64, "used": 25_750_000_000i64, "remaining": 74_250_000_000i64})
        );
    }

    #[tokio::test]
    async fn activity_is_summed_per_model_through_the_client() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let summary = client(base, false, true)
            .activity(Team::FIRST)
            .await
            .unwrap();
        let summary = json_of(&summary);
        assert_eq!(summary["first_day"], "2026-11-09");
        assert_eq!(summary["last_day"], "2026-11-11");
        assert_eq!(
            summary["by_model"],
            json!([
                {"model": "anthropic/claude-sonnet-4.5", "spend": 2_500_000_000i64, "byok_spend": 0,
                 "requests": 40, "byok_requests": 0, "prompt_tokens": 300_000,
                 "completion_tokens": 20_000, "reasoning_tokens": 5_000},
                {"model": "openai/gpt-4.1", "spend": 115_000_000, "byok_spend": 12_000_000,
                 "requests": 8, "byok_requests": 2, "prompt_tokens": 1_050,
                 "completion_tokens": 325, "reasoning_tokens": 25},
            ])
        );
    }

    #[test]
    fn activity_days_accept_a_bare_day_or_a_day_with_midnight() {
        assert_eq!(day("2026-10-13").unwrap(), "2026-10-13");
        assert_eq!(day("2026-10-13 00:00:00").unwrap(), "2026-10-13");
        for bad in [
            "",
            "2026-10",
            "2026/10/13",
            "2026-10-1x",
            "2026-10-13T00:00:00",
            "20261013 00",
            "2026-10-1é",
        ] {
            assert!(day(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn byok_keys_map_and_ask_for_one_hundred() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        let keys = client(base, false, true)
            .byok_keys(Team::FIRST)
            .await
            .unwrap();
        assert_eq!(
            json_of(&keys),
            json!({"total": 2, "keys": [
                {"provider": "openai", "name": "Production OpenAI Key", "label": "sk-...AbCd",
                 "disabled": false, "created_at": "2025-08-24T10:30:00Z"},
                {"provider": "anthropic", "name": null, "label": "sk-ant...WxYz",
                 "disabled": true, "created_at": "2026-01-02T03:04:05Z"},
            ]})
        );
        assert_eq!(seen.lock().unwrap()[0].0, "/api/v1/byok?limit=100");
    }

    #[tokio::test]
    async fn catalog_maps_prices_and_flags() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let catalog = client(base, false, false).models().await.unwrap();
        assert!(catalog.skipped.is_empty(), "{:?}", catalog.skipped);
        let models = json_of(&catalog.models);
        let by_id = |id: &str| {
            models
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == id)
                .unwrap_or_else(|| panic!("{id} missing"))
                .clone()
        };
        assert_eq!(
            by_id("openrouter/auto")["prices"],
            json!({"prompt": {"kind": "Variable"}, "completion": {"kind": "Variable"},
                   "cache_read": null, "cache_write": null, "higher_above_prompt_tokens": null})
        );
        let gemini = by_id("google/gemini-4-hydrogen");
        assert_eq!(gemini["context_length"], 1_048_576);
        assert_eq!(gemini["max_output_tokens"], 65_536);
        assert_eq!(by_id("openrouter/auto")["max_output_tokens"], Value::Null);
        assert_eq!(
            gemini["input_modalities"],
            json!(["audio", "file", "image", "text", "video"])
        );
        assert_eq!(
            gemini["prices"],
            json!({"prompt": {"kind": "PerMillionTokens", "usd_nanos": 1_500_000_000i64},
                   "completion": {"kind": "PerMillionTokens", "usd_nanos": 7_500_000_000i64},
                   "cache_read": {"kind": "PerMillionTokens", "usd_nanos": 75_000_000},
                   "cache_write": {"kind": "PerMillionTokens", "usd_nanos": 83_333_333},
                   "higher_above_prompt_tokens": null})
        );
        let tiered = by_id("openai/gpt-6.1-terra-pro");
        assert_eq!(tiered["prices"]["higher_above_prompt_tokens"], 272_000);
        let free = by_id("baidu/ernie-5.5-flash-preview:free");
        assert_eq!(
            free["prices"]["prompt"],
            json!({"kind": "PerMillionTokens", "usd_nanos": 0})
        );
        by_id("~deepseek/deepseek-pro-latest");
        // `supports_tools` is whether "tools" is among `supported_parameters`; an entry without
        // the field (auto, tencent/hy3) or with it null (deepseek) is not a model with tools.
        let supports: Vec<(String, bool)> = models
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["id"].as_str().unwrap().to_owned(),
                    m["supports_tools"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            supports,
            [
                ("openrouter/auto".to_owned(), false),
                ("google/gemini-4-hydrogen".to_owned(), true),
                ("openai/gpt-6.1-terra-pro".to_owned(), true),
                ("baidu/ernie-5.5-flash-preview:free".to_owned(), false),
                ("~deepseek/deepseek-pro-latest".to_owned(), false),
                ("tencent/hy3".to_owned(), false),
            ]
        );
        // Thinking levels: the model's own, strongest first, with OpenRouter's default. A model
        // that only switches thinking on or off (deepseek) can be switched off; one that doesn't
        // think has none to pick.
        let levels = |id: &str| {
            let model = by_id(id);
            (model["efforts"].clone(), model["default_effort"].clone())
        };
        assert_eq!(
            levels("google/gemini-4-hydrogen"),
            (json!(["xhigh", "high", "medium", "low"]), json!("medium"))
        );
        assert_eq!(
            levels("tencent/hy3"),
            (json!(["high", "low", "none"]), json!("high"))
        );
        assert_eq!(
            levels("~deepseek/deepseek-pro-latest"),
            (json!(["none"]), json!(null))
        );
        assert_eq!(levels("openrouter/auto"), (json!([]), json!(null)));
        // Off-peak (time-of-day) overrides aren't prompt-size tiers: the base price stands, and
        // the model must not be skipped for lacking `min_prompt_tokens`.
        let off_peak = by_id("tencent/hy3");
        assert_eq!(
            off_peak["prices"]["higher_above_prompt_tokens"],
            Value::Null
        );
        assert_eq!(off_peak["prices"]["prompt"]["usd_nanos"], 132_000_000);
        assert_eq!(catalog.models.len(), 6);
    }

    #[tokio::test]
    async fn one_malformed_model_is_skipped_and_the_rest_are_returned() {
        let mut body: Value = serde_json::from_str(MODELS_JSON).unwrap();
        let data = body["data"].as_array_mut().unwrap();
        let template = data[1].clone();
        let broken = |edit: &dyn Fn(&mut Value)| {
            let mut model = template.clone();
            edit(&mut model);
            model
        };
        data.push(broken(&|m| {
            m["id"] = json!("bad/price");
            m["pricing"]["prompt"] = json!("abc");
        }));
        data.push(broken(&|m| m["id"] = json!("bad id/with spaces")));
        data.push(broken(&|m| {
            m["id"] = json!("bad/no-context");
            m["context_length"] = Value::Null;
        }));
        data.push(json!({"no": "id"}));
        let body = body.to_string();
        let (base, _) = fake_openrouter(&[("/models", 200, &body)]).await;
        let catalog = client(base, false, false).models().await.unwrap();

        assert_eq!(catalog.models.len(), 6);
        let skipped: Vec<(&str, &str)> = catalog
            .skipped
            .iter()
            .map(|s| (s.id.as_str(), s.reason.split(':').next().unwrap()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("bad/price", "prompt"),
                (
                    "bad id/with spaces",
                    "invalid model ID \"bad id/with spaces\""
                ),
                ("bad/no-context", "invalid type"),
                ("(no id)", "missing field `id`"),
            ]
        );
    }

    #[tokio::test]
    async fn endpoints_map_prices_uptime_latency_and_throughput() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        let model = ModelId::parse("anthropic/claude-sonnet-4.5").unwrap();
        let endpoints = client(base, true, false)
            .endpoints(Team::FIRST, &model)
            .await
            .unwrap();
        assert_eq!(endpoints.len(), 3);
        let first = json_of(&endpoints[0]);
        assert_eq!(first["provider"], "Claude Platform on AWS");
        assert_eq!(first["tag"], "claude-on-aws");
        assert_eq!(first["quantization"], "unknown");
        assert_eq!(first["context_length"], 1_000_000);
        assert_eq!(first["max_completion_tokens"], 64_000);
        assert_eq!(first["status"], 0);
        assert_eq!(first["uptime_30m"], 99.5);
        assert_eq!(first["uptime_1d"], 99.8);
        assert_eq!(first["latency_ms_p50"], 857.0);
        assert_eq!(first["throughput_tps_p50"], 44.0);
        assert_eq!(first["prices"]["prompt"]["usd_nanos"], 3_000_000_000i64);
        assert_eq!(
            first["prices"]["completion"]["usd_nanos"],
            15_000_000_000i64
        );
        assert_eq!(first["prices"]["higher_above_prompt_tokens"], 200_000);
        let second = json_of(&endpoints[1]);
        assert_eq!(second["latency_ms_p50"], Value::Null);
        assert_eq!(second["uptime_30m"], Value::Null);
        // The inference key is sent when there is one.
        assert_eq!(
            seen.lock().unwrap()[0].1.as_deref(),
            Some("Bearer test-inference-key")
        );
    }

    // --- client: which key goes where -----------------------------------------------------

    #[tokio::test]
    async fn each_call_sends_only_the_key_it_needs() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        let client = client(base, true, true);
        let model = ModelId::parse("anthropic/claude-sonnet-4.5").unwrap();
        client.key_status(Team::FIRST).await.unwrap();
        client.balance(Team::FIRST).await.unwrap();
        client.activity(Team::FIRST).await.unwrap();
        client.byok_keys(Team::FIRST).await.unwrap();
        client.models().await.unwrap();
        client.endpoints(Team::FIRST, &model).await.unwrap();
        let seen: Vec<(String, Option<String>)> = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [
                ("/api/v1/key", Some("Bearer test-inference-key")),
                ("/api/v1/credits", Some("Bearer test-management-key")),
                ("/api/v1/activity", Some("Bearer test-management-key")),
                ("/api/v1/byok?limit=100", Some("Bearer test-management-key")),
                ("/api/v1/models", None),
                (
                    "/api/v1/models/anthropic/claude-sonnet-4.5/endpoints",
                    Some("Bearer test-inference-key")
                ),
            ]
            .map(|(path, auth)| (path.to_owned(), auth.map(str::to_owned)))
        );
    }

    #[tokio::test]
    async fn endpoints_work_without_any_key() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        let model = ModelId::parse("anthropic/claude-sonnet-4.5").unwrap();
        let endpoints = client(base, false, false)
            .endpoints(Team::FIRST, &model)
            .await
            .unwrap();
        assert_eq!(endpoints.len(), 3);
        assert_eq!(seen.lock().unwrap()[0].1, None);
    }

    #[tokio::test]
    async fn a_call_without_its_key_is_not_configured_and_sends_nothing() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        // The inference key alone doesn't serve account calls, and vice versa.
        let only_inference = client(base.clone(), true, false);
        for result in [
            only_inference.balance(Team::FIRST).await.err(),
            only_inference.activity(Team::FIRST).await.err(),
            only_inference.byok_keys(Team::FIRST).await.err(),
        ] {
            assert!(
                matches!(
                    result,
                    Some(OpenRouterError::NotConfigured {
                        env_var: "OPENROUTER_MANAGEMENT_KEY"
                    })
                ),
                "{result:?}"
            );
        }
        let only_management = client(base, false, true);
        let err = only_management.key_status(Team::FIRST).await.unwrap_err();
        assert!(matches!(
            err,
            OpenRouterError::NotConfigured {
                env_var: "OPENROUTER_API_KEY"
            }
        ));
        // The message says where to add the key.
        let message = err.to_string();
        assert_eq!(
            message,
            "No OpenRouter API key: add one in Settings → Providers."
        );
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_key_saved_in_the_app_is_sent_from_the_next_call_and_beats_the_environment() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        let keys = Keys::detached(&[(MANAGEMENT_KEY_VAR, MANAGEMENT)]);
        let client = OpenRouter::new(base, Arc::clone(&keys)).unwrap();
        client.balance(Team::FIRST).await.unwrap();

        // The fake accepts only the right management key, so a saved key it doesn't know is a
        // 502 (rejected), which proves the saved key was the one sent.
        keys.save(Team::FIRST, MANAGEMENT_KEY_VAR, "saved-management-key")
            .await
            .unwrap();
        assert!(matches!(
            client.balance(Team::FIRST).await.unwrap_err(),
            OpenRouterError::Rejected { .. }
        ));
        keys.remove(Team::FIRST, MANAGEMENT_KEY_VAR).await.unwrap();
        client.balance(Team::FIRST).await.unwrap();

        let sent: Vec<Option<String>> = seen.lock().unwrap().iter().map(|s| s.1.clone()).collect();
        assert_eq!(
            sent,
            [
                Some("Bearer test-management-key".to_owned()),
                Some("Bearer saved-management-key".to_owned()),
                Some("Bearer test-management-key".to_owned()),
            ]
        );
    }

    // --- client: failures -----------------------------------------------------------------

    #[tokio::test]
    async fn upstream_statuses_map_to_distinct_errors() {
        let (base, _) = fake_openrouter(&[
            ("/credits", 403, r#"{"error":{"code":403,"message":"Only management keys can perform this operation"}}"#),
            ("/key", 401, "not json at all"),
            ("/byok", 500, r#"{"error":{"message":"boom"}}"#),
            ("/activity", 429, ""),
            ("/models/a/b/endpoints", 404, "{}"),
        ])
        .await;
        let client = client(base, true, true);

        match client.balance(Team::FIRST).await.unwrap_err() {
            OpenRouterError::Rejected { env_var, message } => {
                assert_eq!(env_var, "OPENROUTER_MANAGEMENT_KEY");
                assert_eq!(message, "Only management keys can perform this operation");
            }
            other => panic!("{other:?}"),
        }
        match client.key_status(Team::FIRST).await.unwrap_err() {
            OpenRouterError::Rejected { env_var, message } => {
                assert_eq!(env_var, "OPENROUTER_API_KEY");
                assert_eq!(message, "not json at all");
            }
            other => panic!("{other:?}"),
        }
        let err = client.byok_keys(Team::FIRST).await.unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::Unavailable(m) if m == "HTTP 500: boom"),
            "{err:?}"
        );
        let err = client.activity(Team::FIRST).await.unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::Unavailable(m) if m.starts_with("HTTP 429")),
            "{err:?}"
        );
        let err = client
            .endpoints(Team::FIRST, &ModelId::parse("a/b").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, OpenRouterError::NotFound), "{err:?}");
    }

    #[tokio::test]
    async fn an_echoed_key_and_a_long_message_are_cut_from_the_error() {
        let long = format!(
            r#"{{"error":{{"message":"key {INFERENCE} {}"}}}}"#,
            "x".repeat(1000)
        );
        let (base, _) = fake_openrouter(&[("/key", 401, &long)]).await;
        let OpenRouterError::Rejected { message, .. } = client(base, true, false)
            .key_status(Team::FIRST)
            .await
            .unwrap_err()
        else {
            panic!("expected Rejected")
        };
        assert_eq!(message.chars().count(), 300);
        assert!(message.starts_with("key [redacted] xxx"), "{message}");
        assert!(!message.contains(INFERENCE));
    }

    #[tokio::test]
    async fn an_unauthenticated_401_is_unavailable_not_a_rejected_key() {
        let (base, _) = fake_openrouter(&[("/models/a/b/endpoints", 401, "{}")]).await;
        let err = client(base, false, false)
            .endpoints(Team::FIRST, &ModelId::parse("a/b").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, OpenRouterError::Unavailable(_)), "{err:?}");
    }

    #[tokio::test]
    async fn an_oversized_body_is_a_bad_response() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let mut client = client(base, false, false);
        let size = MODELS_JSON.len();
        client.max_body_bytes = size - 1;
        let err = client.models().await.unwrap_err();
        assert!(matches!(err, OpenRouterError::BadResponse(_)), "{err:?}");
        // Exactly at the cap is accepted.
        client.max_body_bytes = size;
        assert!(client.models().await.is_ok());
    }

    /// Answers every request with `chunks` as a chunked body and no `Content-Length`, so only
    /// the cap on bytes actually read can stop it.
    fn chunked_server(chunks: &'static [&'static str]) -> Url {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base =
            Url::parse(&format!("http://{}/api/v1", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0u8; 4096];
                // A small GET arrives in one read; the content doesn't matter.
                assert!(stream.read(&mut request).unwrap() > 0);
                let mut response = String::from(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                );
                for chunk in chunks {
                    response += &format!("{:x}\r\n{chunk}\r\n", chunk.len());
                }
                response += "0\r\n\r\n";
                stream.write_all(response.as_bytes()).unwrap();
            }
        });
        base
    }

    #[tokio::test]
    async fn a_chunked_body_with_no_length_is_capped_while_it_streams() {
        let base = chunked_server(&["{\"data\"", ":[]}"]); // 11 bytes of valid JSON
        let mut client = client(base, false, false);
        client.max_body_bytes = 10;
        let err = client.models().await.unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::BadResponse(m) if m.contains("larger")),
            "{err:?}"
        );
        client.max_body_bytes = 11;
        assert_eq!(client.models().await.unwrap().models.len(), 0);
    }

    #[tokio::test]
    async fn a_server_that_never_answers_is_a_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base =
            Url::parse(&format!("http://{}/api/v1", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            // Accept and hold every connection open without replying.
            let held: Vec<_> = listener.incoming().collect();
            drop(held);
        });
        let client =
            OpenRouter::with_timeout(base, Keys::detached(&[]), Duration::from_millis(300))
                .unwrap();
        let err = client.models().await.unwrap_err();
        assert!(matches!(err, OpenRouterError::Timeout), "{err:?}");
    }

    #[tokio::test]
    async fn a_connection_that_never_opens_is_unavailable_within_the_connect_limit() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!(
            "https://{}/api/v1",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        std::thread::spawn(move || {
            // Accept and hold every connection without a word, so the TLS handshake, which
            // reqwest's connect limit covers, never ends.
            let held: Vec<_> = listener.incoming().collect();
            drop(held);
        });
        let client = OpenRouter::new(base, Keys::detached(&[])).unwrap();
        let err = client.models().await.unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::Unavailable(why) if why == "couldn't connect within 5 seconds"),
            "{err:?}"
        );
    }

    #[test]
    fn price_tiers_use_the_lowest_prompt_size_threshold_and_ignore_time_of_day() {
        let pricing = |overrides: Value| {
            token_prices(
                &serde_json::from_value::<RawPricing>(json!({"prompt": "0.000001",
                                                             "completion": "0.000002",
                                                             "overrides": overrides}))
                .unwrap(),
            )
            .unwrap()
        };
        let tiers = json!([
            {"min_prompt_tokens": 272000, "prompt": "0.000002"},
            {"utc_start": 100, "utc_end": 1500, "prompt": "0.0000005"},
            {"min_prompt_tokens": 128000, "prompt": "0.0000015"},
        ]);
        assert_eq!(pricing(tiers).higher_above_prompt_tokens, Some(128_000));
        let off_peak_only = json!([{"utc_start": 100, "utc_end": 1500, "prompt": "0.0000005"}]);
        assert_eq!(pricing(off_peak_only).higher_above_prompt_tokens, None);
        assert_eq!(pricing(json!([])).higher_above_prompt_tokens, None);
    }

    #[test]
    fn each_prompt_size_tier_keeps_the_base_prices_it_leaves_out() {
        let raw: RawPricing = serde_json::from_value(json!({
            "prompt": "0.000001", "completion": "0.000002", "input_cache_read": "0.0000001",
            "overrides": [
                {"min_prompt_tokens": 272000, "prompt": "0.000002", "input_cache_write": "0.0000025"},
                {"utc_days": ["saturday"], "min_prompt_tokens": 1, "prompt": "0.0000005"},
                {"min_prompt_tokens": 128000, "completion": "0.000003"},
            ],
        }))
        .unwrap();
        let base = token_prices(&raw).unwrap();
        let price = |text: &str| parse_price(text).unwrap();
        assert_eq!(
            price_tiers(&raw, &base).unwrap(),
            [
                PriceTier {
                    above_prompt_tokens: 128_000,
                    prompt: price("0.000001"),
                    completion: price("0.000003"),
                    cache_read: Some(price("0.0000001")),
                    cache_write: None,
                },
                PriceTier {
                    above_prompt_tokens: 272_000,
                    prompt: price("0.000002"),
                    completion: price("0.000002"),
                    cache_read: Some(price("0.0000001")),
                    cache_write: Some(price("0.0000025")),
                },
            ]
        );
        // A time-of-day override that also names a prompt size is still not a tier.
        assert_eq!(base.higher_above_prompt_tokens, Some(128_000));
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_so_a_key_never_travels_with_it() {
        let (base, seen) =
            fake_openrouter(&[("/byok", 302, ""), ("/models", 200, MODELS_JSON)]).await;
        let err = client(base, false, true)
            .byok_keys(Team::FIRST)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::Unavailable(m) if m.starts_with("HTTP 302")),
            "{err:?}"
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_body_that_isnt_the_expected_json_is_a_bad_response() {
        let (base, _) = fake_openrouter(&[
            ("/credits", 200, r#"{"data":{"total_credits":"lots"}}"#),
            ("/models", 200, "<html>"),
        ])
        .await;
        let client = client(base, false, true);
        assert!(matches!(
            client.balance(Team::FIRST).await,
            Err(OpenRouterError::BadResponse(_))
        ));
        assert!(matches!(
            client.models().await,
            Err(OpenRouterError::BadResponse(_))
        ));
    }

    #[tokio::test]
    async fn a_dead_server_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base =
            Url::parse(&format!("http://{}/api/v1", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let err = client(base, false, false).models().await.unwrap_err();
        assert!(
            matches!(&err, OpenRouterError::Unavailable(why) if why == "couldn't connect: connection refused"),
            "{err:?}"
        );
    }

    // --- routes ---------------------------------------------------------------------------

    /// `uri` as the operator asks for it: the layer stands in for the auth middleware.
    async fn get_route(openrouter: OpenRouter, uri: &str) -> (StatusCode, Value) {
        let app = Router::new()
            .nest("/api", routes().with_state(Arc::new(openrouter)))
            .layer(axum::Extension(Team::FIRST));
        let res = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn routes_serve_each_section_independently() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        // Only the management key is set: the key section fails, the others work.
        let openrouter = || client(base.clone(), false, true);
        let (status, body) = get_route(openrouter(), "/api/openrouter/key").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("No OpenRouter API key")
        );
        for (uri, field) in [
            ("/api/openrouter/balance", "remaining"),
            ("/api/openrouter/activity", "by_model"),
            ("/api/openrouter/byok", "keys"),
            ("/api/openrouter/models", "models"),
        ] {
            let (status, body) = get_route(openrouter(), uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {body}");
            assert!(body.get(field).is_some(), "{uri}");
        }
        let (status, body) = get_route(
            openrouter(),
            "/api/openrouter/models/anthropic/claude-sonnet-4.5/endpoints",
        )
        .await;
        assert_eq!(
            (status, body.as_array().map(Vec::len)),
            (StatusCode::OK, Some(3))
        );
    }

    #[tokio::test]
    async fn an_upstream_401_is_a_502_naming_the_variable() {
        let (base, _) = fake_openrouter(&[("/key", 401, "{}")]).await;
        let (status, body) = get_route(client(base, true, false), "/api/openrouter/key").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("OPENROUTER_API_KEY")
        );
    }

    #[tokio::test]
    async fn a_bad_model_id_is_a_400_and_never_reaches_openrouter() {
        let (base, seen) = fake_openrouter(&all_answers()).await;
        for uri in [
            "/api/openrouter/models/a/..%2Fb/endpoints",
            "/api/openrouter/models/a/b%20c/endpoints",
            "/api/openrouter/models/../x/endpoints",
            "/api/openrouter/models/a%2Fb/c/endpoints",
        ] {
            let (status, body) = get_route(client(base.clone(), true, true), uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(
                body["error"].as_str().unwrap().contains("model ID"),
                "{uri}"
            );
        }
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unknown_model_is_a_404() {
        let (base, _) = fake_openrouter(&all_answers()).await;
        let (status, _) = get_route(
            client(base, false, false),
            "/api/openrouter/models/no/such-model/endpoints",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
