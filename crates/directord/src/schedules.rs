//! Scheduled agents (`plans/scheduled-agents.md`): an account's saved message that starts a chat
//! with its Director on chosen days at a time, with a budget per run. This is the store: the
//! table (migration 67), when a schedule runs next (`next_run`), the first line a run's message
//! starts with, and the checks a save makes that need no machine or key. The loop that starts
//! runs, Run now and the routes are `chat::api::schedules`.
//!
//! Times are UTC: `days` has bit 0 for Monday to bit 6 for Sunday, and `minute` is the minute of
//! the UTC day. The web app shows them in the user's time. A run's chat is a new chat from its
//! account, so its first message is the user's word: it renews the allowance (the schedule's
//! budget) and the sentinel reads it as the user's instruction. That's why a limited login can't
//! save one (`auth::Caller::require_full`).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::chat_completions::Effort;
use crate::money::{UsdNanos, money_from_nanos};
use crate::sessions::NewSession;

/// Schedules one account may have.
pub const MAX_SCHEDULES: i64 = 20;
/// The longest name, in characters; the table's CHECK holds it too.
pub const MAX_NAME_CHARS: usize = 80;
/// The longest message, in characters: with the first line (`run_line`) it stays under a chat's
/// `chat::MAX_USER_CHARS`.
pub const MAX_MESSAGE_CHARS: usize = 19_500;
/// Failed runs in a row after which a schedule switches itself off.
pub const MAX_FAILURES: i64 = 3;
/// Every day of the week, as `days`.
pub const EVERY_DAY: u8 = 0b111_1111;

const SECONDS_A_DAY: i64 = 86_400;
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The new-chat request a schedule saves: what `NewSession` takes, but files and the team (a
/// column of its own). It is read leniently, unlike `NewSession`, so a field renamed there never
/// breaks a saved schedule; `into_new_session` holds the two together.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export, rename = "ScheduleSpec")]
pub struct Spec {
    /// The message each run starts with: at most 19,500 characters, not blank.
    pub text: String,
    /// As `NewSession::model`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub model: Option<String>,
    /// As `NewSession::provider`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub provider: Option<String>,
    /// As `NewSession::model_machine_id`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub model_machine_id: Option<i64>,
    /// As `NewSession::effort`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub effort: Option<Effort>,
    /// As `NewSession::max_output_tokens`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub max_output_tokens: Option<u32>,
    /// As `NewSession::memory`. Left out: true.
    #[serde(default = "with_memory")]
    #[ts(optional, as = "Option<bool>")]
    pub memory: bool,
    /// As `NewSession::folders`; empty: none.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub folders: Vec<String>,
    /// As `NewSession::machine_id`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub machine_id: Option<i64>,
    /// As `NewSession::autopilot`. Left out: false.
    #[serde(default)]
    #[ts(optional, as = "Option<bool>")]
    pub autopilot: bool,
}

fn with_memory() -> bool {
    true
}

impl Spec {
    /// The request a run makes, in `team`, with `text` (the first line and the message).
    pub fn into_new_session(self, team: i64, text: String) -> NewSession {
        NewSession {
            text,
            files: Vec::new(),
            model: self.model,
            memory: self.memory,
            provider: self.provider,
            model_machine_id: self.model_machine_id,
            effort: self.effort,
            max_output_tokens: self.max_output_tokens,
            folders: (!self.folders.is_empty()).then_some(self.folders),
            machine_id: self.machine_id,
            team_id: Some(team),
            autopilot: self.autopilot,
        }
    }
}

/// How a schedule's last run went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, rename = "ScheduleOutcome")]
pub enum Outcome {
    /// Its chat started.
    Started,
    /// The run before it was still going, so it didn't start.
    Skipped,
    /// It couldn't start: `last_reason` says why.
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Self::Started, Self::Skipped, Self::Failed]
            .into_iter()
            .find(|outcome| outcome.as_str() == name)
    }
}

