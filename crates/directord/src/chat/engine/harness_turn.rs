//! A turn of a chat whose provider is a harness (`providers::Base::Harness`): Claude Code or Codex
//! running on the chat's machine (plans/subscription-workers.md). It replaces `drive_turn`: it
//! takes the turn's slots, starts the CLI there (`Op::Harness`), sends it what it hasn't seen,
//! stores what it streams as the chat's entries, and decides what it asks the way Director decides
//! its own tools' calls (a command as `shell_run`, a file change as `files_write`). When the user
//! or an agent above must decide, the CLI is told no and its turn ends; allowing the call starts a
//! turn that tells it who allowed it and lets it make that call again, once (`Start::Approved`),
//! and denying a hire's starts one that tells it who denied it and why (`unseen`). Stop
//! interrupts it, then ends it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use director_machine::Outcome;
use director_machine::harness::HarnessKind;
use director_machine::harness_runs::{ClaudeSession, Launch, MAX_PROMPT_CHARS};
use director_machine::protocol::{Answer, Op};
use serde_json::json;
use tokio::sync::watch;

use super::live::{Live, NEXT_CALL};
use super::turn::{TurnStats, notice};
use super::turns::{Start, StopReason, stop_asked};
use crate::agent_types::HiredAs;
use crate::chat::{Chat, NO_HARNESS_MACHINE, NOT_IN_TEAM};
use crate::chat_completions::{Completion, FinishReason, ToolCall};
use crate::chat_store;
use crate::context::{self, ChatContext};
use crate::harness::claude::{self, Claude};
use crate::harness::codex::Codex;
use crate::harness::{self, Ask, Asked, Cli, Decision, Event, Opening, Usage};
use crate::machines;
use crate::money::UsdNanos;
use crate::notes;
use crate::providers;
use crate::sentinel::{self, Verdict};
use crate::sessions::{self, Role, Settings};
use crate::storage;
use crate::teams;
use crate::tools::Policy;

/// How long a CLI has to end its turn once interrupted (Stop, the turn's limits) before it is
/// ended on its machine.
const INTERRUPT_GRACE: Duration = Duration::from_secs(10);
/// How long a write to a CLI's input may wait for its machine's answer.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// What a CLI is told when the user must decide: its turn ends, and the call waits.
const WAITING: &str = "Waiting for the user's approval.";

