//! The memory worker's imports (`memory::import`): when no chat is due, it reads the next part of
//! the next Claude Code or Codex transcript with something new on an import's machine, and
//! remembers it as a chat is, the import's chat paying and naming its revisions.

use std::collections::VecDeque;
use std::collections::hash_map::Entry;
use std::time::Duration;

use director_machine::protocol::{Answer, Op};
use director_machine::transcripts::{Kind, TranscriptFile, TranscriptPart};

use super::{
    EXTRACT_EXTRA_CHARS, EXTRACT_OUTPUT_TOKENS, Failed, Held, MERGE_CHARS, MERGE_OUTPUT_TOKENS,
    Pacing, Run, Spent, State, Step,
};
use crate::auth::UserId;
use crate::chat::{Chat, NOT_IN_TEAM};
use crate::chat_store;
use crate::compaction;
use crate::memory::import::{self, Import, MachineSessions};
use crate::memory::transcript::{self, Transcript};
use crate::relay::RelayError;
use crate::sessions;
use crate::teams::{self, Team};

/// How long a machine has to list or read its transcripts.
const MACHINE_WAIT: Duration = Duration::from_secs(60);

/// What a machine's answer about transcripts came to.
enum Asked<T> {
    Got(T),
    /// The machine can't be read now: offline, locked or refusing. The import waits.
    Waits(String),
    /// The transcript can't be read: it's passed over.
    Unreadable(String),
}

impl Chat {
    /// `user`'s machines with the Claude Code and Codex sessions each could import, the new ones
    /// priced on the account's fast tier in `team` (`estimate_tokens`). A machine offline, or
    /// that can't list them, says why.
    pub(in crate::chat) async fn machine_sessions(
        &self,
        user: UserId,
        team: Team,
    ) -> rusqlite::Result<Vec<MachineSessions>> {
        let owned = self
            .db
            .call(move |conn| import::machines(conn, user))
            .await?;
        let fast = self.fast_route(user, team).await?.ok();
        let mut listed = Vec::new();
        for (machine, name) in owned {
            let going = self
                .db
                .call(move |conn| import::going(conn, machine))
                .await?;
            let mut sessions = MachineSessions {
                machine,
                name,
                sessions: 0,
                new: 0,
                estimate: None,
                import: going,
                problem: None,
            };
            let import = Import {
                session: 0,
                user,
                machine,
            };
            let files = match self.listed(&import).await {
                Asked::Got(files) => files,
                Asked::Waits(why) | Asked::Unreadable(why) => {
                    sessions.problem = Some(why);
                    listed.push(sessions);
                    continue;
                }
            };
            let mut new = Vec::new();
            for file in files.iter() {
                let (path, modified) = (file.path.clone(), file.modified);
                let from = self
                    .db
                    .read(move |conn| import::unread_from(conn, machine, &path, modified))
                    .await?;
                if from.is_some() {
                    new.push(file);
                }
            }
            sessions.sessions = u32::try_from(files.len()).unwrap_or(u32::MAX);
            sessions.new = u32::try_from(new.len()).unwrap_or(u32::MAX);
            if let Some((route, model)) = &fast {
                let (prompt, output) = estimate_tokens(&new);
                sessions.estimate = self
                    .inference
                    .worst_case(route, model, prompt, output)
                    .await
                    .ok();
            }
            listed.push(sessions);
        }
        Ok(listed)
    }

