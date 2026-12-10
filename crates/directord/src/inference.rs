//! Model calls and model lists for every provider in `providers`: which API a provider speaks,
//! which key goes with it, and what each call cost.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use director_machine::protocol::ModelCall;
use reqwest::{Client, Url};
use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use crate::anthropic;
use crate::chat_completions::{
    self, ApiKey, Call, ChatError, Completion, Delta, Effort, Endpoint, FinishReason, Incoming,
};
use crate::families;
use crate::files::Reads;
use crate::keys::Keys;
use crate::machines::{self, Machines, OnMachine};
use crate::money::UsdNanos;
use crate::openai;
use crate::openrouter::{Price, PricedModel, TokenPrices};
use crate::pricing::{self, PriceBook};
use crate::providers::{self, Base, Dialect, NotReady, Pricing, ProviderDef, Wire};
use crate::relay::{RelayError, StreamError, Streamed};
use crate::teams::Team;

/// A model a provider offers, as the model picker shows it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProviderModel {
    /// What a session stores as its model.
    pub id: String,
    pub name: String,
    /// What the model is listed under: OpenRouter's author, the part of the id before the first
    /// "/". `None` for the other providers.
    pub group: Option<String>,
    /// The model's family within the provider, such as "GPT 6.1" (`families::family`).
    pub family: String,
    pub context_length: Option<u32>,
    /// Most tokens a reply may use, thinking included, when the provider says: OpenRouter's from
    /// its catalog, Anthropic's from its model list, OpenAI's from the catalog entry it is priced
    /// as (OpenAI's list doesn't say); Ollama's list doesn't say.
    pub max_output_tokens: Option<u32>,
    /// Per 1M tokens. `None`: no price known, so calls with it are unpriced.
    pub prices: Option<TokenPrices>,
    /// Whether it can be offered tools; `None` when the provider doesn't say.
    pub supports_tools: Option<bool>,
    /// For estimated pricing: the OpenRouter catalog entry whose prices are used.
    pub priced_as: Option<String>,
    /// The thinking levels a session on it can pick, strongest first; empty when there are none
    /// to pick. OpenRouter's from its catalog, Anthropic's from its model list, OpenAI's from
    /// the catalog entry it is priced as (OpenAI's list doesn't say); Ollama's list doesn't say.
    pub efforts: Vec<Effort>,
    /// The level used when a session picks none, when the provider says (OpenRouter only).
    pub default_effort: Option<Effort>,
    /// Which files it reads (`reads_of`): the composer refuses the others before sending.
    pub reads: Reads,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ProviderModels {
    pub models: Vec<ProviderModel>,
    /// Why prices are missing, when the price list couldn't be read (models are still listed).
    pub prices_error: Option<String>,
}

/// Where a session's model calls go: the team whose keys pay, the provider, and for
/// `Base::Machine` the machine whose model server runs the model.
#[derive(Clone)]
pub struct Route {
    pub team: Team,
    pub provider: &'static ProviderDef,
    /// The session's model machine (`Base::Machine`); `None` for any other provider, or once it
    /// was removed.
    pub machine: Option<OnMachine>,
}

/// Why the most a call can cost isn't known before it is made (`Inference::worst_case`).
#[derive(Debug)]
pub enum Unpriced {
    /// OpenRouter's price list, which prices the model, can't be read now.
    NoPriceList(ChatError),
    /// The price list has no fixed price for the model: it isn't listed, or its price varies (a
    /// router's).
    NoPrice,
}

impl std::fmt::Display for Unpriced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unpriced::NoPriceList(err) => {
                write!(f, "{}", list_failure("OpenRouter's price list", err))
            }
            Unpriced::NoPrice => write!(f, "OpenRouter's price list has no fixed price for it"),
        }
    }
}

/// What a call had streamed when Stop cut it, to price it by (`Inference::cut_cost`).
#[derive(Debug, Default)]
struct Cut {
    /// `Delta::Prompt`'s tokens, cached and written, when the provider sent it.
    prompt: Option<(u32, u32, u32)>,
    /// The reply's thinking and text so far.
    reply_chars: usize,
}

impl Cut {
    fn add(&mut self, delta: &Delta<'_>) {
        match *delta {
            Delta::Thinking(more) | Delta::Text(more) => self.reply_chars += more.chars().count(),
            Delta::Prompt {
                tokens,
                cached,
                written,
            } => self.prompt = Some((tokens, cached, written)),
        }
    }
}

/// The longest a reply Stop cut waits for the price list (`Inference::cut_cost`).
const CUT_PRICE_WAIT: Duration = Duration::from_secs(2);

/// How a model call that was started ended.
#[derive(Debug)]
pub enum Ended {
    Replied(Completion),
    /// `stop` finished first. The request was dropped, which closes its connection: the
    /// provider's cue to stop generating. What had streamed went to `on_delta`. The provider
    /// reports no usage for it: `cost` is zero for a free provider; a lower bound when the
    /// provider said what the prompt came to before the cut (`Delta::Prompt`, Anthropic's), with
    /// the reply as about a token for every 4 characters streamed (`cut_cost`); otherwise
    /// unknown.
    Stopped {
        cost: Option<UsdNanos>,
    },
}

pub struct Inference {
    http: Client,
    /// Read on every call, so a key saved in Settings applies at once.
    keys: Arc<Keys>,
    /// Each provider's API root, by provider id; `None` when it is off on this server.
    bases: Vec<(&'static str, Option<Url>)>,
    prices: PriceBook,
    default_model: String,
    /// Each model Anthropic's list named when last read, and what it said of it. Read again only
    /// for a model it doesn't name yet: a model's capabilities don't change.
    anthropic_models: Mutex<HashMap<String, AnthropicModel>>,
    /// Where `Base::Machine`'s calls go: through the links of the machines that offer models.
    machines: Arc<Machines>,
}

/// What Anthropic's model list says of a model; the default for one it doesn't name.
#[derive(Clone, Copy, Debug, Default)]
struct AnthropicModel {
    adaptive_thinking: bool,
    /// Its `max_input_tokens`.
    context_length: Option<u32>,
    /// Its `max_tokens`.
    max_output_tokens: Option<u32>,
}

impl Inference {
    /// `base_url` gives each provider's API root, or `None` for one that is off: `main` reads a
    /// `Base::Variable` from the environment; tests point every provider at a fake. A
    /// `Base::Machine` has none. `default_model` is the model a new OpenRouter session gets when
    /// it names none.
    pub fn new(
        keys: Arc<Keys>,
        prices: PriceBook,
        default_model: String,
        machines: Arc<Machines>,
        base_url: impl Fn(&ProviderDef) -> Option<Url>,
    ) -> Self {
        Self {
            http: chat_completions::http_client(),
            keys,
            bases: providers::all()
                .iter()
                .map(|provider| {
                    let base = base_url(provider);
                    let fixed = matches!(provider.base, Base::Fixed(_));
                    assert!(
                        base.is_some() || !fixed,
                        "{} has a fixed API root",
                        provider.id
                    );
                    (provider.id, base)
                })
                .collect(),
            prices,
            default_model,
            anthropic_models: Mutex::default(),
            machines,
        }
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    pub fn machines(&self) -> &Machines {
        &self.machines
    }

    /// Where `team`'s calls to `provider` go, whatever keys it has. `Off` when this server has no
    /// URL for it; `OwnersOnly` when it is the owner's own model server (`Base::Variable`), which
    /// only the owner's teams use: its calls are free to the caller and paid for by the owner.
    /// `NoMachine` for `Base::Machine`, whose calls go to a session's machine instead.
    pub fn base_for(&self, team: Team, provider: &ProviderDef) -> Result<&Url, NotReady> {
        let base = self
            .bases
            .iter()
            .find(|(id, _)| *id == provider.id)
            .map(|(_, base)| base)
            .expect("every registered provider has an entry");
        match (base, provider.base) {
            (_, Base::Machine) => Err(NotReady::NoMachine),
            (_, Base::Harness(_)) => Err(NotReady::Harness {
                label: provider.label,
            }),
            (None, Base::Variable(var)) => Err(NotReady::Off {
                label: provider.label,
                var,
            }),
            (Some(_), Base::Variable(_)) if !team.deployment_keys => Err(NotReady::OwnersOnly {
                label: provider.label,
            }),
            (Some(base), _) => Ok(base),
            (None, Base::Fixed(_)) => unreachable!("checked in `new`"),
        }
    }

    /// The models `machine`'s model server lists, free, each with the window its owner stated.
    /// `NotConfigured` when it offers none; ids a session couldn't store are left out.
    pub async fn machine_models(&self, machine: &OnMachine) -> Result<ProviderModels, ChatError> {
        let provider = providers::find(providers::MACHINE_PROVIDER).expect("registered");
        let listed = self
            .on_machine(machine, ModelCall::List, chat_completions::LIST_TIMEOUT)
            .await?;
        let window = self
            .machines
            .offered(machine.id)
            .and_then(|offered| offered.window);
        let models = chat_completions::read_model_list(listed, None)
            .await?
            .into_iter()
            .filter(|id| match providers::check_model(provider, id) {
                Ok(()) => true,
                Err(why) => {
                    tracing::warn!(machine_id = machine.id, %why, "leaving out a listed model");
                    false
                }
            })
            .map(|id| ProviderModel {
                name: id.clone(),
                group: None,
                family: families::family(&id),
                id,
                context_length: window,
                max_output_tokens: None,
                prices: Some(free()),
                supports_tools: None,
                priced_as: None,
                efforts: Vec::new(),
                default_effort: None,
                reads: reads_of(provider, None),
            })
            .collect();
        Ok(ProviderModels {
            models,
            prices_error: None,
        })
    }

    /// Makes model call `call` through `machine`'s model server, within `timeout`, and returns
    /// its response once it begins. `NotConfigured` when the machine is linked but offers no
    /// model server, so nothing is sent.
    async fn on_machine<'a>(
        &'a self,
        machine: &'a OnMachine,
        call: ModelCall,
        timeout: Duration,
    ) -> Result<Relayed<'a>, ChatError> {
        if self.machines.is_online(machine.id) && self.machines.offered(machine.id).is_none() {
            return Err(ChatError::NotConfigured(NotReady::NoModels));
        }
        let streamed = self
            .machines
            .stream(machine.id, call, timeout)
            .await
            .map_err(|err| relayed_error(&machine.name, err, timeout))?;
        Ok(Relayed {
            streamed,
            machine: &machine.name,
            timeout,
        })
    }