/// Runs a turn from `start` on the chat's harness. Its outcome is in the transcript.
pub(super) async fn drive_turn(
    chat: &std::sync::Arc<Chat>,
    stop: &watch::Receiver<Option<StopReason>>,
    live: &watch::Sender<Live>,
    start: Start,
    stats: &mut TurnStats,
) -> rusqlite::Result<()> {
    let Chat {
        db,
        env,
        storage: limits,
        ..
    } = &**chat;
    let session = stats.session;
    let limits = *limits;
    // The CLI makes its model calls itself, so this is the one check: one already running ends.
    let used = db
        .call(move |conn| storage::chats_of(conn, limits, session))
        .await?;
    if let Some(why) = storage::chats_stopped(used) {
        return notice(db, session, why).await;
    }
    let settings = db
        .call(move |conn| sessions::settings(conn, session))
        .await?;
    let kind = providers::harness_of(&settings.provider).expect("run_turn sends only these here");
    let label = kind.label();
    let Some(team) = settings.team else {
        return notice(
            db,
            session,
            format!("The turn didn't start: {NOT_IN_TEAM}."),
        )
        .await;
    };
    let Some(machine) = settings.machine.clone() else {
        return notice(
            db,
            session,
            format!("The turn didn't start: {NO_HARNESS_MACHINE}."),
        )
        .await;
    };
    let woken = matches!(start, Start::Woken);
    let _slot = match env.slots.take(team.id, woken, live, stop).await {
        Ok(slot) => slot,
        Err(reason) => return notice(db, session, format!("{}.", reason.stopped())).await,
    };
    let started = Instant::now();
    let provider = settings.provider.clone();
    let stored = db
        .call(move |conn| sessions::harness_session(conn, session))
        .await?;
    // What it starts with: the call just allowed, or what it hasn't seen.
    let mut allowed_once = None;
    let input = match &start {
        Start::Approved(allowed) => {
            let call_id = allowed.call_id.clone();
            let call = db
                .call(move |conn| {
                    Ok(chat_store::unanswered_calls(conn, session)?
                        .into_iter()
                        .map(|(_, call)| call)
                        .find(|call| call.id == call_id))
                })
                .await?;
            let Some(call) = call else {
                return notice(db, session, "The allowed call is gone; nothing to run.").await;
            };
            let cwd = settings.folders.first().map_or("", String::as_str);
            let asked = harness::asked_of(&call, cwd);
            let input = format!(
                "{}\nMake it again now, exactly as it was: {}.",
                allowed.told(),
                said(&call, asked.as_ref(), cwd)
            );
            // The call it allowed is made again, as a new call: this one is answered so.
            let outcome = Outcome::ok(format!(
                "Allowed by {}: {label} makes it again.",
                allowed.by()
            ));
            db.call(move |conn| {
                chat_store::insert_tool_result(conn, session, &call, &outcome, None)
            })
            .await?;
            allowed_once = asked;
            input
        }
        Start::Message | Start::Woken | Start::Compact(_) => {
            let provider = provider.clone();
            db.call(move |conn| unseen(conn, session, &provider))
                .await?
        }
    };
    if input.is_empty() {
        return notice(db, session, format!("Nothing new for {label}.")).await;
    }
    let user = settings.user;
    let yours = db
        .call(move |conn| {
            // What a hire is told of the account (`context::system_parts`): the user's standing
            // instructions, their machines and the environment note, as they are at this launch.
            let mut told = ChatContext::default();
            if let Some(user) = user {
                if let Some(personal) = teams::personal(conn, user)? {
                    let which = notes::told(Some(Role::Worker), false);
                    told.set_notes(notes::load(conn, personal.id, which)?);
                }
                told.set_machines(&machines::prompt_facts(conn, user)?);
            }
            Ok(context::system_parts(&told).yours)
        })
        .await?;
    let mut opening = Opening {
        folders: settings.folders.clone(),
        model: settings.model.clone(),
        effort: settings
            .options
            .effort
            .map(|effort| effort.as_str().to_owned()),
        instructions: instructions(settings.parent, settings.agent_type.as_ref(), &yours),
        session: stored,
        input,
    };
    let mut turn = Turn {
        chat,
        settings: &settings,
        session,
        label,
        live,
        stats,
        calls: HashMap::new(),
        asked_user: None,
        last_reply: None,
        allowed_once,
    };
    let mut stop = stop.clone();
    // When the turn was interrupted (Stop, its limits), and why; it is ended once the grace is
    // over.
    let mut interrupted: Option<(Instant, String)> = None;
    let deadline = tokio::time::Instant::from_std(started + env.limits.harness_time);
    // Started again at most once, in a new conversation, when the one to resume is gone.
    loop {
        let (launch, mut cli): (Launch, Box<dyn Cli>) = match kind {
            HarnessKind::Codex => (Launch::Codex, Box::new(Codex::new(opening.clone()))),
            HarnessKind::Claude => {
                let conversation = match &opening.session {
                    Some(id) => ClaudeSession::Resume(id.clone()),
                    None => match claude::new_session() {
                        Ok(id) => ClaudeSession::New(id),
                        Err(err) => {
                            let said = format!("{label} didn't start: no id for it ({err}).");
                            return notice(db, session, said).await;
                        }
                    },
                };
                let launch = Launch::Claude {
                    model: opening.model.clone(),
                    effort: opening.effort.clone(),
                    session: conversation,
                    prompt: fit_prompt(&opening.instructions),
                };
                (launch, Box::new(Claude::new(opening.clone())))
            }
        };
        let op = Op::Harness {
            folders: settings.folders.clone(),
            launch: Box::new(launch),
        };
        let mut streamed = match env
            .machines
            .stream(machine.id, op, env.limits.harness_time)
            .await
        {
            Ok(streamed) => streamed,
            Err(err) => {
                let why = machines::unavailable_harness(&machine.name, &err);
                return notice(db, session, format!("{label} didn't start: {why}")).await;
            }
        };
        let harness = streamed.id();
        let write = |lines: Vec<String>| async move {
            for line in lines {
                let op = Op::HarnessWrite {
                    harness,
                    line: Some(line),
                };
                // A CLI that can't take its input has ended, or will: its end says why.
                if !matches!(
                    env.machines.ask(Some(machine.id), op, WRITE_TIMEOUT).await,
                    Ok(Answer::Written(true))
                ) {
                    return;
                }
            }
        };
        let close = || async move {
            let op = Op::HarnessWrite {
                harness,
                line: None,
            };
            let _ = env.machines.ask(Some(machine.id), op, WRITE_TIMEOUT).await;
        };
        write(cli.open()).await;
        turn.next_reply();
        let mut buffer: Vec<u8> = Vec::new();
        // Its input is closed once its turn is over; how it exits then adds nothing to what its
        // turn said (Claude Code exits 1 after a turn that was interrupted).
        let mut closed = false;
        let mut gone = None;
        loop {
            let grace_over = async {
                match &interrupted {
                    Some((at, _)) => {
                        tokio::time::sleep_until((*at + INTERRUPT_GRACE).into()).await;
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                chunk = streamed.chunk() => match chunk {
                    Ok(Some(bytes)) => {
                        buffer.extend_from_slice(&bytes);
                        while let Some(at) = buffer.iter().position(|byte| *byte == b'\n') {
                            let line: Vec<u8> = buffer.drain(..=at).collect();
                            let events = match cli.read(&line[..line.len() - 1]) {
                                Ok(events) => events,
                                Err(why) => {
                                    let said = format!(
                                        "{label} wrote something this server doesn't read \
                                         ({why}), so the turn stops. Updating Director may fix it."
                                    );
                                    notice(db, session, said).await?;
                                    return Ok(());
                                }
                            };
                            for event in events {
                                match turn.handle(event, cli.as_mut()).await? {
                                    Next::Write(lines) => write(lines).await,
                                    Next::Go => {}
                                    Next::TurnEnded => {
                                        let more =
                                            match (&interrupted, turn.asked_user.is_some()) {
                                                (None, false) => turn.queued().await?,
                                                _ => None,
                                            };
                                        match more {
                                            Some(text) => {
                                                turn.next_reply();
                                                write(cli.next_input(&text)).await;
                                            }
                                            None => {
                                                close().await;
                                                closed = true;
                                            }
                                        }
                                    }
                                    Next::SessionGone(why) => {
                                        gone = Some(why);
                                        close().await;
                                        closed = true;
                                    }
                                }
                            }
                        }
                    }
                    // The CLI exited.
                    Ok(None) => break,
                    Err(err) if closed => {
                        let error = machines::harness_failed(&err);
                        tracing::info!(session, %error, "a harness ended with an error after its turn");
                        break;
                    }
                    Err(err) => {
                        let said = format!("{label} ended: {}", machines::harness_failed(&err));
                        notice(db, session, said).await?;
                        break;
                    }
                },
                Ok(()) = stop.changed(), if interrupted.is_none() => {
                    if let Some(reason) = stop_asked(&stop) {
                        interrupted = Some((Instant::now(), format!("{}.", reason.stopped())));
                        write(cli.interrupt()).await;
                    }
                }
                () = tokio::time::sleep_until(deadline), if interrupted.is_none() => {
                    let why = format!("The turn reached its time limit; {label} was interrupted.");
                    interrupted = Some((Instant::now(), why));
                    write(cli.interrupt()).await;
                }
                () = grace_over => {
                    // Dropping its response ends it on the machine.
                    drop(streamed);
                    let (_, why) = interrupted.take().expect("set before the grace ran");
                    let said = format!("{why} {label} didn't stop in time, so it was ended.");
                    return notice(db, session, said).await;
                }
            }
            if let Some(most) = env.limits.model_calls
                && turn.stats.model_calls as usize >= most
                && interrupted.is_none()
            {
                let why = format!(
                    "The turn reached its limit of {most} replies; {label} was interrupted."
                );
                interrupted = Some((Instant::now(), why));
                write(cli.interrupt()).await;
            }
        }
        // Only a resumed conversation can be gone, so a new one is started once at most.
        if let Some(why) = gone {
            let mut said = format!("{label} couldn't resume this chat's conversation ({why})");
            if interrupted.is_none() {
                said.push_str(", so it starts a new one: it doesn't remember what came before.");
                notice(db, session, said).await?;
                opening.session = None;
                continue;
            }
            said.push('.');
            notice(db, session, said).await?;
        }
        break;
    }
    if let Some((_, why)) = interrupted {
        notice(db, session, why).await?;
    }
    if let Some((call_id, why)) = turn.asked_user {
        let call = turn.calls.get(&call_id).cloned().unwrap_or(ToolCall {
            id: call_id,
            name: "tool".to_owned(),
            arguments: "{}".to_owned(),
        });
        db.call(move |conn| {
            let tx = conn.transaction()?;
            crate::agents::wait(&tx, session, &call, why)?;
            tx.commit()
        })
        .await?;
    }
    Ok(())
}

/// Director's answer to a CLI's ask: its own now, or a wait for a decision, and why.
enum Answered {
    Now(Decision),
    Waits(crate::agents::Ask),
}

/// What the turn does after an event.
enum Next {
    Go,
    Write(Vec<String>),
    /// The CLI's turn ended: give it what is queued, or close its input.
    TurnEnded,
    /// The conversation it was to resume is gone, as this says: it ended without starting.
    SessionGone(String),
}

struct Turn<'a> {
    chat: &'a std::sync::Arc<Chat>,
    settings: &'a Settings,
    session: i64,
    label: &'static str,
    live: &'a watch::Sender<Live>,
    stats: &'a mut TurnStats,
    /// The calls its replies carried, by id, for their results.
    calls: HashMap<String, ToolCall>,
    /// The call that waits for a decision, and why: its result from the CLI isn't stored, so it
    /// stays unanswered, as any chat's waiting call.
    asked_user: Option<(String, crate::agents::Ask)>,
    /// Its last stored reply, which the turn's tokens go on.
    last_reply: Option<i64>,
    /// The call the user allowed, which it may make again once without review.
    allowed_once: Option<Asked>,
}

impl Turn<'_> {
    /// A new reply in flight, for the live view.
    fn next_reply(&self) {
        self.live.send_replace(Live {
            call: NEXT_CALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ..Live::default()
        });
    }

    async fn handle(&mut self, event: Event, cli: &mut dyn Cli) -> rusqlite::Result<Next> {
        let (db, session) = (&self.chat.db, self.session);
        Ok(match event {
            Event::Write(line) => Next::Write(vec![line]),
            Event::Session(id) => {
                db.call(move |conn| sessions::set_harness_session(conn, session, &id))
                    .await?;
                Next::Go
            }
            Event::SessionGone(why) => Next::SessionGone(why),
            Event::Delta { text, thinking } => {
                self.live.send_modify(|live| {
                    live.text.push_str(&text);
                    live.thinking.push_str(&thinking);
                });
                Next::Go
            }
            Event::Reply {
                text,
                thinking,
                calls,
            } => {
                for call in &calls {
                    self.calls.insert(call.id.clone(), call.clone());
                }
                let completion = Completion {
                    text: (!text.is_empty()).then_some(text),
                    thinking: (!thinking.is_empty()).then_some(thinking),
                    tool_calls: calls,
                    native: None,
                    model: self.settings.model.clone(),
                    cost: Some(UsdNanos::ZERO),
                    prompt_tokens: None,
                    completion_tokens: None,
                    cached_tokens: None,
                    cache_write_tokens: None,
                    finish_reason: FinishReason::Stop,
                    call_ms: None,
                };
                let (team, provider) = (
                    self.settings.team.map(|team| team.id),
                    self.settings.provider.clone(),
                );
                let entry = db
                    .call(move |conn| {
                        let entry = chat_store::insert_assistant(
                            conn,
                            session,
                            team,
                            &provider,
                            None,
                            &completion,
                        )?;
                        sessions::touch(conn, session)?;
                        Ok(entry)
                    })
                    .await?;
                self.stats.count(Some(UsdNanos::ZERO));
                self.last_reply = Some(entry);
                self.live.send_modify(|live| live.entry = Some(entry));
                self.next_reply();
                Next::Go
            }
            Event::Result {
                call_id,
                output,
                is_error,
            } => {
                if self.asked_user.as_ref().map(|(id, _)| id) == Some(&call_id) {
                    return Ok(Next::Go);
                }
                let call = self.calls.get(&call_id).cloned().unwrap_or(ToolCall {
                    id: call_id,
                    name: "tool".to_owned(),
                    arguments: "{}".to_owned(),
                });
                let outcome = Outcome { output, is_error };
                db.call(move |conn| {
                    chat_store::insert_tool_result(conn, session, &call, &outcome, None)
                })
                .await?;
                Next::Go
            }
            Event::Ask(ask) => {
                let decision = match self.decide(&ask).await? {
                    Answered::Now(decision) => decision,
                    Answered::Waits(why) => {
                        self.asked_user = Some((ask.call_id.clone(), why));
                        Decision::Deny {
                            why: WAITING.to_owned(),
                            interrupt: true,
                        }
                    }
                };
                Next::Write(cli.answer(&ask, &decision))
            }
            Event::Usage(Usage {
                prompt,
                completion,
                cached,
            }) => {
                if let Some(entry) = self.last_reply {
                    db.call(move |conn| {
                        chat_store::set_usage(conn, entry, prompt, completion, cached)
                    })
                    .await?;
                }
                Next::Go
            }
            Event::Notice(text) => {
                notice(db, session, text).await?;
                Next::Go
            }
            Event::TurnEnded { error } => {
                if let Some(error) = error {
                    notice(db, session, format!("{}: {error}", self.label)).await?;
                }
                Next::TurnEnded
            }
        })
    }

    /// What is queued for the chat, stored as its messages, as the CLI's next input; `None`
    /// when nothing is, and the turn ends (`chat_store::deliver_or_end`).
    async fn queued(&self) -> rusqlite::Result<Option<String>> {
        let session = self.session;
        let queued = self
            .chat
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let queued = chat_store::queued(&tx, session)?;
                if !chat_store::deliver_or_end(&tx, session)? {
                    tx.commit()?;
                    return Ok(None);
                }
                tx.commit()?;
                let texts: Vec<String> = queued.into_iter().map(|message| message.text).collect();
                Ok(Some(texts.join("\n\n")))
            })
            .await?;
        if queued.is_some() {
            self.chat.summaries_due();
        }
        Ok(queued)
    }

    /// Director's answer to what the CLI asks, as it decides its own tools' calls, or that the
    /// call waits for a decision, and why.
    async fn decide(&mut self, ask: &Ask) -> rusqlite::Result<Answered> {
        let settings = self.settings;
        if self.allowed_once.as_ref() == Some(&ask.asked) {
            self.allowed_once = None;
            return Ok(Answered::Now(Decision::Allow));
        }
        match &ask.asked {
            Asked::Command { command, cwd } => {
                let policy = settings.tools.policy("shell_run");
                if settings.tools.is_hidden("shell") || policy == Policy::Deny {
                    return Ok(Answered::Now(Decision::Deny {
                        why: "Director's settings for this chat deny running commands.".to_owned(),
                        interrupt: false,
                    }));
                }
                // Under Autopilot, a command its policy asks about is the sentinel's to decide.
                let rule = match policy {
                    Policy::Ask if settings.autopilot => {
                        sentinel::asked(Some(sentinel::rule(command)))
                    }
                    Policy::Ask => return Ok(Answered::Waits(crate::agents::Ask::Policy)),
                    _ => sentinel::rule(command),
                };
                let call = ToolCall {
                    id: ask.call_id.clone(),
                    name: "shell_run".to_owned(),
                    arguments: json!({ "command": command, "cwd": cwd }).to_string(),
                };
                self.review(&call, rule).await
            }
            Asked::Files { paths } | Asked::Read { paths } => {
                let (tool, doing) = match &ask.asked {
                    Asked::Read { .. } => ("files_read", "reading"),
                    _ => ("files_write", "changing"),
                };
                let policy = settings.tools.policy(tool);
                if settings.tools.is_hidden("files") || policy == Policy::Deny {
                    return Ok(Answered::Now(Decision::Deny {
                        why: format!("Director's settings for this chat deny {doing} files."),
                        interrupt: false,
                    }));
                }
                let os = settings
                    .machine
                    .as_ref()
                    .map_or("", |machine| machine.os.as_str());
                let asks = paths.is_empty()
                    || paths
                        .iter()
                        .any(|path| harness::outside_or_protected(os, &settings.folders, path));
                // A path outside the folders or protected is the user's alone. Under Autopilot,
                // the sentinel decides the rest, as it would a call of `tool` on those paths.
                Ok(match (policy, asks) {
                    (Policy::Allow, false) => Answered::Now(Decision::Allow),
                    (_, true) => Answered::Waits(crate::agents::Ask::Protected),
                    (_, false) if settings.autopilot => {
                        let call = ToolCall {
                            id: ask.call_id.clone(),
                            name: tool.to_owned(),
                            arguments: json!({ "paths": paths }).to_string(),
                        };
                        return self.review(&call, sentinel::asked(None)).await;
                    }
                    (_, false) => Answered::Waits(crate::agents::Ask::Policy),
                })
            }
        }
    }

    /// The sentinel's review of `call`, what the CLI asks to run, given what its rules make of
    /// it: allowed, it runs; denied, the CLI is told why, and interrupted after
    /// `sentinel::DENIALS_IN_A_ROW` in a row; left to the user, it waits.
    async fn review(
        &mut self,
        call: &ToolCall,
        rule: sentinel::Rule,
    ) -> rusqlite::Result<Answered> {
        let reviewed = self
            .chat
            .env
            .sentinel
            .review(
                &self.chat.db,
                self.session,
                self.settings,
                call,
                rule,
                Vec::new(),
            )
            .await?;
        Ok(match reviewed.verdict {
            Verdict::Allow => {
                self.stats.denials_in_a_row = 0;
                Answered::Now(Decision::Allow)
            }
            Verdict::AskUser => Answered::Waits(crate::agents::Ask::SentinelReferral),
            Verdict::Deny => {
                self.stats.denials_in_a_row += 1;
                Answered::Now(Decision::Deny {
                    why: format!("Director's sentinel denied this: {}", reviewed.reason),
                    interrupt: self.stats.denials_in_a_row >= sentinel::DENIALS_IN_A_ROW,
                })
            }
        })
    }
}