    /// Runs the next part of the oldest import going (`import::next`), or says how long to wait.
    pub(super) async fn import_next(
        &self,
        pacing: Pacing,
        state: &mut State,
    ) -> rusqlite::Result<Step> {
        let skip: Vec<i64> = state.skipped.keys().copied().collect();
        let next = self.db.call(move |conn| import::next(conn, &skip)).await?;
        let Some(import) = next else {
            return Ok(Step::Idle(pacing.idle));
        };
        let session = import.session;
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, session))
            .await?;
        let Some(team) = settings.team else {
            return self.import_waits(session, NOT_IN_TEAM, pacing).await;
        };
        let (route, model) = match self.fast_route(import.user, team).await? {
            Ok(fast) => fast,
            Err(why) => return self.import_waits(session, &why, pacing).await,
        };
        if let Entry::Vacant(listed) = state.listed.entry(session) {
            match self.listed(&import).await {
                Asked::Got(files) => {
                    listed.insert(files.into_iter().rev().collect());
                }
                Asked::Waits(why) | Asked::Unreadable(why) => {
                    return self.import_waits(session, &why, pacing).await;
                }
            }
        }
        let Some((file, from)) = self.next_unread(&import, state).await? else {
            state.listed.remove(&session);
            self.db
                .call(move |conn| {
                    import::end(conn, session)?;
                    chat_store::insert_notice(conn, session, "Every session is read.")
                })
                .await?;
            return Ok(Step::Stored);
        };
        let (machine, path) = (import.machine, file.path.clone());
        let part = match self.read_part(machine, &path, from).await {
            Asked::Got(part) => part,
            Asked::Waits(why) => return self.import_waits(session, &why, pacing).await,
            Asked::Unreadable(why) => {
                state.listed.get_mut(&session).map(VecDeque::pop_front);
                let modified = file.modified;
                let notice = format!("Passed over {}: {why}", named(&file));
                self.db
                    .call(move |conn| {
                        import::store_read(conn, machine, &path, from, Some(modified))?;
                        chat_store::insert_notice(conn, session, &notice)
                    })
                    .await?;
                return Ok(Step::Stored);
            }
        };
        let finished = part.done.then_some(file.modified);
        let next = part.next;
        if finished.is_some() {
            state.listed.get_mut(&session).map(VecDeque::pop_front);
        }
        let read = Transcript {
            title: named(&file),
            head: 0,
            parts: transcript::machine_parts(&part.said),
        };
        let user = import.user;
        let personal = self
            .db
            .call(move |conn| Ok(teams::personal(conn, user)?.map(|team| team.id)))
            .await?;
        let (Some(personal), false) = (personal, read.parts.is_empty()) else {
            // Nothing the user said: read past it.
            self.db
                .call(move |conn| import::store_read(conn, machine, &path, next, finished))
                .await?;
            return Ok(Step::Stored);
        };
        match self.hold_run(session, (&route, &model), &read).await? {
            Held::Yes => {}
            Held::Busy => {
                state.listed.remove(&session);
                return Ok(Step::Skipped);
            }
            Held::No(why) => {
                state.listed.remove(&session);
                return self.import_waits(session, &why, pacing).await;
            }
        }
        let effort = self.inference.lowest_effort(&route, &model).await;
        let run = Run {
            session,
            route,
            model,
            personal,
            effort,
        };
        let mut spent = Spent::default();
        let result = self.run(&run, &read, pacing, &mut spent).await?;
        let call_id = format!("memory-import-{machine}-{from}");
        let (step, notice) = match result {
            Ok(()) => {
                state.backoff = None;
                let notice = finished.map(|_| format!("Read {}.", named(&file)));
                let store = move |conn: &rusqlite::Connection| {
                    import::store_read(conn, machine, &path, next, finished)?;
                    import::clear(conn, session)
                };
                self.end_run(&run, call_id, &spent, store).await?;
                (Step::Stored, notice)
            }
            Err(Failed::Error(error)) => {
                state.backoff = None;
                state.listed.remove(&session);
                tracing::warn!(session, %error, "a memory import's run failed");
                let retry = pacing.retry.as_secs();
                let store = move |conn: &rusqlite::Connection| {
                    import::wait(conn, session, &error, retry).map(drop)
                };
                self.end_run(&run, call_id, &spent, store).await?;
                (Step::Stored, None)
            }
            Err(Failed::Pause(asked)) => {
                state.listed.remove(&session);
                let wait = state
                    .backoff
                    .map_or(pacing.first_backoff, |last| last * 2)
                    .min(pacing.max_backoff);
                state.backoff = Some(wait);
                let asked = asked.map_or(wait, |asked| asked.min(pacing.max_backoff));
                self.end_run(&run, call_id, &spent, |_| Ok(())).await?;
                (Step::Backoff(wait.max(asked)), None)
            }
        };
        if let Some(notice) = notice {
            self.db
                .call(move |conn| chat_store::insert_notice(conn, session, &notice))
                .await?;
        }
        Ok(step)
    }

    /// The transcripts on `import`'s machine, the most recently changed first, or why not.
    async fn listed(&self, import: &Import) -> Asked<Vec<TranscriptFile>> {
        let asked = self
            .env
            .machines
            .ask(Some(import.machine), Op::Transcripts, MACHINE_WAIT)
            .await;
        match asked {
            Ok(Answer::Transcripts(Ok(files))) => Asked::Got(files),
            Ok(answer) => Asked::Waits(refused(answer)),
            Err(err) => Asked::Waits(unanswered(&err).to_owned()),
        }
    }

    /// The first of `import`'s transcripts still to look at with something not read, and the
    /// line to read it from; those read already are dropped from the list.
    async fn next_unread(
        &self,
        import: &Import,
        state: &mut State,
    ) -> rusqlite::Result<Option<(TranscriptFile, u64)>> {
        let machine = import.machine;
        while let Some(file) = state
            .listed
            .get(&import.session)
            .and_then(|files| files.front().cloned())
        {
            let (path, modified) = (file.path.clone(), file.modified);
            let from = self
                .db
                .read(move |conn| import::unread_from(conn, machine, &path, modified))
                .await?;
            match from {
                Some(from) => return Ok(Some((file, from))),
                None => {
                    state
                        .listed
                        .get_mut(&import.session)
                        .map(VecDeque::pop_front);
                }
            }
        }
        Ok(None)
    }

    /// Transcript `path` on `machine` from line `from`.
    async fn read_part(&self, machine: i64, path: &str, from: u64) -> Asked<TranscriptPart> {
        let op = Op::ReadTranscript {
            path: path.to_owned(),
            from,
        };
        match self.env.machines.ask(Some(machine), op, MACHINE_WAIT).await {
            Ok(Answer::Transcript(Ok(part))) => Asked::Got(part),
            Ok(Answer::Transcript(Err(why))) => Asked::Unreadable(why),
            Ok(answer) => Asked::Waits(refused(answer)),
            Err(err) => Asked::Waits(unanswered(&err).to_owned()),
        }
    }

    /// Import `session` waits, for `why`; the chat is told when that's news.
    async fn import_waits(
        &self,
        session: i64,
        why: &str,
        pacing: Pacing,
    ) -> rusqlite::Result<Step> {
        let (why, retry) = (why.to_owned(), pacing.retry.as_secs());
        self.db
            .call(move |conn| {
                if import::wait(conn, session, &why, retry)? {
                    chat_store::insert_notice(conn, session, &format!("Waiting: {why}"))?;
                }
                Ok(())
            })
            .await?;
        Ok(Step::Stored)
    }
}

