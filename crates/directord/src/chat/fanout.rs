//! `llm_map`'s run (`fanout`): its model, its items, its hold on the budget, its calls
//! `fanout::IN_FLIGHT` at a time, its output file, and what it spent.

use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::*;
use crate::fanout::{self, Items, MapCall, Outcome as Item, Pick};

/// How one item's call went.
enum Called {
    /// Stop came before it started.
    NotRun,
    Ended(Result<Ended, ChatError>),
}

/// What a map's calls came to: each item's outcome, in order, and what they reported.
struct Ran {
    outcomes: Vec<Item>,
    /// Calls that got an answer or were cut: what is paid for.
    calls: u32,
    unpriced: u32,
    cost: UsdNanos,
    prompt_tokens: u64,
    completion_tokens: u64,
}

impl Chat {
    /// Runs `llm_map` `call` (`map`) for session `session`, whose `settings` these are. It
    /// checks everything it can before any call: the model, the items, that `output` may be
    /// written, and that the map's worst case fits the budget, which it holds as a model call
    /// holds its own (`budget::reserve`). Then its calls run, `fanout::IN_FLIGHT` at a time, each
    /// with the prompt as its system prompt and its item as the message, at the model's weakest
    /// thinking level. Stop cuts the calls in flight and starts no more; finished ones are kept,
    /// and paid for. The session is marked running from the first call to the result
    /// (`running_call_id`), since a crash in between leaves calls that may have run.
    pub(super) async fn llm_map(
        self: &Arc<Self>,
        session: i64,
        settings: &sessions::Settings,
        call: &ToolCall,
        map: MapCall,
        stop: &watch::Receiver<Option<StopReason>>,
    ) -> rusqlite::Result<CallStep> {
        let db = &self.db;
        let (Some(team), Some(user)) = (settings.team, settings.user) else {
            skip(db, session, call, &format!("not run: {NOT_IN_TEAM}")).await?;
            return Ok(CallStep::Answered);
        };
        let needs_folder = map.output.is_some() || matches!(map.items, Items::File(_));
        if needs_folder && settings.folders.is_empty() {
            let why = "not run: input and output are files in the chat's folders, and it has none";
            skip(db, session, call, why).await?;
            return Ok(CallStep::Answered);
        }
        let writes = !settings.tools.is_hidden("files")
            && settings.tools.policy("files_write") == Policy::Allow;
        if map.output.is_some() && !writes {
            let why = "not run: output writes a file, which needs files_write allowed in this \
                       chat; leave output out to get the results here";
            skip(db, session, call, why).await?;
            return Ok(CallStep::Answered);
        }
        if needs_folder && settings.machine.is_none() && !settings.this_computer {
            let why = format!("not run: {}", teams::NOT_THE_OPERATOR);
            skip(db, session, call, &why).await?;
            return Ok(CallStep::Answered);
        }
        let (route, model) = match self.map_model(team, user, settings, map.model).await? {
            Ok(picked) => picked,
            Err(why) => {
                skip(db, session, call, &format!("not run: {why}")).await?;
                return Ok(CallStep::Answered);
            }
        };
        let items = match map.items {
            Items::Inline(items) => items,
            Items::File(path) => match self.read_items(settings, path).await? {
                Ok(items) => items,
                Err(None) => {
                    skip(db, session, call, machines::NOT_RUN_LOCKED).await?;
                    return Ok(CallStep::Locked);
                }
                Err(Some(why)) => {
                    skip(db, session, call, &format!("not run: {why}")).await?;
                    return Ok(CallStep::Answered);
                }
            },
        };
        let asked =
            u64::try_from(items.len()).unwrap_or(u64::MAX) * u64::from(map.max_output_tokens);
        if asked > fanout::MAX_TOTAL_OUTPUT_TOKENS {
            let why = format!(
                "not run: {} items of up to {} tokens each is past the {} tokens a map may ask \
                 for; lower max_output_tokens, or split the items",
                items.len(),
                map.max_output_tokens,
                fanout::MAX_TOTAL_OUTPUT_TOKENS
            );
            skip(db, session, call, &why).await?;
            return Ok(CallStep::Answered);
        }
        if settings.budget.is_some()
            && let Err(why) = self
                .hold_map(
                    session,
                    (&route, &model),
                    (&map.prompt, map.max_output_tokens),
                    &items,
                )
                .await?
        {
            skip(db, session, call, &format!("not run: {why}")).await?;
            return Ok(CallStep::Answered);
        }

        let call_id = call.id.clone();
        db.call(move |conn| sessions::set_running(conn, session, Some(&call_id)))
            .await?;
        let started = Instant::now();
        let options = CallOptions {
            effort: self.inference.lowest_effort(&route, &model).await,
            max_output_tokens: Some(map.max_output_tokens),
            conversation: Some(session),
        };
        let count = items.len();
        let ran = run_calls(
            Arc::clone(&self.inference),
            (route.clone(), model.clone(), options),
            (Arc::from(map.prompt.as_str()), items, map.json),
            stop.clone(),
        )
        .await;
        let outcomes = &ran.outcomes;
        let done = outcomes
            .iter()
            .filter(|item| matches!(item, Item::Done(_)))
            .count();
        let unpriced = match ran.unpriced {
            0 => String::new(),
            n => format!(", {n} of its calls unpriced"),
        };
        let summary = format!(
            "{done} of {count} items done on {} {model}, for ${}{unpriced}.",
            route.provider.label, ran.cost
        );
        let mut outcome = match &map.output {
            None => Outcome::ok(fanout::inline_result(&summary, outcomes)),
            Some(path) => self.write_results(settings, path, &summary, outcomes).await,
        };
        let ran_for = started.elapsed();
        if !outcome.is_error && done == 0 {
            outcome = Outcome::error(outcome.output);
        }
        let call = call.clone();
        let machine = route.machine.as_ref().map(|machine| machine.id);
        let provider = route.provider.id;
        db.call(move |conn| {
            let tx = conn.transaction()?;
            chat_store::insert_tool_result(&tx, session, &call, &outcome, Some(ran_for))?;
            if ran.calls > 0 {
                let spend = budget::ToolSpend {
                    call_id: &call.id,
                    team: Some(team.id),
                    provider,
                    model: Some(&model),
                    machine,
                    calls: ran.calls,
                    unpriced_calls: ran.unpriced,
                    cost: ran.cost,
                    prompt_tokens: Some(ran.prompt_tokens),
                    completion_tokens: Some(ran.completion_tokens),
                };
                budget::record_tool_spend(&tx, session, &spend)?;
            }
            budget::release(&tx, session)?;
            sessions::set_running(&tx, session, None)?;
            tx.commit()
        })
        .await?;
        Ok(CallStep::Answered)
    }

