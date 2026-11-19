# Slice: OpenRouter supply (read-only)

Status: **approved 2026-11-12, built and merged** (97a925e, into the Director chat's branch). Branch `openrouter-supply` (from `scaffold` at bda63fd).

## Amendments since approval

These changes come from building this slice in parallel with `plans/director-chat.md`.

- **`AppState` has no `FromRef`.** `router(state, web_dir)` hands each feature's routes only
  their own part: `projects::routes().with_state(state.db)`, and the supply routes get the
  `Arc<OpenRouter>`. It's simpler and needs no extractor plumbing.
- **The shared pieces are separate files**, identical in both branches:
  - `secret.rs` holds `Secret` and `Secret::from_env`.
  - `money.rs` holds `UsdNanos`. Its field is private, with `from_nanos`, `nanos()` and
    `from_usd`. Every value stays within ±$9M by construction, not just by convention.
- **`openrouter.rs` is the only module that talks to OpenRouter's account and catalog API.**
  Inference goes through `chat_completions.rs`, a generic OpenAI-compatible client that the chat
  slice owns.
- **Dependencies landed first** in `f692570`.

## Goal

Director can see the OpenRouter supply it has and what it costs:

- the account balance;
- this key's spend and limits;
- BYOK spend and which provider keys are attached;
- 30-day usage by model;
- model prices;
- each model's providers, with price, uptime, latency and throughput.

This slice is read-only: no inference, no spending, no key changes.

## What OpenRouter offers (checked 2026-11-12 against the API reference and live calls)

Two keys are already set as User environment variables on this machine:

- `OPENROUTER_API_KEY` is for inference.
- `OPENROUTER_MANAGEMENT_KEY` is an admin key. It can't run inference. It can create and delete API keys, and it isn't scoped to one workspace.

| Endpoint                                | Key it needs           | What it gives                                                                                                                                                                                     |
| --------------------------------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /key`                              | inference              | This key's spend for today, the week, the month and all time, plus the same four figures for BYOK. The key's limit, what remains and when it resets. Every budget layer, and the one that blocks first. Free-model requests used of the daily allowance. |
| `GET /credits`                          | management             | Total credits purchased and used, which together give the balance.                                                                                                                                |
| `GET /activity`                         | management             | The last 30 completed UTC days, one row per day, model and provider: spend, BYOK spend, requests and tokens. Your account has 92 rows.                                                            |
| `GET /byok?limit=100`                   | management             | Provider keys you have attached: provider, name, masked label, disabled flag. Your account has 39.                                                                                               |
| `GET /models`                           | none                   | 475 models (856 KB). Prices are per-token decimal strings.                                                                                                                                       |
| `GET /models/{author}/{slug}/endpoints` | none, but see the note | One row per provider: price, quantization, context, max output, status, uptime (5 min, 30 min, 1 day), latency to first token (ms, percentiles) and throughput (tokens/s, percentiles).          |

The endpoints call returns latency and throughput only when a key is sent. The daemon sends the inference key when one is set.

Quirks the parser has to handle:

- **Long price strings.** Some have up to 22 decimal places, e.g. `0.0000000833333333333333`.
- **Variable prices.** Router models such as `openrouter/auto` show `"-1"`, meaning the price varies.
- **Tiered prices.** `overrides` raise the price above a prompt-size threshold, e.g. 272,000 tokens.
- **Model IDs.** Each is exactly one `author/slug` pair made of `[A-Za-z0-9._:~-]`, up to 56 characters long. Aliases start with `~`, e.g. `~anthropic/claude-sonnet-latest`.
- **Account figures are JSON doubles.**

## Assumptions

- The keys come from the daemon's environment, as they do on this machine today. Entering keys in the UI waits for authentication and a secrets store.
- Every page load reads OpenRouter live. Nothing is persisted, so there's no database migration.
- One OpenRouter account per daemon.

## Decisions

**1. Where the data lives.**

- **A. Live pass-through.** The daemon calls OpenRouter on every UI request. Data is always fresh, there's no state and nothing to invalidate. The cost is about 1 s for the catalog on each Models page view, and four upstream calls per Supply page view.
- **B. Snapshot tables refreshed on a schedule.** The future broker could price tickets offline, and we'd get price history. The cost is a schema, a background job and staleness rules, all for a consumer that doesn't exist yet.

*Pick A.* When the broker lands, it gets a catalog table refreshed hourly by this same client.

**2. Money.**

- **A. `UsdNanos(i64)`, integer nanodollars everywhere.** Prices become nanodollars per million tokens.
  - Sums are exact, and the type fits the SQLite INTEGER column the spend ledger will need.
  - It stays exact as a JavaScript number up to 2^53 nanodollars, about **$9.0M**. That is the stated ceiling, and amounts beyond it are rejected.
  - Conversion happens once, at the edge. OpenRouter's doubles round to the nearest nanodollar. Price strings round to the nearest nanodollar per million tokens, which drops only digits past `$0.000000001/M`.
- **B. `rust_decimal`.** Exact decimals, serialized as strings. It adds a dependency, plus a decimal type on the TypeScript side, for data this slice only displays.
- **C. Pass OpenRouter's doubles through as `f64`.** This breaks the "no binary floating point for money" rule at the first subtraction (the balance) or scaling (per token to per million).

*Pick A.*

**3. HTTP client.**

- **A. `reqwest` 0.13.5.** It uses rustls with aws-lc-rs and checks certificates against the OS trust store via rustls-platform-verifier.
  - It's the standard async client for tokio, which we already run.
  - Tauri already resolves this exact version in `Cargo.lock`, though only for targets we don't build.
  - Evidence: a scratch crate with these features built and fetched `GET /models/count` on this PC (38 s cold build). It needs cmake, which is installed, and not NASM.
  - Features: `default-features = false`, then `rustls` and `http2`. We read bodies ourselves with a size cap and parse them with `serde_json`. That's already compiled in via axum; it moves from dev-dependency to dependency.
- **B. `hyper-util`'s client plus `hyper-rustls`.** Part of it is already in the tree through axum, but we'd own timeouts, redirects and body handling ourselves.
- **C. `ureq` 3.** It's synchronous, so every call would go through `spawn_blocking`.

*Pick A.*

**4. Malformed upstream data.**

- A catalog entry we can't parse is left out and listed in `skipped`, with its ID and the reason. The UI shows the count and the log has the details.
- Anything else we can't parse fails only that call: 502 to the UI, which shows the error in that section alone.
- *Rejected:* failing the whole catalog over one bad entry, or dropping entries silently.

**5. Keys.**

- **Setting them.**
  - Both keys are read from environment variables at startup.
  - A variable that is set but empty stops startup with an error.
  - When a key is unset, its sections answer 503, and the error names the variable to set.
  - The public catalog works with no key at all.
- **Handling them.**
  - Keys are held in a `Secret` type whose `Debug` output prints `[redacted]`.
  - They are sent only as a bearer header to the fixed `https://openrouter.ai/api/v1`, and only the key that call needs.
  - They are never logged or returned. OpenRouter's masked label, such as `sk-or-v1-au7...890`, is shown so you can tell keys apart.

## Interfaces

### Routes

Each route backs its own section of the page, so one failure doesn't blank the others.

| Route                                                | Needs                       | Returns                |
| ---------------------------------------------------- | --------------------------- | ---------------------- |
| `GET /api/openrouter/key`                            | `OPENROUTER_API_KEY`        | `KeyStatus`            |
| `GET /api/openrouter/balance`                        | `OPENROUTER_MANAGEMENT_KEY` | `Balance`              |
| `GET /api/openrouter/activity`                       | `OPENROUTER_MANAGEMENT_KEY` | `ActivitySummary`      |
| `GET /api/openrouter/byok`                           | `OPENROUTER_MANAGEMENT_KEY` | `ByokKeys`             |
| `GET /api/openrouter/models`                         | nothing                     | `ModelCatalog`         |
| `GET /api/openrouter/models/{author}/{slug}/endpoints` | nothing (sends the inference key if set) | `ModelEndpoint[]` |

Errors use today's JSON body, `{ "error": "..." }`:

| Status | When                                                                                                                                                                                        |
| ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 503    | The key isn't configured. The message names the variable to set.                                                                                                                            |
| 502    | OpenRouter rejected the key (the message names which variable), returned an error, or sent something we couldn't parse. OpenRouter's own message is passed through, truncated to 300 characters, for diagnosis only. |
| 504    | OpenRouter timed out.                                                                                                                                                                       |
| 400    | The model ID is invalid.                                                                                                                                                                    |
| 404    | OpenRouter doesn't know the model.                                                                                                                                                          |

### Daemon (`crates/directord/src`)

```rust
// money.rs
/// US dollars as integer nanodollars (1e-9 USD). Exact; stays exact as a JS number up to ~$9.0M.
pub struct UsdNanos(pub i64);
impl UsdNanos {
    /// The nearest nanodollar to an amount OpenRouter sends as a JSON double.
    /// Errors on NaN, infinity, or |usd| > 9,000,000.
    pub fn from_usd(usd: f64) -> Result<Self, MoneyError>;
    pub fn checked_add(self, other: Self) -> Option<Self>;
    pub fn checked_sub(self, other: Self) -> Option<Self>;
}

// openrouter.rs: the only module that talks to OpenRouter
pub struct OpenRouter { /* reqwest client, base URL, Option<Secret> per key */ }
impl OpenRouter {
    /// Reads OPENROUTER_API_KEY and OPENROUTER_MANAGEMENT_KEY; errors if either is set but empty.
    pub fn from_env() -> Result<Self, String>;
    pub async fn key_status(&self) -> Result<KeyStatus, OpenRouterError>;
    pub async fn balance(&self) -> Result<Balance, OpenRouterError>;
    pub async fn activity(&self) -> Result<ActivitySummary, OpenRouterError>;
    pub async fn byok_keys(&self) -> Result<ByokKeys, OpenRouterError>;
    pub async fn models(&self) -> Result<ModelCatalog, OpenRouterError>;
    pub async fn endpoints(&self, model: &ModelId) -> Result<Vec<ModelEndpoint>, OpenRouterError>;
}
pub enum OpenRouterError {
    NotConfigured { env_var: &'static str },
    Rejected { env_var: &'static str, message: String }, // OpenRouter answered 401 or 403
    NotFound,
    Timeout,
    Unavailable(String), // network failure, 429 or 5xx
    BadResponse(String), // body too large or didn't parse
}
/// `author/slug`, each segment 1 to 128 chars of [A-Za-z0-9._:~-], neither "." nor "..".
pub struct ModelId { /* validated */ }
```

- Each call has a 5 s connect timeout and a 20 s total timeout.
- No retries; the UI already has a Retry button.
- Response bodies are capped at 16 MiB. The catalog is 0.86 MB today.
- The upstream URL is built with URL path segments, so a model ID can't change the path.
- Each call logs one `debug` line with the path, status and milliseconds, and a `warn` line when it fails.

API types, generated to `bindings/` through ts-rs:

```rust
pub struct KeyStatus {
    pub label: String,                  // OpenRouter's masked key, e.g. "sk-or-v1-au7...890"
    pub is_free_tier: bool,
    pub spend: PeriodSpend,             // OpenRouter credits
    pub byok_spend: PeriodSpend,        // charged by the provider on your own key
    pub limit: Option<KeyLimit>,        // None = no limit on this key
    pub budgets: Vec<Budget>,           // every layer, in the order OpenRouter enforces them
    pub effective_budget: Option<Budget>,
    pub free_model_requests_today: FreeModelRequests,
}
pub struct PeriodSpend { pub today: UsdNanos, pub this_week: UsdNanos, pub this_month: UsdNanos, pub all_time: UsdNanos }
pub struct KeyLimit { pub limit: UsdNanos, pub remaining: UsdNanos, pub reset: Option<String>, pub includes_byok: bool }
pub struct Budget { pub scope: String, pub limit: UsdNanos, pub spent: UsdNanos, pub remaining: UsdNanos,
                    pub reset: Option<String>, pub resets_at: Option<String>, pub includes_byok: bool }
pub struct FreeModelRequests { pub used: u32, pub limit: u32 }
pub struct Balance { pub purchased: UsdNanos, pub used: UsdNanos, pub remaining: UsdNanos }
pub struct ActivitySummary { pub first_day: Option<String>, pub last_day: Option<String>, pub by_model: Vec<ModelUsage> } // by spend, highest first
pub struct ModelUsage { pub model: String, pub spend: UsdNanos, pub byok_spend: UsdNanos, pub requests: u64,
                        pub byok_requests: u64, pub prompt_tokens: u64, pub completion_tokens: u64, pub reasoning_tokens: u64 }
pub struct ByokKeys { pub total: u32, pub keys: Vec<ByokKey> }   // first 100
pub struct ByokKey { pub provider: String, pub name: String, pub label: String, pub disabled: bool, pub created_at: String }
pub struct ModelCatalog { pub models: Vec<ModelSummary>, pub skipped: Vec<SkippedModel> }
pub struct SkippedModel { pub id: String, pub reason: String }
pub struct ModelSummary { pub id: String, pub name: String, pub context_length: u32,
                          pub input_modalities: Vec<String>, pub output_modalities: Vec<String>, pub prices: TokenPrices }
pub struct TokenPrices { pub prompt: Price, pub completion: Price, pub cache_read: Option<Price>,
                         pub cache_write: Option<Price>, pub higher_above_prompt_tokens: Option<u32> }
#[serde(tag = "kind")]
pub enum Price { PerMillionTokens { usd_nanos: UsdNanos }, Variable }
pub struct ModelEndpoint { pub provider: String, pub tag: String, pub quantization: Option<String>,
                           pub context_length: u32, pub max_completion_tokens: Option<u32>, pub prices: TokenPrices,
                           pub status: i32, pub uptime_30m: Option<f64>, pub uptime_1d: Option<f64>,
                           pub latency_ms_p50: Option<f64>, pub throughput_tps_p50: Option<f64> }
```

Some of OpenRouter's value sets grow over time: budget scope, reset interval, quantization and endpoint status. This slice only displays them, so they stay strings or integers rather than closed enums. A new value OpenRouter adds can't break parsing.

In `http.rs`, `router(db, web_dir)` becomes `router(state: AppState, web_dir)`, with `AppState { db: Db, openrouter: Arc<OpenRouter> }`. A manual `FromRef` impl lets `projects.rs` keep `State<Db>` unchanged.

### UI (`apps/web/app`)

- The nav gains **Supply**.
- **`/supply`** has four sections, and each shows its own error, e.g. "Set OPENROUTER_MANAGEMENT_KEY and restart directord":
  - Balance.
  - This key: spend and BYOK spend for today, the week, the month and all time; the limit; budgets; free-model requests.
  - The last 30 days by model.
  - Your provider keys (BYOK).
- **`/supply/models`** is a model table with a filter box. It shows input, output and cache-read prices per million tokens, and labels models "free", "varies" or "higher above 272K tokens" where they apply.
- **`/supply/models/:author/:slug`** shows that model's providers.
- **`money.ts`** has the dollar formatting helpers.

## Tests

Rust, all fast and offline:

- **Money:** 0, 0.1, 25.5, a negative amount, the ceiling and one past it, NaN and infinity.
- **Price strings:**
  - `"0.000003"` becomes $3/M.
  - `"0"` is free.
  - `"-1"` is variable.
  - The 22-digit string and `"1e-7"` parse.
  - `""`, `"abc"` and `"-2"` are rejected.
- **Model IDs:** valid IDs including a `~` alias and a `:free` variant; rejects `..`, an extra `/`, an empty segment and characters outside the set.
- **Client against a fake OpenRouter.** This is axum on `127.0.0.1:0`. It serves trimmed real public data for the catalog and endpoints, and real shapes with made-up numbers and IDs for account calls, so no account data goes into git. The tests check:
  - every call maps its fields correctly;
  - each call sends only the key it needs, which the fake checks;
  - a management call with no management key returns `NotConfigured` without sending a request;
  - 401 becomes `Rejected`, 404 becomes `NotFound`, and 500 becomes `Unavailable`;
  - an oversized body becomes `BadResponse`;
  - one malformed model is listed in `skipped` while the rest come back.
- **Activity aggregation** (a pure function): no rows, one row, and many rows; the same model across days and providers is summed; output is sorted by spend.
- **Routes:**
  - An unconfigured key gives 503 with JSON naming the variable.
  - An upstream 401 gives 502 naming the variable.
  - A bad model ID gives 400.
- **Mutation pass:** deliberately break key pieces and check that tests fail, as for the scaffold.

## End-to-end check

Every step below is read-only. No request spends money.

1. `pnpm check` exits 0.
2. Start the daemon with your real keys and use the browser pane:
   - `/supply` figures equal a direct call to `/key` and `/credits`, compared by script.
   - `/supply/models` lists about 475 models, and the filter works.
   - A model page shows providers with uptime and latency.
3. Start the daemon without `OPENROUTER_MANAGEMENT_KEY`. The balance, activity and BYOK sections ask for it, and the key section still works.
4. Start it with a bogus `OPENROUTER_API_KEY`. The key section shows the rejection, and the catalog still works.
5. The desktop app (`pnpm desktop`) shows `/supply`. The CSP doesn't change, since the app only calls the daemon.

## Steps (every commit green)

1. **Structural:** `AppState` and `FromRef`, plus the new router signature. No behavior change; tests unchanged.
2. **Daemon:**
   - `money.rs` and `openrouter.rs`;
   - the six routes and the environment config;
   - a startup log line saying which keys are set, never their values;
   - the tests;
   - the README environment table and `Cargo.lock`.
3. **UI:** the Supply, Models and model pages, the nav entry, and the regenerated bindings.
4. **Docs:** update the "Today" section of `docs/ARCHITECTURE.md`, and record progress in this plan.

## Risks and rollback

- **The daemon holds a management key**, which can create and delete API keys. This slice sends it only on GET requests. Use an expiring management key. To back out, unset the variable; everything else keeps working.
- **OpenRouter changes a field.** That section shows an error, or the model appears as skipped. Nothing else breaks.
- **Account data is readable by anything that can reach the loopback API.** That's the same trust boundary as today.
- **The aws-lc-rs build on Linux** needs a C toolchain and cmake. Not verified yet; it is verified on Windows.
- **No schema change.** To undo the slice, revert its commits.

## Observable changes

- Two optional environment variables: `OPENROUTER_API_KEY` and `OPENROUTER_MANAGEMENT_KEY`.
- Six new routes and a Supply nav item.
- New dependencies: `reqwest` 0.13.5, and `serde_json` moves from dev-dependency to dependency. `Cargo.lock` changes.
- One startup log line naming which keys are set.
- The daemon makes outbound HTTPS calls to openrouter.ai when a Supply page is opened.

## Not in this slice (candidates for the next ones)

- **Per-project API keys with OpenRouter-enforced limits**, via `POST /keys` with a `limit` and `limit_reset`. These are hard budget caps enforced upstream, which makes this the natural first budget feature.
- **Inference and a per-call spend ledger**, recording `usage.cost` and `is_byok` for each call. This goes with Director chat.
- **Catalog snapshots** for the broker, and price history.
- **`/providers` metadata** (headquarters, datacenters, policies), for routing by privacy class.
- **Prices that aren't per token** (per request, per image, per web search), and modelling OpenRouter's BYOK fee.
- **Paging BYOK keys past 100.** You have 39.

## Progress

- 2026-11-12: approved. Base commits `b54f6df` (AppState) and `f692570` (dependencies). The
  daemon and UI work is delegated to an agent in its own worktree.
- 2026-11-13: steps 2 and 3 done in that worktree (daemon, then UI). Step 4's
  `docs/ARCHITECTURE.md` update is left for after the merge. Deviations from the text above,
  all found by checking against the live API:
  - `ByokKey.name` is `Option<String>`: OpenRouter has keys with no name.
  - Activity `date` arrives as `2026-10-13 00:00:00`; the daemon normalises it to `YYYY-MM-DD`.
  - Some models carry time-of-day price `overrides` (`utc_start`, `utc_end`) instead of
    prompt-size tiers. They are ignored: the base price shows, and `higher_above_prompt_tokens`
    comes only from `min_prompt_tokens` tiers. Off-peak pricing is not shown anywhere yet.
  - Latency is already in milliseconds in OpenRouter's response, matching the field name.
  - The UI loads each Supply section through its own promise, so the page renders at once and
    each section fills in (or shows its error with Retry) independently.
- 2026-11-13: merged into `director-chat`, whose `get_budget` tool reads balance and key status
  through this client. Re-checked on the merged build in the browser pane: `/supply` with real
  keys, the models filter, and a model's providers page. `docs/ARCHITECTURE.md` updated.