    /// Whether `route`'s calls can be made now: for `Base::Machine`, whether it names a machine
    /// (offline or not: an offline machine's call fails, and a turn tries it again); otherwise
    /// `base_for`, then the key the provider needs.
    pub fn ready(&self, route: &Route) -> Result<(), NotReady> {
        if let Base::Machine = route.provider.base {
            return route
                .machine
                .as_ref()
                .map(|_| ())
                .ok_or(NotReady::NoMachine);
        }
        self.base_for(route.team, route.provider)?;
        match route.provider.inference_key {
            Some(slot) if self.keys.get(route.team, slot).is_none() => Err(NotReady::NoKey(slot)),
            _ => Ok(()),
        }
    }

    /// Makes `call` on `route` (see each wire's `complete`, and `complete_on_machine`) unless
    /// `stop` finishes first, and sets the reply's cost: as the provider reported it, estimated
    /// from OpenRouter's prices, or zero for a local server. A reply that has arrived is priced
    /// and returned whatever `stop` does; one `stop` cuts is priced as `Ended::Stopped` says.
    /// Without the key, or the machine, it is `NotConfigured` and nothing is sent.
    pub async fn complete(
        &self,
        route: &Route,
        call: &Call<'_>,
        stop: impl Future<Output = ()>,
    ) -> Result<Ended, ChatError> {
        let provider = route.provider;
        // What streamed, for pricing a reply `stop` cuts.
        let streamed = Mutex::new(Cut::default());
        let on_delta = |delta: Delta<'_>| {
            streamed.lock().expect("never poisoned").add(&delta);
            (call.on_delta)(delta);
        };
        let call = &Call {
            on_delta: &on_delta,
            ..*call
        };
        let reply = async {
            if let Base::Machine = provider.base {
                return self.complete_on_machine(route, call).await;
            }
            let endpoint = self.endpoint(route.team, provider)?;
            let reply = match provider.wire {
                Wire::ChatCompletions(dialect) => {
                    chat_completions::complete(&self.http, &endpoint, dialect, call).await
                }
                Wire::OpenAiResponses => openai::complete(&self.http, &endpoint, call).await,
                Wire::AnthropicMessages => {
                    let adaptive = self
                        .anthropic_model(&endpoint, call.model)
                        .await
                        .adaptive_thinking;
                    anthropic::complete(&self.http, &endpoint, call, adaptive).await
                }
                Wire::Harness => Err(harness_refused(provider)),
            };
            reply.map_err(|err| endpoint.redact(err))
        };
        // Biased toward the reply, so one that is complete when `stop` finishes is kept. Pricing
        // is outside the race: an OpenRouter catalog read can take seconds, and losing a reply
        // that has fully arrived would lose its tool calls.
        let mut completion = tokio::select! {
            biased;
            reply = reply => reply?,
            () = stop => {
                let cut = std::mem::take(&mut *streamed.lock().expect("never poisoned"));
                let cost = match provider.pricing {
                    Pricing::Free | Pricing::Subscription => Some(UsdNanos::ZERO),
                    Pricing::Reported | Pricing::Catalog { .. } => {
                        self.cut_cost(route, call.model, cut).await
                    }
                };
                return Ok(Ended::Stopped { cost });
            }
        };
        completion.cost = match provider.pricing {
            Pricing::Reported => completion.cost,
            Pricing::Catalog { author, slug } => match self.prices.catalog().await {
                Ok(catalog) => pricing::find(&catalog, author, slug, &completion.model)
                    .and_then(|priced| pricing::estimate(priced, &completion)),
                // Logged by the price book; the call still counts, unpriced.
                Err(_) => None,
            },
            Pricing::Free | Pricing::Subscription => Some(UsdNanos::ZERO),
        };
        Ok(Ended::Replied(completion))
    }

    /// The least a reply Stop cut on `route`'s paid provider cost (`Ended::Stopped`): the prompt
    /// as the provider said it came to, and about a token for every 4 characters of the reply
    /// that streamed, at `model`'s prices. `None` when the provider said nothing of the prompt
    /// before the cut, or the price list can't say within 2 seconds: Stop doesn't wait longer.
    async fn cut_cost(&self, route: &Route, model: &str, cut: Cut) -> Option<UsdNanos> {
        let (prompt, cached, written) = cut.prompt?;
        let reply = Completion {
            text: None,
            thinking: None,
            tool_calls: Vec::new(),
            native: None,
            model: model.to_owned(),
            cost: None,
            prompt_tokens: Some(prompt),
            completion_tokens: Some(crate::compaction::tokens(cut.reply_chars)),
            cached_tokens: Some(cached),
            cache_write_tokens: Some(written),
            finish_reason: FinishReason::Other,
            call_ms: None,
        };
        let priced = self.priced(route, model, None, |priced| {
            Some(pricing::estimate(priced, &reply))
        });
        tokio::time::timeout(CUT_PRICE_WAIT, priced)
            .await
            .ok()?
            .ok()
            .flatten()
    }

    /// `call` through the model server the session's machine offers, its body built and its
    /// response read as a direct call's are. Its time limit is the call's own.
    async fn complete_on_machine(
        &self,
        route: &Route,
        call: &Call<'_>,
    ) -> Result<Completion, ChatError> {
        let machine = route
            .machine
            .as_ref()
            .ok_or(ChatError::NotConfigured(NotReady::NoMachine))?;
        let dialect = machine_dialect(route.provider);
        let body = chat_completions::request_body(dialect, call).to_string();
        let timeout = call.options.timeout();
        let relayed = self
            .on_machine(machine, ModelCall::Complete { body }, timeout)
            .await?;
        chat_completions::read_completion(relayed, dialect, call, None).await
    }

    /// The body `complete` would send first for `call` on `route`, as each wire's own builder
    /// writes it, without the headers (the key never shows). What `GET
    /// /api/sessions/:id/request` shows. `NotConfigured` without the key or the machine, as for a
    /// call.
    pub async fn request_body(&self, route: &Route, call: &Call<'_>) -> Result<Value, ChatError> {
        let provider = route.provider;
        if let Base::Machine = provider.base {
            route
                .machine
                .as_ref()
                .ok_or(ChatError::NotConfigured(NotReady::NoMachine))?;
            return Ok(chat_completions::request_body(
                machine_dialect(provider),
                call,
            ));
        }
        let endpoint = self.endpoint(route.team, provider)?;
        Ok(match provider.wire {
            Wire::ChatCompletions(dialect) => chat_completions::request_body(dialect, call),
            Wire::OpenAiResponses => {
                openai::request_body(call.model, call.options, call.messages, call.tools, true)
            }
            Wire::AnthropicMessages => {
                let adaptive = self
                    .anthropic_model(&endpoint, call.model)
                    .await
                    .adaptive_thinking;
                anthropic::request_body(call, adaptive, true).0
            }
            Wire::Harness => return Err(harness_refused(provider)),
        })
    }

    /// Every model `provider` lists, with prices where known. OpenRouter's list is its catalog,
    /// which needs no key; the others list their own with `team`'s key, priced from that catalog
    /// (`prices_error` says why not, when it can't be read). Ids a session couldn't store are
    /// left out.
    pub async fn models(
        &self,
        team: Team,
        provider: &ProviderDef,
    ) -> Result<ProviderModels, ChatError> {
        let listed: Vec<anthropic::ListedModel> = match provider.wire {
            // A harness's models are its machine's report (`GET /api/machines`).
            Wire::Harness => return Err(harness_refused(provider)),
            Wire::ChatCompletions(Dialect::OpenRouter) => {
                let catalog = self.prices.catalog().await?;
                return Ok(ProviderModels {
                    models: catalog
                        .iter()
                        .map(|model| catalog_model(provider, model))
                        .collect(),
                    prices_error: None,
                });
            }
            // OpenAI's and Ollama's lists have the same shape.
            Wire::ChatCompletions(Dialect::Ollama) | Wire::OpenAiResponses => {
                let endpoint = self.endpoint(team, provider)?;
                chat_completions::list_models(&self.http, &endpoint)
                    .await
                    .map_err(|err| endpoint.redact(err))?
                    .into_iter()
                    .map(|id| anthropic::ListedModel {
                        id,
                        name: None,
                        context_length: None,
                        max_output_tokens: None,
                        efforts: Vec::new(),
                        adaptive_thinking: false,
                    })
                    .collect()
            }
            Wire::AnthropicMessages => {
                let endpoint = self.endpoint(team, provider)?;
                anthropic::list_models(&self.http, &endpoint)
                    .await
                    .map_err(|err| endpoint.redact(err))?
            }
        };
        let (catalog, prices_error) = match provider.pricing {
            Pricing::Catalog { .. } => match self.prices.catalog().await {
                Ok(catalog) => (Some(catalog), None),
                Err(err) => (None, Some(list_failure("OpenRouter's price list", &err))),
            },
            Pricing::Reported | Pricing::Free | Pricing::Subscription => (None, None),
        };
        let models = listed
            .into_iter()
            .filter(|model| match providers::check_model(provider, &model.id) {
                Ok(()) => true,
                Err(why) => {
                    tracing::warn!(provider = provider.id, %why, "leaving out a listed model");
                    false
                }
            })
            .map(|model| {
                let priced = match (provider.pricing, &catalog) {
                    (Pricing::Catalog { author, slug }, Some(catalog)) => {
                        pricing::find(catalog, author, slug, &model.id)
                    }
                    _ => None,
                };
                let (efforts, max_output_tokens) = match provider.wire {
                    Wire::AnthropicMessages => (model.efforts, model.max_output_tokens),
                    Wire::OpenAiResponses => priced.map_or((Vec::new(), None), |priced| {
                        (
                            priced.summary.efforts.clone(),
                            priced.summary.max_output_tokens,
                        )
                    }),
                    // Ollama's metadata names no levels: gpt-oss takes low to high, other
                    // thinking models only on or off. OpenRouter and harnesses returned above.
                    Wire::ChatCompletions(_) | Wire::Harness => (Vec::new(), None),
                };
                ProviderModel {
                    efforts,
                    max_output_tokens,
                    // Neither Anthropic nor OpenAI says, and the catalog's is OpenRouter's own.
                    default_effort: None,
                    name: model.name.unwrap_or_else(|| model.id.clone()),
                    group: None,
                    family: families::family(&model.id),
                    id: model.id,
                    context_length: model.context_length,
                    prices: match provider.pricing {
                        Pricing::Free => Some(free()),
                        _ => priced.map(|priced| priced.summary.prices.clone()),
                    },
                    supports_tools: priced.map(|priced| priced.summary.supports_tools),
                    priced_as: priced.map(|priced| priced.summary.id.clone()),
                    reads: reads_of(provider, priced),
                }
            })
            .collect();
        Ok(ProviderModels {
            models,
            prices_error,
        })
    }

    /// Where `provider`'s requests go, with `team`'s key and any of its header slots that are
    /// set. `NotConfigured` when `team` can't use it (`base_for`) or the key it needs is missing.
    fn endpoint(&self, team: Team, provider: &ProviderDef) -> Result<Endpoint<'_>, ChatError> {
        let base = self
            .base_for(team, provider)
            .map_err(ChatError::NotConfigured)?;
        let key = match provider.inference_key {
            Some(slot) => Some(ApiKey {
                slot,
                secret: self
                    .keys
                    .get(team, slot)
                    .ok_or(ChatError::NotConfigured(NotReady::NoKey(slot)))?,
            }),
            None => None,
        };
        let headers = provider
            .keys
            .iter()
            .filter_map(|def| {
                let secret = self.keys.get(team, def.name)?;
                Some((
                    def.header?,
                    ApiKey {
                        slot: def.name,
                        secret,
                    },
                ))
            })
            .collect();
        Ok(Endpoint { base, key, headers })
    }

    /// `model`'s context window on `route`, in tokens, when it is known: OpenRouter's from its
    /// catalog, Anthropic's from its model list (`max_input_tokens`), OpenAI's from the catalog
    /// entry it is priced as, a machine's as its owner stated it (`--window`) while it is linked.
    /// `None` for Ollama, whose list doesn't say, and when the list or the catalog can't be read
    /// now.
    pub async fn context_window(&self, route: &Route, model: &str) -> Option<u32> {
        let provider = route.provider;
        if let Base::Machine = provider.base {
            return self.machines.offered(route.machine.as_ref()?.id)?.window;
        }
        match (provider.wire, provider.pricing) {
            (Wire::AnthropicMessages, _) => {
                let endpoint = self.endpoint(route.team, provider).ok()?;
                self.anthropic_model(&endpoint, model).await.context_length
            }
            (Wire::ChatCompletions(Dialect::OpenRouter), _) => {
                let catalog = self.prices.catalog().await.ok()?;
                let listed = catalog.iter().find(|listed| listed.summary.id == model)?;
                Some(listed.summary.context_length)
            }
            (_, Pricing::Catalog { author, slug }) => {
                let catalog = self.prices.catalog().await.ok()?;
                let priced = pricing::find(&catalog, author, slug, model)?;
                Some(priced.summary.context_length)
            }
            _ => None,
        }
    }

    /// The most tokens a reply of `model` on `route` may use, thinking included, when it is known:
    /// from the same places as `context_window`. `None` for a machine's model and Ollama's, and
    /// when the list or the catalog can't be read now.
    pub async fn max_output(&self, route: &Route, model: &str) -> Option<u32> {
        let provider = route.provider;
        if let Base::Machine = provider.base {
            return None;
        }
        match (provider.wire, provider.pricing) {
            (Wire::AnthropicMessages, _) => {
                let endpoint = self.endpoint(route.team, provider).ok()?;
                self.anthropic_model(&endpoint, model)
                    .await
                    .max_output_tokens
            }
            (Wire::ChatCompletions(Dialect::OpenRouter), _) => {
                let catalog = self.prices.catalog().await.ok()?;
                let listed = catalog.iter().find(|listed| listed.summary.id == model)?;
                listed.summary.max_output_tokens
            }
            (_, Pricing::Catalog { author, slug }) => {
                let catalog = self.prices.catalog().await.ok()?;
                pricing::find(&catalog, author, slug, model)?
                    .summary
                    .max_output_tokens
            }
            _ => None,
        }
    }

    /// What `model` on `route` reads (`reads_of`), by the catalog entry it is priced as; as if it
    /// were unlisted when the catalog can't be read now.
    pub async fn reads(&self, route: &Route, model: &str) -> Reads {
        let catalog = self.prices.catalog().await.ok();
        let priced = catalog
            .as_deref()
            .and_then(|catalog| priced_in(route.provider, catalog, model));
        reads_of(route.provider, priced)
    }

    /// Whether OpenRouter's model `model` reads PDFs itself (`file` in its catalog entry), so a
    /// call that carries one asks for OpenRouter's `native` engine (`CallOptions::native_pdfs`).
    /// False for every other provider, and when the catalog doesn't say.
    pub async fn native_pdfs(&self, route: &Route, model: &str) -> bool {
        if !matches!(
            route.provider.wire,
            Wire::ChatCompletions(Dialect::OpenRouter)
        ) {
            return false;
        }
        let Ok(catalog) = self.prices.catalog().await else {
            return false;
        };
        priced_in(route.provider, &catalog, model).is_some_and(|priced| reads_input(priced, "file"))
    }

    /// The most a call to `model` on `route` can cost, before it is made: `prompt_tokens` (an
    /// estimate) and at most `output_tokens`, at its prices (`pricing::worst_case`); a free
    /// provider's call costs nothing.
    pub async fn worst_case(
        &self,
        route: &Route,
        model: &str,
        prompt_tokens: u32,
        output_tokens: u32,
    ) -> Result<UsdNanos, Unpriced> {
        self.priced(route, model, UsdNanos::ZERO, |priced| {
            pricing::worst_case(priced, prompt_tokens, output_tokens)
        })
        .await
    }

    /// As `worst_case`, by the length of the reply, with the first `cached_tokens` of the prompt
    /// in the provider's cache (`pricing::Worst::of`).
    pub async fn worst(
        &self,
        route: &Route,
        model: &str,
        (prompt_tokens, cached_tokens): (u32, u32),
    ) -> Result<pricing::Worst, Unpriced> {
        self.priced(route, model, pricing::Worst::FREE, |priced| {
            pricing::Worst::of(priced, prompt_tokens, cached_tokens)
        })
        .await
    }

    /// The weakest thinking level `model` on `route` takes, as the price list says
    /// (`ModelSummary::efforts`): `None` when it doesn't say, or the list can't be read, and the
    /// model then thinks at its default.
    pub async fn lowest_effort(&self, route: &Route, model: &str) -> Option<Effort> {
        let efforts = self
            .priced(route, model, Vec::new(), |priced| {
                Some(priced.summary.efforts.clone())
            })
            .await;
        efforts.ok()?.into_iter().min()
    }

    /// `model`'s list prices on `route` (`pricing::list_prices`); a free provider's are zero.
    pub async fn list_prices(
        &self,
        route: &Route,
        model: &str,
    ) -> Result<pricing::ListPrices, Unpriced> {
        let free = pricing::ListPrices::FREE;
        self.priced(route, model, free, pricing::list_prices).await
    }

    /// What `read` finds in the catalog entry `model` on `route` is priced as, or `free` for a
    /// free provider. OpenRouter's model is priced as its own catalog entry, Anthropic's and
    /// OpenAI's as the entry their calls are priced as.
    async fn priced<T>(
        &self,
        route: &Route,
        model: &str,
        free: T,
        read: impl FnOnce(&PricedModel) -> Option<T>,
    ) -> Result<T, Unpriced> {
        let priced_as = match route.provider.pricing {
            Pricing::Free | Pricing::Subscription => return Ok(free),
            Pricing::Reported => None,
            Pricing::Catalog { author, slug } => Some((author, slug)),
        };
        let catalog = self.prices.catalog().await.map_err(Unpriced::NoPriceList)?;
        let priced = match priced_as {
            Some((author, slug)) => pricing::find(&catalog, author, slug, model),
            None => catalog.iter().find(|listed| listed.summary.id == model),
        };
        priced.and_then(read).ok_or(Unpriced::NoPrice)
    }

    /// What Anthropic's model list says of `model`, read when `anthropic_models` doesn't name it.
    /// A model the fresh list doesn't name either gets the default: no adaptive thinking (the
    /// call goes without asking for it), no known window. When the list can't be read, that is
    /// logged and the default used; the next call reads again.
    async fn anthropic_model(&self, endpoint: &Endpoint<'_>, model: &str) -> AnthropicModel {
        if let Some(&known) = self.models_lock().get(model) {
            return known;
        }
        // Not under the lock: the read takes a moment. Calls that miss meanwhile read it too,
        // which costs a request, not a wrong answer.
        match anthropic::list_models(&self.http, endpoint).await {
            Ok(models) => {
                let mut known = self.models_lock();
                known.extend(models.into_iter().map(|listed| {
                    let model = AnthropicModel {
                        adaptive_thinking: listed.adaptive_thinking,
                        context_length: listed.context_length,
                        max_output_tokens: listed.max_output_tokens,
                    };
                    (listed.id, model)
                }));
                *known.entry(model.to_owned()).or_default()
            }
            Err(err) => {
                tracing::warn!(
                    error = %endpoint.redact(err),
                    model,
                    "reading Anthropic's model list failed; the call doesn't ask for thinking"
                );
                AnthropicModel::default()
            }
        }
    }

    fn models_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, AnthropicModel>> {
        self.anthropic_models
            .lock()
            .expect("the model lock is never held across a panic")
    }
}

