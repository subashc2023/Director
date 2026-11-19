//! The `agents` toolset's calls (`agents_delegate`, `agents_overview`): hiring, briefing and
//! what a hirer is shown. A child of `chat`, so it shares the turn engine's private state; the
//! rules that need no chat (depth, reports, machine names) are in `agents`.

use super::*;

/// A model choice resolved (`Chat::resolve_choice`).
pub(super) struct Resolved {
    pub provider: &'static ProviderDef,
    pub model: String,
    /// For a machine's model, its machine.
    pub machine: Option<OnMachine>,
    /// For a harness, the `on` the choice gave, if any.
    pub harness_on: Option<Option<String>>,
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
                self.hire(session, settings, call, &delegation.brief, *new)
                    .await?
            }
            Hire::Agent { id, budget } => {
                let brief = (id, budget, delegation.brief.as_str());
                self.brief(session, settings, call, brief).await?
            }
        };
        if let Err(why) = done {
            store_result(&self.db, session, call, Outcome::error(why), None).await?;
        }
        Ok(())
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
        let (hirer, depth) = self
            .db
            .call(move |conn| {
                Ok((
                    agents::agent(conn, parent)?,
                    agents::depth(conn, parent)? + 1,
                ))
            })
            .await?;
        let Some((hirer, _)) = hirer else {
            return Ok(Err("only an agent hires".into()));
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
        let title = sessions::title_from(new.title.as_deref().unwrap_or(brief));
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

    /// Briefs agent `id`, which agent `session` hired, with `brief` (naming `session`), gives it
    /// a new `budget` when one is given, and resumes it if it was paused: queued for its running
    /// turn's next step, or a turn on it starts (`wake`). Nothing changes once `session` is
    /// paused, as by a Stop while this call ran.
    async fn brief(
        self: &Arc<Self>,
        session: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        (id, budget, brief): (i64, Option<UsdNanos>, &str),
    ) -> rusqlite::Result<Result<(), String>> {
        let started = Instant::now();
        let (Some(user), Some(own)) = (settings.user, settings.budget) else {
            return Ok(Err(format!("not run: {NOT_IN_TEAM}")));
        };
        if budget.is_some_and(|budget| budget > own) {
            return Ok(Err(format!(
                "budget_usd is more than your own budget of ${own}"
            )));
        }
        let brief = brief.to_owned();
        let call = call.clone();
        let briefed = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let not_yours =
                    || format!("agent {id} isn't one you hired; agents_overview lists yours");
                let (Some((agent, Some(parent))), Some((hirer, _))) =
                    (agents::agent(&tx, id)?, agents::agent(&tx, session)?)
                else {
                    return Ok(Err(not_yours()));
                };
                if parent != session {
                    return Ok(Err(not_yours()));
                }
                // Stop's pause can come while this call runs: the brief would undo it.
                if sessions::paused(&tx, session)?.is_some() {
                    return Ok(Err(PAUSED_MEANWHILE.to_owned()));
                }
                let changes = sessions::Changes {
                    budget,
                    ..Default::default()
                };
                sessions::update(&tx, user, id, &changes)?;
                // A paused agent's parent may resume it: the user resumed the parent, or it had
                // stopped for a budget the brief raises.
                sessions::unpause(&tx, id)?;
                chat_store::queue_from(
                    &tx,
                    id,
                    session,
                    &format!("Brief from {hirer}:\n\n{brief}"),
                )?;
                let new_budget = budget
                    .map(|budget| format!(", with a budget of ${budget}"))
                    .unwrap_or_default();
                let result = format!(
                    "Briefed {agent}{new_budget}. Its report comes back to you as a message when \
                     its turn ends."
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
    /// What model `choice` (as `agents_overview` lists models) names for `user`'s chats in team
    /// `team`: its provider, its model, and for a machine's model the machine; for a harness, its
    /// `on` as given, which only the hire's machine can check. `Err` with why, for the model.
    pub(super) async fn resolve_choice(
        &self,
        user: UserId,
        team: i64,
        choice: tools::ModelChoice,
    ) -> rusqlite::Result<Result<Resolved, String>> {
        let provider = match providers::check_provider(&choice.provider)
            .and_then(|p| providers::check_model(p, &choice.model).map(|()| p))
        {
            Ok(provider) => provider,
            Err(why) => return Ok(Err(why)),
        };
        let (machine, harness_on) = match (provider.base, choice.on) {
            (Base::Harness(_), on) => (None, Some(on)),
            (Base::Machine, Some(name)) => {
                let named = name.clone();
                let found = self
                    .db
                    .call(move |conn| agents::model_machine_named(conn, user, team, &named))
                    .await?;
                match found {
                    Some(machine) => (Some(machine), None),
                    None => {
                        return Ok(Err(format!(
                            "no machine named {name:?}; agents_overview lists them"
                        )));
                    }
                }
            }
            (Base::Machine, None) => {
                return Ok(Err(
                    "a machine's model needs on: its machine, as agents_overview lists it".into(),
                ));
            }
            (_, Some(_)) => {
                return Ok(Err(format!(
                    "on is for a machine's model, not {}'s",
                    provider.label
                )));
            }
            (_, None) => (None, None),
        };
        Ok(Ok(Resolved {
            provider,
            model: choice.model,
            machine,
            harness_on,
        }))
    }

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
                let waited = call_id.clone();
                let stored = call.clone();
                let denied = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        if !agents::decided(&tx, session, agent, &waited)? {
                            return Ok(false);
                        }
                        for (_, pending) in chat_store::unanswered_calls(&tx, agent)? {
                            let why = match pending.id == waited {
                                true => format!("denied by {decider}{said}"),
                                false => "not run: an earlier call was denied".to_owned(),
                            };
                            let outcome = Outcome::error(why);
                            chat_store::insert_tool_result(&tx, agent, &pending, &outcome, None)?;
                        }
                        chat_store::insert_notice(
                            &tx,
                            agent,
                            &format!("Stopped: a tool call was denied by {decider}."),
                        )?;
                        sessions::touch(&tx, agent)?;
                        let result = format!(
                            "Denied: {asker}'s call has your note as its error, and its turn \
                             ended; its report comes back as usual."
                        );
                        let outcome = Outcome::ok(result);
                        let ran_for = Some(started.elapsed());
                        chat_store::insert_tool_result(&tx, session, &stored, &outcome, ran_for)?;
                        tx.commit()?;
                        Ok(true)
                    })
                    .await?;
                if !denied {
                    return store_result(&self.db, session, &call, Outcome::error(stale()), None)
                        .await;
                }
                // A denial runs no turn, and an agent reports when a turn of its ends: this is
                // where its turn ended.
                if let Some(hirer) = self.report(agent).await? {
                    self.wake(hirer).await?;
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
        let (own, machines, shared, (pins, tiers, record), board) = self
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
                Ok((
                    budget::of(conn, session)?,
                    machines,
                    shared,
                    (
                        pins::load(conn, user)?.pins,
                        tiers::load(conn, user)?,
                        agents::track_record(conn, user)?,
                    ),
                    board,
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
            // A chat with the Director's is an allowance (`budget`), spent since the user's last
            // message.
            if settings.role == Some(Role::Foreman) {
                budget["renews"] = json!("with each message from the user");
            }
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
            models.push(json!({
                "provider": provider,
                "model": model,
                "on": on.map(|(_, label)| label),
                "usd_per_million_prompt_tokens": prices.map(|(prompt, _)| prompt.to_string()),
                "usd_per_million_reply_tokens": prices.map(|(_, reply)| reply.to_string()),
                "window_tokens": self.inference.context_window(&route, &model).await,
            }));
        }
        let agents: Vec<Value> = board
            .agents
            .iter()
            .map(|agent| {
                json!({
                    "id": agent.id,
                    "hired_by": agent.hired_by,
                    "level": agent.level,
                    "role": agent.role.label(),
                    "type": agent.agent_type,
                    "title": agent.title,
                    "provider": agent.provider,
                    "model": agent.model,
                    "machine": agent.machine,
                    "doing": doing(&agent.state),
                    "budget": agent.budget.map(dollars),
                    "spent": agent.spent.map(dollars),
                    "last_active": agent.last_active,
                    "last_report": agent.last_report,
                })
            })
            .collect();
        // How each type did on each model lately, for choosing the next hire's.
        let record: Vec<Value> = record
            .iter()
            .map(|done| {
                // A share of a valid amount is one too.
                let each = UsdNanos::from_nanos(done.spent.nanos() / i64::from(done.hired.max(1)))
                    .expect("a share of an amount");
                json!({
                    "type": done.kind,
                    "provider": done.provider,
                    "model": done.model,
                    "hired": done.hired,
                    "reports": done.reports,
                    "without_a_final_answer": done.without_an_answer,
                    "average_cost_per_hire": dollars(each),
                })
            })
            .collect();
        let mut overview = json!({
            "your_budget": budget,
            "machines": listed,
            "models": models,
            "tiers": listed_tiers,
            "agents": agents,
            format!("track_record_last_{}_days", agents::TRACK_DAYS): record,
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

/// What an agent on the board is doing, for the model.
fn doing(state: &agents::BoardState) -> String {
    match state {
        agents::BoardState::Working => "working".into(),
        agents::BoardState::Asking { held_by: None, .. } => {
            "waiting for the user to decide on a tool call".into()
        }
        agents::BoardState::Asking {
            held_by: Some(agent),
            ..
        } => format!("waiting for agent #{agent} to decide on a tool call"),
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
