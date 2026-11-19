//! LMArena's public leaderboards (huggingface.co/datasets/lmarena-ai/leaderboard-dataset, CC BY
//! 4.0), read-only, for `models_pick` (`plans/model-picking.md`): the only module that reads them.
//!
//! Each board is one GET of its `latest` parquet file, with a timeout, a body cap and no key or
//! cookie. Redirects are followed, since Hugging Face serves files from its CDN: at most
//! `MAX_REDIRECTS`, and never from https to http (`follows`). A file is parsed once, here, off the
//! async threads, into the types below; one that doesn't parse, or panics the parser, is an
//! error. Each board is kept in memory and read again once it is a day old (`Arena::scores`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::{Field, Row};
use parquet::schema::types::Type;
use regex::Regex;
use reqwest::{Client, Url, redirect};

/// The dataset's files: `{DATASET_URL}/{board}/latest-00000-of-00001.parquet`.
pub const DATASET_URL: &str =
    "https://huggingface.co/datasets/lmarena-ai/leaderboard-dataset/resolve/main";
/// The credit the dataset's license asks for, in every result built on it.
pub const CREDIT: &str =
    "LMArena leaderboard (huggingface.co/datasets/lmarena-ai/leaderboard-dataset), CC BY 4.0";

/// How long one read of a board is used. LMArena publishes about once a week.
const FRESH_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// How long after a failed read the next one is tried; the last good read is used meanwhile.
const RETRY_AFTER: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A whole read, from connecting to the body's last byte, redirects included.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Most redirects a read follows: Hugging Face sends a file to its CDN in one.
const MAX_REDIRECTS: usize = 3;
/// Most bytes of a file read. The largest board is 630 KB today.
const MAX_FILE_BYTES: usize = 8 << 20;
/// Most rows a board may have. The largest has 11,202 today.
const MAX_ROWS: usize = 200_000;
/// Longest model name or category a board may hold. The longest name is 53 characters today.
const MAX_TEXT_CHARS: usize = 200;

/// A model's row in a category with fewer votes than this isn't used: its row in the board's
/// overall stands in (Pi's threshold).
pub const MIN_VOTES: f64 = 300.0;
/// The category every board has, with every model it rates.
const OVERALL: &str = "overall";

/// A board this module reads: style controlled where LMArena publishes both, as its own
/// leaderboard shows them (`plans/model-picking.md`, option 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Board {
    Text,
    Vision,
    Document,
    Search,
    Webdev,
    /// Runs with tools over many steps, in the arena's own harness.
    Agent,
}

impl Board {
    /// Its folder in the dataset.
    fn folder(self) -> &'static str {
        match self {
            Board::Text => "text_style_control",
            Board::Vision => "vision_style_control",
            Board::Document => "document_style_control",
            Board::Search => "search_style_control",
            Board::Webdev => "webdev",
            Board::Agent => "agent",
        }
    }

    /// What a result calls it.
    pub fn label(self) -> &'static str {
        match self {
            Board::Text => "text, style controlled",
            Board::Vision => "vision, style controlled",
            Board::Document => "document, style controlled",
            Board::Search => "search, style controlled",
            Board::Webdev => "webdev",
            Board::Agent => "agent",
        }
    }

    /// What its scores are, for the model reading a result.
    pub fn scale(self) -> &'static str {
        match self {
            Board::Agent => {
                "the lower bound of the model's agent score on LMArena's runs; higher is better"
            }
            _ => {
                "the lower bound of the model's arena Elo for this task, from people voting \
                 between two replies; 20 points is about a 53% win rate"
            }
        }
    }

    /// How much higher a score must be to count as better (Pi's): smaller differences are noise.
    pub fn threshold(self) -> f64 {
        match self {
            Board::Agent => 0.002,
            _ => 2.0,
        }
    }

    /// The column holding the lower bound of a score.
    fn low_column(self) -> &'static str {
        match self {
            Board::Agent => "score_ci_lower",
            _ => "rating_lower",
        }
    }

    /// The column counting what a score rests on.
    fn count_column(self) -> &'static str {
        match self {
            Board::Agent => "observation_count",
            _ => "vote_count",
        }
    }
}

/// A task `models_pick` takes: the tool's enum value, its board and the board's category.
#[derive(Debug, PartialEq)]
pub struct Task {
    pub name: &'static str,
    pub board: Board,
    pub category: &'static str,
}

const fn on(board: Board, name: &'static str, category: &'static str) -> Task {
    Task {
        name,
        board,
        category,
    }
}

/// The tasks, in the tool's order: the boards' own, then the text board's categories. Of its 29,
/// english, non_english, hard_prompts_english and exclude_ties are left out: they aren't kinds of
/// job.
pub const TASKS: &[Task] = &[
    on(Board::Agent, "agent", OVERALL),
    on(Board::Webdev, "webdev", OVERALL),
    on(Board::Document, "document", OVERALL),
    on(Board::Search, "search", OVERALL),
    on(Board::Vision, "vision", OVERALL),
    on(Board::Vision, "vision/ocr", "ocr"),
    on(Board::Vision, "vision/diagram", "diagram"),
    on(Board::Text, "overall", OVERALL),
    on(Board::Text, "coding", "coding"),
    on(Board::Text, "math", "math"),
    on(Board::Text, "creative_writing", "creative_writing"),
    on(
        Board::Text,
        "instruction_following",
        "instruction_following",
    ),
    on(Board::Text, "hard_prompts", "hard_prompts"),
    on(Board::Text, "expert", "expert"),
    on(Board::Text, "multi_turn", "multi_turn"),
    on(Board::Text, "longer_query", "longer_query"),
    on_text("industry_business_and_management_and_financial_operations"),
    on_text("industry_entertainment_and_sports_and_media"),
    on_text("industry_legal_and_government"),
    on_text("industry_life_and_physical_and_social_science"),
    on_text("industry_mathematical"),
    on_text("industry_medicine_and_healthcare"),
    on_text("industry_software_and_it_services"),
    on_text("industry_writing_and_literature_and_language"),
    on_text("chinese"),
    on_text("french"),
    on_text("german"),
    on_text("japanese"),
    on_text("korean"),
    on_text("polish"),
    on_text("russian"),
    on_text("spanish"),
];

