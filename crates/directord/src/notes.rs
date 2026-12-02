//! The Director's notes (`plans/director-chats.md`): a few short pages it keeps across every chat
//! with it, as current agents keep AGENTS.md, SOUL.md and the like. They are pages of the account's
//! personal team's wiki under `notes/`, so they have its revisions, editor and search; the `notes`
//! toolset reaches them from a chat in any team, and every chat with the Director is told them
//! (`context::ChatContext::set_notes`), in its prompt's account part (`context::system_parts`),
//! which a hire and a Claude Code or Codex worker get too, with the notes `told` gives them. The
//! web app's Prompt tab edits them (`GET /api/prompt`). The same tools reach the memory pages
//! under `notes/memory/` (`plans/memory-from-chats.md`), which a worker keeps from past chats.

use director_machine::Outcome;
use director_machine::file_tools;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::memory::{self, MAX_PAGES, distil::PREFIX as MEMORY_PREFIX};
use crate::sessions::Role;
use crate::storage;
use crate::wiki::{self, Author, Page, find};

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

/// What a `notes` tool reaches: one of the notes, or a memory page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Note(Note),
    /// Memory page `notes/memory/<topic>`, by its topic, which the tools name `memory/<topic>`.
    Memory(String),
}

impl Target {
    /// The target `name` names, as the model wrote it; the error is a message for the model.
    fn parse(name: &str) -> Result<Target, String> {
        if let Some(note) = Note::parse(name) {
            return Ok(Target::Note(note));
        }
        if let Some(topic) = name.strip_prefix("memory/") {
            let path = format!("{MEMORY_PREFIX}{topic}");
            wiki::check_path(&path)?;
            return Ok(Target::Memory(topic.to_owned()));
        }
        let names: Vec<&str> = Note::ALL.iter().map(|note| note.name()).collect();
        Err(format!(
            "there is no note {name:?}; the notes are {}, and memory pages are memory/<topic>",
            names.join(", ")
        ))
    }

    /// Its page in the personal team's wiki.
    pub fn path(&self) -> String {
        match self {
            Target::Note(note) => note.path(),
            Target::Memory(topic) => format!("{MEMORY_PREFIX}{topic}"),
        }
    }

    /// How a tool's reply names it: "memory note", "memory/people/ana page".
    fn named(&self) -> String {
        match self {
            Target::Note(note) => format!("{} note", note.name()),
            Target::Memory(topic) => format!("memory/{topic} page"),
        }
    }
}

/// A `notes` tool's call, checked when parsed (`tools::Tool::Notes`).
#[derive(Debug, PartialEq)]
pub enum NotesCall {
    Read(Target),
    /// The notes and memory pages about some words, best first (`wiki::find`).
    Find(Vec<find::Term>),
    Write {
        target: Target,
        text: String,
    },
    Edit {
        target: Target,
        old_text: String,
        new_text: String,
    },
}

impl NotesCall {
    /// Whether it changes one of the user's own notes, which asks the user first
    /// (`chat::run_tool`).
    pub fn guarded(&self) -> bool {
        match self {
            NotesCall::Write { target, .. } | NotesCall::Edit { target, .. } => {
                matches!(target, Target::Note(note) if note.the_users())
            }
            NotesCall::Read(_) | NotesCall::Find(_) => false,
        }
    }

    /// Whether it only reads, so it runs on a read connection (`Db::read`).
    pub fn reads(&self) -> bool {
        matches!(self, NotesCall::Read(_) | NotesCall::Find(_))
    }

    /// The call `notes_read`, `notes_find`, `notes_write` or `notes_edit` makes with these
    /// arguments, as the model wrote them; the error is a message for the model.
    pub fn parse(tool: &str, arguments: &str) -> Result<NotesCall, String> {
        if tool == "notes_find" {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Find {
                query: String,
            }
            let args: Find = serde_json::from_str(arguments)
                .map_err(|err| format!("invalid arguments for {tool}: {err}"))?;
            let terms = find::terms(&args.query);
            if terms.is_empty() {
                return Err("query has no words to find".to_owned());
            }
            return Ok(NotesCall::Find(terms));
        }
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
        let target = Target::parse(&args.name)?;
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
            "notes_read" => NotesCall::Read(target),
            "notes_write" => NotesCall::Write {
                target,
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
                    target,
                    old_text,
                    new_text,
                }
            }
        })
    }
}

