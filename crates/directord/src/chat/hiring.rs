//! The `agents` toolset's calls (`agents_delegate`, `agents_overview`): hiring, briefing and
//! what a hirer is shown. A child of `chat`, so it shares the turn engine's private state; the
//! rules that need no chat (depth, reports, machine names) are in `agents`.

use super::*;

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
                self.hire(session, settings, call, &delegation.brief, new)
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
    /// Nothing is hired once `parent` is paused, as by a Stop while this call ran.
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
            None if same_machine => settings.folders.clone(),
            None => Vec::new(),
        };
        // The call's model or tier, else the type's. A tier is the model the account chose for
        // it; one it hasn't set, like a type that inherits, is the hirer's own.
        let tiers = self.db.call(move |conn| tiers::load(conn, user)).await?;
        let chosen = match (new.model, new.tier) {
            (Some(model), _) => Some(model),
            (None, Some(tier)) => tiers.get(tier).cloned(),
            (None, None) => agent_types::model_choice(&kind.model, &tiers),
        };
        let (provider, model, model_machine) = match chosen {
            None => match &settings.model_machine {
                Ok(machine) => (
                    settings.provider.clone(),
                    settings.model.clone(),
                    machine.clone(),
                ),
                Err(why) => return Ok(Err(why.to_string())),
            },
            Some(choice) => {
                let provider = match providers::check_provider(&choice.provider)
                    .and_then(|p| providers::check_model(p, &choice.model).map(|()| p))
                {
                    Ok(provider) => provider,
                    Err(why) => return Ok(Err(why)),
                };
                let on = match (provider.base, choice.on) {
                    (Base::Machine, Some(name)) => {
                        let team = team.id;
                        let named = name.clone();
                        let found = self
                            .db
                            .call(move |conn| agents::model_machine_named(conn, user, team, &named))
                            .await?;
                        match found {
                            Some(machine) => Some(machine),
                            None => {
                                return Ok(Err(format!(
                                    "no machine named {name:?}; agents_overview lists them"
                                )));
                            }
                        }
                    }
                    (Base::Machine, None) => {
                        return Ok(Err(
                            "a machine's model needs on: its machine, as agents_overview lists it"
                                .into(),
                        ));
                    }
                    (_, Some(_)) => {
                        return Ok(Err(format!(
                            "on is for a machine's model, not {}'s",
                            provider.label
                        )));
                    }
                    (_, None) => None,
                };
                (provider.id.to_owned(), choice.model, on)
            }
        };
        let Some(provider_def) = providers::find(&provider) else {
            return Ok(Err(format!("provider {provider} is no longer available")));
        };
        let route = Route {
            team,
            provider: provider_def,
            machine: model_machine.clone(),
        };
        if let Err(why) = self.inference.ready(&route) {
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
                    "Hired {agent}{as_kind} {place}, and a budget of ${budget}. Its report comes back to \
                     you as a message when its turn ends."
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
            return Ok(Err(PAUSED_MEANWHILE.to_owned()));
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
        let (own, machines, shared, (pins, tiers, record), hired) = self
            .db
            .call(move |conn| {
                let machines: Vec<(i64, String, String)> = conn
                    .prepare("SELECT id, name, os FROM machines WHERE user_id = ?1 ORDER BY name")?
                    .query_map([user.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                let shared = agents::shared_machines(conn, user, team.id)?;
                let mut hired = Vec::new();
                for agent in agents::hired_by(conn, session)? {
                    let awaiting: Option<String> = conn.query_row(
                        "SELECT awaiting_call_id FROM chat_sessions WHERE id = ?1",
                        [agent.id],
                        |row| row.get(0),
                    )?;
                    let waiting = sessions::waiting(conn, agent.id)?;
                    let budget = budget::of(conn, agent.id)?;
                    hired.push((budget, awaiting.is_some(), waiting, agent));
                }
                Ok((
                    budget::of(conn, session)?,
                    machines,
                    shared,
                    (
                        pins::load(conn, user)?.pins,
                        tiers::load(conn, user)?,
                        agents::track_record(conn, user)?,
                    ),
                    hired,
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
        for (id, name, os) in &machines {
            listed.push(
                json!({ "name": name, "os": os, "online": self.env.machines.is_online(*id),
                                "offers_models": self.env.machines.offered(*id).is_some() }),
            );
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
            .map(|(id, name, os)| {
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
        let agents: Vec<Value> = {
            let turns = self.lock();
            hired
                .into_iter()
                .map(|(budget, awaiting, waiting, agent)| {
                    let doing = if turns.is_busy(agent.id) {
                        "working"
                    } else if awaiting {
                        "waiting for the user to decide on a tool call"
                    } else if waiting {
                        "waiting for its timer or a background command"
                    } else {
                        "idle"
                    };
                    json!({
                        "id": agent.id,
                        "role": agent.role,
                        "title": agent.title,
                        "doing": doing,
                        "budget": budget.as_ref().map(|b| dollars(b.budget)),
                        "spent": budget.as_ref().map(|b| dollars(b.spent)),
                    })
                })
                .collect()
        };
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
        let overview = json!({
            "your_budget": budget,
            "machines": listed,
            "models": models,
            "tiers": listed_tiers,
            "your_agents": agents,
            format!("track_record_last_{}_days", agents::TRACK_DAYS): record,
        });
        Ok(Outcome::ok(overview.to_string()))
    }
}