/// A text board category, as the task of the same name.
const fn on_text(category: &'static str) -> Task {
    on(Board::Text, category, category)
}

/// The task called `name`.
pub fn task(name: &str) -> Option<&'static Task> {
    TASKS.iter().find(|task| task.name == name)
}

/// One model's row in a task's category.
#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    /// The arena's display name, e.g. "GPT-6.1 Terra (Max)".
    pub name: String,
    /// The lower bound of its confidence interval (`Board::scale`).
    pub low: f64,
    /// What it rests on: people's votes, or on the agent board, observed runs.
    pub votes: f64,
    /// Its row in the board's overall, standing in for its row in the task's category, which has
    /// fewer than `MIN_VOTES` or is missing.
    pub from_overall: bool,
    /// The agent board's median cost of a task in dollars, at the arena's prices, when it says.
    pub usd_per_task: Option<f64>,
    /// The agent board's median output tokens per task, when it says.
    pub output_tokens_per_task: Option<f64>,
}

/// A board as read: each row's category and score.
struct Read {
    /// The newest `leaderboard_publish_date` of its rows.
    published: String,
    rows: Vec<(String, Score)>,
}

/// A task's scores, found by name (`TaskScores::rated`).
pub struct TaskScores {
    /// When the board was published, as LMArena writes it (`2026-11-18`).
    pub published: String,
    scores: Vec<Score>,
    /// Each score's index in `scores` by its name's keys (`key`, and without a maker's name).
    by_key: HashMap<String, Vec<usize>>,
}

impl TaskScores {
    /// `task`'s rows of `read`: each model's in its category, or where that has fewer than
    /// `MIN_VOTES` or none, its row in the board's overall.
    fn new(task: &Task, read: &Read) -> Self {
        let rows = |category: &'static str| {
            let rows = read.rows.iter();
            rows.filter(move |(of, _)| of == category)
                .map(|(_, score)| score)
        };
        let mut scores: Vec<Score> = rows(task.category)
            .filter(|score| task.category == OVERALL || score.votes >= MIN_VOTES)
            .cloned()
            .collect();
        if task.category != OVERALL {
            let rated: HashSet<&str> = scores.iter().map(|score| score.name.as_str()).collect();
            let stand_ins: Vec<Score> = rows(OVERALL)
                .filter(|overall| !rated.contains(overall.name.as_str()))
                .map(|overall| Score {
                    from_overall: true,
                    ..overall.clone()
                })
                .collect();
            scores.extend(stand_ins);
        }
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, score) in scores.iter().enumerate() {
            let full = key(&score.name);
            let without_maker = MAKERS
                .iter()
                .find_map(|maker| full.strip_prefix(maker))
                .map(str::to_owned);
            for key in [Some(full.clone()), without_maker].into_iter().flatten() {
                if !key.is_empty() {
                    by_key.entry(key).or_default().push(i);
                }
            }
        }
        Self {
            published: read.published.clone(),
            scores,
            by_key,
        }
    }

    /// The score of a model OpenRouter's catalog lists as `catalog_id` and `catalog_name` (`Author:
    /// Name`), or of another provider's model by its own id and name. Its keys are tried in turn
    /// (Pi's `match`, and then its name): its id's slug (after the author, before any `:variant`),
    /// that without its release, and the same of its name without notes. The first key with rows
    /// whose release agrees with the model's (`agreeing`) gives its score: the lowest of them,
    /// since a hire runs at the provider's default thinking level, which Director doesn't know
    /// (`plans/model-picking.md`, option 5), and rows run another way than Director runs it
    /// (`OTHER_SETUPS`) only when there are no others. `None`: not rated for this task.
    pub fn rated(&self, catalog_id: &str, catalog_name: &str) -> Option<&Score> {
        let slug = catalog_id.rsplit('/').next().unwrap_or(catalog_id);
        let slug = slug.split(':').next().unwrap_or(slug);
        let name = catalog_name
            .split_once(": ")
            .map_or(catalog_name, |(_, name)| name);
        let name = without_notes(name);
        let wanted = release(slug).or_else(|| release(name));
        let keys = [slug, name].into_iter().flat_map(|text| {
            let full = normalized(text);
            let bare = release(text)
                .and_then(|release| full.strip_suffix(release.as_str()).map(str::to_owned))
                .filter(|bare| !bare.is_empty());
            [Some(full), bare].into_iter().flatten()
        });
        let rows = keys
            .filter_map(|key| self.by_key.get(&key))
            .map(|found| self.agreeing(found, wanted.as_deref()))
            .find(|rows| !rows.is_empty())?;
        let usual: Vec<&Score> = rows
            .iter()
            .copied()
            .filter(|score| !other_setup(&score.name))
            .collect();
        let pool = if usual.is_empty() { rows } else { usual };
        pool.into_iter()
            .min_by(|a, b| a.low.total_cmp(&b.low).then_with(|| a.name.cmp(&b.name)))
    }

    /// The rows of `found` a model with release `wanted` may be: those whose digits hold it, if
    /// any do, else those that name no release ("DeepSeek-V4-Flash" for deepseek-v4-flash-0731).
    /// A row naming another release is another model: Mistral Large (2402) isn't
    /// mistral-large-2512. Without a release, every row.
    fn agreeing(&self, found: &[usize], wanted: Option<&str>) -> Vec<&Score> {
        let rows = found.iter().map(|&i| &self.scores[i]);
        let Some(wanted) = wanted else {
            return rows.collect();
        };
        let named: Vec<&Score> = rows
            .clone()
            .filter(|score| {
                let digits: String = score.name.chars().filter(char::is_ascii_digit).collect();
                digits.contains(wanted)
            })
            .collect();
        if !named.is_empty() {
            return named;
        }
        rows.filter(|score| !names_a_release(&score.name)).collect()
    }
}

