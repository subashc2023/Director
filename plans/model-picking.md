# Model picking: the cheapest model good enough for the job

Status: **approved 2026-11-19 UTC with every pick**, and the first option of each open question;
**steps 1 to 5 built and checked end to end; the paid check passed after a wording fix; merged
with chat 12's fixes, pushed and deployed**
(Progress at the end).
It is the "choosing models by graded results" item that `plans/the-company.md` and
`plans/robust-tools.md` left for later, built on LMArena's public leaderboards as your Pi does it
(`~/.pi/agent/extensions/python-session/quality.py`).

## Goal

In your words: when a manager hires, it searches by the kind of job and sees what the models, and
your tiers, score on it and cost. Concretely:

1. A new tool, `models_pick`, takes a task, one of 32 names (25 of the text board's 29
   categories, plus agent, webdev, vision, OCR, diagrams, documents and search), and returns at
   most 5 models you can use that sit on the cost/quality frontier, with prices. Each costs more
   than the one before and scores clearly better. Your own model and tiers are listed alongside,
   with their scores.
2. A row's model is copied as written into `agents_delegate`'s `model`, or `llm_map`'s.
3. The Director's prompt and the manager type tell hirers to use it before they hire or map for a
   job one of those tasks fits.

Nothing about what a hire may do changes: budgets, asks, tools and the sentinel stay as they are.

## What exists already (read from the code)

- **A hire can already be on any model the team's keys reach.** `Chat::resolve_choice`
  (`chat/hiring.rs:405`) checks the provider, the id's shape and, through `Inference::ready`, the
  key. It does not check pins or visibility. So a pick that ranges over every model doesn't widen
  what a hirer may do; it only shows more.
- **`agents_overview`** lists the hirer's own model, the tiers and the pinned models, with prices
  and context windows (`chat/hiring.rs:822`). It also lists the 30-day track record by type and
  model (`agents::track_record`). Nothing says how good a model is at anything.
- **`Inference::models(team, provider)`** (`inference.rs:411`) lists a provider's models with
  prices:
  - OpenRouter's comes from its public catalog, cached for an hour (`pricing::PriceBook`);
  - Anthropic's and OpenAI's are read live with the team's key, and each model's catalog entry is
    in `ProviderModel::priced_as`;
  - every model has its `group` and `family`, which the visibility rules use.
- **Visibility rules** (`visibility.rs`) are stored by the server but applied only in the browser
  (`apps/web/app/model-visibility.ts`, `isShown`, about 20 lines).
- **Tool lists** come from the server (`/tools`), so a new toolset shows in Settings by itself.
  Toolsets are hidden by a list, so a new one is on for every chat. A chat gets a new tool at its
  next system entry; until then its frozen list stands.
- **HTTP clients** turn redirects off because they carry keys (`openrouter.rs:381`,
  `chat_completions.rs:443`). They read bodies with a size cap, and decompress nothing.

## The data (checked today)

- **Source:** `huggingface.co/datasets/lmarena-ai/leaderboard-dataset`, public, not gated,
  license **CC BY 4.0**, so the source must be credited. It was last updated 2026-11-19 04:04 UTC.
  Each board has a `latest` file at `<board>/latest-00000-of-00001.parquet`. Hugging Face answers
  with a 302 to its CDN (`us.aws.cdn.hf.co`).
- **The boards this plan reads,** today's `latest` split:

  | Board file | Rows | Size | Categories |
  |---|---|---|---|
  | `text_style_control` | 11,202 | 630 KB | 29 |
  | `vision_style_control` | 1,161 | 65 KB | 11 |
  | `webdev` | 688 | 33 KB | 5 |
  | `agent` | 68 | 11 KB | 1 |
  | `document_style_control` | 46 | 8 KB | 1 |
  | `search_style_control` | 42 | 7 KB | 1 |

  That's about 750 KB a day.
- **Columns:**
  - Rating boards: `model_name`, `rating`, `rating_lower`, `rating_upper`, `vote_count`, `rank`,
    `category`, `leaderboard_publish_date`.
  - The agent board has `score` from -1 to 1 with `score_ci_lower`, `observation_count`, and the
    median `cost_per_task_p50` and `output_tokens_per_task_p50`.
  - A numeric column's type changes between boards: `vote_count` is a float on text and an
    integer on vision. So the reader takes any numeric type.
- **Format:** parquet written by `parquet-cpp-arrow` 19.0.1, Snappy-compressed, with dictionary
  and plain encodings. The text board has 12 row groups.
