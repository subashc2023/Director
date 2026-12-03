//! What every agent of a kind is told, for the Prompt tab (`plans/prompt-layers.md`): the system
//! prompt's parts as a new chat of that kind would get them, built from the same context
//! (`chat_context`, the notes, the machines) and by the same function (`context::system_parts`), with
//! a placeholder in place of what each project and each chat fills in.

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent_types::{self, AgentType, TypeRef};
use crate::agents;
use crate::auth::UserId;
use crate::chat::Chat;
use crate::chat::engine::prompt::{chat_context, offered, tool_chars};
use crate::context::{self, ChatContext, MAX_INDEX_CHARS};
use crate::director;
use crate::http::ApiError;
use crate::machines;
use crate::memory;
use crate::notes::{self, MAX_NOTE_CHARS, Note};
use crate::sessions::Role;
use crate::teams;
use crate::wiki;

/// `GET /api/prompt`'s query.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PromptQuery {
    /// `director`, or the name of an agent type the team can hire.
    kind: String,
    /// The team whose types to use: a hire's. Left out: the account's personal team.
    team: Option<i64>,
}

/// Where a piece of the prompt comes from, which says who changes it, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum PieceSource {
    /// Director's own text: read-only.
    BuiltIn,
    /// One of the account's notes: page `page` of the personal team's wiki (`notes_team`).
    Note,
    /// An agent type's text from page `page` of the team's wiki, overriding a built-in one of its
    /// name if there is one.
    TypePage,
    /// The account's machines, with the About line each one's owner writes.
    Machines,
    /// Filled in for each chat, from its folders or its settings: not shown, as it differs per
    /// chat.
    PerChat,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PromptPiece {
    pub label: String,
    pub source: PieceSource,
    /// What it says as sent; `null` for a per-chat piece. A note not written yet is empty.
    pub text: Option<String>,
    /// For a note or a type: its wiki page (a built-in type's is where a team page overrides it).
    pub page: Option<String>,
    pub chars: u32,
    /// Its limit in characters, past which it is cut when told; `null` for none.
    pub cap: Option<u32>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PromptPart {
    /// The part as sent; `null` for the project's and the chat's, which differ per chat.
    pub text: Option<String>,
    pub chars: u32,
    pub pieces: Vec<PromptPiece>,
}

/// `GET /api/prompt`: the prompt every new chat of `kind` gets, in its parts.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct PromptView {
    /// `director`, or the agent type.
    pub kind: String,
    /// The team whose types these are.
    pub team: i64,
    /// The personal team, whose wiki holds the notes.
    pub notes_team: i64,
    /// The types the team can hire: its wiki's, then the built-in ones its pages don't override.
    pub types: Vec<TypeRef>,
    /// For a built-in type: its whole file, frontmatter included, which a team page overriding it
    /// starts from, so its tools and model carry over. `null` for the Director, and for a type its
    /// team's page gives.
    pub type_file: Option<String>,
    pub fixed: PromptPart,
    pub yours: PromptPart,
    /// What its folders give; no pieces for the Director, which has no folder.
    pub project: PromptPart,
    pub chat: PromptPart,
    /// Characters of the tools such a chat is offered (`tool_chars`), which every call sends
    /// before the prompt.
    pub tool_chars: u32,
}

fn chars(text: &str) -> u32 {
    u32::try_from(text.chars().count()).unwrap_or(u32::MAX)
}

fn piece(label: &str, source: PieceSource, text: &str, page: Option<String>) -> PromptPiece {
    PromptPiece {
        label: label.to_owned(),
        source,
        text: Some(text.to_owned()),
        page,
        chars: chars(text),
        cap: None,
    }
}

fn per_chat(label: &str) -> PromptPiece {
    PromptPiece {
        label: label.to_owned(),
        source: PieceSource::PerChat,
        text: None,
        page: None,
        chars: 0,
        cap: None,
    }
}

fn part(text: &str, pieces: Vec<PromptPiece>) -> PromptPart {
    PromptPart {
        text: Some(text.to_owned()),
        chars: chars(text),
        pieces,
    }
}

/// A part each chat fills in, by its pieces alone.
fn filled_in(pieces: Vec<PromptPiece>) -> PromptPart {
    PromptPart {
        text: None,
        chars: 0,
        pieces,
    }
}