    /// Where a map's calls go and on which model: `pick`, a tier the account hasn't set being the
    /// chat's own model, as a hire's is. `Err` with why, for the model: a harness, which takes no
    /// model calls, or a model the team can't call now.
    async fn map_model(
        &self,
        team: Team,
        user: UserId,
        settings: &sessions::Settings,
        pick: Pick,
    ) -> rusqlite::Result<Result<(Route, String), String>> {
        let tiers = self.db.call(move |conn| tiers::load(conn, user)).await?;
        let choice = match pick {
            Pick::Model(choice) => Some(choice),
            Pick::Tier(tier) => tiers.get(tier).cloned(),
            Pick::Default => tiers.get(Tier::Fast).cloned(),
        };
        let (route, model) = match choice {
            None => match callable(settings) {
                Ok(route) => (route, settings.model.clone()),
                Err(why) => return Ok(Err(why)),
            },
            Some(choice) => match self.resolve_choice(user, team.id, choice).await? {
                Ok(resolved) => {
                    let route = Route {
                        team,
                        provider: resolved.provider,
                        machine: resolved.machine,
                    };
                    (route, resolved.model)
                }
                Err(why) => return Ok(Err(why)),
            },
        };
        if let Base::Harness(_) = route.provider.base {
            return Ok(Err(format!(
                "llm_map can't use {}: it runs only as a hired worker; pick a model or a tier",
                route.provider.label
            )));
        }
        Ok(match self.inference.ready(&route) {
            Ok(()) => Ok((route, model)),
            Err(why) => Err(why.to_string()),
        })
    }

