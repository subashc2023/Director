//! Short labels for long user messages (`plans/summaries.md`): the rail previews them, and a new
//! chat's title is its first message's. A free model writes each one; `Chat::run_summaries` makes
//! the calls. This file holds the parts with no `Chat` in them.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::auth::UserId;
use crate::providers::{self, ProviderDef};
use crate::sessions;
use crate::teams::{self, Team};

/// Longest label, in characters; a message no longer than this is its own label.
pub const LABEL_MAX_CHARS: usize = 60;

/// The models the summarizer tries, in order, when `DIRECTOR_SUMMARY_MODEL` is unset or empty.
/// Gemma comes first: on the live messages, Nemotron did what one asked and titled long lists of
/// steps by one of their steps, whatever the prompt said.
const DEFAULT_MODELS: &[&str] = &[
    "google/gemma-4-26b-a4b-it:free",
    "nvidia/nemotron-3.5-lightning:free",
];

/// Calls for one message that may fail before it keeps its first words for good.
pub const MAX_ATTEMPTS: i64 = 3;

/// What turns the summarizer off in `DIRECTOR_SUMMARY_MODEL`.
const OFF: &str = "off";

/// What ends an OpenRouter model id whose variant is free: OpenRouter prices every one at zero.
const FREE_SUFFIX: &str = ":free";

/// What names an Ollama model in `DIRECTOR_SUMMARY_MODEL`, before its id.
const OLLAMA_PREFIX: &str = "ollama:";

/// A model the summarizer may call, from `DIRECTOR_SUMMARY_MODEL` or the default list.
pub struct SummaryModel {
    pub provider: &'static ProviderDef,
    pub model: String,
}

impl SummaryModel {
    /// `provider:model`, as `summaries.model` stores it.
    pub fn name(&self) -> String {
        format!("{}:{}", self.provider.id, self.model)
    }
}

/// `DIRECTOR_SUMMARY_MODEL`: comma-separated OpenRouter `:free` ids or `ollama:<model>`, tried in
/// order; empty for the default list. `None` for `off`. An error for a paid OpenRouter model or an
/// id that isn't valid, so the summarizer can never spend money.
pub fn parse_models(raw: &str) -> Result<Option<Vec<SummaryModel>>, String> {
    let raw = raw.trim();
    if raw == OFF {
        return Ok(None);
    }
    let names: Vec<&str> = match raw {
        "" => DEFAULT_MODELS.to_vec(),
        _ => raw.split(',').map(str::trim).collect(),
    };
    let mut models = Vec::new();
    for name in names {
        let (provider, model) = match name.strip_prefix(OLLAMA_PREFIX) {
            Some(model) => ("ollama", model),
            None => (providers::DEFAULT_PROVIDER, name),
        };
        let provider = providers::find(provider).expect("registered");
        providers::check_model(provider, model)
            .map_err(|why| format!("DIRECTOR_SUMMARY_MODEL: {why}"))?;
        if provider.id == providers::DEFAULT_PROVIDER && !model.ends_with(FREE_SUFFIX) {
            return Err(format!(
                "DIRECTOR_SUMMARY_MODEL: {model} isn't a free model; the summarizer takes only \
                 OpenRouter ids ending in :free, or ollama:<model>"
            ));
        }
        models.push(SummaryModel {
            provider,
            model: model.to_owned(),
        });
    }
    Ok(Some(models))
}

/// `text` with each run of whitespace made one space, and none at either end.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `text` is too long to be its own label: over `LABEL_MAX_CHARS` characters once its
/// whitespace is collapsed.
pub fn needs_summary(text: &str) -> bool {
    collapsed(text).chars().count() > LABEL_MAX_CHARS
}

/// Characters a label may come wrapped in, which it loses: quotes, and markdown's emphasis.
const WRAPPERS: &[(char, char)] = &[
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
    ('“', '”'),
    ('‘', '’'),
    ('«', '»'),
    ('*', '*'),
    ('_', '_'),
];

/// A model's reply as a label: its first non-blank line, without a markdown heading's `#`s,
/// wrapping quotes or emphasis, or a final period, control characters removed, cut to
/// `LABEL_MAX_CHARS` characters at a word (`cut`). `None` when nothing is left.
pub fn label(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line: String = line
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    let mut label = collapsed(line.trim_start_matches('#'));
    loop {
        let unwrapped = WRAPPERS.iter().find_map(|&(open, close)| {
            let inner = label.strip_prefix(open)?.strip_suffix(close)?;
            Some(inner.trim().to_owned())
        });
        match unwrapped {
            Some(inner) => label = inner,
            None => break,
        }
    }
    if label.ends_with('.') && !label.ends_with("..") {
        label.pop();
    }
    let label = cut(&label, LABEL_MAX_CHARS);
    (!label.is_empty()).then(|| label.to_owned())
}