/// The catalog entry `provider`'s model `model` is priced as: OpenRouter's own, Anthropic's and
/// OpenAI's by `pricing::find`; none for a provider priced otherwise.
fn priced_in<'c>(
    provider: &ProviderDef,
    catalog: &'c [PricedModel],
    model: &str,
) -> Option<&'c PricedModel> {
    match provider.pricing {
        Pricing::Catalog { author, slug } => pricing::find(catalog, author, slug, model),
        Pricing::Reported => catalog.iter().find(|listed| listed.summary.id == model),
        Pricing::Free | Pricing::Subscription => None,
    }
}

/// Whether catalog entry `priced` lists `modality` among its inputs.
fn reads_input(priced: &PricedModel, modality: &str) -> bool {
    priced
        .summary
        .input_modalities
        .iter()
        .any(|input| input == modality)
}

/// What a model of `provider` reads (`files::Reads`), by the catalog entry it is priced as
/// (`priced`; `None` when it isn't listed): OpenRouter's images as its entry says, and PDFs
/// always (OpenRouter reads them for any model); Anthropic's and OpenAI's images as their entry
/// says, and PDFs the same (their PDF input needs a model that reads images); a model server's
/// (Ollama's, a machine's) list doesn't say about images, and it takes no PDFs; a harness takes
/// no files here.
fn reads_of(provider: &ProviderDef, priced: Option<&PricedModel>) -> Reads {
    let images = priced.map(|priced| reads_input(priced, "image"));
    match (provider.base, provider.wire) {
        (Base::Machine, _) | (_, Wire::ChatCompletions(Dialect::Ollama)) => Reads {
            images: None,
            pdfs: Some(false),
        },
        (_, Wire::Harness) => Reads {
            images: Some(false),
            pdfs: Some(false),
        },
        (_, Wire::ChatCompletions(Dialect::OpenRouter)) => Reads {
            images,
            pdfs: Some(true),
        },
        (_, Wire::OpenAiResponses | Wire::AnthropicMessages) => Reads {
            images,
            pdfs: images,
        },
    }
}