/// A schedule, as the API shows it to its account.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Schedule {
    pub id: i64,
    pub name: String,
    /// The team whose keys pay for its runs.
    pub team_id: i64,
    /// The UTC days it runs on: bit 0 Monday to bit 6 Sunday; 1 to 127.
    pub days: u8,
    /// The minute of the UTC day it runs at: 0 to 1,439.
    pub minute: u16,
    /// Each run's allowance, in nanodollars.
    pub budget: UsdNanos,
    /// Off: it doesn't run on its own (Run now still does).
    pub enabled: bool,
    pub spec: Spec,
    /// When it runs next; `null` while it's off.
    pub next_run_at: Option<String>,
    /// When it last ran, or tried to.
    pub last_run_at: Option<String>,
    pub last_outcome: Option<Outcome>,
    /// Why the last run was skipped or failed.
    pub last_reason: Option<String>,
    /// Its newest run's chat; `null` before the first and once that chat is deleted.
    pub last_session_id: Option<i64>,
    pub created_at: String,
}

/// What `POST /api/schedules` takes.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewSchedule {
    /// 1 to 80 characters, trimmed.
    pub name: String,
    /// The team whose keys pay, one the caller may use; `null` or left out: their personal team.
    #[ts(optional = nullable)]
    pub team_id: Option<i64>,
    /// As `Schedule::days`.
    pub days: u8,
    /// As `Schedule::minute`.
    pub minute: u16,
    /// More than 0; `null` or left out: the account's allowance (`GET /api/director`).
    #[ts(optional = nullable)]
    pub budget: Option<UsdNanos>,
    /// Left out: true.
    #[serde(default = "with_memory")]
    #[ts(optional, as = "Option<bool>")]
    pub enabled: bool,
    pub spec: Spec,
}

/// What `PATCH /api/schedules/:id` takes: the fields to change. A limited login may only switch
/// a schedule off (`enabled: false` alone).
#[derive(Default, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ScheduleUpdate {
    #[ts(optional)]
    pub name: Option<String>,
    #[ts(optional)]
    pub team_id: Option<i64>,
    #[ts(optional)]
    pub days: Option<u8>,
    #[ts(optional)]
    pub minute: Option<u16>,
    #[ts(optional)]
    pub budget: Option<UsdNanos>,
    #[ts(optional)]
    pub enabled: Option<bool>,
    #[ts(optional)]
    pub spec: Option<Spec>,
}

impl ScheduleUpdate {
    /// Only switches the schedule off, which a limited login may do.
    pub fn only_switches_off(&self) -> bool {
        let Self {
            name,
            team_id,
            days,
            minute,
            budget,
            enabled,
            spec,
        } = self;
        *enabled == Some(false)
            && name.is_none()
            && team_id.is_none()
            && days.is_none()
            && minute.is_none()
            && budget.is_none()
            && spec.is_none()
    }
}

/// The checked fields of a schedule, as saved.
#[derive(Clone, Debug)]
pub struct Fields {
    pub name: String,
    pub team: i64,
    pub days: u8,
    pub minute: u16,
    pub budget: UsdNanos,
    pub enabled: bool,
    pub spec: Spec,
}

/// `name` trimmed, if it is 1 to 80 characters. The error is a message for the client.
pub fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    match name.chars().count() {
        0 => Err("name must not be blank".into()),
        1..=MAX_NAME_CHARS => Ok(name.to_owned()),
        _ => Err(format!("name must be at most {MAX_NAME_CHARS} characters")),
    }
}

/// The checks on what a schedule saves that need no machine, key or team: the days, the minute,
/// the budget and the message. The error is a message for the client.
pub fn check(fields: &Fields) -> Result<(), String> {
    if !(1..=EVERY_DAY).contains(&fields.days) {
        return Err("days must set at least one day, and only bits 0 to 6".into());
    }
    if fields.minute >= 24 * 60 {
        return Err("minute must be 0 to 1439".into());
    }
    if fields.budget <= UsdNanos::ZERO {
        return Err("budget must be more than 0".into());
    }
    if fields.spec.text.trim().is_empty() {
        return Err("the message must not be blank".into());
    }
    if fields.spec.text.chars().count() > MAX_MESSAGE_CHARS {
        return Err(format!(
            "the message must be at most {MAX_MESSAGE_CHARS} characters"
        ));
    }
    Ok(())
}

/// The first time after `after` (seconds since 1970, UTC) that falls on one of `days` at
/// `minute`. 1 January 1970 was a Thursday. `days` must set a day (`check`).
pub fn next_run(days: u8, minute: u16, after: i64) -> i64 {
    let today = after.div_euclid(SECONDS_A_DAY);
    (0..=7)
        .map(|ahead| today + ahead)
        .filter(|day| days & (1 << weekday(*day)) != 0)
        .map(|day| day * SECONDS_A_DAY + i64::from(minute) * 60)
        .find(|&at| at > after)
        .expect("a week holds each day, so one of 8 days is set and later than now")
}