impl Chat {
    /// The prompt a new chat of `query.kind` in `query.team` would get (`PromptView`), with
    /// `user`'s notes and machines. 404 for a team they may not use or a type it doesn't have.
    pub(super) async fn prompt_view(
        &self,
        user: UserId,
        query: PromptQuery,
    ) -> Result<PromptView, ApiError> {
        let not_found =
            |what: &str| ApiError::new(StatusCode::NOT_FOUND, format!("no such {what}"));
        let view = self
            .db
            .call(move |conn| {
                let Some(personal) = teams::personal(conn, user)? else {
                    return Ok(Err("team"));
                };
                let team = match query.team {
                    Some(team) => match teams::usable(conn, user, team)? {
                        Some(team) => team.id,
                        None => return Ok(Err("team")),
                    },
                    None => personal.id,
                };
                let pages = wiki::library(conn, team, wiki::TYPES)?.pages;
                let (kinds, _) = agent_types::available(&[], &pages);
                // A hire's tools are its hirer's, narrowed to its type's (`agents_delegate`).
                let director = director::tools(conn, user)?;
                let (role, kind, settings) = match query.kind.as_str() {
                    "director" => (Role::Foreman, None, director),
                    name => match kinds.iter().find(|kind| kind.name == name) {
                        Some(kind) => {
                            let narrowed =
                                agent_types::narrowed(&director, kind.tools.as_deref(), &[]);
                            (kind.role, Some(kind.clone()), narrowed)
                        }
                        None => return Ok(Err("agent type")),
                    },
                };
                let offered = offered(&settings, (true, Some(role)), None, &[], false);
                let tool_chars = tool_chars(&offered);
                let has = |name: &str| offered.iter().any(|tool| tool.name == name);
                let keeps = has("notes_read");
                let told = notes::told(Some(role), keeps);
                let kept = notes::load(conn, personal.id, told)?;
                let written: Vec<(Note, String)> = kept
                    .iter()
                    .map(|(note, page)| (*note, page.text.clone()))
                    .collect();
                let owned = machines::prompt_facts(conn, user)?;
                let (writes_wiki, wiki, hires) = (
                    has("wiki_write"),
                    has("wiki_read"),
                    agents::hires(Some(role)),
                );
                let mut context = chat_context(
                    (Some(role), None, kind.as_ref().map(|kind| kind.hired_as())),
                    None,
                    &[],
                    offered,
                );
                context.set_notes(kept);
                if keeps {
                    context.set_memory_pages(&memory::pages(conn, personal.id)?);
                }
                context.set_machines(&owned);
                let parts = context::system_parts(&context);
                let type_file = kind
                    .as_ref()
                    .filter(|kind| kind.source == agent_types::BUILT_IN)
                    .and_then(|kind| agent_types::built_in_file(&kind.name))
                    .map(str::to_owned);
                let fixed = fixed_pieces(role, kind.as_ref(), writes_wiki);
                let yours = yours_pieces(told, &written, &context);
                Ok(Ok(PromptView {
                    kind: query.kind,
                    team,
                    notes_team: personal.id,
                    types: kinds.iter().map(|kind| kind.listed()).collect(),
                    type_file,
                    fixed: part(&parts.fixed, fixed),
                    yours: part(&parts.yours, yours),
                    project: filled_in(project_pieces(role, hires)),
                    chat: filled_in(chat_pieces(role, wiki, hires)),
                    tool_chars: u32::try_from(tool_chars).unwrap_or(u32::MAX),
                }))
            })
            .await?;
        view.map_err(not_found)
    }
}

/// Director's part, piece by piece: the base rules, the role (a type's text, then Director's own
/// lines for a hire), and the papercuts line for a chat offered `wiki_write` (`writes_wiki`).
fn fixed_pieces(role: Role, kind: Option<&AgentType>, writes_wiki: bool) -> Vec<PromptPiece> {
    let mut pieces = vec![piece(
        "Base rules",
        PieceSource::BuiltIn,
        context::BASE_PROMPT,
        None,
    )];
    match kind {
        None => pieces.push(piece(
            "The Director",
            PieceSource::BuiltIn,
            context::FOREMAN_PROMPT,
            None,
        )),
        Some(kind) => {
            let (body, lines) = context::hire_text(role, Some(&kind.hired_as()), writes_wiki);
            let (source, page) = match kind.source.strip_prefix("wiki:") {
                Some(page) => (PieceSource::TypePage, page.to_owned()),
                None => (
                    PieceSource::BuiltIn,
                    format!("{}{}", wiki::TYPES, kind.name),
                ),
            };
            pieces.push(piece(&kind.name, source, &body, Some(page)));
            pieces.push(piece("Hire", PieceSource::BuiltIn, &lines, None));
        }
    }
    if writes_wiki {
        pieces.push(piece(
            "Papercuts",
            PieceSource::BuiltIn,
            context::PAPERCUTS_PROMPT,
            None,
        ));
    }
    pieces
}

