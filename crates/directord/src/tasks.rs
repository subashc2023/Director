//! Each agent's task list (`plans/team-view.md`, Part 4): the live state of a job, which the user
//! and the agent that hired it watch. One list per chat (`chat_sessions.tasks`, a JSON array),
//! which `tasks_update` replaces whole, as Claude Code's TodoWrite does; its history is the tool
//! calls in the transcript. It is Director's own bookkeeping, so the tool is a daemon tool with the
//! default policy, never sent to the sentinel or asked about (`chat::calls::tool_calls::gate`).
//!
//! The list isn't counted in the account's stored bytes (`storage`): at most `MAX_TASKS` tasks of
//! `MAX_TITLE_CHARS` and `MAX_NOTE_CHARS` characters is about 12 KB a chat.

use director_machine::Outcome;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::sessions;

/// Most tasks in a list.
pub const MAX_TASKS: usize = 30;
/// Longest task title, and longest note, in characters.
pub const MAX_TITLE_CHARS: usize = 100;
pub const MAX_NOTE_CHARS: usize = 300;

/// Where a task stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Working,
    Done,
    /// Not going to be done: it no longer counts toward the list's progress.
    Dropped,
}

impl TaskStatus {
    fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Working => "working",
            TaskStatus::Done => "done",
            TaskStatus::Dropped => "dropped",
        }
    }
}

/// One step of an agent's job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// What the step is: 1 to `MAX_TITLE_CHARS` characters.
    pub title: String,
    pub status: TaskStatus,
    /// The agent doing it, when it was handed out: one below the agent whose list this is.
    #[serde(default)]
    pub agent: Option<i64>,
    /// A line of detail, at most `MAX_NOTE_CHARS` characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// `tasks` as `tasks_update` takes them: at most `MAX_TASKS`, each title and note trimmed, a title
/// not blank and at most `MAX_TITLE_CHARS` characters, a note (blank is none) at most
/// `MAX_NOTE_CHARS`. The error is for the model.
pub fn check(tasks: Vec<Task>) -> Result<Vec<Task>, String> {
    if tasks.len() > MAX_TASKS {
        return Err(format!(
            "at most {MAX_TASKS} tasks, and this is {}: merge steps, or drop the done ones",
            tasks.len()
        ));
    }
    tasks
        .into_iter()
        .enumerate()
        .map(|(index, task)| {
            let (n, title) = (index + 1, task.title.trim());
            if title.is_empty() {
                return Err(format!("task {n}: the title is blank"));
            }
            if title.chars().count() > MAX_TITLE_CHARS {
                return Err(format!(
                    "task {n}: the title is at most {MAX_TITLE_CHARS} characters"
                ));
            }
            let note = task
                .note
                .as_deref()
                .map(str::trim)
                .filter(|note| !note.is_empty());
            if note.is_some_and(|note| note.chars().count() > MAX_NOTE_CHARS) {
                return Err(format!(
                    "task {n}: the note is at most {MAX_NOTE_CHARS} characters"
                ));
            }
            Ok(Task {
                title: title.to_owned(),
                note: note.map(str::to_owned),
                ..task
            })
        })
        .collect()
}

/// Stores `tasks` (`check`ed) as session `session`'s list, replacing it, once every agent they
/// name is one below it, and answers `saved`. An agent that isn't is an error result and changes
/// nothing. Call it in the transaction that stores the call's result.
pub fn update(conn: &Connection, session: i64, tasks: &[Task]) -> rusqlite::Result<Outcome> {
    let below = sessions::tree(conn, session)?;
    let elsewhere = tasks
        .iter()
        .filter_map(|task| task.agent)
        .find(|agent| *agent == session || !below.contains(agent));
    if let Some(agent) = elsewhere {
        return Ok(Outcome::error(format!(
            "agent {agent} doesn't work below you; agents_overview lists the ones that do"
        )));
    }
    // An empty list is none stored, which the column's CHECK allows.
    let json = (!tasks.is_empty())
        .then(|| serde_json::to_string(tasks).expect("a task list is plain strings and numbers"));
    conn.execute(
        "UPDATE chat_sessions SET tasks = ?2 WHERE id = ?1",
        params![session, json],
    )?;
    Ok(Outcome::ok(saved(tasks)))
}

/// A task list as `chat_sessions.tasks` stores it (`None`: none); a stored value that doesn't
/// parse is an error, not an empty list.
pub fn parse_stored(stored: Option<String>) -> rusqlite::Result<Vec<Task>> {
    stored.map_or(Ok(Vec::new()), |json| {
        serde_json::from_str(&json)
            .map_err(|err| crate::db::column_error(0, rusqlite::types::Type::Text, err))
    })
}

/// Session `session`'s task list.
pub fn load(conn: &Connection, session: i64) -> rusqlite::Result<Vec<Task>> {
    let stored = conn.query_row(
        "SELECT tasks FROM chat_sessions WHERE id = ?1",
        [session],
        |row| row.get(0),
    )?;
    parse_stored(stored)
}

/// How many tasks are done, of those not dropped.
fn counts(tasks: &[Task]) -> (usize, usize) {
    let status = |wanted: TaskStatus| tasks.iter().filter(|task| task.status == wanted).count();
    (
        status(TaskStatus::Done),
        tasks.len() - status(TaskStatus::Dropped),
    )
}