/// Day `day` since 1970's weekday: 0 for Monday to 6 for Sunday.
fn weekday(day: i64) -> usize {
    // Bounded by `rem_euclid`.
    (day + 3).rem_euclid(7) as usize
}

/// Day `day` since 1970 as (year, month 1-12, day 1-31), by Howard Hinnant's `civil_from_days`.
fn civil(day: i64) -> (i64, usize, i64) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let date = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    // Bounded to 1-12 above.
    (year, month as usize, date)
}

/// The line a run's first message starts with: "Scheduled run: Wiki lint, Saturday 28 November,
/// 02:00 UTC." for one due at `due` (seconds since 1970), saying how late it is when it started a
/// minute or more after (the server was down, `late_minutes`).
pub fn run_line(name: &str, due: i64, late_minutes: i64) -> String {
    let day = due.div_euclid(SECONDS_A_DAY);
    let (_, month, date) = civil(day);
    let minute = due.rem_euclid(SECONDS_A_DAY) / 60;
    let late = match late_minutes {
        1.. => format!(", {late_minutes} min late"),
        _ => String::new(),
    };
    format!(
        "Scheduled run: {name}, {} {date} {}, {:02}:{:02} UTC{late}.",
        WEEKDAYS[weekday(day)],
        MONTHS[month - 1],
        minute / 60,
        minute % 60
    )
}

/// A run's chat's title: the schedule's name and the date, "Wiki lint, 28 Nov".
pub fn run_title(name: &str, due: i64) -> String {
    let (_, month, date) = civil(due.div_euclid(SECONDS_A_DAY));
    let short = MONTHS[month - 1].get(..3).unwrap_or_default();
    crate::sessions::title_from(&format!("{name}, {date} {short}"))
}

/// Now, as seconds since 1970 by SQLite's clock, which every stored time uses.
pub fn now(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT CAST(strftime('%s', 'now') AS INTEGER)", [], |row| {
        row.get(0)
    })
}

/// A schedule's columns, and its newest run's chat as `last_session_id`.
const COLUMNS: &str = "id, name, team_id, days, minute, budget_nanos, enabled, spec, next_run_at, \
                       last_run_at, last_outcome, last_reason, created_at, \
                       (SELECT max(c.id) FROM chat_sessions c WHERE c.schedule_id = schedules.id) \
                           AS last_session_id";

fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Schedule> {
    let spec: String = row.get("spec")?;
    let outcome: Option<String> = row.get("last_outcome")?;
    Ok(Schedule {
        id: row.get("id")?,
        name: row.get("name")?,
        team_id: row.get("team_id")?,
        days: row.get("days")?,
        minute: row.get("minute")?,
        budget: money_from_nanos(row.get("budget_nanos")?)?,
        enabled: row.get("enabled")?,
        spec: serde_json::from_str(&spec)
            .map_err(|err| crate::db::column_error(7, rusqlite::types::Type::Text, err))?,
        next_run_at: row.get("next_run_at")?,
        last_run_at: row.get("last_run_at")?,
        // The column's CHECK keeps it to `Outcome`'s names.
        last_outcome: outcome.as_deref().and_then(Outcome::parse),
        last_reason: row.get("last_reason")?,
        last_session_id: row.get("last_session_id")?,
        created_at: row.get("created_at")?,
    })
}

fn spec_json(spec: &Spec) -> rusqlite::Result<String> {
    serde_json::to_string(spec).map_err(|err| rusqlite::Error::ToSqlConversionFailure(err.into()))
}

/// `user`'s schedules, oldest first.
pub fn list(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Schedule>> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM schedules WHERE user_id = ?1 ORDER BY id"
    ))?
    .query_map([user.0], from_row)?
    .collect()
}

/// `user`'s schedule `id`, or `None` if it doesn't exist or is someone else's.
pub fn get(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Schedule>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM schedules WHERE id = ?1 AND user_id = ?2"),
        params![id, user.0],
        from_row,
    )
    .optional()
}

/// The `next_run_at` of a schedule with `fields`, from now: `None` while it's off.
fn next_run_at(conn: &Connection, fields: &Fields) -> rusqlite::Result<Option<String>> {
    if !fields.enabled {
        return Ok(None);
    }
    let at = next_run(fields.days, fields.minute, now(conn)?);
    conn.query_row(
        "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1, 'unixepoch')",
        [at],
        |row| row.get(0),
    )
    .map(Some)
}

