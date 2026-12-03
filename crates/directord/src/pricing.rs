//! What a call cost when the provider doesn't say: Anthropic and OpenAI report tokens, not money.
//! The estimate uses OpenRouter's public catalog, which lists those models at their providers'
//! own prices, and is read at most once an hour.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::chat_completions::{ChatError, Completion};
use crate::money::UsdNanos;
use crate::openrouter::{self, OpenRouter, OpenRouterError, Price, PricedModel};

/// How long one read of the catalog is used.
const FRESH_FOR: Duration = Duration::from_secs(60 * 60);
/// How long after a failed read the next one is tried; the last good read is used meanwhile.
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// An Anthropic model id as OpenRouter's slug: `claude-haiku-5-5` and
/// `claude-haiku-5-5-20261007` are `claude-haiku-5.5`. Drops a trailing `-YYYYMMDD`, and a dash
/// between two digits becomes a dot.
pub fn anthropic_slug(id: &str) -> String {
    let id = strip_suffix_shaped(id, "-dddddddd");
    let bytes = id.as_bytes();
    id.char_indices()
        .map(|(i, c)| {
            let between_digits = i > 0
                && bytes[i - 1].is_ascii_digit()
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit);
            if c == '-' && between_digits { '.' } else { c }
        })
        .collect()
}

/// An OpenAI model id as OpenRouter's slug: `gpt-5.4-nano-2026-03-17` is `gpt-5.4-nano`. Drops a
/// trailing `-YYYY-MM-DD`.
pub fn openai_slug(id: &str) -> String {
    strip_suffix_shaped(id, "-dddd-dd-dd").to_owned()
}

/// `id` without its end if that end has `shape`'s form: `d` is any ASCII digit, any other byte is
/// itself. Unchanged if the id is no longer than the shape.
fn strip_suffix_shaped<'a>(id: &'a str, shape: &str) -> &'a str {
    let Some(start) = id.len().checked_sub(shape.len()).filter(|&start| start > 0) else {
        return id;
    };
    let matches = id.as_bytes()[start..]
        .iter()
        .zip(shape.bytes())
        .all(|(&b, s)| {
            if s == b'd' {
                b.is_ascii_digit()
            } else {
                b == s
            }
        });
    if matches { &id[..start] } else { id }
}

/// The catalog entry a provider's model `id` is priced as: `{author}/{id}`, else
/// `{author}/{slug(id)}`. Variants such as `:batch` or `:free` are never picked.
pub fn find<'a>(
    catalog: &'a [PricedModel],
    author: &str,
    slug: fn(&str) -> String,
    id: &str,
) -> Option<&'a PricedModel> {
    let entry = |wanted: String| {
        catalog
            .iter()
            .find(|model| model.summary.id == wanted && !model.summary.id.contains(':'))
    };
    entry(format!("{author}/{id}")).or_else(|| entry(format!("{author}/{}", slug(id))))
}

/// What `completion` cost at `model`'s prices, at the tier its prompt size falls in: the prompt
/// tokens neither read from nor written to the cache at the prompt price, cache reads and cache
/// writes at theirs (OpenRouter's cache write price is Anthropic's five-minute one, the kind
/// `anthropic` asks for), and completion tokens at the completion price. Rounded half up to the
/// nanodollar. `None` when the call reported no token counts, the counts don't add up, or a
/// price it needs is missing or variable.
pub fn estimate(model: &PricedModel, completion: &Completion) -> Option<UsdNanos> {
    let prompt = completion.prompt_tokens?;
    let output = completion.completion_tokens?;
    let cached = completion.cached_tokens.unwrap_or(0);
    let written = completion.cache_write_tokens.unwrap_or(0);
    let uncached = prompt.checked_sub(cached)?.checked_sub(written)?;

    let base = &model.summary.prices;
    let prices = match model
        .tiers
        .iter()
        .rev()
        .find(|tier| prompt > tier.above_prompt_tokens)
    {
        Some(tier) => (
            tier.prompt,
            tier.completion,
            tier.cache_read,
            tier.cache_write,
        ),
        None => (
            base.prompt,
            base.completion,
            base.cache_read,
            base.cache_write,
        ),
    };
    let (prompt_price, completion_price, read_price, write_price) = prices;
    let mut nanos_times_million: i128 = 0;
    for (tokens, price) in [
        (uncached, Some(prompt_price)),
        (cached, read_price),
        (written, write_price),
        (output, Some(completion_price)),
    ] {
        if tokens == 0 {
            continue;
        }
        let Price::PerMillionTokens { usd_nanos } = price? else {
            return None;
        };
        nanos_times_million += i128::from(usd_nanos.nanos()) * i128::from(tokens);
    }
    // Catalog prices are never negative, so this rounds half up.
    let nanos = (nanos_times_million + 500_000) / 1_000_000;
    UsdNanos::from_nanos(i64::try_from(nanos).ok()?).ok()
}

