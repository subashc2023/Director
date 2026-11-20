//! The Director's notes (`plans/director-chats.md`): a few short pages it keeps across every chat
//! with it, as current agents keep AGENTS.md, SOUL.md and the like. They are pages of the account's
//! personal team's wiki under `notes/`, so they have its revisions, editor and search; the `notes`
//! toolset reaches them from a chat in any team, and every chat with the Director is told them
//! (`context::ChatContext::set_notes`), in its prompt's account part (`context::system_parts`),
//! which a hire and a Claude Code or Codex worker get too, with the notes `told` gives them. The
//! web app's Prompt tab edits them (`GET /api/prompt`).

use director_machine::Outcome;
use director_machine::file_tools;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::sessions::Role;
use crate::storage;
use crate::wiki::{self, Author, Page};

/// Where the notes are in the personal team's wiki: page `notes/<name>` is one.
pub const PREFIX: &str = "notes/";
/// Longest note the `notes` tools write, in characters: a longer one is refused, so the Director
/// condenses. A longer page a person wrote is cut there when a chat is told it.
pub const MAX_NOTE_CHARS: usize = 6_000;

/// One of the notes, by its name in the `notes` tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum Note {
    /// The user's standing instructions.
    Agents,
    /// Who the Director is: tone, values, boundaries.
    Soul,
    /// What it has learned about the user.
    User,
    /// The user's machines, folders, accounts, services and conventions.
    Environment,
    /// Decisions, lessons and facts worth keeping.
    Memory,
}

impl Note {
    pub const ALL: [Note; 5] = [
        Note::Agents,
        Note::Soul,
        Note::User,
        Note::Environment,
        Note::Memory,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Note::Agents => "agents",
            Note::Soul => "soul",
            Note::User => "user",
            Note::Environment => "environment",
            Note::Memory => "memory",
        }
    }

    fn parse(name: &str) -> Option<Note> {
        Note::ALL.into_iter().find(|note| note.name() == name)
    }

    /// Its page in the personal team's wiki.
    pub fn path(self) -> String {
        format!("{PREFIX}{}", self.name())
    }

    /// The user's own: the Director's change to it asks the user first, whatever its policy.
    pub fn the_users(self) -> bool {
        matches!(self, Note::Agents | Note::Soul)
    }
}

/// Whether wiki page `path` is one of the user's own notes (`Note::the_users`), which a wiki tool
/// changes only once the user allows it, as a `notes` tool does.
pub fn is_the_users(path: &str) -> bool {
    path.strip_prefix(PREFIX)
        .and_then(Note::parse)
        .is_some_and(Note::the_users)
}

/// The notes a chat is told, in this order. With the `notes` tools (`toolset`): every one. A chat
/// with the Director without them, a No memory chat: the user's own, AGENTS and SOUL. A hire:
/// AGENTS and ENVIRONMENT, the user's rules and setup for its work. A plain chat: none.
pub fn told(role: Option<Role>, toolset: bool) -> &'static [Note] {
    match (role, toolset) {
        (_, true) => &Note::ALL,
        (Some(Role::Foreman), false) => &[Note::Agents, Note::Soul],
        (Some(Role::Manager | Role::Worker), false) => &[Note::Agents, Note::Environment],
        (None, false) => &[],
    }
}

/// The notes of `which` that team `team` (the account's personal team) has, in that order.
pub fn load(conn: &Connection, team: i64, which: &[Note]) -> rusqlite::Result<Vec<(Note, Page)>> {
    let mut notes = Vec::new();
    for &note in which {
        if let Some(page) = wiki::read(conn, team, &note.path())? {
            notes.push((note, page));
        }
    }
    Ok(notes)
}

/// A `notes` tool's call, checked when parsed (`tools::Tool::Notes`).
#[derive(Debug, PartialEq)]
pub enum NotesCall {
    Read(Note),
    Write {
        note: Note,
        text: String,
    },
    Edit {
        note: Note,
        old_text: String,
        new_text: String,
    },
}

impl NotesCall {
    /// Whether it changes one of the user's own notes, which asks the user first
    /// (`chat::run_tool`).
    pub fn guarded(&self) -> bool {
        match self {
            NotesCall::Write { note, .. } | NotesCall::Edit { note, .. } => note.the_users(),
            NotesCall::Read(_) => false,
        }
    }