/// Words that mark an edition rather than another model (Pi's): "Gemma-3-27B-it" is Gemma 3 27B.
const EDITION_WORDS: [&str; 7] = ["instruct", "it", "chat", "preview", "latest", "beta", "exp"];
/// Makers an arena name may start with (Pi's): "Meta-Llama-4-Maverick" is also found as
/// llama-4-maverick, OpenRouter's slug.
const MAKERS: [&str; 10] = [
    "nvidia",
    "meta",
    "mistral",
    "google",
    "openai",
    "anthropic",
    "deepseek",
    "alibaba",
    "qwen",
    "xai",
];
/// Arena names with these in them run the model another way than Director does (Pi's).
const OTHER_SETUPS: [&str; 4] = ["search", "grounding", "harness", "dev api"];

/// A note in parentheses at the end of an arena name: a thinking level, a date.
static TRAILING_NOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*\([^)]*\)\s*$").expect("the pattern is valid"));
/// A release date at the end of a name or id: `-20261017`, `_2026-10-17`, `@20261017`.
static TRAILING_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[-_ @]?(\d{8}|\d{4}-\d{2}-\d{2})$").expect("the pattern is valid")
});

/// The key an arena name is compared by (Pi's `_akey`): `normalized`, without the notes at its
/// end. "DeepSeek-V4-Pro (High, 20260813)" is `deepseekv4pro`.
pub fn key(name: &str) -> String {
    normalized(without_notes(name))
}

/// `name` without up to two notes in parentheses at its end: a thinking level, a release.
fn without_notes(name: &str) -> &str {
    let mut base = name.trim();
    for _ in 0..2 {
        if let Some(note) = TRAILING_NOTE.find(base) {
            base = &base[..note.start()];
        }
    }
    base
}

/// `text` as one word: lowercase letters and digits (`words`), without a release date at its end.
/// "Gemma-3-27B-it" is `gemma327b`, and so is "gemma-3-27b-it".
fn normalized(text: &str) -> String {
    let lower = text.to_lowercase();
    words(&TRAILING_DATE.replace(&lower, "")).concat()
}

/// The words of `text`, lowercase letters and digits, without edition words; "+" is the word
/// "plus", since Command R+ isn't Command R.
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .replace('+', " plus ")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty() && !EDITION_WORDS.contains(word))
        .map(str::to_owned)
        .collect()
}

/// The release `text` ends with: its last words of two or more digits only, together at least
/// four ("gpt-3.5-turbo-0613", "command-r-08-2024", "o1-2024-12-17"). "deepseek-v3.1",
/// "mistral-large-4-0" and "gemini-2.0-flash-001" end with none.
fn release(text: &str) -> Option<String> {
    let words = words(text);
    let digits = words
        .iter()
        .rev()
        .take_while(|word| word.len() >= 2 && word.bytes().all(|byte| byte.is_ascii_digit()))
        .count();
    let release = words[words.len() - digits..].concat();
    (release.len() >= 4).then_some(release)
}

/// Whether an arena name names a release: four digits in a row, as in "Mistral Large (2402)" or
/// "DeepSeek-V4.1-Flash-20261017".
fn names_a_release(name: &str) -> bool {
    name.as_bytes()
        .windows(4)
        .any(|four| four.iter().all(u8::is_ascii_digit))
}

/// Whether arena name `name` is the model run another way than Director runs it.
fn other_setup(name: &str) -> bool {
    let lower = name.to_lowercase();
    OTHER_SETUPS.iter().any(|setup| lower.contains(setup))
}

/// Why a board can't be read.
#[derive(Clone, Debug, PartialEq)]
pub enum ArenaError {
    /// The read didn't finish within `TIMEOUT`.
    Timeout,
    /// A network failure, a refused redirect, or a status other than 200.
    Unavailable(String),
    /// The file isn't a board this module can read.
    BadFile { board: Board, why: String },
}

impl fmt::Display for ArenaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArenaError::Timeout => write!(
                f,
                "LMArena's leaderboard didn't download within {} seconds",
                TIMEOUT.as_secs()
            ),
            ArenaError::Unavailable(why) => {
                write!(f, "LMArena's leaderboard is unavailable: {why}")
            }
            ArenaError::BadFile { board, why } => write!(
                f,
                "LMArena's {} leaderboard couldn't be read: {why}",
                board.label()
            ),
        }
    }
}

/// Reads the boards and keeps them.
pub struct Arena {
    http: Client,
    /// `DATASET_URL`, or a test's fake.
    base: Url,
    boards: Mutex<HashMap<Board, Cache>>,
}

#[derive(Default)]
struct Cache {
    /// The last board that was read.
    read: Option<Arc<Read>>,
    /// When it was last read, and why it failed if it did.
    last_read: Option<(Instant, Option<ArenaError>)>,
}