/// Saves `user`'s new schedule, checked (`check`, and its team and request by the caller); `None`
/// when they have `MAX_SCHEDULES` already.
pub fn insert(
    conn: &Connection,
    user: UserId,
    fields: &Fields,
) -> rusqlite::Result<Option<Schedule>> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM schedules WHERE user_id = ?1",
        [user.0],
        |row| row.get(0),
    )?;
    if count >= MAX_SCHEDULES {
        return Ok(None);
    }
    let next = next_run_at(conn, fields)?;
    conn.query_row(
        &format!(
            "INSERT INTO schedules (user_id, team_id, name, spec, days, minute, budget_nanos,
                                    enabled, next_run_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) RETURNING {COLUMNS}"
        ),
        params![
            user.0,
            fields.team,
            fields.name,
            spec_json(&fields.spec)?,
            fields.days,
            fields.minute,
            fields.budget.nanos(),
            fields.enabled,
            next
        ],
        from_row,
    )
    .map(Some)
}

/// Saves `fields` over `user`'s schedule `id`: its next run counts again from now, and a schedule
/// switched on starts with no failures. `None` if it doesn't exist or is someone else's.
pub fn update(
    conn: &Connection,
    user: UserId,
    id: i64,
    fields: &Fields,
) -> rusqlite::Result<Option<Schedule>> {
    let next = next_run_at(conn, fields)?;
    conn.query_row(
        &format!(
            "UPDATE schedules
             SET team_id = ?3, name = ?4, spec = ?5, days = ?6, minute = ?7, budget_nanos = ?8,
                 failures = CASE WHEN ?9 AND NOT enabled THEN 0 ELSE failures END,
                 enabled = ?9, next_run_at = ?10
             WHERE id = ?1 AND user_id = ?2 RETURNING {COLUMNS}"
        ),
        params![
            id,
            user.0,
            fields.team,
            fields.name,
            spec_json(&fields.spec)?,
            fields.days,
            fields.minute,
            fields.budget.nanos(),
            fields.enabled,
            next
        ],
        from_row,
    )
    .optional()
}

