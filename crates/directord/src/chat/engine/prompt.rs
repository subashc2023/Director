//! What a chat's model is told and offered: its context, the tools offered, the frozen prompt.

use director_machine::protocol::McpServer;

use crate::agent_types::{self, HiredAs};
use crate::agents;
use crate::auth::UserId;
use crate::chat::Chat;
use crate::chat_completions::{ToolSpec, tools_json};
use crate::chat_store;
use crate::context::{self, ChatContext, ContextSnapshot};
use crate::keys::Keys;
use crate::machines::{self, OnMachine};
use crate::memory;
use crate::notes;
use crate::providers;
use crate::sessions::{self, Role};
use crate::tasks;
use crate::teams::{self, Team};
use crate::tools::{self, Policy, ToolSettings};
use crate::wiki::{self, Library};

/// Who a chat is: its role, the agent that hired it, and its type as it was at the hire.
type Who = (Option<Role>, Option<i64>, Option<HiredAs>);

/// The chat's context as its settings give it: who it is, where its tools run, its folders, the
/// tools it is offered, and for an agent that hires, the types it can hire. The date is filled
/// in when it is stored (`chat_store::refresh_context`).
pub(in crate::chat) fn chat_context(
    (role, hired_by, hired_as): Who,
    machine: Option<&OnMachine>,
    folders: &[String],
    offered: Vec<ToolSpec>,
) -> ChatContext {
    let (computer, os) = match machine {
        Some(machine) => (machine.name.clone(), machine.os.clone()),
        None => (
            context::THIS_COMPUTER.to_owned(),
            std::env::consts::OS.to_owned(),
        ),
    };
    let agent_types = match agents::hires(role) {
        true => agent_types::built_ins()
            .iter()
            .map(|kind| kind.listed())
            .collect(),
        false => Vec::new(),
    };
    ChatContext {
        snapshot: ContextSnapshot {
            role,
            hired_by,
            hired_as,
            agent_types,
            computer,
            os,
            folders: folders.to_vec(),
            tools: !offered.is_empty(),
            ..ContextSnapshot::default()
        },
        texts: Vec::new(),
        tool_specs: offered,
        index: None,
        note_texts: Vec::new(),
        machines_text: None,
        memory_text: None,
        manager_notes_text: None,
        tasks_text: None,
        page_texts: Vec::new(),
        breaks: Vec::new(),
    }
}

/// The system prompt for a branch from before system entries, which only its next message
/// writes: the one it would get now, without its folders' files (reading them would take a
/// machine round trip), and where its parts begin. Only a turn resumed by an approval, and the
/// context panel, need it.
fn fallback_prompt(
    conn: &rusqlite::Connection,
    settings: &sessions::Settings,
    keys: &Keys,
) -> rusqlite::Result<(String, Vec<u32>)> {
    let mut context = chat_context(
        (settings.role, settings.parent, settings.agent_type.clone()),
        settings.machine.as_ref(),
        &settings.folders,
        offered_tools(settings, keys),
    );
    context.snapshot.rules = settings.rules.clone();
    context.snapshot.date = chat_store::today(conn)?;
    let text = context.freeze_prompt();
    Ok((text, context.breaks))
}

/// The tools a session with these settings is offered now, its team's keys in `keys`. A branch's
/// calls send the ones its system entry froze (`request_head`); these decide when it freezes them
/// again, and what runs.
pub(super) fn offered_tools(settings: &sessions::Settings, keys: &Keys) -> Vec<ToolSpec> {
    offered(
        &settings.tools,
        (
            !settings.folders.is_empty(),
            settings.role,
            settings.parent.is_some(),
        ),
        settings.machine.as_ref(),
        &settings.mcp,
        searches(keys, settings.team),
    )
}

/// Whether `team` has a key to search the web with (`web_search`).
pub(in crate::chat) fn searches(keys: &Keys, team: Option<Team>) -> bool {
    team.is_some_and(|team| keys.get(team, providers::TAVILY_KEY_VAR).is_some())
}

/// The tools offered to a session with the tool settings `settings`, which does or doesn't hold
/// a folder, has `role`, which says whether it hires and is a chat with the Director, and was or
/// wasn't hired by an agent (`tools::offered_specs`), on `machine` (`None`: this computer), whose MCP servers are `mcp`,
/// and whose team can or can't search (`searches`): the built-in tools, then the MCP servers'
/// (`tools::mcp_specs`), less those its toolsets hide or its policies deny. A denied call is
/// refused (`tool_calls::gate`), so a model offered the tool would believe it has one it hasn't.
pub(in crate::chat) fn offered(
    settings: &ToolSettings,
    (has_folders, role, hired): (bool, Option<Role>, bool),
    machine: Option<&OnMachine>,
    mcp: &[McpServer],
    searches: bool,
) -> Vec<ToolSpec> {
    let directs = role == Some(Role::Foreman);
    let hires = agents::hires(role);
    let hidden = &settings.hidden_toolsets;
    let mut offered = tools::offered_specs(hidden, has_folders, (hires, directs, hired), searches);
    if let Some(machine) = machine {
        offered.extend(tools::mcp_specs(&machine.name, mcp, hidden));
    }
    offered.retain(|tool| settings.policy(&tool.name) != Policy::Deny);
    offered
}

/// The system prompt, in its parts, and tools the branch's next call sends: what its newest
/// system entry froze (`chat_store::frozen`), and for what that lacks, the ones it would get now.
/// A branch from before system entries or frozen tools gets its own with its next message.
pub(in crate::chat) fn request_head(
    conn: &rusqlite::Connection,
    settings: &sessions::Settings,
    frozen: Option<chat_store::Frozen>,
    keys: &Keys,
) -> rusqlite::Result<chat_store::Frozen> {
    let mut head = match frozen {
        Some(frozen) => frozen,
        None => {
            let (system, breaks) = fallback_prompt(conn, settings, keys)?;
            chat_store::Frozen {
                system,
                breaks,
                tools: Vec::new(),
            }
        }
    };
    if head.tools.is_empty() {
        head.tools = offered_tools(settings, keys);
    }
    Ok(head)
}

/// The wiki pages `paths` a chat follows (`sessions::follow`), each as team `team`'s wiki has it
/// now (`None`: no such page); none for a chat without a team.
fn followed(
    conn: &rusqlite::Connection,
    team: Option<i64>,
    paths: &[String],
) -> rusqlite::Result<Vec<(String, Option<wiki::Page>)>> {
    let Some(team) = team else {
        return Ok(Vec::new());
    };
    paths
        .iter()
        .map(|path| Ok((path.clone(), wiki::read(conn, team, path)?)))
        .collect()
}

/// Characters of the `tools` array a request with `tools` carries; none is sent without tools.
pub(in crate::chat) fn tool_chars(tools: &[ToolSpec]) -> usize {
    if tools.is_empty() {
        return 0;
    }
    serde_json::to_string(&tools_json(tools))
        .expect("tool specs serialize")
        .chars()
        .count()
}