/// A model's prices per million tokens, as agents are told them (`agents_overview`): its prompt,
/// the part of a prompt read from the cache (`None` when the catalog gives none), and its reply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    pub prompt: UsdNanos,
    pub cached: Option<UsdNanos>,
    pub reply: UsdNanos,
}

/// A model's list prices: for prompts below its first tier, and from that tier's threshold on
/// when longer prompts cost more (`worst_case` adds the later tiers and cache writes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListPrices {
    pub base: Rates,
    /// Prompts of more than this many tokens, and what they cost.
    pub longer: Option<(u32, Rates)>,
}

impl ListPrices {
    /// A free provider's.
    pub const FREE: Self = Self {
        base: Rates {
            prompt: UsdNanos::ZERO,
            cached: Some(UsdNanos::ZERO),
            reply: UsdNanos::ZERO,
        },
        longer: None,
    };
}

/// `model`'s list prices. `None` when a prompt or reply price is variable.
pub fn list_prices(model: &PricedModel) -> Option<ListPrices> {
    let fixed = |price: Price| match price {
        Price::PerMillionTokens { usd_nanos } => Some(usd_nanos),
        Price::Variable => None,
    };
    let rates = |prompt, reply, cached: Option<Price>| {
        Some(Rates {
            prompt: fixed(prompt)?,
            cached: cached.and_then(fixed),
            reply: fixed(reply)?,
        })
    };
    let base = &model.summary.prices;
    let longer = match model.tiers.first() {
        Some(tier) => Some((
            tier.above_prompt_tokens,
            rates(tier.prompt, tier.completion, tier.cache_read)?,
        )),
        None => None,
    };
    Some(ListPrices {
        base: rates(base.prompt, base.completion, base.cache_read)?,
        longer,
    })
}

/// The most a call to `model` can cost when its prompt is about `prompt_tokens` and its reply at
/// most `output_tokens`, at the tier that prompt size falls in: the prompt at the higher of the
/// prompt and cache write prices (a call may write all of it to the cache), and the reply at the
/// completion price. Rounded up to the nanodollar. `None` when a price it needs is variable, or
/// the sum is past what a `UsdNanos` holds.
pub fn worst_case(model: &PricedModel, prompt_tokens: u32, output_tokens: u32) -> Option<UsdNanos> {
    Worst::of(model, prompt_tokens, 0)?.with_reply(output_tokens)
}

/// A call's worst case (`worst_case`) for a known prompt, by the length of its reply.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Worst {
    /// The prompt's part, in nanodollars times a million.
    prompt: i128,
    /// Each reply token's, in nanodollars per million tokens.
    reply: i128,
}

impl Worst {
    /// A free provider's: nothing.
    pub const FREE: Self = Self {
        prompt: 0,
        reply: 0,
    };

