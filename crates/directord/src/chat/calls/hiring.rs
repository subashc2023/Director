//! The `agents` toolset's calls (`agents_delegate`, `agents_overview`): hiring, briefing and
//! what a hirer is shown. Inside `chat`, so it has `Chat`'s state and what the turn engine
//! offers; the rules that need no chat (depth, reports, machine names) are in `agents`.

use std::collections::HashMap;
use std::sync::Arc;

use director_machine::Outcome;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::tool_calls::{denied, store_result};
use crate::agent_types;
use crate::agents;
use crate::auth::UserId;
use crate::budget;
use crate::chat::engine::turn::Allowed;
use crate::chat::engine::turn_call::SMALLEST_REPLY_TOKENS;
use crate::chat::engine::turns::Start;
use crate::chat::error::told;
use crate::chat::{Chat, NOT_IN_TEAM, PAUSED_MEANWHILE};
use crate::chat_completions::{CallOptions, ToolCall};
use crate::chat_store::{self, TurnKind};
use crate::compaction;
use crate::inference::Route;
use crate::machines::{self, OnMachine};
use crate::money::UsdNanos;
use crate::pins;
use crate::pricing;
use crate::providers::{self, Base};
use crate::sessions::{self, AgentRef, Paused, Role, SessionUpdate};
use crate::tasks;
use crate::tiers::{self, Tier};
use crate::tools::{self, Delegation, Hire, NewAgent, Policy, ReportWhen};

/// A brief to an agent the caller hired (`Chat::brief`).
struct Briefing<'a> {
    agent: i64,
    budget: Option<UsdNanos>,
    /// Its folders from now on, on its machine: never none.
    folders: Option<Vec<String>>,
    /// Another model for it, or a tier's: never both.
    model: Option<tools::ModelChoice>,
    tier: Option<Tier>,
    /// What it is told, as written.
    text: &'a str,
    /// Whether its reports wake its hirer at once from now on, if the call says.
    report: Option<ReportWhen>,
}

impl Chat {
    /// Runs `call`, an `agents_delegate` of agent `session` (whose `settings` these are): hires a
    /// new agent (`hire`) or briefs one the session hired (`brief`). Each stores the call's result
    /// with its effect in one transaction, so after a crash the call either took effect or never
    /// ran. What it names that can't be is an error result the model can read, and changes nothing.
    pub(super) async fn delegate(
        self: &Arc<Self>,
        session: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        delegation: Delegation,
    ) -> rusqlite::Result<()> {
        let done = match delegation.to {
            Hire::New(new) => {
                let report = delegation.report;
                self.hire(session, settings, call, &delegation.brief, report, *new)
                    .await?
            }
            Hire::Agent {
                id,
                budget,
                folders,
                model,
                tier,
            } => {
                let briefing = Briefing {
                    agent: id,
                    budget,
                    folders,
                    model,
                    tier,
                    text: &delegation.brief,
                    report: delegation.report,
                };
                self.brief(session, settings, call, briefing).await?
            }
        };
        if let Err(why) = done {
            store_result(&self.db, session, call, Outcome::error(why), None).await?;
        }
        Ok(())
    }

    /// Why a new hire's `budget` can't pay for its first call, if it can't: the brief's tokens at
    /// its model's prompt price and the shortest reply a call is cut to (`SMALLEST_REPLY_TOKENS`,
    /// or its own limit if less) at its reply price. The system prompt isn't counted, so a real
    /// call costs more and no hire that could work is refused. A free or unpriced model has no
    /// floor. Run 10 of the swarm eval hired a "placeholder" with $0.01, which paused before its
    /// first call.
    async fn budget_floor(
        &self,
        route: &Route,
        model: &str,
        brief: &str,
        (budget, options): (UsdNanos, CallOptions),
    ) -> Option<String> {
        let prompt = compaction::tokens(brief.chars().count());
        let reply = options
            .max_output_tokens
            .map_or(SMALLEST_REPLY_TOKENS, |set| set.min(SMALLEST_REPLY_TOKENS));
        let floor = self
            .inference
            .worst_case(route, model, prompt, reply)
            .await
            .ok()?;
        if budget >= floor {
            return None;
        }
        // Up to the cent, as a person would give it.
        const CENT: i64 = 10_000_000;
        let shown = UsdNanos::from_nanos(floor.nanos().saturating_add(CENT - 1) / CENT * CENT)
            .unwrap_or(floor);
        Some(format!(
            "budget_usd ${budget} can't pay for one call to {model}: its brief and shortest \
             reply ({reply} tokens) can cost ${shown}. A budget is a cap, not a charge: what the \
             hire doesn't spend stays yours"
        ))
    }