impl Chat {
    /// The chat's context as of now (`chat_context`): for a chat offered the wiki, its `team`'s
    /// wiki index; the Director's notes it is told (`notes::told`), from its account's (`user`)
    /// personal team; its folders' instruction files, as the computer holding them reads them
    /// (`load_folders`); its skills, the folders' then the team wiki's (a chat offered the wiki);
    /// and for an agent that hires, its agent types, the folders' then the team wiki's then the
    /// built-in ones; and for a manager, its notes (`read_manager_notes`). When the folders can't
    /// be read, the second value says why, and the branch keeps the files, notes, skills and types
    /// it had (`chat_store::refresh_context`).
    pub(in crate::chat) async fn read_context(
        &self,
        (who, team, user): (Who, Option<i64>, Option<UserId>),
        machine: Option<&OnMachine>,
        (folders, scratch): (&[String], Option<&str>),
        offered: Vec<ToolSpec>,
        this_computer: bool,
    ) -> rusqlite::Result<(ChatContext, Option<String>)> {
        let manager = who.0 == Some(Role::Manager);
        let hires = agents::hires(who.0);
        let wiki = offered.iter().any(|tool| tool.name == "wiki_read");
        let keeps = offered.iter().any(|tool| tool.name == "notes_read");
        let told = notes::told(who.0, keeps);
        let mut context = chat_context(who, machine, folders, offered);
        let (index, types, skills, (kept, pages, owned)) = self
            .db
            .call(move |conn| {
                let (index, types, skills) = match team {
                    Some(team) => (
                        match wiki {
                            true => wiki::read(conn, team, wiki::INDEX)?,
                            false => None,
                        },
                        match hires {
                            true => wiki::library(conn, team, wiki::TYPES)?,
                            false => Library::default(),
                        },
                        match wiki {
                            true => wiki::library(conn, team, wiki::SKILLS)?,
                            false => Library::default(),
                        },
                    ),
                    None => Default::default(),
                };
                let personal = match user {
                    Some(user) => teams::personal(conn, user)?,
                    None => None,
                };
                let (kept, pages) = match personal {
                    Some(personal) => (
                        notes::load(conn, personal.id, told)?,
                        match keeps {
                            true => Some(memory::pages(conn, personal.id)?),
                            false => None,
                        },
                    ),
                    None => (Vec::new(), None),
                };
                let owned = match user {
                    Some(user) => machines::prompt_facts(conn, user)?,
                    None => Vec::new(),
                };
                Ok((index, types, skills, (kept, pages, owned)))
            })
            .await?;
        if let Some(index) = index {
            context.set_wiki_index(index.revision, &index.text);
        }
        context.set_notes(kept);
        if let Some(pages) = pages {
            context.set_memory_pages(&pages);
        }
        context.set_machines(&owned);
        context
            .snapshot
            .problems
            .extend(types.more.into_iter().chain(skills.more));
        let (mut folder_types, mut folder_skills, mut unread) = (Vec::new(), Vec::new(), None);
        if !folders.is_empty() {
            match self
                .load_folders(machine, (folders, scratch), this_computer)
                .await
            {
                Ok(loaded) => {
                    context.snapshot.scratch = loaded.scratch;
                    for file in loaded.instructions {
                        context.add_instructions(file.path, file.text, file.cut);
                    }
                    context.snapshot.problems.extend(loaded.skipped);
                    (folder_types, folder_skills) = (loaded.agent_types, loaded.skills);
                    if manager {
                        let notes = self.read_manager_notes(machine, folders, this_computer);
                        context.set_manager_notes(notes.await);
                    }
                }
                Err(why) => unread = Some(format!("The folders' instructions weren't read: {why}")),
            }
        }
        let (listed, problems) = context::skills(folder_skills, &skills.pages);
        context.snapshot.skills = listed;
        context.snapshot.problems.extend(problems);
        if hires {
            let (kinds, problems) = agent_types::available(&folder_types, &types.pages);
            context.snapshot.agent_types = kinds.iter().map(|kind| kind.listed()).collect();
            context.snapshot.problems.extend(problems);
        }
        Ok((context, unread))
    }

    /// The types an agent with `settings` can hire, read from its folders and its team's wiki now
    /// (the newest version of each), and why its folders' couldn't be read, if they couldn't:
    /// then only the team's and the built-in ones.
    pub(in crate::chat) async fn hirable(
        &self,
        settings: &sessions::Settings,
    ) -> rusqlite::Result<(Vec<agent_types::AgentType>, Option<String>)> {
        let pages = match settings.team.map(|team| team.id) {
            Some(team) => {
                self.db
                    .call(move |conn| wiki::library(conn, team, wiki::TYPES))
                    .await?
                    .pages
            }
            None => Vec::new(),
        };
        if settings.folders.is_empty() {
            return Ok((agent_types::available(&[], &pages).0, None));
        }
        let loaded = self
            .load_folders(
                settings.machine.as_ref(),
                (&settings.folders, settings.scratch.as_deref()),
                settings.this_computer,
            )
            .await;
        Ok(match loaded {
            Ok(loaded) => (agent_types::available(&loaded.agent_types, &pages).0, None),
            Err(why) => (agent_types::available(&[], &pages).0, Some(why)),
        })
    }