/// OpenRouter's (`provider`'s) catalog entry `model`, as the model picker shows it.
fn catalog_model(provider: &ProviderDef, model: &PricedModel) -> ProviderModel {
    let summary = &model.summary;
    ProviderModel {
        reads: reads_of(provider, Some(model)),
        id: summary.id.clone(),
        name: summary.name.clone(),
        group: families::author(&summary.id),
        family: families::family(&summary.id),
        context_length: Some(summary.context_length),
        max_output_tokens: summary.max_output_tokens,
        prices: Some(summary.prices.clone()),
        supports_tools: Some(summary.supports_tools),
        priced_as: None,
        efforts: summary.efforts.clone(),
        default_effort: summary.default_effort,
    }
}

/// The dialect a machine's model server is spoken to in: its provider's, which the registry makes
/// chat completions (`providers` checks it).
fn machine_dialect(provider: &ProviderDef) -> Dialect {
    match provider.wire {
        Wire::ChatCompletions(dialect) => dialect,
        Wire::OpenAiResponses | Wire::AnthropicMessages | Wire::Harness => {
            panic!(
                "{}: a machine's model server speaks chat completions",
                provider.id
            )
        }
    }
}

/// Why a harness provider's model call isn't made: its turns run in the CLI on its machine.
fn harness_refused(provider: &ProviderDef) -> ChatError {
    ChatError::NotConfigured(NotReady::Harness {
        label: provider.label,
    })
}

/// A local server's prices.
fn free() -> TokenPrices {
    let zero = Price::PerMillionTokens {
        usd_nanos: UsdNanos::ZERO,
    };
    TokenPrices {
        prompt: zero,
        completion: zero,
        cache_read: None,
        cache_write: None,
        higher_above_prompt_tokens: None,
    }
}

/// A model server's response as the machine offering it relays it, read like an endpoint's own
/// (`chat_completions::Incoming`). `machine` is its name, for errors; `timeout` the call's.
struct Relayed<'a> {
    streamed: Streamed<'a>,
    machine: &'a str,
    timeout: Duration,
}

