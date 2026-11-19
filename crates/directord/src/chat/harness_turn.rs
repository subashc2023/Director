//! A turn of a chat whose provider is a harness (`providers::Base::Harness`): Claude Code or Codex
//! running on the chat's machine (plans/subscription-workers.md). It replaces `drive_turn`: it
//! takes the turn's slots, starts the CLI there (`Op::Harness`), sends it what it hasn't seen,
//! stores what it streams as the chat's entries, and decides what it asks the way Director decides
//! its own tools' calls (a command as `shell_run`, a file change as `files_write`). When the user
//! or an agent above must decide, the CLI is told no and its turn ends; allowing the call starts a
//! turn that tells it who allowed it and lets it make that call again, once (`Start::Approved`).
//! Stop interrupts it, then ends it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use director_machine::Outcome;
use director_machine::harness::HarnessKind;
use director_machine::harness_runs::{ClaudeSession, Launch};
use director_machine::protocol::{Answer, Op};
use serde_json::json;
use tokio::sync::watch;

use super::{
    Chat, DENIED_BY_USER, Live, NEXT_CALL, NO_HARNESS_MACHINE, NOT_IN_TEAM, Start, StopReason,
    TurnStats, notice, stop_asked,
};
use crate::chat_completions::{Completion, FinishReason, ToolCall};
use crate::chat_store;
use crate::harness::claude::{self, Claude};
use crate::harness::codex::Codex;
use crate::harness::{self, Ask, Asked, Cli, Decision, Event, Opening, Usage};
use crate::machines;
use crate::money::UsdNanos;
use crate::providers;
use crate::sentinel::{self, Verdict};
use crate::sessions::{self, Settings};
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
    let Chat { db, env, .. } = &**chat;
    let session = stats.session;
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
    let mut opening = Opening {
        folders: settings.folders.clone(),
        model: settings.model.clone(),
        effort: settings
            .options
            .effort
            .map(|effort| effort.as_str().to_owned()),
        instructions: instructions(&settings),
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
    let deadline = tokio::time::Instant::from_std(started + env.limits.time);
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
                    prompt: opening.instructions.clone(),
                };
                (launch, Box::new(Claude::new(opening.clone())))
            }
        };
        let op = Op::Harness {
            folders: settings.folders.clone(),
            launch: Box::new(launch),
        };
        let mut streamed = match env.machines.stream(machine.id, op, env.limits.time).await {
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
            if turn.stats.model_calls as usize >= env.limits.model_calls && interrupted.is_none() {
                let why = format!(
                    "The turn reached its limit of {} replies; {label} was interrupted.",
                    env.limits.model_calls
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
        self.chat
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
            .await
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
                if policy == Policy::Ask {
                    return Ok(Answered::Waits(crate::agents::Ask::Policy));
                }
                let call = ToolCall {
                    id: ask.call_id.clone(),
                    name: "shell_run".to_owned(),
                    arguments: json!({ "command": command, "cwd": cwd }).to_string(),
                };
                let reviewed = self
                    .chat
                    .env
                    .sentinel
                    .review(
                        &self.chat.db,
                        self.session,
                        settings,
                        &call,
                        sentinel::rule(command),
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
                // A path outside the folders or protected is the user's alone.
                Ok(match (policy, asks) {
                    (Policy::Allow, false) => Answered::Now(Decision::Allow),
                    (_, true) => Answered::Waits(crate::agents::Ask::Protected),
                    (_, false) => Answered::Waits(crate::agents::Ask::Policy),
                })
            }
        }
    }
}

/// What Director tells a harness worker beyond the CLI's own prompt.
fn instructions(settings: &Settings) -> String {
    let hirer = match settings.parent {
        Some(parent) => format!("chat {parent}"),
        None => "the user".to_owned(),
    };
    format!(
        "You are a worker that Director hired, from {hirer}, to do the task in your first \
         message. Work in your folders, and finish with a message that reports what you did and \
         what's left: that message is your report. Director decides what you may run; a call it \
         denies says why."
    )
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
/// the results Director wrote (a denial, a "not run"), oldest first, as its next input. A chat on
/// a harness has no branches, so its entries are its one line.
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
            // Only Director writes these: a CLI's own results never read so.
            _ if text == DENIED_BY_USER || text.starts_with("not run") => parts.push(format!(
                "Your call {} wasn't made: {text}",
                tool.unwrap_or_default()
            )),
            _ => {}
        }
    }
    Ok(parts.join("\n\n"))
}