/// Switches `user`'s schedule `id` off; false if it doesn't exist or is someone else's.
pub fn switch_off(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<bool> {
    let changed = conn.execute(
        "UPDATE schedules SET enabled = 0, next_run_at = NULL WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
    )?;
    Ok(changed > 0)
}

/// Deletes `user`'s schedule `id`; its runs' chats stay. False if it doesn't exist or is someone
/// else's.
pub fn delete(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<bool> {
    let deleted = conn.execute(
        "DELETE FROM schedules WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
    )?;
    Ok(deleted > 0)
}

/// A run to start: a schedule as its run needs it, and when the run was due.
#[derive(Clone, Debug)]
pub struct Due {
    pub id: i64,
    pub user: UserId,
    pub team: i64,
    pub name: String,
    pub budget: UsdNanos,
    /// The saved request, or why it no longer reads (a later build changed a field's values):
    /// that run fails, and no other.
    pub spec: Result<Spec, String>,
    /// When it was due, as stored and as seconds since 1970.
    pub due_at: String,
    pub due: i64,
    /// Whole minutes between `due` and now: the server was down when it was due.
    pub late_minutes: i64,
    /// The next run `take_due` set in its place; `None` for Run now.
    pub taken_next: Option<String>,
}

fn due_from_row(row: &rusqlite::Row) -> rusqlite::Result<Due> {
    let spec: String = row.get("spec")?;
    Ok(Due {
        id: row.get("id")?,
        user: UserId(row.get("user_id")?),
        team: row.get("team_id")?,
        name: row.get("name")?,
        budget: money_from_nanos(row.get("budget_nanos")?)?,
        spec: serde_json::from_str(&spec)
            .map_err(|err| format!("its saved request no longer reads: {err}")),
        due_at: row.get("next_run_at")?,
        due: row.get("due")?,
        late_minutes: row.get("late")?,
        taken_next: None,
    })
}

/// `late` counts whole seconds: a difference of `julianday` doubles can fall a hair short, so a run
/// due 95 minutes ago would say 94.
const DUE_COLUMNS: &str = "id, user_id, team_id, name, budget_nanos, spec, next_run_at, \
                           CAST(strftime('%s', next_run_at) AS INTEGER) AS due, \
                           (CAST(strftime('%s', 'now') AS INTEGER) - \
                               CAST(strftime('%s', next_run_at) AS INTEGER)) / 60 AS late";

/// Every schedule due now, each with its next run moved past now, so a run that came due several
/// times while the server was down runs once. Call it in a transaction, and start the runs after
/// it commits: a crash between loses a run rather than starting one twice.
pub fn take_due(conn: &Connection) -> rusqlite::Result<Vec<Due>> {
    let due: Vec<(Due, u8, u16)> = conn
        .prepare_cached(&format!(
            "SELECT {DUE_COLUMNS}, days, minute FROM schedules
             WHERE next_run_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now') ORDER BY next_run_at"
        ))?
        .query_map([], |row| {
            Ok((due_from_row(row)?, row.get("days")?, row.get("minute")?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let now = now(conn)?;
    let mut taken = Vec::with_capacity(due.len());
    for (mut run, days, minute) in due {
        run.taken_next = Some(conn.query_row(
            "UPDATE schedules SET next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', ?2, 'unixepoch')
             WHERE id = ?1 RETURNING next_run_at",
            params![run.id, next_run(days, minute, now)],
            |row| row.get(0),
        )?);
        taken.push(run);
    }
    Ok(taken)
}

/// Schedule `id` of `user`, as Run now starts it: due now.
pub fn due_now(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<Due>> {
    conn.query_row(
        "SELECT id, user_id, team_id, name, budget_nanos, spec,
                strftime('%Y-%m-%dT%H:%M:%fZ', 'now') AS next_run_at,
                CAST(strftime('%s', 'now') AS INTEGER) AS due, 0 AS late
         FROM schedules WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
        due_from_row,
    )
    .optional()
}

/// Puts schedule `id`'s next run back to `due_at`, for a run the server's shutdown refused: it
/// starts at the next start, late. Unless it changed since `take_due` set it to `taken`.
pub fn put_back(conn: &Connection, id: i64, due_at: &str, taken: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE schedules SET next_run_at = ?2 WHERE id = ?1 AND next_run_at = ?3",
        params![id, due_at, taken],
    )?;
    Ok(())
}

/// Seconds until the soonest schedule is due, at most 0 when one is already; `None` with none on.
pub fn next_due_in(conn: &Connection) -> rusqlite::Result<Option<f64>> {
    conn.query_row(
        "SELECT (julianday(next_run_at) - julianday('now')) * 86400.0
         FROM schedules WHERE next_run_at IS NOT NULL ORDER BY next_run_at LIMIT 1",
        [],
        |row| row.get(0),
    )
    .optional()
}

/// Records how schedule `id`'s run went, now. A failure counts toward `MAX_FAILURES` in a row,
/// which switch it off; a start resets the count. True when this failure switched it off.
pub fn record(
    conn: &Connection,
    id: i64,
    outcome: Outcome,
    reason: Option<&str>,
) -> rusqlite::Result<bool> {
    let failed = outcome == Outcome::Failed;
    let off: Option<bool> = conn
        .query_row(
            "UPDATE schedules
             SET last_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), last_outcome = ?2,
                 last_reason = ?3, notified = CASE WHEN ?4 THEN NULL ELSE notified END,
                 failures = CASE WHEN ?4 THEN failures + 1 WHEN ?2 = 'started' THEN 0
                                 ELSE failures END,
                 enabled = enabled AND NOT (?4 AND failures + 1 >= ?5),
                 next_run_at = CASE WHEN ?4 AND failures + 1 >= ?5 THEN NULL
                                    ELSE next_run_at END
             WHERE id = ?1 RETURNING ?4 AND NOT enabled AND failures >= ?5",
            params![id, outcome.as_str(), reason, failed, MAX_FAILURES],
            |row| row.get(0),
        )
        .optional()?;
    Ok(off.unwrap_or(false))
}

/// A failed run not yet told: what the notifications sweep sends.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub id: i64,
    pub name: String,
    pub reason: String,
    /// It switched the schedule off.
    pub switched_off: bool,
    /// Its `last_run_at`, kept in `notified` once told.
    pub at: String,
}

/// `user`'s schedules whose last run failed and wasn't told.
pub fn untold_failures(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Failure>> {
    conn.prepare_cached(
        "SELECT id, name, ifnull(last_reason, ''), NOT enabled AND failures >= ?2, last_run_at
         FROM schedules
         WHERE user_id = ?1 AND last_outcome = 'failed'
           AND notified IS NULL ORDER BY id",
    )?
    .query_map(params![user.0, MAX_FAILURES], |row| {
        Ok(Failure {
            id: row.get(0)?,
            name: row.get(1)?,
            reason: row.get(2)?,
            switched_off: row.get(3)?,
            at: row.get(4)?,
        })
    })?
    .collect()
}

/// Keeps that schedule `id`'s failure at `at` was told.
pub fn told(conn: &Connection, id: i64, at: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE schedules SET notified = ?2 WHERE id = ?1 AND last_run_at = ?2",
        params![id, at],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::{insert_user, owner};

    /// 2026-11-28 00:00 UTC, a Saturday, in seconds since 1970.
    const SATURDAY: i64 = 1_795_824_000;
    const MONDAY: u8 = 1;
    const SATURDAY_BIT: u8 = 1 << 5;
    const SUNDAY_BIT: u8 = 1 << 6;

    fn fields(team: i64) -> Fields {
        Fields {
            name: "Wiki lint".into(),
            team,
            days: EVERY_DAY,
            minute: 2 * 60,
            budget: UsdNanos::from_nanos(1_000_000_000).unwrap(),
            enabled: true,
            spec: Spec {
                text: "Lint the team wiki.".into(),
                memory: true,
                ..Default::default()
            },
        }
    }

    #[test]
    fn the_next_run_is_the_first_set_day_and_minute_after_now() {
        // The calendar this file's arithmetic stands on.
        assert_eq!(weekday(SATURDAY / SECONDS_A_DAY), 5);
        assert_eq!(weekday(0), 3, "1 January 1970 was a Thursday");
        assert_eq!(civil(SATURDAY / SECONDS_A_DAY), (2026, 11, 28));
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(SATURDAY / SECONDS_A_DAY + 34), (2027, 1, 1));
        let two = 2 * 3600;
        // Every day: later today, else tomorrow.
        assert_eq!(next_run(EVERY_DAY, 120, SATURDAY), SATURDAY + two);
        assert_eq!(
            next_run(EVERY_DAY, 120, SATURDAY + two),
            SATURDAY + SECONDS_A_DAY + two
        );
        // Mondays, from a Saturday: two days on.
        assert_eq!(
            next_run(MONDAY, 120, SATURDAY),
            SATURDAY + 2 * SECONDS_A_DAY + two
        );
        // Saturdays, just after this one's: a week on.
        assert_eq!(
            next_run(SATURDAY_BIT, 120, SATURDAY + two + 1),
            SATURDAY + 7 * SECONDS_A_DAY + two
        );
        // Weekends, late on Saturday: Sunday.
        let weekend = SATURDAY_BIT | SUNDAY_BIT;
        assert_eq!(next_run(weekend, 0, SATURDAY + 1), SATURDAY + SECONDS_A_DAY);
        // The last minute of the day.
        assert_eq!(next_run(EVERY_DAY, 1439, SATURDAY), SATURDAY + 1439 * 60);
    }

    #[test]
    fn a_runs_first_line_and_title_name_the_schedule_and_the_day() {
        let due = SATURDAY + 2 * 3600;
        assert_eq!(
            run_line("Wiki lint", due, 0),
            "Scheduled run: Wiki lint, Saturday 28 November, 02:00 UTC."
        );
        assert_eq!(
            run_line("Wiki lint", due + 5 * 60, 95),
            "Scheduled run: Wiki lint, Saturday 28 November, 02:05 UTC, 95 min late."
        );
        assert_eq!(run_title("Wiki lint", due), "Wiki lint, 28 Nov");
        // Its longest name and message fit in a chat's message.
        let longest = run_line(&"n".repeat(MAX_NAME_CHARS), due, 99_999);
        assert!(longest.chars().count() + 2 + MAX_MESSAGE_CHARS <= crate::chat::MAX_USER_CHARS);
    }

    #[test]
    fn a_save_checks_the_days_the_minute_the_budget_and_the_message() {
        let good = fields(1);
        assert_eq!(check(&good), Ok(()));
        let bad = |change: fn(&mut Fields)| {
            let mut fields = good.clone();
            change(&mut fields);
            check(&fields).unwrap_err()
        };
        assert!(bad(|f| f.days = 0).contains("days"));
        assert!(bad(|f| f.days = 128).contains("days"));
        assert!(bad(|f| f.minute = 1440).contains("minute"));
        assert!(bad(|f| f.budget = UsdNanos::ZERO).contains("budget"));
        assert!(bad(|f| f.spec.text = " \n".into()).contains("blank"));
        assert!(bad(|f| f.spec.text = "x".repeat(MAX_MESSAGE_CHARS + 1)).contains("19500"));
        assert_eq!(check_name("  Wiki lint "), Ok("Wiki lint".into()));
        assert!(check_name(" ").is_err());
        assert!(check_name(&"é".repeat(MAX_NAME_CHARS)).is_ok());
        assert!(check_name(&"é".repeat(MAX_NAME_CHARS + 1)).is_err());
    }

    /// The saved request becomes a `NewSession` whatever it holds: every field `Spec` writes is
    /// one `NewSession` takes (it refuses unknown ones), so renaming one there fails here first.
    #[test]
    fn a_saved_request_is_a_new_session_request() {
        let spec = Spec {
            text: "go".into(),
            model: Some("vendor/model".into()),
            provider: Some("openrouter".into()),
            model_machine_id: Some(3),
            effort: Some(Effort::High),
            max_output_tokens: Some(1000),
            memory: false,
            folders: vec!["/repo".into()],
            machine_id: Some(4),
            autopilot: true,
        };
        let mut json = serde_json::to_value(&spec).unwrap();
        json["team_id"] = 7.into();
        let parsed: NewSession = serde_json::from_value(json).unwrap();
        let made = spec.clone().into_new_session(7, "go".into());
        assert_eq!(
            serde_json::to_value(parsed_fields(&parsed)).unwrap(),
            serde_json::to_value(parsed_fields(&made)).unwrap()
        );
        // And an old saved request with a field since dropped still reads.
        let old: Spec = serde_json::from_str(r#"{"text":"go","gone":1}"#).unwrap();
        assert!(old.memory, "memory defaults to on");
    }

    /// `NewSession`'s fields, which it doesn't serialize itself.
    fn parsed_fields(new: &NewSession) -> serde_json::Value {
        serde_json::json!([
            new.text,
            new.files.len(),
            new.model,
            new.memory,
            new.provider,
            new.model_machine_id,
            new.effort,
            new.max_output_tokens,
            new.folders,
            new.machine_id,
            new.team_id,
            new.autopilot
        ])
    }

    #[tokio::test]
    async fn schedules_are_saved_listed_changed_and_deleted_by_their_account_alone() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let team = owner(conn, ann).team.id;
            let saved = insert(conn, ann, &fields(team))?.unwrap();
            assert_eq!(saved.name, "Wiki lint");
            assert!(
                saved
                    .next_run_at
                    .as_deref()
                    .unwrap()
                    .ends_with("T02:00:00.000Z")
            );
            assert_eq!(saved.last_session_id, None);
            assert_eq!(list(conn, ann)?, std::slice::from_ref(&saved));
            assert!(list(conn, bob)?.is_empty());
            assert_eq!(get(conn, bob, saved.id)?, None);
            assert_eq!(update(conn, bob, saved.id, &fields(team))?, None);
            assert!(!delete(conn, bob, saved.id)?);

            let mut off = fields(team);
            off.enabled = false;
            off.minute = 3 * 60;
            let changed = update(conn, ann, saved.id, &off)?.unwrap();
            assert_eq!(
                (changed.enabled, changed.next_run_at, changed.minute),
                (false, None, 180)
            );
            assert!(!switch_off(conn, bob, saved.id)?);
            assert!(switch_off(conn, ann, saved.id)?);

            for _ in 1..MAX_SCHEDULES {
                insert(conn, ann, &fields(team))?.unwrap();
            }
            assert!(
                insert(conn, ann, &fields(team))?.is_none(),
                "20 is the most"
            );
            assert!(delete(conn, ann, saved.id)?);
            assert!(insert(conn, ann, &fields(team))?.is_some());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_run_due_n_minutes_ago_is_n_minutes_late_even_read_in_the_same_millisecond() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            // One statement reads one 'now', so the due time and the reading share a millisecond.
            let sql = format!(
                "SELECT late FROM (SELECT {DUE_COLUMNS} FROM (SELECT 0 AS id, 0 AS user_id,
                     0 AS team_id, '' AS name, 0 AS budget_nanos, '' AS spec,
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-' || ?1 || ' minutes') AS next_run_at))"
            );
            for minutes in 0..=1440_i64 {
                let late: i64 = conn.query_row(&sql, [minutes], |row| row.get(0))?;
                assert_eq!(late, minutes);
            }
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_due_schedule_is_taken_once_and_three_failures_switch_it_off() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let team = owner(conn, ann).team.id;
            let id = insert(conn, ann, &fields(team))?.unwrap().id;
            assert!(take_due(conn)?.is_empty());
            // Due three days ago: one run, 3 days late, and its next run is after now.
            conn.execute(
                "UPDATE schedules SET next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-3 days')",
                [],
            )?;
            let due = take_due(conn)?;
            assert_eq!(due.len(), 1);
            assert_eq!((due[0].id, due[0].late_minutes / 60), (id, 72));
            assert!(take_due(conn)?.is_empty(), "taken once");
            let next = next_due_in(conn)?.unwrap();
            assert!(next > 0.0 && next <= 86_400.0, "{next}");
            // A run the shutdown refused goes back, and is due again.
            let taken = due[0].taken_next.clone().unwrap();
            let mut edited = fields(team);
            edited.minute = 3 * 60;
            update(conn, ann, id, &edited)?;
            put_back(conn, id, &due[0].due_at, &taken)?;
            assert!(take_due(conn)?.is_empty(), "an edit since stays");
            update(conn, ann, id, &fields(team))?;
            let due = take_due(conn);
            assert!(due?.is_empty());
            conn.execute(
                "UPDATE schedules SET next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 minutes')",
                [],
            )?;
            let due = take_due(conn)?;
            put_back(conn, id, &due[0].due_at, due[0].taken_next.as_deref().unwrap())?;
            assert_eq!(take_due(conn)?.len(), 1, "back, and due again");
            // A saved request that no longer reads fails its own run, not the others'.
            conn.execute(
                "UPDATE schedules SET spec = json_set(spec, '$.effort', 'unheard-of'),
                     next_run_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 minutes')",
                [],
            )?;
            let due = take_due(conn)?;
            assert!(due[0].spec.as_ref().unwrap_err().contains("no longer reads"));
            update(conn, ann, id, &fields(team))?;

            assert!(!record(conn, id, Outcome::Failed, Some("no key"))?);
            assert!(!record(conn, id, Outcome::Failed, Some("no key"))?);
            // A start between resets the count.
            assert!(!record(conn, id, Outcome::Started, None)?);
            assert!(!record(conn, id, Outcome::Failed, Some("no key"))?);
            assert!(!record(conn, id, Outcome::Skipped, Some("still going"))?);
            assert!(!record(conn, id, Outcome::Failed, Some("no key"))?);
            let failures = untold_failures(conn, ann)?;
            assert_eq!(failures.len(), 1);
            assert!(!failures[0].switched_off);
            told(conn, id, &failures[0].at)?;
            assert!(untold_failures(conn, ann)?.is_empty(), "told once");
            assert!(record(conn, id, Outcome::Failed, Some("the machine is offline"))?);
            let schedule = get(conn, ann, id)?.unwrap();
            assert_eq!((schedule.enabled, schedule.next_run_at), (false, None));
            assert_eq!(schedule.last_outcome, Some(Outcome::Failed));
            assert_eq!(schedule.last_reason.as_deref(), Some("the machine is offline"));
            let failures = untold_failures(conn, ann)?;
            assert!(failures[0].switched_off);
            // Switched on again, it starts with no failures.
            let again = update(conn, ann, id, &fields(team))?.unwrap();
            assert!(again.enabled);
            assert!(!record(conn, id, Outcome::Failed, Some("no key"))?);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_runs_chat_names_its_schedule_and_outlives_it() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let owner = owner(conn, ann);
            let id = insert(conn, ann, &fields(owner.team.id))?.unwrap().id;
            let chat = crate::sessions::create(
                conn,
                owner,
                "run",
                "vendor/model",
                &Default::default(),
                "openrouter",
                Default::default(),
            )?
            .id;
            conn.execute(
                "UPDATE chat_sessions SET schedule_id = ?2 WHERE id = ?1",
                params![chat, id],
            )?;
            assert_eq!(get(conn, ann, id)?.unwrap().last_session_id, Some(chat));
            assert!(delete(conn, ann, id)?);
            let left: Option<i64> = conn.query_row(
                "SELECT schedule_id FROM chat_sessions WHERE id = ?1",
                [chat],
                |row| row.get(0),
            )?;
            assert_eq!(left, None);
            Ok(())
        })
        .await
        .unwrap();
    }
}