impl Incoming for Relayed<'_> {
    fn status(&self) -> u16 {
        self.streamed.status
    }

    fn is_event_stream(&self) -> bool {
        self.streamed.event_stream
    }

    fn retry_after(&self) -> Option<Duration> {
        self.streamed.retry_after
    }

    async fn chunk(&mut self) -> Result<Option<Bytes>, ChatError> {
        let (machine, timeout) = (self.machine, self.timeout);
        self.streamed
            .chunk()
            .await
            .map_err(|err| relayed_error(machine, err, timeout))
    }
}

/// A model call through machine `machine` that went wrong, as a model call's error. What can
/// pass (offline, a broken link or reply) is `Unavailable`, which a turn tries again.
fn relayed_error(machine: &str, err: StreamError, timeout: Duration) -> ChatError {
    match err {
        StreamError::Relay(RelayError::NoAnswer) => {
            ChatError::Unavailable(format!("{machine}'s link closed during the call"))
        }
        StreamError::Relay(err) => ChatError::Unavailable(machines::unavailable(machine, &err)),
        StreamError::Failed(why) => ChatError::Unavailable(format!("on {machine}, {why}")),
        StreamError::Refused(why) => {
            ChatError::BadResponse(format!("{machine} refused the call: {why}"))
        }
        StreamError::Timeout => ChatError::Timeout(timeout),
    }
}