    /// A call to `model` with a prompt of about `prompt_tokens`, of which the first
    /// `cached_tokens` are in the provider's cache: those at the cache read price, when the tier
    /// has a fixed one, and the rest as `worst_case` says. `None` when a price it needs is
    /// variable.
    pub fn of(model: &PricedModel, prompt_tokens: u32, cached_tokens: u32) -> Option<Self> {
        let base = &model.summary.prices;
        let (prompt_price, completion_price, read_price, write_price) = match model
            .tiers
            .iter()
            .rev()
            .find(|tier| prompt_tokens > tier.above_prompt_tokens)
        {
            Some(tier) => (
                tier.prompt,
                tier.completion,
                tier.cache_read,
                tier.cache_write,
            ),
            None => (
                base.prompt,
                base.completion,
                base.cache_read,
                base.cache_write,
            ),
        };
        let per_million = |price: Price| match price {
            Price::PerMillionTokens { usd_nanos } => Some(i128::from(usd_nanos.nanos())),
            Price::Variable => None,
        };
        let prompt_per_million = match write_price {
            Some(write) => per_million(prompt_price)?.max(per_million(write)?),
            None => per_million(prompt_price)?,
        };
        let (cached, read_per_million) = match read_price.and_then(per_million) {
            Some(read) => (
                cached_tokens.min(prompt_tokens),
                read.min(prompt_per_million),
            ),
            None => (0, 0),
        };
        Some(Self {
            prompt: read_per_million * i128::from(cached)
                + prompt_per_million * i128::from(prompt_tokens - cached),
            reply: per_million(completion_price)?,
        })
    }

    /// The most the call costs with a reply of up to `output_tokens`, rounded up to the
    /// nanodollar. `None` past what a `UsdNanos` holds.
    pub fn with_reply(self, output_tokens: u32) -> Option<UsdNanos> {
        let nanos_times_million = self.prompt + self.reply * i128::from(output_tokens);
        // Catalog prices are never negative, so this rounds up.
        let nanos = (nanos_times_million + 999_999) / 1_000_000;
        UsdNanos::from_nanos(i64::try_from(nanos).ok()?).ok()
    }

    /// The longest reply whose worst case is within `most`: 0 when the prompt alone isn't, and
    /// `u32::MAX` when replies are free.
    pub fn reply_within(self, most: UsdNanos) -> u32 {
        let room = i128::from(most.nanos()) * 1_000_000 - self.prompt;
        match (room, self.reply) {
            (..0, _) => 0,
            (_, 0) => u32::MAX,
            (room, reply) => u32::try_from(room / reply).unwrap_or(u32::MAX),
        }
    }
}

/// OpenRouter's catalog, read when first needed and again once it is an hour old.
pub struct PriceBook {
    openrouter: Arc<OpenRouter>,
    cache: Mutex<Cache>,
}

#[derive(Default)]
struct Cache {
    /// The last catalog that was read.
    catalog: Option<Arc<Vec<PricedModel>>>,
    /// When the catalog was last read, and why it failed if it did.
    last_read: Option<(Instant, Option<ChatError>)>,
}