/// The account's part, piece by piece, in the order it's told: the agents note, the machines, then
/// the other notes of `told`; a note not written yet is there, empty, to write.
fn yours_pieces(
    told: &[Note],
    written: &[(Note, String)],
    context: &ChatContext,
) -> Vec<PromptPiece> {
    let note = |name: Note| {
        let text = written
            .iter()
            .find(|(note, _)| *note == name)
            .map_or("", |(_, text)| text.as_str());
        PromptPiece {
            cap: Some(u32::try_from(MAX_NOTE_CHARS).unwrap_or(u32::MAX)),
            ..piece(name.name(), PieceSource::Note, text, Some(name.path()))
        }
    };
    let mut pieces: Vec<PromptPiece> = told
        .iter()
        .filter(|name| **name == Note::Agents)
        .map(|name| note(*name))
        .collect();
    pieces.push(piece(
        "Machines",
        PieceSource::Machines,
        context.machines_text.as_deref().unwrap_or(""),
        None,
    ));
    pieces.extend(
        told.iter()
            .filter(|name| **name != Note::Agents)
            .map(|name| note(*name)),
    );
    pieces
}

/// The project's part, as what each chat's folders fill in; nothing for the Director, which has
/// no folder (`sessions::top_role`).
fn project_pieces(role: Role, hires: bool) -> Vec<PromptPiece> {
    if role == Role::Foreman {
        return Vec::new();
    }
    let mut pieces = vec![per_chat("Folders' AGENTS.md"), per_chat("Folders' skills")];
    if hires {
        pieces.push(per_chat("Folders' types"));
    }
    pieces
}