/// What to tell someone whose list from `source` (a provider's label, or what else was read)
/// failed with `err`. `ChatError`'s own text is written for a failed model call.
pub fn list_failure(source: &str, err: &ChatError) -> String {
    match err {
        ChatError::NotConfigured(why) => why.to_string(),
        ChatError::Rejected { .. } => err.to_string(),
        ChatError::PaymentRequired(message) | ChatError::Unavailable(message) => {
            format!("{source} is unavailable: {message}")
        }
        ChatError::RateLimited { message, .. } => {
            format!("{source} is limiting this key's rate: {message}")
        }
        ChatError::Timeout(limit) => {
            format!("{source} didn't answer within {} seconds", limit.as_secs())
        }
        ChatError::Refused { status, message } => {
            format!("{source} refused the request ({status}): {message}")
        }
        ChatError::BadResponse(message) => format!("unexpected answer from {source}: {message}"),
        ChatError::MissingFile(_) => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_completions::{CallOptions, Message, ignore_delta};
    use crate::openrouter::{INFERENCE_KEY_VAR, OpenRouter};

    const OPENAI_KEY: &str = "OPENAI_API_KEY";

    fn provider(id: &str) -> &'static ProviderDef {
        providers::find(id).unwrap()
    }

    /// `provider`'s calls, paid by `team`.
    fn on(team: Team, provider: &'static ProviderDef) -> Route {
        Route {
            team,
            provider,
            machine: None,
        }
    }

    /// `model` at `provider` says "hi", with no tools.
    async fn call(
        inference: &Inference,
        provider: &'static ProviderDef,
        model: &str,
        options: CallOptions,
    ) -> Result<Completion, ChatError> {
        let messages = user();
        let call = Call {
            model,
            options,
            messages: &messages,
            tools: &[],
            on_delta: &ignore_delta,
        };
        match inference
            .complete(&on(Team::FIRST, provider), &call, std::future::pending())
            .await?
        {
            Ended::Replied(completion) => Ok(completion),
            Ended::Stopped { .. } => panic!("nothing stops this call"),
        }
    }

    /// Every provider, and OpenRouter's catalog, at `fake`.
    fn inference(fake: &FakeEndpoint, keys: Arc<Keys>) -> Inference {
        let openrouter = OpenRouter::new(fake.base.clone(), Arc::clone(&keys)).unwrap();
        Inference::new(
            keys,
            PriceBook::new(Arc::new(openrouter)),
            "vendor/model".into(),
            no_machines(),
            |_| Some(fake.base.clone()),
        )
    }

    /// Where no machine ever links.
    fn no_machines() -> Arc<Machines> {
        Arc::new(Machines::new(
            crate::db::Db::open_in_memory().unwrap(),
            None,
        ))
    }

    fn all_keys() -> Arc<Keys> {
        Keys::detached(&[
            (INFERENCE_KEY_VAR, "sk-or"),
            (anthropic::KEY_VAR, "sk-ant"),
            (OPENAI_KEY, "sk-oai"),
        ])
    }

    fn user() -> Vec<Message> {
        vec![Message::User("hi".into())]
    }

    fn chat_reply(model: &str, usage: Value) -> Reply {
        Reply::json(
            200,
            json!({
                "model": model,
                "choices": [{ "finish_reason": "stop", "message": { "role": "assistant", "content": "ok" } }],
                "usage": usage,
            }),
        )
    }

    fn openai_reply(model: &str, usage: Value) -> Reply {
        Reply::json(
            200,
            json!({
                "object": "response",
                "status": "completed",
                "model": model,
                "output": [{
                    "id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
                    "content": [{ "type": "output_text", "text": "ok", "annotations": [] }],
                }],
                "usage": usage,
            }),
        )
    }

    fn claude_reply() -> Reply {
        Reply::json(
            200,
            json!({
                "type": "message",
                "model": "claude-haiku-5-5-20261007",
                "content": [{ "type": "text", "text": "ok" }],
                "stop_reason": "end_turn",
                "usage": { "input_tokens": 1000, "output_tokens": 100 },
            }),
        )
    }

    /// Anthropic's model list: Haiku 5.5 takes adaptive thinking, Haiku 4.5 doesn't.
    fn claude_list() -> Reply {
        let model = |id: &str, adaptive: bool| {
            json!({
                "type": "model",
                "id": id,
                "capabilities": { "thinking": {
                    "supported": true,
                    "types": { "adaptive": { "supported": adaptive }, "enabled": { "supported": true } },
                } },
            })
        };
        Reply::json(
            200,
            json!({
                "data": [model("claude-haiku-5-5", true), model("claude-haiku-4-5-20251001", false)],
                "has_more": false,
            }),
        )
    }

    fn catalog_reply() -> Reply {
        let entry = |id: &str, prompt: &str, completion: &str| {
            json!({
                "id": id,
                "name": id,
                "context_length": 200000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": prompt, "completion": completion },
                "supported_parameters": ["tools"],
                "reasoning": { "supported_efforts": ["high", "low", "none"], "default_effort": "low" },
                "top_provider": { "max_completion_tokens": 128000 },
            })
        };
        Reply::json(
            200,
            json!({ "data": [
                entry("anthropic/claude-haiku-5.5", "0.000001", "0.000005"),
                entry("openai/gpt-x", "0.000002", "0.000008"),
            ] }),
        )
    }

    fn down() -> Reply {
        Reply::json(503, json!({ "error": { "message": "down" } }))
    }

    /// The most a call of 1000 prompt tokens and 100 reply tokens to `model` at `provider_id`
    /// can cost.
    async fn worst(
        inference: &Inference,
        provider_id: &str,
        model: &str,
    ) -> Result<UsdNanos, Unpriced> {
        let route = on(Team::FIRST, provider(provider_id));
        inference.worst_case(&route, model, 1_000, 100).await
    }

    #[tokio::test]
    async fn a_calls_worst_case_is_priced_as_the_call_would_be_and_a_free_providers_is_zero() {
        let entry = |id: &str, prompt: &str| {
            json!({
                "id": id,
                "name": id,
                "context_length": 200000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": prompt, "completion": "0.000005" },
                "supported_parameters": ["tools"],
            })
        };
        let fake = FakeEndpoint::start(vec![Reply::json(
            200,
            json!({ "data": [
                entry("vendor/model", "0.000001"),
                entry("anthropic/claude-haiku-5.5", "0.000002"),
                entry("openrouter/auto", "-1"),
            ] }),
        )])
        .await;
        let priced = inference(&fake, all_keys());
        let usd = |nanos| UsdNanos::from_nanos(nanos).unwrap();

        // 1000 at $1/M and 100 at $5/M.
        let openrouter = worst(&priced, "openrouter", "vendor/model").await;
        assert_eq!(openrouter.unwrap(), usd(1_500_000));
        // A dated Claude id is priced as its undated entry: 1000 at $2/M and 100 at $5/M.
        let claude = worst(&priced, "anthropic", "claude-haiku-5-5-20261007").await;
        assert_eq!(claude.unwrap(), usd(2_500_000));
        // A router's price varies, and a model the list lacks has none.
        let router = worst(&priced, "openrouter", "openrouter/auto").await;
        assert!(matches!(router, Err(Unpriced::NoPrice)), "{router:?}");
        let unlisted = worst(&priced, "openai", "gpt-unlisted").await;
        assert!(matches!(unlisted, Err(Unpriced::NoPrice)), "{unlisted:?}");
        assert_eq!(
            worst(&priced, "ollama", "llama3").await.unwrap(),
            UsdNanos::ZERO
        );
        assert_eq!(fake.seen().len(), 1, "one read of the price list");

        let unreadable = FakeEndpoint::start(vec![down()]).await;
        let why = worst(
            &inference(&unreadable, all_keys()),
            "openrouter",
            "vendor/model",
        )
        .await;
        assert!(matches!(why, Err(Unpriced::NoPriceList(_))), "{why:?}");
        assert_eq!(
            why.unwrap_err().to_string(),
            "OpenRouter's price list is unavailable: HTTP 503: down"
        );
    }

    #[tokio::test]
    async fn each_provider_gets_its_own_api_and_key() {
        let fake = FakeEndpoint::start(vec![
            chat_reply("vendor/model", json!({ "cost": 0.0001 })),
            claude_list(),
            claude_reply(),
            catalog_reply(),
            openai_reply("gpt-x", json!({})),
            chat_reply("llama3.2:3b", json!({})),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        for (id, model) in [
            ("openrouter", "vendor/model"),
            ("anthropic", "claude-haiku-5-5"),
            ("openai", "gpt-x"),
            ("ollama", "llama3.2:3b"),
        ] {
            call(&inference, provider(id), model, CallOptions::default())
                .await
                .unwrap();
        }

        let seen = fake.seen();
        let sent: Vec<(&str, Option<&str>, Option<&str>)> = seen
            .iter()
            .map(|seen| {
                (
                    seen.path.as_str(),
                    seen.authorization.as_deref(),
                    seen.headers.get("x-api-key").map(|v| v.to_str().unwrap()),
                )
            })
            .collect();
        assert_eq!(
            sent,
            [
                ("/chat/completions", Some("Bearer sk-or"), None),
                // Anthropic's list says whether the model takes adaptive thinking.
                ("/models?limit=1000", None, Some("sk-ant")),
                ("/messages", None, Some("sk-ant")),
                // Anthropic's call is priced from OpenRouter's catalog, which takes no key.
                ("/models", None, None),
                ("/responses", Some("Bearer sk-oai"), None),
                ("/chat/completions", None, None),
            ]
        );
        assert_eq!(seen[4].body["store"], false);
        assert_eq!(seen[5].body["max_tokens"], 8192);
        // No workspace is set, so none is named.
        assert!(
            seen.iter()
                .all(|s| !s.headers.contains_key("anthropic-workspace-id"))
        );
    }

    #[tokio::test]
    async fn a_set_workspace_goes_with_every_anthropic_request_and_nowhere_else() {
        let fake = FakeEndpoint::start(vec![
            claude_list(),
            claude_reply(),
            catalog_reply(),
            Reply::json(200, json!({ "data": [], "has_more": false })),
            chat_reply("vendor/model", json!({ "cost": 0.0001 })),
        ])
        .await;
        let keys = Keys::detached(&[
            (INFERENCE_KEY_VAR, "sk-or"),
            (anthropic::KEY_VAR, "sk-ant-all-workspaces"),
            (anthropic::WORKSPACE_VAR, "wrkspc_01Test"),
        ]);
        let inference = inference(&fake, keys);
        let options = CallOptions::default();
        let anthropic = provider("anthropic");
        call(&inference, anthropic, "claude-haiku-5-5", options)
            .await
            .unwrap();
        inference.models(Team::FIRST, anthropic).await.unwrap();
        call(&inference, provider("openrouter"), "vendor/model", options)
            .await
            .unwrap();

        let seen = fake.seen();
        let workspaces: Vec<(&str, Option<&str>)> = seen
            .iter()
            .map(|seen| {
                let workspace = seen.headers.get("anthropic-workspace-id");
                (seen.path.as_str(), workspace.map(|v| v.to_str().unwrap()))
            })
            .collect();
        assert_eq!(
            workspaces,
            [
                // The call's own read of the model list, for its thinking.
                ("/models?limit=1000", Some("wrkspc_01Test")),
                ("/messages", Some("wrkspc_01Test")),
                // OpenRouter's catalog, for the price.
                ("/models", None),
                ("/models?limit=1000", Some("wrkspc_01Test")),
                ("/chat/completions", None),
            ]
        );
    }

    #[tokio::test]
    async fn costs_are_reported_estimated_or_free() {
        let fake = FakeEndpoint::start(vec![
            chat_reply("vendor/model", json!({ "cost": 0.0001 })),
            claude_list(),
            claude_reply(),
            catalog_reply(),
            // OpenAI reports tokens only; the catalog is already read.
            openai_reply(
                "gpt-x-2026-01-01",
                json!({ "input_tokens": 1000, "output_tokens": 10, "cost": 9 }),
            ),
            openai_reply(
                "gpt-unknown",
                json!({ "input_tokens": 1, "output_tokens": 1 }),
            ),
            chat_reply(
                "llama3.2:3b",
                json!({ "prompt_tokens": 1, "completion_tokens": 1 }),
            ),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        let mut costs = Vec::new();
        for (id, model) in [
            ("openrouter", "vendor/model"),
            ("anthropic", "claude-haiku-5-5"),
            ("openai", "gpt-x"),
            ("openai", "gpt-unknown"),
            ("ollama", "llama3.2:3b"),
        ] {
            let completion = call(&inference, provider(id), model, CallOptions::default())
                .await
                .unwrap();
            costs.push(completion.cost.map(UsdNanos::nanos));
        }
        assert_eq!(
            costs,
            [
                Some(100_000),
                // 1000 prompt tokens at $1/M and 100 completion tokens at $5/M.
                Some(1_500_000),
                // A dated id is priced as its undated entry; a reported `cost` is ignored.
                Some(2_080_000),
                None,
                Some(0),
            ]
        );
    }

    #[tokio::test]
    async fn a_reply_that_has_arrived_is_priced_and_kept_when_stop_finishes_meanwhile() {
        use tokio::sync::Notify;

        // The catalog request, which prices the reply, lets `stop` finish, and only then is the
        // catalog released.
        let (stop_now, release_now, release) = (
            Arc::new(Notify::new()),
            Arc::new(Notify::new()),
            Arc::new(Notify::new()),
        );
        let hook = (Arc::clone(&stop_now), Arc::clone(&release_now));
        let fake = FakeEndpoint::start(vec![
            claude_list(),
            Reply::json(
                200,
                json!({
                    "type": "message",
                    "model": "claude-haiku-5-5-20261007",
                    "content": [{ "type": "tool_use", "id": "toolu_1", "name": "list_projects", "input": {} }],
                    "stop_reason": "tool_use",
                    "usage": { "input_tokens": 1000, "output_tokens": 100 },
                }),
            ),
            catalog_reply()
                .on_request(move || {
                    hook.0.notify_one();
                    hook.1.notify_one();
                })
                .wait_for(Arc::clone(&release)),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        let messages = user();
        let call = Call {
            model: "claude-haiku-5-5",
            options: CallOptions::default(),
            messages: &messages,
            tools: &[],
            on_delta: &ignore_delta,
        };
        let route = on(Team::FIRST, provider("anthropic"));
        let (ended, ()) = tokio::join!(
            inference.complete(&route, &call, stop_now.notified()),
            async {
                tokio::time::timeout(Duration::from_secs(10), release_now.notified())
                    .await
                    .expect("the catalog is asked for within 10 s");
                release.notify_one();
            },
        );

        let Ended::Replied(completion) = ended.unwrap() else {
            panic!("the reply was dropped")
        };
        assert_eq!(completion.tool_calls.len(), 1);
        // 1000 prompt tokens at $1/M and 100 completion tokens at $5/M.
        assert_eq!(completion.cost.map(UsdNanos::nanos), Some(1_500_000));
    }

    /// A Claude reply Stop cuts costs at least its prompt, as `message_start` said it came to,
    /// and its reply so far at about 4 characters a token.
    #[tokio::test]
    async fn a_cut_claude_reply_is_priced_from_its_prompt_and_what_streamed() {
        use tokio::sync::Notify;

        use crate::chat_completions::fake::{Part, sse_bytes};

        let held = Arc::new(Notify::new());
        let events = [
            json!({ "type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant",
                "model": "claude-haiku-5-5-20261007", "content": [], "stop_reason": null,
                "usage": { "input_tokens": 1000, "output_tokens": 1 } } }),
            json!({ "type": "content_block_start", "index": 0,
                    "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0,
                    "delta": { "type": "text_delta", "text": "x".repeat(400) } }),
        ];
        let fake = FakeEndpoint::start(vec![
            claude_list(),
            Reply::stream(vec![
                Part::Bytes(sse_bytes(&events)),
                Part::Wait(Arc::clone(&held)),
            ]),
            catalog_reply(),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        let messages = user();
        let stop_now = Notify::new();
        let on_delta = |delta: Delta<'_>| {
            if let Delta::Text(_) = delta {
                stop_now.notify_one();
            }
        };
        let call = Call {
            model: "claude-haiku-5-5",
            options: CallOptions::default(),
            messages: &messages,
            tools: &[],
            on_delta: &on_delta,
        };
        let route = on(Team::FIRST, provider("anthropic"));
        let ended = tokio::time::timeout(
            Duration::from_secs(10),
            inference.complete(&route, &call, stop_now.notified()),
        )
        .await
        .expect("the cut ends within 10 s");

        let Ended::Stopped { cost } = ended.unwrap() else {
            panic!("the reply wasn't cut")
        };
        // 1000 prompt tokens at $1/M and 100 reply tokens at $5/M.
        assert_eq!(cost.map(UsdNanos::nanos), Some(1_500_000));
    }

    #[tokio::test]
    async fn a_call_whose_prices_cant_be_read_still_succeeds_unpriced() {
        let fake = FakeEndpoint::start(vec![claude_list(), claude_reply(), down()]).await;
        let completion = call(
            &inference(&fake, all_keys()),
            provider("anthropic"),
            "claude-haiku-5-5",
            CallOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            (completion.text.as_deref(), completion.cost),
            (Some("ok"), None)
        );
    }

    /// Each request's path, and for a message, its `thinking` field ("-" when it has none).
    fn paths_and_thinking(fake: &FakeEndpoint) -> Vec<(String, String)> {
        fake.seen()
            .iter()
            .map(|seen| {
                let thinking = match seen.path.as_str() {
                    "/messages" => seen
                        .body
                        .get("thinking")
                        .map_or_else(|| "-".to_owned(), Value::to_string),
                    _ => String::new(),
                };
                (seen.path.clone(), thinking)
            })
            .collect()
    }

    #[tokio::test]
    async fn claude_is_asked_to_think_where_its_model_list_says_it_can() {
        let fake = FakeEndpoint::start(vec![
            claude_list(),
            claude_reply(),
            catalog_reply(),
            claude_reply(),
            claude_reply(),
            claude_list(),
            claude_reply(),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        for model in [
            "claude-haiku-5-5",
            "claude-haiku-4-5-20251001",
            "claude-haiku-5-5",
            "claude-unlisted",
        ] {
            call(
                &inference,
                provider("anthropic"),
                model,
                CallOptions::default(),
            )
            .await
            .unwrap();
        }

        let asked = r#"{"display":"summarized","type":"adaptive"}"#;
        let list = || ("/models?limit=1000".to_owned(), String::new());
        let message = |thinking: &str| ("/messages".to_owned(), thinking.to_owned());
        assert_eq!(
            paths_and_thinking(&fake),
            [
                list(),
                message(asked),
                // OpenRouter's catalog, for the price.
                ("/models".to_owned(), String::new()),
                // The list is read once for the models it names...
                message("-"),
                message(asked),
                // ...and again for one it didn't, which takes no thinking field.
                list(),
                message("-"),
            ]
        );
    }

    #[tokio::test]
    async fn a_model_list_that_cant_be_read_leaves_thinking_out_and_is_read_again() {
        let fake = FakeEndpoint::start(vec![
            down(),
            claude_reply(),
            catalog_reply(),
            claude_list(),
            claude_reply(),
        ])
        .await;
        let inference = inference(&fake, all_keys());
        for _ in 0..2 {
            call(
                &inference,
                provider("anthropic"),
                "claude-haiku-5-5",
                CallOptions::default(),
            )
            .await
            .unwrap();
        }

        let list = || ("/models?limit=1000".to_owned(), String::new());
        assert_eq!(
            paths_and_thinking(&fake),
            [
                list(),
                ("/messages".to_owned(), "-".to_owned()),
                ("/models".to_owned(), String::new()),
                list(),
                (
                    "/messages".to_owned(),
                    r#"{"display":"summarized","type":"adaptive"}"#.to_owned()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn a_provider_without_its_key_is_not_configured_and_nothing_is_sent() {
        let fake = FakeEndpoint::start(vec![]).await;
        let inference = inference(&fake, Keys::detached(&[]));
        for (id, slot) in [
            ("openrouter", INFERENCE_KEY_VAR),
            ("anthropic", anthropic::KEY_VAR),
            ("openai", OPENAI_KEY),
        ] {
            let missing = NotReady::NoKey(slot);
            assert_eq!(
                inference.ready(&on(Team::FIRST, provider(id))),
                Err(missing)
            );
            assert_eq!(
                call(&inference, provider(id), "m", CallOptions::default())
                    .await
                    .unwrap_err(),
                ChatError::NotConfigured(missing)
            );
            // OpenRouter's list is its public catalog, which needs no key (and the fake has
            // nothing to answer with).
            let list_error = if id == "openrouter" {
                ChatError::Unavailable("HTTP 500: fake endpoint: script exhausted".into())
            } else {
                ChatError::NotConfigured(missing)
            };
            assert_eq!(
                inference.models(Team::FIRST, provider(id)).await.err(),
                Some(list_error)
            );
        }
        // The owner's model server needs none.
        assert_eq!(
            inference.ready(&on(Team::FIRST, provider("ollama"))),
            Ok(())
        );
        // Only OpenRouter's catalog was asked for.
        assert_eq!(fake.seen().len(), 1);
        // The message says where to add one, and names no variable: on a hosted server only its
        // operator could set it.
        let message = ChatError::NotConfigured(NotReady::NoKey(anthropic::KEY_VAR)).to_string();
        assert_eq!(
            message,
            "No Anthropic API key: add one in Settings → Providers."
        );
    }

    #[tokio::test]
    async fn a_key_the_provider_echoes_in_an_error_is_redacted() {
        const KEY: &str = "sk-oai-0123456789abcdef";
        // With the key after it, past the 300-character cut, which falls inside the key.
        let filler = "x".repeat(290);
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                401,
                json!({ "error": { "message": format!("Incorrect API key provided: {KEY}.") } }),
            ),
            Reply::json(
                500,
                json!({ "error": { "message": format!("{filler}{KEY}") } }),
            ),
            Reply::json(
                401,
                json!({ "error": { "message": format!("bad key {KEY}") } }),
            ),
        ])
        .await;
        let inference = inference(&fake, Keys::detached(&[(OPENAI_KEY, KEY)]));
        let openai = provider("openai");
        let rejected = |message: &str| ChatError::Rejected {
            key: Some(OPENAI_KEY),
            message: message.into(),
        };
        assert_eq!(
            call(&inference, openai, "gpt-x", CallOptions::default())
                .await
                .unwrap_err(),
            rejected("Incorrect API key provided: [redacted].")
        );
        assert_eq!(
            call(&inference, openai, "gpt-x", CallOptions::default())
                .await
                .unwrap_err(),
            ChatError::Unavailable(format!("{filler}[redacted]…"))
        );
        assert_eq!(
            inference.models(Team::FIRST, openai).await.err(),
            Some(rejected("bad key [redacted]"))
        );
    }

    #[tokio::test]
    async fn the_owners_model_server_is_off_unless_set_and_then_only_the_owners_teams_use_it() {
        let fake = FakeEndpoint::start(vec![]).await;
        let keys = Keys::detached(&[]);
        // OpenRouter, Anthropic and OpenAI at the fake; Ollama at `ollama`.
        let at = |ollama: Option<Url>| {
            let base = fake.base.clone();
            let openrouter = OpenRouter::new(base.clone(), Arc::clone(&keys)).unwrap();
            Inference::new(
                Arc::clone(&keys),
                PriceBook::new(Arc::new(openrouter)),
                "vendor/model".into(),
                no_machines(),
                move |provider| match provider.base {
                    Base::Fixed(_) => Some(base.clone()),
                    Base::Variable(_) => ollama.clone(),
                    Base::Machine | Base::Harness(_) => None,
                },
            )
        };
        let ollama = provider("ollama");
        let owners = Team::FIRST;
        let other = Team {
            id: 2,
            deployment_keys: false,
            manages: true,
        };
        let messages = user();
        let call = Call {
            model: "m",
            options: CallOptions::default(),
            messages: &messages,
            tools: &[],
            on_delta: &ignore_delta,
        };

        // Unset: off for every team.
        let off = at(None);
        let unset = NotReady::Off {
            label: "Ollama",
            var: "DIRECTOR_OLLAMA_URL",
        };
        for team in [owners, other] {
            assert_eq!(off.ready(&on(team, ollama)), Err(unset));
            let refused = off
                .complete(&on(team, ollama), &call, std::future::pending())
                .await;
            assert_eq!(refused.err(), Some(ChatError::NotConfigured(unset)));
            let list = off.models(team, ollama).await;
            assert_eq!(list.err(), Some(ChatError::NotConfigured(unset)));
        }
        assert_eq!(
            unset.to_string(),
            "Ollama isn't set up on this server: DIRECTOR_OLLAMA_URL is unset"
        );

        // Set: the owner's teams use it, and another team gets nothing of it.
        let set = at(Some(fake.base.clone()));
        let theirs = NotReady::OwnersOnly { label: "Ollama" };
        assert_eq!(set.ready(&on(owners, ollama)), Ok(()));
        assert_eq!(set.base_for(owners, ollama), Ok(&fake.base));
        assert_eq!(set.ready(&on(other, ollama)), Err(theirs));
        let refused = set
            .complete(&on(other, ollama), &call, std::future::pending())
            .await;
        assert_eq!(refused.err(), Some(ChatError::NotConfigured(theirs)));
        let list = set.models(other, ollama).await;
        assert_eq!(list.err(), Some(ChatError::NotConfigured(theirs)));
        assert_eq!(
            theirs.to_string(),
            "Ollama on this server is for the server owner's teams"
        );
        // The other providers are any team's: its own keys decide.
        let openai = provider("openai");
        assert_eq!(
            set.ready(&on(other, openai)),
            Err(NotReady::NoKey(OPENAI_KEY))
        );

        // Nothing was sent anywhere.
        assert_eq!(fake.seen().len(), 0);
    }

    #[tokio::test]
    async fn a_key_saved_after_startup_is_used_by_the_next_call() {
        let fake = FakeEndpoint::start(vec![openai_reply("m", json!({}))]).await;
        let keys = Keys::detached(&[]);
        let inference = inference(&fake, Arc::clone(&keys));
        let openai = provider("openai");
        assert!(inference.ready(&on(Team::FIRST, openai)).is_err());

        keys.save(Team::FIRST, OPENAI_KEY, "sk-saved-later")
            .await
            .unwrap();
        assert_eq!(inference.ready(&on(Team::FIRST, openai)), Ok(()));
        call(&inference, openai, "m", CallOptions::default())
            .await
            .unwrap();
        // Removing it takes effect at once too.
        keys.remove(Team::FIRST, OPENAI_KEY).await.unwrap();
        assert_eq!(
            inference.ready(&on(Team::FIRST, openai)),
            Err(NotReady::NoKey(OPENAI_KEY))
        );

        // One model call (and the price list, read to price it).
        let seen = fake.seen();
        let calls: Vec<_> = seen
            .iter()
            .filter(|seen| seen.path == "/responses")
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].authorization.as_deref(),
            Some("Bearer sk-saved-later")
        );
    }

    #[tokio::test]
    async fn model_lists_are_priced_from_the_catalog_where_it_has_them() {
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "data": [
                    { "id": "gpt-x-2026-01-01" },
                    { "id": "text-embedding-9" },
                    { "id": "has space" },
                ] }),
            ),
            catalog_reply(),
            Reply::json(200, json!({ "data": [{ "id": "llama3.2:3b" }] })),
            Reply::json(
                200,
                json!({ "data": [{ "id": "claude-haiku-5-5", "max_tokens": 64000, "capabilities": {
                    "effort": { "supported": true, "high": { "supported": true } },
                } }], "has_more": false }),
            ),
        ])
        .await;
        let inference = inference(&fake, all_keys());

        let openai = inference
            .models(Team::FIRST, provider("openai"))
            .await
            .unwrap();
        assert_eq!(openai.prices_error, None);
        let ids: Vec<&str> = openai.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-x-2026-01-01", "text-embedding-9"]);
        let gpt = &openai.models[0];
        assert_eq!(gpt.priced_as.as_deref(), Some("openai/gpt-x"));
        assert_eq!(gpt.supports_tools, Some(true));
        assert!(gpt.prices.is_some());
        assert_eq!(gpt.name, "gpt-x-2026-01-01");
        let embedding = &openai.models[1];
        assert_eq!(
            (
                embedding.prices.is_none(),
                embedding.supports_tools,
                &embedding.priced_as
            ),
            (true, None, &None)
        );

        // OpenRouter's list is the catalog itself, already read.
        let openrouter = inference
            .models(Team::FIRST, provider("openrouter"))
            .await
            .unwrap();
        assert_eq!(openrouter.models.len(), 2);
        assert_eq!(openrouter.models[0].priced_as, None);

        let ollama = inference
            .models(Team::FIRST, provider("ollama"))
            .await
            .unwrap();
        assert_eq!(ollama.models[0].id, "llama3.2:3b");
        assert_eq!(
            ollama.models[0].prices.as_ref().unwrap().prompt,
            free().prompt
        );

        // Thinking levels: OpenRouter's with its default; OpenAI's from the entry it is priced
        // as, without OpenRouter's default; Anthropic's from its own list, not the catalog's.
        let anthropic = inference
            .models(Team::FIRST, provider("anthropic"))
            .await
            .unwrap();
        let levels = |model: &ProviderModel| (model.efforts.clone(), model.default_effort);
        let catalog_levels = vec![Effort::High, Effort::Low, Effort::None];
        assert_eq!(
            levels(&openrouter.models[0]),
            (catalog_levels.clone(), Some(Effort::Low))
        );
        assert_eq!(levels(gpt), (catalog_levels, None));
        assert_eq!(levels(embedding), (vec![], None));
        assert_eq!(levels(&anthropic.models[0]), (vec![Effort::High], None));
        assert_eq!(levels(&ollama.models[0]), (vec![], None));
        // Reply limits come from the same places as the levels.
        let most = |model: &ProviderModel| model.max_output_tokens;
        assert_eq!(most(&openrouter.models[0]), Some(128_000));
        assert_eq!(most(gpt), Some(128_000));
        assert_eq!(most(embedding), None);
        assert_eq!(most(&anthropic.models[0]), Some(64_000));
        assert_eq!(most(&ollama.models[0]), None);
        // Groups are OpenRouter's authors only; families come from the id either way.
        let placed = |model: &ProviderModel| (model.group.clone(), model.family.clone());
        assert_eq!(
            placed(&openrouter.models[0]),
            (Some("anthropic".to_owned()), "Claude 5.5".to_owned())
        );
        // "x" is a product word before the date, like "image" in gpt-image-1.5.
        assert_eq!(placed(gpt), (None, "GPT x".to_owned()));
        assert_eq!(
            placed(&anthropic.models[0]),
            (None, "Claude 5.5".to_owned())
        );
        assert_eq!(placed(&ollama.models[0]), (None, "Llama 3.2".to_owned()));
        assert_eq!(fake.seen().len(), 4);
    }

    #[tokio::test]
    async fn a_model_list_without_prices_says_why() {
        let fake = FakeEndpoint::start(vec![
            Reply::json(
                200,
                json!({ "data": [{ "type": "model", "id": "claude-haiku-5-5", "display_name": "Claude Haiku 5.5" }], "has_more": false }),
            ),
            down(),
        ])
        .await;
        let listed = inference(&fake, all_keys())
            .models(Team::FIRST, provider("anthropic"))
            .await
            .unwrap();
        assert_eq!(listed.models[0].name, "Claude Haiku 5.5");
        assert!(listed.models[0].prices.is_none());
        assert_eq!(
            listed.prices_error.as_deref(),
            Some("OpenRouter's price list is unavailable: HTTP 503: down")
        );
    }

    #[test]
    fn list_failures_name_their_source() {
        assert_eq!(
            list_failure(
                "Ollama",
                &ChatError::Unavailable("error sending request".into())
            ),
            "Ollama is unavailable: error sending request"
        );
        assert_eq!(
            list_failure("OpenAI", &ChatError::Timeout(Duration::from_secs(20))),
            "OpenAI didn't answer within 20 seconds"
        );
        assert_eq!(
            list_failure(
                "OpenAI",
                &ChatError::Rejected {
                    key: Some(OPENAI_KEY),
                    message: "bad key".into()
                }
            ),
            "OpenAI rejected OPENAI_API_KEY: bad key"
        );
    }
}
