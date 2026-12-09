//! A chat's settings: readiness, team and machine checks, `create` and `update`.

use std::collections::BTreeMap;
use std::sync::Arc;

use director_machine::lock::LockState;

use super::schedules::Scheduled;
use crate::auth::UserId;
use crate::chat::engine::prompt::{offered, searches};
use crate::chat::engine::turns::Start;
use crate::chat::error::{SessionError, check_text};
use crate::chat::owned::Mine;
use crate::chat::{
    Chat, HIRE_KEEPS_ITS_TITLE, HIRES_GO_WITH, NEEDS_MODEL_MACHINE, NO_HARNESS_MACHINE,
    NOT_IN_TEAM, NOT_SHARED_FROM_PERSONAL,
};
use crate::chat_completions::CallOptions;
use crate::chat_store::{self, TurnKind};
use crate::director;
use crate::files::Reads;
use crate::inference::Route;
use crate::machines::{self, ModelAccess, OnMachine};
use crate::providers::{self, Base, ProviderDef};
use crate::sessions::{self, NewSession, NewSessionReply, Session, SessionUpdate};
use crate::storage;
use crate::teams::{self, Team};
use crate::tools::{self, ToolSettings};

impl Chat {
    /// `NotConfigured` when session `id`'s team can't use `provider` now (or, on provider
    /// `machine`, its model's machine was removed), and `Invalid` when its account is no longer in
    /// that team. A provider this build doesn't know passes: the turn says so in the transcript.
    /// `Locked` when `machine` is locked, by its last report. The machine enforces its lock on
    /// every call; this only saves starting a turn that can't use it.
    pub(super) fn check_unlocked(&self, machine: Option<i64>) -> Result<(), SessionError> {
        match machine {
            Some(machine) if self.env.machines.lock_state(machine) == LockState::Locked => {
                Err(SessionError::Locked)
            }
            _ => Ok(()),
        }
    }

    /// `StorageFull` when the chats of session `id`'s account hold its limit or more
    /// (`storage::chats_of`): nothing new starts there until it deletes some.
    pub(super) async fn check_storage(&self, id: i64) -> Result<(), SessionError> {
        let limits = self.storage;
        let used = self
            .db
            .call(move |conn| storage::chats_of(conn, limits, id))
            .await?;
        storage::chats_refused(used).map_or(Ok(()), |why| Err(SessionError::StorageFull(why)))
    }