impl Arena {
    /// Reads the files under `base`: `DATASET_URL`, or a test's fake. Panics if the TLS stack
    /// can't initialize, which is a broken installation.
    pub fn new(base: Url) -> Self {
        let redirects = redirect::Policy::custom(|attempt| {
            let from = attempt.previous().last().map_or("", Url::scheme);
            let verdict = follows(attempt.previous().len(), from, attempt.url().scheme());
            match verdict {
                Ok(()) => attempt.follow(),
                Err(why) => attempt.error(why),
            }
        });
        let http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TIMEOUT)
            .redirect(redirects)
            .user_agent(concat!("directord/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("the HTTP client's TLS stack failed to initialize");
        Self {
            http,
            base,
            boards: Mutex::default(),
        }
    }

    /// `task`'s scores, from its board: the last good read while it is under a day old, or while
    /// a failed read waits a minute to be tried again. The error is the latest read's, when no
    /// read of the board has ever worked.
    pub async fn scores(&self, task: &'static Task) -> Result<TaskScores, ArenaError> {
        self.scores_at(task, Instant::now()).await
    }

    async fn scores_at(&self, task: &'static Task, now: Instant) -> Result<TaskScores, ArenaError> {
        let read = self.board_at(task.board, now).await?;
        Ok(TaskScores::new(task, &read))
    }

    async fn board_at(&self, board: Board, now: Instant) -> Result<Arc<Read>, ArenaError> {
        let due = match self
            .lock()
            .get(&board)
            .and_then(|cache| cache.last_read.as_ref())
        {
            Some((at, None)) => now.duration_since(*at) >= FRESH_FOR,
            Some((at, Some(_))) => now.duration_since(*at) >= RETRY_AFTER,
            None => true,
        };
        if due {
            // Not under the lock: a read takes up to `TIMEOUT`. Picks that find the board due
            // meanwhile read it too, which costs a download, not a wrong score.
            let read = self.fetch(board).await;
            let mut boards = self.lock();
            let cache = boards.entry(board).or_default();
            match read {
                Ok(read) => {
                    cache.read = Some(Arc::new(read));
                    cache.last_read = Some((now, None));
                }
                Err(err) => {
                    tracing::warn!(board = board.folder(), error = %err, "reading LMArena's leaderboard failed");
                    cache.last_read = Some((now, Some(err)));
                }
            }
        }
        let boards = self.lock();
        match boards
            .get(&board)
            .map(|cache| (&cache.read, &cache.last_read))
        {
            Some((Some(read), _)) => Ok(Arc::clone(read)),
            Some((None, Some((_, Some(err))))) => Err(err.clone()),
            _ => unreachable!("a read either stores a board or an error"),
        }
    }

    /// Downloads and parses `board`.
    async fn fetch(&self, board: Board) -> Result<Read, ArenaError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("the base URL is http(s)")
            .pop_if_empty()
            .extend([board.folder(), "latest-00000-of-00001.parquet"]);
        let response = self.http.get(url).send().await.map_err(transport_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ArenaError::Unavailable(format!("HTTP {}", status.as_u16())));
        }
        let file = read_capped(response, MAX_FILE_BYTES).await?;
        // Parsing takes a moment, and an untrusted file might panic the parser: off the async
        // threads, where a panic ends only that task.
        match tokio::task::spawn_blocking(move || parse(board, file)).await {
            Ok(parsed) => parsed.map_err(|why| ArenaError::BadFile { board, why }),
            Err(_) => Err(ArenaError::BadFile {
                board,
                why: "the parquet reader panicked".into(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Board, Cache>> {
        self.boards
            .lock()
            .expect("the leaderboard lock is never held across a panic")
    }
}

/// Whether a read follows a redirect, the `hop`th (from 1), from a URL with scheme `from` to one
/// with scheme `to`. Past `MAX_REDIRECTS` it is a loop, and https never goes to http, which anyone
/// on the way could answer.
fn follows(hop: usize, from: &str, to: &str) -> Result<(), String> {
    if hop > MAX_REDIRECTS {
        return Err(format!("it redirected more than {MAX_REDIRECTS} times"));
    }
    match (from, to) {
        ("https", "https") | ("http", "http" | "https") => Ok(()),
        ("https", "http") => Err("it redirected from https to http".into()),
        (_, to) => Err(format!("it redirected to a {to} URL")),
    }
}

/// reqwest counts a connection not made within `CONNECT_TIMEOUT` as a timeout too; that one is a
/// network failure.
fn transport_error(err: reqwest::Error) -> ArenaError {
    if err.is_timeout() && !err.is_connect() {
        ArenaError::Timeout
    } else {
        ArenaError::Unavailable(crate::chat_completions::network_failure(err))
    }
}

/// The whole body, or `Unavailable` once it passes `max` bytes.
async fn read_capped(mut response: reqwest::Response, max: usize) -> Result<Bytes, ArenaError> {
    let too_large = || ArenaError::Unavailable(format!("the file is larger than {max} bytes"));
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
    Ok(Bytes::from(body))
}

/// `file` as `board`'s rows, reading only the columns this module uses, each checked by name and
/// type. The error says what is wrong, for `ArenaError::BadFile`.
///
/// Ceiling: the reader trusts the file's page sizes, so a crafted file within `MAX_FILE_BYTES`
/// could still decode to much more memory (a dictionary of long strings). The file comes from one
/// fixed dataset over TLS; checking pages would mean reading below the record API.
fn parse(board: Board, file: Bytes) -> Result<Read, String> {
    let reader = SerializedFileReader::new(file).map_err(|err| format!("not parquet: {err}"))?;
    let metadata = reader.metadata().file_metadata();
    if metadata.num_rows() > MAX_ROWS as i64 {
        return Err(format!(
            "it has {} rows, more than {MAX_ROWS}",
            metadata.num_rows()
        ));
    }
    let schema = metadata.schema();
    let mut wanted = vec![
        "model_name",
        "category",
        "leaderboard_publish_date",
        board.low_column(),
        board.count_column(),
    ];
    if board == Board::Agent {
        wanted.extend(["cost_per_task_p50", "output_tokens_per_task_p50"]);
    }
    let columns = wanted
        .iter()
        .map(|name| {
            schema
                .get_fields()
                .iter()
                .find(|field| field.name() == *name)
                .cloned()
                .ok_or_else(|| format!("it has no column {name}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let projection = Type::group_type_builder(schema.name())
        .with_fields(columns)
        .build()
        .map_err(|err| format!("selecting its columns: {err}"))?;
    let mut published = String::new();
    let mut rows = Vec::new();
    let iter = reader
        .get_row_iter(Some(projection))
        .map_err(|err| format!("reading its rows: {err}"))?;
    for (i, row) in iter.enumerate() {
        let row = row.map_err(|err| format!("row {i}: {err}"))?;
        if rows.len() == MAX_ROWS {
            return Err(format!("it has more than {MAX_ROWS} rows"));
        }
        let text = |column| text(&row, column).map_err(|why| format!("row {i}: {why}"));
        let number = |column| number(&row, column).map_err(|why| format!("row {i}: {why}"));
        let date = text("leaderboard_publish_date")?;
        if date > published {
            published = date;
        }
        let needed = |column| number(column)?.ok_or_else(|| format!("row {i}: {column} is empty"));
        let (usd_per_task, output_tokens_per_task) = match board {
            Board::Agent => (
                number("cost_per_task_p50")?,
                number("output_tokens_per_task_p50")?,
            ),
            _ => (None, None),
        };
        let score = Score {
            name: text("model_name")?,
            low: needed(board.low_column())?,
            votes: needed(board.count_column())?,
            from_overall: false,
            usd_per_task,
            output_tokens_per_task,
        };
        rows.push((text("category")?, score));
    }
    Ok(Read { published, rows })
}

/// Column `column` of `row`: a string of 1 to `MAX_TEXT_CHARS` characters.
fn text(row: &Row, column: &str) -> Result<String, String> {
    match value(row, column)? {
        Field::Str(text) if !text.is_empty() && text.chars().count() <= MAX_TEXT_CHARS => {
            Ok(text.clone())
        }
        Field::Str(_) => Err(format!(
            "{column} is empty or longer than {MAX_TEXT_CHARS} characters"
        )),
        other => Err(format!("{column} is {other:?}, not text")),
    }
}

/// Column `column` of `row`: a finite number of any numeric type (a count is a float on some
/// boards and an integer on others), or `None` when it is empty.
fn number(row: &Row, column: &str) -> Result<Option<f64>, String> {
    let number = match value(row, column)? {
        Field::Null => return Ok(None),
        Field::Byte(n) => f64::from(*n),
        Field::Short(n) => f64::from(*n),
        Field::Int(n) => f64::from(*n),
        Field::Long(n) => *n as f64,
        Field::UByte(n) => f64::from(*n),
        Field::UShort(n) => f64::from(*n),
        Field::UInt(n) => f64::from(*n),
        Field::ULong(n) => *n as f64,
        Field::Float(n) => f64::from(*n),
        Field::Double(n) => *n,
        other => return Err(format!("{column} is {other:?}, not a number")),
    };
    match number.is_finite() {
        true => Ok(Some(number)),
        false => Err(format!("{column} is {number}")),
    }
}

fn value<'a>(row: &'a Row, column: &str) -> Result<&'a Field, String> {
    row.get_column_iter()
        .find(|(name, _)| *name == column)
        .map(|(_, field)| field)
        .ok_or_else(|| format!("it has no {column}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use parquet::basic::Compression;
    use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
    use parquet::file::properties::WriterProperties;
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;

    use super::*;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};

    /// A column of a test board.
    pub(crate) enum Column<'a> {
        Text(&'a str, Vec<&'a str>),
        Double(&'a str, Vec<Option<f64>>),
        Long(&'a str, Vec<Option<i64>>),
    }

    /// A parquet file with `columns`, written as LMArena's are: Snappy, dictionaries on.
    pub(crate) fn board_file(columns: &[Column]) -> Vec<u8> {
        let fields: Vec<String> = columns
            .iter()
            .map(|column| match column {
                Column::Text(name, _) => format!("REQUIRED BYTE_ARRAY {name} (UTF8);"),
                Column::Double(name, _) => format!("OPTIONAL DOUBLE {name};"),
                Column::Long(name, _) => format!("OPTIONAL INT64 {name};"),
            })
            .collect();
        let schema = parse_message_type(&format!("message schema {{ {} }}", fields.join(" ")));
        let properties = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut file = Vec::new();
        let mut writer =
            SerializedFileWriter::new(&mut file, Arc::new(schema.unwrap()), Arc::new(properties))
                .unwrap();
        let mut group = writer.next_row_group().unwrap();
        for column in columns {
            let mut writing = group.next_column().unwrap().unwrap();
            match column {
                Column::Text(_, values) => {
                    let values: Vec<ByteArray> = values.iter().map(|&v| v.into()).collect();
                    writing
                        .typed::<ByteArrayType>()
                        .write_batch(&values, None, None)
                }
                Column::Double(_, values) => {
                    let (present, levels) = levels(values);
                    writing
                        .typed::<DoubleType>()
                        .write_batch(&present, Some(&levels), None)
                }
                Column::Long(_, values) => {
                    let (present, levels) = levels(values);
                    writing
                        .typed::<Int64Type>()
                        .write_batch(&present, Some(&levels), None)
                }
            }
            .unwrap();
            writing.close().unwrap();
        }
        group.close().unwrap();
        writer.close().unwrap();
        file
    }

    /// The values that are there, and each one's definition level: 1 there, 0 empty.
    fn levels<T: Copy>(values: &[Option<T>]) -> (Vec<T>, Vec<i16>) {
        let present = values.iter().flatten().copied().collect();
        let levels = values.iter().map(|v| i16::from(v.is_some())).collect();
        (present, levels)
    }

    /// An agent board of `(name, score, cost, output tokens)` rows, published 2026-11-18 but for
    /// the first row, a week before.
    pub(crate) fn agent_file(rows: &[(&str, f64, Option<f64>, Option<f64>)]) -> Vec<u8> {
        let dates: Vec<&str> = (0..rows.len())
            .map(|i| if i == 0 { "2026-11-11" } else { "2026-11-18" })
            .collect();
        board_file(&[
            Column::Text("model_name", rows.iter().map(|r| r.0).collect()),
            Column::Text("category", vec!["overall"; rows.len()]),
            Column::Text("leaderboard_publish_date", dates),
            Column::Double("score_ci_lower", rows.iter().map(|r| Some(r.1)).collect()),
            Column::Double("observation_count", vec![Some(5_000.0); rows.len()]),
            Column::Double("cost_per_task_p50", rows.iter().map(|r| r.2).collect()),
            Column::Double(
                "output_tokens_per_task_p50",
                rows.iter().map(|r| r.3).collect(),
            ),
        ])
    }

    /// A text board of `(category, name, score, votes)` rows, published 2026-11-18.
    pub(crate) fn text_file(rows: &[(&str, &str, f64, f64)]) -> Vec<u8> {
        board_file(&[
            Column::Text("model_name", rows.iter().map(|r| r.1).collect()),
            Column::Text("category", rows.iter().map(|r| r.0).collect()),
            Column::Text("leaderboard_publish_date", vec!["2026-11-18"; rows.len()]),
            Column::Double("rating_lower", rows.iter().map(|r| Some(r.2)).collect()),
            Column::Double("vote_count", rows.iter().map(|r| Some(r.3)).collect()),
        ])
    }

    pub(crate) fn two_models() -> Vec<u8> {
        agent_file(&[
            ("Claude Fable 5.2 (Max)", 0.245, Some(9.16), Some(41_000.0)),
            ("Hy4 preview", -0.012, None, None),
        ])
    }

    const AGENT: &Task = &TASKS[0];
    const PATH: &str = "/agent/latest-00000-of-00001.parquet";

    #[test]
    fn a_board_reads_its_rows_their_newest_date_and_empty_numbers_as_none() {
        let read = parse(Board::Agent, two_models().into()).unwrap();
        assert_eq!(read.published, "2026-11-18");
        let scores: Vec<&Score> = read.rows.iter().map(|(_, score)| score).collect();
        assert_eq!(
            scores,
            [
                &Score {
                    name: "Claude Fable 5.2 (Max)".into(),
                    low: 0.245,
                    votes: 5_000.0,
                    from_overall: false,
                    usd_per_task: Some(9.16),
                    output_tokens_per_task: Some(41_000.0),
                },
                &Score {
                    name: "Hy4 preview".into(),
                    low: -0.012,
                    votes: 5_000.0,
                    from_overall: false,
                    usd_per_task: None,
                    output_tokens_per_task: None,
                }
            ]
        );
    }

    #[test]
    fn a_count_reads_the_same_as_a_float_or_an_integer() {
        // The text board writes its vote counts as floats, the vision board as integers.
        let file = |votes| {
            board_file(&[
                Column::Text("model_name", vec!["M"]),
                Column::Text("category", vec!["overall"]),
                Column::Text("leaderboard_publish_date", vec!["2026-11-18"]),
                Column::Double("rating_lower", vec![Some(1400.5)]),
                votes,
            ])
        };
        let votes = |file: Vec<u8>| parse(Board::Vision, file.into()).unwrap().rows[0].1.votes;
        let float = file(Column::Double("vote_count", vec![Some(4266.0)]));
        let integer = file(Column::Long("vote_count", vec![Some(4266)]));
        assert_eq!(votes(float), 4266.0);
        assert_eq!(votes(integer), 4266.0);
    }

    fn score(name: &str, low: f64, votes: f64) -> Score {
        Score {
            name: name.into(),
            low,
            votes,
            from_overall: false,
            usd_per_task: None,
            output_tokens_per_task: None,
        }
    }

    #[test]
    fn a_category_row_with_too_few_votes_gives_way_to_the_overall_one() {
        let rows = [
            ("overall", "A", 1400.0, 5_000.0),
            ("overall", "B", 1300.0, 5_000.0),
            ("overall", "C", 1200.0, 5_000.0),
            ("coding", "A", 1450.0, 300.0),
            ("coding", "B", 1500.0, 299.0),
            ("math", "C", 1350.0, 1_000.0),
        ];
        let read = Read {
            published: "2026-11-18".into(),
            rows: rows
                .iter()
                .map(|&(category, name, low, votes)| (category.into(), score(name, low, votes)))
                .collect(),
        };
        let got = |task: &str| -> Vec<(String, f64, bool)> {
            let scores = TaskScores::new(self::task(task).unwrap(), &read).scores;
            let got = scores.into_iter();
            got.map(|s| (s.name, s.low, s.from_overall)).collect()
        };
        let row = |name: &str, low, from_overall| (name.to_owned(), low, from_overall);
        assert_eq!(
            got("coding"),
            [
                row("A", 1450.0, false),
                row("B", 1300.0, true),
                row("C", 1200.0, true)
            ]
        );
        assert_eq!(
            got("overall"),
            [
                row("A", 1400.0, false),
                row("B", 1300.0, false),
                row("C", 1200.0, false)
            ]
        );
    }

    #[test]
    fn every_task_has_a_name_of_its_own() {
        let mut names: Vec<&str> = TASKS.iter().map(|task| task.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), TASKS.len());
    }

    #[test]
    fn a_file_that_isnt_a_board_says_what_is_wrong() {
        let not_parquet = parse(Board::Agent, Bytes::from_static(b"<html>Sign in</html>"));
        assert!(not_parquet.err().unwrap().starts_with("not parquet: "));

        let no_score = board_file(&[
            Column::Text("model_name", vec!["M"]),
            Column::Text("category", vec!["overall"]),
            Column::Text("leaderboard_publish_date", vec!["2026-11-18"]),
        ]);
        let err = parse(Board::Agent, no_score.into()).err().unwrap();
        assert_eq!(err, "it has no column score_ci_lower");

        let not_a_number = agent_file(&[("M", f64::NAN, None, None)]);
        let err = parse(Board::Agent, not_a_number.into()).err().unwrap();
        assert_eq!(err, "row 0: score_ci_lower is NaN");

        let numbers_as_names = board_file(&[
            Column::Long("model_name", vec![Some(1)]),
            Column::Text("category", vec!["overall"]),
            Column::Text("leaderboard_publish_date", vec!["2026-11-18"]),
            Column::Double("score_ci_lower", vec![Some(0.1)]),
            Column::Double("observation_count", vec![Some(1.0)]),
            Column::Double("cost_per_task_p50", vec![None]),
            Column::Double("output_tokens_per_task_p50", vec![None]),
        ]);
        let err = parse(Board::Agent, numbers_as_names.into()).err().unwrap();
        assert_eq!(err, "row 0: model_name is Long(1), not text");

        let long_name = "x".repeat(MAX_TEXT_CHARS + 1);
        let err = parse(
            Board::Agent,
            agent_file(&[(&long_name, 0.1, None, None)]).into(),
        );
        assert_eq!(
            err.err().unwrap(),
            "row 0: model_name is empty or longer than 200 characters"
        );
    }

    #[test]
    fn a_board_past_the_row_cap_is_refused_before_its_rows_are_read() {
        let rows = vec![("M", 0.0, None, None); MAX_ROWS + 1];
        let err = parse(Board::Agent, agent_file(&rows).into()).err().unwrap();
        assert_eq!(
            err,
            format!("it has {} rows, more than {MAX_ROWS}", MAX_ROWS + 1)
        );
    }

    pub(crate) fn board_reply(file: Vec<u8>) -> Reply {
        Reply::raw(200, file).header("content-type", "application/octet-stream")
    }

    async fn serving(script: Vec<Reply>) -> (FakeEndpoint, Arena) {
        let fake = FakeEndpoint::start(script).await;
        let arena = Arena::new(fake.base.clone());
        (fake, arena)
    }

    fn names(scores: &TaskScores) -> Vec<&str> {
        scores.scores.iter().map(|s| s.name.as_str()).collect()
    }

    #[tokio::test]
    async fn a_board_is_read_once_a_day_with_no_key_or_cookie() {
        let script = vec![board_reply(two_models()), board_reply(two_models())];
        let (fake, arena) = serving(script).await;
        let start = Instant::now();
        let scores = arena.scores_at(AGENT, start).await.unwrap();
        assert_eq!(names(&scores), ["Claude Fable 5.2 (Max)", "Hy4 preview"]);
        assert_eq!(scores.published, "2026-11-18");
        arena
            .scores_at(AGENT, start + FRESH_FOR - Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(fake.seen().len(), 1);
        arena.scores_at(AGENT, start + FRESH_FOR).await.unwrap();
        let seen = fake.seen();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].path, PATH);
        assert!(
            seen.iter().all(|request| request.authorization.is_none()
                && !request.headers.contains_key("cookie"))
        );
    }

    #[tokio::test]
    async fn a_failed_read_keeps_the_last_board_and_is_retried_a_minute_later() {
        let down = || Reply::raw(503, b"busy".to_vec());
        let (fake, arena) = serving(vec![down(), board_reply(two_models()), down()]).await;
        let start = Instant::now();
        let err = arena.scores_at(AGENT, start).await.err().unwrap();
        assert_eq!(err, ArenaError::Unavailable("HTTP 503".into()));
        assert!(
            arena
                .scores_at(AGENT, start + RETRY_AFTER / 2)
                .await
                .is_err()
        );
        assert_eq!(fake.seen().len(), 1);

        let later = start + RETRY_AFTER;
        assert!(arena.scores_at(AGENT, later).await.is_ok());
        // A failed refresh a day on still answers with the last good board.
        let kept = arena.scores_at(AGENT, later + FRESH_FOR).await.unwrap();
        assert_eq!(names(&kept).len(), 2);
        assert_eq!(fake.seen().len(), 3);
    }

    #[tokio::test]
    async fn a_redirect_is_followed_three_times_at_most() {
        let moved = || Reply::raw(302, Vec::new()).header("location", "/cdn/agent.parquet");
        let (fake, arena) = serving(vec![moved(), board_reply(two_models())]).await;
        assert!(arena.scores(AGENT).await.is_ok());
        assert_eq!(fake.seen()[1].path, "/cdn/agent.parquet");

        let (_fake, arena) = serving(vec![moved(), moved(), moved(), moved()]).await;
        let err = arena.scores(AGENT).await.err().unwrap();
        let ArenaError::Unavailable(why) = err else {
            panic!("{err:?}");
        };
        assert!(why.ends_with("it redirected more than 3 times"), "{why}");
    }

    #[test]
    fn a_redirect_never_goes_from_https_to_http() {
        assert_eq!(follows(1, "https", "https"), Ok(()));
        assert_eq!(follows(3, "http", "https"), Ok(()));
        assert_eq!(follows(1, "http", "http"), Ok(()));
        assert_eq!(
            follows(1, "https", "http"),
            Err("it redirected from https to http".into())
        );
        assert_eq!(
            follows(1, "https", "ftp"),
            Err("it redirected to a ftp URL".into())
        );
        assert_eq!(
            follows(4, "https", "https"),
            Err("it redirected more than 3 times".into())
        );
    }

    #[tokio::test]
    async fn a_file_past_the_cap_is_refused() {
        let (_fake, arena) = serving(vec![board_reply(vec![0; MAX_FILE_BYTES + 1])]).await;
        let err = arena.scores(AGENT).await.err().unwrap();
        assert_eq!(
            err,
            ArenaError::Unavailable(format!("the file is larger than {MAX_FILE_BYTES} bytes"))
        );
    }

    fn board(rows: &[(&str, f64)]) -> TaskScores {
        let read = Read {
            published: "2026-11-18".into(),
            rows: rows
                .iter()
                .map(|&(name, low)| ("overall".to_owned(), score(name, low, 1_000.0)))
                .collect(),
        };
        TaskScores::new(AGENT, &read)
    }

    fn found<'a>(scores: &'a TaskScores, id: &str, name: &str) -> Option<&'a str> {
        scores.rated(id, name).map(|score| score.name.as_str())
    }

    #[test]
    fn names_match_catalog_ids_as_today_s_boards_write_them() {
        let scores = board(&[
            ("DeepSeek-V4-Pro (High, 20260813)", 0.1),
            ("DeepSeek-V4.1-Flash-20261017 (Max)", 0.003),
            ("Qwen3.8-Max", -0.016),
            ("Gemma-3-27B-it", -0.3),
            ("Meta-Llama-4-Maverick", -0.4),
            ("Mistral Large 4", -0.092),
            ("Hy3", -0.102),
        ]);
        for (id, name, arena) in [
            (
                "deepseek/deepseek-v4-pro",
                "DeepSeek: V4 Pro",
                "DeepSeek-V4-Pro (High, 20260813)",
            ),
            (
                "deepseek/deepseek-v4.1-flash",
                "",
                "DeepSeek-V4.1-Flash-20261017 (Max)",
            ),
            // A release's four digits.
            (
                "deepseek/deepseek-v4.1-flash-1017",
                "",
                "DeepSeek-V4.1-Flash-20261017 (Max)",
            ),
            ("qwen/qwen3.8-max-0902", "", "Qwen3.8-Max"),
            // Edition words.
            ("google/gemma-3-27b-it", "", "Gemma-3-27B-it"),
            ("tencent/hy3-preview", "", "Hy3"),
            // The maker's name, which the slug leaves out.
            ("meta-llama/llama-4-maverick", "", "Meta-Llama-4-Maverick"),
            // Not by the id: by the catalog's name.
            (
                "mistralai/mistral-large-4-0",
                "Mistral: Mistral Large 4",
                "Mistral Large 4",
            ),
        ] {
            assert_eq!(found(&scores, id, name), Some(arena), "{id}");
        }
        assert_eq!(found(&scores, "deepseek/deepseek-v4", "DeepSeek: V4"), None);
        assert_eq!(found(&scores, "x/unknown", "X: Unknown"), None);
    }

    #[test]
    fn a_model_scores_its_lowest_level_and_another_setup_only_when_alone() {
        let scores = board(&[
            ("Claude Fable 5.2 (Max)", 0.245),
            ("Claude Fable 5.2 (xHigh)", 0.251),
            ("Grok 4.7 (Search)", -0.2),
            ("Grok 4.7 (xHigh)", 0.0),
            ("Sonar (Search)", -0.1),
        ]);
        let id = "anthropic/claude-fable-5.2";
        assert_eq!(found(&scores, id, ""), Some("Claude Fable 5.2 (Max)"));
        assert_eq!(
            found(&scores, "x-ai/grok-4.7", ""),
            Some("Grok 4.7 (xHigh)")
        );
        assert_eq!(
            found(&scores, "perplexity/sonar", ""),
            Some("Sonar (Search)")
        );
    }

    #[tokio::test]
    async fn a_file_that_panics_the_reader_is_a_bad_file() {
        // One byte of the footer changed, found by changing this file's bytes one at a time: the
        // reader then asserts that a column's offset isn't negative (parquet 60.1.0,
        // file/metadata/mod.rs), and panics.
        let mut file = two_models();
        let at = file.len() - 463;
        assert_eq!(
            file[at], 0x8a,
            "the file changed: find another byte that panics"
        );
        file[at] = 0xff;
        let (_fake, arena) = serving(vec![board_reply(file)]).await;
        let err = arena.scores(AGENT).await.err().unwrap();
        let why = "the parquet reader panicked".into();
        let board = Board::Agent;
        assert_eq!(err, ArenaError::BadFile { board, why });
    }

    #[test]
    fn a_release_is_the_digits_an_id_ends_with() {
        for (text, wanted) in [
            ("gpt-3.5-turbo-0613", Some("0613")),
            ("command-r-plus-08-2024", Some("082024")),
            ("o1-2024-12-17", Some("20241217")),
            ("gpt-4-1106-preview", Some("1106")),
            ("Mistral Large 3 2512", Some("2512")),
            ("deepseek-v3.1", None),
            ("mistral-large-4-0", None),
            ("gemini-2.0-flash-001", None),
            ("llama-3.1-405b", None),
        ] {
            assert_eq!(release(text).as_deref(), wanted, "{text}");
        }
    }

    #[test]
    fn a_release_must_agree_and_a_plus_is_another_model() {
        // As today's text board names them.
        let scores = board(&[
            ("Mistral Large (2402)", 1300.0),
            ("Mistral Large 3", 1400.0),
            ("DeepSeek-V4.1-Flash-20260910 (Max)", 1380.0),
            ("DeepSeek-V4.1-Flash-20261017 (Max)", 1420.0),
            ("DeepSeek-V3", 1300.0),
            ("DeepSeek-V3 (0324)", 1350.0),
            ("Command R", 1200.0),
            ("Command R+ (08-2024)", 1250.0),
            ("Command A (03-2025)", 1330.0),
            ("GPT-3.5 Turbo (1106)", 1100.0),
        ]);
        for (id, name, arena) in [
            // The release in the id picks its row, though another scores lower.
            (
                "deepseek/deepseek-v4.1-flash-1017",
                "",
                Some("DeepSeek-V4.1-Flash-20261017 (Max)"),
            ),
            (
                "deepseek/deepseek-chat-v3-0324",
                "DeepSeek: DeepSeek V3 0324",
                Some("DeepSeek-V3 (0324)"),
            ),
            // Without one, the lowest.
            (
                "deepseek/deepseek-v4.1-flash",
                "",
                Some("DeepSeek-V4.1-Flash-20260910 (Max)"),
            ),
            // A row naming another release is another model; one naming none may be it.
            (
                "mistralai/mistral-large-2407",
                "Mistral: Mistral Large 2407",
                None,
            ),
            (
                "mistralai/mistral-large-2512",
                "Mistral: Mistral Large 3 2512",
                Some("Mistral Large 3"),
            ),
            (
                "openai/gpt-3.5-turbo-0613",
                "OpenAI: GPT-3.5 Turbo (older v0613)",
                None,
            ),
            (
                "cohere/command-r-plus-08-2024",
                "Cohere: Command R+ (08-2024)",
                Some("Command R+ (08-2024)"),
            ),
            ("cohere/command-a-plus", "Cohere: Command A+", None),
        ] {
            assert_eq!(found(&scores, id, name), arena, "{id}");
        }
    }

    #[test]
    fn a_name_of_punctuation_or_edition_words_has_no_key_and_matches_nothing() {
        assert_eq!(key("(—) (…)"), "");
        assert_eq!(key("--"), "");
        assert_eq!(key("Beta"), "");
        let scores = board(&[("--", 0.1), ("Beta", 0.2)]);
        assert_eq!(found(&scores, "x/--", "--"), None);
        assert_eq!(found(&scores, "x/beta", "X: Beta"), None);
    }
}