- **Names** are display names: "Gemini 4 Carbon (High)", "GPT-6.1 Terra (Max)",
  "DeepSeek-V4.1-Flash-20261017 (Max)". One model often has a row for each thinking level.
- **How well a simple key matches them** to OpenRouter's catalog: lowercase letters and digits,
  with a trailing "(…)" and a date dropped, compared with the catalog id's slug and its name
  after "Author: ".
  - Agent board: 64 of 68 match.
  - Top 150 on text: 110 match. The misses are mostly retired or preview models that aren't in
    today's catalog (Gemini 3 Pro, Grok 4.1, GPT-5 Chat).
  - Top 60 on webdev: 57 match.
  - Newest 120 catalog models from major authors: 74 have an arena row. The misses are mostly
    `-pro` editions and image or audio models the arena doesn't rate.
  - Script: scratchpad `match_probe.py`, on today's files and catalog.

## What Pi does, and what this takes from it

Pi's `models.pick(category, n_items, in_tok, out_tok)`:

- downloads 10 boards once a day;
- matches arena names to model ids, with fixes in `llm.json`;
- scores each model by its lower confidence bound, falling back to the board's overall when a
  category has under 300 votes;
- drops models your own spot checks failed;
- returns the best local model, the best free one, then a paid frontier where each step costs more
  and beats the last by more than 2 Elo (0.002 on the agent board): at most 5 rows, keeping the
  cheapest and the best.

This plan takes the scores, the vote fallback, the frontier and its thresholds, and the name
matching. It leaves out, as follow-ups:

- the job-size arguments;
- free-tier rate limits;
- a speed estimate;
- estimating a missing score by regression from another board;
- your spot-check grades.

## Assumptions

- The box can reach `huggingface.co` and its CDN: it already reaches OpenRouter, Anthropic and
  OpenAI. *Checked on this PC today and in step 1's end-to-end run; on the box, at deploy.*
- The dataset keeps its layout (a board per folder, a `latest` file, the columns above). If it
  changes, the read fails loudly. The last good copy stays in use, and hiring works as it does
  today.
- Arena scores come from people voting between two replies, or on agent runs in the arena's own
  harness. They are a prior, not a measurement of jobs in Director. Using the lower bound, and
  showing the track record beside them, keeps that honest.

## Options and picks

### 1. Where the scores come from

- **(a) Pick: LMArena's dataset, with the style-controlled board where there is one** (text,
  vision, document, search). LMArena's own leaderboard defaults to style control: it removes the
  pull toward longer, more formatted replies, which says nothing about whether the work is right.
  The rest come from agent and webdev.
- (b) The same boards without style control, as Pi reads them.
- (c) A paid benchmark API such as Artificial Analysis: one more key and set of terms, and fewer
  categories.

### 2. Reading parquet

- **(a) Pick: the `parquet` crate, 60.1.0, with default features off and only `snap`** (the
  Dependency section has the evidence).
  - A probe on this PC read the cached boards from memory through its row API, with no Arrow
    layer. It found the same 11,177 text rows pandas does.
  - A cold release build of it and its dependencies took 15 s.
- (b) Hugging Face's JSON rows API (`datasets-server.huggingface.co/rows`). It needs no new crate,
  but it returns 100 rows per request: 113 requests a day for the text board alone, under rate
  limits it doesn't document.
- (c) Our own reader. Parquet is a real format (Thrift metadata, run-length and bit-packed pages,
  dictionaries), so a library it is.

### 3. Which models a pick chooses from