/// Runs `call` on the notes in team `team` (the account's personal team) for the Director's chat
/// `session`, in the caller's transaction (a read on a read connection: `NotesCall::reads`).
pub fn run(
    conn: &Connection,
    limits: storage::Limits,
    team: i64,
    session: i64,
    call: &NotesCall,
) -> rusqlite::Result<Outcome> {
    let author = Author::Agent(session);
    let written = |target: &Target, text: &str, from: Option<i64>| -> rusqlite::Result<Outcome> {
        let (named, path) = (target.named(), target.path());
        if text.chars().count() > MAX_NOTE_CHARS {
            return Ok(Outcome::error(format!(
                "notes are short: at most {MAX_NOTE_CHARS} characters, and this is {}; merge or \
                 drop older lines first",
                text.chars().count()
            )));
        }
        if matches!(target, Target::Memory(_))
            && from.is_none()
            && wiki::read(conn, team, &path)?.is_none()
            && memory::pages(conn, team)?.len() >= MAX_PAGES
        {
            return Ok(Outcome::error(format!(
                "there are {MAX_PAGES} memory pages, the most kept: add to one, or merge two first"
            )));
        }
        Ok(
            match wiki::write(conn, limits, team, &path, Some(text), author, from)? {
                Ok(page) => Outcome::ok(format!("{named} saved: revision {}", page.revision)),
                Err(wiki::Refused::Invalid(why)) => Outcome::error(why),
                Err(wiki::Refused::Stale { now }) => Outcome::error(format!(
                    "the {named} changed meanwhile, to revision {now}: read it again"
                )),
            },
        )
    };
    match call {
        NotesCall::Read(target) => Ok(match wiki::read(conn, team, &target.path())? {
            Some(page) if !page.text.is_empty() => Outcome::ok(page.text),
            _ => Outcome::ok(format!("the {} is empty", target.named())),
        }),
        NotesCall::Find(terms) => {
            let found = find::find(conn, team, terms, PREFIX)?;
            Ok(Outcome::ok(find::text(&found)))
        }
        NotesCall::Write { target, text } => written(target, text, None),
        NotesCall::Edit {
            target,
            old_text,
            new_text,
        } => {
            let path = target.path();
            let Some(page) = wiki::read(conn, team, &path)? else {
                return Ok(Outcome::error(format!(
                    "the {} is empty: write it with notes_write",
                    target.named()
                )));
            };
            match file_tools::replace_text(&page.text, (old_text, new_text, false), ("note", &path))
            {
                Err(why) => Ok(Outcome::error(why)),
                Ok((text, _)) => written(target, &text, Some(page.revision)),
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
    fn a_call_names_a_note_or_memory_page_and_only_the_fields_its_tool_takes() {
        assert_eq!(
            NotesCall::parse("notes_read", r#"{"name":"memory"}"#),
            Ok(NotesCall::Read(Target::Note(Note::Memory)))
        );
        assert_eq!(
            NotesCall::parse("notes_write", r#"{"name":"user","text":"Likes tabs."}"#),
            Ok(NotesCall::Write {
                target: Target::Note(Note::User),
                text: "Likes tabs.".into()
            })
        );
        let read = NotesCall::parse("notes_read", r#"{"name":"memory/people/ana"}"#).unwrap();
        assert_eq!(read, NotesCall::Read(Target::Memory("people/ana".into())));
        assert!(read.reads());
        let NotesCall::Read(target) = read else {
            unreachable!()
        };
        assert_eq!(target.path(), "notes/memory/people/ana");
        let found = NotesCall::parse("notes_find", r#"{"query":"release rollback"}"#).unwrap();
        assert!(matches!(&found, NotesCall::Find(terms) if terms.len() == 2));
        assert!(found.reads() && !found.guarded());
        for (tool, arguments, says) in [
            (
                "notes_read",
                r#"{"name":"diary"}"#,
                "there is no note \"diary\"; the notes are agents, soul, user, environment, \
                 memory, and memory pages are memory/<topic>",
            ),
            (
                "notes_read",
                r#"{"name":"memory/People"}"#,
                "\"notes/memory/People\" isn't a page's path: lowercase letters, digits, . _ and \
                 -, in segments joined by /",
            ),
            (
                "notes_read",
                r#"{"name":"memory/"}"#,
                "\"notes/memory/\" isn't a page's path: lowercase letters, digits, . _ and -, in \
                 segments joined by /",
            ),
            (
                "notes_find",
                r#"{"query":"  "}"#,
                "query has no words to find",
            ),
            (
                "notes_find",
                r#"{"query":"x","name":"user"}"#,
                "invalid arguments for notes_find: unknown field `name`, expected `query` at line \
                 1 column 19",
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
        assert!(!guarded(
            "notes_write",
            r#"{"name":"memory/agents","text":"x"}"#
        ));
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

    /// A memory page is written, edited and read as a note is, by `memory/<topic>`; `notes_find`
    /// finds it and the notes, never another page; past `MAX_PAGES`, a new page is refused.
    #[tokio::test]
    async fn memory_pages_are_notes_found_by_words_and_kept_few() {
        let db = Db::open_in_memory().unwrap();
        let outcomes = db
            .call(|conn| {
                let user = insert_user(conn, "ada@example.com");
                let team = teams::personal(conn, user)?.unwrap().id;
                conn.execute(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                     VALUES (7, ?1, ?2, 'Chat', 'm')",
                    rusqlite::params![user.0, team],
                )?;
                let limits = storage::Limits::DEFAULT;
                wiki::write(conn, limits, team, "how/release", Some("Release on Thursdays."), Author::Agent(7), None)?.unwrap();
                let mut outcomes = Vec::new();
                let mut call = |tool: &str, arguments: &str| -> rusqlite::Result<()> {
                    let call = NotesCall::parse(tool, arguments).unwrap();
                    let outcome = run(conn, limits, team, 7, &call)?;
                    outcomes.push((outcome.is_error, outcome.output));
                    Ok(())
                };
                call("notes_read", r#"{"name":"memory/projects/director"}"#)?;
                call("notes_write", r##"{"name":"memory/projects/director","text":"# Director: the server\n- Releases on Thursdays (2026-12-02)."}"##)?;
                call("notes_edit", r#"{"name":"memory/projects/director","old_text":"Thursdays","new_text":"Fridays"}"#)?;
                call("notes_write", r#"{"name":"user","text":"Ships on Fridays."}"#)?;
                call("notes_find", r#"{"query":"friday"}"#)?;
                for n in 1..MAX_PAGES {
                    wiki::write(conn, limits, team, &format!("notes/memory/n{n}"), Some("# N"), Author::Agent(7), None)?.unwrap();
                }
                call("notes_write", r##"{"name":"memory/one-too-many","text":"# More"}"##)?;
                call("notes_write", r##"{"name":"memory/n1","text":"# N: changed"}"##)?;
                Ok(outcomes)
            })
            .await
            .unwrap();
        let [read, written, edited, _, found, full, changed] = &outcomes[..] else {
            panic!("{outcomes:?}")
        };
        assert_eq!(
            read,
            &(
                false,
                "the memory/projects/director page is empty".to_owned()
            )
        );
        assert_eq!(
            written,
            &(
                false,
                "memory/projects/director page saved: revision 1".to_owned()
            )
        );
        assert_eq!(
            edited,
            &(
                false,
                "memory/projects/director page saved: revision 2".to_owned()
            )
        );
        assert!(!found.0, "{found:?}");
        assert!(
            found
                .1
                .contains("notes/memory/projects/director (revision 2")
        );
        assert!(found.1.contains("notes/user (revision 1"));
        assert!(!found.1.contains("how/release"), "{found:?}");
        assert_eq!(
            full,
            &(
                true,
                format!(
                    "there are {MAX_PAGES} memory pages, the most kept: add to one, or merge two \
                     first"
                )
            )
        );
        assert_eq!(
            changed,
            &(false, "memory/n1 page saved: revision 2".to_owned())
        );
    }
}