/// The chat's part, as what each chat fills in: a manager's notes among it.
fn chat_pieces(role: Role, wiki: bool, hires: bool) -> Vec<PromptPiece> {
    let mut pieces = vec![per_chat("Computer, folders, hirer, date")];
    if role == Role::Manager {
        pieces.push(PromptPiece {
            cap: Some(u32::try_from(MAX_NOTE_CHARS).unwrap_or(u32::MAX)),
            ..per_chat(context::MANAGER_NOTES)
        });
    }
    if wiki {
        pieces.push(PromptPiece {
            cap: Some(u32::try_from(MAX_INDEX_CHARS).unwrap_or(u32::MAX)),
            ..per_chat("Wiki index")
        });
    }
    pieces.push(per_chat("Team's skills"));
    if hires {
        pieces.push(per_chat("Team's types"));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use axum::http::Method;
    use serde_json::{Value, json};

    use super::*;
    use crate::chat::test_support::{app, call, priced_harness, text_reply, vendor_model_prices};
    use crate::chat_store;
    use crate::sessions::tests::insert_user;

    /// The Director's preview is what a new chat with it is told: its fixed part and the
    /// account's, byte for byte, with every note it keeps, written or not, and the machines.
    #[tokio::test]
    async fn the_directors_preview_is_a_new_chats_prompt_part_for_part() {
        let h = priced_harness(vendor_model_prices(), vec![text_reply("Hi.")]).await;
        let user = h.user;
        h.db.call(move |conn| {
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            let by = wiki::Author::Person(user);
            let path = Note::Agents.path();
            assert!(
                wiki::write(
                    conn,
                    crate::storage::Limits::DEFAULT,
                    team,
                    &path,
                    Some("Be brief."),
                    by,
                    None
                )?
                .is_ok()
            );
            conn.execute(
                "INSERT INTO machines (user_id, name, os, token_hash, about)
                 VALUES (?1, 'TOWER', 'windows', 'h', 'Builds.')",
                [user.0],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
        let body = json!({ "text": "hi" });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let id = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;
        let frozen =
            h.db.call(move |conn| chat_store::frozen(conn, id))
                .await
                .unwrap()
                .expect("a system entry");

        let (status, view) = call(&app(&h), Method::GET, "/prompt?kind=director", None).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let segments = frozen.segments();
        assert_eq!(view["fixed"]["text"], segments[0]);
        assert_eq!(view["yours"]["text"], segments[1]);
        // It has no folder, so no project's part.
        assert_eq!(segments.len(), 3);
        assert_eq!(view["project"]["pieces"], json!([]));
        assert_eq!(view["chat"]["text"], Value::Null);
        let pieces = |part: &str| -> Vec<(String, String)> {
            view[part]["pieces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|piece| {
                    let field = |key: &str| piece[key].as_str().unwrap_or_default().to_owned();
                    (field("label"), field("source"))
                })
                .collect()
        };
        let named = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(label, source)| ((*label).to_owned(), (*source).to_owned()))
                .collect()
        };
        assert_eq!(
            pieces("fixed"),
            named(&[
                ("Base rules", "built_in"),
                ("The Director", "built_in"),
                ("Papercuts", "built_in"),
            ])
        );
        assert_eq!(
            pieces("yours"),
            named(&[
                ("agents", "note"),
                ("Machines", "machines"),
                ("soul", "note"),
                ("user", "note"),
                ("environment", "note"),
                ("memory", "note"),
            ])
        );
        assert_eq!(
            pieces("chat"),
            named(&[
                ("Computer, folders, hirer, date", "per_chat"),
                ("Wiki index", "per_chat"),
                ("Team's skills", "per_chat"),
                ("Team's types", "per_chat"),
            ])
        );
        let agents = &view["yours"]["pieces"][0];
        assert_eq!(
            (&agents["text"], &agents["page"], &agents["cap"]),
            (&json!("Be brief."), &json!("notes/agents"), &json!(6000))
        );
        assert_eq!(view["yours"]["pieces"][2]["text"], "");
        assert!(view["tool_chars"].as_u64().unwrap() > 1000);
        let types = view["types"].as_array().unwrap();
        assert!(types.iter().any(|kind| kind["name"] == "committer"));
    }

    /// A type's preview is a hire's: its text, Director's lines, and of the account, the agents and
    /// environment notes and the machines. A team page overrides a built-in type and is named as
    /// its source. A type or a team that isn't there is a 404.
    #[tokio::test]
    async fn a_types_preview_is_a_hires_prompt_and_unknown_ones_are_404() {
        let h = priced_harness(vendor_model_prices(), vec![]).await;
        let get = |uri: String| {
            let app = app(&h);
            async move { call(&app, Method::GET, &uri, None).await }
        };
        let (status, view) = get("/prompt?kind=committer".to_owned()).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let fixed = view["fixed"]["text"].as_str().unwrap();
        assert!(
            fixed.contains("You were hired as a committer for one job"),
            "{fixed}"
        );
        let committer = &view["fixed"]["pieces"][1];
        assert_eq!(
            (
                &committer["label"],
                &committer["source"],
                &committer["page"]
            ),
            (
                &json!("committer"),
                &json!("built_in"),
                &json!("agents/committer")
            )
        );
        let labels = |part: &str| -> Vec<String> {
            view[part]["pieces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|piece| piece["label"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(labels("yours"), ["agents", "Machines", "environment"]);
        assert_eq!(labels("project"), ["Folders' AGENTS.md", "Folders' skills"]);
        // Its file whole, for a team page to start from: its tools and model carry over.
        let file = view["type_file"].as_str().unwrap();
        assert!(
            file.starts_with("---\nname: committer\n") && !file.contains('\r'),
            "{file}"
        );
        let parsed = agent_types::parse(file, agent_types::BUILT_IN).unwrap().0;
        assert_eq!(parsed, agent_types::built_ins().swap_remove(3));
        let (_, director) = get("/prompt?kind=director".to_owned()).await;
        assert_eq!(director["type_file"], Value::Null);

        let user = h.user;
        let (team, theirs) =
            h.db.call(move |conn| {
                let team = teams::personal(conn, user)?.expect("a personal team").id;
                let page = "---\nname: committer\ndescription: Ours.\n---\nCommit with care.";
                let by = wiki::Author::Person(user);
                assert!(
                    wiki::write(
                        conn,
                        crate::storage::Limits::DEFAULT,
                        team,
                        "agents/committer",
                        Some(page),
                        by,
                        None
                    )?
                    .is_ok()
                );
                let other = insert_user(conn, "b@x");
                Ok((team, teams::ensure_personal(conn, other, false)?.id))
            })
            .await
            .unwrap();
        let (_, view) = get(format!("/prompt?kind=committer&team={team}")).await;
        let committer = &view["fixed"]["pieces"][1];
        assert_eq!(
            (&committer["source"], &committer["text"]),
            (&json!("type_page"), &json!("Commit with care."))
        );
        assert_eq!(view["type_file"], Value::Null);
        for uri in [
            "/prompt?kind=nobody".to_owned(),
            format!("/prompt?kind=director&team={theirs}"),
        ] {
            assert_eq!(get(uri.clone()).await.0, StatusCode::NOT_FOUND, "{uri}");
        }
    }
}