impl PriceBook {
    pub fn new(openrouter: Arc<OpenRouter>) -> Self {
        Self {
            openrouter,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The catalog: the last good read while it is fresh, or while a failed refresh waits to be
    /// retried. The error is the latest read's, when no read has ever worked.
    pub async fn catalog(&self) -> Result<Arc<Vec<PricedModel>>, ChatError> {
        self.catalog_at(Instant::now()).await
    }

    async fn catalog_at(&self, now: Instant) -> Result<Arc<Vec<PricedModel>>, ChatError> {
        let due = match &self.lock().last_read {
            Some((at, None)) => now.duration_since(*at) >= FRESH_FOR,
            Some((at, Some(_))) => now.duration_since(*at) >= RETRY_AFTER,
            None => true,
        };
        if due {
            // Not under the lock: the read takes up to 20 s. Calls that find the catalog due
            // meanwhile read it too, which costs a request, not a wrong price.
            let read = self.openrouter.priced_models().await;
            let mut cache = self.lock();
            match read {
                Ok(catalog) => {
                    cache.catalog = Some(Arc::new(catalog));
                    cache.last_read = Some((now, None));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "reading OpenRouter's prices failed");
                    cache.last_read = Some((now, Some(chat_error(err))));
                }
            }
        }
        let cache = self.lock();
        match (&cache.catalog, &cache.last_read) {
            (Some(catalog), _) => Ok(Arc::clone(catalog)),
            (None, Some((_, Some(err)))) => Err(err.clone()),
            (None, _) => unreachable!("a read either stores a catalog or an error"),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache
            .lock()
            .expect("the price cache lock is never held across a panic")
    }
}

/// The catalog needs no key, so only these failures can happen; any other is unavailability.
fn chat_error(err: OpenRouterError) -> ChatError {
    match err {
        OpenRouterError::Timeout => ChatError::Timeout(openrouter::TOTAL_TIMEOUT),
        OpenRouterError::Unavailable(message) => ChatError::Unavailable(message),
        OpenRouterError::BadResponse(message) => ChatError::BadResponse(message),
        other => ChatError::Unavailable(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::chat_completions::FinishReason;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::keys::Keys;
    use crate::openrouter::{ModelSummary, PriceTier, TokenPrices};

    fn per_million(usd: f64) -> Price {
        Price::PerMillionTokens {
            usd_nanos: UsdNanos::from_usd(usd).unwrap(),
        }
    }

    fn model(id: &str, tiers: Vec<PriceTier>) -> PricedModel {
        PricedModel {
            summary: ModelSummary {
                id: id.into(),
                name: id.into(),
                context_length: 200_000,
                max_output_tokens: None,
                input_modalities: vec![],
                output_modalities: vec![],
                supports_tools: true,
                prices: TokenPrices {
                    prompt: per_million(1.0),
                    completion: per_million(5.0),
                    cache_read: Some(per_million(0.1)),
                    cache_write: Some(per_million(1.25)),
                    higher_above_prompt_tokens: tiers.first().map(|t| t.above_prompt_tokens),
                },
                efforts: vec![],
                default_effort: None,
            },
            tiers,
        }
    }

    fn call(prompt: u32, cached: Option<u32>, written: Option<u32>, output: u32) -> Completion {
        Completion {
            text: None,
            thinking: None,
            tool_calls: vec![],
            native: None,
            model: "m".into(),
            cost: None,
            prompt_tokens: Some(prompt),
            completion_tokens: Some(output),
            cached_tokens: cached,
            cache_write_tokens: written,
            finish_reason: FinishReason::Stop,
            call_ms: None,
        }
    }

    fn usd(nanos: i64) -> Option<UsdNanos> {
        Some(UsdNanos::from_nanos(nanos).unwrap())
    }

    #[test]
    fn slugs_drop_dates_and_anthropic_versions_get_dots() {
        for (id, slug) in [
            ("claude-haiku-5-5", "claude-haiku-5.5"),
            ("claude-haiku-5-5-20261007", "claude-haiku-5.5"),
            ("claude-sonnet-4-20250514", "claude-sonnet-4"),
            ("claude-3-5-sonnet-20241022", "claude-3.5-sonnet"),
            ("claude-fable-5", "claude-fable-5"),
        ] {
            assert_eq!(anthropic_slug(id), slug, "{id}");
        }
        for (id, slug) in [
            ("gpt-5.4-nano-2026-03-17", "gpt-5.4-nano"),
            ("gpt-5.4-nano", "gpt-5.4-nano"),
            ("o3-2025-04-16", "o3"),
            // Not a date: left alone.
            ("gpt-x-2026-3-17", "gpt-x-2026-3-17"),
        ] {
            assert_eq!(openai_slug(id), slug, "{id}");
        }
    }

    #[test]
    fn a_model_is_priced_as_its_own_entry_else_its_slug_and_never_a_variant() {
        let catalog = [
            model("openai/gpt-4o-2024-05-13", vec![]),
            model("openai/gpt-4o", vec![]),
            model("anthropic/claude-haiku-5.5:batch", vec![]),
            model("anthropic/claude-haiku-5.5", vec![]),
        ];
        let found =
            |author, slug, id| find(&catalog, author, slug, id).map(|m| m.summary.id.as_str());
        // A dated id the catalog lists has its own price.
        assert_eq!(
            found("openai", openai_slug, "gpt-4o-2024-05-13"),
            Some("openai/gpt-4o-2024-05-13")
        );
        assert_eq!(
            found("openai", openai_slug, "gpt-4o-2024-11-20"),
            Some("openai/gpt-4o")
        );
        assert_eq!(
            found("anthropic", anthropic_slug, "claude-haiku-5-5-20261007"),
            Some("anthropic/claude-haiku-5.5")
        );
        assert_eq!(found("openai", openai_slug, "gpt-9"), None);
        assert_eq!(
            found("anthropic", anthropic_slug, "claude-haiku-5.5:batch"),
            None
        );
    }

    #[test]
    fn a_call_costs_each_kind_of_token_at_its_price() {
        let m = model("a/m", vec![]);
        // 1000 uncached at $1/M, 3000 cache reads at $0.10/M, 200 cache writes at $1.25/M and
        // 500 completion tokens at $5/M: 1_000_000 + 300_000 + 250_000 + 2_500_000 nanodollars.
        assert_eq!(
            estimate(&m, &call(4_200, Some(3_000), Some(200), 500)),
            usd(4_050_000)
        );
        // Cache counts that aren't reported count as none.
        assert_eq!(estimate(&m, &call(1_000, None, None, 0)), usd(1_000_000));
        // One token at a prompt price of n nanodollars per million costs n / 1e6: half a
        // nanodollar rounds up, less rounds down.
        let one_token_at = |nanos_per_million| {
            let mut cheap = model("a/m", vec![]);
            cheap.summary.prices.prompt = Price::PerMillionTokens {
                usd_nanos: UsdNanos::from_nanos(nanos_per_million).unwrap(),
            };
            estimate(&cheap, &call(1, None, None, 0))
        };
        assert_eq!(one_token_at(500_000), usd(1));
        assert_eq!(one_token_at(499_999), usd(0));
    }

    /// What agents are told: the cached price beside the prompt's, and a tier's prices from its
    /// threshold on.
    #[test]
    fn list_prices_give_the_cached_price_and_the_first_tier() {
        let tier = PriceTier {
            above_prompt_tokens: 100_000,
            prompt: per_million(2.0),
            completion: per_million(10.0),
            cache_read: Some(per_million(0.2)),
            cache_write: None,
        };
        let n = |nanos| UsdNanos::from_nanos(nanos).unwrap();
        let rates = |prompt, cached, reply| Rates {
            prompt: n(prompt),
            cached: Some(n(cached)),
            reply: n(reply),
        };
        assert_eq!(
            list_prices(&model("a/m", vec![])),
            Some(ListPrices {
                base: rates(1_000_000_000, 100_000_000, 5_000_000_000),
                longer: None,
            })
        );
        assert_eq!(
            list_prices(&model("a/m", vec![tier])),
            Some(ListPrices {
                base: rates(1_000_000_000, 100_000_000, 5_000_000_000),
                longer: Some((100_000, rates(2_000_000_000, 200_000_000, 10_000_000_000))),
            })
        );
    }

    #[test]
    fn a_long_prompt_is_priced_at_its_tier() {
        let tier = |above, prompt| PriceTier {
            above_prompt_tokens: above,
            prompt: per_million(prompt),
            completion: per_million(10.0),
            cache_read: None,
            cache_write: None,
        };
        let m = model("a/m", vec![tier(100_000, 2.0), tier(200_000, 4.0)]);
        assert_eq!(
            estimate(&m, &call(100_000, None, None, 0)),
            usd(100_000_000)
        );
        assert_eq!(
            estimate(&m, &call(100_001, None, None, 0)),
            usd(200_002_000)
        );
        assert_eq!(
            estimate(&m, &call(200_001, None, None, 1)),
            usd(800_014_000)
        );
        // The tier sets no cache read price, and this call read from the cache.
        assert_eq!(estimate(&m, &call(150_000, Some(10), None, 0)), None);
    }

    #[test]
    fn unknown_counts_missing_prices_and_impossible_counts_are_unpriced() {
        let m = model("a/m", vec![]);
        let mut no_counts = call(10, None, None, 1);
        no_counts.prompt_tokens = None;
        assert_eq!(estimate(&m, &no_counts), None);
        // More cached tokens than prompt tokens.
        assert_eq!(estimate(&m, &call(10, Some(11), None, 1)), None);
        let mut variable = model("a/m", vec![]);
        variable.summary.prices.completion = Price::Variable;
        assert_eq!(estimate(&variable, &call(10, None, None, 1)), None);
        // A price that isn't needed doesn't matter.
        assert_eq!(estimate(&variable, &call(10, None, None, 0)), usd(10_000));
        let mut no_cache_prices = model("a/m", vec![]);
        no_cache_prices.summary.prices.cache_write = None;
        assert_eq!(
            estimate(&no_cache_prices, &call(10, None, Some(5), 0)),
            None
        );
    }

    #[test]
    fn a_worst_case_prices_the_prompt_at_the_dearer_of_prompt_and_cache_write_and_rounds_up() {
        let m = model("a/m", vec![]);
        // 1000 prompt tokens at the cache write's $1.25/M, dearer than the prompt's $1/M, and 200
        // reply tokens at $5/M: 1_250_000 + 1_000_000 nanodollars.
        assert_eq!(worst_case(&m, 1_000, 200), usd(2_250_000));
        let mut no_write = m.clone();
        no_write.summary.prices.cache_write = None;
        assert_eq!(worst_case(&no_write, 1_000, 200), usd(2_000_000));
        let mut cheap_write = m.clone();
        cheap_write.summary.prices.cache_write = Some(per_million(0.5));
        assert_eq!(worst_case(&cheap_write, 1_000, 200), usd(2_000_000));
        // A millionth of a nanodollar is a nanodollar.
        let mut tiny = no_write.clone();
        tiny.summary.prices.prompt = Price::PerMillionTokens {
            usd_nanos: UsdNanos::from_nanos(1).unwrap(),
        };
        assert_eq!(worst_case(&tiny, 1, 0), usd(1));
    }

    #[test]
    fn a_worst_case_is_priced_at_the_tier_its_prompt_falls_in_and_a_variable_price_has_none() {
        let tier = PriceTier {
            above_prompt_tokens: 100_000,
            prompt: per_million(2.0),
            completion: per_million(10.0),
            cache_read: None,
            cache_write: None,
        };
        let m = model("a/m", vec![tier]);
        // At the base prices: 100_000 at $1.25/M and 1 at $5/M.
        assert_eq!(worst_case(&m, 100_000, 1), usd(125_005_000));
        // At the tier's: 100_001 at $2/M (it has no cache write price) and 1 at $10/M.
        assert_eq!(worst_case(&m, 100_001, 1), usd(200_012_000));
        let mut variable = model("a/m", vec![]);
        variable.summary.prices.completion = Price::Variable;
        assert_eq!(worst_case(&variable, 10, 1), None);
        let mut variable_write = model("a/m", vec![]);
        variable_write.summary.prices.cache_write = Some(Price::Variable);
        assert_eq!(worst_case(&variable_write, 10, 1), None);
    }

    #[test]
    fn a_cached_part_is_held_at_the_cache_read_price_at_the_whole_prompts_tier() {
        let tier = PriceTier {
            above_prompt_tokens: 100_000,
            prompt: per_million(2.0),
            completion: per_million(10.0),
            cache_read: Some(per_million(0.2)),
            cache_write: Some(per_million(2.5)),
        };
        let m = model("a/m", vec![tier]);
        let worst = |prompt, cached| Worst::of(&m, prompt, cached).unwrap().with_reply(1);
        // 900 cached at $0.10/M, 100 at the $1.25/M write price, 1 reply token at $5/M.
        assert_eq!(worst(1_000, 900), usd(90_000 + 125_000 + 5_000));
        // Never more cached than the prompt.
        assert_eq!(worst(1_000, 5_000), usd(100_000 + 5_000));
        // Past the tier, at its prices: 100_000 at $0.20/M and 1 at $2.50/M.
        assert_eq!(worst(100_001, 100_000), usd(20_000_000 + 2_500 + 10_000));
        // With no cache read price, nothing is held as cached.
        let mut no_read = model("a/m", vec![]);
        no_read.summary.prices.cache_read = None;
        assert_eq!(
            Worst::of(&no_read, 1_000, 900),
            Worst::of(&no_read, 1_000, 0)
        );
    }

    #[test]
    fn the_longest_reply_within_a_sum_is_the_one_whose_worst_case_fits_it() {
        // 1000 prompt tokens at $1.25/M are $0.00125; each reply token is $5/M.
        let worst = Worst::of(&model("a/m", vec![]), 1_000, 0).unwrap();
        assert_eq!(worst.reply_within(usd(2_250_000).unwrap()), 200);
        // Short of a whole token's price, the reply is a token shorter.
        assert_eq!(worst.reply_within(usd(2_249_999).unwrap()), 199);
        for tokens in [0, 1, 199, 4_096, 128_000] {
            let fits = worst.with_reply(tokens).unwrap();
            assert_eq!(worst.reply_within(fits), tokens);
        }
        assert_eq!(worst.reply_within(usd(1_249_999).unwrap()), 0);
        assert_eq!(Worst::FREE.reply_within(UsdNanos::ZERO), u32::MAX);
    }

    fn catalog_reply() -> Reply {
        let entry: Value = json!({
            "id": "anthropic/claude-haiku-5.5",
            "name": "Claude Haiku 5.5",
            "context_length": 200000,
            "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
            "pricing": {
                "prompt": "0.000001", "completion": "0.000005",
                "overrides": [{ "min_prompt_tokens": 100000, "prompt": "0.000002" }],
            },
            "supported_parameters": ["tools"],
        });
        Reply::json(200, json!({ "data": [entry] }))
    }

    async fn book(script: Vec<Reply>) -> (FakeEndpoint, PriceBook) {
        let fake = FakeEndpoint::start(script).await;
        let openrouter = OpenRouter::new(fake.base.clone(), Keys::detached(&[])).unwrap();
        (fake, PriceBook::new(Arc::new(openrouter)))
    }

    #[tokio::test]
    async fn the_catalog_is_read_once_an_hour() {
        let (fake, book) = book(vec![catalog_reply(), catalog_reply()]).await;
        let start = Instant::now();
        let catalog = book.catalog_at(start).await.unwrap();
        assert_eq!(catalog[0].summary.id, "anthropic/claude-haiku-5.5");
        assert_eq!(catalog[0].tiers[0].above_prompt_tokens, 100_000);
        book.catalog_at(start + FRESH_FOR - Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(fake.seen().len(), 1);
        book.catalog_at(start + FRESH_FOR).await.unwrap();
        assert_eq!(fake.seen().len(), 2);
        assert_eq!(fake.seen()[0].path, "/models");
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_last_catalog_and_is_retried_a_minute_later() {
        let down = || Reply::json(503, json!({ "error": { "message": "down" } }));
        let (fake, book) = book(vec![down(), catalog_reply(), down()]).await;
        let start = Instant::now();
        // Nothing read yet: the failure is the answer, and it isn't retried at once.
        let err = book.catalog_at(start).await.unwrap_err();
        assert!(matches!(err, ChatError::Unavailable(_)), "{err:?}");
        assert!(book.catalog_at(start + RETRY_AFTER / 2).await.is_err());
        assert_eq!(fake.seen().len(), 1);

        let later = start + RETRY_AFTER;
        assert!(book.catalog_at(later).await.is_ok());
        // A failed refresh an hour on still answers with the last good catalog.
        assert!(book.catalog_at(later + FRESH_FOR).await.is_ok());
        assert_eq!(fake.seen().len(), 3);
    }
}
