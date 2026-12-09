//! `llm_map`'s run (`fanout`): its model, its items, its hold on the budget, its calls
//! `fanout::IN_FLIGHT` at a time, its output file, and what it spent.

use std::sync::Arc;

use director_machine::Outcome;
use director_machine::protocol::{Answer, Op};
use serde_json::json;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::tool_calls::{CallStep, skip};
use crate::auth::UserId;
use crate::budget;
use crate::chat::engine::turn_call::callable;
use crate::chat::engine::turns::StopReason;
use crate::chat::{Chat, NOT_IN_TEAM};
use crate::chat_completions::{Call, CallOptions, ChatError, Delta, Message, ToolCall};
use crate::chat_store;
use crate::compaction;
use crate::fanout::{self, Items, MapCall, Outcome as Item, Pick};
use crate::inference::{Ended, Inference, Route};
use crate::machines;
use crate::money::UsdNanos;
use crate::providers::Base;
use crate::sessions;
use crate::teams::{self, Team};
use crate::tiers::{self, Tier};
use crate::tools::Policy;

/// How one item's call went.
enum Called {
    /// Stop came before it started.
    NotRun,
    Ended(Result<Ended, ChatError>),
}

/// What a map's calls came to: each item's outcome, in order, and what they reported.
pub(in crate::chat) struct Ran {
    pub(in crate::chat) outcomes: Vec<Item>,
    /// Calls that got an answer or were cut: what is paid for.
    pub(in crate::chat) calls: u32,
    pub(in crate::chat) unpriced: u32,
    pub(in crate::chat) cost: UsdNanos,
    pub(in crate::chat) prompt_tokens: u64,
    pub(in crate::chat) completion_tokens: u64,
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
        if settings.role.is_some()
            && settings.team.is_some()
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
            native_pdfs: false,
        };
        let count = items.len();
        let lane = self.ticket_lane(session, &route).await?;
        let ran = run_calls(
            Arc::clone(&self.inference),
            (route.clone(), model.clone(), options),
            (Arc::from(map.prompt.as_str()), items, map.json),
            (stop.clone(), lane),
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
        Ok(held.map_err(|short| format!("the map could cost up to ${worst}, and {}", short.why())))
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
            scratch: settings.scratch.as_deref().map(Into::into),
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
/// JSON (`fanout::outcome`). Also a compaction's summaries of long tool results. With `lane`, a
/// ticket's lanes of a machine (`Chat::ticket_lane`), each call also waits for one of them.
pub(in crate::chat) async fn run_calls(
    inference: Arc<Inference>,
    (route, model, options): (Route, String, CallOptions),
    (prompt, items, json): (Arc<str>, Vec<String>, bool),
    (stop, lane): (watch::Receiver<Option<StopReason>>, Option<Arc<Semaphore>>),
) -> Ran {
    let slots = Arc::new(Semaphore::new(fanout::IN_FLIGHT));
    let mut calls = JoinSet::new();
    let count = items.len();
    for (i, item) in items.into_iter().enumerate() {
        let (inference, route, model) = (Arc::clone(&inference), route.clone(), model.clone());
        let (prompt, slots, mut stop) = (Arc::clone(&prompt), Arc::clone(&slots), stop.clone());
        let lane = lane.clone();
        calls.spawn(async move {
            let slot = tokio::select! {
                slot = slots.acquire_owned() => slot.expect("the semaphore is never closed"),
                () = stopped_or_never(&mut stop) => return (i, Called::NotRun),
            };
            let lane = match lane {
                Some(lane) => tokio::select! {
                    lane = lane.acquire_owned() => Some(lane.expect("never closed")),
                    () = stopped_or_never(&mut stop) => return (i, Called::NotRun),
                },
                None => None,
            };
            if stop.borrow().is_some() {
                return (i, Called::NotRun);
            }
            let messages = [
                Message::System(prompt.to_string()),
                Message::User(item.into()),
            ];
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
            drop((slot, lane));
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use crate::chat::test_support::{
        Harness, SESSION, calls_reply, gated, harness, make_foreman, read_prices_from_the_fake,
        results, text_reply, vendor_model_prices,
    };

    /// The item each of the fake's requests `calls` carried, and the reply it got: requests and
    /// replies pair in the order the requests came.
    fn mapped_items(
        h: &Harness,
        calls: std::ops::Range<usize>,
        replies: &[&str],
    ) -> Vec<(String, String)> {
        calls
            .zip(replies)
            .map(|(n, reply)| {
                let item = h.request_messages(n)[1]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                (item, (*reply).to_owned())
            })
            .collect()
    }

    #[tokio::test]
    async fn llm_map_calls_the_model_once_an_item_and_returns_the_results_in_order() {
        let map = json!({ "prompt": "Upper-case it.", "items": ["a", "b", "c"] }).to_string();
        let h = harness(vec![
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("R1"),
            text_reply("R2"),
            text_reply("R3"),
            text_reply("Mapped."),
        ])
        .await;
        let got = results(&h.say("Map them.").await);

        assert_eq!(h.request_messages(1)[0]["content"], "Upper-case it.");
        let mut by_item = mapped_items(&h, 1..4, &["R1", "R2", "R3"]);
        by_item.sort();
        let lines: Vec<String> = by_item
            .iter()
            .enumerate()
            .map(|(i, (_, reply))| format!(r#"{{"i":{i},"ok":true,"result":"{reply}"}}"#))
            .collect();
        let (summary, rest) = got[0].1.split_once('\n').unwrap();
        assert!(
            summary.starts_with("3 of 3 items done on OpenRouter vendor/model, for $"),
            "{summary}"
        );
        assert_eq!(rest, lines.join("\n"));
        assert!(!got[0].2);
        let spent =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT provider, model, calls, cost_nanos, prompt_tokens FROM tool_spend",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    },
                )
            })
            .await
            .unwrap();
        assert_eq!(
            spent,
            (
                "openrouter".into(),
                "vendor/model".into(),
                3,
                3 * 12_500,
                300
            )
        );
    }

    #[tokio::test]
    async fn llm_map_never_has_more_than_8_calls_in_flight() {
        let items: Vec<String> = (0..10).map(|i| format!("item {i}")).collect();
        let map = json!({ "prompt": "p", "items": items }).to_string();
        let g = gated((0..10).map(|i| text_reply(&format!("R{i}"))).collect());
        let mut script = vec![calls_reply(&[("c1", "llm_map", &map)])];
        script.extend(g.replies);
        script.push(text_reply("Done."));
        let h = harness(script).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        for i in 0..8 {
            g.arrived.wait(i).await;
        }
        let ninth = tokio::time::timeout(Duration::from_millis(300), g.arrived.0[8].notified());
        assert!(
            ninth.await.is_err(),
            "a ninth call started with 8 in flight"
        );
        g.gates[0].notify_one();
        g.arrived.wait(8).await;
        for gate in &g.gates[1..] {
            gate.notify_one();
        }
        h.ended(SESSION).await;
        let got = results(&h.transcript().await);
        assert!(got[0].1.starts_with("10 of 10 items done"), "{got:?}");
    }

    /// A ticket's calls to a machine's model share its lane (`Chat::ticket_lane`), and so do
    /// its map's and its compaction's (`run_calls`): with one lane, a second call waits for the
    /// first. A call to no machine takes no lane.
    #[tokio::test]
    async fn a_tickets_calls_to_a_machines_model_wait_for_its_lane() {
        let g = gated(vec![text_reply("R0"), text_reply("R1")]);
        let h = harness(g.replies).await;
        h.db.call(|conn| {
            conn.execute(
                "INSERT INTO tickets (user_id, team_id, title, spec, priority, state, session_id)
                 SELECT user_id, team_id, 't', '{}', 'soon', 'running', id
                 FROM chat_sessions WHERE id = ?1",
                [SESSION],
            )
        })
        .await
        .unwrap();
        let plain = super::Route {
            team: crate::chat::test_support::team_of(&h.db, h.user),
            provider: crate::providers::find(crate::providers::DEFAULT_PROVIDER).unwrap(),
            machine: None,
        };
        let tower = super::Route {
            machine: Some(crate::machines::OnMachine {
                id: 9,
                name: "TOWER".into(),
                os: "windows".into(),
            }),
            ..plain.clone()
        };
        assert!(h.chat.ticket_lane(SESSION, &plain).await.unwrap().is_none());
        let lane = h.chat.ticket_lane(SESSION, &tower).await.unwrap();
        assert!(lane.is_some(), "a ticket's call to a machine takes a lane");

        // Sent to the fake, as the machine here is a stand-in, with the ticket's lane.
        let (_stop, stop) = tokio::sync::watch::channel(None);
        let ran = tokio::spawn(super::run_calls(
            std::sync::Arc::clone(&h.chat.inference),
            (plain, "vendor/model".into(), super::CallOptions::default()),
            (
                std::sync::Arc::from("p"),
                vec!["a".into(), "b".into()],
                false,
            ),
            (stop, lane),
        ));
        g.arrived.wait(0).await;
        let second = tokio::time::timeout(Duration::from_millis(300), g.arrived.0[1].notified());
        assert!(
            second.await.is_err(),
            "a second call started in a one-lane ticket"
        );
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        g.gates[1].notify_one();
        let ran = tokio::time::timeout(Duration::from_secs(10), ran)
            .await
            .expect("the calls end")
            .unwrap();
        assert_eq!(ran.calls, 2);
    }

    #[tokio::test]
    async fn stop_during_llm_map_keeps_the_finished_items_and_cuts_the_rest() {
        let map = json!({ "prompt": "p", "items": ["a", "b", "c"] }).to_string();
        let g = gated(vec![text_reply("R0"), text_reply("R1"), text_reply("R2")]);
        let mut script = vec![calls_reply(&[("c1", "llm_map", &map)])];
        script.extend(g.replies);
        let h = harness(script).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        for i in 0..3 {
            g.arrived.wait(i).await;
        }
        g.gates[0].notify_one();
        // Time for the released reply to land; the others hold until they are cut.
        tokio::time::sleep(Duration::from_millis(500)).await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let got = results(&h.transcript().await);
        let (summary, lines) = got[0].1.split_once('\n').unwrap();
        assert!(summary.starts_with("1 of 3 items done"), "{summary}");
        assert_eq!(lines.matches("stopped while the model replied").count(), 2);
        let calls =
            h.db.call(|conn| {
                conn.query_row("SELECT calls FROM tool_spend", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(calls, 3, "the finished call and the two cut are paid for");
    }

    #[tokio::test]
    async fn llm_map_reads_its_items_from_a_file_and_writes_its_results_to_one() {
        let map = json!({ "prompt": "p", "input": "items.jsonl", "output": "out/results.jsonl",
                          "json": true })
        .to_string();
        let h = harness(vec![
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("{\"n\": 1}"),
            text_reply("not json"),
            text_reply("Wrote them."),
        ])
        .await;
        let ws = dunce::canonicalize(h.files.path().join("ws")).unwrap();
        std::fs::write(ws.join("items.jsonl"), "\"first\"\n{\"second\": 2}\n").unwrap();
        let folders = json!([ws]).to_string();
        h.db.call(move |conn| {
            conn.execute(
                "UPDATE chat_sessions SET folders = ?1 WHERE id = ?2",
                rusqlite::params![folders, SESSION],
            )
        })
        .await
        .unwrap();
        let got = results(&h.say("Map the file.").await);

        assert_eq!(
            got[0].1,
            "1 of 2 items done on OpenRouter vendor/model, for $0.000025. The results are in \
             out/results.jsonl, a line per item in order."
        );
        let pairs = mapped_items(&h, 1..3, &["{\"n\": 1}", "not json"]);
        let first_ok = pairs
            .iter()
            .any(|(item, reply)| item == "first" && reply.starts_with('{'));
        let written = std::fs::read_to_string(ws.join("out").join("results.jsonl")).unwrap();
        let lines: Vec<Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let (good, bad) = if first_ok { (0, 1) } else { (1, 0) };
        assert_eq!(
            lines[good],
            json!({ "i": good, "ok": true, "result": { "n": 1 } })
        );
        assert_eq!(lines[bad]["ok"], false);
        assert!(
            lines[bad]["error"]
                .as_str()
                .unwrap()
                .starts_with("not JSON")
        );
    }

    #[tokio::test]
    async fn llm_map_refuses_a_map_whose_worst_case_the_allowance_cant_hold() {
        let map = json!({ "prompt": "p", "items": ["a", "b", "c"] }).to_string();
        let mut h = harness(vec![
            vendor_model_prices(),
            calls_reply(&[("c1", "llm_map", &map)]),
            text_reply("Too dear."),
        ])
        .await;
        read_prices_from_the_fake(&mut h);
        // Three replies of up to 1,000 tokens at $5 a million: $0.015 at least.
        make_foreman(&h, SESSION, 12_000_000).await;
        let got = results(&h.say("Map them.").await);
        assert!(
            got[0]
                .1
                .starts_with("not run: the map could cost up to $0.015"),
            "{got:?}"
        );
        assert_eq!(
            h.fake.seen().len(),
            3,
            "the prices, then two turn calls: no map call"
        );
    }
}