/// What Director tells a harness worker beyond the CLI's own prompt: its job, hired by `parent`;
/// its type's text (`kind`); and `yours`, the account's part of every agent's prompt
/// (`context::SystemParts::yours`).
fn instructions(parent: Option<i64>, kind: Option<&HiredAs>, yours: &str) -> String {
    let hirer = match parent {
        Some(parent) => format!("chat {parent}"),
        None => "the user".to_owned(),
    };
    let mut text = format!(
        "You are a worker that Director hired, from {hirer}, to do the task in your first \
         message. Work in your folders, and finish with a message that reports what you did and \
         what's left: that message is your report. Director decides what you may run; a call it \
         denies says why."
    );
    for more in [kind.map_or("", |kind| kind.prompt.as_str()), yours] {
        if !more.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(more.trim_end());
        }
    }
    text
}

/// `instructions` as Claude Code's appended prompt takes them: on a command line, at most the
/// machine's `MAX_PROMPT_CHARS`, so a longer one (long notes, many machines) is cut, saying so.
fn fit_prompt(instructions: &str) -> String {
    const CUT: &str = "\n[cut: longer than Claude Code's appended prompt can be]";
    if instructions.chars().count() <= MAX_PROMPT_CHARS {
        return instructions.to_owned();
    }
    let keep = MAX_PROMPT_CHARS - CUT.chars().count();
    let end = instructions
        .char_indices()
        .nth(keep)
        .map_or(instructions.len(), |(at, _)| at);
    format!("{}{CUT}", &instructions[..end])
}