/// About how many tokens reading `files` sends and gets back on the fast tier: what's said is
/// about a fiftieth of a transcript (`plans/memory-from-chats.md`), read in parts, each part's
/// extract followed by a few merges.
pub(in crate::chat) fn estimate_tokens(files: &[&TranscriptFile]) -> (u32, u32) {
    const SAID_SHARE: u64 = 50;
    const MERGES_A_PART: u32 = 4;
    let (mut said, mut parts) = (0u32, 0u32);
    for file in files {
        let chars = usize::try_from(file.bytes / SAID_SHARE).unwrap_or(usize::MAX);
        let tokens = compaction::tokens(chars);
        said = said.saturating_add(tokens);
        parts = parts.saturating_add(tokens.div_ceil(transcript::PART_TOKENS).max(1));
    }
    let per_part = compaction::tokens(EXTRACT_EXTRA_CHARS)
        .saturating_add(MERGES_A_PART.saturating_mul(compaction::tokens(MERGE_CHARS)));
    let output = EXTRACT_OUTPUT_TOKENS.saturating_add(MERGES_A_PART * MERGE_OUTPUT_TOKENS);
    (
        said.saturating_add(parts.saturating_mul(per_part)),
        parts.saturating_mul(output),
    )
}

/// Why a machine gave no answer, for the import's notice.
fn unanswered(err: &RelayError) -> &'static str {
    match err {
        RelayError::Offline => "the machine is offline",
        RelayError::Busy => "the machine is busy",
        RelayError::NoAnswer => "the machine didn't answer in time",
    }
}

/// Why a machine's answer isn't the list or part asked for.
fn refused(answer: Answer) -> String {
    match answer {
        Answer::Refused(why) | Answer::Transcripts(Err(why)) => why,
        Answer::NeedsUnlock => "the machine is locked".to_owned(),
        _ => "the machine's answer was something else".to_owned(),
    }
}