    /// The items in the input file at `path`, read whole on the chat's machine (`Op::ReadText`).
    /// `Err(None)`: the machine is locked; `Err(Some(why))` otherwise.
    async fn read_items(
        &self,
        settings: &sessions::Settings,
        path: String,
    ) -> rusqlite::Result<Result<Vec<String>, Option<String>>> {
        let machine = settings.machine.as_ref().map(|machine| machine.id);
        let op = Op::ReadText {
            folders: settings.folders.clone(),
            path,
        };
        let answer = self
            .env
            .machines
            .ask(machine, op, machines::TOOL_TIMEOUT)
            .await;
        Ok(match answer {
            Ok(Answer::Ran(read)) if !read.is_error => {
                fanout::parse_lines(&read.output).map_err(Some)
            }
            Ok(Answer::Ran(read)) => Err(Some(read.output)),
            Ok(Answer::Refused(why)) => Err(Some(why)),
            Ok(Answer::NeedsUnlock) => Err(None),
            Ok(_) => Err(Some("the machine's answer isn't a file's text".to_owned())),
            Err(err) => {
                let name = settings
                    .machine
                    .as_ref()
                    .map_or("this computer", |machine| &machine.name);
                Err(Some(machines::unanswered_tool(name, &err, false)))
            }
        })
    }

    /// Holds the most a map's calls of `items` with `prompt` can cost on `route` against session `session`'s
    /// budget (`budget::reserve`): every call's prompt and item, about four characters a token,
    /// and its reply limit. `Err` with why, for the model, when that isn't known or doesn't fit.
    async fn hold_map(
        &self,
        session: i64,
        (route, model): (&Route, &str),
        (prompt, max_output_tokens): (&str, u32),
        items: &[String],
    ) -> rusqlite::Result<Result<(), String>> {
        let prompt = compaction::tokens(prompt.len());
        let prompt_tokens = items.iter().fold(0u32, |sum, item| {
            sum.saturating_add(prompt.saturating_add(compaction::tokens(item.len())))
        });
        let calls = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let output_tokens = calls.saturating_mul(max_output_tokens);
        let worst = match self
            .inference
            .worst_case(route, model, prompt_tokens, output_tokens)
            .await
        {
            Ok(worst) => worst,
            Err(why) => {
                return Ok(Err(format!(
                    "what a call to {model} could cost isn't known, so the budget can't hold \
                     the map: {why}"
                )));
            }
        };
        let held = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let held = budget::reserve(&tx, session, worst)?;
                tx.commit()?;
                Ok(held)
            })
            .await?;
        Ok(held.map_err(|short| {
            format!(
                "the map could cost up to ${worst}, and the budget of {} has ${} left",
                short.agent, short.left
            )
        }))
    }

    /// Writes the results to `path` in the chat's folders as JSON Lines, through the machine's
    /// checks for `files_write` (`Op::Run`): `summary` and where they went, or why they couldn't
    /// be written, with them inline.
    async fn write_results(
        &self,
        settings: &sessions::Settings,
        path: &str,
        summary: &str,
        outcomes: &[Item],
    ) -> Outcome {
        let mut content: String = outcomes
            .iter()
            .enumerate()
            .map(|(i, item)| fanout::line(i, item))
            .collect::<Vec<_>>()
            .join("\n");
        content.push('\n');
        let arguments = json!({ "path": path, "content": content }).to_string();
        let op = Op::Run {
            call_id: format!("llm_map-{path}"),
            folders: settings.folders.clone(),
            tool: "write_file".to_owned(),
            arguments,
            ask: false,
            approved: false,
            policy_asks_apart: true,
        };
        let machine = settings.machine.as_ref().map(|machine| machine.id);
        let why = match self
            .env
            .machines
            .ask(machine, op, machines::TOOL_TIMEOUT)
            .await
        {
            Ok(Answer::Ran(written)) if !written.is_error => {
                return Outcome::ok(format!(
                    "{summary} The results are in {path}, a line per item in order."
                ));
            }
            Ok(Answer::Ran(written)) => written.output,
            Ok(Answer::Refused(why)) => why,
            Ok(Answer::NeedsApproval | Answer::PolicyAsks) => {
                format!("{path} has a name that usually holds secrets")
            }
            Ok(Answer::NeedsUnlock) => machines::NOT_RUN_LOCKED.to_owned(),
            Ok(_) => "the machine's answer isn't a tool's result".to_owned(),
            Err(err) => {
                let name = settings
                    .machine
                    .as_ref()
                    .map_or("this computer", |machine| &machine.name);
                machines::unanswered_tool(name, &err, true)
            }
        };
        let inline = fanout::inline_result(summary, outcomes);
        Outcome::error(format!(
            "The results couldn't be written to {path}: {why}. Here they are instead.\n{inline}"
        ))
    }
}