/// How the input names `call`, as `asked`. A command's folder is named only when it isn't
/// `working`, the chat's first folder, where the CLI runs: told the folder, Claude Code changes
/// into it first (`cd … && npm test`), and the call no longer matches the one allowed.
fn said(call: &ToolCall, asked: Option<&Asked>, working: &str) -> String {
    match asked {
        Some(Asked::Command { command, cwd }) if !cwd.is_empty() && cwd != working => {
            format!("`{command}` in {cwd}")
        }
        Some(Asked::Command { command, .. }) => format!("`{command}`"),
        Some(Asked::Files { paths }) => format!("the change to {}", paths.join(", ")),
        Some(Asked::Read { paths }) => format!("the read of {}", paths.join(", ")),
        _ => format!("{} {}", call.name, call.arguments),
    }
}

/// What a harness chat's CLI hasn't seen: after its last stored reply, the user's messages and
/// the results Director wrote (a denial by the user or an agent, a "not run"), oldest first, as
/// its next input. A chat on a harness has no branches, so its entries are its one line.
fn unseen(conn: &rusqlite::Connection, session: i64, provider: &str) -> rusqlite::Result<String> {
    let mut parts = Vec::new();
    let mut rows = conn.prepare(
        "SELECT kind, text, tool_name FROM chat_entries
         WHERE session_id = ?1 AND kind IN ('user', 'tool_result')
           AND id > COALESCE((SELECT MAX(id) FROM chat_entries
                              WHERE session_id = ?1 AND kind = 'assistant' AND provider = ?2), 0)
         ORDER BY id",
    )?;
    let mut read = rows.query(rusqlite::params![session, provider])?;
    while let Some(row) = read.next()? {
        let (kind, text, tool): (String, Option<String>, Option<String>) =
            (row.get(0)?, row.get(1)?, row.get(2)?);
        let text = text.unwrap_or_default();
        match kind.as_str() {
            "user" => parts.push(text),
            // Only Director writes these (`DENIED_BY_USER`, `denied`): a CLI's own results never
            // read so.
            _ if text.starts_with("Denied by ") || text.starts_with("not run") => parts.push(
                format!("Your call {} wasn't made: {text}", tool.unwrap_or_default()),
            ),
            _ => {}
        }
    }
    Ok(parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use director_machine::Outcome;
    use director_machine::harness_runs::{ClaudeSession, Launch, MAX_PROMPT_CHARS};
    use serde_json::{Value, json};

    use super::{fit_prompt, instructions, unseen};
    use crate::chat::api::messages::Decision;
    use crate::chat::error::SessionError;
    use crate::chat::test_support::{
        Harness, SESSION, assert_valid, brief_by_hand, harness, harness_with_storage, kinds,
        notice_text, review_reply, screen_reply,
    };
    use crate::chat_completions::{CallOptions, Completion, FinishReason, ToolCall};
    use crate::chat_store::{self, ChatEntry};
    use crate::machines;
    use crate::money::UsdNanos;
    use crate::notes;
    use crate::sentinel;
    use crate::sessions::tests::owner;
    use crate::sessions::{self, SessionUpdate};
    use crate::teams;

    /// Sends `text` to `SESSION` while its turn runs, expecting it queued.
    /// A fake Codex behind `Machines::serve_fake_harness`: it answers the handshake, and in each
    /// turn asks to run `command`, then runs it if accepted, skips it if declined, and stops if
    /// cancelled. What it was sent goes in `heard`.
    fn fake_codex(command: &'static str, heard: Arc<Mutex<Vec<Value>>>) -> machines::FakeCli {
        fake_codex_holding(FakeCall::Command(command), heard, None)
    }

    /// What a fake Codex asks to do in each turn.
    #[derive(Clone, Copy)]
    enum FakeCall {
        Command(&'static str),
        /// A file change that adds this path.
        Change(&'static str),
    }

    /// `fake_codex`, asking for `call`, whose turns, once it is decided, wait for `hold` before
    /// they end, or end interrupted on a `turn/interrupt`.
    fn fake_codex_holding(
        call: FakeCall,
        heard: Arc<Mutex<Vec<Value>>>,
        hold: Option<Arc<tokio::sync::Notify>>,
    ) -> machines::FakeCli {
        Arc::new(move |_launch, mut input, output| {
            let (heard, hold) = (Arc::clone(&heard), hold.clone());
            Box::pin(async move {
                let send = |value: Value| {
                    let _ = output.send(value.to_string());
                };
                let item =
                    |method: &str, item: Value| json!({"method": method, "params": {"item": item}});
                let mut runs = 0;
                while let Some(Some(line)) = input.recv().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    heard.lock().unwrap().push(message.clone());
                    let id = message["id"].clone();
                    match message["method"].as_str() {
                        Some("initialize") => {
                            send(json!({"id": id, "result": {"userAgent": "director/0.153.4"}}));
                        }
                        Some("thread/start" | "thread/resume") => {
                            send(json!({"id": id, "result": {"thread": {"id": "thread-1"}}}));
                        }
                        Some("turn/start") => {
                            runs += 1;
                            let exec = format!("exec-{runs}");
                            send(
                                json!({"id": id, "result": {"turn": {"id": format!("turn-{runs}")}}}),
                            );
                            let (started, asked) = match call {
                                FakeCall::Command(command) => (
                                    json!({"type": "commandExecution", "id": exec,
                                        "command": command, "cwd": "C:\\work", "status": "inProgress"}),
                                    json!({"id": 100 + runs,
                                        "method": "item/commandExecution/requestApproval",
                                        "params": {"itemId": exec, "command": command, "cwd": "C:\\work"}}),
                                ),
                                FakeCall::Change(path) => (
                                    json!({"type": "fileChange", "id": exec, "status": "inProgress",
                                        "changes": [{"path": path, "kind": {"type": "add"}}]}),
                                    json!({"id": 100 + runs, "method": "item/fileChange/requestApproval",
                                        "params": {"itemId": exec}}),
                                ),
                            };
                            send(item("item/started", started.clone()));
                            send(asked);
                            let Some(Some(answer)) = input.recv().await else {
                                return None;
                            };
                            let answer: Value = serde_json::from_str(&answer).unwrap();
                            heard.lock().unwrap().push(answer.clone());
                            let decision =
                                answer["result"]["decision"].as_str().unwrap().to_owned();
                            let mut done = started;
                            let status = if decision == "accept" {
                                "completed"
                            } else {
                                "declined"
                            };
                            done["status"] = json!(status);
                            done["exitCode"] = json!(0);
                            done["aggregatedOutput"] = json!("ran\n");
                            send(item("item/completed", done));
                            if decision != "cancel" {
                                let said = json!({"type": "agentMessage", "id": format!("msg-{runs}"),
                                    "text": format!("{decision}ed")});
                                send(item("item/completed", said));
                            }
                            send(
                                json!({"method": "thread/tokenUsage/updated", "params": {"tokenUsage": {
                                "total": {"inputTokens": 1000 * runs, "outputTokens": 10 * runs,
                                          "cachedInputTokens": 500 * runs}}}}),
                            );
                            let mut interrupted = decision == "cancel";
                            if let Some(hold) = &hold {
                                tokio::select! {
                                    () = hold.notified() => {}
                                    Some(Some(line)) = input.recv() => {
                                        let message: Value = serde_json::from_str(&line).unwrap();
                                        interrupted = message["method"] == "turn/interrupt";
                                        heard.lock().unwrap().push(message);
                                    }
                                }
                            }
                            let status = if interrupted {
                                "interrupted"
                            } else {
                                "completed"
                            };
                            send(
                                json!({"method": "turn/completed", "params": {"turn": {"status": status}}}),
                            );
                        }
                        _ => {}
                    }
                }
                None
            })
        })
    }

    /// A worker on Codex in `C:\work` on machine TOWER, which offers it, with shell_run's policy
    /// `policy`: its session and machine.
    async fn codex_worker(h: &Harness, policy: &'static str) -> (i64, i64) {
        harness_worker(h, "codex", policy).await
    }

    /// A worker on `provider`'s harness in `C:\work` on machine TOWER, which offers it, with
    /// shell_run's policy `policy`: its session and machine.
    async fn harness_worker(
        h: &Harness,
        provider: &'static str,
        policy: &'static str,
    ) -> (i64, i64) {
        let user = h.user;
        let (kind, model) = match provider {
            "codex" => ("codex", "gpt-5.6-luna"),
            _ => ("claude", "haiku"),
        };
        h.db.call(move |conn| {
            let report = format!(
                r#"[{{"kind":"{kind}","version":"1","models":[],"problems":[],"warnings":[]}}]"#
            );
            let machine: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                 VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                rusqlite::params![user.0, report],
                |row| row.get(0),
            )?;
            let session = sessions::create(
                conn,
                owner(conn, user),
                "worker",
                model,
                &Default::default(),
                provider,
                CallOptions::default(),
            )?;
            let policies = format!(r#"{{"shell_run":"{policy}"}}"#);
            conn.execute(
                r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]',
                       tool_policies = ?3 WHERE id = ?1"#,
                rusqlite::params![session.id, machine, policies],
            )?;
            Ok((session.id, machine))
        })
        .await
        .unwrap()
    }

    /// A CLI worker is told its job, then its type's text, then the account's part; Claude Code's
    /// copy is cut to what its command line takes, saying so.
    #[test]
    fn a_cli_worker_is_told_its_job_its_type_and_the_accounts_part_cut_to_fit() {
        let committer = crate::agent_types::from_manual("committer").hired_as();
        let told = instructions(Some(3), Some(&committer), "Yours.\n\n");
        assert!(told.starts_with("You are a worker that Director hired, from chat 3,"));
        assert!(told.ends_with(&format!(
            "says why.\n\n{}\n\nYours.",
            committer.prompt.trim_end()
        )));
        assert!(instructions(None, None, "").ends_with("a call it denies says why."));

        assert_eq!(fit_prompt(&told), told);
        let long = "é".repeat(MAX_PROMPT_CHARS + 1);
        let fitted = fit_prompt(&long);
        assert_eq!(fitted.chars().count(), MAX_PROMPT_CHARS);
        assert!(fitted.ends_with("\n[cut: longer than Claude Code's appended prompt can be]"));
    }

    /// A CLI's next input passes on what Director answered its calls with since its last reply, a
    /// denial (here an agent's) and a "not run", and none of the CLI's own results.
    #[tokio::test]
    async fn a_cli_is_told_the_denials_and_not_runs_since_its_last_reply() {
        let h = harness(vec![]).await;
        let (session, _) = harness_worker(&h, "claude-code", "ask").await;
        let told =
            h.db.call(move |conn| {
                let call = |id: &str, name: &str| ToolCall {
                    id: id.into(),
                    name: name.into(),
                    arguments: "{}".into(),
                };
                let (ran, denied, skipped) =
                    (call("a", "Bash"), call("b", "Edit"), call("c", "Read"));
                let reply = Completion {
                    text: None,
                    thinking: None,
                    tool_calls: vec![ran.clone(), denied.clone(), skipped.clone()],
                    native: None,
                    model: "haiku".into(),
                    cost: None,
                    prompt_tokens: None,
                    completion_tokens: None,
                    cached_tokens: None,
                    cache_write_tokens: None,
                    finish_reason: FinishReason::ToolCalls,
                    call_ms: None,
                };
                chat_store::insert_assistant(conn, session, None, "claude-code", None, &reply)?;
                let denial = "Denied by manager #2 (hired): No. Don't work around this: take \
                              another approach, or say why in your report.";
                for (call, outcome) in [
                    (ran, Outcome::ok("It ran.".to_owned())),
                    (denied, Outcome::error(denial)),
                    (
                        skipped,
                        Outcome::error("not run: an earlier call was denied"),
                    ),
                ] {
                    chat_store::insert_tool_result(conn, session, &call, &outcome, None)?;
                }
                unseen(conn, session, "claude-code")
            })
            .await
            .unwrap();
        assert_eq!(
            told,
            "Your call Edit wasn't made: Denied by manager #2 (hired): No. Don't work around this: \
             take another approach, or say why in your report.\n\nYour call Read wasn't made: not \
             run: an earlier call was denied"
        );
    }

    /// A Claude Code conversation the fake one no longer has.
    const GONE_CONVERSATION: &str = "00000000-0000-4000-8000-000000000000";

    /// A fake Claude Code behind `Machines::serve_fake_harness`, as the recordings show the real
    /// one: on each message it asks to run `command`; allowed, it runs it and reports; denied with
    /// an interrupt, its turn ends as an error, and it exits 1 once its input closes. Resuming
    /// `GONE_CONVERSATION`, it ends at once saying so. Its launches and what it was sent go in
    /// `heard`.
    fn fake_claude(command: &'static str, heard: Arc<Mutex<Vec<Value>>>) -> machines::FakeCli {
        Arc::new(move |launch, mut input, output| {
            let heard = Arc::clone(&heard);
            Box::pin(async move {
                heard
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(&launch).unwrap());
                let send = |value: Value| {
                    let _ = output.send(value.to_string());
                };
                let Launch::Claude { session, .. } = launch else {
                    panic!("{launch:?}")
                };
                let id = match session {
                    ClaudeSession::Resume(id) if id == GONE_CONVERSATION => {
                        send(
                            json!({"type": "result", "subtype": "error_during_execution",
                            "is_error": true, "num_turns": 0,
                            "usage": {"input_tokens": 0, "cache_creation_input_tokens": 0,
                                      "cache_read_input_tokens": 0, "output_tokens": 0},
                            "errors": [format!("No conversation found with session ID: {id}")]}),
                        );
                        return Some("it exited (exit code: 1)".to_owned());
                    }
                    ClaudeSession::New(id) | ClaudeSession::Resume(id) => id,
                };
                let (mut runs, mut failed) = (0, false);
                while let Some(Some(line)) = input.recv().await {
                    let message: Value = serde_json::from_str(&line).unwrap();
                    heard.lock().unwrap().push(message.clone());
                    if message["type"] != "user" {
                        continue;
                    }
                    runs += 1;
                    send(json!({"type": "system", "subtype": "init", "session_id": id}));
                    let call = format!("toolu_{runs}");
                    let bash = json!({"command": command, "description": "Run it"});
                    send(
                        json!({"type": "assistant", "message": {"id": format!("msg_{runs}a"),
                        "content": [{"type": "tool_use", "id": call, "name": "Bash", "input": bash}]}}),
                    );
                    send(
                        json!({"type": "control_request", "request_id": format!("req-{runs}"),
                        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": bash,
                                    "tool_use_id": call}}),
                    );
                    let Some(Some(answer)) = input.recv().await else {
                        return None;
                    };
                    let answer: Value = serde_json::from_str(&answer).unwrap();
                    heard.lock().unwrap().push(answer.clone());
                    let decided = &answer["response"]["response"];
                    let usage = json!({"input_tokens": 10 * runs, "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 1000 * runs, "output_tokens": 5 * runs});
                    let result = |output: &str, is_error: bool| {
                        json!({"type": "user", "message": {"role": "user", "content": [
                            {"type": "tool_result", "tool_use_id": call, "content": output,
                             "is_error": is_error}]}})
                    };
                    failed = decided["interrupt"] == true;
                    if failed {
                        send(result(
                            "The user doesn't want to proceed with this tool use.",
                            true,
                        ));
                        send(
                            json!({"type": "user", "message": {"role": "user", "content": [
                            {"type": "text", "text": "[Request interrupted by user for tool use]"}]}}),
                        );
                        send(
                            json!({"type": "result", "subtype": "error_during_execution",
                            "is_error": true, "errors": ["[ede_diagnostic] stop_reason=tool_use"],
                            "usage": usage}),
                        );
                        continue;
                    }
                    let (output, said) = match decided["behavior"].as_str() {
                        Some("allow") => ("ran".to_owned(), "It ran."),
                        _ => (
                            decided["message"].as_str().unwrap().to_owned(),
                            "It didn't run.",
                        ),
                    };
                    send(result(&output, decided["behavior"] != "allow"));
                    send(
                        json!({"type": "assistant", "message": {"id": format!("msg_{runs}b"),
                        "content": [{"type": "text", "text": said}]}}),
                    );
                    send(
                        json!({"type": "result", "subtype": "success", "is_error": false,
                        "result": said, "usage": usage}),
                    );
                }
                failed.then(|| "it exited (exit code: 1)".to_owned())
            })
        })
    }

    /// A worker on Claude Code: its message starts a new conversation on its machine; a command
    /// its policy asks about waits for the user, with Claude Code denied and interrupted, and its
    /// exit 1 after that adds nothing; allowing it resumes the same conversation, which makes the
    /// call again, once, without review; the turn's tokens go on its last reply.
    #[tokio::test]
    async fn a_claude_code_worker_asks_through_director_and_runs_what_the_user_allows() {
        let h = harness(vec![]).await;
        let (session, machine) = harness_worker(&h, "claude-code", "ask").await;
        // The user's rules, their setup and what their machine is for.
        let user = h.user;
        h.db.call(move |conn| {
            let team = teams::personal(conn, user)?.expect("a personal team").id;
            let by = || crate::wiki::Author::Person(user);
            for (note, text) in [
                (notes::Note::Agents, "Answer briefly."),
                (notes::Note::Environment, "C:\\work holds the app."),
                (notes::Note::Memory, "Not for workers."),
            ] {
                assert!(
                    crate::wiki::write(
                        conn,
                        crate::storage::Limits::DEFAULT,
                        team,
                        &note.path(),
                        Some(text),
                        by(),
                        None
                    )?
                    .is_ok()
                );
            }
            conn.execute("UPDATE machines SET about = 'Builds.'", [])
                .map(|_| ())
        })
        .await
        .unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_claude("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(kinds(&entries), ["user", "assistant"], "{entries:?}");
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls[0].name, "Bash");
        let awaiting = h
            .chat
            .owned(h.user, session)
            .await
            .unwrap()
            .into_session()
            .awaiting_approval;
        assert_eq!(awaiting.as_deref(), Some("toolu_1"));
        let sent = heard.lock().unwrap().clone();
        let conversation = sent[0]["session"]["new"].as_str().unwrap().to_owned();
        assert_eq!(sent[0]["kind"], "claude");
        assert_eq!(sent[0]["model"], "haiku");
        // Its prompt is its job, then what every hire is told of the account.
        let prompt = sent[0]["prompt"].as_str().unwrap();
        for told in [
            "You are a worker that Director hired",
            "<note name=\"agents\" revision=\"1\">\nAnswer briefly.\n</note>",
            "- TOWER (windows; Claude Code): Builds.",
            "<note name=\"environment\" revision=\"1\">\nC:\\work holds the app.\n</note>",
        ] {
            assert!(prompt.contains(told), "{told}\n{prompt}");
        }
        assert!(!prompt.contains("Not for workers."), "{prompt}");
        let message = sent.iter().find(|line| line["type"] == "user").unwrap();
        assert_eq!(message["message"]["content"], "Run the tests.");
        assert_eq!(
            sent.last().unwrap()["response"]["response"],
            json!({"behavior": "deny", "message": "Waiting for the user's approval.",
                   "interrupt": true})
        );

        h.chat
            .decide(
                h.mine(session).await,
                Decision {
                    call_id: "toolu_1".to_owned(),
                    allow: true,
                },
            )
            .await
            .unwrap();
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "assistant",
                "tool_result",
                "assistant"
            ],
            "{entries:?}"
        );
        assert_valid(&entries);
        let sent = heard.lock().unwrap().clone();
        let launches: Vec<&Value> = sent
            .iter()
            .filter(|line| line["kind"] == "claude")
            .collect();
        assert_eq!(launches[1]["session"]["resume"], conversation.as_str());
        let again = sent
            .iter()
            .filter(|line| line["type"] == "user")
            .nth(1)
            .unwrap();
        // Not naming the folder it runs in anyway: told it, Claude Code changes into it first, and
        // the command no longer matches the one allowed.
        assert_eq!(
            again["message"]["content"],
            "Your call waited for a decision. Allowed by the user.\nMake it again now, exactly as \
             it was: `npm test`."
        );
        // Made again once, with no review: the one call the user allowed.
        assert_eq!(
            sent.last().unwrap()["response"]["response"]["behavior"],
            "allow"
        );
        let ChatEntry::Assistant {
            text,
            cost,
            prompt_tokens,
            completion_tokens,
            ..
        } = &entries[5]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("It ran."));
        assert_eq!(*cost, Some(UsdNanos::ZERO));
        // The second process's turn: 10 new and 1000 cached prompt tokens.
        assert_eq!((*prompt_tokens, *completion_tokens), (Some(1010), Some(5)));
    }

    /// A conversation Claude Code no longer has is said so, and the turn starts a new one in its
    /// place, which is kept for the next turn.
    #[tokio::test]
    async fn a_claude_code_conversation_that_is_gone_starts_anew_and_says_so() {
        let h = harness(vec![]).await;
        let (session, machine) = harness_worker(&h, "claude-code", "ask").await;
        h.db.call(move |conn| sessions::set_harness_session(conn, session, GONE_CONVERSATION))
            .await
            .unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_claude("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(
            kinds(&entries),
            ["user", "notice", "assistant"],
            "{entries:?}"
        );
        assert_eq!(
            notice_text(&entries[1]),
            format!(
                "Claude Code couldn't resume this chat's conversation (No conversation found \
                 with session ID: {GONE_CONVERSATION}), so it starts a new one: it doesn't \
                 remember what came before."
            )
        );
        let sent = heard.lock().unwrap().clone();
        let launches: Vec<&Value> = sent
            .iter()
            .filter(|line| line["kind"] == "claude")
            .collect();
        assert_eq!(launches.len(), 2);
        assert_eq!(launches[0]["session"]["resume"], GONE_CONVERSATION);
        let new = launches[1]["session"]["new"].as_str().unwrap().to_owned();
        // The new one's message is the same.
        let message = sent.iter().find(|line| line["type"] == "user").unwrap();
        assert_eq!(message["message"]["content"], "Run the tests.");
        let stored =
            h.db.call(move |conn| sessions::harness_session(conn, session))
                .await
                .unwrap();
        assert_eq!(stored, Some(new));
    }

    /// Waits until the fake CLI has heard Director's answer `decision`, at most 10 s.
    async fn heard_decision(heard: &Mutex<Vec<Value>>, decision: &str) {
        let heard_it = async {
            while !heard
                .lock()
                .unwrap()
                .iter()
                .any(|line| line["result"]["decision"] == decision)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), heard_it)
            .await
            .expect("decided within 10 s");
    }

    /// A command the sentinel denies is declined with its reason, the CLI's turn goes on, and
    /// nothing waits for the user.
    #[tokio::test]
    async fn a_codex_command_the_sentinel_denies_is_declined_and_its_turn_goes_on() {
        let h = harness(vec![]).await;
        let (session, machine) = codex_worker(&h, "allow").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex("rm -rf /", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Clean up.").await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "assistant"],
            "{entries:?}"
        );
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[2]
        else {
            panic!()
        };
        assert_eq!((output.as_str(), *is_error), ("declined", true));
        assert_eq!(
            heard.lock().unwrap().last().unwrap()["result"]["decision"],
            "decline"
        );
        let awaiting = h
            .chat
            .owned(h.user, session)
            .await
            .unwrap()
            .into_session()
            .awaiting_approval;
        assert_eq!(awaiting, None);
    }

    /// Under Autopilot, a command or a change inside the folders that its policy asks about goes
    /// to the reviewer, past the cheap stage, which decides it; a protected name still waits for
    /// the user, unreviewed.
    #[tokio::test]
    async fn under_autopilot_the_sentinel_decides_a_codex_ask() {
        for (call, tool, decision) in [
            (FakeCall::Command("npm test"), Some("shell"), "accept"),
            (
                FakeCall::Change(r"C:\work\notes.md"),
                Some("write_file"),
                "accept",
            ),
            (FakeCall::Change(r"C:\work\.env"), None, "cancel"),
        ] {
            let h = harness(vec![review_reply("allow", "low")]).await;
            let (session, machine) = codex_worker(&h, "ask").await;
            h.db.call(move |conn| {
                conn.execute(
                    r#"UPDATE chat_sessions SET autopilot = 1,
                           tool_policies = '{"shell_run":"ask","files_write":"ask"}'
                       WHERE id = ?1"#,
                    [session],
                )
            })
            .await
            .unwrap();
            let heard = Arc::new(Mutex::new(Vec::new()));
            let machines = Arc::clone(&h.chat.env.machines);
            let cli = fake_codex_holding(call, Arc::clone(&heard), None);
            let _machine =
                tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

            h.say_in(session, "Go.").await;
            let heard = heard.lock().unwrap().last().unwrap()["result"]["decision"].clone();
            assert_eq!(heard, decision, "{tool:?}");
            let seen = h.fake.seen();
            assert_eq!(seen.len(), usize::from(tool.is_some()), "{tool:?}");
            if let Some(tool) = tool {
                assert_eq!(seen[0].body["model"], sentinel::REVIEW_MODEL);
                let input: Value =
                    serde_json::from_str(seen[0].body["messages"][1]["content"].as_str().unwrap())
                        .unwrap();
                assert_eq!(input["tool"], tool);
            }
        }
    }

    /// Where its policy lets a worker change files, a change inside its folders runs; one outside
    /// them, or to a protected name, waits for the user. TOWER runs Windows, so its paths read
    /// by Windows rules on any server.
    #[tokio::test]
    async fn a_codex_change_outside_its_folders_or_to_a_protected_name_waits_for_the_user() {
        for (path, asks) in [
            (r"C:\work\notes.md", false),
            (r"C:\elsewhere\notes.md", true),
            (r"C:\work\.env", true),
        ] {
            let h = harness(vec![]).await;
            let (session, machine) = codex_worker(&h, "allow").await;
            let heard = Arc::new(Mutex::new(Vec::new()));
            let machines = Arc::clone(&h.chat.env.machines);
            let cli = fake_codex_holding(FakeCall::Change(path), Arc::clone(&heard), None);
            let _machine =
                tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

            h.say_in(session, "Write the notes.").await;
            let decision = heard.lock().unwrap().last().unwrap()["result"]["decision"].clone();
            assert_eq!(decision, if asks { "cancel" } else { "accept" }, "{path}");
            let awaiting = h
                .chat
                .owned(h.user, session)
                .await
                .unwrap()
                .into_session()
                .awaiting_approval;
            assert_eq!(awaiting.is_some(), asks, "{path}");
        }
    }

    /// A message sent while Codex works goes in after its turn, in the same process; Stop then
    /// interrupts the next turn, which ends saying so.
    #[tokio::test]
    async fn a_message_sent_meanwhile_reaches_the_same_codex_and_stop_interrupts_it() {
        // The cheap stage passes each command.
        let h = harness(vec![screen_reply(0.0), screen_reply(0.0)]).await;
        let (session, machine) = codex_worker(&h, "allow").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hold = Arc::new(tokio::sync::Notify::new());
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex_holding(
            FakeCall::Command("npm test"),
            Arc::clone(&heard),
            Some(Arc::clone(&hold)),
        );
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        h.chat
            .send(h.user, session, "Run the tests.".into(), None)
            .await
            .unwrap();
        heard_decision(&heard, "accept").await;
        h.chat
            .send(h.user, session, "And the docs.".into(), None)
            .await
            .unwrap();
        hold.notify_one();
        // Its second turn, on the queued message, asks and is allowed; Stop interrupts it.
        let second = async {
            while heard
                .lock()
                .unwrap()
                .iter()
                .filter(|line| line["result"]["decision"] == "accept")
                .count()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), second)
            .await
            .unwrap();
        h.chat.stop(h.mine(session).await).await.unwrap();
        h.chat.wait_for_turn(session).await;

        let heard = heard.lock().unwrap().clone();
        let methods: Vec<&str> = heard
            .iter()
            .filter_map(|line| line["method"].as_str())
            .collect();
        assert_eq!(
            methods
                .iter()
                .filter(|method| **method == "initialize")
                .count(),
            1,
            "{methods:?}"
        );
        let turns: Vec<&Value> = heard
            .iter()
            .filter(|line| line["method"] == "turn/start")
            .collect();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[1]["params"]["input"][0]["text"], "And the docs.");
        assert!(methods.contains(&"turn/interrupt"), "{methods:?}");
        let entries = h.transcript_of(session).await;
        assert_valid(&entries);
        assert_eq!(notice_text(entries.last().unwrap()), "Stopped.");
    }

    /// A worker on Codex: its message starts the CLI on its machine; a command its policy asks
    /// about waits for the user with the CLI told no, and nothing of it stored as run; allowing
    /// it starts a turn that makes it again, once, without review; every reply costs nothing and
    /// the turn's tokens go on its last.
    #[tokio::test]
    async fn a_codex_worker_asks_through_director_and_runs_what_the_user_allows() {
        let h = harness(vec![]).await;
        let user = h.user;
        let session = h
            .db
            .call(move |conn| {
                let report = r#"[{"kind":"codex","version":"0.153.4","models":[],"problems":[],"warnings":[]}]"#;
                let machine: i64 = conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash, harnesses_json)
                     VALUES (?1, 'TOWER', 'windows', 'hash', ?2) RETURNING id",
                    rusqlite::params![user.0, report],
                    |row| row.get(0),
                )?;
                let session = sessions::create(
                    conn,
                    owner(conn, user),
                    "worker",
                    "gpt-5.6-luna",
                    &Default::default(),
                    "codex",
                    CallOptions::default(),
                )?;
                conn.execute(
                    r#"UPDATE chat_sessions SET machine_id = ?2, folders = '["C:\\work"]',
                           tool_policies = '{"shell_run":"ask"}' WHERE id = ?1"#,
                    rusqlite::params![session.id, machine],
                )?;
                Ok((session.id, machine))
            })
            .await
            .unwrap();
        let (session, machine) = session;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex("npm test", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });

        let entries = h.say_in(session, "Run the tests.").await;
        assert_eq!(kinds(&entries), ["user", "assistant"], "{entries:?}");
        let ChatEntry::Assistant { tool_calls, .. } = &entries[1] else {
            panic!()
        };
        assert_eq!(tool_calls[0].name, "shell");
        assert_eq!(tool_calls[0].id, "exec-1");
        let awaiting = h
            .chat
            .owned(user, session)
            .await
            .unwrap()
            .into_session()
            .awaiting_approval;
        assert_eq!(awaiting.as_deref(), Some("exec-1"));
        let sent = heard.lock().unwrap().clone();
        let turn = sent
            .iter()
            .find(|line| line["method"] == "turn/start")
            .unwrap();
        assert_eq!(turn["params"]["input"][0]["text"], "Run the tests.");
        assert_eq!(sent.last().unwrap()["result"]["decision"], "cancel");

        h.chat
            .decide(
                h.chat.owned(user, session).await.unwrap(),
                Decision {
                    call_id: "exec-1".to_owned(),
                    allow: true,
                },
            )
            .await
            .unwrap();
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "assistant",
                "tool_result",
                "assistant"
            ]
        );
        assert_valid(&entries);
        let sent = heard.lock().unwrap().clone();
        let again = sent
            .iter()
            .filter(|line| line["method"] == "turn/start")
            .nth(1)
            .unwrap();
        assert_eq!(
            again["params"]["input"][0]["text"],
            "Your call waited for a decision. Allowed by the user.\nMake it again now, exactly as \
             it was: `npm test`."
        );
        // Made again once, with no review: the one call the user allowed.
        assert_eq!(sent.last().unwrap()["result"]["decision"], "accept");
        let ChatEntry::ToolResult {
            output, is_error, ..
        } = &entries[4]
        else {
            panic!()
        };
        assert_eq!((output.as_str(), *is_error), ("ran\n", false));
        let ChatEntry::Assistant {
            text,
            cost,
            prompt_tokens,
            ..
        } = &entries[5]
        else {
            panic!()
        };
        assert_eq!(text.as_deref(), Some("accepted"));
        assert_eq!(*cost, Some(UsdNanos::ZERO));
        // The second process's own count: its turn's tokens.
        assert_eq!(*prompt_tokens, Some(1000));
        let (provider, on): (String, Option<i64>) =
            h.db.call(move |conn| {
                conn.query_row(
                    "SELECT provider, model_machine_id FROM chat_entries
                     WHERE session_id = ?1 AND kind = 'assistant' ORDER BY id DESC LIMIT 1",
                    [session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        // Its machine is its chat's, which the ledger reads: the column is the `machine`
        // provider's alone.
        assert_eq!((provider.as_str(), on), ("codex", None));

        // Its history is the CLI's: nothing here to compact, show, edit or branch, and it stays
        // on its harness.
        let invalid = |result: Result<(), SessionError>| match result {
            Err(SessionError::Invalid(why)) => why,
            other => panic!("{other:?}"),
        };
        let why = invalid(
            h.chat
                .compact(h.chat.owned(user, session).await.unwrap(), None)
                .await,
        );
        assert!(why.starts_with("Codex keeps its own history"), "{why}");
        invalid(
            h.chat
                .next_request(h.chat.owned(user, session).await.unwrap())
                .await
                .map(|_| ()),
        );
        invalid(
            h.chat
                .send(user, session, "again".into(), Some(1))
                .await
                .map(|_| ()),
        );
        invalid(
            h.chat
                .show_branch(h.chat.owned(user, session).await.unwrap(), 1)
                .await
                .map(|_| ()),
        );
        let elsewhere: SessionUpdate =
            serde_json::from_value(json!({"provider": "openrouter", "model": "vendor/model"}))
                .unwrap();
        let why = invalid(
            h.chat
                .update(h.chat.owned(user, session).await.unwrap(), elsewhere)
                .await
                .map(|_| ()),
        );
        assert!(why.contains("stays on its harness"), "{why}");
    }

    #[tokio::test]
    async fn a_harness_worker_at_its_accounts_storage_limit_never_starts_its_cli() {
        let h = harness_with_storage(vec![], 10_000_000).await;
        let (session, machine) = codex_worker(&h, "allow").await;
        let heard = Arc::new(Mutex::new(Vec::new()));
        let machines = Arc::clone(&h.chat.env.machines);
        let cli = fake_codex("ls", Arc::clone(&heard));
        let _machine = tokio::spawn(async move { machines.serve_fake_harness(machine, cli).await });
        h.fill_storage(10_000_000);

        // An agent's message wakes it, past the check a message from the user gets.
        brief_by_hand(&h, session, SESSION).await;
        h.chat.wait_for_turn(session).await;
        let entries = h.transcript_of(session).await;
        assert_eq!(kinds(&entries), ["user", "notice"]);
        assert!(
            notice_text(&entries[1]).starts_with("Stopped: your chats hold 10.0 MB;"),
            "{entries:?}"
        );
        assert!(heard.lock().unwrap().is_empty(), "the CLI never started");
    }
}