    /// `read_context` for session `id` as its settings are now.
    pub(in crate::chat) async fn session_context(
        &self,
        id: i64,
    ) -> rusqlite::Result<(ChatContext, Option<String>)> {
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, id))
            .await?;
        self.settings_context(id, &settings).await
    }

    /// `read_context` for session `session`, with `settings`, and its task list as it is now
    /// (`ChatContext::set_tasks`): read where its prompt data is, at a checkpoint.
    pub(super) async fn settings_context(
        &self,
        session: i64,
        settings: &sessions::Settings,
    ) -> rusqlite::Result<(ChatContext, Option<String>)> {
        let who = (settings.role, settings.parent, settings.agent_type.clone());
        let (mut context, unread) = self
            .read_context(
                (who, settings.team.map(|team| team.id), settings.user),
                settings.machine.as_ref(),
                (&settings.folders, settings.scratch.as_deref()),
                offered_tools(settings, self.inference.keys()),
                settings.this_computer,
            )
            .await?;
        context.snapshot.rules = settings.rules.clone();
        let (team, paths) = (settings.team.map(|team| team.id), settings.pages.clone());
        let (list, pages) = self
            .db
            .call(move |conn| Ok((tasks::load(conn, session)?, followed(conn, team, &paths)?)))
            .await?;
        context.set_tasks(&list);
        context.set_pages(pages);
        Ok((context, unread))
    }

    /// Session `id`'s context for its next message or wake (`chat_store::refresh_context`): read
    /// whole only at a checkpoint (`chat_store::is_checkpoint`), so a long conversation's prompt
    /// stays as it was and no message waits on its machine to read the folders. Between
    /// checkpoints, only as its settings give it: the branch's newest entry gives the rest.
    pub(in crate::chat) async fn message_context(
        &self,
        id: i64,
    ) -> rusqlite::Result<(ChatContext, chat_store::Read)> {
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, id))
            .await?;
        let mut now = chat_context(
            (settings.role, settings.parent, settings.agent_type.clone()),
            settings.machine.as_ref(),
            &settings.folders,
            offered_tools(&settings, self.inference.keys()),
        );
        now.snapshot.rules = settings.rules.clone();
        let (team, paths) = (settings.team.map(|team| team.id), settings.pages.clone());
        let (checkpoint, now) = self
            .db
            .call(move |conn| {
                // Their revisions decide it, so a page written since is read now.
                now.set_pages(followed(conn, team, &paths)?);
                Ok((chat_store::is_checkpoint(conn, id, &now)?, now))
            })
            .await?;
        if !checkpoint {
            return Ok((now, chat_store::Read::Settings));
        }
        let (context, unread) = self.settings_context(id, &settings).await?;
        Ok((context, chat_store::Read::All { unread }))
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    use super::*;
    use crate::chat::api::messages::Decision;
    use crate::chat::test_support::{
        Harness, SEARCH, SESSION, app, brief_by_hand, call, calls_reply, give_folder, harness,
        hire, kinds, make_foreman, patch_tools, priced_harness, read_prices_from_the_fake, results,
        second_team, set_director_tools, team_of, text_reply, vendor_model_prices,
    };
    use crate::chat_store::ChatEntry;

    #[tokio::test]
    async fn a_hidden_toolset_is_not_offered_not_listed_and_not_run_if_called_anyway() {
        let h = harness(vec![
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("I couldn't."),
        ])
        .await;
        call(
            &app(&h),
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "hidden_toolsets": ["history"] })),
        )
        .await;
        let entries = h.say("work it out").await;

        // The request left the toolset's tools out of `tools`; the prompt names no tool.
        assert_eq!(
            h.request_tools(0).unwrap(),
            [
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_find",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "wake_after",
                "context_compact",
                "web_fetch",
                "llm_map",
                "tasks_update"
            ]
        );
        let prompt = h.request_messages(0)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!prompt.contains("history_search"), "{prompt}");
        // The model called it anyway: an error result, which says it didn't run.
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"]
        );
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[2]
        else {
            panic!()
        };
        assert!(*is_error);
        assert_eq!(output, "history_search isn't offered in this session");
        // ...and the model was shown that error.
        assert_eq!(
            h.request_messages(1).last().unwrap()["content"],
            "history_search isn't offered in this session"
        );
    }

    #[tokio::test]
    async fn another_sessions_tool_settings_do_not_apply() {
        let h = harness(vec![text_reply("a"), text_reply("b")]).await;
        let other = h.new_session("vendor/model").await;
        call(
            &app(&h),
            Method::PATCH,
            &format!("/sessions/{other}"),
            Some(json!({ "hidden_toolsets": ["wake"], "tool_policies": { "history_search": "deny" } })),
        )
        .await;
        h.say("one").await;
        assert_eq!(h.request_tools(0).unwrap().len(), 14);
        h.say_in(other, "two").await;
        assert_eq!(
            h.request_tools(1).unwrap(),
            [
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_find",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "context_compact",
                "web_fetch",
                "llm_map",
                "tasks_update"
            ]
        );
    }

    #[tokio::test]
    async fn with_every_toolset_hidden_the_request_has_no_tools_field() {
        let h = harness(vec![text_reply("just talking")]).await;
        call(
            &app(&h),
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "hidden_toolsets": ["history", "wake", "wiki", "context", "web", "llm", "tasks"] })),
        )
        .await;
        h.say("hi").await;

        assert!(h.fake.seen()[0].body.get("tools").is_none());
        let prompt = h.request_messages(0)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            prompt.contains("\n- Tools: none in this chat; you can only talk\n"),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn a_toolset_hidden_between_turns_stays_in_the_request_and_is_refused() {
        let h = harness(vec![
            text_reply("a"),
            calls_reply(&[("c1", "wake_after", "{}")]),
            text_reply("couldn't"),
        ])
        .await;
        h.say("one").await;
        patch_tools(&h, SESSION, json!({ "hidden_toolsets": ["wake"] })).await;
        let entries = h.say("two").await;

        // The tools go as the first message's system entry froze them, word for word, and the
        // model is told which is off with the message that follows the change.
        let seen = h.fake.seen();
        assert_eq!(seen[1].body["tools"], seen[0].body["tools"]);
        assert_eq!(seen[2].body["tools"], seen[0].body["tools"]);
        assert_eq!(
            seen[1].body["messages"].as_array().unwrap().last().unwrap()["content"],
            "The chat's context changed:\n\
             - Tools off now, so calls to them are refused: wake_after\n\ntwo"
        );
        assert_eq!(
            results(&entries),
            [(
                "c1".to_owned(),
                "wake_after isn't offered in this session".to_owned(),
                true
            )]
        );
    }

    #[tokio::test]
    async fn a_toolset_shown_again_freezes_the_tools_once_more() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        patch_tools(&h, SESSION, json!({ "hidden_toolsets": ["wake"] })).await;
        h.say("one").await;
        patch_tools(&h, SESSION, json!({ "hidden_toolsets": [] })).await;
        h.say("two").await;
        h.say("three").await;

        let before = [
            "history_search",
            "history_read",
            "wiki_list",
            "wiki_read",
            "wiki_search",
            "wiki_find",
            "wiki_write",
            "wiki_edit",
            "wiki_delete",
        ];
        let after = ["context_compact", "web_fetch", "llm_map", "tasks_update"];
        assert_eq!(h.request_tools(0).unwrap(), [&before[..], &after].concat());
        assert_eq!(
            h.request_tools(1).unwrap(),
            [&before[..], &["wake_after"], &after].concat()
        );
        {
            let seen = h.fake.seen();
            assert_eq!(seen[2].body["tools"], seen[1].body["tools"]);
        }
        let systems = h
            .full_transcript_of(SESSION)
            .await
            .iter()
            .filter(|e| matches!(e, ChatEntry::System { .. }))
            .count();
        assert_eq!(
            systems, 2,
            "the first message's, and the one that froze wake_after"
        );
    }

    #[tokio::test]
    async fn a_denied_tool_isnt_offered_and_one_denied_between_turns_is_told_off() {
        let h = harness(vec![text_reply("a"), text_reply("b")]).await;
        give_folder(&h).await;
        let deny = |tool: &str| json!({ "tool_policies": { tool: "deny" } });
        patch_tools(&h, SESSION, deny("files_write")).await;
        h.say("one").await;
        let offered = h.request_tools(0).unwrap();
        assert!(!offered.contains(&"files_write".to_owned()), "{offered:?}");
        assert!(offered.contains(&"files_edit".to_owned()), "{offered:?}");

        // The tools go as the first message froze them, and the model is told which is off.
        patch_tools(&h, SESSION, deny("files_edit")).await;
        h.say("two").await;
        let seen = h.fake.seen();
        assert_eq!(seen[1].body["tools"], seen[0].body["tools"]);
        assert_eq!(
            seen[1].body["messages"].as_array().unwrap().last().unwrap()["content"],
            "The chat's context changed:\n\
             - Tools off now, so calls to them are refused: files_edit\n\ntwo"
        );
    }

    #[tokio::test]
    async fn a_tool_no_longer_denied_freezes_the_tools_once_more() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        let policy = |policy: &str| json!({ "tool_policies": { "wake_after": policy } });
        patch_tools(&h, SESSION, policy("deny")).await;
        h.say("one").await;
        patch_tools(&h, SESSION, policy("ask")).await;
        h.say("two").await;
        h.say("three").await;

        let wake = "wake_after".to_owned();
        assert!(!h.request_tools(0).unwrap().contains(&wake));
        assert!(h.request_tools(1).unwrap().contains(&wake));
        {
            let seen = h.fake.seen();
            assert_eq!(seen[2].body["tools"], seen[1].body["tools"]);
        }
        let systems = h
            .full_transcript_of(SESSION)
            .await
            .iter()
            .filter(|e| matches!(e, ChatEntry::System { .. }))
            .count();
        assert_eq!(
            systems, 2,
            "the first message's, and the one that froze wake_after"
        );
    }

    #[tokio::test]
    async fn the_tools_go_as_the_system_entry_froze_them_not_as_this_build_words_them() {
        let h = harness(vec![text_reply("a"), text_reply("b")]).await;
        h.say("one").await;
        // As an earlier build that worded history_search differently froze it.
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_entries
                 SET context_json = json_set(context_json, '$.tool_specs[0].description', 'Old.')
                 WHERE kind = 'system'",
                [],
            )
        })
        .await
        .unwrap();
        h.say("two").await;

        let seen = h.fake.seen();
        assert_eq!(
            seen[1].body["tools"][0]["function"]["name"],
            "history_search"
        );
        assert_eq!(seen[1].body["tools"][0]["function"]["description"], "Old.");
        assert_ne!(seen[0].body["tools"][0]["function"]["description"], "Old.");
    }

    #[tokio::test]
    async fn a_system_entry_from_before_frozen_tools_sends_the_ones_offered_until_it_freezes() {
        let h = harness(vec![text_reply("a"), text_reply("b")]).await;
        h.say("one").await;
        // As a build before frozen tools stored it.
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_entries SET context_json = json_remove(context_json, '$.tool_specs')
                 WHERE kind = 'system'",
                [],
            )
        })
        .await
        .unwrap();
        patch_tools(&h, SESSION, json!({ "hidden_toolsets": ["wake"] })).await;
        let uri = format!("/sessions/{SESSION}/request");
        let (_, view) = call(&app(&h), Method::GET, &uri, None).await;
        let names: Vec<&str> = view["body"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        let offered = [
            "history_search",
            "history_read",
            "wiki_list",
            "wiki_read",
            "wiki_search",
            "wiki_find",
            "wiki_write",
            "wiki_edit",
            "wiki_delete",
            "context_compact",
            "web_fetch",
            "llm_map",
            "tasks_update",
        ];
        assert_eq!(names, offered);

        // Its next message freezes them.
        h.say("two").await;
        assert_eq!(h.request_tools(1).unwrap(), offered);
        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(
            kinds,
            ["user", "system", "assistant", "user", "system", "assistant"]
        );
    }

    #[tokio::test]
    async fn the_system_prompt_is_the_same_on_every_call_of_every_turn() {
        let h = harness(vec![
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("two"),
            text_reply("again"),
        ])
        .await;
        h.say("add").await;
        h.say("more").await;

        let frozen = h.system_prompt().await.unwrap();
        for n in 0..3 {
            assert_eq!(
                h.request_messages(n)[0]["content"],
                frozen.as_str(),
                "call {n}"
            );
        }
        // One system entry, right after the first message; nothing changed later.
        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(&kinds[..2], ["user", "system"]);
        assert_eq!(kinds.iter().filter(|kind| **kind == "system").count(), 1);
        assert!(!kinds.contains(&"context"));
    }

    /// A folder the user adds is a checkpoint: the next message writes a fresh system prompt that
    /// names it, though it turns on no tool.
    #[tokio::test]
    async fn a_folder_change_is_a_checkpoint_with_a_fresh_system_prompt() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        let ws = give_folder(&h).await;
        h.say("first").await;
        // A second folder turns on no tool: only the change is told.
        let other = h.files.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let other = dunce::canonicalize(other).unwrap();
        let other = other.to_str().unwrap().to_owned();
        let folders = json!([ws, other]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();
        h.say("second").await;

        let second = h.request_messages(1);
        assert_ne!(second[0], h.request_messages(0)[0]);
        let folders = format!("\n- Folders: {ws} (shell commands start here), {other}\n");
        assert!(
            second[0]["content"].as_str().unwrap().contains(&folders),
            "{}",
            second[0]
        );
        {
            let seen = h.fake.seen();
            assert_eq!(seen[1].body["tools"], seen[0].body["tools"]);
        }
        assert_eq!(second.last().unwrap()["content"], "second");
        assert_eq!(
            kinds(&h.full_transcript_of(SESSION).await),
            ["user", "system", "assistant", "user", "system", "assistant"]
        );
    }

    /// Every run of the swarm eval left files in /tmp. A chat's own scratch folder, which its
    /// machine makes and names, is in its prompt, and its file tools write there.
    #[tokio::test]
    async fn a_chats_scratch_folder_is_named_in_its_prompt_and_its_file_tools_reach_it() {
        // Its folder is `ws`, beside the scratch folders' root in the test's files.
        let path = format!(
            "../{}/abcdef012345-{SESSION}/note.txt",
            director_machine::scratch::ROOT
        );
        let write = json!({ "path": path, "content": "x" }).to_string();
        let h = harness(vec![
            calls_reply(&[("w", "files_write", &write)]),
            text_reply("done"),
        ])
        .await;
        h.db.call(|conn| conn.execute("UPDATE this_server SET random_id = 'abcdef012345'", []))
            .await
            .unwrap();
        give_folder(&h).await;
        let entries = h.say("first").await;

        let scratch = dunce::canonicalize(h.files.path())
            .unwrap()
            .join(director_machine::scratch::ROOT)
            .join(format!("abcdef012345-{SESSION}"));
        let prompt = h.request_messages(0)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        let line = format!("\n- Scratch folder: {}, yours alone,", scratch.display());
        assert!(prompt.contains(&line), "{prompt}");
        assert!(!results(&entries)[0].2, "{:?}", results(&entries));
        assert_eq!(
            std::fs::read_to_string(scratch.join("note.txt")).unwrap(),
            "x"
        );
    }

    #[tokio::test]
    async fn a_chats_first_folder_freezes_the_file_tools_in_a_fresh_system_prompt() {
        let h = harness(vec![text_reply("one"), text_reply("two")]).await;
        h.say("first").await;
        let ws = give_folder(&h).await;
        h.say("second").await;

        let (first, second) = (h.request_messages(0), h.request_messages(1));
        assert_ne!(second[0], first[0]);
        let folders = format!("\n- Folders: {ws} (shell commands start here)\n");
        assert!(second[0]["content"].as_str().unwrap().contains(&folders));
        // The prompt holds the change, so the message comes as it was written.
        assert_eq!(second.last().unwrap()["content"], "second");
        assert_eq!(
            h.request_tools(1).unwrap()[9..],
            [
                "files_list",
                "files_read",
                "files_search",
                "files_write",
                "files_edit",
                "shell_run",
                "shell_start",
                "shell_stop",
                "wake_after",
                "context_compact",
                "web_fetch",
                "llm_map",
                "python_run",
                "terminal_send",
                "tasks_update"
            ]
        );
        assert_eq!(
            kinds(&h.full_transcript_of(SESSION).await),
            ["user", "system", "assistant", "user", "system", "assistant"]
        );
    }

    /// A folder's instruction files and skills are in the prompt; an edit waits for a checkpoint,
    /// and a compaction reloads it, naming the file on its fresh system entry.
    #[tokio::test]
    async fn a_folders_instructions_and_skills_are_in_the_prompt_and_an_edit_waits_for_a_compaction()
     {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            text_reply("two"),
            text_reply("Summary."),
        ])
        .await;
        let ws = give_folder(&h).await;
        let agents = std::path::Path::new(&ws).join("AGENTS.md");
        std::fs::write(&agents, "Use tabs.").unwrap();
        let skill = std::path::Path::new(&ws)
            .join(".agents")
            .join("skills")
            .join("release");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: release\ndescription: How to cut a release.\n---\nSteps.",
        )
        .unwrap();
        h.say("first").await;

        let prompt = h.system_prompt().await.unwrap();
        let agents = agents.display().to_string();
        assert!(
            prompt.contains(&format!(
                "<instructions path=\"{agents}\">\nUse tabs.\n</instructions>"
            )),
            "{prompt}"
        );
        // Both are the project's part, which the chat's own lines follow.
        let skill_md = skill.join("SKILL.md").display().to_string();
        assert!(
            prompt.contains(&format!(
                "<skill name=\"release\" path=\"{skill_md}\">How to cut a release.</skill>\n\n\
                 This chat:\n"
            )),
            "{prompt}"
        );
        assert_eq!(h.request_messages(0)[0]["content"], prompt.as_str());

        // The file changes: it waits for a checkpoint, so the next message comes as it was
        // written, after the same prompt.
        std::fs::write(&agents, "Use spaces.").unwrap();
        h.say("second").await;
        let second = h.request_messages(1);
        assert_eq!(second[0]["content"], prompt.as_str());
        assert_eq!(second.last().unwrap()["content"], "second");
        assert!(!kinds(&h.full_transcript_of(SESSION).await).contains(&"context"));

        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        let Some(ChatEntry::System { text, snapshot, .. }) =
            h.full_transcript_of(SESSION).await.pop()
        else {
            panic!("a fresh system entry follows the compaction");
        };
        assert!(
            text.contains(&format!(
                "<instructions path=\"{agents}\">\nUse spaces.\n</instructions>"
            )),
            "{text}"
        );
        assert_eq!(snapshot.reloaded, [format!("AGENTS.md in {ws}")]);
    }

    /// Makes `SESSION` a manager the user started, as a chat with folders is, with an allowance
    /// of $1 per message, as `make_foreman` makes a foreman.
    async fn make_manager(h: &Harness) {
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions
                     SET role = 'manager', budget_nanos = 1000000000, max_output_tokens = 800
                     WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
    }

    /// What a manager is told of its notes when they hold `text`.
    fn told_notes(text: &str) -> String {
        format!(
            "Your notes, .director/notes.md in your first folder, as they were when this chat \
             started or was last compacted:\n<notes path=\".director/notes.md\">\n{text}\n</notes>"
        )
    }

    /// A manager is told its notes, `.director/notes.md` in its first folder, in the chat's part;
    /// an edit waits for a checkpoint, and a compaction reloads them, naming them.
    #[tokio::test]
    async fn a_manager_is_told_its_notes_and_an_edit_waits_for_a_compaction() {
        let long = "a".repeat(100_000);
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply(&long),
            text_reply("two"),
            text_reply("Summary."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        let ws = give_folder(&h).await;
        make_manager(&h).await;
        let notes = std::path::Path::new(&ws).join(".director");
        std::fs::create_dir_all(&notes).unwrap();
        let notes = notes.join("notes.md");
        std::fs::write(&notes, "Tests: pnpm test.").unwrap();
        h.say("first").await;

        let prompt = h.system_prompt().await.unwrap();
        let told = prompt.find(&told_notes("Tests: pnpm test."));
        let chat = prompt.find("\n\nThis chat:\n");
        assert!(
            told.is_some() && chat < told,
            "the chat's part tells them: {prompt}"
        );

        std::fs::write(&notes, "Tests: cargo test.").unwrap();
        h.say("second").await;
        assert_eq!(h.request_messages(1)[0]["content"], prompt.as_str());

        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        let Some(ChatEntry::System { text, snapshot, .. }) =
            h.full_transcript_of(SESSION).await.pop()
        else {
            panic!("a fresh system entry follows the compaction");
        };
        assert!(text.contains(&told_notes("Tests: cargo test.")), "{text}");
        assert_eq!(snapshot.reloaded, ["the notes in .director/notes.md"]);
    }

    /// A chat's task list is told in its part at a checkpoint: the compaction's fresh prompt has it
    /// as it was then, while the prompt the chat had stays as it was until then. A chat that hid
    /// the tool isn't told it.
    #[tokio::test]
    async fn a_task_list_is_told_at_a_compaction_and_not_before() {
        let long = "a".repeat(100_000);
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply(&long),
            text_reply("two"),
            text_reply("Summary."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        h.say("first").await;
        let prompt = h.system_prompt().await.unwrap();
        assert!(!prompt.contains("Your task list"), "{prompt}");

        let tasks = json!([
            { "title": "Add the API route", "status": "working", "agent": 7, "note": "wait" },
            { "title": "Ship", "status": "pending", "agent": null, "note": null },
        ])
        .to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET tasks = ?2 WHERE id = ?1",
                rusqlite::params![SESSION, tasks],
            )
        })
        .await
        .unwrap();
        h.say("second").await;
        assert_eq!(h.request_messages(1)[0]["content"], prompt.as_str());

        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        let Some(ChatEntry::System { text, .. }) = h.full_transcript_of(SESSION).await.pop() else {
            panic!("a fresh system entry follows the compaction");
        };
        let told = "Your task list, as it was when this chat was last compacted (tasks_update \
                    has newer ones in the conversation):\n<tasks>\n\
                    - [working] Add the API route (agent #7): wait\n- [pending] Ship\n</tasks>";
        let chat = text.find("\n\nThis chat:\n");
        let at = text.find(told);
        assert!(
            at.is_some() && chat < at,
            "the chat's part tells it: {text}"
        );

        // Without the tool to change it, a chat isn't told it.
        let mut context = ChatContext::default();
        context.set_tasks(&[crate::tasks::Task {
            title: "x".into(),
            status: crate::tasks::TaskStatus::Done,
            agent: None,
            note: None,
        }]);
        assert_eq!(context.tasks_text, None);
    }

    /// A manager whose notes can't be read (none are written yet) is told why, and a worker in
    /// the same folder isn't told the manager's notes.
    #[tokio::test]
    async fn a_manager_without_notes_is_told_why_and_a_worker_in_its_folder_isnt_told_them() {
        let h = harness(vec![]).await;
        let ws = give_folder(&h).await;
        make_manager(&h).await;
        let (manager, _) = h.chat.session_context(SESSION).await.unwrap();
        assert_eq!(
            context::system_parts(&manager).chat.split("\n\n").nth(1),
            Some(
                "Your notes, .director/notes.md in your first folder, weren't read: \
                 .director/notes.md does not exist."
            )
        );

        let notes = std::path::Path::new(&ws).join(".director");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("notes.md"), "Tests: pnpm test.").unwrap();
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, worker],
            )
        })
        .await
        .unwrap();
        let (hired, _) = h.chat.session_context(worker).await.unwrap();
        assert_eq!(hired.snapshot.manager_notes, None);
        assert!(!context::system_parts(&hired).concat().contains("pnpm test"));
    }

    /// A compaction reloads the notes, the memory pages, the wiki's index and the machines' About
    /// lines, which waited since the chat's last checkpoint, and names each.
    #[tokio::test]
    async fn a_compaction_reloads_the_notes_the_wiki_index_and_the_machines() {
        let long = "a".repeat(100_000);
        let h = priced_harness(
            vendor_model_prices(),
            vec![text_reply(&long), text_reply("ok"), text_reply("Summary.")],
        )
        .await;
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        let set = |memory: &'static str, index: &'static str, about: &'static str| {
            h.db.call(move |conn| {
                let by = wiki::Author::Person(user);
                let limits = crate::storage::Limits::DEFAULT;
                let personal = teams::personal(conn, user)?.expect("a personal team").id;
                let memory_path = notes::Note::Memory.path();
                wiki::write(conn, limits, personal, &memory_path, Some(memory), by, None)?
                    .expect("the note is written");
                let page = format!("# Director: {memory}");
                let page_path = "notes/memory/projects/director";
                wiki::write(conn, limits, personal, page_path, Some(&page), by, None)?
                    .expect("the memory page is written");
                wiki::write(conn, limits, team, wiki::INDEX, Some(index), by, None)?
                    .expect("the index is written");
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash, about)
                     VALUES (?1, 'TOWER', 'windows', 'h', ?2)
                     ON CONFLICT DO NOTHING",
                    rusqlite::params![user.0, about],
                )?;
                conn.execute("UPDATE machines SET about = ?1", [about])
                    .map(|_| ())
            })
        };
        set("Ships Fridays.", "- how/build", "Builds.")
            .await
            .unwrap();
        let body = json!({ "text": "hi" });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let id = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;
        set("Ships Thursdays.", "- how/release", "GPU work.")
            .await
            .unwrap();
        h.say_in(id, "and now?").await;
        let prompt = frozen_prompt(&h, id).await;
        assert!(prompt.contains("Ships Fridays.") && !prompt.contains("Thursdays"));
        assert!(prompt.contains("\n- memory/projects/director: Director: Ships Fridays."));

        h.chat.compact(h.mine(id).await, None).await.unwrap();
        h.chat.wait_for_turn(id).await;
        let Some(ChatEntry::System { text, snapshot, .. }) = h.full_transcript_of(id).await.pop()
        else {
            panic!("a fresh system entry follows the compaction");
        };
        for now in [
            "Ships Thursdays.",
            "- memory/projects/director: Director: Ships Thursdays.",
            "- how/release",
            "- TOWER (windows): GPU work.",
        ] {
            assert!(text.contains(now), "{now}: {text}");
        }
        assert_eq!(
            snapshot.reloaded,
            [
                "the memory note",
                "the machines",
                "the memory pages",
                "the wiki's index"
            ]
        );
    }

    /// A compaction whose machine can't read the folders keeps the files the chat had, and its
    /// fresh system entry says why.
    #[tokio::test]
    async fn a_compaction_on_an_offline_machine_keeps_the_files_and_says_why() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            text_reply("ok"),
            text_reply("Summary."),
        ])
        .await;
        let ws = give_folder(&h).await;
        std::fs::write(std::path::Path::new(&ws).join("AGENTS.md"), "Use tabs.").unwrap();
        h.say("first").await;
        h.say("second").await;
        // Moved to a machine that never links.
        let user = h.user;
        h.db.call(move |conn| {
            let desk: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash)
                 VALUES (?1, 'Desk', 'linux', 'h') RETURNING id",
                [user.0],
                |row| row.get(0),
            )?;
            conn.execute(
                "UPDATE chat_sessions SET machine_id = ?1 WHERE id = ?2",
                rusqlite::params![desk, SESSION],
            )
            .map(|_| ())
        })
        .await
        .unwrap();

        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        h.chat.wait_for_turn(SESSION).await;
        let Some(ChatEntry::System { text, snapshot, .. }) =
            h.full_transcript_of(SESSION).await.pop()
        else {
            panic!("a fresh system entry follows the compaction");
        };
        assert!(text.contains("Use tabs."), "{text}");
        assert!(
            snapshot.problems.iter().any(|why| why.contains("Desk")),
            "{:?}",
            snapshot.problems
        );
    }

    #[tokio::test]
    async fn a_session_from_before_system_prompts_gets_one_with_its_next_message() {
        let h = harness(vec![text_reply("now")]).await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, SESSION, "before", None)?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, text, model, tool_calls, provider,
                                           parent_id)
                 VALUES (?1, 'assistant', 'old', 'm', '[]', 'openrouter',
                         (SELECT head_id FROM chat_sessions WHERE id = ?1))",
                [SESSION],
            )
        })
        .await
        .unwrap();
        h.say("after").await;

        assert_eq!(
            kinds(&h.full_transcript_of(SESSION).await),
            ["user", "assistant", "user", "system", "assistant"]
        );
        let messages = h.request_messages(0);
        assert_eq!(
            messages[0]["content"],
            h.system_prompt().await.unwrap().as_str()
        );
        assert_eq!(messages.len(), 4, "the prompt, before, old, after");
    }

    /// A chat offered the wiki is told its team's index in its system prompt; a new revision
    /// waits for a checkpoint. One with the wiki hidden isn't told.
    #[tokio::test]
    async fn a_chat_is_told_its_teams_wiki_index_and_a_change_waits() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        let index = move |text: &'static str| {
            let by = wiki::Author::Person(user);
            move |conn: &mut rusqlite::Connection| {
                wiki::write(
                    conn,
                    crate::storage::Limits::DEFAULT,
                    team,
                    wiki::INDEX,
                    Some(text),
                    by,
                    None,
                )
                .map(|_| ())
            }
        };
        h.db.call(index("- how/build: building")).await.unwrap();
        h.say("one").await;
        let prompt = h.request_messages(0)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            prompt.ends_with("<wiki_index revision=\"1\">\n- how/build: building\n</wiki_index>"),
            "{prompt}"
        );

        h.db.call(index("- how/build: building\n- how/release: releasing"))
            .await
            .unwrap();
        h.say("two").await;
        let second = h.request_messages(1);
        assert_eq!(second[0]["content"], prompt.as_str());
        assert_eq!(second.last().unwrap()["content"], "two");

        let other = h.new_session("vendor/model").await;
        patch_tools(&h, other, json!({ "hidden_toolsets": ["wiki"] })).await;
        h.say_in(other, "three").await;
        let prompt = h.request_messages(2)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!prompt.contains("wiki_index"), "{prompt}");
    }

    /// Writes `h.user`'s note `note` as they would in its editor.
    async fn write_note(h: &Harness, note: notes::Note, text: &'static str) {
        let user = h.user;
        h.db.call(move |conn| {
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            let by = wiki::Author::Person(user);
            wiki::write(
                conn,
                crate::storage::Limits::DEFAULT,
                team,
                &note.path(),
                Some(text),
                by,
                None,
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    }

    /// `h.user`'s note `note` as it is now, if it has any text.
    async fn note_of(h: &Harness, note: notes::Note) -> Option<String> {
        let user = h.user;
        h.db.call(move |conn| {
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            Ok(wiki::read(conn, team, &note.path())?.map(|page| page.text))
        })
        .await
        .unwrap()
    }

    /// The system prompt `session`'s branch froze.
    async fn frozen_prompt(h: &Harness, session: i64) -> String {
        h.db.call(move |conn| chat_store::frozen(conn, session))
            .await
            .unwrap()
            .expect("a system entry")
            .system
    }

    /// A note is in a new chat's prompt; another chat's change to it waits for that chat's next
    /// checkpoint.
    #[tokio::test]
    async fn a_note_is_in_every_chats_prompt_and_its_change_waits_for_a_checkpoint() {
        let edit = json!({ "name": "memory", "old_text": "Fridays", "new_text": "Thursdays" });
        let h = priced_harness(
            vendor_model_prices(),
            vec![
                text_reply("Noted."),
                calls_reply(&[("n1", "notes_edit", &edit.to_string())]),
                text_reply("Changed."),
                text_reply("Seen."),
            ],
        )
        .await;
        write_note(&h, notes::Note::Memory, "Ships Fridays.").await;
        let new = || async {
            let body = json!({ "text": "hi" });
            let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
            let id = reply["session"]["id"].as_i64().unwrap();
            h.chat.wait_for_turn(id).await;
            id
        };
        let first = new().await;
        assert!(
            frozen_prompt(&h, first)
                .await
                .contains("<note name=\"memory\" revision=\"1\">\nShips Fridays.\n</note>")
        );
        let second = new().await;
        assert_eq!(
            note_of(&h, notes::Note::Memory).await.as_deref(),
            Some("Ships Thursdays.")
        );
        assert!(!h.full_transcript_of(second).await.is_empty());

        let prompt = frozen_prompt(&h, first).await;
        h.say_in(first, "and now?").await;
        assert_eq!(frozen_prompt(&h, first).await, prompt);
        assert!(!kinds(&h.full_transcript_of(first).await).contains(&"context"));
    }

    /// Every chat is told the account's machines, with their stored facts and About lines; a
    /// changed About waits for a checkpoint.
    #[tokio::test]
    async fn the_users_machines_are_in_a_chats_prompt_and_an_about_change_waits() {
        let h = priced_harness(
            vendor_model_prices(),
            vec![text_reply("Hi."), text_reply("Seen.")],
        )
        .await;
        let about = |text: &'static str| {
            let user = h.user;
            h.db.call(move |conn| {
                conn.execute(
                    "INSERT INTO machines (user_id, name, os, token_hash, about)
                     VALUES (?1, 'TOWER', 'windows', 'h', ?2)
                     ON CONFLICT DO NOTHING",
                    rusqlite::params![user.0, text],
                )?;
                conn.execute("UPDATE machines SET about = ?1", [text])
                    .map(|_| ())
            })
        };
        about("Builds.").await.unwrap();
        let body = json!({ "text": "hi" });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let id = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;
        let prompt = frozen_prompt(&h, id).await;
        assert!(
            prompt.contains(
                "The user's machines (agents_overview says which are online and what each \
                 shares):\n- TOWER (windows): Builds."
            ),
            "{prompt}"
        );

        about("Builds and GPU work.").await.unwrap();
        h.say_in(id, "and now?").await;
        assert_eq!(frozen_prompt(&h, id).await, prompt);
        assert!(!kinds(&h.full_transcript_of(id).await).contains(&"context"));
    }

    /// A chat that keeps the notes is told all five and the memory pages; a No memory chat, the
    /// user's own; a hire, the user's rules and setup.
    #[tokio::test]
    async fn each_chat_is_told_the_notes_its_kind_is_told() {
        let h = priced_harness(
            vendor_model_prices(),
            vec![
                text_reply("With."),
                text_reply("Without."),
                text_reply("Hired."),
                text_reply("Reported."),
            ],
        )
        .await;
        for note in notes::Note::ALL {
            write_note(&h, note, "Something.").await;
        }
        let mut chats = Vec::new();
        for memory in [true, false] {
            let body = json!({ "text": "hi", "memory": memory });
            let (_, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
            let id = reply["session"]["id"].as_i64().unwrap();
            h.chat.wait_for_turn(id).await;
            chats.push(id);
        }
        let worker = hire(&h, chats[0], "worker", 1_000_000).await;
        brief_by_hand(&h, worker, chats[0]).await;
        h.chat.wait_for_turn(worker).await;
        h.chat.wait_idle().await;

        let told = |prompt: String| -> Vec<&'static str> {
            notes::Note::ALL
                .into_iter()
                .map(notes::Note::name)
                .filter(|name| prompt.contains(&format!("<note name=\"{name}\"")))
                .collect()
        };
        assert_eq!(
            told(frozen_prompt(&h, chats[0]).await),
            ["agents", "soul", "user", "environment", "memory"]
        );
        assert_eq!(told(frozen_prompt(&h, chats[1]).await), ["agents", "soul"]);
        assert_eq!(
            told(frozen_prompt(&h, worker).await),
            ["agents", "environment"]
        );
        let pages = "Memory pages, kept for you";
        assert!(frozen_prompt(&h, chats[0]).await.contains(pages));
        for chat in [chats[1], worker] {
            assert!(!frozen_prompt(&h, chat).await.contains(pages));
        }
    }

    /// The Director's change to the user's own notes waits for the user, whatever its policy. A
    /// chat in another team keeps them in the personal team's wiki still.
    #[tokio::test]
    async fn a_change_to_the_users_own_notes_waits_for_their_decision() {
        let write = json!({ "name": "agents", "text": "Answer in French." });
        let h = priced_harness(
            vendor_model_prices(),
            vec![
                calls_reply(&[("n1", "notes_write", &write.to_string())]),
                text_reply("Saved."),
            ],
        )
        .await;
        let second = second_team(&h).await;
        let body = json!({ "text": "Always answer in French.", "team_id": second });
        let (_, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        let id = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;
        let (_, state) = call(&app(&h), Method::GET, &format!("/sessions/{id}"), None).await;
        assert_eq!(state["session"]["awaiting_approval"], "n1");
        assert_eq!(note_of(&h, notes::Note::Agents).await, None);

        let allow = Decision {
            call_id: "n1".into(),
            allow: true,
        };
        h.chat.decide(h.mine(id).await, allow).await.unwrap();
        h.chat.wait_for_turn(id).await;
        assert_eq!(
            note_of(&h, notes::Note::Agents).await.as_deref(),
            Some("Answer in French.")
        );
    }

    /// The rules the Director sets reach a worker two levels down word for word in its system
    /// prompt, and the manager between, which is told its hires get them too; no hire can set
    /// them; an empty call clears them.
    #[tokio::test]
    async fn the_directors_rules_reach_every_level_word_for_word() {
        let rules = "End every report with the line PELICAN.\n\nNever edit vendor/.";
        let set = json!({ "rules": format!("  {rules}\n") }).to_string();
        let clear = json!({ "rules": "" }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("r1", "rules_set", &set)]),
            text_reply("Set."),
            calls_reply(&[("r2", "rules_set", &clear)]),
            text_reply("Cleared."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 10_000_000).await;
        let worker = hire(&h, manager, "worker", 1_000_000).await;

        let got = results(&h.say("These are the rules.").await);
        assert_eq!(
            got[0].1,
            "Set. From its next message on, every agent in this chat is told these rules word \
             for word: you, the 2 hired so far, and any hired later."
        );
        let chat_part = |id: i64| {
            let chat = std::sync::Arc::clone(&h.chat);
            async move {
                let (context, _) = chat.session_context(id).await.unwrap();
                context::system_parts(&context).chat
            }
        };
        for (id, hires) in [(SESSION, true), (manager, true), (worker, false)] {
            let told = chat_part(id).await;
            assert!(told.contains(&context::rules_block(rules, hires)), "{told}");
        }

        // Only the chat the user started holds them, and only the Director is offered the tool.
        let refused =
            h.db.call(move |conn| sessions::set_rules(conn, manager, Some("Mine.")))
                .await
                .unwrap();
        assert!(refused.is_err());
        let managers = crate::tools::offered_specs(&[], true, (true, false, true), true);
        assert!(managers.iter().all(|tool| tool.name != "rules_set"));

        let got = results(&h.say("No rules now.").await);
        assert!(got[1].1.starts_with("Cleared"), "{}", got[1].1);
        assert!(!chat_part(worker).await.contains("<rules>"));
    }

    /// A chat from before every chat was the Director's: its next message writes it a fresh
    /// system prompt that says so, even when no new tool would.
    #[tokio::test]
    async fn a_plain_chat_made_the_directors_is_told_so_at_its_next_message() {
        let mut h = harness(vec![
            vendor_model_prices(),
            text_reply("Plain."),
            text_reply("Director."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        h.say("first").await;
        // What migration 41 does to it; the Director's agents, notes, rules, tickets and user hidden, so no
        // tool is new.
        make_foreman(&h, SESSION, 100_000_000).await;
        set_director_tools(&h, r#"["agents","notes","rules","tickets","user"]"#, "{}").await;
        h.say("second").await;

        let systems: Vec<String> = h
            .full_transcript_of(SESSION)
            .await
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::System { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(systems.len(), 2, "{systems:?}");
        assert!(!systems[0].contains(context::FOREMAN_PROMPT));
        assert!(
            systems[1].contains(context::FOREMAN_PROMPT),
            "{}",
            systems[1]
        );
        assert_eq!(h.request_tools(1), h.request_tools(2));
    }

    /// The most characters of tool definitions a chat with the Director is offered, which every
    /// call of it carries. Measured 2026-11-19 at 26,234 characters (every built-in toolset on,
    /// a folder held, the team able to search), plus 10%, rounded. A tool or a longer description
    /// that passes it is a decision: raise this number in the same change, saying why. Raised
    /// 2026-12-03 to 29,500 for rules_set, the user's rules for every agent in a chat's tree,
    /// which briefs retold instead (`plans/tree-rules.md`). Raised 2026-12-04 to 30,100 for
    /// user_tell, the Director's message to the user while agents work, since the user no longer
    /// reads its replies to agents (`plans/shared-pages.md`). Raised 2026-12-09 to 30,700 for
    /// tickets_add, work for later that runs when its machine is free (`plans/work-queue.md`).
    /// Raised 2026-12-09 to 31,100 for tickets_add's model and tier, so an agent's ticket runs
    /// on the model its work needs, as the web form's can.
    const MOST_DIRECTOR_TOOL_CHARS: usize = 31_100;

    #[test]
    fn the_directors_tools_stay_within_their_size_limit() {
        let offered = offered(
            &ToolSettings::default(),
            (true, Some(Role::Foreman), false),
            None,
            &[],
            true,
        );
        let chars = tool_chars(&offered);
        assert!(
            chars <= MOST_DIRECTOR_TOOL_CHARS,
            "the Director's tools are {chars} characters, past {MOST_DIRECTOR_TOOL_CHARS}"
        );
    }
}