    /// Whether session `id` may start a turn on `provider` now: `check_storage`, then what its
    /// provider needs.
    pub(super) async fn check_ready(&self, id: i64, provider: &str) -> Result<(), SessionError> {
        self.check_storage(id).await?;
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, id))
            .await?;
        let team = settings
            .team
            .ok_or_else(|| SessionError::Invalid(NOT_IN_TEAM.to_owned()))?;
        if let Some(kind) = providers::harness_of(provider) {
            let Some(machine) = settings.machine.map(|machine| machine.id) else {
                return Err(SessionError::Invalid(NO_HARNESS_MACHINE.to_owned()));
            };
            return self
                .db
                .call(move |conn| machines::harness_ready(conn, machine, kind))
                .await?
                .map_err(SessionError::NotConfigured);
        }
        match providers::find(provider) {
            Some(provider) => {
                let route = Route {
                    team,
                    provider,
                    machine: settings
                        .model_machine
                        .map_err(SessionError::NotConfigured)?,
                };
                self.inference
                    .ready(&route)
                    .map_err(SessionError::NotConfigured)
            }
            None => Ok(()),
        }
    }

    /// The team a session of `user`'s runs in: `id`, when they may use it (`teams::usable`), else
    /// `Invalid`; `None`: their personal team.
    pub(super) async fn team(&self, user: UserId, id: Option<i64>) -> Result<Team, SessionError> {
        let found = self
            .db
            .call(move |conn| match id {
                Some(id) => teams::usable(conn, user, id),
                None => teams::personal(conn, user),
            })
            .await?;
        found.ok_or_else(|| match id {
            Some(id) => SessionError::Invalid(format!("no team {id}")),
            // Every account has a personal team (`teams::ensure_personal`).
            None => SessionError::Db(rusqlite::Error::QueryReturnedNoRows),
        })
    }

    /// The machine a session of `user`'s in team `team` on `provider` runs its model on, from
    /// `id`: one the session may use (`machines::model_access`) for provider `machine`, which
    /// needs one, and none for any other provider, which takes none. `Invalid` otherwise; a
    /// machine it may not use is "no machine", as one that doesn't exist.
    pub(super) async fn model_machine(
        &self,
        user: UserId,
        team: i64,
        provider: &ProviderDef,
        id: Option<i64>,
    ) -> Result<Option<OnMachine>, SessionError> {
        match (provider.base, id) {
            (Base::Machine, Some(id)) => {
                match self.env.machines.model_access(user, team, id).await? {
                    ModelAccess::Usable(machine) => Ok(Some(machine)),
                    ModelAccess::NotShared | ModelAccess::Gone => {
                        Err(SessionError::Invalid(format!("no machine {id}")))
                    }
                }
            }
            (Base::Machine, None) => Err(SessionError::Invalid(NEEDS_MODEL_MACHINE.to_owned())),
            (_, Some(_)) => Err(SessionError::Invalid(format!(
                "model_machine_id is for provider {}, not {}",
                providers::MACHINE_PROVIDER,
                provider.id
            ))),
            (_, None) => Ok(None),
        }
    }

    /// `user`'s machine `id` (`None`: this computer); `Invalid` when it isn't theirs.
    pub(super) async fn machine(
        &self,
        user: UserId,
        id: Option<i64>,
    ) -> Result<Option<OnMachine>, SessionError> {
        let Some(id) = id else {
            return Ok(None);
        };
        match self.env.machines.find(user, id).await? {
            Some(machine) => Ok(Some(machine.into_machine())),
            None => Err(SessionError::Invalid(format!("no machine {id}"))),
        }
    }

    /// The provider `provider` names, or the default, and the model `model` names on it, or
    /// `DIRECTOR_MODEL` on OpenRouter, as a new chat checks them.
    pub(super) fn provider_and_model(
        &self,
        provider: Option<&str>,
        model: Option<String>,
    ) -> Result<(&'static ProviderDef, String), SessionError> {
        let provider = providers::check_provider(provider.unwrap_or(providers::DEFAULT_PROVIDER))
            .map_err(SessionError::Invalid)?;
        let model = match model {
            Some(model) => {
                providers::check_model(provider, &model).map_err(SessionError::Invalid)?;
                model
            }
            // `DIRECTOR_MODEL` is an OpenRouter id.
            None if provider.id == providers::DEFAULT_PROVIDER => {
                self.inference.default_model().to_owned()
            }
            None => {
                return Err(SessionError::Invalid(format!(
                    "a session on {} needs a model",
                    provider.label
                )));
            }
        };
        Ok((provider, model))
    }

    /// Creates `user`'s session, in the team it names or their personal team, from its first
    /// message and starts that message's turn.
    pub async fn create(
        self: &Arc<Self>,
        user: UserId,
        input: NewSession,
    ) -> Result<NewSessionReply, SessionError> {
        self.create_as(user, input, None).await
    }

    /// `create`, and with `run`, a schedule's run (`super::schedules`): titled as `run` says, with
    /// its schedule and its budget as the allowance. A run the server's shutdown refuses leaves no
    /// chat, so it can start at the next start.
    pub(super) async fn create_as(
        self: &Arc<Self>,
        user: UserId,
        input: NewSession,
        run: Option<Scheduled>,
    ) -> Result<NewSessionReply, SessionError> {
        check_text(&input.text, !input.files.is_empty())?;
        let limits = self.storage;
        let used = self
            .db
            .call(move |conn| storage::chats(conn, limits, user))
            .await?;
        if let Some(why) = storage::chats_refused(used) {
            return Err(SessionError::StorageFull(why));
        }
        let (provider, model) = self.provider_and_model(input.provider.as_deref(), input.model)?;
        // Its own tool settings are only its No memory choice; the Director's apply on top
        // (`sessions::settings`).
        let tools = ToolSettings {
            hidden_toolsets: match input.memory {
                true => Vec::new(),
                false => tools::MEMORY_TOOLSETS.map(str::to_owned).to_vec(),
            },
            tool_policies: BTreeMap::new(),
        };
        if let Some(tokens) = input.max_output_tokens {
            sessions::check_max_output_tokens(tokens).map_err(SessionError::Invalid)?;
        }
        let team = self.team(user, input.team_id).await?;
        let model_machine = self
            .model_machine(user, team.id, provider, input.model_machine_id)
            .await?;
        let model_machine_id = model_machine.as_ref().map(|machine| machine.id);
        let route = Route {
            team,
            provider,
            machine: model_machine,
        };
        self.inference
            .ready(&route)
            .map_err(SessionError::NotConfigured)?;
        let reads = match input.files.is_empty() {
            true => Reads::default(),
            false => self.inference.reads(&route, &model).await,
        };
        let attaching = self
            .attach((None, provider.id), reads, input.files, Vec::new())
            .await?;
        let machine = self.machine(user, input.machine_id).await?;
        self.check_unlocked(machine.as_ref().map(|machine| machine.id))?;
        let folders = match input.folders {
            Some(raw) => self.check_folders(user, machine.as_ref(), raw).await?,
            None => Vec::new(),
        };
        // A chat the user starts is with their Director, or with a folder its project's manager
        // (`plans/unified-director.md`): `make_director` below, then the folders' `update`.
        let role = Some(sessions::top_role(&folders));
        let machine_id = machine.as_ref().map(|machine| machine.id);
        let hidden = tools.hidden_toolsets.clone();
        let (mcp, shown) = self
            .db
            .call(move |conn| {
                let mcp = match machine_id {
                    Some(id) => machines::mcp_servers(conn, id)?,
                    None => Vec::new(),
                };
                Ok((mcp, director::tools(conn, user)?.hiding(&hidden)))
            })
            .await?;
        let offered = offered(
            &shown,
            (!folders.is_empty(), role, false),
            machine.as_ref(),
            &mcp,
            searches(self.inference.keys(), Some(team)),
        );
        // Folders on this computer passed its check above, so the account may use it. The chat
        // has no id yet, so no scratch folder: its next checkpoint names it.
        let (context, unread) = self
            .read_context(
                ((role, None, None), Some(team.id), Some(user)),
                machine.as_ref(),
                (&folders, None),
                offered,
                true,
            )
            .await?;

        // A first message of files alone is titled by its first file.
        let title = match (&run, attaching.first_name()) {
            (Some(run), _) => run.title.clone(),
            (None, Some(name)) if input.text.trim().is_empty() => sessions::title_from(name),
            _ => sessions::title_from(&input.text),
        };
        let scheduled = run.as_ref().map(|run| (run.schedule, run.budget));
        let text = input.text;
        let autopilot = input.autopilot;
        let options = CallOptions {
            effort: input.effort,
            max_output_tokens: input.max_output_tokens,
            conversation: None,
            native_pdfs: false,
        };
        // Past every check that refuses the chat, so a refused one leaves no file behind.
        let attach = self.store(attaching).await?;
        let (mut session, entry) = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                if let Some(id) = machine_id
                    && machines::find(&tx, user, id)?.is_none()
                {
                    return Ok(Err(SessionError::Invalid(format!(
                        "machine {id} was removed"
                    ))));
                }
                if let Some(id) = model_machine_id
                    && !matches!(
                        machines::model_access(&tx, user, team.id, id)?,
                        ModelAccess::Usable(_)
                    )
                {
                    return Ok(Err(SessionError::Invalid(format!(
                        "machine {id} was removed"
                    ))));
                }
                if teams::usable(&tx, user, team.id)?.is_none() {
                    return Ok(Err(SessionError::Invalid(format!(
                        "you left team {} meanwhile",
                        team.id
                    ))));
                }
                let owner = sessions::Owner { user, team };
                let created =
                    sessions::create(&tx, owner, &title, &model, &tools, provider.id, options)?;
                if autopilot {
                    let marks = sessions::Marks {
                        autopilot: Some(true),
                        ..Default::default()
                    };
                    sessions::mark(&tx, user, created.id, marks)?;
                }
                let mut session = sessions::make_director(&tx, user, created.id)?;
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
                    session = sessions::update(&tx, user, session.id, &changes)?
                        .expect("the session was created in this transaction");
                }
                if let Some((schedule, budget)) = scheduled {
                    match sessions::mark_scheduled(&tx, session.id, schedule, budget)? {
                        Some(marked) => session = marked,
                        None => {
                            return Ok(Err(SessionError::Invalid(
                                "its schedule was deleted meanwhile".to_owned(),
                            )));
                        }
                    }
                }
                let entry = chat_store::insert_first(&tx, session.id, &text, &attach)?;
                let read = chat_store::Read::All { unread };
                chat_store::refresh_context(&tx, session.id, context, read)?;
                chat_store::begin_turn(&tx, session.id, TurnKind::Messages)?;
                tx.commit()?;
                Ok(Ok((session, entry)))
            })
            .await??;
        self.summaries_due();
        // Nothing else knows the new session yet, so it can't be busy. A shutdown that began
        // since the message was stored refuses it, and the next start repairs the turn as
        // interrupted (`agents::repair_interrupted`), as after a crash.
        let reservation = match self.reserve(session.id) {
            Ok(reservation) => reservation,
            Err(SessionError::ShuttingDown) if scheduled.is_some() => {
                let id = session.id;
                self.db
                    .call(move |conn| sessions::delete(conn, user, id))
                    .await?;
                return Err(SessionError::ShuttingDown);
            }
            Err(err) => return Err(err),
        };
        self.launch(reservation, session.id, Start::Message);
        session.running = true;
        Ok(NewSessionReply { session, entry })
    }

    /// Changes the session's provider, model, thinking level, reply limit, folders, team, tool
    /// settings (a hire's: a chat with the Director has the Director's), an agent's budget and/or
    /// a chat's title; applies from its next model call. A new provider or
    /// model is checked against the other as they will be after the change: an OpenRouter session
    /// can't take `claude-haiku-5-5`, nor move to OpenRouter while it keeps that model. A new
    /// provider must be one the session's team may use (`Inference::base_for`).
    pub async fn update(
        self: &Arc<Self>,
        mine: Mine,
        update: SessionUpdate,
    ) -> Result<Session, SessionError> {
        let (user, id) = (mine.user(), mine.id());
        let model = update.model;
        let hidden_toolsets = update
            .hidden_toolsets
            .map(|ids| tools::parse_hidden(&ids))
            .transpose()
            .map_err(SessionError::Invalid)?;
        if let Some(policies) = &update.tool_policies {
            tools::check_policies(policies).map_err(SessionError::Invalid)?;
        }
        let tool_policies = update.tool_policies;
        let provider = update.provider;
        let model_machine_id = update.model_machine_id;
        let effort = update.effort;
        let max_output_tokens = update.max_output_tokens;
        let team_id = update.team_id;
        let budget = update.budget;
        let marks = sessions::Marks {
            starred: update.starred,
            archived: update.archived,
            autopilot: update.autopilot,
        };
        let title = update
            .title
            .as_deref()
            .map(sessions::check_title)
            .transpose()
            .map_err(SessionError::Invalid)?;
        let renamed = title.is_some();
        let shared = update.shared;
        if let Some(budget) = budget {
            sessions::check_budget(budget).map_err(SessionError::Invalid)?;
        }
        if let Some(provider) = &provider {
            providers::check_provider(provider).map_err(SessionError::Invalid)?;
        }
        if let Some(Some(machine)) = model_machine_id {
            // Checked for the team the session will be in.
            let team = match team_id {
                Some(team) => team,
                None => {
                    self.db
                        .call(move |conn| sessions::get(conn, user, id))
                        .await?
                        .ok_or(SessionError::NotFound)?
                        .team_id
                }
            };
            if !matches!(
                self.env.machines.model_access(user, team, machine).await?,
                ModelAccess::Usable(_)
            ) {
                return Err(SessionError::Invalid(format!("no machine {machine}")));
            }
        }
        if let Some(Some(tokens)) = max_output_tokens {
            sessions::check_max_output_tokens(tokens).map_err(SessionError::Invalid)?;
        }
        // Folders are checked on the machine they will be on: the one this update moves to, or
        // the session's own.
        let folders = if update.machine_id.is_some() || update.folders.is_some() {
            let machine_id = match update.machine_id {
                Some(machine_id) => machine_id,
                None => {
                    self.db
                        .call(move |conn| sessions::get(conn, user, id))
                        .await?
                        .ok_or(SessionError::NotFound)?
                        .machine_id
                }
            };
            let machine = self.machine(user, machine_id).await?;
            let paths = match update.folders {
                Some(raw) => self.check_folders(user, machine.as_ref(), raw).await?,
                None => Vec::new(),
            };
            Some((machine_id, paths))
        } else {
            None
        };
        let inference = Arc::clone(&self.inference);
        let updated = self
            .db
            .call(move |conn| {
                // One transaction, so the pair checked is the pair stored.
                let tx = conn.transaction()?;
                let Some(current) = sessions::get(&tx, user, id)? else {
                    return Ok(Ok(None));
                };
                if budget.is_some() && current.role.is_none() {
                    return Ok(Err(
                        "only an agent has a budget, and this is a plain chat".into()
                    ));
                }
                // A chat with the Director has the Director's tool settings (`director`).
                if (hidden_toolsets.is_some() || tool_policies.is_some())
                    && current.role.is_some()
                    && current.parent_id.is_none()
                {
                    return Ok(Err("these tool settings are the Director's: change them \
                                   in its settings"
                        .into()));
                }
                if team_id.is_some() && current.parent_id.is_some() {
                    return Ok(Err("a hired agent runs in its Director's team: move the \
                                   Director, and its agents move with it"
                        .into()));
                }
                // A harness worker's turns run in its CLI on its machine: its model and effort
                // may change, not the CLI, nor the machine; nor may another chat become one.
                let harness = providers::harness_of(&current.provider);
                if provider
                    .as_deref()
                    .is_some_and(|provider| providers::harness_of(provider) != harness)
                {
                    return Ok(Err(match harness {
                        Some(_) => "a harness worker stays on its harness: hire another worker \
                                    for another provider"
                            .into(),
                        None => "only a hire runs on a harness (agents_delegate)".into(),
                    }));
                }
                if harness.is_some() && update.machine_id.is_some_and(|m| m != current.machine_id) {
                    return Ok(Err("a harness worker runs on its machine: hire another \
                                   worker for another one"
                        .into()));
                }
                if model.is_some() || provider.is_some() {
                    let pair =
                        providers::check_provider(provider.as_deref().unwrap_or(&current.provider))
                            .and_then(|provider| {
                                providers::check_model(
                                    provider,
                                    model.as_deref().unwrap_or(&current.model),
                                )
                            });
                    if let Err(why) = pair {
                        return Ok(Err(why));
                    }
                }
                // A session on provider `machine` names the machine its model runs on, and only
                // such a session names one.
                let next_provider = provider.as_deref().unwrap_or(&current.provider);
                let on_machine = next_provider == providers::MACHINE_PROVIDER;
                let joining = on_machine && current.provider != providers::MACHINE_PROVIDER;
                match model_machine_id {
                    Some(Some(_)) if !on_machine => {
                        return Ok(Err(format!(
                            "model_machine_id is for provider {}, not {next_provider}",
                            providers::MACHINE_PROVIDER
                        )));
                    }
                    Some(None) if on_machine => return Ok(Err(NEEDS_MODEL_MACHINE.to_owned())),
                    None if joining => return Ok(Err(NEEDS_MODEL_MACHINE.to_owned())),
                    _ => {}
                }
                // Removed since its folders or its model machine were checked: neither can be
                // stored on it.
                if let Some(machine_id) = folders.as_ref().and_then(|(machine_id, _)| *machine_id)
                    && machines::find(&tx, user, machine_id)?.is_none()
                {
                    return Ok(Err(format!("machine {machine_id} was removed")));
                }
                // The model machine the session will have, in the team it will be in: checked when
                // either changes, so a chat can't move to a team its machine isn't shared with.
                let next_team = team_id.unwrap_or(current.team_id);
                let next_machine = model_machine_id.unwrap_or(current.model_machine_id);
                if on_machine
                    && (model_machine_id.is_some() || team_id.is_some())
                    && let Some(machine_id) = next_machine
                {
                    match machines::model_access(&tx, user, next_team, machine_id)? {
                        ModelAccess::Usable(_) => {}
                        ModelAccess::Gone => {
                            return Ok(Err(format!("machine {machine_id} was removed")));
                        }
                        // Named in this update, so checked above; unshared since.
                        ModelAccess::NotShared if model_machine_id.is_some() => {
                            return Ok(Err(format!("no machine {machine_id}")));
                        }
                        ModelAccess::NotShared => {
                            let name: String = tx.query_row(
                                "SELECT name FROM machines WHERE id = ?1",
                                [machine_id],
                                |row| row.get(0),
                            )?;
                            return Ok(Err(format!(
                                "{name}'s models aren't shared with that team; pick another \
                                 model first"
                            )));
                        }
                    }
                }
                if let Some(team) = team_id
                    && teams::usable(&tx, user, team)?.is_none()
                {
                    return Ok(Err(format!("no team {team}")));
                }
                // A provider picked here is one the session's team, as it will be, may use at
                // all. A key it lacks can still be added. A machine's models are its owner's in
                // any team.
                if let Some(picked) = provider
                    .as_deref()
                    .and_then(providers::find)
                    .filter(|picked| !matches!(picked.base, Base::Machine))
                {
                    let team = match team_id {
                        Some(team) => teams::usable(&tx, user, team)?,
                        None => sessions::team(&tx, id)?,
                    };
                    if let Some(Err(why)) = team.map(|team| inference.base_for(team, picked)) {
                        return Ok(Err(why.to_string()));
                    }
                }
                let changes = sessions::Changes {
                    model: model.as_deref(),
                    hidden_toolsets: hidden_toolsets.as_deref(),
                    tool_policies: tool_policies.as_ref(),
                    provider: provider.as_deref(),
                    model_machine_id,
                    effort,
                    max_output_tokens,
                    folders: folders
                        .as_ref()
                        .map(|(machine_id, paths)| sessions::Folders {
                            machine_id: *machine_id,
                            paths,
                        }),
                    team_id,
                    budget,
                };
                if marks.starred.is_some() || marks.archived.is_some() || marks.autopilot.is_some()
                {
                    // Any agent may be archived; stars and Autopilot are for a chat the user started.
                    if current.parent_id.is_some()
                        && (marks.starred.is_some() || marks.autopilot.is_some())
                    {
                        return Ok(Err(HIRES_GO_WITH.into()));
                    }
                    sessions::mark(&tx, user, id, marks)?;
                }
                if shared.is_some() && current.parent_id.is_some() {
                    return Ok(Err(HIRES_GO_WITH.into()));
                }
                if shared == Some(true) && teams::is_personal(&tx, next_team)? {
                    return Ok(Err(NOT_SHARED_FROM_PERSONAL.into()));
                }
                if let Some(title) = &title {
                    if current.parent_id.is_some() {
                        return Ok(Err(HIRE_KEEPS_ITS_TITLE.into()));
                    }
                    sessions::rename(&tx, user, id, title)?;
                }
                // Starring, archiving, Autopilot or a title alone leaves `updated_at`, and the
                // chat's place.
                let mut session = match changes == sessions::Changes::default() {
                    true => sessions::get(&tx, user, id)?,
                    false => sessions::update(&tx, user, id, &changes)?,
                };
                if let Some(team) = team_id {
                    sessions::move_agents(&tx, id, team)?;
                }
                // After a move, which ends sharing: so it is shared with the team it moved to.
                if let Some(shared) = shared {
                    sessions::share(&tx, user, id, shared)?;
                }
                // Read again: a move ends sharing in a trigger, after `RETURNING` read the row.
                if team_id.is_some() || shared.is_some() {
                    session = sessions::get(&tx, user, id)?;
                }
                tx.commit()?;
                Ok(Ok(session))
            })
            .await?;
        let mut session = updated
            .map_err(SessionError::Invalid)?
            .ok_or(SessionError::NotFound)?;
        // An archived chat or agent is stopped, with the agents below it, as Stop does, and their
        // kernels end.
        if marks.archived == Some(true) {
            self.stop(mine).await?;
            self.end_sessions(id).await?;
        } else if marks.starred.is_some()
            || marks.archived.is_some()
            || marks.autopilot.is_some()
            || renamed
            || shared.is_some()
        {
            self.list_changed();
        }
        session.running = self.lock().is_busy(id);
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Extension;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use director_machine::protocol::{Answer, Op};
    use serde_json::{Value, json};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    use super::*;
    use crate::chat::api::messages::SendReply;
    use crate::chat::test_support::{
        SEARCH, SESSION, app, app_as, brief_by_hand, call, calls_reply, delta, gated, harness,
        hire, kinds, make_foreman, messages_uri, notice_text, paused_of, priced_harness, prices_of,
        read_prices_from_the_fake, results, running, second_team, set_director_tools,
        streams_then_holds, team_of, text_reply, texts, vendor_model_prices,
    };
    use crate::chat::{MAX_USER_CHARS, MODEL_ATTEMPTS};
    use crate::chat_completions::fake::{FakeEndpoint, Reply};
    use crate::chat_store::ChatEntry;
    use crate::context;
    use crate::db::Db;
    use crate::money::UsdNanos;
    use crate::notes;
    use crate::providers::NotReady;
    use crate::sessions::Paused;
    use crate::sessions::tests::insert_user;
    use crate::tools::Policy;
    use crate::wiki;

    #[tokio::test]
    async fn creating_a_session_stores_its_first_message_titles_it_and_starts_its_turn() {
        let prices = prices_of(&["vendor/model", "other/model"]);
        let h = priced_harness(prices, vec![text_reply("Hello!")]).await;
        let app = app(&h);
        // The Director hides wake: so does every chat with it.
        set_director_tools(&h, r#"["wake"]"#, r#"{"files_write":"ask"}"#).await;
        let long = format!("  {}\nsecond line", "é".repeat(100));
        let (status, reply) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({ "text": long, "model": "other/model" })),
        )
        .await;

        assert_eq!(status, StatusCode::ACCEPTED);
        let session = &reply["session"];
        assert_eq!(session["id"], 2);
        assert_eq!(session["title"], format!("{}…", "é".repeat(80)));
        assert_eq!(session["model"], "other/model");
        // Its own: none; the Director's are its.
        assert_eq!(
            (
                &session["hidden_toolsets"],
                &session["tool_policies"],
                &session["memory"]
            ),
            (&json!([]), &json!({}), &json!(true))
        );
        assert_eq!(session["awaiting_approval"], Value::Null);
        assert_eq!(session["running"], true);
        assert_eq!(reply["entry"]["kind"], "user");
        assert_eq!(reply["entry"]["text"], long.as_str());

        h.chat.wait_for_turn(2).await;
        // After the price list, the turn ran on the session's model with only the shown toolsets
        // on: a chat with the Director keeps notes and hires.
        assert_eq!(h.fake.seen()[1].body["model"], "other/model");
        assert_eq!(
            h.request_tools(1).unwrap(),
            [
                "history_search",
                "history_read",
                "wiki_list",
                "wiki_read",
                "wiki_search",
                "wiki_find",
                "wiki_write",
                "wiki_edit",
                "wiki_delete",
                "notes_read",
                "notes_find",
                "notes_write",
                "notes_edit",
                "agents_delegate",
                "agents_overview",
                "agents_decide",
                "context_compact",
                "web_fetch",
                "llm_map",
                "tasks_update",
                "rules_set",
                "user_tell"
            ]
        );
        assert_eq!(kinds(&h.transcript_of(2).await), ["user", "assistant"]);
        assert!(h.transcript().await.is_empty());

        // Without a model the daemon's default applies.
        let (_, reply) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({ "text": "short", "model": null })),
        )
        .await;
        assert_eq!(reply["session"]["model"], "vendor/model");
        assert_eq!(reply["session"]["title"], "short");

        // A first message of files alone is titled by its first file, as it's stored.
        let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, "# Plan");
        let file = json!({ "name": "C:\\notes\\plan.md", "data": data });
        let (status, reply) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({ "text": " ", "files": [file] })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(
            (
                &reply["session"]["title"],
                &reply["entry"]["files"][0]["name"]
            ),
            (&json!("plan.md"), &json!("plan.md"))
        );
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn an_invalid_new_session_is_refused_and_creates_nothing() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let bad = [
            json!({ "text": "  ", "model": null }),
            json!({ "text": "x".repeat(MAX_USER_CHARS + 1), "model": null }),
            json!({ "text": "hi", "model": "not a model" }),
        ];
        for body in bad {
            let (status, reply) = call(&app, Method::POST, "/sessions", Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(reply["error"].is_string());
        }
        // A misspelled field is refused, not ignored (a typo would leave memory on), as are the
        // tool settings, which are the Director's now.
        for body in [
            json!({ "text": "hi", "model": null, "mem": false }),
            json!({ "text": "hi", "model": null, "memory": "no" }),
            json!({ "text": "hi", "model": null, "hidden_toolsets": [] }),
            json!({ "text": "hi", "model": null, "tool_policies": {} }),
        ] {
            let (status, _) = call(&app, Method::POST, "/sessions", Some(body.clone())).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        }

        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(h.chat.running_turns(), 0);
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn patch_validates_changes_only_what_is_given_and_moves_updated_at() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let long_ago = "2020-01-01T00:00:00.000Z";
        h.db.call(move |conn| conn.execute("UPDATE chat_sessions SET updated_at = ?1", [long_ago]))
            .await
            .unwrap();

        let (status, body) = call(
            &app,
            Method::PATCH,
            &uri,
            Some(json!({ "hidden_toolsets": ["wake", "history", "wake"] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["hidden_toolsets"], json!(["history", "wake"]));
        assert_eq!(body["model"], "vendor/model", "the model stays");
        assert!(body["updated_at"].as_str().unwrap() > long_ago);

        let (status, body) = call(
            &app,
            Method::PATCH,
            &uri,
            Some(json!({ "model": "~anthropic/claude-sonnet-latest" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["model"], "~anthropic/claude-sonnet-latest");
        assert_eq!(
            body["hidden_toolsets"],
            json!(["history", "wake"]),
            "the hidden toolsets stay"
        );
        let (_, body) = call(
            &app,
            Method::PATCH,
            &uri,
            Some(json!({ "hidden_toolsets": [] })),
        )
        .await;
        assert_eq!(body["hidden_toolsets"], json!([]));

        // Refusals change nothing.
        for bad in [
            json!({ "model": "no slash" }),
            json!({ "model": "a/b/c" }),
            json!({ "model": "" }),
            json!({ "hidden_toolsets": ["history", "frobnicate"] }),
            json!({ "tool_policies": { "wiki_list": "ask", "frobnicate": "deny" } }),
        ] {
            let (status, reply) = call(&app, Method::PATCH, &uri, Some(bad.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(reply["error"].is_string());
        }
        let (status, _) = call(
            &app,
            Method::PATCH,
            &uri,
            Some(json!({ "hiddenToolsets": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, state) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(state["session"]["model"], "~anthropic/claude-sonnet-latest");
        assert_eq!(state["session"]["hidden_toolsets"], json!([]));
        assert_eq!(
            state["session"]["tool_policies"]["wiki_list"], "allow",
            "a refused PATCH applied none of its policies"
        );
    }

    #[tokio::test]
    /// Every refusal is in `folders`' own tests; this checks both routes go through the check.
    async fn a_chats_folders_are_checked_and_stored_resolved() {
        let h = harness(vec![text_reply("Hello!")]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let ws = h.files.path().join("ws");
        for dir in ["a", "b"] {
            std::fs::create_dir(ws.join(dir)).unwrap();
        }
        let given = |rel: &str| ws.join(rel).to_str().unwrap().to_owned();
        let stored = |rel: &str| {
            let path = dunce::canonicalize(ws.join(rel)).unwrap();
            path.to_str().unwrap().to_owned()
        };

        let (_, body) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(body["session"]["folders"], json!([]));
        // A path with `..` in it is stored resolved, in the order given.
        let roundabout = format!("{}/../a", given("b"));
        let folders = json!({ "folders": [given("b"), roundabout] });
        let (status, body) = call(&app, Method::PATCH, &uri, Some(folders)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let both = json!([stored("b"), stored("a")]);
        assert_eq!(body["folders"], both);
        let (_, body) = call(&app, Method::PATCH, &uri, Some(json!({ "model": "a/b" }))).await;
        assert_eq!(body["folders"], both, "left out: unchanged");

        // A refusal says why and changes nothing, and no session is created from one.
        let data = h.files.path().join("data").to_str().unwrap().to_owned();
        for (folders, says) in [
            (json!([given("nope")]), "does not exist"),
            (json!([data]), "data directory"),
            (json!([given("a"), given("a")]), "chosen twice"),
        ] {
            let patch = json!({ "folders": folders });
            let (status, reply) = call(&app, Method::PATCH, &uri, Some(patch)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{folders}");
            let error = reply["error"].as_str().unwrap();
            assert!(error.contains(says), "{folders}: {error}");
            let body = json!({ "text": "hi", "model": null, "folders": folders });
            let (status, _) = call(&app, Method::POST, "/sessions", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{folders}");
        }
        let (_, body) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(body["session"]["folders"], both);
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(
            listed.as_array().unwrap().len(),
            1,
            "no session was created"
        );

        let (_, body) = call(&app, Method::PATCH, &uri, Some(json!({ "folders": [] }))).await;
        assert_eq!(body["folders"], json!([]));

        // A new session can start with folders.
        let body = json!({ "text": "hi", "model": null, "folders": [given("a")] });
        let (status, reply) = call(&app, Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["folders"], json!([stored("a")]));
        h.chat.wait_for_turn(2).await;
    }

    /// The system prompts of `session`'s transcript, oldest first.
    async fn system_prompts(h: &crate::chat::test_support::Harness, session: i64) -> Vec<String> {
        h.full_transcript_of(session)
            .await
            .into_iter()
            .filter_map(|entry| match entry {
                ChatEntry::System { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// A chat the user starts with a folder is its project's manager, at the top of its own tree
    /// (`plans/unified-director.md`): a manager's prompt with its own lines and none of the
    /// Director's, the notes a hire is told, the agents tools without the notes tools, and a
    /// budget, an allowance as every chat the user starts has. Its folders removed, it is the
    /// Director again, with a fresh system prompt at its next message; a folder again, a manager.
    #[tokio::test]
    async fn a_chat_started_with_a_folder_is_its_projects_manager_until_it_has_none() {
        let h = priced_harness(
            vendor_model_prices(),
            vec![text_reply("Managing."), text_reply("Directing.")],
        )
        .await;
        let user = h.user;
        h.db.call(move |conn| {
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            for note in [notes::Note::Environment, notes::Note::Memory] {
                let by = wiki::Author::Person(user);
                let limits = crate::storage::Limits::DEFAULT;
                wiki::write(conn, limits, team, &note.path(), Some("Noted."), by, None)?
                    .expect("the note is written");
            }
            Ok(())
        })
        .await
        .unwrap();
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let ws = ws.to_str().unwrap().to_owned();
        let body = json!({ "text": "Fix the tests", "folders": [ws] });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let session = &reply["session"];
        assert_eq!(
            (&session["role"], &session["parent_id"]),
            (&json!("manager"), &json!(null))
        );
        let id = session["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;

        let first = system_prompts(&h, id).await.remove(0);
        assert!(
            first.contains(&context::started_manager_lines(true)),
            "{first}"
        );
        assert!(!first.contains(context::FOREMAN_PROMPT), "{first}");
        assert!(first.contains("<note name=\"environment\"") && !first.contains("name=\"memory\""));
        let frozen =
            h.db.call(move |conn| chat_store::frozen(conn, id))
                .await
                .unwrap()
                .expect("a system entry");
        let offered: Vec<&str> = frozen.tools.iter().map(|tool| tool.name.as_str()).collect();
        for tool in ["agents_delegate", "agents_decide", "files_edit"] {
            assert!(offered.contains(&tool), "{tool}: {offered:?}");
        }
        assert!(!offered.contains(&"notes_read"), "{offered:?}");
        assert!(
            crate::chat::test_support::agent_budget(&h, id)
                .await
                .is_some()
        );

        let uri = format!("/sessions/{id}");
        let (status, body) = call(
            &app(&h),
            Method::PATCH,
            &uri,
            Some(json!({ "folders": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["role"], "foreman");
        h.say_in(id, "Now just talk").await;
        let systems = system_prompts(&h, id).await;
        assert_eq!(systems.len(), 2);
        assert!(
            systems[1].contains(context::FOREMAN_PROMPT),
            "{}",
            systems[1]
        );
        let (_, body) = call(
            &app(&h),
            Method::PATCH,
            &uri,
            Some(json!({ "folders": [ws] })),
        )
        .await;
        assert_eq!(body["role"], "manager");
    }

    /// A manager the user started asks the user, as nobody is above it; an agent it hires asks it.
    #[tokio::test]
    async fn a_manager_the_user_started_asks_the_user_and_its_hires_ask_it() {
        let h = priced_harness(
            vendor_model_prices(),
            vec![calls_reply(&[("c1", "history_search", SEARCH)])],
        )
        .await;
        set_director_tools(&h, "[]", r#"{"history_search":"ask"}"#).await;
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let body = json!({ "text": "Look back", "folders": [ws] });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let id = reply["session"]["id"].as_i64().unwrap();
        h.chat.wait_for_turn(id).await;
        let (_, state) = call(&app(&h), Method::GET, &format!("/sessions/{id}"), None).await;
        assert_eq!(
            (
                &state["session"]["awaiting_approval"],
                &state["session"]["awaiting_with"]
            ),
            (&json!("c1"), &json!(null))
        );

        let worker = hire(&h, id, "worker", 1_000_000).await;
        let decider =
            h.db.call(move |conn| crate::agents::decider_from(conn, Some(id)))
                .await
                .unwrap();
        assert_eq!(decider.agent(), Some(id), "worker {worker}'s asks go to it");
    }

    #[tokio::test]
    async fn patching_tool_policies_merges_them_into_the_stored_ones() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let patch = |body: Value| {
            let app = app.clone();
            let uri = uri.clone();
            async move {
                let (status, session) = call(&app, Method::PATCH, &uri, Some(body)).await;
                assert_eq!(status, StatusCode::OK);
                session["tool_policies"].clone()
            }
        };
        assert_eq!(
            patch(json!({})).await,
            json!({ "history_search": "allow", "history_read": "allow", "wiki_list": "allow", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "allow", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" }),
            "every tool shows, allow by default"
        );
        assert_eq!(
            patch(json!({ "tool_policies": { "files_write": "ask" } })).await,
            json!({ "history_search": "allow", "history_read": "allow", "wiki_list": "allow", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "ask", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" })
        );
        // The next PATCH names other tools: write_file keeps its policy.
        assert_eq!(
            patch(json!({ "tool_policies": { "wiki_list": "deny", "history_search": "ask" } }))
                .await,
            json!({ "history_search": "ask","history_read": "allow", "wiki_list": "deny", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "ask", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" })
        );
        // Naming a tool sets it, allow included, and the others stay.
        assert_eq!(
            patch(json!({ "tool_policies": { "files_write": "allow" } })).await,
            json!({ "history_search": "ask","history_read": "allow", "wiki_list": "deny", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "allow", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" })
        );
        // Other fields, and an empty map, leave them be.
        assert_eq!(
            patch(json!({ "model": "a/b", "hidden_toolsets": ["wake"] })).await,
            json!({ "history_search": "ask","history_read": "allow", "wiki_list": "deny", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "allow", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" })
        );
        assert_eq!(
            patch(json!({ "tool_policies": {} })).await,
            json!({ "history_search": "ask","history_read": "allow", "wiki_list": "deny", "wiki_read": "allow", "wiki_search": "allow", "wiki_find": "allow", "wiki_write": "allow", "wiki_edit": "allow", "wiki_delete": "allow", "notes_read": "allow", "notes_find": "allow", "notes_write": "allow", "notes_edit": "allow", "files_list": "allow", "files_read": "allow", "files_search": "allow", "files_write": "allow", "files_edit": "allow", "shell_run": "allow", "shell_start": "allow", "shell_stop": "allow", "agents_delegate": "allow", "agents_overview": "allow", "agents_decide": "allow", "wake_after": "allow", "context_compact": "allow", "web_search": "allow", "web_fetch": "allow", "llm_map": "allow", "python_run": "allow", "terminal_send": "allow", "tasks_update": "allow", "rules_set": "allow", "user_tell": "allow", "hirer_ask": "allow" })
        );
    }

    #[tokio::test]
    async fn each_session_uses_its_own_model_and_a_change_applies_to_the_next_call() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        let other = h.new_session("second/model").await;
        let app = app(&h);

        h.say("one").await;
        h.say_in(other, "two").await;
        let (status, _) = call(
            &app,
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "model": "third/model" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        h.say("three").await;

        let models: Vec<String> = (0..3)
            .map(|n| h.fake.seen()[n].body["model"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(models, ["vendor/model", "second/model", "third/model"]);
    }

    #[tokio::test]
    async fn a_model_change_during_a_turn_applies_from_the_turns_next_call() {
        let g = gated(vec![calls_reply(&[("a", "history_search", SEARCH)])]);
        let mut script = g.replies;
        script.push(text_reply("done"));
        let h = harness(script).await;
        let app = app(&h);
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        // The first call is in flight; the change lands before the second is made.
        call(
            &app,
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "model": "changed/mid-turn" })),
        )
        .await;
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;

        assert_eq!(h.fake.seen()[0].body["model"], "vendor/model");
        assert_eq!(h.fake.seen()[1].body["model"], "changed/mid-turn");
    }

    #[tokio::test]
    async fn the_thinking_level_goes_with_each_call_and_a_change_applies_to_the_next() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let patch = |body: Value| {
            let app = app.clone();
            let uri = uri.clone();
            async move { call(&app, Method::PATCH, &uri, Some(body)).await }
        };

        h.say("at the default").await;
        let (status, session) = patch(json!({ "effort": "high" })).await;
        assert_eq!(
            (status, &session["effort"]),
            (StatusCode::OK, &json!("high"))
        );
        // A change that leaves the level out keeps it.
        let (_, session) = patch(json!({ "model": "other/model" })).await;
        assert_eq!(session["effort"], "high");
        h.say("at high").await;
        let (_, session) = patch(json!({ "effort": null })).await;
        assert_eq!(session["effort"], Value::Null);
        h.say("at the default again").await;
        // A name that isn't a level is refused like any malformed field, and changes nothing.
        let (status, _) = patch(json!({ "effort": "ultra" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, state) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(state["session"]["effort"], Value::Null);

        let seen = h.fake.seen();
        let sent: Vec<Option<Value>> = (0..3)
            .map(|n| seen[n].body.get("reasoning").cloned())
            .collect();
        // At the default, OpenRouter is asked to think at the model's own level.
        let default = Some(json!({ "enabled": true }));
        assert_eq!(
            sent,
            [default.clone(), Some(json!({ "effort": "high" })), default]
        );
        // Each call names its conversation, so OpenRouter keeps it where it is cached.
        assert!(
            seen.iter()
                .all(|seen| seen.body["session_id"] == format!("director-session-{SESSION}"))
        );
    }

    #[tokio::test]
    async fn the_reply_limit_goes_with_each_call_and_a_change_applies_to_the_next() {
        let h = harness(vec![text_reply("a"), text_reply("b"), text_reply("c")]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let patch = |body: Value| {
            let app = app.clone();
            let uri = uri.clone();
            async move { call(&app, Method::PATCH, &uri, Some(body)).await }
        };
        let reserve = || {
            let app = app.clone();
            let uri = format!("{uri}/context");
            async move { call(&app, Method::GET, &uri, None).await.1["output_reserve_tokens"].clone() }
        };

        h.say("at the default").await;
        assert_eq!(reserve().await, 8_192);
        let (status, session) = patch(json!({ "max_output_tokens": 32_768 })).await;
        assert_eq!(
            (status, &session["max_output_tokens"]),
            (StatusCode::OK, &json!(32_768))
        );
        assert_eq!(reserve().await, 32_768);
        h.say("at 32k").await;
        // Zero is refused and changes nothing.
        let (status, body) = patch(json!({ "max_output_tokens": 0 })).await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("max_output_tokens must be at least 1")
            )
        );
        let (_, session) = patch(json!({ "max_output_tokens": null })).await;
        assert_eq!(session["max_output_tokens"], Value::Null);
        h.say("at the default again").await;

        let seen = h.fake.seen();
        let sent: Vec<&Value> = (0..3)
            .map(|n| &seen[n].body["max_completion_tokens"])
            .collect();
        assert_eq!(sent, [&json!(8_192), &json!(32_768), &json!(8_192)]);
    }

    #[tokio::test]
    async fn a_new_session_can_start_with_a_reply_limit_but_not_zero() {
        let h = priced_harness(vendor_model_prices(), vec![text_reply("a")]).await;
        let app = app(&h);
        let new = |max_output_tokens: u32| {
            json!({
                "text": "hi", "model": null, "max_output_tokens": max_output_tokens,
            })
        };
        let (status, body) = call(&app, Method::POST, "/sessions", Some(new(0))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, reply) = call(&app, Method::POST, "/sessions", Some(new(16_384))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["max_output_tokens"], 16_384);
        h.chat.wait_idle().await;
        assert_eq!(h.fake.seen().len(), 2, "the price list and the call");
        assert_eq!(h.fake.seen()[1].body["max_completion_tokens"], 16_384);
    }

    #[tokio::test]
    async fn a_new_session_can_start_at_a_thinking_level() {
        let h = priced_harness(vendor_model_prices(), vec![text_reply("a")]).await;
        let app = app(&h);
        let (status, reply) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({
                "text": "hi", "model": null, "effort": "low",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["effort"], "low");
        h.chat.wait_idle().await;
        assert_eq!(
            h.fake.seen()[1].body["reasoning"],
            json!({ "effort": "low" })
        );
    }

    #[tokio::test]
    async fn a_new_session_takes_a_provider_and_its_calls_carry_no_routing() {
        let h = priced_harness(vendor_model_prices(), vec![text_reply("a")]).await;
        let app = app(&h);

        let (_, defaults) = call(&app, Method::GET, "/sessions/defaults", None).await;
        assert_eq!(defaults["provider"], "openrouter");

        let (status, reply) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({
                "text": "hi",
                "provider": "openrouter",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["provider"], "openrouter");
        assert!(reply["session"].get("route").is_none());
        h.chat.wait_idle().await;
        // OpenRouter picks the upstream itself: no `provider` preferences object.
        assert!(h.fake.seen()[1].body.get("provider").is_none());
    }

    #[tokio::test]
    async fn a_bad_provider_or_a_route_is_refused_on_create_and_patch_and_changes_nothing() {
        let h = harness(vec![]).await;
        let app = app(&h);
        for (fields, expected) in [
            (json!({ "provider": "nope" }), StatusCode::BAD_REQUEST),
            // Routes are gone: the field is unknown.
            (
                json!({ "route": { "kind": "sort", "by": "price" } }),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let mut body = json!({ "text": "hi" });
            body.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let (status, _) = call(&app, Method::POST, "/sessions", Some(body)).await;
            assert_eq!(status, expected, "{fields}");

            let (status, _) = call(
                &app,
                Method::PATCH,
                &format!("/sessions/{SESSION}"),
                Some(fields.clone()),
            )
            .await;
            assert_eq!(status, expected, "{fields}");
        }
        let (status, _) = call(
            &app,
            Method::PATCH,
            "/sessions/99",
            Some(json!({ "provider": "openrouter" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["session"]["provider"], "openrouter");
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(
            listed.as_array().unwrap().len(),
            1,
            "no session was created"
        );
    }

    #[tokio::test]
    async fn provider_and_model_are_checked_together_on_create_and_patch() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let create = |fields: Value| {
            let mut body = json!({ "text": "hi" });
            body.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            call(&app, Method::POST, "/sessions", Some(body))
        };
        // `DIRECTOR_MODEL` is an OpenRouter id, so another provider's session must name one.
        let (status, body) = create(json!({ "provider": "anthropic" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "a session on Anthropic needs a model");
        let (status, _) = create(json!({ "provider": "anthropic", "model": "has space" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = create(json!({ "model": "claude-haiku-5-5" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "not an OpenRouter id");

        let uri = format!("/sessions/{SESSION}");
        let patch = |fields: Value| call(&app, Method::PATCH, &uri, Some(fields));
        let (status, _) = patch(json!({ "model": "claude-haiku-5-5" })).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "checked against OpenRouter"
        );
        let (status, session) =
            patch(json!({ "provider": "anthropic", "model": "claude-haiku-5-5" })).await;
        assert_eq!(status, StatusCode::OK, "{session}");
        // Moving back to OpenRouter while keeping an Anthropic model id is refused...
        let (status, _) = patch(json!({ "provider": "openrouter" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // ...and a model alone is checked against the session's provider.
        let (status, _) = patch(json!({ "model": "claude-sonnet-5-5" })).await;
        assert_eq!(status, StatusCode::OK);

        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(
            (&state["session"]["provider"], &state["session"]["model"]),
            (&json!("anthropic"), &json!("claude-sonnet-5-5"))
        );
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(
            listed.as_array().unwrap().len(),
            1,
            "no session was created"
        );
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_missing_key_is_the_sessions_providers_own() {
        // The harness has OpenRouter's and Anthropic's keys, not OpenAI's.
        let h = harness(vec![]).await;
        let app = app(&h);
        let (status, _) = call(
            &app,
            Method::PATCH,
            &format!("/sessions/{SESSION}"),
            Some(json!({ "provider": "openai", "model": "gpt-x" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["error"],
            "No OpenAI API key: add one in Settings → Providers."
        );
        let (status, _) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({ "text": "hi", "provider": "openai", "model": "gpt-x" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(h.transcript().await.is_empty());
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_conversation_moves_between_providers_and_each_call_records_its_own() {
        let claude = Reply::json(
            200,
            json!({
                "type": "message",
                "model": "claude-haiku-5-5-20261007",
                "content": [
                    { "type": "thinking", "thinking": "", "signature": "sig" },
                    { "type": "text", "text": "two" },
                ],
                "stop_reason": "end_turn",
                "usage": { "input_tokens": 30, "output_tokens": 5 },
            }),
        );
        // Anthropic's model list, which the Claude call reads for whether to ask for thinking.
        let models = Reply::json(
            200,
            json!({ "data": [{ "id": "claude-haiku-5-5", "capabilities": { "thinking": {
                "types": { "adaptive": { "supported": true } },
            } } }], "has_more": false }),
        );
        let h = harness(vec![text_reply("one"), models, claude, text_reply("three")]).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");
        let switch = |provider: &str, model: &str| {
            let fields = json!({ "provider": provider, "model": model });
            call(&app, Method::PATCH, &uri, Some(fields))
        };

        h.say("first").await;
        assert_eq!(
            switch("anthropic", "claude-haiku-5-5").await.0,
            StatusCode::OK
        );
        h.say("second").await;
        assert_eq!(switch("openrouter", "vendor/model").await.0, StatusCode::OK);
        h.say("third").await;

        {
            let seen = h.fake.seen();
            let paths: Vec<&str> = seen.iter().map(|seen| seen.path.as_str()).collect();
            assert_eq!(
                paths,
                [
                    "/chat/completions",
                    "/models?limit=1000",
                    "/messages",
                    "/chat/completions"
                ]
            );
            // Claude gets OpenRouter's reply as plain text, in its own format.
            assert_eq!(
                seen[2].body["messages"],
                json!([
                    { "role": "user", "content": [{ "type": "text", "text": "first" }] },
                    { "role": "assistant", "content": [{ "type": "text", "text": "one" }] },
                    { "role": "user", "content": [{ "type": "text", "text": "second" }] },
                ])
            );
            // The system prompt goes in its parts, each but the last cached at its end.
            let system = seen[2].body["system"].as_array().unwrap();
            assert!(system.len() >= 2, "{system:?}");
            assert!(
                system[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("works for the user")
            );
            let cached: Vec<bool> = system
                .iter()
                .map(|block| block.get("cache_control").is_some())
                .collect();
            assert!(
                cached.last() == Some(&false) && cached[..cached.len() - 1].iter().all(|on| *on)
            );
            // Back on OpenRouter, Claude's reply is text again, without its thinking.
            let messages = seen[3].body["messages"].as_array().unwrap();
            assert_eq!(
                messages[4],
                json!({ "role": "assistant", "content": "two" })
            );
        }

        let (_, context) = call(
            &app,
            Method::GET,
            &format!("/sessions/{SESSION}/context"),
            None,
        )
        .await;
        let calls: Vec<(&str, &Value)> = context["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| (call["provider"].as_str().unwrap(), &call["cost"]))
            .collect();
        // Newest first. The prices Claude's call needs couldn't be read: unpriced, not free.
        assert_eq!(
            calls,
            [
                ("openrouter", &json!(12_500)),
                ("anthropic", &Value::Null),
                ("openrouter", &json!(12_500)),
            ]
        );
    }

    #[tokio::test]
    async fn a_session_whose_provider_left_the_registry_says_so_and_sends_nothing() {
        let h = harness(vec![text_reply("never sent")]).await;
        h.db.call(|conn| conn.execute("UPDATE chat_sessions SET provider = 'gone'", []))
            .await
            .unwrap();
        let entries = h.say("hello").await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        let ChatEntry::Notice { text, .. } = &entries[1] else {
            panic!("expected a notice");
        };
        assert!(
            text.contains("gone") && text.contains("no longer available"),
            "{text}"
        );
        assert!(h.fake.seen().is_empty());
    }

    /// A turn whose call meets a locked machine records that call and the reply's later ones as
    /// not run, and stops with a notice. The next message is refused up front (423) until an
    /// unlock, after which the turn runs.
    #[tokio::test]
    async fn a_locked_machine_ends_the_turn_and_the_next_waits_for_an_unlock() {
        use director_machine::lock::Lock;
        use director_machine::lock::soft::SoftPasskey;

        let h = harness(vec![
            calls_reply(&[
                ("w1", "files_write", r#"{"path":"a.txt","content":"x"}"#),
                ("w2", "files_write", r#"{"path":"b.txt","content":"x"}"#),
            ]),
            calls_reply(&[("w3", "files_write", r#"{"path":"c.txt","content":"x"}"#)]),
            text_reply("done"),
        ])
        .await;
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
        // The laptop's lock, opened by one passkey.
        let server = "http://localhost:7777";
        let (mut soft, passkey) = SoftPasskey::enroll(server);
        let limits = director_machine::protocol::Limits {
            shell: true,
            lock: Some(Arc::new(Lock::new(server, vec![passkey], 12, 0).unwrap())),
        };
        let shared = director_machine::protocol::Shared::with_limits(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
            limits,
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
        let ws = dunce::canonicalize(remote.join("ws")).unwrap();
        let ws = ws.to_str().unwrap().to_owned();
        let uri = format!("/sessions/{SESSION}");
        let fields = json!({ "machine_id": laptop, "folders": [ws] });
        let (status, body) = call(&app(&h), Method::PATCH, &uri, Some(fields)).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Locked: neither write runs, and the turn stops saying so.
        let entries = h.say("write two files").await;
        let got = results(&entries);
        assert_eq!(got.len(), 2, "{got:?}");
        for (_, output, is_error) in &got {
            assert!(
                *is_error && output.as_str() == machines::NOT_RUN_LOCKED,
                "{got:?}"
            );
        }
        assert!(
            entries.iter().any(|entry| matches!(
                entry,
                ChatEntry::Notice { text, .. } if text.starts_with("Stopped: Laptop is locked")
            )),
            "{entries:?}"
        );
        assert!(!remote.join("ws/a.txt").exists() && !remote.join("ws/b.txt").exists());

        // The next message is refused before a turn starts.
        let messages = format!("/sessions/{SESSION}/messages");
        let (status, body) = call(
            &app(&h),
            Method::POST,
            &messages,
            Some(json!({ "text": "again" })),
        )
        .await;
        assert_eq!(status, StatusCode::LOCKED, "{body}");

        // Unlocked with the passkey, the turn runs.
        let Ok(Answer::Challenge(Ok(challenge))) = machines
            .ask(Some(laptop), Op::UnlockStart, machines::FOLDER_TIMEOUT)
            .await
        else {
            panic!("a challenge");
        };
        let signed = soft.sign(&serde_json::to_value(&challenge.options).unwrap());
        let finish = Op::UnlockFinish {
            challenge: challenge.id,
            credential: Box::new(serde_json::from_value(signed).unwrap()),
        };
        let answer = machines
            .ask(Some(laptop), finish, machines::FOLDER_TIMEOUT)
            .await;
        assert!(
            matches!(
                answer,
                Ok(Answer::Lock(
                    director_machine::lock::LockState::Unlocked { .. }
                ))
            ),
            "{answer:?}"
        );
        let got = results(&h.say("now write one").await);
        assert!(
            got.iter().any(|(id, _, is_error)| id == "w3" && !is_error),
            "{got:?}"
        );
        assert!(remote.join("ws/c.txt").exists());

        // Locked again, a new chat on it is refused too.
        let locked = machines
            .ask(Some(laptop), Op::Lock, machines::FOLDER_TIMEOUT)
            .await;
        assert!(matches!(
            locked,
            Ok(Answer::Lock(director_machine::lock::LockState::Locked))
        ));
        let new_chat = json!({
            "text": "hi", "model": null,
            "provider": null, "machine_id": laptop,
        });
        let (status, body) = call(&app(&h), Method::POST, "/sessions", Some(new_chat)).await;
        assert_eq!(status, StatusCode::LOCKED, "{body}");
        serving.abort();
    }

    #[tokio::test]
    async fn a_chat_on_a_machine_works_in_its_folders_there_and_says_when_it_is_offline() {
        let h = harness(vec![
            calls_reply(&[
                ("w", "files_write", r#"{"path":"a.txt","content":"hi\n"}"#),
                ("r", "files_read", r#"{"path":"a.txt"}"#),
            ]),
            text_reply("done"),
            calls_reply(&[("x", "files_write", r#"{"path":"b.txt","content":"x"}"#)]),
            text_reply("it's offline"),
        ])
        .await;
        // The laptop is served in process from `remote/`; the desk never links; the third
        // machine is someone else's.
        let remote = h.files.path().join("remote");
        for dir in ["ws", "data"] {
            std::fs::create_dir_all(remote.join(dir)).unwrap();
        }
        let user = h.user;
        let (laptop, desk, theirs) =
            h.db.call(move |conn| {
                let other = insert_user(conn, "bo@example.com");
                let add = |owner: UserId, name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![owner.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((
                    add(user, "Laptop")?,
                    add(user, "Desk")?,
                    add(other, "Theirs")?,
                ))
            })
            .await
            .unwrap();
        let machines = Arc::clone(&h.chat.env.machines);
        // It shares `remote/` only.
        let shared = director_machine::protocol::Shared::new(
            dunce::canonicalize(remote.join("data")).unwrap(),
            director_machine::folders::Roots::Under(vec![dunce::canonicalize(&remote).unwrap()]),
        )
        .scratch_in(remote.join(director_machine::scratch::ROOT));
        let laptop_task = tokio::spawn({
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
        let ws = dunce::canonicalize(remote.join("ws")).unwrap();
        let ws = ws.to_str().unwrap();
        let uri = format!("/sessions/{SESSION}");
        let patch = |fields: Value| {
            let (app, uri) = (app(&h), uri.clone());
            async move { call(&app, Method::PATCH, &uri, Some(fields)).await }
        };

        // Folders on a machine are checked there, and stored with it.
        let (status, body) = patch(json!({ "machine_id": laptop, "folders": [ws] })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["machine_id"], &body["folders"]),
            (&json!(laptop), &json!([ws]))
        );
        let missing = format!("{ws}/nope");
        let (status, body) = patch(json!({ "folders": [missing] })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("does not exist"),
            "{body}"
        );
        // So does one it doesn't share, though it exists there.
        let unshared = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let (status, body) = patch(json!({ "folders": [unshared] })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("isn't shared on this machine"),
            "{body}"
        );
        // Someone else's machine is refused before it is asked anything.
        let (status, body) = patch(json!({ "machine_id": theirs, "folders": [ws] })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("no machine"),
            "{body}"
        );

        // The model's file tools run on the laptop, in its folder.
        let got = results(&h.say("write and read").await);
        assert!(got[0].1.starts_with("created ") && !got[0].2, "{got:?}");
        assert_eq!(got[1], ("r".to_owned(), "     1\thi\n".to_owned(), false));
        assert_eq!(
            std::fs::read_to_string(remote.join("ws/a.txt")).unwrap(),
            "hi\n"
        );

        // The desk never linked: folders can't be checked there, and moving to it without
        // folders leaves the chat none.
        let (status, body) = patch(json!({ "machine_id": desk, "folders": [ws] })).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["error"].as_str().unwrap().contains("Desk is offline"),
            "{body}"
        );
        let (status, body) = patch(json!({ "machine_id": desk })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["machine_id"], &body["folders"]),
            (&json!(desk), &json!([]))
        );
        // Back on this computer, with a folder here, it names no machine.
        let here = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        let here = here.to_str().unwrap();
        let (status, body) = patch(json!({ "machine_id": null, "folders": [here] })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["machine_id"], &body["folders"]),
            (&json!(null), &json!([here]))
        );
        let (status, body) = patch(json!({ "machine_id": desk })).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // A chat whose machine is offline gets that as the call's result, and nothing ran.
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("again").await);
        assert!(
            got[2].2 && got[2].1.starts_with("not run: Desk is offline"),
            "{:?}",
            got[2]
        );
        assert!(!remote.join("ws/b.txt").exists());
        assert_eq!(running(&h).await, None);
        laptop_task.abort();
    }

    /// A chat whose model runs on one of its account's machines: chosen with the machine, which
    /// must be the account's own; its turn streams through the machine's link at no cost, within
    /// the window the machine stated; Stop ends the call on the machine. Offline, the call is
    /// tried again and then fails saying so; removed, the chat asks for another model.
    #[tokio::test]
    async fn a_chat_on_a_machines_model_runs_there_free_and_says_when_it_cant() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{Part, sse_bytes};

        let h = harness(vec![]).await;
        let rest = Arc::new(Notify::new());
        let finish = json!({ "model": "qwen3:8b",
                             "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] });
        let usage = json!({ "model": "qwen3:8b", "choices": [],
                            "usage": { "prompt_tokens": 12, "completion_tokens": 2 } });
        let model = FakeEndpoint::start(vec![
            Reply::stream(vec![
                Part::Bytes(sse_bytes(&[delta(json!({ "content": "Hel" }))])),
                Part::Wait(Arc::clone(&rest)),
                Part::Bytes(sse_bytes(&[
                    delta(json!({ "content": "lo" })),
                    finish,
                    usage,
                    json!("[DONE]"),
                ])),
            ]),
            streams_then_holds(&[delta(json!({ "content": "Wai" }))]),
        ])
        .await;
        let user = h.user;
        let (gufo, theirs) =
            h.db.call(move |conn| {
                let other = insert_user(conn, "bo@example.com");
                let add = |owner: UserId, name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![owner.0, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add(user, "gufo")?, add(other, "Theirs")?))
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
        let uri = format!("/sessions/{SESSION}");
        let patch = |fields: Value| {
            let (app, uri) = (app(&h), uri.clone());
            async move { call(&app, Method::PATCH, &uri, Some(fields)).await }
        };

        // Someone else's machine, no machine, and a machine beside another provider are refused.
        for fields in [
            json!({ "provider": "machine", "model": "qwen3:8b", "model_machine_id": theirs }),
            json!({ "provider": "machine", "model": "qwen3:8b" }),
            json!({ "provider": "anthropic", "model": "claude-haiku-5-5",
                    "model_machine_id": gufo }),
        ] {
            let (status, body) = patch(fields.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{fields}: {body}");
        }
        let theirs_new = json!({ "text": "hi", "provider": "machine", "model": "qwen3:8b",
                                 "model_machine_id": theirs });
        let (status, body) = call(&app(&h), Method::POST, "/sessions", Some(theirs_new)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let (status, body) =
            patch(json!({ "provider": "machine", "model": "qwen3:8b", "model_machine_id": gufo }))
                .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (&body["provider"], &body["model_machine_id"]),
            (&json!("machine"), &json!(gufo))
        );

        // A turn streams its reply through gufo, and it costs nothing.
        h.chat
            .send(h.user, SESSION, "hi".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Hel").await;
        rest.notify_one();
        h.ended(SESSION).await;
        let entries = h.transcript().await;
        let Some(ChatEntry::Assistant { text, cost, .. }) = entries.last() else {
            panic!("{:?}", kinds(&entries));
        };
        assert_eq!(
            (text.as_deref(), cost.map(UsdNanos::nanos)),
            (Some("Hello"), Some(0))
        );
        let served_by = |db: &Db| {
            db.call_now(|conn| {
                conn.query_row(
                    "SELECT model_machine_id FROM chat_entries WHERE kind = 'assistant'
                     ORDER BY id LIMIT 1",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
            })
            .unwrap()
        };
        assert_eq!(served_by(&h.db), Some(gufo));
        {
            let seen = model.seen();
            assert_eq!(seen[0].path, "/chat/completions");
            assert_eq!(seen[0].body["model"], "qwen3:8b");
            assert!(seen[0].body["max_tokens"].is_u64(), "{}", seen[0].body);
        }
        let context = h.chat.context(h.mine(SESSION).await).await.unwrap();
        assert_eq!(
            (context.window_tokens, context.window_known),
            (32_768, true)
        );
        // Moved to another provider, the chat leaves its machine; back on gufo, it names it again.
        let (status, body) =
            patch(json!({ "provider": "openrouter", "model": "vendor/model" })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["model_machine_id"], Value::Null);
        let (status, body) =
            patch(json!({ "provider": "machine", "model": "qwen3:8b", "model_machine_id": gufo }))
                .await;
        assert_eq!(
            (status, &body["model_machine_id"]),
            (StatusCode::OK, &json!(gufo))
        );

        // Stop ends the call on gufo, which closes its connection to the model server.
        h.chat
            .send(h.user, SESSION, "again".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Wai").await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while model.abandoned() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the model server sees its connection closed");

        // Offline, the call is tried again, then fails saying why.
        serving.abort();
        tokio::time::timeout(Duration::from_secs(10), async {
            while machines.is_online(gufo) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("gufo goes offline");
        let entries = h.say("once more").await;
        let notices: Vec<&str> = entries
            .iter()
            .filter(|entry| matches!(entry, ChatEntry::Notice { .. }))
            .map(notice_text)
            .collect();
        let tail = &notices[notices.len() - MODEL_ATTEMPTS as usize..];
        assert!(
            tail[..3]
                .iter()
                .all(|notice| notice.starts_with("Trying the model call again")),
            "{tail:?}"
        );
        assert_eq!(
            tail[3],
            "The model call failed: the model is unavailable: gufo is offline; start \
             director-machine there, or pick another machine"
        );

        // Removed, the chat keeps its provider but needs another model.
        let app_machines = crate::machines::routes()
            .layer(axum::Extension(user))
            .with_state(Arc::clone(&machines));
        let removed = app_machines
            .oneshot(
                Request::delete(format!("/machines/{gufo}"))
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::NO_CONTENT);
        // Its replies stay, naming no machine.
        assert_eq!(served_by(&h.db), None);
        let (status, body) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            (
                &body["session"]["provider"],
                &body["session"]["model_machine_id"]
            ),
            (&json!("machine"), &Value::Null)
        );
        match h.chat.send(h.user, SESSION, "and now?".into(), None).await {
            Err(SessionError::NotConfigured(NotReady::NoMachine)) => {}
            other => panic!("{other:?}"),
        }
    }

    /// A teammate's chat on a machine whose owner shares its models with their team: it runs
    /// there free while shared. Unshared, it makes no call and keeps the machine, and goes on
    /// once shared again. It can't move to a team the machine isn't shared with; deleting the
    /// team sends it home, where it isn't shared either; removing the machine clears it.
    #[tokio::test]
    async fn a_teammates_chat_runs_on_a_machine_while_its_owner_shares_it_with_their_team() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{Part, sse_bytes};

        let h = harness(vec![]).await;
        let reply = |text: &str| {
            let finish = json!({ "model": "qwen3:8b",
                                 "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] });
            Reply::stream(vec![Part::Bytes(sse_bytes(&[
                delta(json!({ "content": text })),
                finish,
                json!("[DONE]"),
            ]))])
        };
        let model = FakeEndpoint::start(vec![reply("Hello"), reply("Again")]).await;
        let ann = h.user;
        let (bob, engineering, gufo) =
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
                let gufo: i64 = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'gufo', 'linux', 'gufo') RETURNING id",
                    [ann.0],
                    |r| r.get(0),
                )?;
                Ok((bob, engineering, gufo))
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
        // Ann's machine routes.
        let as_ann = |method: Method, uri: String| {
            let app = crate::machines::routes()
                .layer(axum::Extension(ann))
                .with_state(Arc::clone(&machines));
            async move {
                let request = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap();
                app.oneshot(request).await.unwrap().status()
            }
        };
        let sharing = format!("/machines/{gufo}/model-teams/{engineering}");
        let refused = |sent: Result<SendReply, SessionError>| match sent {
            Err(SessionError::NotConfigured(why)) => why,
            other => panic!("{other:?}"),
        };
        let replied = |entries: &[ChatEntry]| match entries.last() {
            Some(ChatEntry::Assistant { text, cost, .. }) => {
                (text.clone(), cost.map(UsdNanos::nanos))
            }
            _ => panic!("{:?}", kinds(entries)),
        };
        let new_chat = json!({ "text": "hi", "provider": "machine", "model": "qwen3:8b",
                               "model_machine_id": gufo, "team_id": engineering });

        // Not shared yet: Bob's chat can't name it.
        let (status, body) = call(
            &app_as(&h, bob),
            Method::POST,
            "/sessions",
            Some(new_chat.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // Shared with Engineering, Bob's chat there runs on gufo, free.
        assert_eq!(
            as_ann(Method::PUT, sharing.clone()).await,
            StatusCode::NO_CONTENT
        );
        let (status, body) =
            call(&app_as(&h, bob), Method::POST, "/sessions", Some(new_chat)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let bobs = body["session"]["id"].as_i64().unwrap();
        h.ended(bobs).await;
        assert_eq!(
            replied(&h.transcript_of(bobs).await),
            (Some("Hello".to_owned()), Some(0))
        );
        let served_by: Option<i64> =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT model_machine_id FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'assistant'",
                    [bobs],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        assert_eq!(served_by, Some(gufo));

        // Unshared, it makes no call and keeps gufo; shared again, it goes on.
        assert_eq!(
            as_ann(Method::DELETE, sharing.clone()).await,
            StatusCode::NO_CONTENT
        );
        let sent = h.chat.send(bob, bobs, "more".into(), None).await;
        assert_eq!(refused(sent), NotReady::NotShared);
        let uri = format!("/sessions/{bobs}");
        let (_, body) = call(&app_as(&h, bob), Method::GET, &uri, None).await;
        assert_eq!(body["session"]["model_machine_id"], json!(gufo));
        assert_eq!(
            as_ann(Method::PUT, sharing.clone()).await,
            StatusCode::NO_CONTENT
        );
        h.chat
            .send(bob, bobs, "more".into(), None)
            .await
            .expect("the turn starts");
        h.ended(bobs).await;
        assert_eq!(
            replied(&h.transcript_of(bobs).await),
            (Some("Again".to_owned()), Some(0))
        );

        // It can't move to Bob's personal team, which gufo isn't shared with.
        let home = team_of(&h.db, bob).id;
        let (status, body) = call(
            &app_as(&h, bob),
            Method::PATCH,
            &uri,
            Some(json!({ "team_id": home })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            body["error"],
            "gufo's models aren't shared with that team; pick another model first"
        );

        // Engineering deleted, the chat is at home, where gufo isn't shared.
        h.db.call(move |conn| {
            teams::move_chats_home(conn, engineering)?;
            conn.execute("DELETE FROM teams WHERE id = ?1", [engineering])
        })
        .await
        .unwrap();
        let sent = h.chat.send(bob, bobs, "still?".into(), None).await;
        assert_eq!(refused(sent), NotReady::NotShared);

        // Removed, gufo leaves Bob's chat too: it needs another model.
        assert_eq!(
            as_ann(Method::DELETE, format!("/machines/{gufo}")).await,
            StatusCode::NO_CONTENT
        );
        let sent = h.chat.send(bob, bobs, "and now?".into(), None).await;
        assert_eq!(refused(sent), NotReady::NoMachine);
        serving.abort();
    }

    #[tokio::test]
    async fn moving_a_foreman_moves_its_tree_and_a_hired_agent_cant_move_alone() {
        let h = harness(vec![]).await;
        make_foreman(&h, SESSION, 10_000_000).await;
        let manager = hire(&h, SESSION, "manager", 5_000_000).await;
        let worker = hire(&h, manager, "worker", 1_000_000).await;
        let plain = h.new_session("vendor/model").await;
        let team = second_team(&h).await;
        let app = app(&h);
        let to_team = Some(json!({ "team_id": team }));

        let uri = format!("/sessions/{worker}");
        let (status, body) = call(&app, Method::PATCH, &uri, to_team.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            body["error"],
            "a hired agent runs in its Director's team: move the Director, and its agents move \
             with it"
        );
        let uri = format!("/sessions/{SESSION}");
        let (status, _) = call(&app, Method::PATCH, &uri, to_team).await;
        assert_eq!(status, StatusCode::OK);

        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        let mut teams: Vec<(i64, Option<i64>, i64)> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["id"].as_i64().unwrap(),
                    s["parent_id"].as_i64(),
                    s["team_id"].as_i64().unwrap(),
                )
            })
            .collect();
        teams.sort_unstable();
        let personal = teams.iter().find(|(id, ..)| *id == plain).unwrap().2;
        assert_eq!(
            teams,
            [
                (SESSION, None, team),
                (manager, Some(SESSION), team),
                (worker, Some(manager), team),
                (plain, None, personal),
            ]
        );
    }

    #[tokio::test]
    async fn every_chat_you_start_is_a_chat_with_your_director_with_your_allowance() {
        // Its first turn stops before any call: the harness's prices can't be read.
        let h = harness(vec![]).await;
        let app = app(&h);
        let new = |fields: Value| {
            let mut body = json!({ "text": "hi" });
            body.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            Some(body)
        };
        // Neither is the client's to say any more.
        for fields in [json!({ "role": "foreman" }), json!({ "budget": 1 })] {
            let (status, _) = call(&app, Method::POST, "/sessions", new(fields.clone())).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{fields}");
        }

        // The first with the default allowance, the second with the one the account set since.
        let mut chats = Vec::new();
        for allowance in [crate::director::DEFAULT_ALLOWANCE_NANOS, 2_000_000_000] {
            let user = h.user;
            h.db.call(move |conn| {
                conn.execute(
                    "INSERT INTO director_settings (user_id, allowance_nanos) VALUES (?1, ?2)
                     ON CONFLICT (user_id) DO UPDATE SET allowance_nanos = excluded.allowance_nanos",
                    rusqlite::params![user.0, allowance],
                )
            })
            .await
            .unwrap();
            let (status, body) = call(&app, Method::POST, "/sessions", new(json!({}))).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            assert_eq!(
                (&body["session"]["role"], &body["session"]["budget"]),
                (&json!("foreman"), &json!(allowance)),
            );
            chats.push(body["session"]["id"].as_i64().unwrap());
        }
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 3);
        // Each is told it's the Director, and offered its agents.
        for &chat in &chats {
            h.chat.wait_for_turn(chat).await;
            let frozen =
                h.db.call(move |conn| chat_store::frozen(conn, chat))
                    .await
                    .unwrap()
                    .unwrap();
            // Then where to file papercuts, then its notes, empty so far, and how to keep them,
            // then its memory pages, none yet.
            assert!(
                frozen.system.starts_with(&format!(
                    "{}\n\n{}\n\n{}\n\nYour notes, which every chat with you is told at its start.",
                    context::BASE_PROMPT,
                    context::FOREMAN_PROMPT,
                    context::PAPERCUTS_PROMPT
                )),
                "{}",
                frozen.system
            );
            assert!(
                frozen
                    .system
                    .contains("They're empty so far.\n\nMemory pages, kept for you"),
                "{}",
                frozen.system
            );
            assert!(
                frozen.system.contains("There are none yet.\n\nThis chat:"),
                "{}",
                frozen.system
            );
            let names: Vec<&str> = frozen.tools.iter().map(|tool| tool.name.as_str()).collect();
            assert!(
                names.ends_with(&[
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
                ]) && names.contains(&"notes_edit"),
                "{names:?}"
            );
        }
        let id = chats[0];

        // One chat's allowance changes in its Config.
        let patch = |session: i64, fields: Value| {
            let app = app.clone();
            async move {
                call(
                    &app,
                    Method::PATCH,
                    &format!("/sessions/{session}"),
                    Some(fields),
                )
                .await
            }
        };
        let (status, body) = patch(id, json!({ "budget": 3_000_000_000_i64 })).await;
        assert_eq!(
            (status, &body["budget"]),
            (StatusCode::OK, &json!(3_000_000_000_i64))
        );
        let (status, _) = patch(id, json!({ "budget": 0 })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, context) = call(&app, Method::GET, &format!("/sessions/{id}/context"), None).await;
        assert_eq!(
            context["agent"],
            json!({ "budget": 3_000_000_000_i64, "spent": 0, "reserved": 0,
                    "left": 3_000_000_000_i64, "capped_by": null })
        );
    }

    /// The Director's tool settings are every chat's with it, set through `/api/director`: a No
    /// memory chat hides its memory on top, a hire keeps its own copy, and a chat's own are
    /// refused.
    #[tokio::test]
    async fn the_directors_tool_settings_are_every_chats_and_a_hire_keeps_its_own() {
        let h = priced_harness(
            vendor_model_prices(),
            vec![text_reply("With memory."), text_reply("Without.")],
        )
        .await;
        let app = app(&h);
        let director = crate::director::routes()
            .layer(Extension(h.user))
            .with_state(h.db.clone());
        let mut chats = Vec::new();
        for memory in [true, false] {
            let body = json!({ "text": "hi", "memory": memory });
            let (status, reply) = call(&app, Method::POST, "/sessions", Some(body)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
            assert_eq!(reply["session"]["memory"], memory);
            let id = reply["session"]["id"].as_i64().unwrap();
            h.chat.wait_for_turn(id).await;
            chats.push(id);
        }
        let [with, without] = chats[..] else {
            unreachable!()
        };
        // The No memory chat's first call was offered neither past chats nor the wiki.
        assert_eq!(
            h.request_tools(2).unwrap(),
            [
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
        );

        let change =
            json!({ "hidden_toolsets": ["wake"], "tool_policies": { "shell_run": "ask" } });
        let (status, _) = call(&director, Method::PATCH, "/director", Some(change)).await;
        assert_eq!(status, StatusCode::OK);
        let hired = hire(&h, with, "worker", 1_000_000).await;
        h.db.call(move |conn| {
            conn.execute(
                r#"UPDATE chat_sessions SET hidden_toolsets = '["files"]' WHERE id = ?1"#,
                [hired],
            )
        })
        .await
        .unwrap();
        let tools_of = |session: i64| {
            h.db.call(move |conn| sessions::settings(conn, session).map(|s| s.tools))
        };
        let (with, without, worker) = (
            tools_of(with).await.unwrap(),
            tools_of(without).await.unwrap(),
            tools_of(hired).await.unwrap(),
        );
        assert_eq!(with.hidden_toolsets, ["wake"]);
        assert_eq!(
            without.hidden_toolsets,
            ["history", "notes", "wake", "wiki"]
        );
        assert_eq!(
            [with.policy("shell_run"), without.policy("shell_run")],
            [Policy::Ask, Policy::Ask]
        );
        assert_eq!(
            (worker.policy("shell_run"), worker.hidden_toolsets),
            (Policy::Allow, vec!["files".to_owned()])
        );

        let patch = |session: i64, fields: Value| {
            let app = app.clone();
            async move {
                let uri = format!("/sessions/{session}");
                call(&app, Method::PATCH, &uri, Some(fields)).await
            }
        };
        for fields in [
            json!({ "tool_policies": { "shell_run": "deny" } }),
            json!({ "hidden_toolsets": [] }),
        ] {
            let (status, body) = patch(chats[0], fields.clone()).await;
            assert_eq!(
                (status, body["error"].as_str()),
                (
                    StatusCode::BAD_REQUEST,
                    Some("these tool settings are the Director's: change them in its settings")
                ),
                "{fields}"
            );
        }
        let (status, _) = patch(hired, json!({ "hidden_toolsets": [] })).await;
        assert_eq!(status, StatusCode::OK, "a hire's own");
    }

    /// Starring lists a chat first and archiving last, neither moving it in time; a hire goes
    /// with the chat that hired it.
    #[tokio::test]
    async fn starring_and_archiving_order_the_list_and_a_hire_goes_with_its_chat() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let (older, newest) = (
            h.new_session("vendor/model").await,
            h.new_session("vendor/model").await,
        );
        make_foreman(&h, SESSION, 1).await;
        let worker = hire(&h, SESSION, "worker", 1).await;
        // Day `id` of January: the newest is the hire, then `newest`.
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET updated_at = printf('2026-01-%02dT00:00:00.000Z', id)",
                [],
            )
        })
        .await
        .unwrap();
        let listed = || async {
            let (_, list) = call(&app, Method::GET, "/sessions", None).await;
            list.as_array()
                .unwrap()
                .iter()
                .map(|s| {
                    let id = s["id"].as_i64().unwrap();
                    (id, s["starred"] == true, s["archived"] == true)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed().await,
            [
                (worker, false, false),
                (newest, false, false),
                (older, false, false),
                (SESSION, false, false)
            ]
        );

        let patch = |id: i64, fields: Value| {
            let app = app.clone();
            async move {
                call(
                    &app,
                    Method::PATCH,
                    &format!("/sessions/{id}"),
                    Some(fields),
                )
                .await
            }
        };
        let (status, body) = patch(SESSION, json!({ "starred": true })).await;
        assert_eq!(
            (status, &body["starred"], &body["updated_at"]),
            (
                StatusCode::OK,
                &json!(true),
                &json!("2026-01-01T00:00:00.000Z")
            )
        );
        let (status, body) = patch(newest, json!({ "archived": true })).await;
        assert_eq!((status, &body["archived"]), (StatusCode::OK, &json!(true)));
        assert_eq!(
            listed().await,
            [
                (SESSION, true, false),
                (worker, false, false),
                (older, false, false),
                (newest, false, true)
            ]
        );
        // A hire can't be starred (it can be archived: `archiving_a_hire_...`).
        let (status, body) = patch(worker, json!({ "starred": true })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );
        let (_, body) = patch(SESSION, json!({ "starred": false })).await;
        assert_eq!(body["starred"], false);
    }

    /// A chat is renamed in place, its title checked; a hire keeps the title its hirer gave it.
    #[tokio::test]
    async fn a_chat_is_renamed_in_place_and_a_hire_keeps_its_title() {
        let h = harness(vec![]).await;
        let app = app(&h);
        make_foreman(&h, SESSION, 1).await;
        let worker = hire(&h, SESSION, "worker", 1).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2026-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        let patch = |id: i64, fields: Value| {
            let app = app.clone();
            async move {
                call(
                    &app,
                    Method::PATCH,
                    &format!("/sessions/{id}"),
                    Some(fields),
                )
                .await
            }
        };
        let (status, body) = patch(SESSION, json!({ "title": "  Trip plans " })).await;
        assert_eq!(
            (status, &body["title"], &body["updated_at"]),
            (
                StatusCode::OK,
                &json!("Trip plans"),
                &json!("2026-01-01T00:00:00.000Z")
            )
        );
        let (status, body) = patch(SESSION, json!({ "title": " " })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some("the title is blank"))
        );
        let (status, body) = patch(worker, json!({ "title": "Mine now" })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRE_KEEPS_ITS_TITLE))
        );
        let (_, list) = call(&app, Method::GET, "/sessions", None).await;
        let titles: Vec<(i64, &str)> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["id"].as_i64().unwrap(), s["title"].as_str().unwrap()))
            .collect();
        assert!(titles.contains(&(SESSION, "Trip plans")), "{titles:?}");
        assert!(titles.contains(&(worker, "hired")), "{titles:?}");
    }

    /// The owner shares a chat with its team and stops, without moving it in time; a hire and a
    /// chat in a personal team can't be shared, and a move ends it unless the same change shares
    /// it again (`plans/chat-sharing.md`).
    #[tokio::test]
    async fn a_chat_is_shared_with_its_team_until_unshared_or_moved() {
        let h = harness(vec![]).await;
        let app = app(&h);
        make_foreman(&h, SESSION, 1).await;
        let worker = hire(&h, SESSION, "worker", 1).await;
        let patch = |id: i64, fields: Value| {
            let app = app.clone();
            async move {
                let uri = format!("/sessions/{id}");
                call(&app, Method::PATCH, &uri, Some(fields)).await
            }
        };
        let (status, body) = patch(SESSION, json!({ "shared": true })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(NOT_SHARED_FROM_PERSONAL))
        );

        let (family, cousin) = crate::chat::test_support::family(&h).await;
        let theirs = app_as(&h, cousin);
        let reads = |id: i64| {
            let theirs = theirs.clone();
            async move {
                let uri = format!("/sessions/{id}");
                call(&theirs, Method::GET, &uri, None).await.0
            }
        };
        assert_eq!(reads(SESSION).await, StatusCode::NOT_FOUND);
        let (_, before) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        let (status, body) = patch(SESSION, json!({ "shared": true })).await;
        assert_eq!((status, &body["shared"]), (StatusCode::OK, &json!(true)));
        assert_eq!(body["updated_at"], before["session"]["updated_at"]);
        assert_eq!(reads(SESSION).await, StatusCode::OK);
        assert_eq!(reads(worker).await, StatusCode::OK);
        let (status, body) = patch(worker, json!({ "shared": false })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );

        let (_, body) = patch(SESSION, json!({ "shared": false })).await;
        assert_eq!(body["shared"], false);
        assert_eq!(reads(SESSION).await, StatusCode::NOT_FOUND);
        assert_eq!(reads(worker).await, StatusCode::NOT_FOUND);

        patch(SESSION, json!({ "shared": true })).await;
        let second = second_team(&h).await;
        let (_, body) = patch(SESSION, json!({ "team_id": second })).await;
        assert_eq!(body["shared"], false);
        let (_, body) = patch(SESSION, json!({ "team_id": family, "shared": true })).await;
        assert_eq!(
            (&body["team_id"], &body["shared"]),
            (&json!(family), &json!(true))
        );
        assert_eq!(reads(worker).await, StatusCode::OK);
    }

    /// Autopilot is chosen when a chat starts and changed on it later, without moving it in
    /// time; its hires show the chat's, live, and can't change it.
    #[tokio::test]
    async fn autopilot_is_the_chats_for_its_whole_tree() {
        // Their first turns stop before any call: the harness's prices can't be read.
        let h = harness(vec![]).await;
        let app = app(&h);
        let mut chats = Vec::new();
        for fields in [
            json!({ "text": "hi", "autopilot": true }),
            json!({ "text": "hi" }),
        ] {
            let (status, body) = call(&app, Method::POST, "/sessions", Some(fields)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            chats.push((
                body["session"]["id"].as_i64().unwrap(),
                body["session"]["autopilot"].clone(),
            ));
        }
        let [(on, ref was_on), (off, ref was_off)] = chats[..] else {
            unreachable!()
        };
        assert_eq!((was_on, was_off), (&json!(true), &json!(false)));
        for &(chat, _) in &chats {
            h.chat.wait_for_turn(chat).await;
        }
        let worker = hire(&h, on, "worker", 1).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2026-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        let autopilot_of = |id: i64| {
            let app = app.clone();
            async move {
                let (_, state) = call(&app, Method::GET, &format!("/sessions/{id}"), None).await;
                state["session"]["autopilot"].clone()
            }
        };
        assert_eq!(autopilot_of(worker).await, true);

        let patch = |id: i64, fields: Value| {
            let app = app.clone();
            async move {
                let uri = format!("/sessions/{id}");
                call(&app, Method::PATCH, &uri, Some(fields)).await
            }
        };
        let (status, body) = patch(on, json!({ "autopilot": false })).await;
        assert_eq!(
            (status, &body["autopilot"], &body["updated_at"]),
            (
                StatusCode::OK,
                &json!(false),
                &json!("2026-01-01T00:00:00.000Z")
            )
        );
        assert_eq!(autopilot_of(worker).await, false);
        let (status, body) = patch(worker, json!({ "autopilot": true })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );
        let (_, body) = patch(off, json!({ "autopilot": true })).await;
        assert_eq!(body["autopilot"], true);
        let (_, body) = patch(off, json!({ "starred": true })).await;
        assert_eq!(body["autopilot"], true, "left out: unchanged");
    }

    /// Archiving stops a chat's tree as Stop does, mid-call; the user's next message there brings
    /// it back.
    #[tokio::test]
    async fn archiving_stops_the_chats_tree_and_your_next_message_brings_it_back() {
        let g = gated(vec![text_reply("Held."), text_reply("Back.")]);
        g.gates[1].notify_one();
        let mut script = vec![vendor_model_prices()];
        script.extend(g.replies);
        let mut h = harness(script).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;

        let uri = format!("/sessions/{SESSION}");
        let (status, body) = call(
            &app(&h),
            Method::PATCH,
            &uri,
            Some(json!({ "archived": true })),
        )
        .await;
        assert_eq!((status, &body["archived"]), (StatusCode::OK, &json!(true)));
        h.ended(SESSION).await;
        assert_eq!(paused_of(&h, SESSION).await, Some(Paused::Stopped));

        let entries = h.say("go on").await;
        assert_eq!(texts(&entries).last().unwrap(), "Back.");
        let (_, state) = call(&app(&h), Method::GET, &uri, None).await;
        assert_eq!(state["session"]["archived"], false);
    }

    /// Archiving a hire stops it as Stop does, mid-call, and its hirer is told it stopped; the
    /// overview says the user archived it; it can't be starred; and a brief from its hirer brings
    /// it back and starts it again.
    #[tokio::test]
    async fn archiving_a_hire_stops_it_reports_to_its_hirer_and_a_brief_brings_it_back() {
        let delegate = json!({ "agent": 2, "brief": "Again, please." }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            streams_then_holds(&[delta(json!({ "content": "Hel" }))]),
            // The hirer, woken by the stop report: it looks, then briefs the hire again.
            calls_reply(&[("o", "agents_overview", "{}")]),
            calls_reply(&[("d", "agents_delegate", &delegate)]),
            // After the brief, the hirer's next call and the hire's race to the fake.
            text_reply("Noted."),
            text_reply("Done."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let worker = hire(&h, SESSION, "worker", 10_000_000).await;
        assert_eq!(worker, 2);
        brief_by_hand(&h, worker, SESSION).await;
        h.streamed(worker, "Hel").await;

        let patch = |fields: Value| {
            let app = app(&h);
            async move {
                call(
                    &app,
                    Method::PATCH,
                    &format!("/sessions/{worker}"),
                    Some(fields),
                )
                .await
            }
        };
        let (status, body) = patch(json!({ "starred": true })).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(HIRES_GO_WITH))
        );
        let (status, body) = patch(json!({ "archived": true })).await;
        assert_eq!((status, &body["archived"]), (StatusCode::OK, &json!(true)));
        h.ended(worker).await;
        h.chat.wait_idle().await;

        // Its call was cut and it is paused. As after a Stop, its report is queued for the hirer,
        // which it wakes no one for.
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));
        let queued =
            h.db.call(|conn| chat_store::queued(conn, SESSION))
                .await
                .unwrap();
        let report =
            format!("Worker #{worker} (hired) stopped without a final answer: Stopped while");
        assert!(
            queued.len() == 1 && queued[0].text.starts_with(&report),
            "{queued:?}"
        );
        assert!(h.transcript().await.is_empty(), "the hirer wasn't woken");

        let transcript = h.say("Look, then brief it again.").await;
        assert!(texts(&transcript)[0].starts_with(&report));
        let got = results(&transcript);
        let overview: Value = serde_json::from_str(&got[0].1).unwrap();
        assert_eq!(overview["agents"][1]["doing"], "archived by the user");
        // The brief brought it back: not archived, not paused, and its turn ran on the brief.
        assert!(
            got[1].1.starts_with("Briefed worker #2 (hired)."),
            "{}",
            got[1].1
        );
        let (_, state) = call(&app(&h), Method::GET, &format!("/sessions/{worker}"), None).await;
        assert_eq!(state["session"]["archived"], false);
        assert_eq!(paused_of(&h, worker).await, None);
        let worked = texts(&h.transcript_of(worker).await);
        assert!(
            worked.iter().any(|text| text.ends_with("Again, please.")),
            "{worked:?}"
        );
    }

    /// Archiving a manager stops the workers below it; the user's message to one of them brings
    /// back the whole chain above it.
    #[tokio::test]
    async fn your_message_to_an_agent_below_an_archived_one_brings_it_back() {
        let mut h = harness(vec![vendor_model_prices(), text_reply("Hi.")]).await;
        read_prices_from_the_fake(&mut h);
        make_foreman(&h, SESSION, 100_000_000).await;
        let manager = hire(&h, SESSION, "manager", 50_000_000).await;
        let worker = hire(&h, manager, "worker", 10_000_000).await;
        let archived_of = |id: i64| {
            let app = app(&h);
            async move {
                let (_, state) = call(&app, Method::GET, &format!("/sessions/{id}"), None).await;
                state["session"]["archived"].clone()
            }
        };
        let (status, _) = call(
            &app(&h),
            Method::PATCH,
            &format!("/sessions/{manager}"),
            Some(json!({ "archived": true })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(archived_of(manager).await, true);
        assert_eq!(
            archived_of(worker).await,
            false,
            "only the manager is marked"
        );
        assert_eq!(paused_of(&h, worker).await, Some(Paused::Stopped));

        h.say_in(worker, "Hello.").await;
        assert_eq!(archived_of(manager).await, false);
        assert_eq!(paused_of(&h, worker).await, None);
        // The hire's own hirer above the manager was never archived, and stays as it was.
        assert_eq!(archived_of(SESSION).await, false);
    }
}