/// Makes a call per item on `route`'s `model` with `options`, the `prompt` as each one's system
/// prompt, `fanout::IN_FLIGHT` at a time, until they are all answered or `stop` comes: then the
/// calls in flight are cut, and those not started don't start. With `json`, each reply must be
/// JSON (`fanout::outcome`).
async fn run_calls(
    inference: Arc<Inference>,
    (route, model, options): (Route, String, CallOptions),
    (prompt, items, json): (Arc<str>, Vec<String>, bool),
    stop: watch::Receiver<Option<StopReason>>,
) -> Ran {
    let slots = Arc::new(Semaphore::new(fanout::IN_FLIGHT));
    let mut calls = JoinSet::new();
    let count = items.len();
    for (i, item) in items.into_iter().enumerate() {
        let (inference, route, model) = (Arc::clone(&inference), route.clone(), model.clone());
        let (prompt, slots, mut stop) = (Arc::clone(&prompt), Arc::clone(&slots), stop.clone());
        calls.spawn(async move {
            let slot = tokio::select! {
                slot = slots.acquire_owned() => slot.expect("the semaphore is never closed"),
                () = stopped_or_never(&mut stop) => return (i, Called::NotRun),
            };
            if stop.borrow().is_some() {
                return (i, Called::NotRun);
            }
            let messages = [Message::System(prompt.to_string()), Message::User(item)];
            let on_delta = |_: Delta<'_>| {};
            let call = Call {
                model: &model,
                options,
                messages: &messages,
                tools: &[],
                on_delta: &on_delta,
            };
            let ended = inference
                .complete(&route, &call, stopped_or_never(&mut stop))
                .await;
            drop(slot);
            (i, Called::Ended(ended))
        });
    }
    let mut ran = Ran {
        outcomes: vec![Item::Failed("not run".into()); count],
        calls: 0,
        unpriced: 0,
        cost: UsdNanos::ZERO,
        prompt_tokens: 0,
        completion_tokens: 0,
    };
    let count_cost = |ran: &mut Ran, cost: Option<UsdNanos>| {
        ran.calls += 1;
        match cost {
            // Past $9 billion, the sum stops.
            Some(cost) => ran.cost = ran.cost.checked_add(cost).unwrap_or(ran.cost),
            None => ran.unpriced += 1,
        }
    };
    while let Some(joined) = calls.join_next().await {
        let (i, called) = joined.expect("a map's call panicked");
        ran.outcomes[i] = match called {
            Called::NotRun => Item::Failed("not run: stopped".into()),
            Called::Ended(Ok(Ended::Replied(reply))) => {
                count_cost(&mut ran, reply.cost);
                ran.prompt_tokens += u64::from(reply.prompt_tokens.unwrap_or(0));
                ran.completion_tokens += u64::from(reply.completion_tokens.unwrap_or(0));
                fanout::outcome(reply.text.as_deref(), json)
            }
            Called::Ended(Ok(Ended::Stopped { cost })) => {
                count_cost(&mut ran, cost);
                Item::Failed("stopped while the model replied".into())
            }
            Called::Ended(Err(err)) => Item::Failed(format!("the call failed: {err}")),
        };
    }
    ran
}

/// Finishes when `stop` asks the turn to stop; never, if its sender is gone without asking.
async fn stopped_or_never(stop: &mut watch::Receiver<Option<StopReason>>) {
    if stop.wait_for(Option::is_some).await.is_err() {
        std::future::pending::<()>().await;
    }
}