/// The titles of the tasks being worked on, joined, or `None` when none is.
fn working(tasks: &[Task]) -> Option<String> {
    let titles: Vec<&str> = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Working)
        .map(|task| task.title.as_str())
        .collect();
    (!titles.is_empty()).then(|| titles.join("; "))
}

/// What `tasks_update` answers: "Saved: 2 of 5 done; working on: Add the API route."
fn saved(tasks: &[Task]) -> String {
    if tasks.is_empty() {
        return "Saved: no tasks.".to_owned();
    }
    let (done, total) = counts(tasks);
    let now = working(tasks).map_or_else(String::new, |titles| format!("; working on: {titles}"));
    format!("Saved: {done} of {total} done{now}.")
}

/// A list's progress for the agent that hired its owner (`agents_overview`): "3/7; now: Add the
/// API route", the tasks done of those not dropped and the ones being worked on; `None` for an
/// empty list.
pub fn progress(tasks: &[Task]) -> Option<String> {
    if tasks.is_empty() {
        return None;
    }
    let (done, total) = counts(tasks);
    let now = working(tasks).map_or_else(String::new, |titles| format!("; now: {titles}"));
    Some(format!("{done}/{total}{now}"))
}

/// A list as the chat's part tells it at a checkpoint (`context::ChatContext::set_tasks`): a task a
/// line, with its agent and note; `None` for an empty list.
pub fn told(tasks: &[Task]) -> Option<String> {
    if tasks.is_empty() {
        return None;
    }
    let lines: Vec<String> = tasks
        .iter()
        .map(|task| {
            let agent = task
                .agent
                .map_or_else(String::new, |agent| format!(" (agent #{agent})"));
            let note = task
                .note
                .as_ref()
                .map_or_else(String::new, |note| format!(": {note}"));
            format!("- [{}] {}{agent}{note}", task.status.as_str(), task.title)
        })
        .collect();
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(title: &str, status: TaskStatus) -> Task {
        Task {
            title: title.to_owned(),
            status,
            agent: None,
            note: None,
        }
    }

    /// Sizes and blanks are checked, and a title and note are kept trimmed.
    #[test]
    fn a_list_is_checked_for_its_size_titles_and_notes_and_kept_trimmed() {
        let long = |n: usize| "é".repeat(n);
        let checked = |tasks: Vec<Task>| check(tasks);
        let many: Vec<Task> = (0..MAX_TASKS + 1)
            .map(|i| task(&format!("step {i}"), TaskStatus::Pending))
            .collect();
        assert!(checked(many[..MAX_TASKS].to_vec()).is_ok());
        assert!(checked(many).unwrap_err().contains("at most 30 tasks"));
        assert!(checked(Vec::new()).unwrap().is_empty());

        let blank = checked(vec![
            task("fine", TaskStatus::Done),
            task(" \n", TaskStatus::Done),
        ]);
        assert_eq!(blank.unwrap_err(), "task 2: the title is blank");
        assert!(checked(vec![task(&long(MAX_TITLE_CHARS), TaskStatus::Done)]).is_ok());
        let too_long = checked(vec![task(&long(MAX_TITLE_CHARS + 1), TaskStatus::Done)]);
        assert!(too_long.unwrap_err().contains("title is at most 100"));
        let noted = |note: String| Task {
            note: Some(note),
            ..task("a", TaskStatus::Working)
        };
        assert!(checked(vec![noted(long(MAX_NOTE_CHARS))]).is_ok());
        let too_long = checked(vec![noted(long(MAX_NOTE_CHARS + 1))]);
        assert!(too_long.unwrap_err().contains("note is at most 300"));

        let kept = checked(vec![Task {
            note: Some("  waiting on the schema \n".into()),
            ..task("  Add the route  ", TaskStatus::Working)
        }])
        .unwrap();
        assert_eq!(kept[0].title, "Add the route");
        assert_eq!(kept[0].note.as_deref(), Some("waiting on the schema"));
        // A blank note is none.
        let blank = checked(vec![noted("  ".into())]).unwrap();
        assert_eq!(blank[0].note, None);
    }

    #[test]
    fn progress_counts_done_of_those_not_dropped_and_names_the_working() {
        let tasks = vec![
            task("Write the schema", TaskStatus::Done),
            task("Add the API route", TaskStatus::Working),
            task("Add the page", TaskStatus::Working),
            task("Polish", TaskStatus::Dropped),
            task("Ship", TaskStatus::Pending),
        ];
        assert_eq!(
            progress(&tasks).as_deref(),
            Some("1/4; now: Add the API route; Add the page")
        );
        assert_eq!(
            saved(&tasks),
            "Saved: 1 of 4 done; working on: Add the API route; Add the page."
        );
        let idle = vec![task("a", TaskStatus::Done), task("b", TaskStatus::Pending)];
        assert_eq!(progress(&idle).as_deref(), Some("1/2"));
        assert_eq!(saved(&idle), "Saved: 1 of 2 done.");
        assert_eq!(
            (progress(&[]), saved(&[]).as_str()),
            (None, "Saved: no tasks.")
        );
    }

    #[test]
    fn a_list_is_told_a_task_a_line() {
        let tasks = vec![
            Task {
                agent: Some(12),
                note: Some("waiting on the schema".into()),
                ..task("Add the API route", TaskStatus::Working)
            },
            task("Ship", TaskStatus::Pending),
        ];
        assert_eq!(
            told(&tasks).as_deref(),
            Some(
                "- [working] Add the API route (agent #12): waiting on the schema\n- [pending] Ship"
            )
        );
        assert_eq!(told(&[]), None);
    }
}