/// A transcript as notices and the extract call name it: its program, folder and first line.
fn named(file: &TranscriptFile) -> String {
    let program = match file.kind {
        Kind::ClaudeCode => "Claude Code",
        Kind::Codex => "Codex",
    };
    match file.title.is_empty() {
        true => format!("a {program} session in {}", file.folder),
        false => format!(
            "a {program} session in {} (\"{}\")",
            file.folder, file.title
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::{Method, StatusCode};
    use director_machine::folders::Roots;
    use director_machine::protocol::Shared;
    use director_machine::transcripts::Said;
    use serde_json::{Value, json};

    use super::*;
    use crate::chat::test_support::{Harness, app, call, priced_harness, prices_of, text_reply};
    use crate::chat_completions::fake::Reply;
    use crate::machines::StandIn;

    /// No waiting: what is due runs at once.
    const QUICK: Pacing = Pacing {
        quiet: Duration::ZERO,
        idle: Duration::from_secs(60),
        retry: Duration::from_secs(600),
        first_backoff: Duration::from_secs(60),
        max_backoff: Duration::from_secs(3600),
        skip: Duration::from_secs(3600),
        call_limit: Duration::from_secs(10),
    };

    const FACTS: &str = r#"{"facts": [{"page": "projects/w", "fact": "The build needs Rust 1.90.", "date": "2026-11-20"}]}"#;
    const PAGE: &str = "# W: the project in /w\n- The build needs Rust 1.90. (2026-11-20)";
    const PATH: &str = "/home/a/.claude/projects/-w/a.jsonl";

    /// A harness whose account's fast tier is `vendor/fast`, scripted with `script`.
    async fn fast(script: Vec<Reply>) -> Harness {
        let h = priced_harness(prices_of(&["vendor/model", "vendor/fast"]), script).await;
        let user = h.user;
        h.db.call(move |conn| {
            let tiers = json!({ "fast": { "provider": "openrouter", "model": "vendor/fast" } });
            conn.execute(
                "INSERT INTO model_tiers (user_id, tiers) VALUES (?1, ?2)",
                rusqlite::params![user.0, tiers.to_string()],
            )
            .map(drop)
        })
        .await
        .unwrap();
        h
    }

    /// The user's machine Laptop, made with id `id`, online with `answers` standing in for its
    /// transcripts when `online`.
    async fn laptop(h: &Harness, online: bool, answers: StandIn) -> i64 {
        let user = h.user;
        let laptop =
            h.db.call(move |conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', 'h') RETURNING id",
                    [user.0],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        if !online {
            return laptop;
        }
        let data = h.files.path().join("laptop-data");
        std::fs::create_dir_all(&data).unwrap();
        let shared = Shared::new(dunce::canonicalize(&data).unwrap(), Roots::All);
        let machines = Arc::clone(&h.chat.env.machines);
        tokio::spawn({
            let machines = Arc::clone(&machines);
            async move {
                machines
                    .serve_in_process(laptop, shared, None, Some(answers))
                    .await;
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !machines.is_online(laptop) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the laptop comes online");
        laptop
    }

    /// One Claude Code transcript, `PATH`, last changed at `modified`, whose lines from 0 are
    /// the user's request and the reply.
    fn one_transcript(modified: u64) -> StandIn {
        Arc::new(move |op| match op {
            Op::Transcripts => Ok(Box::pin(async move {
                Answer::Transcripts(Ok(vec![TranscriptFile {
                    kind: Kind::ClaudeCode,
                    path: PATH.to_owned(),
                    bytes: 2_000,
                    modified,
                    folder: "/w".to_owned(),
                    title: "Fix the build".to_owned(),
                }]))
            })),
            Op::ReadTranscript { from, .. } => Ok(Box::pin(async move {
                let said = [
                    (true, "Fix the build. It needs Rust 1.90 now."),
                    (false, "Done.\n[Bash cargo build]"),
                ];
                Answer::Transcript(Ok(TranscriptPart {
                    said: said
                        .iter()
                        .skip(usize::try_from(from).unwrap())
                        .map(|(user, text)| Said {
                            at: "2026-11-20T10:00:00Z".to_owned(),
                            user: *user,
                            text: (*text).to_owned(),
                        })
                        .collect(),
                    next: 2,
                    done: true,
                }))
            })),
            other => Err(other),
        })
    }

    async fn step(h: &Harness, state: &mut State) -> Step {
        h.chat.remember_next(QUICK, state).await.unwrap()
    }

    fn notices(h: &Harness, session: i64) -> Vec<String> {
        h.db.call_now(move |conn| {
            conn.prepare(
                "SELECT text FROM chat_entries WHERE session_id = ?1 AND kind = 'notice' ORDER BY id",
            )?
            .query_map([session], |row| row.get(0))?
            .collect()
        })
        .unwrap()
    }

    /// An import the user starts reads each transcript with something new, remembers it with
    /// the import's chat as the revision's and the spend's, says so in notices, and ends; Settings
    /// then lists nothing new. Its start is refused without a budget, for a machine that isn't
    /// the account's, and while one is going.
    #[tokio::test]
    async fn an_import_remembers_each_new_transcript_as_its_chat_and_ends() {
        let h = fast(vec![text_reply(FACTS), text_reply(PAGE)]).await;
        let laptop = laptop(&h, true, one_transcript(100)).await;
        let app = app(&h);
        let (_, listed) = call(&app, Method::GET, "/memory/machines", None).await;
        assert_eq!(
            (
                &listed[0]["name"],
                &listed[0]["sessions"],
                &listed[0]["new"]
            ),
            (&json!("Laptop"), &json!(1), &json!(1))
        );
        assert!(listed[0]["estimate"].as_i64().unwrap() > 0, "{listed}");
        for (body, status) in [
            (
                json!({ "machine": laptop, "budget": 0 }),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({ "machine": laptop + 1, "budget": 1_000_000_000 }),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (got, reply) = call(&app, Method::POST, "/memory/imports", Some(body)).await;
            assert_eq!(got, status, "{reply}");
        }
        let body = json!({ "machine": laptop, "budget": 1_000_000_000 });
        let (status, made) = call(&app, Method::POST, "/memory/imports", Some(body.clone())).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let import = made["session"].as_i64().unwrap();
        let (status, _) = call(&app, Method::POST, "/memory/imports", Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT);

        let mut state = State::default();
        assert_eq!(step(&h, &mut state).await, Step::Stored);
        assert_eq!(
            step(&h, &mut state).await,
            Step::Stored,
            "every one read: it ends"
        );
        assert_eq!(step(&h, &mut state).await, Step::Idle(QUICK.idle));
        let (text, authors, spend, read): (String, Vec<i64>, Vec<String>, (i64, i64)) =
            h.db.call_now(|conn| {
                Ok((
                    conn.query_row(
                        "SELECT text FROM wiki_pages WHERE path = 'notes/memory/projects/w'",
                        [],
                        |row| row.get(0),
                    )?,
                    conn.prepare("SELECT session_id FROM wiki_revisions")?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?,
                    conn.prepare("SELECT session_id || ':' || call_id FROM tool_spend")?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?,
                    conn.query_row(
                        "SELECT next_line, modified FROM memory_transcripts",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?,
                ))
            })
            .unwrap();
        assert_eq!(text, PAGE);
        assert_eq!(authors, [import]);
        assert_eq!(spend, [format!("{import}:memory-import-{laptop}-0")]);
        assert_eq!(read, (2, 100));
        let told = notices(&h, import);
        assert_eq!(told.len(), 3, "{told:?}");
        assert_eq!(
            told[1],
            "Read a Claude Code session in /w (\"Fix the build\")."
        );
        assert_eq!(told[2], "Every session is read.");
        let (_, listed) = call(&app, Method::GET, "/memory/machines", None).await;
        assert_eq!(
            (&listed[0]["new"], &listed[0]["import"]),
            (&json!(0), &Value::Null)
        );
        // The import's chat is never remembered itself.
        let due =
            h.db.call_now(|conn| crate::memory::next_due(conn, Duration::ZERO, &[]))
                .unwrap();
        assert_eq!(due, None);
    }

    /// An import from a machine that's offline waits, and its chat is told once.
    #[tokio::test]
    async fn an_import_from_a_machine_offline_waits_and_says_so_once() {
        let h = fast(Vec::new()).await;
        let laptop = laptop(&h, false, one_transcript(100)).await;
        let body = json!({ "machine": laptop, "budget": 1_000_000_000 });
        let (_, made) = call(&app(&h), Method::POST, "/memory/imports", Some(body)).await;
        let import = made["session"].as_i64().unwrap();
        let mut state = State::default();
        assert_eq!(step(&h, &mut state).await, Step::Stored);
        assert_eq!(
            step(&h, &mut state).await,
            Step::Idle(QUICK.idle),
            "it waits"
        );
        h.db.call_now(|conn| {
            conn.execute("UPDATE memory_imports SET retry_at = NULL", [])
                .map(drop)
        })
        .unwrap();
        assert_eq!(step(&h, &mut state).await, Step::Stored);
        assert_eq!(
            notices(&h, import)[1..],
            ["Waiting: the machine is offline".to_owned()]
        );
        let (_, listed) = call(&app(&h), Method::GET, "/memory/machines", None).await;
        assert_eq!(
            (&listed[0]["problem"], &listed[0]["import"]),
            (&json!("the machine is offline"), &json!(import))
        );
    }
}