- **(a) Pick: every model the team can call now, minus what you hid in the model picker.** That is:
  - each provider whose key the team has: OpenRouter's catalog, Anthropic's and OpenAI's lists,
    and the owner's Ollama;
  - the models your machines offer now;
  - Claude Code and Codex on your machines. These spend no budget, but take workers only, and
    can't be used by `llm_map`; their rows say so.

  The visibility rules move to the server for this (`visibility::is_shown`, a port of the
  browser's `isShown`), so "hidden" means the same in both places.
- (b) Only the hirer's model, the tiers and the pins: 5 to 15 models. The frontier would be thin,
  and a pick would never find a cheaper model you didn't pin.
- (c) Every model, ignoring visibility. This shows models you chose to hide.

### 4. The cost a frontier is drawn on

- **(a) Pick: a blended price per million tokens, 3 prompt to 1 reply**, the convention Artificial
  Analysis uses. A free route (your machines, a harness, the owner's Ollama) costs $0.
  - It takes no arguments, and it ranks the same way at every job size.
  - Rows show both prices, as `agents_overview` does.
  - Agent rows also show the arena's median cost and output tokens per task, which show how much
    a model thinks.
- (b) Pi's job size (`n_items`, `in_tok`, `out_tok`). It's better for an `llm_map` of a known size,
  but adds three arguments to fill in for every hire.
- (c) The agent board's cost per task. It's measured at the arena's prices and harness, and exists
  only for the 68 agent models.

### 5. A model with a row per thinking level

- **(a) Pick: its lowest-scoring row.** A hire on another model than its hirer's runs at the
  provider's default thinking level. Director knows that level only for OpenRouter models, and
  `agents_delegate` can't set one. The lowest row never overstates; the row says which arena
  name it used.
- (b) Pi's order: the row with no level, then High, Medium, Thinking, and so on. Closer on average,
  but it can overstate.
- (c) Match the hire's level. That needs a `thinking` argument on `agents_delegate`: a follow-up if
  (a) proves too harsh.

### 6. Where the tool lives

- **(a) Pick: a new toolset, Models, with one tool, `models_pick`,** offered to every chat. Workers
  use `llm_map` too, and the Agents toolset is hirers only. Names follow toolsets, as `llm_map`
  and `web_fetch` do.
- (b) An `agents_pick` in Agents: workers couldn't pick a model for a map.
- (c) A `task` argument on `agents_overview`: it turns a no-argument summary into two tools in
  one.

### 7. The tasks

- **(a) Pick: a fixed list of 32, named as the arena names them**, so the mapping is trivial and
  can't drift:
  - `agent`: tool-using runs over many steps, so most hires;
  - `webdev`, `document`, `search`;
  - `vision`, `vision/ocr`, `vision/diagram`;
  - from text:
    - `overall`, `coding`, `math`, `creative_writing`, `instruction_following`, `hard_prompts`,
      `expert`, `multi_turn`, `longer_query`;
    - the 8 `industry_*` categories;
    - `chinese`, `french`, `german`, `japanese`, `korean`, `polish`, `russian`, `spanish`.

  Left out are 4 text categories that aren't tasks: `english`, `non_english`,
  `hard_prompts_english` and `exclude_ties`.
  - The list is the tool's enum, frozen with the system entry like every tool's.
  - A task whose category disappears from the arena answers with an error naming the task, while
    the others keep working.
- (b) The enum from today's data. Each change on the arena's side would change every chat's system
  entry and miss the prompt cache.
- (c) Free keyword search. "contract" wouldn't find `industry_legal_and_government`.

### 8. What the prompts say

- **(a) Pick: pick the model by task, and hand off a part when it pays.**
  - The Director's prompt (`context::FOREMAN_PROMPT`) and the manager type
    (`agent_types/manager.md`) get one sentence: "Before you hire or map for a job one of
    models_pick's tasks fits, look at its models there, and take the cheapest one near the best
    unless the track record says otherwise; hand a part of a job to a worker when models_pick
    shows a much cheaper model good enough for it."
  - The manual's hiring section (`docs/manual/roles-and-hiring.md`) explains the result, and
    `docs/manual/tools.md` lists the toolset.
- (b) Your version: "delegate work in these named tasks". Each hand-off costs a brief, a fresh
  context and a report, which is often more than the cheaper model saves on a small part.

### 9. Fixing a wrong name match

- **(a) Pick: a short table in the code** (`arena::CORRECTIONS`: a catalog id and its arena key,
  or "not rated").
  - A match is a fact about two public lists, the same for every account, so the code is its
    owner.
  - Every row shows the arena name it matched, so a wrong one is visible. An agent that sees one
    files a papercut, and the self-fix loop can make the one-line fix.
- (b) A field in Settings for each account: UI for a fact that isn't per account.
- (c) A wiki page the server reads: a parser for a page anyone on the team can edit, steering
  every hire.

### 10. Keeping the boards

- **(a) Pick: in memory, read on the first pick and again once a day old, like `PriceBook`.**
  - A failed read keeps the last good copy and is tried again after 60 s.
  - Nothing goes on disk: after a restart the first pick reads about 750 KB again.
  - Invalidation rule: a day after the last good read, or 60 s after a failed one.
- (b) A copy in the data directory, which survives a restart while Hugging Face is down. That
  means a crash-safe file for a cache rebuilt in a second.

## Interfaces

```rust
// crates/directord/src/arena.rs (new)
//! LMArena's public leaderboards (huggingface.co/datasets/lmarena-ai/leaderboard-dataset,
//! CC BY 4.0), read-only: the only module that reads them. Each board is one GET of its `latest`
//! parquet file, with a timeout, a body cap and no key; redirects are followed (Hugging Face
//! serves from its CDN), at most 3 and never from https to http. Files are parsed into the types
//! below once, here, off the async threads; a file that doesn't parse is an error, never a panic.

pub const DATASET_URL: &str =
    "https://huggingface.co/datasets/lmarena-ai/leaderboard-dataset/resolve/main";

/// A board this module reads.
pub enum Board { Text, Vision, Document, Search, Webdev, Agent }

/// A task `models_pick` takes: the tool's enum value, its board and the board's category.
pub struct Task { pub name: &'static str, pub board: Board, pub category: &'static str }
/// The 32 tasks, in the tool's order.
pub const TASKS: &[Task];

/// One model's row in one category.
pub struct Score {
    /// The arena's display name, e.g. "GPT-6.1 Terra (Max)".
    pub name: String,
    /// The lower bound of its confidence interval: Elo on rating boards, -1 to 1 on `Agent`.
    pub low: f64,
    /// Votes, or the agent board's observations.
    pub votes: u64,
    /// The agent board's median cost of a task in dollars, at the arena's prices, and its median
    /// output tokens per task; `None` on other boards.
    pub per_task: Option<(f64, u64)>,
}

/// What a task's scores are: its category's rows, and the board's overall for models whose
/// category row has fewer than 300 votes (Pi's threshold).
pub struct TaskScores<'a> { pub published: &'a str, /* ... */ }

pub struct Leaderboards { /* parsed boards */ }
impl Leaderboards {
    pub fn scores(&self, task: &Task) -> Result<TaskScores<'_>, String>;
}

pub enum ArenaError { Timeout, Unavailable(String), BadFile { board: Board, why: String } }

pub struct Arena { /* client, base URL, cache */ }
impl Arena {
    /// `base` is `DATASET_URL`, or a fake server's in tests.
    pub fn new(base: Url) -> Self;
    /// The boards: the last good read while it is under a day old, or while a failed read waits
    /// 60 s to be retried. `Err` only when no read has ever worked.
    pub async fn leaderboards(&self) -> Result<Arc<Leaderboards>, ArenaError>;
}

/// The key a name is compared by: lowercase letters and digits, with a trailing "(…)", a
/// trailing date and the words preview, latest, exp, beta and instruct dropped.
pub fn key(name: &str) -> String;
/// Catalog ids the key gets wrong: the arena key each is, or `None` for "not rated".
const CORRECTIONS: &[(&str, Option<&str>)];

/// A model's score for a task, as a pick uses it.
pub struct Rated {
    /// The arena row it is: its lowest-scoring variant (option 5).
    pub arena: String,
    pub low: f64,
    /// The category had no row with 300 votes for it, so this is the board's overall.
    pub from_overall: bool,
    pub per_task: Option<(f64, u64)>,
}
/// The score on `scores` of a catalog entry (OpenRouter's id and name), or of a model with no
/// catalog entry by its own id; `None`: not on this board.
pub fn rated(scores: &TaskScores<'_>, catalog_id: &str, catalog_name: &str) -> Option<Rated>;
```

```rust
// crates/directord/src/visibility.rs (added)
/// Whether the account's rules show this model: the most specific matching rule decides
/// (model, family, group, provider); none: shown. The browser's `isShown`, which must agree.
pub fn is_shown(rules: &[VisibilityRule], provider: &str, group: Option<&str>, family: &str, model: &str) -> bool;
```

```rust
// crates/directord/src/picking.rs (new; pure, no I/O)
/// A model a pick may name, with what it costs.
pub struct Candidate {
    pub choice: ModelChoice,          // as agents_delegate takes it
    pub cost: Cost,
    pub window: Option<u32>,
    /// The hirer's own model, or one of the tiers.
    pub marks: Vec<Mark>,
    /// Said on its row: "workers on TOWER only; not llm_map" for a harness.
    pub note: Option<String>,
    /// Its score for the task (`arena::rated`); `None`: unrated.
    pub score: Option<arena::Rated>,
}
pub enum Cost {
    /// Your machines, a harness, the owner's Ollama.
    Free,
    Priced { prompt: UsdNanos, reply: UsdNanos },
    Unpriced,
}
pub enum Mark { Yours, Tier(Tier) }

/// The frontier: the best free candidate, then priced ones by blended price (3:1), each kept
/// only when its score beats the last kept by more than 2 (0.002 on the agent board); at most 5
/// in all, the cheapest and the best always among them. Then each marked candidate not already
/// listed, with its score or none. Ties go to the lower id. Other unrated and unpriced candidates
/// are counted, not ranked.
pub fn frontier(candidates: Vec<Candidate>, agent_board: bool) -> Picked;
pub struct Picked { pub options: Vec<Row>, pub yours: Vec<Row>, pub unrated: usize }
```

```rust
// crates/directord/src/chat/picking.rs (new child of chat, as hiring and fanout are)
impl Chat {
    /// Runs `models_pick` for agent `session`: gathers the candidates (option 3), scores them
    /// (`arena::rated`), draws the frontier, and returns it as JSON.
    pub(super) async fn pick_models(&self, session: i64, settings: &sessions::Settings, task: &'static arena::Task) -> rusqlite::Result<Outcome>;
}
```

The tool, in the new toolset `models` (label "Models", not hirers only, needs no folder):

```json
{
  "name": "models_pick",
  "description": "See which models you may use are best value for a kind of job, scored on LMArena's public leaderboards: the cheapest good one first, then each costlier one only if clearly better, with prices, and your own model and the user's tiers alongside. Copy a row's model into agents_delegate or llm_map. agent is for a hire that works with tools over many steps.",
  "parameters": { "task": { "enum": ["agent", "coding", "...the 32"] } }
}
```

Its result (money in dollars, as `agents_overview`; the numbers here are made up):

```json
{
  "task": "coding", "board": "text, style controlled", "published": "2026-11-18",
  "source": "LMArena leaderboard, CC BY 4.0",
  "score": "lower bound of the arena's Elo for this category; 20 points is about a 53% win rate",
  "options": [
    { "model": {"provider": "machine", "model": "qwen3.6:27b", "on": "TOWER"}, "arena": "Qwen3.6-27B",
      "score": 1388, "gap": -43, "free": true, "window_tokens": 131072 },
    { "model": {"provider": "openrouter", "model": "deepseek/deepseek-v4.1-flash"},
      "arena": "DeepSeek-V4.1-Flash-20261017 (Max)", "score": 1431, "gap": 0,
      "usd_per_million_prompt_tokens": "0.14", "usd_per_million_reply_tokens": "0.56", "window_tokens": 163840 }
  ],
  "yours": [ { "as": "fast tier", "model": {"...": "..."}, "score": 1402, "gap": -29 } ],
  "unrated": 212,
  "notes": ["overall: no coding row with 300 votes; the board's overall used"]
}
```

## Tests and the end-to-end check

Unit tests, in the files they test (every wait has a limit):

- **`arena` parsing:** files written in the test with the crate's own writer.
  - Both numeric shapes (float and integer counts) read the same.
  - A category row under 300 votes falls back to overall.
  - A missing column, a non-parquet body, or a file past the row cap is a `BadFile` naming the
    board.
  - A panic inside the reader is caught (`spawn_blocking`'s join error) and becomes `BadFile`.
- **`arena` fetching,** on the fake endpoint (`chat_completions::fake`):
  - fresh for a day, retried after 60 s, the last good copy kept through a failure (an injected
    `now`, as `PriceBook::catalog_at`);
  - a relative 302 is followed, a fourth redirect isn't;
  - the redirect rule, as a function of the hop count and the two schemes, refuses https to
    http (the fake server is plain http, so it can't show that);
  - the body cap holds;
  - no `Authorization` header or cookie is ever sent.
- **`arena::key` and `rated`:** pairs from today's data, such as "Claude Fable 5.2 (Max)" and
  "(xHigh)" both matching `anthropic/claude-fable-5.2`, and "DeepSeek-V4-Pro (High, 20260813)"
  matching `deepseek/deepseek-v4-pro`. Also: the lowest variant is the one used, a correction
  wins, an unmatched id has no score, and a name with only punctuation has no key.
- **`visibility::is_shown`:** the cases in `apps/web/scripts/check-model-visibility.mjs`, one by
  one, so the two can't drift.
- **`picking::frontier`:**
  - empty, one, all free, all unpriced, equal scores, equal prices;
  - over 5 on the line, the cheapest and the best kept;
  - a marked model listed under `yours` only when not already an option;
  - a seeded check over random candidate sets that each kept step costs more and scores more
    than the last by more than the threshold. (No property-test crate is in the build, and none is
    added.)
- **The tool:** its spec parses with every task, and an unknown task is an invalid-arguments
  error. A chat test with a fake catalog and fake boards also checks:
  - a hidden family never appears;
  - a provider without the team's key contributes nothing;
  - a harness row carries its note;
  - an unreachable dataset is an error result that says hiring works as before.
- **The check that fails on revert:** for each step, its own tests. For the tool,
  `models_pick_returns_the_frontier_and_your_tiers` fails without `chat/picking.rs`.

End to end (scratchpad `e2e-pick.mjs`): a QA daemon on 7787 with its own data folder, reading the
real dataset from Hugging Face. It uses the OpenRouter key from the environment as the paid checks
do: `models_pick` makes no model call, so this spends nothing. A fake model drives a Director chat
through `models_pick` for `coding`, `agent`, `industry_legal_and_government` and `polish`, and
checks:

- every option's model is one the team can call;
- scores rise with price;
- the date and the credit are there;
- a family hidden in the picker never appears;
- the tiers show under `yours`;
- Settings lists the Models toolset (screenshot).

The paid check, on your OK, capped at $0.15: a Director chat on a cheap real model is asked to hire
a worker to write and test a small Python function in a scratch folder. It passes if the chat
calls `models_pick`, hires one of its rows, and the worker reports done.

## Steps

Each step is one commit with `pnpm check` green. `directord` is a binary crate, and `pnpm check`
runs clippy with warnings as errors, so code with no caller yet fails its dead-code lint, and
nothing in the repo silences that. So each step is a working slice, not a layer.

1. **`models_pick` for the agent board, over OpenRouter's catalog.**
   - The dependency.
   - `arena`: reading and keeping the agent board, with `key`, `CORRECTIONS` and `rated`.
   - `picking::frontier`.
   - The Models toolset, with the tool taking `agent` only.

   It's the smallest piece that works end to end, and the biggest step: about 500 lines with
   tests.
2. **Every board and all 32 tasks:** text, vision, webdev, document and search, style-controlled
   where there is a choice, with the fallback to overall.
3. **Every model the team can call:** Anthropic's and OpenAI's lists through `priced_as`, your
   machines' models, the harnesses with their note, and your own model and tiers under `yours`.
4. **Visibility on the server** (`is_shown`), with the browser's cases, and picks leaving hidden
   models out.
5. **The prompts and the manual** (option 8), and the Director and manager prompt tests that pin
   their text.
6. **The free end-to-end check, then the paid check on your OK;** Progress recorded here.

Steps 2 to 5 are about 200 lines each. Push and deploy are separate, each on your OK.

## Dependency

- **What:** `parquet = { version = "=60.1.0", default-features = false, features = ["snap"] }`.
- **Why the existing ones won't do:** nothing in the build reads parquet, and the JSON route costs
  113 requests a day (option 2).
- **Evidence it's the real package:**
  - crates.io `parquet`, repository `github.com/apache/arrow-rs` (the Apache Arrow project),
    Apache-2.0;
  - 96 million downloads, 25.7 million recently;
  - 60.1.0 was published 2026-10-28;
  - the November releases (57.3.3, 58.4.2, 59.3.3) fix writing bloom filters for encrypted
    columns, a feature this doesn't build;
  - RustSec has no advisory for `parquet` or `snap`.
- **What it brings,** besides crates already in the build: `parquet`, `ahash`, `libm`,
  `seq-macro`, `snap`, `twox-hash` and `num-bigint` 0.5 (0.4 is in the build). Its MSRV is 1.88;
  releases build with 1.98.1.

## Risks, rollback and what you'll see

- **Arena scores aren't Director's work.** The lower bound, the track record beside them, and the
  hirer's own judgment keep them a prior. A hirer that picks badly spends within its budget, as
  today.
- **Hugging Face down or changed:** the tool says the boards can't be read and that hiring works
  as before; the last good copy is used meanwhile.
- **A wrong match** shows its arena name on the row. The fix is a line in `CORRECTIONS`.
- **Prompt size:** the tool adds about 500 tokens to each new system entry, cached like the rest.
- **Latency:** a pick reads Anthropic's and OpenAI's model lists live with the team's keys, as the
  model picker does, each under its client's timeout. OpenRouter's catalog and the boards come
  from their caches.
- **Untrusted files:** parsed off the async threads, with a body cap (8 MiB a file) and a row cap
  (200,000 a board), and columns checked by name. A panic is an error, not a crash.
- **Rollback:** revert the commits, or deploy the previous release. A chat that froze the tool
  gets an unknown-tool error if it calls it. There's no schema change and no migration.
- **What you'll see:**
  - a Models toolset in each chat's tools;
  - `models_pick` calls in chats;
  - one sentence more in the Director's and managers' prompts;
  - one download of about 750 KB a day from the box to Hugging Face;
  - a larger binary: under 1.2 MB more, which is the whole size of the probe that reads the
    boards.
- **Awaiting your approval:** this plan; then the paid check; push; deploy.

## Open questions (my pick first)

1. **Which models a pick chooses from:** every model the team can call, minus the hidden ones · only
   your model, tiers and pins · every model, ignoring visibility.
2. **What the prompts say:** pick by task, and hand off a part when it pays · delegate work in the
   named tasks.
3. **Style control:** on, as LMArena's leaderboard shows · off, as Pi reads it.
4. **Thinking levels:** the lowest-scoring row · Pi's preference order.

## Follow-ups (not in this plan)

- Your own grades: `llm_map` spot checks, or a reviewer's verdicts, recorded per task and model,
  dropping models that keep failing, as Pi's `grades.jsonl` does.
- A `thinking` argument on `agents_delegate`, so a pick can match the arena row's level.
- Job size for `llm_map` picks.
- Suggesting tiers in Settings from the agent board.
- Scores in the model picker.

## Progress

- 2026-11-19 UTC: approved ("Approved"), with every pick and the first option of each open
  question.
- **Steps 1 to 5, built 2026-11-19** on `direct-providers`, one commit each, each with `pnpm check`
  passing (format, clippy, every test, the web checks and build; 882 + 142 + 17 + 1 tests at the
  end):

  | Step | Commit | What |
  |---|---|---|
  | 1 | 8fada0c | `models_pick` on the agent board over OpenRouter's catalog; the `parquet` dependency |
  | 2a | aa26161 | A model's release must agree with its arena row's; "+" is "plus"; keys tried in turn |
  | | fc0aee0 | Tests: `make_foreman` and `hire` set an 800-token reply limit (below) |
  | 2b | c760dfb | Every board and the 32 tasks; the fallback to overall under 300 votes |
  | 3 | e607824 | Every model the team can call; the best free one first; your model and tiers; Claude Code and Codex apart |
  | 4 | d06eaa9 | `visibility::is_shown`; picks leave hidden models out |
  | 5 | 6de0886 | The Director's prompt, the manager type and the manual |
  | 6 | 4d3dd29 | Hiring texts say a `models_pick` row may be hired (found by the paid check) |

- **Deviations, and why:**
  - **Step 1 was about 1,800 lines, not 500:** about 900 are tests, 100 the lockfile, and 30
    the tool lists that other tests pin.
  - **Each board is cached on its own,** not all six as one `Leaderboards`: a pick reads only
    its task's board, and a board that breaks doesn't stop the others.
  - **No `CORRECTIONS` table.** On today's boards the only wrong pairs were releases
    (mistral-large-2512 as Mistral Large (2402), deepseek-v4.1-flash-1017 as the 0910 row) and
    "+" (Command R+ as Command R). Step 2a fixes the rule instead: a release in an id or name
    must agree with the row's, "+" reads as "plus", and the keys are tried in turn, as Pi does.
    A wrong match still shows on its row.
  - **Left out of every pick:** OpenRouter's `:variant` routes (`:free` has daily limits a hire
    runs into), and models whose catalog entry says they can't take tools.
  - **Claude Code and Codex are listed apart** (`workers_only`), not on the frontier: a free Opus
    on TOWER would set the bar every priced model must beat, hiding the cheap ones an `llm_map`
    needs, and only a worker on that machine can use one.
  - **Visibility:** the chat's own model and the user's tiers show even when hidden, since the
    user chose them. Claude Code and Codex models aren't filtered, since the picker hides none.
  - **Test calibration (fc0aee0):** the budget tests rest on one call fitting $0.01 and two not.
    A first call with every tool sends about 5,000 prompt tokens, so with a 1,000-token reply
    limit it was within $0.0002 of $0.01, and each tool's text broke them one by one.
    `make_foreman` and `hire` now set 800 tokens, about $0.009 a call. No expected result
    changed; step 1's one-off raise of a worker's budget was undone.
  - **The parquet reader panics on some corrupt files:** 51 one-byte changes to a test file's
    footer, and 2 of 3,000 random corruptions of the real agent board. Parsing off the async
    threads with the panic caught matters, and a test pins one such byte.
  - **Lockfile:** `const-random`, `const-random-macro` and `tiny-keccak` come in through `ahash`'s
    wasm32 features only; nothing here builds them.
- **Checks that ran:**
  - Revert checks, each watched failing for the right reason and then restored: the panic
    guard; the `:variant` and no-tools filters; the threshold; the four-digit release; the
    release rule; "+"; the fallback (two tests); the free floor; Claude Code's display name; the
    visibility filter; marked models kept.
  - Today's real boards against today's catalog (a scratch test, deleted): every one of the 32
    tasks reads its board. 60 of OpenRouter's models are rated on agent, 119 on webdev, 88 on
    vision and 166 on text, as the Python mirror of the rules found. Languages fall back to
    overall most (polish 55 models, japanese 52).
  - **End to end (scratchpad `e2e-pick.mjs`, ALL PASS):** a QA daemon on 7787 with a fresh data
    folder read the real boards from Hugging Face; a fake Ollama drove a chat with the Director
    through `models_pick` for coding, agent, industry_legal_and_government and polish, with
    Anthropic's OpenRouter models hidden and two tiers set. Each pick named its task, date and
    credit; every option was a model the team can call; each dearer option scored higher; no
    hidden model showed but the strong tier; your model and both tiers showed; every request
    offered the tool; no board read failed. The Tools panel lists Models between Agents and
    Wake, on, with "Find the best value models" (screenshot). Nothing was spent.
- **Paid check (scratchpad `paid-pick.mjs`), on your OK, 2026-11-19:** a QA daemon on 7787 with
  only the OpenRouter key; the Director's allowance set to $0.15 first, so the product's own cap
  held the tree; a chat on the default model (OpenRouter's Claude Haiku 5.5) asked, without
  naming a tool, to hire a worker for `is_palindrome` and its unittest tests in a scratch folder.
  Two runs, $0.0124 in all:
  - **Run 1 failed ($0.0050):** the chat called `models_pick` for coding, then hired its own
    model, "the only model I was allowed to use". `agents_overview` called its list (own model,
    tiers, pins) "the models you may use", and `agents_delegate`'s and `llm_map`'s `model` said to
    take one from it, while a hire takes any model the team's keys reach. 4d3dd29 rewords those,
    the Director's prompt, the pick's note when a board can't be read, and the manual; `pnpm
    check` passed.
  - **Run 2 passed ($0.0074, 19 calls in 39 s):** the chat called `models_pick` for coding, hired
    the third option, GLM-5.3-Flash at $0.15/$0.50 ("within about 28 points of the best ... and
    the task is small"), the worker wrote both files, fixed a wrong test case of its own and
    reported 10 tests passing; they pass when run again outside it. Costs were all priced and sum
    to the tree's spend.
- **Merged and pushed, on your OK, 2026-11-19:** origin had chat 12's fixes (39c9a2f, deployed),
  a cherry-pick of fc0aee0 and its record. 5165cad merges them: `agents_overview`'s description
  and the hiring manual keep both sides' rewording (the folders each machine shares, and that
  `models_pick` lists more models); `pnpm check` passed on the merged tree. A second merge brings
  in the record, a plan file only.
- **Deployed, on your OK, 2026-11-19:** 08:32:47 UTC as director-0.1.0-471229687a by `upgrade.sh`
  (snapshot pre-upgrade-20261119T083247Z.db; rollback: `upgrade.sh` with
  director-0.1.0-7593775392, no migrations between). Step 1 was already live in that build.
  - **Before:** the box fetched the `agent` and `text_style_control` boards from Hugging Face
    (200, 11 KB and 630 KB, under 0.4 s each), which the paid check hadn't shown.
  - **After:** the new daemon listened 0.18 s after the old one stopped, on the socket; fedora and
    TOWER relinked within 1.6 s; no errors, warnings or 5xx in the log; the page, its 10 assets,
    `/chats`, `/agents`, `/settings` and health answer 200. No `models_pick` call was made there.