    /// The call `notes_read`, `notes_write` or `notes_edit` makes with these arguments, as the
    /// model wrote them; the error is a message for the model.
    pub fn parse(tool: &str, arguments: &str) -> Result<NotesCall, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Arguments {
            name: String,
            text: Option<String>,
            old_text: Option<String>,
            new_text: Option<String>,
        }
        let args: Arguments = serde_json::from_str(arguments)
            .map_err(|err| format!("invalid arguments for {tool}: {err}"))?;
        let note = Note::parse(&args.name).ok_or_else(|| {
            let names: Vec<&str> = Note::ALL.iter().map(|note| note.name()).collect();
            format!(
                "there is no note {:?}; the notes are {}",
                args.name,
                names.join(", ")
            )
        })?;
        let given = [
            ("text", args.text.is_some()),
            ("old_text", args.old_text.is_some()),
            ("new_text", args.new_text.is_some()),
        ];
        let takes: &[&str] = match tool {
            "notes_read" => &[],
            "notes_write" => &["text"],
            _ => &["old_text", "new_text"],
        };
        if let Some((field, _)) = given
            .iter()
            .find(|(field, set)| *set && !takes.contains(field))
        {
            return Err(format!(
                "invalid arguments for {tool}: unknown field `{field}`"
            ));
        }
        let needed = |value: Option<String>, field: &str| {
            value.ok_or_else(|| format!("invalid arguments for {tool}: missing field `{field}`"))
        };
        Ok(match tool {
            "notes_read" => NotesCall::Read(note),
            "notes_write" => NotesCall::Write {
                note,
                text: needed(args.text, "text")?,
            },
            _ => {
                let (old_text, new_text) = (
                    needed(args.old_text, "old_text")?,
                    needed(args.new_text, "new_text")?,
                );
                if old_text.is_empty() {
                    return Err("old_text is empty; to write a whole note, use notes_write".into());
                }
                if old_text == new_text {
                    return Err("old_text and new_text are the same: nothing would change".into());
                }
                NotesCall::Edit {
                    note,
                    old_text,
                    new_text,
                }
            }
        })
    }
}