    /// Hires `new` for agent `parent`: a chat in its account and team, with its tool settings,
    /// and its machine, folders and model unless `new` names others. The brief, naming `parent`,
    /// is queued with the hire and the call's result, and wakes it (`wake`) once they're stored.
    /// Nothing is hired once `parent` is paused, as by a Stop while this call ran. A `new_folder`
    /// is made after every other check, and replaces the hirer's folders; when the hire fails
    /// after that, the folder stays and the error names it.
    async fn hire(
        self: &Arc<Self>,
        parent: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        brief: &str,
        report: Option<ReportWhen>,
        new: NewAgent,
    ) -> rusqlite::Result<Result<(), String>> {
        let started = Instant::now();
        let (Some(user), Some(team), Some(own)) = (settings.user, settings.team, settings.budget)
        else {
            return Ok(Err(format!("not run: {NOT_IN_TEAM}")));
        };
        if new.budget > own {
            return Ok(Err(format!(
                "budget_usd is more than your own budget of ${own}"
            )));
        }
        let (hirer, depth, frozen) = self
            .db
            .call(move |conn| {
                // The spec the hirer's calls send, which says whether a title is needed.
                let frozen = chat_store::frozen(conn, parent)?.and_then(|frozen| {
                    let mut specs = frozen.tools.into_iter();
                    specs.find(|spec| tools::canonical(&spec.name) == "agents_delegate")
                });
                Ok((
                    agents::agent(conn, parent)?,
                    agents::depth(conn, parent)? + 1,
                    frozen,
                ))
            })
            .await?;
        let Some((hirer, _)) = hirer else {
            return Ok(Err("only an agent hires".into()));
        };
        let title = match new.title {
            Some(title) => sessions::title_from(&title),
            None if tools::title_needed(frozen.as_ref()) => {
                return Ok(Err(format!(
                    "title is needed to hire: a few words that name the job, at most {} \
                     characters",
                    tools::MAX_TITLE_CHARS
                )));
            }
            None => tools::fallback_title(brief),
        };
        // Its type, read now from where it came from, so the newest version: one the hirer's
        // prompt lists, or with none named the plain role's.
        let (kinds, unread) = self.hirable(settings).await?;
        let named = new.agent_type.as_deref().unwrap_or(match new.role {
            Some(Role::Manager) => "manager",
            _ => "worker",
        });
        let Some(kind) = kinds.into_iter().find(|kind| kind.name == named) else {
            let why = unread.map_or_else(String::new, |why| {
                format!(" (your folders' types couldn't be read: {why})")
            });
            return Ok(Err(format!(
                "no agent type named {named:?}; your system prompt lists them{why}"
            )));
        };
        let role = match new.role {
            Some(role) if role != kind.role => {
                let its = match kind.role {
                    Role::Manager => "manager",
                    Role::Worker | Role::Foreman => "worker",
                };
                return Ok(Err(format!(
                    "{} is a {its} type: leave role out, or name another type",
                    kind.name
                )));
            }
            Some(role) => role,
            None => kind.role,
        };
        if let Err(why) = agents::check_depth(depth, role) {
            return Ok(Err(why));
        }
        let machine = match new.machine {
            None => settings.machine.clone(),
            Some(name) if name == agents::THIS_COMPUTER => None,
            Some(name) => match self.machine_named(user, &name).await? {
                Some(machine) => Some(machine),
                None => {
                    return Ok(Err(format!(
                        "no machine named {name:?}; agents_overview lists them"
                    )));
                }
            },
        };
        let same_machine =
            machine.as_ref().map(|m| m.id) == settings.machine.as_ref().map(|m| m.id);
        let folders = match new.folders {
            Some(raw) => match self.check_folders(user, machine.as_ref(), raw).await {
                Ok(folders) => folders,
                Err(err) => return told(err).map(Err),
            },
            // A new folder is to give it less reach than its hirer's.
            None if same_machine && new.new_folder.is_none() => settings.folders.clone(),
            None => Vec::new(),
        };
        let most = director_machine::folders::MAX_FOLDERS;
        if new.new_folder.is_some() && folders.len() >= most {
            return Ok(Err(format!(
                "a chat holds at most {most} folders, new_folder included"
            )));
        }
        // The call's model or tier, else the type's. A tier is the model the account chose for
        // it; one it hasn't set, like a type that inherits, is the hirer's own.
        let tiers = self.db.call(move |conn| tiers::load(conn, user)).await?;
        let chosen = match (new.model, new.tier) {
            (Some(model), _) => Some(model),
            (None, Some(tier)) => tiers.get(tier).cloned(),
            (None, None) => agent_types::model_choice(&kind.model, &tiers),
        };
        // A harness's `on`, when the choice is one: checked once its machine is known, below.
        let mut harness_on = None;
        let (provider, model, model_machine) = match chosen {
            None => match &settings.model_machine {
                Ok(machine) => (
                    settings.provider.clone(),
                    settings.model.clone(),
                    machine.clone(),
                ),
                Err(why) => return Ok(Err(why.to_string())),
            },
            Some(choice) => match self.resolve_choice(user, team.id, choice).await? {
                Ok(resolved) => {
                    harness_on = resolved.harness_on;
                    (
                        resolved.provider.id.to_owned(),
                        resolved.model,
                        resolved.machine,
                    )
                }
                Err(why) => return Ok(Err(why)),
            },
        };
        let Some(provider_def) = providers::find(&provider) else {
            return Ok(Err(format!("provider {provider} is no longer available")));
        };
        let route = Route {
            team,
            provider: provider_def,
            machine: model_machine.clone(),
        };
        if let Base::Harness(harness) = provider_def.base {
            let on = harness_on.flatten();
            let has_folders = !folders.is_empty() || new.new_folder.is_some();
            if let Err(why) = harness_hire(role, machine.as_ref(), on.as_deref(), has_folders) {
                return Ok(Err(format!("{}{why}", provider_def.label)));
            }
            let id = machine.as_ref().map_or(0, |machine| machine.id);
            let ready = self
                .db
                .call(move |conn| machines::harness_ready(conn, id, harness))
                .await?;
            if let Err(why) = ready {
                return Ok(Err(why.to_string()));
            }
        } else if let Err(why) = self.inference.ready(&route) {
            return Ok(Err(why.to_string()));
        }
        let same_model = provider == settings.provider
            && model == settings.model
            && settings.model_machine.as_ref().is_ok_and(|own| {
                own.as_ref().map(|m| m.id) == model_machine.as_ref().map(|m| m.id)
            });
        // Its thinking level and reply limit are the hirer's, when it's on the hirer's model.
        let options = if same_model {
            settings.options
        } else {
            CallOptions::default()
        };
        if !matches!(provider_def.base, Base::Harness(_))
            && let Some(why) = self
                .budget_floor(&route, &model, brief, (new.budget, options))
                .await
        {
            return Ok(Err(why));
        }
        let model_place = match model_machine.clone() {
            Some(on) => {
                let team = team.id;
                let label = self
                    .db
                    .call(move |conn| agents::machine_label(conn, user, team, &on))
                    .await?;
                format!(" on {label}")
            }
            None => String::new(),
        };
        let text = format!("Brief from {hirer}:\n\n{brief}");
        // Never wider than the hirer's: a type's tools only take away, MCP tools on its machine
        // included.
        let mcp = match machine.as_ref().map(|m| m.id) {
            Some(id) if kind.tools.is_some() => {
                self.db
                    .call(move |conn| machines::mcp_servers(conn, id))
                    .await?
            }
            _ => Vec::new(),
        };
        let tools = agent_types::narrowed(&settings.tools, kind.tools.as_deref(), &mcp);
        // A harness works by running commands: one that may not can't be a harness worker.
        if providers::harness_of(&provider).is_some()
            && (tools.is_hidden("shell") || tools.policy("shell_run") == Policy::Deny)
        {
            return Ok(Err(format!(
                "{} works by running commands, and this hire's shell_run would be hidden or \
                 denied: hire it with a type that keeps the shell, or on a model",
                provider_def.label
            )));
        }
        // Made last, so a hire refused for anything else leaves no folder behind. Checked again
        // with the given folders, which it mustn't overlap.
        let (folders, made) = match new.new_folder {
            None => (folders, None),
            Some(folder) => {
                let made = match self.make_folder(user, machine.as_ref(), folder).await? {
                    Ok(made) => made,
                    Err(why) => return Ok(Err(why)),
                };
                let all = folders.into_iter().chain([made.clone()]).collect();
                match self.check_folders(user, machine.as_ref(), all).await {
                    Ok(all) => (all, Some(made)),
                    Err(err) => {
                        let why = told(err)?;
                        return Ok(Err(format!("made {made}, which stays; {why}")));
                    }
                }
            }
        };
        let place = format!(
            "on {}{}, with {} {}{}",
            machine.as_ref().map_or(agents::THIS_COMPUTER, |m| &m.name),
            match folders.is_empty() {
                true => " with no folders".to_owned(),
                false => format!(" in {}", folders.join(", ")),
            },
            provider,
            model,
            model_place,
        );
        let made_it = made
            .as_ref()
            .map_or_else(String::new, |made| format!("Made {made}. "));
        let as_kind = match kind.name.as_str() {
            "worker" | "manager" => String::new(),
            name => format!(" as a {name}"),
        };
        let hired_as = kind.hired_as();
        let budget = new.budget;
        let machine_id = machine.as_ref().map(|m| m.id);
        let model_machine_id = model_machine.as_ref().map(|m| m.id);
        let call = call.clone();
        let hired = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                // Stop's pause can come while this call runs, and would never reach the new agent.
                if sessions::paused(&tx, parent)?.is_some() {
                    return Ok(None);
                }
                let owner = sessions::Owner { user, team };
                let created =
                    sessions::create(&tx, owner, &title, &model, &tools, &provider, options)?;
                let mut child =
                    sessions::make_hired(&tx, created.id, (role, &hired_as), budget, parent)?;
                if !folders.is_empty() || machine_id.is_some() || model_machine_id.is_some() {
                    let changes = sessions::Changes {
                        folders: (!folders.is_empty() || machine_id.is_some()).then_some(
                            sessions::Folders {
                                machine_id,
                                paths: &folders,
                            },
                        ),
                        model_machine_id: model_machine_id.map(Some),
                        ..Default::default()
                    };
                    child = sessions::update(&tx, user, child.id, &changes)?
                        .expect("the session was created in this transaction");
                }
                chat_store::queue_from(&tx, child.id, parent, &text)?;
                sessions::follow(&tx, child.id, &text)?;
                if report == Some(ReportWhen::AtOnce) {
                    sessions::report_at_once(&tx, child.id, true)?;
                }
                let agent = AgentRef {
                    id: child.id,
                    title: child.title,
                    role,
                };
                let result = format!(
                    "{made_it}Hired {agent}{as_kind} {place}, and a budget of ${budget}. Its report \
                     comes back to you as a message when its turn ends."
                );
                let outcome = Outcome::ok(result);
                chat_store::insert_tool_result(
                    &tx,
                    parent,
                    &call,
                    &outcome,
                    Some(started.elapsed()),
                )?;
                tx.commit()?;
                Ok(Some(child.id))
            })
            .await?;
        let Some(child) = hired else {
            let stays =
                made.map_or_else(String::new, |made| format!(" (made {made}, which stays)"));
            return Ok(Err(format!("{PAUSED_MEANWHILE}{stays}")));
        };
        self.wake(child).await?;
        Ok(Ok(()))
    }

    /// Briefs agent `briefing.agent`, which agent `session` hired, with the brief (naming
    /// `session`), gives it a new budget when one is given, and resumes it if it was paused:
    /// queued for its running turn's next step, or a turn on it starts (`wake`). With folders it
    /// is moved to them, checked as a hire's are (`check_folders`, on its machine), and with a
    /// model or tier to that model (`switch_model`), each first; its chat gets a notice saying
    /// who did. Nothing changes once `session` is paused, as by a Stop while this call ran.
    async fn brief(
        self: &Arc<Self>,
        session: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        briefing: Briefing<'_>,
    ) -> rusqlite::Result<Result<(), String>> {
        let started = Instant::now();
        let Briefing {
            agent: id,
            budget,
            folders,
            model,
            tier,
            text: brief,
            report,
        } = briefing;
        let (Some(user), Some(own)) = (settings.user, settings.budget) else {
            return Ok(Err(format!("not run: {NOT_IN_TEAM}")));
        };
        let not_yours =
            move || format!("agent {id} isn't one you hired; agents_overview lists yours");
        let (hire, below) = self
            .db
            .call(move |conn| {
                Ok(match agents::hire(conn, session, id)? {
                    Some(hire) => (Some(hire), None),
                    None => (None, agents::hired_below(conn, session, id)?),
                })
            })
            .await?;
        let Some(hire) = hire else {
            // In the swarm eval the Director briefed its manager's workers nine times, in parallel.
            return Ok(Err(match below {
                Some((hired_by, own)) if hired_by.id == own.id => format!(
                    "agent {id} isn't one you hired: {own} hired it, so brief {own} to pass it on"
                ),
                Some((hired_by, own)) => format!(
                    "agent {id} isn't one you hired: {hired_by} hired it, below your {own}, so \
                     brief {own} to pass it on"
                ),
                None => not_yours(),
            }));
        };
        // A hire's budget is for its lifetime, and its hirer's may be an allowance, renewed with
        // each message: what a new budget gives is the room past what the hire has spent, so that
        // is what must fit in the hirer's own. Each call is still checked against every budget
        // above it (`budget::reserve`).
        let spent = match budget {
            Some(budget) => {
                let spent = self
                    .db
                    .call(move |conn| budget::own(conn, id))
                    .await?
                    .map_or(UsdNanos::ZERO, |(_, spent)| spent);
                // A budget is the hire's in all, so one no higher than what it has spent leaves
                // it no call: in the company eval a Director gave four managers $0.05 each for
                // one question, a third of what each had spent, and each stopped before answering.
                if budget <= spent {
                    return Ok(Err(format!(
                        "budget_usd ${budget} would be agent {id}'s budget in all, and it has \
                         spent ${spent}: give that plus what this brief needs, or leave \
                         budget_usd out to keep the budget it has"
                    )));
                }
                if budget.checked_sub(spent).is_none_or(|room| room > own) {
                    return Ok(Err(format!(
                        "budget_usd is more than your own budget of ${own} past the ${spent} it \
                         has spent"
                    )));
                }
                spent
            }
            None => UsdNanos::ZERO,
        };
        // A hire stopped for its own budget starts its turn on a brief, and stops again at once
        // unless the brief raises it: in the swarm eval a manager "raised" a worker to the budget
        // it had. A brief without budget_usd may go: the budget it stopped for may be one above
        // it, which has been raised or renewed since.
        let stopped = self
            .db
            .call(move |conn| {
                Ok(match sessions::paused(conn, id)? {
                    Some(Paused::Budget) => budget::own(conn, id)?,
                    _ => None,
                })
            })
            .await?;
        if let (Some((current, spent)), Some(given)) = (stopped, budget)
            && given <= current
        {
            return Ok(Err(format!(
                "agent {id} is stopped for its budget, and budget_usd ${given} doesn't raise its \
                 ${current}, of which it has spent ${spent}: give more, by more than its stop said \
                 its next call was short"
            )));
        }
        // Before the model, which is stored as it is switched: a refusal here changes nothing.
        let moved = match folders {
            Some(raw) => {
                let machine = self
                    .db
                    .call(move |conn| Ok(sessions::settings(conn, id)?.machine))
                    .await?;
                match self.check_folders(user, machine.as_ref(), raw).await {
                    Ok(paths) => Some((machine.map(|machine| machine.id), paths)),
                    Err(err) => return told(err).map(Err),
                }
            }
            None => None,
        };
        let switched = match model.is_some() || tier.is_some() {
            true => match self
                .switch_model(session, settings, hire, (model, tier))
                .await?
            {
                Ok(now_on) => Some(now_on),
                Err(why) => return Ok(Err(why)),
            },
            false => None,
        };
        let brief = brief.to_owned();
        let call = call.clone();
        let briefed = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                // Again, in the transaction that changes it: the hire may be gone meanwhile.
                let (Some(_), Some((agent, _)), Some((hirer, _))) = (
                    agents::hire(&tx, session, hire.id())?,
                    agents::agent(&tx, hire.id())?,
                    agents::agent(&tx, session)?,
                ) else {
                    return Ok(Err(not_yours()));
                };
                // Stop's pause can come while this call runs: the brief would undo it.
                if sessions::paused(&tx, session)?.is_some() {
                    return Ok(Err(PAUSED_MEANWHILE.to_owned()));
                }
                let changes = sessions::Changes {
                    budget,
                    folders: moved.as_ref().map(|(machine_id, paths)| sessions::Folders {
                        machine_id: *machine_id,
                        paths,
                    }),
                    ..Default::default()
                };
                sessions::update(&tx, user, id, &changes)?;
                // A paused agent's parent may resume it: the user resumed the parent, or it had
                // stopped for a budget the brief raises.
                sessions::unpause(&tx, id)?;
                // And from the archive: the hirer wants it working again.
                sessions::unarchive(&tx, id)?;
                // Its next message writes a fresh system prompt naming them (`checkpoint`).
                let now_in = moved.map(|(_, paths)| paths.join(", "));
                if let Some(now_in) = &now_in {
                    let notice = format!("{hirer} moved this agent to {now_in}.");
                    chat_store::insert_notice(&tx, id, &notice)?;
                }
                if let Some(now_on) = &switched {
                    let notice = format!("{hirer} switched this agent's model to {now_on}.");
                    chat_store::insert_notice(&tx, id, &notice)?;
                }
                chat_store::queue_from(
                    &tx,
                    id,
                    session,
                    &format!("Brief from {hirer}:\n\n{brief}"),
                )?;
                // Its next message reads them, a checkpoint when they changed.
                sessions::follow(&tx, id, &brief)?;
                if let Some(when) = report {
                    sessions::report_at_once(&tx, id, when == ReportWhen::AtOnce)?;
                }
                let new_model = switched
                    .map(|now_on| format!(", now on {now_on}"))
                    .unwrap_or_default();
                let new_folders = now_in
                    .map(|now_in| match new_model.is_empty() {
                        true => format!(", now in {now_in}"),
                        false => format!(" in {now_in}"),
                    })
                    .unwrap_or_default();
                let new_budget = budget
                    .map(|budget| new_budget(budget, spent))
                    .unwrap_or_default();
                let result = format!(
                    "Briefed {agent}{new_model}{new_folders}{new_budget}. Its report comes back \
                     to you as a message when its turn ends."
                );
                let outcome = Outcome::ok(result);
                chat_store::insert_tool_result(
                    &tx,
                    session,
                    &call,
                    &outcome,
                    Some(started.elapsed()),
                )?;
                tx.commit()?;
                Ok(Ok(()))
            })
            .await?;
        if let Err(why) = briefed {
            return Ok(Err(why));
        }
        self.wake(id).await?;
        Ok(Ok(()))
    }

    /// Moves agent `id`, which agent `session` hired, onto `model` or the model the account chose
    /// for `tier` (one it hasn't set is `session`'s own, as for a new hire), from its next call.
    /// Checked and stored as the Config tab's change is (`update`): the model must exist, the
    /// team must be able to use its provider, and a harness worker stays on its harness. Stored
    /// before the brief goes out, so a brief refused after it leaves the new model. The text for
    /// the notice and the result, "<provider> <model>[ on <machine>]", else why not.
    async fn switch_model(
        self: &Arc<Self>,
        session: i64,
        settings: &sessions::Settings,
        hire: agents::Hire,
        (model, tier): (Option<tools::ModelChoice>, Option<Tier>),
    ) -> rusqlite::Result<Result<String, String>> {
        let id = hire.id();
        let (Some(user), Some(team)) = (settings.user, settings.team) else {
            return Ok(Err(format!("not run: {NOT_IN_TEAM}")));
        };
        let (target, tiers) = self
            .db
            .call(move |conn| {
                let target = (
                    sessions::settings(conn, id)?.machine,
                    sessions::paused(conn, session)?.is_some(),
                );
                Ok((target, tiers::load(conn, user)?))
            })
            .await?;
        let (agent_machine, hirer_paused) = target;
        if hirer_paused {
            return Ok(Err(PAUSED_MEANWHILE.to_owned()));
        }
        let chosen = match (model, tier) {
            (Some(model), _) => Some(model),
            (None, Some(tier)) => tiers.get(tier).cloned(),
            (None, None) => None,
        };
        let (provider, model, model_machine, harness_on) = match chosen {
            None => match &settings.model_machine {
                Ok(machine) => (
                    settings.provider.clone(),
                    settings.model.clone(),
                    machine.clone(),
                    None,
                ),
                Err(why) => return Ok(Err(why.to_string())),
            },
            Some(choice) => match self.resolve_choice(user, team.id, choice).await? {
                Ok(resolved) => (
                    resolved.provider.id.to_owned(),
                    resolved.model,
                    resolved.machine,
                    resolved.harness_on.flatten(),
                ),
                Err(why) => return Ok(Err(why)),
            },
        };
        // A harness worker's turns run on its own machine, which `on` may only name.
        if let Some(on) = harness_on
            && agent_machine
                .as_ref()
                .is_none_or(|machine| machine.name != on)
        {
            return Ok(Err(format!(
                "a harness worker runs on its own machine: leave on out, or name {}",
                agent_machine
                    .as_ref()
                    .map_or("its machine", |machine| machine.name.as_str())
            )));
        }
        let place = match model_machine.clone() {
            Some(on) => {
                let team = team.id;
                let label = self
                    .db
                    .call(move |conn| agents::machine_label(conn, user, team, &on))
                    .await?;
                format!(" on {label}")
            }
            None => String::new(),
        };
        let update = SessionUpdate {
            provider: Some(provider.clone()),
            model: Some(model.clone()),
            model_machine_id: model_machine.map(|machine| Some(machine.id)),
            ..Default::default()
        };
        let hire = match self.owned(user, id).await {
            Ok(hire) => hire,
            Err(err) => return told(err).map(Err),
        };
        match self.update(hire, update).await {
            Ok(_) => Ok(Ok(format!("{provider} {model}{place}"))),
            Err(err) => told(err).map(Err),
        }
    }

    /// Runs `call`, an `agents_decide` of agent `session`: answers the ask of agent
    /// `decision.agent`, which `session` must hold (`agents::holds`).
    /// - Allow resumes the asker's turn at the call, as the user's Allow does, but as an agent's
    ///   turn: it counts against the tree's turns without the user (`count_unattended`), and past
    ///   them the ask goes to the user instead. A paused asker is the user's to resume.
    /// - Deny gives the call an error result naming `session` and ends the asker's turn, which
    ///   reports to its hirer.
    /// - Pass moves the ask up (`agents::decider_from`): queued in the next holder's chat, which it
    ///   wakes, or left to the user.
    ///
    /// Each change is one transaction with the call's result and a notice in the asker's chat, and
    /// counts only while `session` still holds the ask (`agents::decided`, `agents::passed`), so
    /// the user's answer, or anyone's before, wins over a stale one. None is the user's word.
    pub(super) async fn decide_for(
        self: &Arc<Self>,
        session: i64,
        call: &ToolCall,
        decision: tools::AskDecision,
    ) -> rusqlite::Result<()> {
        let started = Instant::now();
        let tools::AskDecision {
            agent,
            call_id,
            ruling,
            note,
        } = decision;
        let found = {
            let call_id = call_id.clone();
            self.db
                .call(move |conn| {
                    if !agents::holds(conn, session, agent, &call_id)? {
                        return Ok(None);
                    }
                    let (Some((asker, _)), Some((decider, above))) =
                        (agents::agent(conn, agent)?, agents::agent(conn, session)?)
                    else {
                        return Ok(None);
                    };
                    Ok(Some((
                        asker,
                        decider,
                        above,
                        sessions::paused(conn, agent)?,
                    )))
                })
                .await?
        };
        let stale = || {
            format!(
                "agent #{agent} doesn't wait on call {call_id:?} for you: it was decided already, \
                 or the ask isn't yours; agents_overview shows who holds each one"
            )
        };
        let Some((asker, decider, above, paused)) = found else {
            return store_result(&self.db, session, call, Outcome::error(stale()), None).await;
        };
        let said = note
            .as_deref()
            .map_or(String::new(), |note| format!(": {note}"));
        let call = call.clone();
        match ruling {
            tools::Ruling::Allow => {
                if paused.is_some() {
                    let why = format!(
                        "{asker} is paused, and only the user can resume it: pass the ask to leave \
                         it to them"
                    );
                    return store_result(&self.db, session, &call, Outcome::error(why), None).await;
                }
                let Ok(reservation) = self.reserve(agent) else {
                    let why = format!("{asker} is busy; decide once its turn ends");
                    return store_result(&self.db, session, &call, Outcome::error(why), None).await;
                };
                let allowed = Allowed {
                    call_id: call_id.clone(),
                    agent: Some(decider.to_string()),
                    note: note.clone(),
                    hired: true,
                };
                let waited = call_id.clone();
                let stored = call.clone();
                let launched = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        if !agents::decided(&tx, session, agent, &waited)? {
                            return Ok(None);
                        }
                        let (launched, result) = match sessions::count_unattended(&tx, agent)? {
                            Ok(()) => {
                                chat_store::insert_notice(
                                    &tx,
                                    agent,
                                    &format!("Allowed by {decider}{said}"),
                                )?;
                                chat_store::begin_turn(&tx, agent, TurnKind::Messages)?;
                                let result = format!(
                                    "Allowed: {asker} runs the call now, and its report comes \
                                     back as usual."
                                );
                                (true, result)
                            }
                            // Agents ran their turns without the user: this one is theirs.
                            Err(turns) => {
                            sessions::set_awaiting(&tx, agent, &waited, None)?;
                            chat_store::insert_notice(
                                &tx,
                                agent,
                                &format!(
                                    "{PASSED}{decider} to the user: agents in this tree have run \
                                     {turns} turns since the user last wrote.",
                                    PASSED = agents::PASSED
                                ),
                            )?;
                            let result = format!(
                                "Not run: agents below the user's chat have run {turns} turns \
                                 since they last wrote, so the user decides this ask."
                            );
                            (false, result)
                            }
                        };
                        let outcome = Outcome::ok(result);
                        let ran_for = Some(started.elapsed());
                        chat_store::insert_tool_result(&tx, session, &stored, &outcome, ran_for)?;
                        tx.commit()?;
                        Ok(Some(launched))
                    })
                    .await?;
                match launched {
                    Some(true) => self.launch(reservation, agent, Start::Approved(allowed)),
                    Some(false) => {
                        drop(reservation);
                        self.list_changed();
                    }
                    None => {
                        drop(reservation);
                        let why = stale();
                        store_result(&self.db, session, &call, Outcome::error(why), None).await?;
                    }
                }
                Ok(())
            }
            tools::Ruling::Deny => {
                // Its turn goes on from the denial, in the slot claimed here.
                let Ok(reservation) = self.reserve(agent) else {
                    let why = format!("{asker} is busy; decide once its turn ends");
                    return store_result(&self.db, session, &call, Outcome::error(why), None).await;
                };
                let waited = call_id.clone();
                let stored = call.clone();
                let goes_on = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        if !agents::decided(&tx, session, agent, &waited)? {
                            return Ok(None);
                        }
                        for (_, pending) in chat_store::unanswered_calls(&tx, agent)? {
                            let why = match pending.id == waited {
                                true => denied(&decider.to_string(), note.as_deref()),
                                false => "not run: an earlier call was denied".to_owned(),
                            };
                            let outcome = Outcome::error(why);
                            chat_store::insert_tool_result(&tx, agent, &pending, &outcome, None)?;
                        }
                        // Not while the user holds it paused, nor once agents in its tree have
                        // run their turns without the user: then it ends, as an ask passed to the
                        // user would wait.
                        let ended = match sessions::paused(&tx, agent)? {
                            Some(_) => Some(format!("{asker} is paused")),
                            None => sessions::count_unattended(&tx, agent)?.err().map(|turns| {
                                format!(
                                    "agents below the user's chat have run {turns} turns since \
                                     they last wrote"
                                )
                            }),
                        };
                        let result = match &ended {
                            None => {
                                chat_store::insert_notice(
                                    &tx,
                                    agent,
                                    &format!("Denied by {decider}{said}"),
                                )?;
                                chat_store::begin_turn(&tx, agent, TurnKind::Messages)?;
                                format!(
                                    "Denied: {asker} has your note as the call's error and goes \
                                     on; its report comes back as usual."
                                )
                            }
                            Some(why) => {
                                chat_store::insert_notice(
                                    &tx,
                                    agent,
                                    &format!("Stopped: a tool call was denied by {decider}."),
                                )?;
                                sessions::touch(&tx, agent)?;
                                format!(
                                    "Denied: {asker}'s call has your note as its error, and its \
                                     turn ended, since {why}; its report comes back as usual."
                                )
                            }
                        };
                        let outcome = Outcome::ok(result);
                        let ran_for = Some(started.elapsed());
                        chat_store::insert_tool_result(&tx, session, &stored, &outcome, ran_for)?;
                        tx.commit()?;
                        Ok(Some(ended.is_none()))
                    })
                    .await?;
                match goes_on {
                    Some(true) => self.launch(reservation, agent, Start::Message),
                    Some(false) => {
                        drop(reservation);
                        // A denial that runs no turn: an agent reports when a turn of its ends,
                        // and this is where its turn ended.
                        if let Some(reported) = self.report(agent).await? {
                            self.pass_on(reported, agent).await?;
                        }
                    }
                    None => {
                        drop(reservation);
                        let why = stale();
                        store_result(&self.db, session, &call, Outcome::error(why), None).await?;
                    }
                }
                Ok(())
            }
            tools::Ruling::Pass => {
                let waited = call_id.clone();
                let stored = call.clone();
                let passed = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        let to = agents::decider_from(&tx, above)?;
                        if !agents::passed(&tx, session, agent, &waited, to)? {
                            return Ok(None);
                        }
                        let whom = match to {
                            agents::Holder::User => "the user".to_owned(),
                            agents::Holder::Agent(next) => agents::agent(&tx, next)?
                                .map_or_else(|| format!("chat #{next}"), |(a, _)| a.to_string()),
                        };
                        chat_store::insert_notice(
                            &tx,
                            agent,
                            &format!("{}{decider} to {whom}{said}", agents::PASSED),
                        )?;
                        if let agents::Holder::Agent(next) = to {
                            let pending = chat_store::unanswered_calls(&tx, agent)?
                                .into_iter()
                                .map(|(_, pending)| pending)
                                .find(|pending| pending.id == waited);
                            if let Some(pending) = pending {
                                let text = agents::ask_text(&tx, agent, &pending)?;
                                chat_store::queue_from(&tx, next, agent, &text)?;
                            }
                        }
                        let outcome = Outcome::ok(format!("Passed to {whom}."));
                        let ran_for = Some(started.elapsed());
                        chat_store::insert_tool_result(&tx, session, &stored, &outcome, ran_for)?;
                        tx.commit()?;
                        Ok(Some(to))
                    })
                    .await?;
                match passed {
                    None => {
                        store_result(&self.db, session, &call, Outcome::error(stale()), None).await
                    }
                    Some(agents::Holder::Agent(next)) => {
                        self.wake(next).await?;
                        Ok(())
                    }
                    Some(agents::Holder::User) => {
                        self.list_changed();
                        Ok(())
                    }
                }
            }
        }
    }

    /// `user`'s machine called `name`.
    async fn machine_named(&self, user: UserId, name: &str) -> rusqlite::Result<Option<OnMachine>> {
        let name = name.to_owned();
        self.db
            .call(move |conn| agents::machine_named(conn, user, &name))
            .await
    }

    /// The `agents_overview` of agent `session` (whose `settings` these are): its budget, the
    /// account's machines and those shared with its team (for models only, as `gufo (Ana)`), the
    /// models it may hire with (its own and the account's pinned ones) with their prices and
    /// windows, and the agents it hired with what each is doing. Money in dollars.
    pub(super) async fn overview(
        &self,
        session: i64,
        settings: &sessions::Settings,
    ) -> rusqlite::Result<Outcome> {
        let (Some(user), Some(team)) = (settings.user, settings.team) else {
            return Ok(Outcome::error(format!("not run: {NOT_IN_TEAM}")));
        };
        let this_computer = self
            .env
            .machines
            .this_computer_refusal(user)
            .await?
            .is_none();
        // A chat with the Director sees every agent of the account's; a manager, those below it.
        let scope = match settings.role {
            Some(Role::Foreman) => agents::Scope::Account(user),
            _ => agents::Scope::Below(session),
        };
        let busy = self.lock().busy();
        let ((own, in_all, yourself), machines, shared, (pins, tiers), (board, itself)) = self
            .db
            .call(move |conn| {
                let machines: Vec<(i64, String, String)> = conn
                    .prepare("SELECT id, name, os FROM machines WHERE user_id = ?1 ORDER BY name")?
                    .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let machines = machines
                    .into_iter()
                    .map(|(id, name, os)| Ok((id, name, os, machines::harnesses(conn, id)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let shared = agents::shared_machines(conn, user, team.id)?;
                let board = agents::board(conn, scope, &busy)?;
                // A hire's own calls, apart from its tree's: both count since it began.
                let itself = board
                    .agents
                    .iter()
                    .filter(|agent| agent.hired_by.is_some() && agent.budget.is_some())
                    .map(|agent| Ok((agent.id, budget::itself(conn, agent.id)?)))
                    .collect::<rusqlite::Result<HashMap<i64, UsdNanos>>>()?;
                Ok((
                    (
                        budget::of(conn, session)?,
                        budget::in_all(conn, session)?,
                        budget::itself(conn, session)?,
                    ),
                    machines,
                    shared,
                    (pins::load(conn, user)?.pins, tiers::load(conn, user)?),
                    (board, itself),
                ))
            })
            .await?;
        let dollars = |usd: UsdNanos| format!("${usd}");
        let budget = own.map(|own| {
            let mut budget = json!({
                "budget": dollars(own.budget),
                "spent": dollars(own.spent),
                "held_for_calls_in_flight": dollars(own.reserved),
                "left": dollars(own.left),
                "capped_by": own.capped_by.map(|agent| agent.to_string()),
            });
            // A chat the user started has an allowance (`budget`), spent since their last
            // message; what the whole chat spent is the job's cost so far.
            if settings.parent.is_none() {
                budget["renews"] = json!("with each message from the user");
                budget["spent_in_all"] = json!(in_all.map(dollars));
            }
            budget["spent_yourself_in_all"] = json!(dollars(yourself));
            budget
        });
        let mut listed = Vec::new();
        if this_computer {
            listed.push(
                json!({ "name": agents::THIS_COMPUTER, "os": std::env::consts::OS,
                                "online": true, "offers_models": false }),
            );
        }
        for (id, name, os, harnesses) in &machines {
            let online = self.env.machines.is_online(*id);
            let mut machine = json!({ "name": name, "os": os, "online": online,
                "offers_models": self.env.machines.offered(*id).is_some() });
            // Where a hire's folders may be: they must exist inside one. Known only while online.
            if online {
                let shares = self.env.machines.shares(*id);
                machine["shared_folders"] = shares.into_iter().map(|shared| shared.path).collect();
            }
            if !harnesses.is_empty() {
                machine["harnesses"] = harnesses
                    .iter()
                    .map(|report| {
                        let provider = match report.kind {
                            director_machine::harness::HarnessKind::Claude => {
                                providers::CLAUDE_CODE_PROVIDER
                            }
                            director_machine::harness::HarnessKind::Codex => {
                                providers::CODEX_PROVIDER
                            }
                        };
                        let models: Vec<&str> = report
                            .models
                            .iter()
                            .map(|model| model.id.as_str())
                            .collect();
                        json!({ "provider": provider, "version": report.version,
                                "models": models, "problems": report.problems })
                    })
                    .collect();
                machine["harnesses_note"] = json!(HARNESSES_NOTE);
            }
            listed.push(machine);
        }
        // Shared with its team: for models only, and named with their owner.
        for machine in &shared {
            let id = machine.machine.id;
            listed.push(json!({ "name": agents::shared_label(machine),
                                "online": self.env.machines.is_online(id),
                                "offers_models": self.env.machines.offered(id).is_some(),
                                "models_only": true }));
        }
        /// A machine it may run a model on, with the name it knows it by.
        type Labelled = (OnMachine, String);
        let model_machines: Vec<Labelled> = machines
            .iter()
            .map(|(id, name, os, _)| {
                let machine = OnMachine {
                    id: *id,
                    name: name.clone(),
                    os: os.clone(),
                };
                (machine, name.clone())
            })
            .chain(
                shared
                    .iter()
                    .map(|machine| (machine.machine.clone(), agents::shared_label(machine))),
            )
            .collect();
        let labelled = |machine: &OnMachine| {
            let label = model_machines
                .iter()
                .find(|(listed, _)| listed.id == machine.id)
                .map_or_else(|| machine.name.clone(), |(_, label)| label.clone());
            (machine.clone(), label)
        };
        // Its own model first, while it may use it, then the tiers' (a machine's while it may run
        // models on it), then the account's pins, a machine's for each machine that offers models
        // now.
        let mut choices: Vec<(String, String, Option<Labelled>)> = Vec::new();
        if let Ok(machine) = &settings.model_machine {
            choices.push((
                settings.provider.clone(),
                settings.model.clone(),
                machine.as_ref().map(labelled),
            ));
        }
        let mut listed_tiers = serde_json::Map::new();
        for tier in Tier::ALL {
            let shown = match tiers.get(tier) {
                Some(choice) => {
                    let on = match &choice.on {
                        None => Some(None),
                        Some(on) => model_machines
                            .iter()
                            .find(|(_, label)| label == on)
                            .map(|labelled| Some(labelled.clone())),
                    };
                    if let Some(on) = on {
                        choices.push((choice.provider.clone(), choice.model.clone(), on));
                    }
                    json!(choice)
                }
                None => json!("not set: your own model"),
            };
            listed_tiers.insert(tier.name().to_owned(), shown);
        }
        for pin in pins {
            if pin.provider == providers::MACHINE_PROVIDER {
                for (machine, label) in &model_machines {
                    if self.env.machines.offered(machine.id).is_some() {
                        let on = Some((machine.clone(), label.clone()));
                        choices.push((pin.provider.clone(), pin.model.clone(), on));
                    }
                }
            } else {
                choices.push((pin.provider, pin.model, None));
            }
        }
        let mut listed_models = Vec::new();
        for choice in choices {
            if !listed_models.contains(&choice) {
                listed_models.push(choice);
            }
        }
        let mut models = Vec::new();
        for (provider, model, on) in listed_models {
            let Some(def) = providers::find(&provider) else {
                continue;
            };
            let route = Route {
                team,
                provider: def,
                machine: on.as_ref().map(|(machine, _)| machine.clone()),
            };
            let prices = self.inference.list_prices(&route, &model).await.ok();
            let mut line = json!({
                "provider": provider,
                "model": model,
                "on": on.map(|(_, label)| label),
                "window_tokens": self.inference.context_window(&route, &model).await,
            });
            let base = prices.map(|prices| prices.base);
            rates_into(&mut line, base.as_ref());
            if let Some((over, rates)) = prices.and_then(|prices| prices.longer) {
                let mut longer = json!({ "over_tokens": over });
                rates_into(&mut longer, Some(&rates));
                line["longer_prompts"] = longer;
            }
            models.push(line);
        }
        let agents: Vec<Value> = board
            .agents
            .iter()
            .map(|agent| {
                let mut line = json!({
                    "id": agent.id,
                    "hired_by": agent.hired_by,
                    "level": agent.level,
                    "role": agent.role.label(),
                    "type": agent.agent_type,
                    "title": agent.title,
                    "provider": agent.provider,
                    "model": agent.model,
                    "machine": agent.machine,
                    "folders": agent.folders,
                    "doing": doing(agent),
                    "budget": agent.budget.map(dollars),
                    "spent": agent.spent.map(dollars),
                    "last_active": agent.last_active,
                    "last_report": agent.last_report,
                });
                // Only a hire whose hires spent has the key: its `spent` counts theirs.
                if let Some(own) = itself
                    .get(&agent.id)
                    .filter(|own| Some(**own) != agent.spent)
                {
                    line["spent_itself"] = json!(dollars(*own));
                }
                // Only an agent with a list has the key.
                if let Some(tasks) = tasks::progress(&agent.tasks) {
                    line["tasks"] = json!(tasks);
                }
                line
            })
            .collect();
        let mut overview = json!({
            "your_budget": budget,
            "machines": listed,
            "models": models,
            "tiers": listed_tiers,
            "agents": agents,
        });
        let mut left_out = Vec::new();
        if board.idle_left_out > 0 {
            left_out.push(format!(
                "{} idle for {} days",
                board.idle_left_out,
                agents::BOARD_IDLE_DAYS
            ));
        }
        if board.past_the_cap > 0 {
            left_out.push(format!(
                "{} past the first {}",
                board.past_the_cap,
                agents::BOARD_ROWS
            ));
        }
        if !left_out.is_empty() {
            overview["agents_not_listed"] = json!(left_out.join(", "));
        }
        Ok(Outcome::ok(overview.to_string()))
    }
}

/// A model's `rates` in the overview, per million tokens: what a prompt costs, the part of it the
/// calls before sent (read from the cache, while it is warm), and the reply. Null when unknown.
fn rates_into(line: &mut Value, rates: Option<&pricing::Rates>) {
    let price = |price: Option<UsdNanos>| price.map(|price| price.to_string());
    line["usd_per_million_prompt_tokens"] = json!(price(rates.map(|rates| rates.prompt)));
    line["usd_per_million_cached_prompt_tokens"] =
        json!(price(rates.and_then(|rates| rates.cached)));
    line["usd_per_million_reply_tokens"] = json!(price(rates.map(|rates| rates.reply)));
}

/// What a brief's result says of the hire's new `budget`: a budget is for the hire's lifetime,
/// so past what it has `spent` is what it may still spend.
fn new_budget(budget: UsdNanos, spent: UsdNanos) -> String {
    match budget.checked_sub(spent) {
        _ if spent == UsdNanos::ZERO => format!(", with a budget of ${budget}"),
        Some(left) if left > UsdNanos::ZERO => {
            format!(", with a budget of ${budget} in all: ${left} past the ${spent} it has spent")
        }
        _ => format!(
            ", with a budget of ${budget} in all, which the ${spent} it has spent already uses up"
        ),
    }
}

/// What an agent on the board is doing, for the model. One the user archived says so: it and
/// what is below it are stopped, until a brief or the user brings them back.
fn doing(agent: &agents::BoardAgent) -> String {
    if agent.archived {
        return "archived by the user".into();
    }
    match &agent.state {
        agents::BoardState::Working => "working".into(),
        agents::BoardState::Asking { held_by: None, .. } => {
            "waiting for the user to decide on a tool call".into()
        }
        agents::BoardState::Asking {
            held_by: Some(holder),
            ..
        } => format!("waiting for agent #{holder} to decide on a tool call"),
        agents::BoardState::Paused { why } => match why {
            Paused::Stopped => "paused: stopped".into(),
            Paused::Unattended => "paused: ran its turns without the user".into(),
            Paused::Budget => "paused: out of budget".into(),
        },
        agents::BoardState::Waiting => "waiting for its timer or a background command".into(),
        agents::BoardState::Idle => "idle".into(),
    }
}

/// What the overview says of a machine's harnesses.
const HARNESSES_NOTE: &str = "Claude Code or Codex on this machine, signed in to its owner's \
    subscription: no budget is spent. Workers only, in folders on this machine: hire with model \
    {provider, model}, machine and folders here. Each command it runs goes through the hire's \
    shell_run policy and the sentinel.";

/// Why a hire on a harness can't be, after its provider's label: it must be a worker, on one of
/// the account's own machines (the hire's: `on` may only name it), in folders there (whether it
/// `has_folders`).
fn harness_hire(
    role: Role,
    machine: Option<&OnMachine>,
    on: Option<&str>,
    has_folders: bool,
) -> Result<(), String> {
    if role != Role::Worker {
        return Err(" runs only workers: leave role out, or name a worker type".to_owned());
    }
    let Some(machine) = machine else {
        return Err(
            " runs on one of your machines: give machine, as agents_overview lists \
                    it, and folders there"
                .to_owned(),
        );
    };
    if let Some(on) = on.filter(|on| *on != machine.name) {
        return Err(format!(
            " runs on the hire's own machine, {}: leave on out, or give machine {on:?} too",
            machine.name
        ));
    }
    if !has_folders {
        return Err(format!(
            " works in folders: give folders on {}",
            machine.name
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::Method;
    use serde_json::{Value, json};
    use tokio::time::Instant;

    use crate::agent_types;
    use crate::agents;
    use crate::chat::api::messages::Decision;
    use crate::chat::test_support::{
        Harness, SEARCH, SESSION, agent_budget, app, asks_go_to_the_user, brief_by_hand, call,
        calls_reply, delta, gated, give_folder, harness, hire, install_types, kinds, make_foreman,
        notice_text, patch_tools, paused_of, prices_of, read_prices_from_the_fake,
        read_prices_from_the_fake_limited, results, retrying_after, set_director_tools, team_of,
        text_reply, until, usd, vendor_model_prices,
    };
    use crate::chat::{PAUSED_MEANWHILE, TurnLimits};
    use crate::chat_completions::CallOptions;
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_store::{self, ChatEntry};
    use crate::notes;
    use crate::sessions::tests::insert_user;
    use crate::sessions::{self, Paused};
    use crate::teams;
    use crate::timers;
    use crate::wiki;

    /// A teammate's foreman on a machine shared with its team sees it in `agents_overview` as
    /// `gufo (Test)`, for models only; a hire on its model, or naming it so, runs there; a machine
    /// that isn't shared can't be named.
    #[tokio::test]
    async fn an_agent_hires_onto_a_machine_shared_with_its_team_named_with_its_owner() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{Part, sse_bytes};

        let h = harness(vec![]).await;
        let streamed = |events: Vec<Value>| Reply::stream(vec![Part::Bytes(sse_bytes(&events))]);
        let finish = |reason: &str| {
            json!({ "model": "qwen3:8b",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }] })
        };
        let calls = |calls: &[(&str, &str, Value)]| {
            let mut events: Vec<Value> = calls
                .iter()
                .enumerate()
                .map(|(index, (id, name, arguments))| {
                    delta(
                        json!({ "tool_calls": [{ "index": index, "id": id, "type": "function",
                        "function": { "name": name, "arguments": arguments.to_string() } }] }),
                    )
                })
                .collect();
            events.extend([finish("tool_calls"), json!("[DONE]")]);
            streamed(events)
        };
        let on =
            |machine: &str| json!({ "provider": "machine", "model": "qwen3:8b", "on": machine });
        // The foreman's two calls, then whatever asks next (its next call, the workers', the
        // reports' turns) is answered with a final one.
        let mut script = vec![
            calls(&[("o", "agents_overview", json!({}))]),
            calls(&[
                (
                    "d1",
                    "agents_delegate",
                    json!({ "brief": "On my model.", "title": "Mine", "budget_usd": 0.01 }),
                ),
                (
                    "d2",
                    "agents_delegate",
                    json!({ "brief": "Named.", "title": "Named", "budget_usd": 0.01,
                            "model": on("gufo (Test)") }),
                ),
                (
                    "d3",
                    "agents_delegate",
                    json!({ "brief": "Unshared.", "title": "Unshared", "budget_usd": 0.01,
                            "model": on("attic (Test)") }),
                ),
            ]),
        ];
        script.extend((0..8).map(|_| {
            streamed(vec![
                delta(json!({ "content": "Done." })),
                finish("stop"),
                json!("[DONE]"),
            ])
        }));
        let model = FakeEndpoint::start(script).await;
        let ann = h.user;
        let (bob, foreman, gufo) =
            h.db.call(move |conn| {
                let bob = insert_user(conn, "bob@example.com");
                let acme: i64 = conn.query_row(
                    "INSERT INTO orgs (name) VALUES ('Acme') RETURNING id",
                    [],
                    |r| r.get(0),
                )?;
                let engineering: i64 = conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Engineering') RETURNING id",
                    [acme],
                    |r| r.get(0),
                )?;
                conn.execute(
                    "INSERT INTO org_members (org_id, user_id, role)
                     VALUES (?1, ?2, 'owner'), (?1, ?3, 'member')",
                    rusqlite::params![acme, ann.0, bob.0],
                )?;
                conn.execute(
                    "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2), (?1, ?3)",
                    rusqlite::params![engineering, ann.0, bob.0],
                )?;
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![ann.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                let (gufo, _attic) = (add("gufo")?, add("attic")?);
                conn.execute(
                    "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)",
                    [gufo, engineering],
                )?;
                let team = teams::usable(conn, bob, engineering)?.expect("its member may use it");
                let foreman = sessions::create(
                    conn,
                    sessions::Owner { user: bob, team },
                    "bob's",
                    "qwen3:8b",
                    &Default::default(),
                    "machine",
                    CallOptions::default(),
                )?
                .id;
                conn.execute(
                    "UPDATE chat_sessions SET model_machine_id = ?2, role = 'foreman',
                         budget_nanos = 100000000, max_output_tokens = 1000
                     WHERE id = ?1",
                    [foreman, gufo],
                )?;
                Ok((bob, foreman, gufo))
            })
            .await
            .unwrap();
        let machines = Arc::clone(&h.chat.env.machines);
        let data = dunce::canonicalize(h.files.path().join("data")).unwrap();
        let server = Arc::new(ModelServer::new(
            model.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            let shared = Shared::new(data, Roots::Under(Vec::new()));
            async move {
                machines
                    .serve_in_process(gufo, shared, Some((server, offered)), None)
                    .await;
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(gufo) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("gufo links");

        h.chat
            .send(bob, foreman, "hire".into(), None)
            .await
            .expect("the turn starts");
        h.chat.wait_for_turn(foreman).await;
        let got = results(&h.transcript_of(foreman).await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(
            seen["machines"],
            json!([{ "name": "gufo (Test)", "online": true, "offers_models": true,
                     "models_only": true }])
        );
        assert_eq!(
            (
                &seen["models"][0]["on"],
                &seen["models"][0]["window_tokens"]
            ),
            (&json!("gufo (Test)"), &json!(32_768))
        );
        for (hired, result) in [&got[1], &got[2]].into_iter().enumerate() {
            assert!(
                result.1.contains("with machine qwen3:8b on gufo (Test)") && !result.2,
                "{hired}: {result:?}"
            );
        }
        assert_eq!(
            (got[3].1.as_str(), got[3].2),
            (
                "no machine named \"attic (Test)\"; agents_overview lists them",
                true
            )
        );
        let workers: Vec<(i64, Option<i64>)> =
            h.db.call(move |conn| {
                conn.prepare(
                    "SELECT id, model_machine_id FROM chat_sessions WHERE parent_id = ?1
                     ORDER BY id",
                )?
                .query_map([foreman], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
            })
            .await
            .unwrap();
        assert_eq!(
            workers.iter().map(|(_, on)| *on).collect::<Vec<_>>(),
            [Some(gufo), Some(gufo)]
        );
        for (worker, _) in workers {
            until(&h, worker, &["user", "assistant"]).await;
        }
        h.chat.wait_idle().await;
        serving.abort();
    }

    /// One turn per message, so no two turns call the fake at once and the script's order holds.
    fn one_call_a_turn() -> TurnLimits {
        TurnLimits {
            model_calls: 1,
            ..retrying_after(Duration::ZERO)
        }
    }

    /// A worker's ask goes to the manager that hired it, which the board shows holding it; the
    /// manager allows it, and the call runs in the worker's turn, which goes on and reports.
    #[tokio::test]
    async fn a_worker_s_ask_goes_to_its_manager_which_allows_it() {
        // Sessions 2 and 3: the manager and its worker.
        let allow = json!({ "agent": 3, "call": "a", "decision": "allow",
                            "note": "Reading is fine." });
        let decide = gated(vec![calls_reply(&[(
            "d",
            "agents_decide",
            &allow.to_string(),
        )])]);
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
        ];
        script.extend(decide.replies);
        script.extend([
            text_reply("Found it."),
            text_reply("Done."),
            text_reply("Noted."),
        ]);
        let mut h = harness(script).await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        assert_eq!((manager, worker), (2, 3), "the script names these ids");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, manager).await;
        decide.arrived.wait(0).await;
        // The manager is deciding: the worker waits on it, and its chat has the ask.
        let waiting =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT awaiting_call_id, awaiting_with FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(waiting, ("a".to_owned(), Some(manager)));
        let page = h.chat.agents_page(h.user).await.unwrap();
        let held = page.board.agents.iter().find(|a| a.id == worker).unwrap();
        assert_eq!(
            held.state,
            agents::BoardState::Asking {
                call_id: "a".into(),
                held_by: Some(manager)
            }
        );
        assert!(page.asks.is_empty(), "{:?}", page.asks);
        let ChatEntry::User { text, from, .. } = &h.transcript_of(manager).await[0] else {
            panic!("the ask first")
        };
        assert_eq!(*from, Some(worker));
        assert!(
            text.starts_with(
                "Ask from worker #3 (hired), hired by manager #2 (hired): it waits for a \
                 decision on history_search {\"pattern\":\"x\"}.\nWhy it asks: its tool \
                 settings ask before each history_search.\nDecide with agents_decide {\"agent\": \
                 3, \"call\": \"a\","
            ),
            "{text}"
        );

        decide.gates[0].notify_one();
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            ["user", "assistant", "notice", "tool_result", "assistant"]
        );
        assert_eq!(
            notice_text(&worked[2]),
            "Allowed by manager #2 (hired): Reading is fine."
        );
        // The notice isn't sent to the model: the call's result tells the worker instead.
        let ran = results(&worked);
        assert!(
            ran[0].1.ends_with(
                "\n\nYour call waited for a decision. Allowed by manager #2 (hired): Reading is \
                 fine."
            ),
            "{ran:?}"
        );
        let results = results(&h.transcript_of(manager).await);
        assert_eq!(
            results[0].1,
            "Allowed: worker #3 (hired) runs the call now, and its report comes back as usual."
        );
        let reported = h.transcript_of(manager).await;
        assert!(
            reported
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text == "Report from worker #3 (hired):\n\nFound it.")),
            "{:?}",
            kinds(&reported)
        );
    }

    /// An ask passed up from the manager reaches the Director, and from it the user: the manager
    /// doesn't report meanwhile, the Agents page lists the ask with who passed it and why, and the
    /// user's Allow runs it.
    #[tokio::test]
    async fn an_ask_passed_up_twice_reaches_the_user_whose_allow_runs_it() {
        let pass = |note: &str| {
            json!({ "agent": 3, "call": "a", "decision": "pass", "note": note }).to_string()
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[("p1", "agents_decide", &pass("Not mine."))]),
            calls_reply(&[("p2", "agents_decide", &pass("Your call."))]),
            text_reply("Found it."),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        assert_eq!((manager, worker), (2, 3), "the script names these ids");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, manager).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        let asks = loop {
            let page = h.chat.agents_page(h.user).await.unwrap();
            if !page.asks.is_empty() {
                break page.asks;
            }
            assert!(Instant::now() < deadline, "the ask never reached the user");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        h.chat.wait_idle().await;
        assert_eq!(asks.len(), 1);
        let ask = &asks[0];
        assert_eq!(
            (
                ask.session,
                ask.call_id.as_str(),
                ask.tool.as_str(),
                ask.arguments.as_str()
            ),
            (worker, "a", "history_search", SEARCH)
        );
        assert_eq!(
            ask.notes,
            [
                "Passed up by manager #2 (hired) to director #1 (test): Not mine.",
                "Passed up by director #1 (test) to the user: Your call.",
            ]
        );
        // The Director's ask says who passed it to it.
        let ChatEntry::User { text, .. } = &h.transcript().await[0] else {
            panic!("the ask first")
        };
        assert!(
            text.contains("\nPassed up by manager #2 (hired) to director #1 (test): Not mine.\n"),
            "{text}"
        );
        // The manager waits on its worker's ask: no report of its yet.
        assert!(
            !h.transcript()
                .await
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text.starts_with("Report from manager"))),
            "{:?}",
            kinds(&h.transcript().await)
        );

        let allow = Decision {
            call_id: "a".into(),
            allow: true,
        };
        h.chat.decide(h.mine(worker).await, allow).await.unwrap();
        until(
            &h,
            SESSION,
            &[
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant",
            ],
        )
        .await;
        h.chat.wait_idle().await;
        // Each pass left a notice in the worker's chat, where the call is.
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            [
                "user",
                "assistant",
                "notice",
                "notice",
                "tool_result",
                "assistant"
            ]
        );
        let ran = results(&worked);
        assert!(
            ran[0]
                .1
                .ends_with("\n\nYour call waited for a decision. Allowed by the user."),
            "{ran:?}"
        );
    }

    /// A worker's file write that only its policy stops goes to its hirer, as any ask does; one
    /// to a protected name goes to the user, whatever the setting.
    #[tokio::test]
    async fn a_worker_s_file_ask_goes_to_its_hirer_and_a_protected_name_to_the_user() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "files_write", r#"{"path":"notes.txt","content":"x"}"#)]),
            text_reply("Later."),
            calls_reply(&[("b", "files_write", r#"{"path":".env","content":"x"}"#)]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let plain = hire(&h, SESSION, "worker", 10_000_000).await;
        let secret = hire(&h, SESSION, "worker", 10_000_000).await;
        let ws = h.files.path().join("ws");
        let folders = json!([dunce::canonicalize(&ws).unwrap()]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id IN (?2, ?3)",
                rusqlite::params![folders, plain, secret],
            )
        })
        .await
        .unwrap();
        for worker in [plain, secret] {
            patch_tools(
                &h,
                worker,
                json!({ "tool_policies": { "files_write": "ask" } }),
            )
            .await;
        }

        brief_by_hand(&h, plain, SESSION).await;
        until(&h, SESSION, &["user", "assistant"]).await;
        h.chat.wait_idle().await;
        brief_by_hand(&h, secret, SESSION).await;
        h.chat.wait_idle().await;
        let held =
            h.db.call(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT awaiting_call_id, awaiting_with FROM chat_sessions
                     WHERE id IN (?1, ?2) ORDER BY id",
                )?;
                stmt.query_map([plain, secret], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        assert_eq!(
            held,
            [(Some("a".into()), Some(SESSION)), (Some("b".into()), None)]
        );
        assert!(!ws.join("notes.txt").exists() && !ws.join(".env").exists());
    }

    /// The Director's reports, in order.
    fn reports(entries: &[ChatEntry]) -> Vec<&str> {
        entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::User { text, .. } if text.starts_with("Report from ") => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect()
    }

    /// The holder of an ask denies it with a note, which the worker's call gets as its error, and
    /// the worker's turn goes on from it to one report; an answer naming a call the agent doesn't
    /// wait on, or an agent that doesn't ask, changes nothing.
    #[tokio::test]
    async fn a_hirer_denies_an_ask_the_worker_goes_on_and_a_stale_answer_is_refused() {
        let decide = |agent: i64, call: &str, decision: &str| {
            json!({ "agent": agent, "call": call, "decision": decision, "note": "Not now." })
                .to_string()
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
            calls_reply(&[
                ("d1", "agents_decide", &decide(2, "zzz", "allow")),
                ("d2", "agents_decide", &decide(99, "a", "allow")),
                ("d3", "agents_decide", &decide(2, "a", "deny")),
            ]),
            text_reply("Searched another way."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        assert_eq!(worker, 2, "the script names this id");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, SESSION).await;
        until(
            &h,
            SESSION,
            &[
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "notice",
                "user",
                "assistant",
            ],
        )
        .await;
        h.chat.wait_idle().await;
        let got = results(&h.transcript().await);
        let stale = |agent: i64, call: &str| {
            format!(
                "agent #{agent} doesn't wait on call {call:?} for you: it was decided already, or \
                 the ask isn't yours; agents_overview shows who holds each one"
            )
        };
        assert_eq!(
            got[..3],
            [
                ("d1".to_owned(), stale(2, "zzz"), true),
                ("d2".to_owned(), stale(99, "a"), true),
                (
                    "d3".to_owned(),
                    "Denied: worker #2 (hired) has your note as the call's error and goes on; its \
                     report comes back as usual."
                        .to_owned(),
                    false
                ),
            ]
        );
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            ["user", "assistant", "tool_result", "notice", "assistant"]
        );
        assert_eq!(
            results(&worked),
            [(
                "a".to_owned(),
                "Denied by director #1 (test): Not now. Don't work around this: take another \
                 approach, or say why in your report."
                    .to_owned(),
                true
            )]
        );
        assert_eq!(
            notice_text(&worked[3]),
            "Denied by director #1 (test): Not now."
        );
        assert_eq!(
            reports(&h.transcript().await),
            ["Report from worker #2 (hired):\n\nSearched another way."]
        );
    }

    /// A paused hire's denied call ends its turn, as an ask passed to the user would wait, and it
    /// reports.
    #[tokio::test]
    async fn a_paused_hire_s_denied_call_ends_its_turn() {
        let deny = json!({ "agent": 2, "call": "a", "decision": "deny", "note": "No." });
        let decide = gated(vec![calls_reply(&[(
            "d",
            "agents_decide",
            &deny.to_string(),
        )])]);
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("a", "history_search", SEARCH)]),
        ];
        script.extend(decide.replies);
        script.push(text_reply("Noted."));
        let mut h = harness(script).await;
        read_prices_from_the_fake_limited(&mut h, one_call_a_turn());
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        assert_eq!(worker, 2, "the script names this id");
        patch_tools(
            &h,
            worker,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        brief_by_hand(&h, worker, SESSION).await;
        decide.arrived.wait(0).await;
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET paused = 'budget' WHERE id = ?1",
                [worker],
            )
        })
        .await
        .unwrap();
        decide.gates[0].notify_one();
        until(
            &h,
            SESSION,
            &[
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant",
            ],
        )
        .await;
        h.chat.wait_idle().await;
        assert_eq!(
            results(&h.transcript().await)[0].1,
            "Denied: worker #2 (hired)'s call has your note as its error, and its turn ended, \
             since worker #2 (hired) is paused; its report comes back as usual."
        );
        let worked = h.transcript_of(worker).await;
        assert_eq!(
            kinds(&worked),
            ["user", "assistant", "tool_result", "notice"]
        );
        assert_eq!(
            notice_text(&worked[3]),
            "Stopped: a tool call was denied by director #1 (test)."
        );
        let ChatEntry::User { text, .. } = &h.transcript().await[4] else {
            panic!("the report after the Director's turn")
        };
        assert_eq!(
            text,
            "Worker #2 (hired) stopped without a final answer: Stopped: a tool call was denied by \
             director #1 (test)."
        );
        assert_eq!(
            h.fake.seen().len(),
            4,
            "the paused worker made no model call"
        );
    }

    /// Stop can pause a foreman while an `agents_delegate` of its already runs, past the turn's
    /// last look for Stop. The hire and the brief see the pause where they would take effect, and
    /// refuse: neither a new agent nor the worker Stop just paused starts a turn.
    #[tokio::test]
    async fn a_delegate_running_as_stop_pauses_its_hirer_hires_and_briefs_no_one() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let new = json!({ "brief": "Help.", "title": "Help", "budget_usd": 0.01 }).to_string();
        let again = json!({ "brief": "Again.", "agent": worker }).to_string();
        let g = gated(vec![calls_reply(&[
            ("a", "agents_delegate", &new),
            ("b", "agents_delegate", &again),
        ])]);
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        script.push(text_reply("Noted."));
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        // Stop's pause, committed while the reply with the calls is on its way. Its signal to the
        // turn is left out: the turn would see it at its next checkpoint, after the calls.
        h.db.call(|conn| sessions::stop_tree(conn, SESSION))
            .await
            .unwrap();
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        h.chat.wait_idle().await;

        let refused = |id: &str| (id.to_owned(), PAUSED_MEANWHILE.to_owned(), true);
        assert_eq!(results(&h.transcript().await), [refused("a"), refused("b")]);
        assert_eq!(hired_by(&h, SESSION).await, [worker]);
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        assert!(h.transcript_of(worker).await.is_empty());
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the price list and the foreman's two calls"
        );
    }

    /// `report` on a hire is kept with the agent, a later brief may set it back, and one that
    /// doesn't say leaves it.
    #[tokio::test]
    async fn a_delegates_report_is_kept_on_the_hire_and_a_later_brief_may_change_it() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let at_once = |h: &Harness, id: i64| {
            let db = h.db.clone();
            async move {
                db.call(move |conn| sessions::reports_at_once(conn, id))
                    .await
                    .unwrap()
            }
        };
        let new = json!({ "brief": "Help.", "title": "Help", "budget_usd": 0.01,
                          "report": "at once" });
        let soon = json!({ "brief": "Quick.", "agent": worker, "report": "at once" });
        let same = json!({ "brief": "Again.", "agent": worker });
        let back = json!({ "brief": "Slow.", "agent": worker, "report": "together" });
        let brief =
            |id: &str, args: &Value| calls_reply(&[(id, "agents_delegate", &args.to_string())]);
        // Each call of the foreman's, then the rest of its turn beside the hire's, and the turn
        // the report starts.
        let mut script = vec![vendor_model_prices()];
        for (id, args) in [("a", &new), ("b", &soon), ("c", &same), ("d", &back)] {
            script.push(brief(id, args));
            script.extend((0..3).map(|_| text_reply("Done.")));
        }
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        h.say("hire").await;
        h.chat.wait_idle().await;
        let hired = hired_by(&h, SESSION).await;
        assert!(at_once(&h, hired[1]).await);
        assert!(!at_once(&h, worker).await);
        for (text, expected) in [("soon", true), ("same", true), ("back", false)] {
            h.say(text).await;
            h.chat.wait_idle().await;
            assert_eq!(at_once(&h, worker).await, expected, "{text}");
        }
    }

    /// The ids of the agents `parent` hired.
    async fn hired_by(h: &Harness, parent: i64) -> Vec<i64> {
        h.db.call(move |conn| agents::hired_by(conn, parent))
            .await
            .unwrap()
            .into_iter()
            .map(|agent| agent.id)
            .collect()
    }

    #[tokio::test]
    async fn a_foreman_hires_a_worker_whose_turn_runs_and_whose_report_wakes_the_foreman() {
        let brief = json!({ "brief": "Write the notes.\nKeep them short.",
                            "title": "Write the notes.", "budget_usd": 0.05 });
        // After the hire, the foreman's and the worker's calls race to the fake, so every reply
        // after it is the same.
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief.to_string())]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.say("Get the notes written.").await;
        let foreman_tools = h.request_tools(1).unwrap();
        assert!(
            foreman_tools.ends_with(
                &[
                    "agents_delegate",
                    "agents_overview",
                    "agents_decide",
                    "wake_after",
                    "context_compact",
                    "web_fetch",
                    "llm_map",
                    "tasks_update",
                    "rules_set",
                    "user_tell"
                ]
                .map(String::from)
            )
        );
        let [worker] = hired_by(&h, SESSION).await[..] else {
            panic!("one worker hired")
        };
        until(&h, worker, &["user", "assistant"]).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        let foreman = loop {
            let foreman = h.transcript().await;
            let reported = foreman
                .iter()
                .any(|e| matches!(e, ChatEntry::User { from: Some(from), .. } if *from == worker));
            if reported && kinds(&foreman).last() == Some(&"assistant") {
                break foreman;
            }
            assert!(Instant::now() < deadline, "{:?}", kinds(&foreman));
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        h.chat.wait_idle().await;

        let (_, listed) = call(&app(&h), Method::GET, &format!("/sessions/{worker}"), None).await;
        let session = &listed["session"];
        assert_eq!(
            (&session["role"], &session["budget"], &session["title"]),
            (
                &json!("worker"),
                &json!(50_000_000),
                &json!("Write the notes.")
            )
        );
        // Its brief names who wrote it, and its prompt who hired it.
        let entries = h.transcript_of(worker).await;
        let ChatEntry::User { text, from, .. } = &entries[0] else {
            panic!("{entries:?}")
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                "Brief from director #1 (test):\n\nWrite the notes.\nKeep them short.",
                Some(SESSION)
            )
        );
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, worker));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("You were hired for one job")
                && prompt.contains("- Hired by: agent #1"),
            "{prompt}"
        );
        // The foreman's call said whom it hired, and the worker's report came back to it.
        let hired = &results(&foreman)[0].1;
        assert_eq!(
            hired,
            &format!(
                "Hired worker #{worker} (Write the notes.) on this computer with no folders, with \
                 openrouter vendor/model, and a budget of $0.05. Its report comes back to you as \
                 a message when its turn ends."
            )
        );
        let report = foreman.iter().find_map(|e| match e {
            ChatEntry::User {
                text,
                from: Some(from),
                ..
            } if *from == worker => Some(text.clone()),
            _ => None,
        });
        assert_eq!(
            report,
            Some(format!(
                "Report from worker #{worker} (Write the notes.):\n\nDone."
            ))
        );
    }

    /// The Agents page gives each agent's context its model's window, as the context panel finds
    /// it, and lists a manager the user started before it hires anyone.
    #[tokio::test]
    async fn the_agents_page_gives_each_agents_context_its_models_window() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Hi.")]).await;
        read_prices_from_the_fake(&mut h);
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET role = 'manager', budget_nanos = 100000000,
                     max_output_tokens = 800 WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
        h.say("hi").await;
        let page = h.chat.agents_page(h.user).await.unwrap();
        let [manager] = &page.board.agents[..] else {
            panic!("{:?}", page.board.agents)
        };
        // The call reported 100 prompt and 20 reply tokens; the catalog lists a 200k window.
        assert_eq!(
            (manager.id, &manager.context, manager.cache_percent),
            (
                SESSION,
                &Some(agents::BoardContext {
                    tokens: 120,
                    window: Some(200_000)
                }),
                Some(0)
            )
        );
    }

    /// A hire with no title is refused while the chat's frozen tools say a title is needed; one
    /// whose tools froze before then hires, titled by its brief's first line, cut.
    #[tokio::test]
    async fn a_hire_without_a_title_is_refused_unless_the_chats_tools_froze_before_titles() {
        let untitled = |brief: &str| json!({ "brief": brief, "budget_usd": 0.01 }).to_string();
        let (first, second) = (
            untitled("Help."),
            untitled(
                "Write the release notes for version 2.4 and post them in the channel.\nKeep \
                 them short.",
            ),
        );
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &first)]),
            text_reply("Noted."),
            calls_reply(&[("d2", "agents_delegate", &second)]),
        ];
        script.extend((0..4).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.say("Hire someone.").await;
        let why = "title is needed to hire: a few words that name the job, at most 60 characters";
        assert_eq!(
            results(&h.transcript().await),
            [("d1".to_owned(), why.to_owned(), true)]
        );
        assert!(hired_by(&h, SESSION).await.is_empty());

        // Its system entry's spec, as one frozen before titles were needed says it.
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_entries SET context_json = (
                     SELECT json_set(chat_entries.context_json,
                         '$.tool_specs[' || spec.key || '].parameters.properties.title.description',
                         'A few words for your list of agents. Default: the brief''s first line.')
                     FROM json_each(chat_entries.context_json, '$.tool_specs') AS spec
                     WHERE json_extract(spec.value, '$.name') = 'agents_delegate')
                 WHERE session_id = ?1 AND kind = 'system'",
                [SESSION],
            )
        })
        .await
        .unwrap();
        h.say("Try again.").await;
        let [worker] = hired_by(&h, SESSION).await[..] else {
            panic!("one worker hired")
        };
        h.chat.wait_idle().await;
        let (_, listed) = call(&app(&h), Method::GET, &format!("/sessions/{worker}"), None).await;
        assert_eq!(
            listed["session"]["title"],
            "Write the release notes for version 2.4 and post…"
        );
    }

    /// A hire on a tier gets the model the account chose for it, and one on a tier it hasn't set
    /// gets the hirer's own; `agents_overview` lists them both ways.
    #[tokio::test]
    async fn a_hire_on_a_tier_gets_its_model_and_one_on_an_unset_tier_the_hirers() {
        let fast = json!({ "brief": "Quick.", "title": "Quick", "tier": "fast",
                           "budget_usd": 0.01 })
        .to_string();
        let strong = json!({ "brief": "Hard.", "title": "Hard", "tier": "strong",
                             "budget_usd": 0.01 })
        .to_string();
        let calls = [
            ("o", "agents_overview", "{}"),
            ("a", "agents_delegate", fast.as_str()),
            ("b", "agents_delegate", strong.as_str()),
        ];
        // After the hires, the agents' calls race to the fake, so every reply after them is the
        // same.
        let mut script = vec![vendor_model_prices(), calls_reply(&calls)];
        script.extend((0..6).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = r#"{"fast":{"provider":"openrouter","model":"vendor/fast"}}"#;
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers],
            )
        })
        .await
        .unwrap();
        h.say("Hire two.").await;
        h.chat.wait_idle().await;

        let mut models = Vec::new();
        for agent in hired_by(&h, SESSION).await {
            let (_, listed) =
                call(&app(&h), Method::GET, &format!("/sessions/{agent}"), None).await;
            models.push(listed["session"]["model"].clone());
        }
        assert_eq!(models, [json!("vendor/fast"), json!("vendor/model")]);
        let got = results(&h.transcript().await);
        let overview: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(
            overview["tiers"],
            json!({
                "fast": { "provider": "openrouter", "model": "vendor/fast", "on": null },
                "standard": "not set: your own model",
                "strong": "not set: your own model",
            })
        );
        let listed: Vec<&Value> = overview["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| &m["model"])
            .collect();
        assert_eq!(listed, [&json!("vendor/model"), &json!("vendor/fast")]);
    }

    /// A hire of a type is told the type's text, gets only the tools it allows of the hirer's, and
    /// the type's model: a tier's, or the hirer's own when that tier isn't set. A type that
    /// doesn't exist, or a role the type isn't, is refused.
    #[tokio::test]
    async fn a_hire_of_a_type_gets_its_text_its_tools_and_its_model() {
        let hire = |kind: &str, role: Option<&str>| {
            let mut call = json!({ "brief": "Commit it.", "title": "Commit", "type": kind,
                                   "budget_usd": 0.01 });
            if let Some(role) = role {
                call["role"] = json!(role);
            }
            call.to_string()
        };
        let calls = [
            hire("committer", None),
            hire("reviewer", None),
            hire("nope", None),
            hire("committer", Some("manager")),
        ];
        let calls: Vec<(String, &str, &str)> = calls
            .iter()
            .enumerate()
            .map(|(i, call)| (format!("d{i}"), "agents_delegate", call.as_str()))
            .collect();
        let calls: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, name, args)| (id.as_str(), *name, *args))
            .collect();
        let mut script = vec![vendor_model_prices(), calls_reply(&calls)];
        script.extend((0..6).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        install_types(&h, &["committer", "reviewer"]).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = r#"{"fast":{"provider":"openrouter","model":"vendor/fast"}}"#;
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers],
            )
        })
        .await
        .unwrap();
        h.say("Commit and review.").await;
        h.chat.wait_idle().await;

        // The foreman's prompt listed the types it can hire.
        let foreman_prompt = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            foreman_prompt.contains("<agent_type name=\"committer\" role=\"worker\">"),
            "{foreman_prompt}"
        );
        let [committer, reviewer] = hired_by(&h, SESSION).await[..] else {
            panic!("two agents hired")
        };
        let got = results(&h.transcript().await);
        assert!(
            got[0].1.contains(" as a committer on this computer"),
            "{got:?}"
        );
        assert_eq!(
            got[2].1,
            "no agent type named \"nope\"; your system prompt lists them"
        );
        assert_eq!(
            got[3].1,
            "committer is a worker type: leave role out, or name another type"
        );

        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{committer}"),
            None,
        )
        .await;
        let session = &listed["session"];
        assert_eq!(session["model"], "vendor/fast", "its tier's model");
        // Its tools: files_read, files_search and shell_run, of the hirer's.
        assert_eq!(
            session["hidden_toolsets"],
            json!([
                "agents", "context", "history", "llm", "notes", "python", "rules", "tasks",
                "terminal", "user", "wake", "web", "wiki"
            ])
        );
        assert_eq!(
            (
                &session["tool_policies"]["files_read"],
                &session["tool_policies"]["files_write"],
                &session["tool_policies"]["shell_run"]
            ),
            (&json!("allow"), &json!("deny"), &json!("allow"))
        );
        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{reviewer}"),
            None,
        )
        .await;
        assert_eq!(
            listed["session"]["model"], "vendor/model",
            "strong isn't set: the hirer's"
        );

        let prompt = h.db.call(move |conn| chat_store::frozen(conn, committer));
        let prompt = prompt.await.unwrap().unwrap().system;
        let kind = agent_types::from_manual("committer");
        assert!(
            prompt.contains(&format!(
                "{}\n\nYou were hired as a committer for one job: the brief.",
                kind.prompt
            )),
            "{prompt}"
        );
    }

    /// A type in the hirer's folders beats the built-in one of its name and is listed in the
    /// hirer's prompt, and the hire reads it again, so the agent gets its newest text.
    #[tokio::test]
    async fn a_folders_type_beats_a_built_in_one_and_is_read_again_at_the_hire() {
        let words = |body: &str| format!("---\nname: committer\ndescription: Ours.\n---\n{body}\n");
        let brief = json!({ "brief": "Commit it.", "title": "Commit", "type": "committer",
                            "budget_usd": 0.01 });
        // The file changes after the foreman's system entry, while its call is answered.
        let file: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> = Arc::default();
        let (changed, newer) = (Arc::clone(&file), words("New words."));
        let hire =
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]).on_request(move || {
                let path = changed.lock().unwrap().clone().expect("the type's file");
                std::fs::write(path, newer).unwrap();
            });
        let mut script = vec![vendor_model_prices(), hire];
        script.extend((0..4).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let path = ws.join(".claude").join("agents").join("committer.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, words("Old words.")).unwrap();
        *file.lock().unwrap() = Some(path);
        h.say("Commit.").await;
        h.chat.wait_idle().await;

        let foreman = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            foreman.contains("<agent_type name=\"committer\" role=\"worker\">Ours.</agent_type>"),
            "{foreman}"
        );
        let [committer] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, committer));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("New words.\n\nYou were hired as a committer"),
            "{prompt}"
        );
    }

    /// The team wiki's agent types and skills reach a hirer's prompt after its folders' (a
    /// folder's type beats the team's of its name), and a hire of the team's type gets its page's
    /// text.
    #[tokio::test]
    async fn a_teams_wiki_types_and_skills_are_listed_and_its_type_hired() {
        let brief = json!({ "brief": "Test it.", "title": "Test", "type": "tester",
                            "budget_usd": 0.01 });
        let mut script = vec![
            vendor_model_prices(),
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]),
        ];
        script.extend((0..4).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let path = ws.join(".claude").join("agents").join("committer.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "---\nname: committer\ndescription: Ours.\n---\nMine.\n",
        )
        .unwrap();
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        h.db.call(move |conn| {
            for (path, text) in [
                (
                    "agents/committer",
                    "---\nname: committer\ndescription: The team's.\n---\nTheirs.\n",
                ),
                (
                    "agents/tester",
                    "---\nname: tester\ndescription: Tests.\n---\nTest what you're given.\n",
                ),
                (
                    "skills/triage",
                    "---\nname: triage\ndescription: Sorts issues.\n---\nSteps.\n",
                ),
            ] {
                let by = wiki::Author::Person(user);
                wiki::write(
                    conn,
                    crate::storage::Limits::DEFAULT,
                    team,
                    path,
                    Some(text),
                    by,
                    None,
                )?
                .expect("written");
            }
            Ok(())
        })
        .await
        .unwrap();
        h.say("Test.").await;
        h.chat.wait_idle().await;

        let foreman = h.request_messages(1)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        for listed in [
            "<agent_type name=\"committer\" role=\"worker\">Ours.</agent_type>",
            "<agent_type name=\"tester\" role=\"worker\">Tests.</agent_type>",
            "<skill name=\"triage\" page=\"skills/triage\">Sorts issues.</skill>",
        ] {
            assert!(foreman.contains(listed), "{listed}: {foreman}");
        }
        let [tester] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let prompt = h.db.call(move |conn| chat_store::frozen(conn, tester));
        let prompt = prompt.await.unwrap().unwrap().system;
        assert!(
            prompt.contains("Test what you're given.\n\nYou were hired as a tester"),
            "{prompt}"
        );
        // The session says which type, for the Config tab.
        let shown = h
            .chat
            .state(h.mine(tester).await, chat_store::Page::Newest)
            .await
            .unwrap()
            .session;
        assert_eq!(shown.agent_type.as_deref(), Some("tester"));
    }

    /// Two workers of one type hired into one folder send Claude the same bytes up to the end of
    /// the project's part: four system parts, each but the last cached at its end, the third
    /// their folder's AGENTS.md. So the second reads all three from the cache.
    #[tokio::test]
    async fn two_hires_of_a_type_in_one_folder_send_claude_the_same_cached_parts() {
        const CLAUDE: &str = "anthropic/claude-x";
        let brief = |text: &str| {
            json!({ "brief": text, "title": "Review", "type": "reviewer", "budget_usd": 0.01 })
                .to_string()
        };
        let (first, second) = (brief("Review a.rs."), brief("Review b.rs."));
        let mut script = vec![
            prices_of(&["vendor/model", CLAUDE]),
            calls_reply(&[
                ("d1", "agents_delegate", &first),
                ("d2", "agents_delegate", &second),
            ]),
        ];
        // After the hires, the manager's and the workers' calls race to the fake.
        script.extend((0..8).map(|_| text_reply("Done.")));
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        let ws = give_folder(&h).await;
        install_types(&h, &["reviewer"]).await;
        std::fs::write(std::path::Path::new(&ws).join("AGENTS.md"), "Use tabs.").unwrap();
        let user = h.user;
        h.db.call(move |conn| {
            // The agents note, so the account's part isn't empty.
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            let (path, by) = (notes::Note::Agents.path(), wiki::Author::Person(user));
            let limits = crate::storage::Limits::DEFAULT;
            wiki::write(conn, limits, team, &path, Some("Be brief."), by, None)?.expect("written");
            conn.execute(
                "UPDATE chat_sessions SET role = 'manager', budget_nanos = 100000000,
                     max_output_tokens = 800, model = ?1 WHERE id = ?2",
                rusqlite::params![CLAUDE, SESSION],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
        h.say("Review both.").await;
        let workers = hired_by(&h, SESSION).await;
        assert_eq!(workers.len(), 2, "two reviewers hired");
        for &worker in &workers {
            until(&h, worker, &["user", "assistant"]).await;
        }
        h.chat.wait_idle().await;

        // Each worker's call: its system prompt, then its brief.
        let systems: Vec<Vec<Value>> = h
            .fake
            .seen()
            .iter()
            .filter(|seen| {
                let brief = seen.body["messages"][1]["content"].as_str();
                brief.is_some_and(|text| text.starts_with("Brief from"))
            })
            .map(|seen| {
                seen.body["messages"][0]["content"]
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .collect();
        let [one, two] = &systems[..] else {
            panic!("{systems:?}")
        };
        let cached: Vec<bool> = one
            .iter()
            .map(|block| block["cache_control"] == json!({ "type": "ephemeral" }))
            .collect();
        assert_eq!(cached, [true, true, true, false]);
        let project = one[2]["text"].as_str().unwrap();
        assert!(
            project.starts_with("Project instructions") && project.contains("Use tabs."),
            "{project}"
        );
        assert_eq!(one[..3], two[..3]);
    }

    /// End to end (`plans/superagent.md`, Phase 3): the foreman hires a committer into its git
    /// repo, which is offered the committer's tools of the foreman's, is told the committer's
    /// text, and commits through `shell_run` once the user allows the call; its report wakes the
    /// foreman. One model call a turn, so the foreman's turn ends at the hire and no two calls
    /// race to the fake; an allowed call's turn gets a fresh one.
    #[tokio::test]
    async fn a_committer_hired_into_a_repo_commits_through_shell_run() {
        let brief = json!({ "brief": "Commit notes.md as \"Add notes\".", "title": "Commit notes",
                            "type": "committer",
                            "budget_usd": 0.01 });
        let commit = json!({ "command": "git add notes.md; git commit -q -m \"Add notes\"" });
        let limits = TurnLimits {
            model_calls: 1,
            ..retrying_after(Duration::ZERO)
        };
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d", "agents_delegate", &brief.to_string())]),
            calls_reply(&[("s1", "shell_run", &commit.to_string())]),
            text_reply("Committed."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake_limited(&mut h, limits);
        make_foreman(&h, SESSION, 100_000_000).await;
        install_types(&h, &["committer"]).await;
        let ws = std::path::PathBuf::from(give_folder(&h).await);
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&ws)
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.test"]);
        std::fs::write(ws.join("notes.md"), "notes\n").unwrap();
        // The committer gets the Director's policies: its commit waits for the user.
        set_director_tools(&h, "[]", r#"{"shell_run":"ask"}"#).await;
        asks_go_to_the_user(&h).await;
        h.say("Commit the notes.").await;
        let [committer] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        until(&h, committer, &["user", "assistant"]).await;
        // Both turns end: the foreman's at its one call, the committer's waiting on its commit.
        h.chat.wait_idle().await;

        let decision = Decision {
            call_id: "s1".into(),
            allow: true,
        };
        h.chat
            .decide(h.mine(committer).await, decision)
            .await
            .unwrap();
        h.chat.wait_idle().await;

        assert_eq!(git(&["log", "-1", "--format=%s"]), "Add notes\n");
        // Its type's tools alone: the rest of their toolsets are denied, so not offered.
        let offered = h.request_tools(2).unwrap();
        // Its question for its hirer is no type's to take (`agent_types::narrowed`).
        assert_eq!(
            offered,
            ["files_read", "files_search", "shell_run", "hirer_ask"]
        );
        let (_, listed) = call(
            &app(&h),
            Method::GET,
            &format!("/sessions/{committer}"),
            None,
        )
        .await;
        let policies = &listed["session"]["tool_policies"];
        assert_eq!(
            (&policies["files_write"], &policies["shell_run"]),
            (&json!("deny"), &json!("ask"))
        );
        let prompt = h.request_messages(2)[0]["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            prompt.contains("You were hired as a committer for one job"),
            "{prompt}"
        );
        let foreman = h.transcript().await;
        assert!(
            foreman
                .iter()
                .any(|e| matches!(e, ChatEntry::User { text, .. }
                if text.starts_with(&format!("Report from worker #{committer}"))
                    && text.ends_with("Committed."))),
            "{:?}",
            kinds(&foreman)
        );
    }

    #[tokio::test]
    async fn a_worker_isnt_offered_delegate_and_a_call_anyway_is_refused() {
        let brief = json!({ "brief": "Help.", "title": "Help", "budget_usd": 0.01 }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief)]),
            text_reply("Alone."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;

        let entries = h.say_in(worker, "go").await;
        assert_eq!(
            results(&entries)[0].1,
            "agents_delegate is for a foreman or a manager; a worker does its job itself"
        );
        let tools = h.request_tools(1).unwrap();
        assert!(
            !tools
                .iter()
                .any(|t| t == "agents_delegate" || t == "agents_overview" || t == "agents_decide"),
            "{tools:?}"
        );
        assert!(hired_by(&h, worker).await.is_empty());
        // Its report wakes the foreman.
        until(&h, SESSION, &["user", "assistant"]).await;
    }

    #[tokio::test]
    async fn a_hire_that_cant_be_says_why_and_hires_no_one() {
        let calls = [
            ("a", json!({ "brief": "x", "title": "X", "budget_usd": 1 })),
            (
                "b",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "machine": "nowhere" }),
            ),
            (
                "c",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01,
                        "model": { "provider": "machine", "model": "qwen" } }),
            ),
            (
                "d",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "folders": ["relative"] }),
            ),
            ("e", json!({ "brief": "x", "agent": 99 })),
        ]
        .map(|(id, args)| (id, args.to_string()));
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, args)| (*id, "agents_delegate", args.as_str()))
            .collect();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("I couldn't."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;

        let got = results(&h.say("hire").await);
        assert!(got.iter().all(|(_, _, is_error)| *is_error), "{got:?}");
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        assert_eq!(said[0], "budget_usd is more than your own budget of $0.10");
        assert_eq!(
            said[1],
            "no machine named \"nowhere\"; agents_overview lists them"
        );
        assert_eq!(
            said[2],
            "a machine's model needs on: its machine, as agents_overview lists it"
        );
        assert!(said[3].contains("relative"), "{}", said[3]);
        assert_eq!(
            said[4],
            "agent 99 isn't one you hired; agents_overview lists yours"
        );
        assert!(hired_by(&h, SESSION).await.is_empty());
    }

    /// Run 10 of the swarm eval hired a "placeholder" with $0.01, which paused before its first
    /// call. At $5 per million reply tokens, 4,096 of them cost $0.02.
    #[tokio::test]
    async fn a_hire_whose_budget_cant_pay_for_one_call_is_refused() {
        let short = json!({ "brief": "placeholder", "title": "x", "budget_usd": 0.01 });
        let enough = json!({ "brief": "Help.", "title": "Help", "budget_usd": 0.03 });
        let (short, enough) = (short.to_string(), enough.to_string());
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_delegate", &short),
                ("b", "agents_delegate", &enough),
            ]),
            text_reply("Done."),
            text_reply("Noted."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        // The hirer's reply limit, which a hire on its model takes: the default.
        h.db.call(|conn| conn.execute("UPDATE chat_sessions SET max_output_tokens = NULL", []))
            .await
            .unwrap();

        let got = results(&h.say("hire").await);
        assert_eq!(
            got[0].1,
            "budget_usd $0.01 can't pay for one call to vendor/model: its brief and shortest \
             reply (4096 tokens) can cost $0.03. A budget is a cap, not a charge: what the hire \
             doesn't spend stays yours"
        );
        assert!(got[0].2 && !got[1].2, "{got:?}");
        assert_eq!(hired_by(&h, SESSION).await.len(), 1);
        h.chat.wait_idle().await;
    }

    /// A hire's new folder is made on its machine after every other check, and is its only
    /// folder; a hire refused before then makes none, and one refused after says what stays.
    #[tokio::test]
    async fn a_hire_in_a_new_folder_works_there_alone_and_a_refused_one_says_what_was_made() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        // The foreman works on the laptop, served in process sharing `remote/` only.
        let remote = h.files.path().join("remote");
        for dir in ["ws", "data"] {
            std::fs::create_dir_all(remote.join(dir)).unwrap();
        }
        let user = h.user;
        let laptop =
            h.db.call(move |conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [user.0],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
        )
        .scratch_in(remote.join(director_machine::scratch::ROOT));
        let machines = Arc::clone(&h.chat.env.machines);
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");
        let resolved =
            |path: std::path::PathBuf| dunce::canonicalize(path).unwrap().display().to_string();
        let ws = resolved(remote.join("ws"));
        let own = serde_json::to_string(&[&ws]).unwrap();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET machine_id = ?2, folders = ?3 WHERE id = ?1",
                rusqlite::params![SESSION, laptop, own],
            )
        })
        .await
        .unwrap();
        let unshared = h.files.path().join("ws");
        let many: Vec<String> = (0..16)
            .map(|i| {
                let dir = remote.join("many").join(i.to_string());
                std::fs::create_dir_all(&dir).unwrap();
                resolved(dir)
            })
            .collect();
        let in_ws = |name: &str| json!({ "parent": ws, "name": name });
        let calls = [
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "new_folder": in_ws("job") }),
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "new_folder": in_ws("job") }),
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01,
                    "new_folder": { "parent": resolved(unshared.clone()), "name": "job" } }),
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "new_folder": in_ws("typo"),
                    "model": { "provider": "machine", "model": "qwen" } }),
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "folders": [ws], "new_folder": in_ws("inner") }),
            json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "folders": many, "new_folder": in_ws("extra") }),
        ]
        .map(|args| args.to_string());
        let ids = ["a", "b", "c", "d", "e", "f"];
        let refs: Vec<(&str, &str, &str)> = ids
            .iter()
            .zip(&calls)
            .map(|(id, args)| (*id, "agents_delegate", args.as_str()))
            .collect();
        // The foreman's next step, its worker's turn and the foreman's on its report.
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("hire").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        let job = resolved(remote.join("ws/job"));
        assert!(
            !got[0].2 && said[0].starts_with(&format!("Made {job}. Hired worker #")),
            "{}",
            said[0]
        );
        assert!(
            said[0].contains(&format!(" on Laptop in {job}, with ")),
            "{}",
            said[0]
        );
        let [worker] = hired_by(&h, SESSION).await[..] else {
            panic!("one agent hired")
        };
        let stored: (Option<i64>, String) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT machine_id, folders FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            stored,
            (Some(laptop), serde_json::to_string(&[&job]).unwrap())
        );
        assert!(got[1..].iter().all(|(_, _, is_error)| *is_error), "{got:?}");
        assert_eq!(
            said[1],
            format!("{job} already exists; give it in folders instead")
        );
        assert!(
            said[2].contains("isn't shared on this machine"),
            "{}",
            said[2]
        );
        assert!(!unshared.join("job").exists());
        assert_eq!(
            said[3],
            "a machine's model needs on: its machine, as agents_overview lists it"
        );
        assert!(
            !remote.join("ws/typo").exists(),
            "made before the model was checked"
        );
        let inner = resolved(remote.join("ws/inner"));
        assert!(
            said[4].starts_with(&format!("made {inner}, which stays; "))
                && said[4].contains("overlap"),
            "{}",
            said[4]
        );
        assert_eq!(
            said[5],
            "a chat holds at most 16 folders, new_folder included"
        );
        assert!(!remote.join("ws/extra").exists());
        h.chat.wait_idle().await;
        serving.abort();
    }

    /// A hire on a harness is a worker on the hirer's own machine, in folders there, on a harness
    /// that machine offers; the overview lists what each machine offers.
    #[tokio::test]
    async fn a_hire_on_a_harness_is_a_worker_on_a_machine_that_offers_it() {
        let codex = json!({ "provider": "codex", "model": "gpt-5.6-luna" });
        let calls = [
            (
                "a",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "role": "manager", "model": codex }),
            ),
            (
                "b",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01,
                        "model": { "provider": "codex", "model": "gpt-5.6-luna", "on": "OTHER" } }),
            ),
            (
                "c",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01,
                        "model": { "provider": "claude-code", "model": "opus" } }),
            ),
            (
                "d",
                json!({ "brief": "x", "title": "X", "budget_usd": 0.01, "model": codex }),
            ),
            ("e", json!({})),
        ]
        .map(|(id, args)| (id, args.to_string()));
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, args)| match *id {
                "e" => (*id, "agents_overview", args.as_str()),
                _ => (*id, "agents_delegate", args.as_str()),
            })
            .collect();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&refs),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            let report = r#"[{"kind":"codex","version":"0.153.4","models":[{"id":"gpt-5.6-luna","label":"Luna","efforts":["low"]}],"problems":[],"warnings":[]}]"#;
            let machine: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                rusqlite::params![user.0, report],
                |row| row.get(0),
            )?;
            conn.execute(
                r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]' WHERE id = ?1"#,
                rusqlite::params![SESSION, machine],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("hire").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        assert_eq!(
            said[0],
            "Codex runs only workers: leave role out, or name a worker type"
        );
        assert_eq!(
            said[1],
            "Codex runs on the hire's own machine, TOWER: leave on out, or give machine \"OTHER\" too"
        );
        assert_eq!(
            said[2],
            "Claude Code isn't offered on this chat's machine: run `director-machine harness add \
             claude` there"
        );
        assert!(!got[3].2, "{}", said[3]);
        let overview: Value = serde_json::from_str(said[4]).unwrap();
        let tower = overview["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|machine| machine["name"] == "TOWER")
            .unwrap();
        assert_eq!(tower["harnesses"][0]["provider"], "codex");
        assert_eq!(tower["harnesses"][0]["models"], json!(["gpt-5.6-luna"]));
        let hired = hired_by(&h, SESSION).await;
        assert_eq!(hired.len(), 1);
        let worker = hired[0];
        let (provider, folders): (String, String) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT provider, folders FROM chat_sessions WHERE id = ?1",
                    [worker],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            (provider.as_str(), folders.as_str()),
            ("codex", r#"["C:\\work"]"#)
        );
    }

    #[tokio::test]
    async fn a_hire_and_the_calls_result_are_stored_together_or_not_at_all() {
        let brief = json!({ "brief": "x", "title": "X", "budget_usd": 0.01 }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("d1", "agents_delegate", &brief)]),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        // Storing the call's result fails, as a full disk would.
        h.db.call(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER no_results BEFORE INSERT ON chat_entries
                     WHEN NEW.kind = 'tool_result'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .await
        .unwrap();

        let entries = h.say("hire").await;
        assert_eq!(kinds(&entries), ["user", "assistant", "notice"]);
        assert!(notice_text(&entries[2]).contains("database error"));
        let sessions: i64 = h
            .db
            .call(|conn| conn.query_row("SELECT count(*) FROM chat_sessions", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(sessions, 1, "no hire without its result");
    }

    #[tokio::test]
    async fn briefing_an_idle_agent_starts_its_turn_and_another_agents_is_refused() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let manager = hire(&h, SESSION, "manager", 10_000_000).await;
        let theirs = hire(&h, manager, "worker", 1_000_000).await;
        let ours = json!({ "brief": "More, please.", "agent": worker, "budget_usd": 0.02 });
        let not_ours = json!({ "brief": "You too.", "agent": theirs });
        // After the brief, the foreman's and the worker's calls race to the fake.
        let script = vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_delegate", &ours.to_string()),
                ("b", "agents_delegate", &not_ours.to_string()),
            ]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ];
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("brief them").await);
        assert_eq!(
            got[0].1,
            format!(
                "Briefed worker #{worker} (hired), with a budget of $0.02. Its report comes back \
                 to you as a message when its turn ends."
            )
        );
        assert_eq!(
            got[1].1,
            format!(
                "agent {theirs} isn't one you hired: manager #{manager} (hired) hired it, so \
                 brief manager #{manager} (hired) to pass it on"
            )
        );
        until(&h, worker, &["user", "assistant"]).await;
        let ChatEntry::User { text, from, .. } = &h.transcript_of(worker).await[0] else {
            panic!()
        };
        assert_eq!(
            (text.as_str(), *from),
            (
                "Brief from director #1 (test):\n\nMore, please.",
                Some(SESSION)
            )
        );
        assert_eq!(
            agent_budget(&h, worker).await.unwrap().budget,
            usd(20_000_000)
        );
        assert!(h.transcript_of(theirs).await.is_empty());
        h.chat.wait_idle().await;
    }

    /// Writes page `path` of the user's team, as a person would.
    async fn write_page(h: &Harness, path: &'static str, text: &'static str) {
        let (team, user) = (team_of(&h.db, h.user).id, h.user);
        h.db.call(move |conn| {
            let (by, limits) = (wiki::Author::Person(user), crate::storage::Limits::DEFAULT);
            wiki::write(conn, limits, team, path, Some(text), by, None)?.expect("written");
            Ok(())
        })
        .await
        .unwrap();
    }

    /// Has the Director brief `worker` with `brief`, and waits for the worker's turn and the
    /// Director's on its report to end.
    async fn brief_and_wait(h: &mut Harness, worker: i64, brief: &str) {
        let call = json!({ "brief": brief, "agent": worker });
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&[("a", "agents_delegate", &call.to_string())]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(h);
        h.say("brief it").await;
        h.chat.wait_idle().await;
    }

    /// The newest system prompt of session `id`'s branch, and what it names reloaded.
    async fn newest_system(h: &Harness, id: i64) -> (String, Vec<String>) {
        let entries = h.full_transcript_of(id).await;
        let found = entries.into_iter().rev().find_map(|entry| match entry {
            ChatEntry::System { text, snapshot, .. } => Some((text, snapshot.reloaded)),
            _ => None,
        });
        found.expect("a system entry")
    }

    /// A brief's links become the pages its hire follows, told whole in its system prompt, and
    /// one not written yet named; the page's next revision makes the hire's next message a
    /// checkpoint that tells it, and a brief that links none keeps the pages.
    #[tokio::test]
    async fn a_hire_is_told_the_pages_its_brief_links_and_their_new_revisions() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        write_page(&h, "projects/api", "GET /items").await;
        brief_and_wait(
            &mut h,
            worker,
            "Use [[projects/api]]; [[projects/db]] comes later.",
        )
        .await;
        let (prompt, _) = newest_system(&h, worker).await;
        assert!(
            prompt.contains(
                "<wiki_page path=\"projects/api\" revision=\"1\">\nGET /items\n</wiki_page>\n\
                 Not written yet: projects/db."
            ),
            "{prompt}"
        );

        write_page(&h, "projects/api", "GET /items?page=2").await;
        brief_and_wait(&mut h, worker, "Again.").await;
        let (prompt, reloaded) = newest_system(&h, worker).await;
        assert!(
            prompt.contains(
                "<wiki_page path=\"projects/api\" revision=\"2\">\nGET /items?page=2\n\
                 </wiki_page>"
            ),
            "{prompt}"
        );
        assert_eq!(reloaded, ["the wiki page projects/api"]);
        let pages =
            h.db.call(move |conn| sessions::settings(conn, worker))
                .await
                .unwrap()
                .pages;
        assert_eq!(pages, ["projects/api", "projects/db"]);
    }

    /// A manager's line counts its workers' spend, as its budget does, and says apart what its own
    /// calls cost, so a cost report can say where the money went; a worker's has nothing apart.
    #[tokio::test]
    async fn the_overview_says_what_a_hire_spent_itself_apart_from_its_hires() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 80_000_000).await;
        let worker = hire(&h, manager, "worker", 20_000_000).await;
        h.db.call(move |conn| {
            for (session, nanos) in [
                (SESSION, 3_000_000),
                (manager, 20_000_000),
                (worker, 5_000_000),
            ] {
                conn.execute(
                    "INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos)
                     VALUES (?1, 'x', 'openrouter', 1, ?2)",
                    [session, nanos],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&[("o", "agents_overview", "{}")]),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("look").await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        // The chat's own: its tool's $0.003 and the call that asked, $0.0000125.
        assert_eq!(seen["your_budget"]["spent_in_all"], "$0.0280125");
        assert_eq!(seen["your_budget"]["spent_yourself_in_all"], "$0.0030125");
        let line = |id: i64| {
            seen["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|agent| agent["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(line(manager)["spent"], "$0.025");
        assert_eq!(line(manager)["spent_itself"], "$0.02");
        assert_eq!(line(worker)["spent"], "$0.005");
        assert_eq!(line(worker).get("spent_itself"), None);
    }

    /// A brief to a hire stopped for its budget that gives a budget no higher is refused, since
    /// the hire would stop again at once; a raise starts it, and so does a brief without a budget
    /// (the budget short may have been one above it, raised or renewed since).
    #[tokio::test]
    async fn a_brief_to_a_hire_stopped_for_its_budget_must_raise_it() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 80_000_000).await;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos)
                 VALUES (?1, 'x', 'openrouter', 1, 70000000)",
                [worker],
            )?;
            sessions::pause(conn, worker, Paused::Budget)
        })
        .await
        .unwrap();
        let brief = |budget: Option<f64>| {
            let mut brief = json!({ "brief": "Go on.", "agent": worker });
            if let Some(usd) = budget {
                brief["budget_usd"] = json!(usd);
            }
            brief.to_string()
        };
        let (lower, same, raised) = (brief(Some(0.075)), brief(Some(0.08)), brief(Some(0.15)));
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_delegate", &lower),
                ("b", "agents_delegate", &same),
                ("c", "agents_delegate", &raised),
            ]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("go on").await);
        let refused = |given: &str| {
            format!(
                "agent {worker} is stopped for its budget, and budget_usd ${given} doesn't raise \
                 its $0.08, of which it has spent $0.07: give more, by more than its stop said its \
                 next call was short"
            )
        };
        assert_eq!(got[0].1, refused("0.075"));
        assert_eq!(got[1].1, refused("0.08"));
        assert!(got[2].1.starts_with("Briefed worker"), "{}", got[2].1);
        until(&h, worker, &["user", "assistant"]).await;
        h.chat.wait_idle().await;

        // Stopped again, a brief without a budget goes.
        h.db.call(move |conn| sessions::pause(conn, worker, Paused::Budget))
            .await
            .unwrap();
        h.fake = FakeEndpoint::start(vec![
            calls_reply(&[("d", "agents_delegate", &brief(None))]),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        let got = results(&h.say("go on again").await);
        let last = &got.last().unwrap().1;
        assert!(last.starts_with("Briefed worker"), "{last}");
        h.chat.wait_idle().await;
    }

    /// A hire's budget is for its lifetime and the foreman's is an allowance: a raise is checked by
    /// the room it gives past what the hire has spent, so a hire that has spent most of one
    /// allowance can still be given the next.
    #[tokio::test]
    async fn a_raise_counts_from_what_the_hire_has_spent() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 80_000_000).await;
        h.db.call(move |conn| {
            conn.execute(
                "INSERT INTO tool_spend (session_id, call_id, provider, calls, cost_nanos)
                 VALUES (?1, 'x', 'openrouter', 1, 70000000)",
                [worker],
            )
        })
        .await
        .unwrap();
        let raise = |usd: f64| json!({ "brief": "More.", "agent": worker, "budget_usd": usd });
        let (over, fits) = (raise(0.171).to_string(), raise(0.17).to_string());
        let (under, used_up) = (raise(0.05).to_string(), raise(0.07).to_string());
        h.fake = FakeEndpoint::start(vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_delegate", &over),
                ("u", "agents_delegate", &under),
                ("v", "agents_delegate", &used_up),
                ("b", "agents_delegate", &fits),
            ]),
            text_reply("Done."),
            text_reply("Done."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("raise it").await);
        assert_eq!(
            got[0].1,
            "budget_usd is more than your own budget of $0.10 past the $0.07 it has spent"
        );
        // A budget at or below what the hire has spent would stop it before its first call.
        let spent_already = |given: &str| {
            format!(
                "budget_usd ${given} would be agent {worker}'s budget in all, and it has spent \
                 $0.07: give that plus what this brief needs, or leave budget_usd out to keep the \
                 budget it has"
            )
        };
        assert_eq!(got[1].1, spent_already("0.05"));
        assert_eq!(got[2].1, spent_already("0.07"));
        assert_eq!(
            got[3].1,
            format!(
                "Briefed worker #{worker} (hired), with a budget of $0.17 in all: $0.10 past the \
                 $0.07 it has spent. Its report comes back to you as a message when its turn ends."
            )
        );
        assert_eq!(
            agent_budget(&h, worker).await.unwrap().budget,
            usd(170_000_000)
        );
        h.chat.wait_idle().await;
    }

    #[test]
    fn a_new_budget_says_what_is_left_past_the_spend() {
        use super::new_budget;
        let usd = |nanos| crate::money::UsdNanos::from_nanos(nanos).unwrap();
        assert_eq!(
            new_budget(usd(500_000_000), usd(0)),
            ", with a budget of $0.50"
        );
        assert_eq!(
            new_budget(usd(2_000_000_000), usd(1_630_000_000)),
            ", with a budget of $2.00 in all: $0.37 past the $1.63 it has spent"
        );
        assert_eq!(
            new_budget(usd(1_000_000_000), usd(1_200_000_000)),
            ", with a budget of $1.00 in all, which the $1.20 it has spent already uses up"
        );
    }

    /// A brief with a model or a tier moves the hire onto it before the brief goes out, so its next
    /// call is on it, and its chat says who switched it. A harness worker stays on its harness,
    /// another's agent isn't touched, and `type` still can't change.
    #[tokio::test]
    async fn a_brief_with_a_model_or_tier_moves_the_hire_and_a_bad_switch_changes_nothing() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let codex = hire(&h, SESSION, "worker", 10_000_000).await;
        let manager = hire(&h, SESSION, "manager", 10_000_000).await;
        let theirs = hire(&h, manager, "worker", 1_000_000).await;
        let user = h.user;
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET provider = 'codex', model = 'gpt-5.6-luna'
                 WHERE id = ?1",
                [codex],
            )?;
            let tiers = r#"{"fast":{"provider":"openrouter","model":"vendor/fast"}}"#;
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers],
            )
        })
        .await
        .unwrap();
        let other = json!({ "provider": "openrouter", "model": "other/model" });
        let briefs = [
            json!({ "brief": "Again.", "agent": worker, "model": other }),
            json!({ "brief": "Quick.", "agent": worker, "tier": "fast" }),
            json!({ "brief": "Now.", "agent": codex, "model": other }),
            json!({ "brief": "Now.", "agent": codex, "model": { "provider": "codex",
                    "model": "gpt-5.6-luna", "on": "ELSEWHERE" } }),
            json!({ "brief": "Yours?", "agent": theirs, "model": other }),
            json!({ "brief": "As?", "agent": worker, "type": "reviewer" }),
            json!({ "brief": "Odd.", "agent": worker, "model": { "provider": "nope",
                    "model": "x" } }),
        ]
        .map(|args| args.to_string());
        let calls: Vec<(String, &str, &str)> = briefs
            .iter()
            .enumerate()
            .map(|(i, args)| (format!("b{i}"), "agents_delegate", args.as_str()))
            .collect();
        let refs: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, name, args)| (id.as_str(), *name, *args))
            .collect();
        let prices = prices_of(&["vendor/model", "other/model", "vendor/fast"]);
        let mut script = vec![prices, calls_reply(&refs)];
        script.extend((0..4).map(|_| text_reply("Done.")));
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);

        let got = results(&h.say("switch them").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        assert_eq!(
            said[0],
            format!(
                "Briefed worker #{worker} (hired), now on openrouter other/model. Its report \
                 comes back to you as a message when its turn ends."
            )
        );
        assert!(
            said[1].contains("now on openrouter vendor/fast"),
            "{}",
            said[1]
        );
        assert!(
            said[2].contains("a harness worker stays on its harness"),
            "{}",
            said[2]
        );
        assert!(said[3].contains("runs on its own machine"), "{}", said[3]);
        assert_eq!(
            said[4],
            format!(
                "agent {theirs} isn't one you hired: manager #{manager} (hired) hired it, so \
                 brief manager #{manager} (hired) to pass it on"
            )
        );
        assert!(
            said[5].contains(
                "with agent, give only brief, budget_usd, folders, report and model or tier"
            ),
            "{}",
            said[5]
        );
        assert!(said[6].contains("nope"), "{}", said[6]);
        assert_eq!(
            got.iter()
                .map(|(_, _, is_error)| *is_error)
                .collect::<Vec<_>>(),
            [false, false, true, true, true, true, true]
        );

        let model_of = |id: i64| {
            let app = app(&h);
            async move {
                let (_, listed) = call(&app, Method::GET, &format!("/sessions/{id}"), None).await;
                (
                    listed["session"]["provider"].clone(),
                    listed["session"]["model"].clone(),
                )
            }
        };
        // The second brief moved it again, to the tier's model; nothing else changed.
        assert_eq!(
            model_of(worker).await,
            (json!("openrouter"), json!("vendor/fast"))
        );
        assert_eq!(
            model_of(codex).await,
            (json!("codex"), json!("gpt-5.6-luna"))
        );
        assert_eq!(
            model_of(theirs).await,
            (json!("openrouter"), json!("vendor/model"))
        );
        // Its next call, started by the briefs, was on the tier's model, and its chat says who
        // switched it, each time.
        h.chat.wait_idle().await;
        assert!(
            h.fake
                .seen()
                .iter()
                .any(|req| req.body["model"] == "vendor/fast"),
            "{:?}",
            h.fake
                .seen()
                .iter()
                .map(|req| &req.body["model"])
                .collect::<Vec<_>>()
        );
        let notices: Vec<String> = h
            .transcript_of(worker)
            .await
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Notice { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [
                "director #1 (test) switched this agent's model to openrouter other/model.",
                "director #1 (test) switched this agent's model to openrouter vendor/fast.",
            ]
        );
    }

    #[tokio::test]
    async fn a_brief_with_folders_moves_the_hire_there_and_a_refused_list_changes_nothing() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        // The worker is on the laptop, served in process sharing `remote/` only.
        let remote = h.files.path().join("remote");
        for dir in ["ws/pkg", "ws/tests", "data"] {
            std::fs::create_dir_all(remote.join(dir)).unwrap();
        }
        std::fs::create_dir_all(h.files.path().join("unshared")).unwrap();
        let user = h.user;
        let laptop =
            h.db.call(move |conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [user.0],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
        )
        .scratch_in(remote.join(director_machine::scratch::ROOT));
        let machines = Arc::clone(&h.chat.env.machines);
        tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");
        let resolved =
            |path: std::path::PathBuf| dunce::canonicalize(path).unwrap().display().to_string();
        let (pkg, tests) = (
            resolved(remote.join("ws/pkg")),
            resolved(remote.join("ws/tests")),
        );
        let unshared = resolved(h.files.path().join("unshared"));
        let worker = hire(&h, SESSION, "worker", 20_000_000).await;
        let first = serde_json::to_string(&[&pkg]).unwrap();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET machine_id = ?2, folders = ?3 WHERE id = ?1",
                rusqlite::params![worker, laptop, first],
            )
        })
        .await
        .unwrap();
        let briefs = [
            json!({ "brief": "Add the tests.", "agent": worker, "folders": [pkg, tests] }),
            json!({ "brief": "Also there.", "agent": worker, "folders": [unshared] }),
            json!({ "brief": "Nowhere.", "agent": worker, "folders": [] }),
        ]
        .map(|args| args.to_string());
        let refs: Vec<(&str, &str, &str)> = ["a", "b", "c"]
            .into_iter()
            .zip(&briefs)
            .map(|(id, args)| (id, "agents_delegate", args.as_str()))
            .collect();
        // Its first turn, in `pkg` alone, and the report's; then the briefs, and what they start.
        let mut script = vec![vendor_model_prices(), text_reply("Started.")];
        script.push(text_reply("Noted."));
        script.push(calls_reply(&refs));
        script.extend((0..4).map(|_| text_reply("Done.")));
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);
        brief_by_hand(&h, worker, SESSION).await;
        h.chat.wait_idle().await;

        let got = results(&h.say("give it the tests").await);
        assert_eq!(
            got[0].1,
            format!(
                "Briefed worker #{worker} (hired), now in {pkg}, {tests}. Its report comes back \
                 to you as a message when its turn ends."
            )
        );
        assert!(got[1].1.contains(&unshared), "{}", got[1].1);
        assert!(
            got[2].1.contains("folders must name at least one"),
            "{}",
            got[2].1
        );
        assert_eq!(
            got.iter().map(|(_, _, error)| *error).collect::<Vec<_>>(),
            [false, true, true]
        );
        let folders =
            h.db.call(move |conn| Ok(sessions::settings(conn, worker)?.folders))
                .await
                .unwrap();
        assert_eq!(folders, [pkg.clone(), tests.clone()]);

        // Its next request, the brief's, has a fresh system prompt naming both; its chat says who
        // moved it.
        h.chat.wait_idle().await;
        // `seen` holds the fake's lock: let go of it before the next await.
        let system: Vec<String> = {
            let seen = h.fake.seen();
            // The worker's, where the brief is a message to it: the hirer's next call has it too,
            // in its own call's arguments.
            let briefed = seen
                .iter()
                .find(|req| {
                    let messages = req.body["messages"].as_array().into_iter().flatten();
                    messages.into_iter().any(|message| {
                        message["role"] == "user" && message.to_string().contains("Add the tests.")
                    })
                })
                .expect("the worker's call after the brief");
            briefed.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "system")
                .filter_map(|message| message["content"].as_str().map(str::to_owned))
                .collect()
        };
        assert!(
            system.iter().any(|part| part.contains(&tests)),
            "{system:?}"
        );
        let notices: Vec<String> = h
            .transcript_of(worker)
            .await
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Notice { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [format!(
                "director #1 (test) moved this agent to {pkg}, {tests}."
            )]
        );
    }

    /// Each model shows once, at its list prices: not a cache write's price or a longer prompt's,
    /// which the budget check counts (`pricing::worst_case`).
    #[tokio::test]
    async fn overview_shows_the_budget_machines_models_and_agents() {
        // `vendor_model_prices`, plus a dearer cache write and a dearer tier above 100k tokens.
        let prices = Reply::json(
            200,
            json!({ "data": [{
                "id": "vendor/model",
                "name": "Vendor Model",
                "context_length": 200000,
                "architecture": { "input_modalities": ["text"], "output_modalities": ["text"] },
                "pricing": { "prompt": "0.000001", "completion": "0.000005",
                             "input_cache_write": "0.00000125",
                             "overrides": [{ "min_prompt_tokens": 100000, "prompt": "0.000002",
                                             "completion": "0.00001" }] },
                "supported_parameters": ["tools"],
            }] }),
        );
        let mut h = harness(vec![
            prices,
            calls_reply(&[("o", "agents_overview", "{}")]),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        let waiting = hire(&h, SESSION, "worker", 10_000_000).await;
        h.db.call(move |conn| timers::set(conn, waiting, 5, "Check CI.", None))
            .await
            .unwrap();
        // The chat's own model is pinned too, after another.
        h.db.call(|conn| {
            conn.execute(
                "INSERT INTO model_pins (user_id, pins)
                 SELECT user_id, ?2 FROM chat_sessions WHERE id = ?1",
                rusqlite::params![
                    SESSION,
                    r#"[{"provider":"openrouter","model":"other/model"},
                        {"provider":"openrouter","model":"vendor/model"}]"#
                ],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("look").await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        // The call that asked for it cost $0.0000125. A chat with the Director's budget is an
        // allowance per message, and the overview says what the whole chat, and its own calls,
        // have spent too.
        assert_eq!(
            seen["your_budget"],
            json!({ "budget": "$0.10", "spent": "$0.0000125", "held_for_calls_in_flight": "$0.00",
                    "left": "$0.0999875", "capped_by": null,
                    "renews": "with each message from the user", "spent_in_all": "$0.0000125",
                    "spent_yourself_in_all": "$0.0000125" })
        );
        assert_eq!(
            seen["machines"],
            json!([{ "name": "this computer", "os": std::env::consts::OS, "online": true,
                     "offers_models": false }])
        );
        assert_eq!(
            seen["models"],
            json!([{ "provider": "openrouter", "model": "vendor/model", "on": null,
                     "usd_per_million_prompt_tokens": "1.00",
                     "usd_per_million_cached_prompt_tokens": null,
                     "usd_per_million_reply_tokens": "5.00", "window_tokens": 200000,
                     "longer_prompts": { "over_tokens": 100000,
                                         "usd_per_million_prompt_tokens": "2.00",
                                         "usd_per_million_cached_prompt_tokens": null,
                                         "usd_per_million_reply_tokens": "10.00" } },
                   { "provider": "openrouter", "model": "other/model", "on": null,
                     "usd_per_million_prompt_tokens": null,
                     "usd_per_million_cached_prompt_tokens": null,
                     "usd_per_million_reply_tokens": null, "window_tokens": null }])
        );
        // The chat itself tops its tree, and its turn runs. Each was active just now.
        let mut agents = seen["agents"].clone();
        for agent in agents.as_array_mut().unwrap() {
            let active = agent
                .as_object_mut()
                .unwrap()
                .remove("last_active")
                .unwrap();
            assert!(active.as_str().unwrap().starts_with("20"), "{active}");
        }
        assert_eq!(
            agents,
            json!([{ "id": SESSION, "hired_by": null, "level": 0, "role": "director",
                     "type": null, "title": "test", "provider": "openrouter",
                     "model": "vendor/model", "machine": null, "folders": [], "doing": "working",
                     "budget": "$0.10", "spent": "$0.0000125", "last_report": null },
                   { "id": worker, "hired_by": SESSION, "level": 1, "role": "worker",
                     "type": null, "title": "hired", "provider": "openrouter",
                     "model": "vendor/model", "machine": null, "folders": [], "doing": "idle",
                     "budget": "$0.01", "spent": "$0.00", "last_report": null },
                   { "id": waiting, "hired_by": SESSION, "level": 1, "role": "worker",
                     "type": null, "title": "hired", "provider": "openrouter",
                     "model": "vendor/model", "machine": null, "folders": [],
                     "doing": "waiting for its timer or a background command", "budget": "$0.01",
                     "spent": "$0.00", "last_report": null }])
        );
        assert_eq!(seen["agents_not_listed"], Value::Null);
    }

    /// An agent sets its task list, naming only agents below it, and each set replaces the list
    /// whole; the agent that hired another reads its progress and its working tasks on its
    /// overview line, and an agent with no list has none.
    #[tokio::test]
    async fn a_task_list_is_stored_whole_and_shows_on_the_hirers_overview_line() {
        let mut h = harness(vec![]).await;
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        let list = |tasks: Value| json!({ "tasks": tasks }).to_string();
        let first = list(json!([
            { "title": "Write the schema", "status": "done" },
            { "title": "Add the API route", "status": "working", "agent": manager,
              "note": "waiting on the schema" },
            { "title": "Ship", "status": "pending" },
            { "title": "Polish", "status": "dropped" },
        ]));
        let elsewhere = list(json!([{ "title": "Not mine", "status": "pending", "agent": 999 }]));
        // The foreman is no agent below itself.
        let itself = list(json!([{ "title": "Me", "status": "pending", "agent": SESSION }]));
        let replacing = list(json!([{ "title": "Ship", "status": "done" }]));
        let script = vec![
            vendor_model_prices(),
            calls_reply(&[
                ("a", "agents_overview", "{}"),
                ("b", "tasks_update", &first),
                ("c", "tasks_update", &elsewhere),
                ("d", "tasks_update", &itself),
                ("e", "tasks_update", &replacing),
            ]),
            text_reply("Noted."),
        ];
        h.fake = FakeEndpoint::start(script).await;
        read_prices_from_the_fake(&mut h);
        // The manager's list, as its own `tasks_update` stored it.
        let stored = json!([
            { "title": "Write the schema", "status": "done", "agent": null, "note": null },
            { "title": "Add the API route", "status": "working", "agent": worker, "note": null },
            { "title": "Ship", "status": "pending", "agent": null, "note": null },
            { "title": "Polish", "status": "dropped", "agent": null, "note": null },
        ])
        .to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET tasks = ?2 WHERE id = ?1",
                rusqlite::params![manager, stored],
            )
        })
        .await
        .unwrap();

        let got = results(&h.say("Plan it.").await);
        let said: Vec<&str> = got.iter().map(|(_, output, _)| output.as_str()).collect();
        // Done of those not dropped, and the tasks being worked on; the others have no list yet.
        // (A chat with the Director sees the whole tree, itself on top.)
        let overview: Value = serde_json::from_str(said[0]).unwrap();
        let lines: Vec<(&Value, Option<&Value>)> = overview["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|agent| (&agent["id"], agent.get("tasks")))
            .collect();
        assert_eq!(
            lines,
            [
                (&json!(SESSION), None),
                (&json!(manager), Some(&json!("1/3; now: Add the API route"))),
                (&json!(worker), None)
            ]
        );
        assert_eq!(
            said[1],
            "Saved: 1 of 3 done; working on: Add the API route."
        );
        for refused in &said[2..4] {
            assert!(
                refused.starts_with("agent ") && refused.contains("doesn't work below you"),
                "{refused}"
            );
        }
        assert_eq!(said[4], "Saved: 1 of 1 done.");
        let is_error: Vec<bool> = got.iter().map(|(_, _, is_error)| *is_error).collect();
        assert_eq!(is_error, [false, false, true, true, false]);
        // The last one replaced the first whole.
        let mine =
            h.db.call(|conn| crate::tasks::load(conn, SESSION))
                .await
                .unwrap();
        assert_eq!(
            mine.iter()
                .map(|task| task.title.as_str())
                .collect::<Vec<_>>(),
            ["Ship"]
        );
    }

    /// Each of the user's machines shows the folders it shares while it is online, which is where
    /// a hire's folders may be; one that is offline can't say, so it shows none.
    #[tokio::test]
    async fn overview_shows_the_folders_each_online_machine_shares() {
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("o", "agents_overview", "{}")]),
            text_reply("Seen."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let remote = h.files.path().join("remote");
        std::fs::create_dir_all(remote.join("data")).unwrap();
        let user = h.user;
        let (laptop, _desk) =
            h.db.call(move |conn| {
                let add = |name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![user.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add("Laptop")?, add("Desk")?))
            })
            .await
            .unwrap();
        let machines = Arc::clone(&h.chat.env.machines);
        let root = dunce::canonicalize(&remote).unwrap();
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![root.clone()]),
        )
        .scratch_in(remote.join(director_machine::scratch::ROOT));
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move { machines.serve_in_process(laptop, shared, None, None).await }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");

        let got = results(&h.say("look").await);
        let seen: Value = serde_json::from_str(&got[0].1).unwrap();
        // By name, after this computer: the desk never linked.
        assert_eq!(
            seen["machines"],
            json!([{ "name": "this computer", "os": std::env::consts::OS, "online": true,
                     "offers_models": false },
                   { "name": "Desk", "os": "linux", "online": false, "offers_models": false },
                   { "name": "Laptop", "os": "linux", "online": true, "offers_models": false,
                     "shared_folders": [root.to_str().unwrap()] }])
        );
        serving.abort();
    }
}