/// `text` in at most `max` characters: when it's longer, cut before the word the limit falls in,
/// unless it's all one word, and without a space or a `,`, `;` or `:` left at the end.
fn cut(text: &str, max: usize) -> &str {
    let kept = match text.char_indices().nth(max) {
        None => text,
        Some((end, next)) if next.is_whitespace() => &text[..end],
        Some((end, _)) => match text[..end].rfind(char::is_whitespace) {
            Some(space) => &text[..space],
            None => &text[..end],
        },
    };
    kept.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'))
}

/// A message waiting for its label (`next_waiting`).
#[derive(Debug)]
pub struct Waiting {
    pub entry: i64,
    pub session: i64,
    pub text: String,
    pub team_id: i64,
    /// The team whose keys pay, as the session's account may use it; `None` once it may not.
    pub team: Option<Team>,
}

/// The newest message a user typed (a user entry no other agent sent) that needs a label and is
/// due: never tried, or failed fewer than `MAX_ATTEMPTS` times and past its `retry_at`. Messages
/// of the teams in `skip` are passed over, and so are chats with no account or team.
pub fn next_waiting(conn: &Connection, skip: &HashSet<i64>) -> rusqlite::Result<Option<Waiting>> {
    let mut statement = conn.prepare(
        "SELECT e.id, e.session_id, e.text, s.team_id, s.user_id
         FROM chat_entries e
         JOIN chat_sessions s ON s.id = e.session_id
         LEFT JOIN summaries m ON m.entry_id = e.id
         WHERE e.kind = 'user' AND e.from_session_id IS NULL AND length(e.text) > ?1
           AND s.team_id IS NOT NULL AND s.user_id IS NOT NULL
           AND (m.entry_id IS NULL
                OR (m.retry_at IS NOT NULL
                    AND m.retry_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now')))
         ORDER BY e.id DESC",
    )?;
    let mut rows = statement.query([LABEL_MAX_CHARS as i64])?;
    while let Some(row) = rows.next()? {
        let (team_id, text): (i64, String) = (row.get(3)?, row.get(2)?);
        if skip.contains(&team_id) || !needs_summary(&text) {
            continue;
        }
        let user = UserId(row.get(4)?);
        return Ok(Some(Waiting {
            entry: row.get(0)?,
            session: row.get(1)?,
            text,
            team_id,
            team: teams::usable(conn, user, team_id)?,
        }));
    }
    Ok(None)
}

/// Seconds until the soonest failed message of a team not in `skip` is due again; `None` when
/// none waits.
pub fn next_retry_in(conn: &Connection, skip: &HashSet<i64>) -> rusqlite::Result<Option<f64>> {
    let skip = serde_json::to_string(skip).expect("ids serialize");
    conn.query_row(
        "SELECT (julianday(min(m.retry_at)) - julianday('now')) * 86400.0 FROM summaries m
         JOIN chat_entries e ON e.id = m.entry_id
         JOIN chat_sessions s ON s.id = e.session_id
         WHERE m.retry_at IS NOT NULL
           AND s.team_id NOT IN (SELECT value FROM json_each(?1))",
        [skip],
        |row| row.get(0),
    )
}

/// How a call for a message's label ended, for `store`.
pub enum Outcome<'a> {
    Labeled {
        label: &'a str,
        /// `provider:model`.
        model: &'a str,
    },
    /// Every model failed in a way that counts: tried again after `retry_in`, unless that was
    /// the message's `MAX_ATTEMPTS`th failure.
    Failed {
        model: &'a str,
        error: &'a str,
        retry_in: Duration,
    },
}

/// Stores a label, or a failure with when to try again. A label of a chat's first message also
/// becomes its title, while that is still what `sessions::title_from` made of the message: not a
/// chat renamed, started with files alone, run by a schedule or hired. `updated_at` stays, as
/// `sessions::rename` leaves it. Whether the title changed. Call it in a transaction.
pub fn store(conn: &Connection, entry: i64, outcome: &Outcome) -> rusqlite::Result<bool> {
    let attempts: i64 = conn
        .query_row(
            "SELECT attempts FROM summaries WHERE entry_id = ?1",
            [entry],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0)
        + 1;
    let (summary, model, error, retry) = match *outcome {
        Outcome::Labeled { label, model } => (Some(label), model, None, None),
        Outcome::Failed {
            model,
            error,
            retry_in,
        } => {
            let retry = (attempts < MAX_ATTEMPTS)
                .then(|| format!("+{:.3} seconds", retry_in.as_secs_f64()));
            (None, model, Some(error), retry)
        }
    };
    conn.execute(
        "INSERT INTO summaries (entry_id, summary, model, attempts, error, retry_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5,
                 CASE WHEN ?6 IS NULL THEN NULL
                      ELSE strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?6) END,
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT (entry_id) DO UPDATE SET
             summary = excluded.summary, model = excluded.model, attempts = excluded.attempts,
             error = excluded.error, retry_at = excluded.retry_at,
             updated_at = excluded.updated_at",
        params![entry, summary, model, attempts, error, retry],
    )?;
    let Some(label) = summary else {
        return Ok(false);
    };
    let first: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT s.id, s.title, e.text FROM chat_entries e
             JOIN chat_sessions s ON s.id = e.session_id
             WHERE e.id = ?1 AND s.schedule_id IS NULL AND s.parent_id IS NULL
               AND e.id = (SELECT min(id) FROM chat_entries
                           WHERE session_id = s.id AND kind = 'user')",
            [entry],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match first {
        Some((session, title, text)) if title == sessions::title_from(&text) => {
            conn.execute(
                "UPDATE chat_sessions SET title = ?2 WHERE id = ?1",
                params![session, label],
            )?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The labels of session `session`'s messages, by entry id.
pub fn of_session(conn: &Connection, session: i64) -> rusqlite::Result<BTreeMap<i64, String>> {
    conn.prepare(
        "SELECT m.entry_id, m.summary FROM summaries m
         JOIN chat_entries e ON e.id = m.entry_id
         WHERE e.session_id = ?1 AND m.summary IS NOT NULL",
    )?
    .query_map([session], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(raw: &str) -> Result<Option<Vec<String>>, String> {
        parse_models(raw)
            .map(|models| models.map(|models| models.iter().map(SummaryModel::name).collect()))
    }

    #[test]
    fn the_setting_names_free_models_ollama_or_off() {
        assert_eq!(
            names("").unwrap().unwrap(),
            [
                "openrouter:google/gemma-4-26b-a4b-it:free",
                "openrouter:nvidia/nemotron-3.5-lightning:free"
            ]
        );
        assert_eq!(names(" off ").unwrap(), None);
        assert_eq!(
            names("liquid/lfm-3-1.7b:free, ollama:gemma4:4b")
                .unwrap()
                .unwrap(),
            ["openrouter:liquid/lfm-3-1.7b:free", "ollama:gemma4:4b"]
        );
        for paid in ["anthropic/claude-haiku-5.5", "openrouter/free", "a/free"] {
            let err = names(paid).unwrap_err();
            assert!(err.contains("isn't a free model"), "{paid}: {err}");
        }
        for bad in ["nemotron:free", "a/b:free,", "ollama:", "ollama:a b"] {
            assert!(names(bad).is_err(), "{bad} was taken");
        }
    }

    #[test]
    fn a_message_needs_a_summary_past_60_characters_of_collapsed_text() {
        assert!(!needs_summary(&"a".repeat(60)));
        assert!(needs_summary(&"a".repeat(61)));
        // Whitespace runs count as one space, and the ends not at all.
        let spaced = format!("  {}\n\n\t{}  ", "a".repeat(30), "b".repeat(29));
        assert!(!needs_summary(&spaced));
        // Characters, not bytes.
        assert!(!needs_summary(&"é".repeat(60)));
    }

    #[test]
    fn a_reply_becomes_a_clean_label() {
        let cases = [
            (
                "Fixing the login redirect",
                Some("Fixing the login redirect"),
            ),
            (
                "\"Fixing the login redirect.\"",
                Some("Fixing the login redirect"),
            ),
            ("**`Plan a trip`**", Some("Plan a trip")),
            ("“Résumé tips”", Some("Résumé tips")),
            ("# Weekly report\nmore text", Some("Weekly report")),
            ("\n\n  Two  spaces\there  \n", Some("Two spaces here")),
            ("Wait for it...", Some("Wait for it...")),
            ("bell\u{7} and\u{1b} escape", Some("bell and escape")),
            ("'90s music", Some("'90s music")),
            ("", None),
            ("  \n\"\"\n", None),
            (".", None),
        ];
        for (reply, want) in cases {
            assert_eq!(label(reply).as_deref(), want, "{reply:?}");
        }
    }

    #[test]
    fn a_long_label_is_cut_at_a_word_or_a_character_boundary() {
        let long = "word ".repeat(20);
        let cut = label(&long).unwrap();
        assert_eq!(cut, "word ".repeat(12).trim_end());
        // A model that echoed the message's first sentence (seen live).
        let echoed =
            "Update director-machine on this machine (fedora) to the server's current build";
        assert_eq!(
            label(echoed).unwrap(),
            "Update director-machine on this machine (fedora) to the"
        );
        let comma = format!("{}, and more words after it", "a".repeat(58));
        assert_eq!(label(&comma).unwrap(), "a".repeat(58));
        let one_word = "x".repeat(70);
        assert_eq!(label(&one_word).unwrap(), "x".repeat(60));
        let emoji = "🎉".repeat(70);
        assert_eq!(label(&emoji).unwrap(), "🎉".repeat(60));
        let mixed = format!("{}é🎉", "a".repeat(59));
        assert_eq!(label(&mixed).unwrap(), format!("{}é", "a".repeat(59)));
    }
}