/// Runs `call` on the notes in team `team` (the account's personal team) for the Director's chat
/// `session`, in the caller's transaction.
pub fn run(
    conn: &Connection,
    limits: storage::Limits,
    team: i64,
    session: i64,
    call: &NotesCall,
) -> rusqlite::Result<Outcome> {
    let author = Author::Agent(session);
    let written = |note: Note, text: &str, from: Option<i64>| -> rusqlite::Result<Outcome> {
        if text.chars().count() > MAX_NOTE_CHARS {
            return Ok(Outcome::error(format!(
                "notes are short: at most {MAX_NOTE_CHARS} characters, and this is {}; merge or \
                 drop older lines first",
                text.chars().count()
            )));
        }
        Ok(
            match wiki::write(conn, limits, team, &note.path(), Some(text), author, from)? {
                Ok(page) => Outcome::ok(format!(
                    "{} note saved: revision {}",
                    note.name(),
                    page.revision
                )),
                Err(wiki::Refused::Invalid(why)) => Outcome::error(why),
                Err(wiki::Refused::Stale { now }) => Outcome::error(format!(
                    "the {} note changed meanwhile, to revision {now}: read it again",
                    note.name()
                )),
            },
        )
    };
    match call {
        NotesCall::Read(note) => Ok(match wiki::read(conn, team, &note.path())? {
            Some(page) if !page.text.is_empty() => Outcome::ok(page.text),
            _ => Outcome::ok(format!("the {} note is empty", note.name())),
        }),
        NotesCall::Write { note, text } => written(*note, text, None),
        NotesCall::Edit {
            note,
            old_text,
            new_text,
        } => {
            let Some(page) = wiki::read(conn, team, &note.path())? else {
                return Ok(Outcome::error(format!(
                    "the {} note is empty: write it with notes_write",
                    note.name()
                )));
            };
            let path = note.path();
            match file_tools::replace_text(&page.text, (old_text, new_text, false), ("note", &path))
            {
                Err(why) => Ok(Outcome::error(why)),
                Ok((text, _)) => written(*note, &text, Some(page.revision)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::insert_user;
    use crate::teams;

    #[test]
    fn a_call_names_a_note_and_only_the_fields_its_tool_takes() {
        assert_eq!(
            NotesCall::parse("notes_read", r#"{"name":"memory"}"#),
            Ok(NotesCall::Read(Note::Memory))
        );
        assert_eq!(
            NotesCall::parse("notes_write", r#"{"name":"user","text":"Likes tabs."}"#),
            Ok(NotesCall::Write {
                note: Note::User,
                text: "Likes tabs.".into()
            })
        );
        for (tool, arguments, says) in [
            (
                "notes_read",
                r#"{"name":"diary"}"#,
                "there is no note \"diary\"; the notes are agents, soul, user, environment, memory",
            ),
            (
                "notes_read",
                r#"{"name":"user","text":"x"}"#,
                "invalid arguments for notes_read: unknown field `text`",
            ),
            (
                "notes_write",
                r#"{"name":"user"}"#,
                "invalid arguments for notes_write: missing field `text`",
            ),
            (
                "notes_edit",
                r#"{"name":"user","old_text":"","new_text":"x"}"#,
                "old_text is empty; to write a whole note, use notes_write",
            ),
            (
                "notes_edit",
                r#"{"name":"user","old_text":"x","new_text":"x"}"#,
                "old_text and new_text are the same: nothing would change",
            ),
        ] {
            assert_eq!(
                NotesCall::parse(tool, arguments),
                Err(says.to_owned()),
                "{arguments}"
            );
        }
        // Only a change to the user's own notes asks first.
        let guarded =
            |tool: &str, arguments: &str| NotesCall::parse(tool, arguments).unwrap().guarded();
        assert!(guarded("notes_write", r#"{"name":"agents","text":"x"}"#));
        assert!(guarded(
            "notes_edit",
            r#"{"name":"soul","old_text":"a","new_text":"b"}"#
        ));
        assert!(!guarded("notes_write", r#"{"name":"memory","text":"x"}"#));
        assert!(!guarded("notes_read", r#"{"name":"agents"}"#));
        assert!(is_the_users("notes/agents") && is_the_users("notes/soul"));
        assert!(!is_the_users("notes/memory") && !is_the_users("agents/soul"));
    }

    /// A note is written whole or edited in place, as a revision of its wiki page; one longer than
    /// `MAX_NOTE_CHARS` is refused and changes nothing.
    #[tokio::test]
    async fn notes_are_pages_of_the_personal_wiki_and_stay_short() {
        let db = Db::open_in_memory().unwrap();
        let (team, outcomes, page) = db
            .call(|conn| {
                let user = insert_user(conn, "ada@example.com");
                let team = teams::personal(conn, user)?.unwrap().id;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                     VALUES (7, ?1, ?2, 'Chat', 'm')",
                    rusqlite::params![user.0, team],
                )?;
                let mut outcomes = Vec::new();
                for (tool, arguments) in [
                    ("notes_read", r#"{"name":"memory"}"#.to_owned()),
                    ("notes_edit", r#"{"name":"memory","old_text":"a","new_text":"b"}"#.to_owned()),
                    ("notes_write", r#"{"name":"memory","text":"- Ships on Fridays."}"#.to_owned()),
                    ("notes_edit", r#"{"name":"memory","old_text":"Fridays","new_text":"Thursdays"}"#.to_owned()),
                    ("notes_write", serde_json::json!({ "name": "memory", "text": "x".repeat(MAX_NOTE_CHARS + 1) }).to_string()),
                    ("notes_read", r#"{"name":"memory"}"#.to_owned()),
                ] {
                    let call = NotesCall::parse(tool, &arguments).unwrap();
                    let outcome = run(conn, storage::Limits::DEFAULT, team, 7, &call)?;
                    outcomes.push((outcome.is_error, outcome.output));
                }
                Ok((team, outcomes, wiki::revisions(conn, team, "notes/memory")?))
            })
            .await
            .unwrap();
        assert!(team > 0);
        assert_eq!(
            outcomes,
            [
                (false, "the memory note is empty".to_owned()),
                (
                    true,
                    "the memory note is empty: write it with notes_write".to_owned()
                ),
                (false, "memory note saved: revision 1".to_owned()),
                (false, "memory note saved: revision 2".to_owned()),
                (
                    true,
                    format!(
                        "notes are short: at most {MAX_NOTE_CHARS} characters, and this is {}; \
                         merge or drop older lines first",
                        MAX_NOTE_CHARS + 1
                    )
                ),
                (false, "- Ships on Thursdays.".to_owned()),
            ]
        );
        assert_eq!(page.len(), 2);
        assert!(page.iter().all(|r| r.author == Some(Author::Agent(7))));
    }
}
