//! What the user does to a chat's transcript: send, take back a queued message, decide a call, run
//! a denied call anyway, compact by hand, show another branch.

use std::sync::Arc;

use director_machine::Outcome;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::chat::calls::tool_calls::{denied, on_harness};
use crate::chat::engine::turn::Allowed;
use crate::chat::engine::turn_call::callable;
use crate::chat::engine::turns::Start;
use crate::chat::error::{SessionError, check_text, no_such_message};
use crate::chat::owned::{Mine, Readable};
use crate::chat::{Chat, DENIED_BY_USER};
use crate::chat_store::{self, ChatEntry, TurnKind};
use crate::compaction;
use crate::files::{self, Attach, FileInfo, NewFile, NewStored, Reads};
use crate::providers;
use crate::sentinel;
use crate::sessions::{self, QueuedMessage, SessionState};

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct NewChatMessage {
    /// At most 20,000 characters, not blank unless the message has files. Stored as written.
    pub text: String,
    /// Store it as a new version of this user message (an edit, or a retry with the same text)
    /// instead of after the last entry: the conversation continues from it on a new branch, and
    /// the message's other versions keep theirs.
    pub version_of: Option<i64>,
    /// Images, PDFs and text files to attach (`files::check`): with `keep`, at most 10, and at
    /// most 25 MB together. Not in a Claude Code or Codex chat.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<NewFile>>")]
    pub files: Vec<NewFile>,
    /// Files of this chat (`FileInfo::id`) to attach again, ahead of `files`: a retry's keeps
    /// all of its message's, an edit's some.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<i64>>")]
    pub keep: Vec<i64>,
}

/// A message as the user sends it (`Chat::send_message`): `NewChatMessage`'s fields.
pub struct Outgoing {
    pub text: String,
    pub version_of: Option<i64>,
    pub files: Vec<NewFile>,
    pub keep: Vec<i64>,
}

/// A message's files checked (`Chat::attach`), not yet in the store (`Chat::store`).
#[derive(Default)]
pub(super) struct Attaching {
    keep: Vec<i64>,
    new: Vec<files::Checked>,
}

impl Attaching {
    /// The first new file's name, as it's stored.
    pub(super) fn first_name(&self) -> Option<&str> {
        self.new.first().map(|file| file.name.as_str())
    }
}

/// A message's files on their way to being stored with it (`Chat::send_message`).
enum Files {
    Checked(Attaching),
    /// In the store already: a message that found no turn to queue for after all.
    Stored(Vec<Attach>),
}

/// Which branch to show: the one through `entry_id`, one of a user message's `versions`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct ShowBranch {
    pub entry_id: i64,
}

/// Run anyway on a tool call the sentinel's reviewer denied.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct RunAnyway {
    /// The denied call, on the branch on screen.
    pub call_id: String,
}

/// Compact the conversation now (`POST /api/sessions/:id/compact`).
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct CompactRequest {
    /// What the summary should keep, at most 2,000 characters. Blank is none.
    #[serde(default)]
    pub focus: Option<String>,
}

/// The user's answer to a tool call that waits for approval.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// The session's `awaiting_approval`.
    pub call_id: String,
    /// Run the call and carry on (true), or answer it with an error (false): a hire's turn goes
    /// on from it, and the user's own chat's ends.
    pub allow: bool,
}

/// What `POST /api/sessions/:id/messages` did with a message.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SendReply {
    /// Stored, and a turn started on it. Boxed: an entry is much bigger than a queued message.
    Started { entry: Box<ChatEntry> },
    /// A turn is running: queued for it, and stored at its next step (`SessionState::queued`).
    Queued { message: QueuedMessage },
}

impl Chat {
    /// `send_message` without files, as most tests send.
    #[cfg(test)]
    pub async fn send(
        self: &Arc<Self>,
        user: crate::auth::UserId,
        id: i64,
        text: String,
        version_of: Option<i64>,
    ) -> Result<SendReply, SessionError> {
        let message = Outgoing {
            text,
            version_of,
            files: Vec::new(),
            keep: Vec::new(),
        };
        self.send_message(self.owned(user, id).await?, message)
            .await
    }

    /// Stores the user's message in the session, with its files (`attach`: checked and put in the
    /// store first), and starts a turn on it; returns the stored entry without waiting for the
    /// turn. An interrupted earlier turn is repaired first, and messages queued for a turn that
    /// ended without taking them are stored ahead of it. While a turn runs that takes messages,
    /// the message is queued for it instead (`chat_store::queue`). With `version_of` (a user
    /// message of the session), the message is a new version of that one, and the turn continues
    /// the conversation from there (`chat_store::begin_message_turn`); an edit is never queued,
    /// since it forks what a running turn works on.
    pub async fn send_message(
        self: &Arc<Self>,
        mine: Mine,
        message: Outgoing,
    ) -> Result<SendReply, SessionError> {
        let Outgoing {
            text,
            version_of,
            files,
            keep,
        } = message;
        let id = mine.id();
        let session = mine.into_session();
        check_text(&text, !files.is_empty() || !keep.is_empty())?;
        if version_of.is_some() {
            on_harness(&session.provider, "editing or retrying an earlier message")?;
        }
        // Before queueing, which `check_ready` comes after: a queued message is stored too.
        self.check_storage(id).await?;
        let reads = match files.is_empty() {
            true => Reads::default(),
            false => self.session_reads(id).await?,
        };
        let attaching = self
            .attach((Some(id), &session.provider), reads, files, keep)
            .await?;
        let (text, files) = match version_of {
            // Only while this process runs a turn there: a session still marked as running one
            // after a crash, or after its end couldn't be stored, starts a turn as usual.
            None if self.lock().is_busy(id) => {
                let attach = self.store(attaching).await?;
                let queued = self
                    .db
                    .call(move |conn| {
                        let tx = conn.transaction()?;
                        let queued = chat_store::queue(&tx, id, &text, &attach)?;
                        if queued.is_some() {
                            sessions::attended(&tx, id)?;
                        }
                        tx.commit()?;
                        Ok(queued.ok_or((text, attach)))
                    })
                    .await?;
                match queued {
                    Ok(message) => return Ok(SendReply::Queued { message }),
                    // The turn ended meanwhile: the message starts one, its files already stored.
                    Err((text, attach)) => (text, Files::Stored(attach)),
                }
            }
            _ => (text, Files::Checked(attaching)),
        };
        if let Some(entry) = version_of {
            // Entries are never deleted, so this stays true until the insert below.
            let exists = self
                .db
                .call(move |conn| chat_store::is_user_entry(conn, id, entry))
                .await?;
            if !exists {
                return Err(no_such_message(entry));
            }
        }
        self.check_ready(id, &session.provider).await?;
        self.check_unlocked(session.machine_id)?;

        let reservation = self.reserve(id)?;
        let (context, read) = match version_of {
            // A version starts a branch, which may have no system entry yet: a checkpoint that
            // `message_context` can't see from the branch on screen.
            Some(_) => {
                let (context, unread) = self.session_context(id).await?;
                (context, chat_store::Read::All { unread })
            }
            None => self.message_context(id).await?,
        };
        // Past every check that refuses a message, so a refused one leaves no file behind.
        let attach = match files {
            Files::Checked(attaching) => self.store(attaching).await?,
            Files::Stored(attach) => attach,
        };
        let entry = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                chat_store::repair(&tx, id)?;
                if version_of.is_none() {
                    chat_store::deliver_queued(&tx, id)?;
                }
                let entry = chat_store::begin_message_turn(
                    &tx,
                    id,
                    (&text, &attach),
                    version_of,
                    context,
                    read,
                )?;
                tx.commit()?;
                Ok(entry)
            })
            .await?;
        self.summaries_due();
        self.launch(reservation, id, Start::Message);
        Ok(SendReply::Started {
            entry: Box::new(entry),
        })
    }

    /// A message's files checked, nothing stored yet (`store` does that once nothing else can
    /// refuse the message): `keep`, files of session `id` attached again, then `files`. `id` is
    /// `None` for a new chat's first message, which keeps none. Refused in a Claude Code or Codex
    /// chat (`provider`), past `files::MAX_FILES` or `files::MAX_MESSAGE_BYTES` together, for a
    /// file `files::check_all` refuses or of a kind the chat's model is known not to read
    /// (`reads`), and for a kept id that isn't the session's.
    pub(super) async fn attach(
        &self,
        (id, provider): (Option<i64>, &str),
        reads: Reads,
        files: Vec<NewFile>,
        keep: Vec<i64>,
    ) -> Result<Attaching, SessionError> {
        if files.is_empty() && keep.is_empty() {
            return Ok(Attaching::default());
        }
        if providers::harness_of(provider).is_some() {
            return Err(SessionError::Invalid(
                "Claude Code and Codex chats take text only".to_owned(),
            ));
        }
        if files.len() + keep.len() > files::MAX_FILES {
            return Err(SessionError::Invalid(format!(
                "at most {} files a message",
                files::MAX_FILES
            )));
        }
        // Decoding and scanning up to 25 MB takes too long for the runtime's threads.
        let checked = tokio::task::spawn_blocking(move || files::check_all(files))
            .await
            .expect("checking files never panics")
            .map_err(SessionError::Invalid)?;
        if let Some((file, why)) = checked
            .iter()
            .find_map(|file| Some((file, reads.refusal(file.kind)?)))
        {
            return Err(SessionError::Invalid(format!("{}: {why}", file.name)));
        }
        if !keep.is_empty() {
            let Some(id) = id else {
                return Err(SessionError::NoSuchFile);
            };
            let ids = keep.clone();
            let kept = self
                .db
                .call(move |conn| chat_store::kept_bytes(conn, id, &ids))
                .await?
                .ok_or(SessionError::NoSuchFile)?;
            let new: usize = checked.iter().map(|file| file.bytes.len()).sum();
            if kept + new as u64 > files::MAX_MESSAGE_BYTES as u64 {
                return Err(SessionError::Invalid("over 25 MB together".to_owned()));
            }
        }
        Ok(Attaching { keep, new: checked })
    }

    /// `attaching`'s files as its message is stored with them: the kept ones, then the new ones
    /// put in the store. A file put here whose message then isn't stored (the database refused
    /// it) goes at the next start (`FileStore::sweep`).
    pub(super) async fn store(&self, attaching: Attaching) -> Result<Vec<Attach>, SessionError> {
        let Attaching { keep, new: checked } = attaching;
        let mut attach: Vec<Attach> = keep.into_iter().map(Attach::Again).collect();
        if checked.is_empty() {
            return Ok(attach);
        }
        let store = Arc::clone(&self.files);
        let new = tokio::task::spawn_blocking(move || {
            checked
                .into_iter()
                .map(|file| {
                    let sha256 = store.put(&file.bytes)?;
                    Ok(Attach::New(NewStored {
                        tokens: files::estimate_tokens(file.kind, &file.bytes),
                        bytes: file.bytes.len() as u64,
                        name: file.name,
                        kind: file.kind,
                        sha256,
                    }))
                })
                .collect::<std::io::Result<Vec<_>>>()
        })
        .await
        .expect("storing files never panics")
        .map_err(|err| SessionError::FileStore(format!("storing a file failed: {err}")))?;
        attach.extend(new);
        Ok(attach)
    }

    /// What session `id`'s model reads (`Inference::reads`); `Reads::default()`, which refuses
    /// nothing, when its calls can't be made now (sending says why).
    pub(super) async fn session_reads(&self, id: i64) -> Result<Reads, SessionError> {
        let settings = self
            .db
            .call(move |conn| sessions::settings(conn, id))
            .await?;
        Ok(match callable(&settings) {
            Ok(route) => self.inference.reads(&route, &settings.model).await,
            Err(_) => Reads::default(),
        })
    }

    /// File `file` of session `id` and its bytes (`GET /api/sessions/:id/files/:file`).
    /// `NoSuchFile` when it isn't that session's; `FileStore` when its bytes can't be read.
    pub async fn file(
        &self,
        chat: Readable,
        file: i64,
    ) -> Result<(FileInfo, Arc<[u8]>), SessionError> {
        let id = chat.id();
        let found = self
            .db
            .call(move |conn| chat_store::file(conn, id, file))
            .await?;
        let Some((info, sha256)) = found else {
            return Err(SessionError::NoSuchFile);
        };
        let store = Arc::clone(&self.files);
        let bytes = info.bytes;
        let read = tokio::task::spawn_blocking(move || store.get(&sha256, bytes))
            .await
            .expect("reading a file never panics")
            .map_err(|err| {
                SessionError::FileStore(format!("{} can't be read: {err}", info.name))
            })?;
        Ok((info, read))
    }

    /// Takes queued message `queued` back before its turn stores it; `NotQueued` when it is no
    /// longer queued.
    pub async fn unqueue(&self, mine: Mine, queued: i64) -> Result<(), SessionError> {
        let id = mine.id();
        let removed = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let removed = chat_store::unqueue(&tx, id, queued)?;
                tx.commit()?;
                Ok(removed)
            })
            .await?;
        if removed {
            Ok(())
        } else {
            Err(SessionError::NotQueued)
        }
    }

    /// The user's answer to the tool call the session's stopped turn waits on.
    ///
    /// Allow reserves a turn slot like `send` and starts a turn that runs the call first, then
    /// the reply's later calls, then goes on with the model. Deny stores the error results; in a
    /// hire's chat a turn then goes on from them, and in the user's own it ends with no model
    /// call. Either way the wait ends in one transaction, so of two answers to the same call only
    /// one counts.
    pub async fn decide(
        self: &Arc<Self>,
        mine: Mine,
        decision: Decision,
    ) -> Result<(), SessionError> {
        let id = mine.id();
        let session = mine.into_session();
        let call_id = decision.call_id;
        if session.awaiting_approval.as_deref() != Some(call_id.as_str()) {
            return Err(SessionError::NotWaiting);
        }

        if !decision.allow {
            // A turn sets the wait just before it ends; until it has ended, the answer must wait.
            // A hire's turn goes on from the denial (`denied`), in the slot claimed here, as
            // after an agent's; the user's own chat's ends, since the user is there to say what
            // next.
            let reservation = self.reserve(id)?;
            let hired = session.parent_id.is_some();
            let waiting = call_id.clone();
            let answered = self
                .db
                .call(move |conn| {
                    let tx = conn.transaction()?;
                    if !sessions::clear_awaiting(&tx, id, &waiting)? {
                        return Ok(false);
                    }
                    for (_, call) in chat_store::unanswered_calls(&tx, id)? {
                        let why = match (call.id == waiting, hired) {
                            (true, true) => denied("the user", None),
                            (true, false) => DENIED_BY_USER.to_owned(),
                            (false, _) => "not run: an earlier call was denied".to_owned(),
                        };
                        chat_store::insert_tool_result(&tx, id, &call, &Outcome::error(why), None)?;
                    }
                    if hired {
                        chat_store::begin_turn(&tx, id, TurnKind::Messages)?;
                    } else {
                        // Like "Stopped.": a transcript that ends in a tool result looks like an
                        // interrupted turn, and the next message would say so.
                        chat_store::insert_notice(&tx, id, "Stopped: a tool call was denied.")?;
                    }
                    sessions::touch(&tx, id)?;
                    sessions::attended(&tx, id)?;
                    tx.commit()?;
                    Ok(true)
                })
                .await?;
            if !answered {
                return Err(SessionError::NotWaiting);
            }
            if hired {
                self.launch(reservation, id, Start::Message);
            }
            return Ok(());
        }

        self.check_ready(id, &session.provider).await?;
        let reservation = self.reserve(id)?;
        let waiting = call_id.clone();
        let cleared = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let cleared = sessions::clear_awaiting(&tx, id, &waiting)?;
                if cleared {
                    sessions::attended(&tx, id)?;
                    chat_store::begin_turn(&tx, id, TurnKind::Messages)?;
                }
                tx.commit()?;
                Ok(cleared)
            })
            .await?;
        if !cleared {
            return Err(SessionError::NotWaiting);
        }
        let allowed = Allowed {
            call_id,
            agent: None,
            note: None,
            hired: session.parent_id.is_some(),
        };
        self.launch(reservation, id, Start::Approved(allowed));
        Ok(())
    }

    /// Run anyway on the sentinel reviewer's denial of call `call_id` (`sentinel::run_anyway`):
    /// stores a message asking the model to make the call again, and starts a turn on it, as
    /// `send` does; the same call then runs once without review. `Invalid` when the call has no
    /// such denial on the branch on screen, or Run anyway was already chosen on it.
    pub async fn run_anyway(
        self: &Arc<Self>,
        mine: Mine,
        call_id: String,
    ) -> Result<ChatEntry, SessionError> {
        let id = mine.id();
        let session = mine.into_session();
        self.check_ready(id, &session.provider).await?;
        let reservation = self.reserve(id)?;
        let (context, read) = self.message_context(id).await?;
        let entry = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let Some(tool) = sentinel::run_anyway(&tx, id, &call_id)? else {
                    return Ok(Err(SessionError::Invalid(format!(
                        "no denied call {call_id} to run anyway"
                    ))));
                };
                chat_store::repair(&tx, id)?;
                let text = format!(
                    "Run anyway: I allow the {tool} call you were denied. Make it again, exactly \
                     as before."
                );
                let entry =
                    chat_store::begin_message_turn(&tx, id, (&text, &[]), None, context, read)?;
                tx.commit()?;
                Ok(Ok(entry))
            })
            .await??;
        self.launch(reservation, id, Start::Message);
        Ok(entry)
    }

    /// Compacts the branch on screen now (`Start::Compact`): a turn that only writes the summary,
    /// as one does when the conversation nears the model's window. `focus`: what the summary
    /// should keep, at most `compaction::MAX_FOCUS_CHARS`. Refused while a turn runs or a call
    /// waits for a decision; an interrupted turn is repaired first, as `send` does.
    pub async fn compact(
        self: &Arc<Self>,
        mine: Mine,
        focus: Option<String>,
    ) -> Result<(), SessionError> {
        let id = mine.id();
        let session = mine.into_session();
        on_harness(&session.provider, "compacting by hand: it compacts itself")?;
        let focus = focus.filter(|focus| !focus.trim().is_empty());
        if focus
            .as_ref()
            .is_some_and(|focus| focus.chars().count() > compaction::MAX_FOCUS_CHARS)
        {
            return Err(SessionError::Invalid(format!(
                "focus must be at most {} characters",
                compaction::MAX_FOCUS_CHARS
            )));
        }
        if session.awaiting_approval.is_some() {
            return Err(SessionError::AwaitingDecision);
        }
        self.check_ready(id, &session.provider).await?;
        let reservation = self.reserve(id)?;
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                chat_store::repair(&tx, id)?;
                sessions::touch(&tx, id)?;
                // A compaction alone takes no messages: one sent meanwhile starts its own turn
                // after.
                chat_store::begin_turn(&tx, id, TurnKind::Compaction)?;
                tx.commit()
            })
            .await?;
        self.launch(reservation, id, Start::Compact(focus));
        Ok(())
    }

    /// Puts the branch through `entry` (one of a user message's versions) on screen, continuing
    /// from its newest entry, and returns the session as it now is. Refused while a turn runs or a
    /// tool call waits for a decision: either belongs to the branch on screen.
    pub async fn show_branch(
        self: &Arc<Self>,
        mine: Mine,
        entry: i64,
    ) -> Result<SessionState, SessionError> {
        let (user, id) = (mine.user(), mine.id());
        on_harness(&mine.provider, "another branch")?;
        let held = self.reserve(id)?;
        let shown = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                // Read under the hold: no turn can start and set a wait meanwhile.
                match sessions::get(&tx, user, id)? {
                    None => return Ok(Err(SessionError::NotFound)),
                    Some(session) if session.awaiting_approval.is_some() => {
                        return Ok(Err(SessionError::AwaitingDecision));
                    }
                    Some(_) => {}
                }
                if !chat_store::is_user_entry(&tx, id, entry)? {
                    return Ok(Err(no_such_message(entry)));
                }
                chat_store::show_branch(&tx, id, entry)?;
                tx.commit()?;
                Ok(Ok(()))
            })
            .await?;
        drop(held);
        shown?;
        self.state(mine, chat_store::Page::Newest).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use axum::Extension;
    use axum::http::{Method, StatusCode, header};
    use serde_json::{Value, json};

    use super::*;
    use crate::auth::UserId;
    use crate::chat::engine::turns::TurnState;
    use crate::chat::test_support::{
        Harness, SEARCH, SESSION, app, app_as, assert_valid, awaiting, call, calls_reply,
        dangling_call, decide_call, decision, decision_uri, delta, fill, gated, harness,
        harness_with_storage, inference_at, kinds, messages_uri, notice_text, patch_tools,
        priced_harness, queue, results, streams_then_holds, team_of, text_reply, texts, timed,
        vendor_model_prices, wait_on, waiting,
    };
    use crate::chat::{DEFAULT_MAX_TURNS, MAX_USER_CHARS, TURN_LIMITS, routes};
    use crate::chat_completions::CallOptions;
    use crate::chat_completions::fake::FakeEndpoint;
    use crate::context;
    use crate::db::Db;
    use crate::keys::Keys;
    use crate::machines::Machines;
    use crate::sessions::tests::{insert_user, owner};
    use crate::storage;
    use crate::tools;

    /// Machines for a test chat: this computer serves the system's temp folder.
    fn temp_machines(db: &Db) -> Arc<Machines> {
        Arc::new(Machines::new(db.clone(), Some(std::env::temp_dir().into())))
    }

    #[tokio::test]
    async fn start_repairs_a_dangling_tool_call_before_storing_the_new_message() {
        let h = harness(vec![text_reply("recovered")]).await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, SESSION, "old", None)?;
            chat_store::insert_assistant(conn, SESSION, None, "openrouter", None, &dangling_call())
        })
        .await
        .unwrap();

        let entries = h.say("new").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "notice",
                "user",
                "assistant"
            ]
        );
        assert_valid(&entries);
        // The request the API got is valid too: the dangling call is followed by its result.
        let messages = h.request_messages(0);
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "x");
        assert_eq!(messages[4]["content"], "new");
    }

    // Sessions.

    #[tokio::test]
    async fn blank_and_oversized_messages_are_400_and_store_nothing() {
        let h = harness(vec![text_reply("ok")]).await;
        let app = app(&h);
        for text in ["", "  \n\t", &"x".repeat(MAX_USER_CHARS + 1)] {
            let (status, body) = call(
                &app,
                Method::POST,
                &messages_uri(SESSION),
                Some(json!({ "text": text })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(body["error"].is_string());
        }
        // The limit counts characters: 20,000 four-byte characters are fine.
        let (status, _) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "🦀".repeat(MAX_USER_CHARS) })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;
        // The three rejected messages stored nothing: the accepted one and its reply are all
        // there is.
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);
    }

    #[tokio::test]
    async fn without_a_key_sending_and_creating_are_503_and_store_nothing() {
        let fake = FakeEndpoint::start(vec![]).await;
        let db = Db::open_in_memory().unwrap();
        let machines = temp_machines(&db);
        let chat = Arc::new(Chat::new(
            db.clone(),
            inference_at(&fake, Keys::detached(&[]), Arc::clone(&machines)),
            machines,
            Arc::new(crate::files::FileStore::scratch()),
            DEFAULT_MAX_TURNS,
            crate::storage::Limits::DEFAULT,
        ));
        let user = db
            .call(|conn| {
                let user = insert_user(conn, "ann@example.com");
                sessions::create(
                    conn,
                    owner(conn, user),
                    "t",
                    "a/b",
                    &Default::default(),
                    "openrouter",
                    CallOptions::default(),
                )?;
                Ok(user)
            })
            .await
            .unwrap();
        let app = routes()
            .layer(Extension(team_of(&db, user)))
            .layer(Extension(user))
            .with_state(chat);

        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(1),
            Some(json!({ "text": "hi" })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        // The message says where to add the key.
        let message = body["error"].as_str().unwrap();
        assert_eq!(
            message,
            "No OpenRouter API key: add one in Settings → Providers."
        );
        let (status, _) = call(
            &app,
            Method::POST,
            "/sessions",
            Some(json!({ "text": "hi", "model": null })),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(
            listed.as_array().unwrap().len(),
            1,
            "no session was created"
        );
        let entries = db
            .call(|conn| chat_store::entries(conn, 1, chat_store::Page::Newest))
            .await
            .unwrap();
        assert!(entries.is_empty());
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_second_message_while_a_turn_runs_is_queued_and_its_answer_comes_next() {
        let g = gated(vec![text_reply("done"), text_reply("and the second")]);
        let h = harness(g.replies).await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}");

        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "first" })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["kind"], "started");
        assert_eq!(body["entry"]["kind"], "user");
        assert_eq!(body["entry"]["text"], "first");

        // Sent once the first call is under way; sent before, it would go out with that call.
        g.arrived.wait(0).await;
        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "second" })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body["kind"], "queued");
        assert_eq!(body["message"]["text"], "second");
        let (_, state) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(state["session"]["running"], true);
        assert_eq!(state["session"]["model"], "vendor/model");
        assert_eq!(state["queued"], json!([body["message"]]));
        assert_eq!(
            state["entries"].as_array().unwrap().len(),
            2,
            "queued, not stored: there are the first message and its system prompt"
        );
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(listed[0]["running"], true);

        // The first answer comes; the turn goes on with the queued message instead of ending.
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        assert_eq!(
            h.request_messages(1).last().unwrap(),
            &json!({ "role": "user", "content": "second" })
        );
        g.gates[1].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        let (_, state) = call(&app, Method::GET, &uri, None).await;
        assert_eq!(state["session"]["running"], false);
        assert_eq!(state["queued"], json!([]));
        let entries = state["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[3]["text"], "second");
        assert_eq!(entries[4]["text"], "and the second");
        // The wire shape the UI relies on. A system entry shows its snapshot, without file texts.
        assert_eq!(entries[1]["kind"], "system");
        assert!(entries[1]["text"].as_str().unwrap().starts_with("You are"));
        // A plain chat on the server isn't told of any Director, its computer included.
        assert!(!entries[1]["text"].as_str().unwrap().contains("Director"));
        let snapshot = &entries[1]["snapshot"];
        assert_eq!(snapshot["computer"], context::THIS_COMPUTER);
        assert_eq!(snapshot["folders"], json!([]));
        assert_eq!(snapshot["tools"], true);
        assert_eq!(snapshot["date"].as_str().unwrap().len(), 10);
        assert!(snapshot.get("texts").is_none());
        assert_eq!(entries[2]["kind"], "assistant");
        assert_eq!(entries[2]["cost"], 12_500);
        assert_eq!(entries[2]["tool_calls"], json!([]));
    }

    #[tokio::test]
    async fn a_message_queued_mid_turn_reaches_the_model_after_the_tool_results() {
        let g = gated(vec![
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("Noted, and done."),
        ]);
        let h = harness(g.replies).await;
        h.chat
            .send(h.user, SESSION, "work it out".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        queue(&h, "and say how many").await;
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        g.gates[1].notify_one();
        h.chat.wait_for_turn(SESSION).await;

        let second = h.request_messages(1);
        let tail: Vec<&str> = second[second.len() - 2..]
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(tail, ["tool", "user"]);
        assert_eq!(second.last().unwrap()["content"], "and say how many");
        assert_eq!(
            kinds(&h.transcript().await),
            ["user", "assistant", "tool_result", "user", "assistant"]
        );
    }

    #[tokio::test]
    async fn stop_leaves_queued_messages_for_the_next_one_which_stores_them_first() {
        let h = harness(vec![
            streams_then_holds(&[delta(json!({ "content": "Wor" }))]),
            text_reply("Both, then."),
        ])
        .await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Wor").await;
        queue(&h, "later").await;
        h.chat.stop(h.mine(SESSION).await).await.unwrap();
        h.ended(SESSION).await;

        let state = h
            .chat
            .state(h.mine(SESSION).await, chat_store::Page::Newest)
            .await
            .unwrap();
        let queued: Vec<&str> = state.queued.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(queued, ["later"]);
        h.say("next").await;

        let messages = h.request_messages(1);
        let users: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(users, ["first", "later", "next"]);
        let state = h
            .chat
            .state(h.mine(SESSION).await, chat_store::Page::Newest)
            .await
            .unwrap();
        assert!(state.queued.is_empty());
    }

    /// The queue is stored: a message queued for a turn the process died in (its task aborted, so
    /// nothing marked the turn ended) is there after a restart, a new `Chat` on the same database,
    /// and goes to the model ahead of the next message, which starts a turn though the session is
    /// still marked as running one.
    #[tokio::test]
    async fn a_message_queued_before_a_crash_reaches_the_model_with_the_next_message() {
        let mut h = harness(vec![
            streams_then_holds(&[delta(json!({ "content": "Wor" }))]),
            text_reply("Both, then."),
        ])
        .await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        h.streamed(SESSION, "Wor").await;
        queue(&h, "later").await;
        let Some(TurnState::Running { task, .. }) = h.chat.lock().sessions.remove(&SESSION) else {
            panic!("the turn is running");
        };
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        h.chat = Arc::new(
            Chat::new(
                h.db.clone(),
                Arc::clone(&h.chat.inference),
                Arc::clone(&h.chat.env.machines),
                Arc::clone(&h.chat.files),
                DEFAULT_MAX_TURNS,
                crate::storage::Limits::DEFAULT,
            )
            .with_limits(h.chat.env.limits),
        );
        let state = h
            .chat
            .state(h.mine(SESSION).await, chat_store::Page::Newest)
            .await
            .unwrap();
        let queued: Vec<&str> = state.queued.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(queued, ["later"]);
        let entries = h.say("next").await;

        let messages = h.request_messages(1);
        let users: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(users, ["first", "later", "next"]);
        assert_eq!(
            kinds(&entries),
            ["user", "notice", "user", "user", "assistant"]
        );
        let state = h
            .chat
            .state(h.mine(SESSION).await, chat_store::Page::Newest)
            .await
            .unwrap();
        assert!(state.queued.is_empty());
    }

    /// A compaction asked for by hand takes no messages: one sent while it runs is refused as a
    /// busy chat, not queued where nothing would take it.
    #[tokio::test]
    async fn a_message_during_a_compaction_by_hand_is_not_queued_for_it() {
        let long = "a".repeat(100_000);
        let g = gated(vec![
            text_reply(&long),
            text_reply("ok"),
            text_reply("Summary."),
        ]);
        g.gates[0].notify_one();
        g.gates[1].notify_one();
        let h = harness(g.replies).await;
        h.say("first").await;
        h.say("second").await;
        h.chat.compact(h.mine(SESSION).await, None).await.unwrap();
        g.arrived.wait(2).await;

        let sent = h.chat.send(h.user, SESSION, "meanwhile".into(), None).await;
        assert!(matches!(sent, Err(SessionError::Busy)), "{sent:?}");
        // "This chat": every chat is the Director's.
        assert_eq!(
            sent.unwrap_err().status_and_message().unwrap(),
            (
                StatusCode::CONFLICT,
                "this chat is still working on the previous message".to_owned()
            )
        );
        g.gates[2].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        let state = h
            .chat
            .state(h.mine(SESSION).await, chat_store::Page::Newest)
            .await
            .unwrap();
        assert!(state.queued.is_empty());
        // Its end is stored, so the next start doesn't repair a turn that finished.
        let turn: Option<String> =
            h.db.call(|conn| {
                conn.query_row("SELECT turn FROM chat_sessions WHERE id = 1", [], |row| {
                    row.get(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(turn, None);
    }

    /// A new chat's first turn and a turn that runs an allowed call each take the messages sent
    /// while they run, as a turn started by a message does: every start marks its turn.
    #[tokio::test]
    async fn a_new_chats_first_turn_and_an_allowed_calls_turn_take_queued_messages() {
        let g = gated(vec![
            text_reply("hi"),
            text_reply("and hi again"),
            calls_reply(&[("a", "history_search", SEARCH)]),
            text_reply("Made."),
            text_reply("Said so."),
        ]);
        for i in [1, 2, 4] {
            g.gates[i].notify_one();
        }
        let h = priced_harness(vendor_model_prices(), g.replies).await;
        let queued = |id: i64, text: &'static str| {
            let chat = Arc::clone(&h.chat);
            let user = h.user;
            async move {
                match chat.send(user, id, text.into(), None).await {
                    Ok(SendReply::Queued { .. }) => {}
                    other => panic!("expected {text:?} queued, got {other:?}"),
                }
            }
        };

        let body = json!({ "text": "hello", "model": null });
        let (status, reply) = call(&app(&h), Method::POST, "/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        let new = reply["session"]["id"].as_i64().unwrap();
        g.arrived.wait(0).await;
        queued(new, "hello again").await;
        g.gates[0].notify_one();
        h.chat.wait_for_turn(new).await;
        assert_eq!(
            texts(&h.transcript_of(new).await),
            ["hello", "hi", "hello again", "and hi again"]
        );

        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("make one").await;
        let allow = Decision {
            call_id: "a".into(),
            allow: true,
        };
        h.chat.decide(h.mine(SESSION).await, allow).await.unwrap();
        g.arrived.wait(3).await;
        queued(SESSION, "and say so").await;
        g.gates[3].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        // Request 0 is the price list.
        assert_eq!(
            h.request_messages(5).last().unwrap(),
            &json!({ "role": "user", "content": "and say so" })
        );
    }

    /// A queued message is taken back only through its own session.
    #[tokio::test]
    async fn a_queued_message_is_taken_back_only_through_its_own_session() {
        let g = gated(vec![text_reply("one"), text_reply("two")]);
        let h = harness(g.replies).await;
        let other = h.new_session("vendor/model").await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        let message = queue(&h, "then this").await;
        let uri = format!("/sessions/{other}/queue/{}", message.id);
        let (status, _) = call(&app(&h), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        g.gates[0].notify_one();
        g.gates[1].notify_one();
        h.chat.wait_for_turn(SESSION).await;

        assert_eq!(
            texts(&h.transcript().await),
            ["first", "one", "then this", "two"]
        );
    }

    #[tokio::test]
    async fn a_queued_message_taken_back_is_never_sent() {
        let g = gated(vec![text_reply("one")]);
        let h = harness(g.replies).await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        // Queued once the first call is under way; sent before, it would go out with that call.
        g.arrived.wait(0).await;
        let message = queue(&h, "never mind").await;
        let uri = format!("/sessions/{SESSION}/queue/{}", message.id);
        let (status, _) = call(&app(&h), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(&app(&h), Method::DELETE, &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;

        assert_eq!(h.fake.seen().len(), 1);
        assert_eq!(texts(&h.transcript().await), ["first", "one"]);
    }

    /// `texts` of the entries in an API response.
    fn json_texts(entries: &Value) -> Vec<String> {
        entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["kind"] == "user" || entry["kind"] == "assistant")
            .map(|entry| entry["text"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn an_edit_or_a_retry_answers_on_a_new_branch_and_each_version_keeps_its_own() {
        let h = harness(vec![
            text_reply("one"),
            text_reply("two"),
            text_reply("two, again"),
            text_reply("edited"),
        ])
        .await;
        let app = app(&h);
        h.say("first").await; // user 1, its system prompt 2, reply 3
        h.say("second").await; // user 4, reply 5

        // A retry is the same text as a new version; an edit, new text. Both fork below the
        // system prompt, so they share it.
        for (body, versions) in [
            (json!({ "text": "second", "version_of": 4 }), json!([4, 6])),
            (
                json!({ "text": "second, edited", "version_of": 6 }),
                json!([4, 6, 8]),
            ),
        ] {
            let (status, reply) =
                call(&app, Method::POST, &messages_uri(SESSION), Some(body)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
            assert_eq!(reply["entry"]["versions"], versions);
            h.chat.wait_for_turn(SESSION).await;
        }

        // The model saw the conversation up to the fork, then the new version.
        for (n, last) in [(2, "second"), (3, "second, edited")] {
            let messages = h.request_messages(n);
            assert_eq!(messages.len(), 4, "system, first, one, the version");
            assert_eq!(messages[2]["content"], "one");
            assert_eq!(messages[3]["content"], last);
        }
        assert_eq!(
            texts(&h.transcript().await),
            ["first", "one", "second, edited", "edited"]
        );

        // Each version shows its own branch.
        let branch_uri = format!("/sessions/{SESSION}/branch");
        for (version, expected) in [(4, "two"), (6, "two, again"), (8, "edited")] {
            let (status, state) = call(
                &app,
                Method::POST,
                &branch_uri,
                Some(json!({ "entry_id": version })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{state}");
            let shown = json_texts(&state["entries"]);
            assert_eq!(shown[3], expected);
            assert_eq!(state["entries"][3]["versions"], json!([4, 6, 8]));
            assert_eq!(state["session"]["running"], false);
        }
    }

    #[tokio::test]
    async fn versions_are_refused_while_a_turn_runs_or_a_call_waits_and_for_other_entries() {
        let g = gated(vec![text_reply("one")]);
        let h = harness(g.replies).await;
        let app = app(&h);
        let branch_uri = format!("/sessions/{SESSION}/branch");
        let refused = |status: StatusCode, body: &Value| {
            (
                status,
                body["error"].as_str().unwrap_or_default().to_owned(),
            )
        };

        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "x", "version_of": 99 })),
        )
        .await;
        assert_eq!(
            refused(status, &body),
            (
                StatusCode::BAD_REQUEST,
                "no user message 99 in this session".to_owned()
            )
        );

        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        for (uri, body) in [
            (branch_uri.clone(), json!({ "entry_id": 1 })),
            (
                messages_uri(SESSION),
                json!({ "text": "y", "version_of": 1 }),
            ),
        ] {
            let (status, _) = call(&app, Method::POST, &uri, Some(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{uri} while running");
        }
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;

        // A reply is not a message with versions.
        let (status, _) = call(
            &app,
            Method::POST,
            &branch_uri,
            Some(json!({ "entry_id": 2 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        h.db.call(|conn| sessions::set_awaiting(conn, SESSION, "c", None))
            .await
            .unwrap();
        let (status, body) = call(
            &app,
            Method::POST,
            &branch_uri,
            Some(json!({ "entry_id": 1 })),
        )
        .await;
        assert_eq!(
            refused(status, &body),
            (
                StatusCode::CONFLICT,
                "a tool call is waiting for your decision; allow or deny it first".to_owned()
            )
        );
        assert_eq!(texts(&h.transcript().await), ["first", "one"]);
    }

    #[tokio::test]
    async fn an_edit_while_a_call_waits_answers_it_on_the_old_branch() {
        let h = harness(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            text_reply("fresh"),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("work it out").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));

        h.chat
            .send(h.user, SESSION, "never mind".into(), Some(1))
            .await
            .unwrap();
        h.chat.wait_for_turn(SESSION).await;
        assert_eq!(awaiting(&h).await, None);
        assert_eq!(texts(&h.transcript().await), ["never mind", "fresh"]);
        // The new branch starts afresh: the model saw only the edit.
        assert_eq!(h.request_messages(1).len(), 2);

        // The old branch's call was answered, the way a new message answers it.
        let old = h.chat.show_branch(h.mine(SESSION).await, 1).await.unwrap();
        assert_eq!(
            results(&old.entries),
            [(
                "a".to_owned(),
                "not run: the user sent a message instead of approving it".to_owned(),
                true
            )]
        );
    }

    #[tokio::test]
    async fn compact_by_hand_summarizes_with_the_focus_asked_for() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            text_reply("ok"),
            text_reply("Summary."),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;
        let app = app(&h);
        let uri = format!("/sessions/{SESSION}/compact");

        let too_much = json!({ "focus": "x".repeat(compaction::MAX_FOCUS_CHARS + 1) });
        let (status, _) = call(&app, Method::POST, &uri, Some(too_much)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let focus = json!({ "focus": "the plan" });
        let (status, _) = call(&app, Method::POST, &uri, Some(focus)).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;

        // The chat's own request, ended by the summary's ask with the focus.
        let request = h.request_messages(2);
        assert_eq!(
            request.last().unwrap()["content"],
            compaction::cached_request(Some("the plan")).as_str()
        );
        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(kinds[kinds.len() - 2..], ["compaction", "system"]);
    }

    #[tokio::test]
    async fn a_message_after_compacting_by_hand_is_no_interruption() {
        let long = "a".repeat(100_000);
        let h = harness(vec![
            text_reply(&long),
            text_reply("ok"),
            text_reply("Summary."),
            text_reply("done"),
        ])
        .await;
        h.say("first").await;
        h.say("second").await;
        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;
        h.say("third").await;

        let kinds = kinds(&h.full_transcript_of(SESSION).await);
        assert_eq!(
            kinds[kinds.len() - 4..],
            ["compaction", "system", "user", "assistant"]
        );
    }

    #[tokio::test]
    async fn compacting_a_short_chat_says_there_is_nothing_to_compact() {
        let h = harness(vec![text_reply("hi")]).await;
        h.say("hello").await;
        let uri = format!("/sessions/{SESSION}/compact");
        let (status, _) = call(&app(&h), Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;

        let entries = h.transcript().await;
        assert!(
            notice_text(entries.last().unwrap()).starts_with("Nothing to compact yet"),
            "{entries:?}"
        );
        assert_eq!(h.fake.seen().len(), 1, "no summary call");
    }

    #[tokio::test]
    async fn sending_moves_updated_at_and_the_list_is_newest_first() {
        let h = harness(vec![text_reply("x")]).await;
        let other = h.new_session("vendor/model").await;
        let app = app(&h);
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2020-01-01T00:00:00.000Z'",
                [],
            )?;
            conn.execute(
                "UPDATE chat_sessions SET updated_at = '2021-01-01T00:00:00.000Z' WHERE id = 2",
                [],
            )
        })
        .await
        .unwrap();
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        let ids: Vec<i64> = listed
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [other, SESSION]);

        h.say("hello").await;
        let (_, listed) = call(&app, Method::GET, "/sessions", None).await;
        assert_eq!(listed[0]["id"], SESSION);
        assert!(listed[0]["updated_at"].as_str().unwrap() > "2022");
        assert_eq!(listed[1]["updated_at"], "2021-01-01T00:00:00.000Z");
    }

    #[tokio::test]
    async fn allowing_a_waiting_call_runs_it_and_the_rest_and_a_second_ask_stops_again() {
        let h = harness(vec![
            calls_reply(&[
                ("a", "history_search", SEARCH),
                ("b", "wiki_list", "{}"),
                ("c", "history_search", r#"{"pattern":"y"}"#),
            ]),
            text_reply("Nothing compacted."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;

        // The first ask stops the turn before anything ran.
        let entries = h.say("work them out").await;
        assert_eq!(kinds(&entries), ["user", "assistant"]);
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));

        // Allowing `a` runs it, then `b` (allowed by its policy), then `c` asks.
        decide_call(&h, "a", true).await;
        let entries = h.transcript().await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result"]
        );
        let nothing = tools::NOTHING_COMPACTED.to_owned();
        assert_eq!(results(&entries)[0], ("a".into(), nothing.clone(), false));
        // `b` ran (it has a time).
        assert_eq!(timed(&entries), [("a", true), ("b", true)]);
        assert_eq!(awaiting(&h).await.as_deref(), Some("c"));
        assert_eq!(h.fake.seen().len(), 1, "still no second model call");

        // Allowing `c` runs it and the model goes on, seeing all three results in order.
        decide_call(&h, "c", true).await;
        let entries = h.transcript().await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "assistant"
            ]
        );
        assert_valid(&entries);
        assert_eq!(awaiting(&h).await, None);
        assert_eq!(results(&entries)[2], ("c".into(), nothing, false));
        let second = h.request_messages(1);
        let tool_ids: Vec<&str> = second
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["tool_call_id"].as_str().unwrap())
            .collect();
        assert_eq!(tool_ids, ["a", "b", "c"]);
        assert_eq!(second.last().unwrap()["role"], "tool");
        assert_eq!(h.fake.seen().len(), 2);

        // An answered decision can't be given again.
        let again = Decision {
            call_id: "c".into(),
            allow: true,
        };
        assert!(matches!(
            h.chat.decide(h.mine(SESSION).await, again).await,
            Err(SessionError::NotWaiting)
        ));
    }

    #[tokio::test]
    async fn a_resumed_turn_gets_a_fresh_model_call_budget() {
        let mut script = vec![calls_reply(&[("ask", "history_search", SEARCH)])];
        script.extend(
            (0..=TURN_LIMITS.model_calls)
                .map(|i| calls_reply(&[(&format!("g{i}"), "wiki_list", "{}")])),
        );
        let h = harness(script).await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("go").await;
        assert_eq!(h.fake.seen().len(), 1);

        decide_call(&h, "ask", true).await;
        // The resumed turn made its own 200 model calls before it gave up.
        assert_eq!(h.fake.seen().len(), 1 + TURN_LIMITS.model_calls);
        let entries = h.transcript().await;
        assert!(notice_text(entries.last().unwrap()).contains("200 model calls"));
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn an_approved_call_is_still_refused_if_its_toolset_was_hidden_meanwhile() {
        let h = harness(vec![
            calls_reply(&[("a", "history_search", SEARCH)]),
            text_reply("Couldn't."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("go").await;
        patch_tools(&h, SESSION, json!({ "hidden_toolsets": ["history"] })).await;
        decide_call(&h, "a", true).await;

        let entries = h.transcript().await;
        assert_eq!(
            results(&entries)[0].1,
            "history_search isn't offered in this session"
        );
        assert_valid(&entries);
    }

    #[tokio::test]
    async fn denying_a_waiting_call_answers_it_and_the_rest_without_a_model_call() {
        let h = harness(vec![
            calls_reply(&[("a", "history_search", SEARCH), ("b", "wiki_list", "{}")]),
            text_reply("Understood."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("work it out").await;

        let status = call(
            &app(&h),
            Method::POST,
            &format!("/sessions/{SESSION}/decision"),
            Some(json!({ "call_id": "a", "allow": false })),
        )
        .await
        .0;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let entries = h.transcript().await;
        assert_eq!(
            kinds(&entries),
            ["user", "assistant", "tool_result", "tool_result", "notice"]
        );
        assert_eq!(notice_text(&entries[4]), "Stopped: a tool call was denied.");
        let got = results(&entries);
        assert_eq!(got[0], ("a".into(), "Denied by the user.".into(), true));
        assert_eq!(
            got[1],
            (
                "b".into(),
                "not run: an earlier call was denied".into(),
                true
            )
        );
        assert_eq!(timed(&entries), [("a", false), ("b", false)]);
        assert_valid(&entries);
        assert_eq!(awaiting(&h).await, None);
        assert_eq!(h.chat.running_turns(), 0);
        assert_eq!(h.fake.seen().len(), 1, "a denial makes no model call");

        // The user's next message goes on from there, and the model sees the denial. The denial
        // is a clean end, so the message doesn't add an "interrupted" notice.
        let entries = h.say("do something else").await;
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "notice",
                "user",
                "assistant"
            ]
        );
        let sent = h.request_messages(1);
        let tool_messages: Vec<&str> = sent
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap())
            .collect();
        assert_eq!(
            tool_messages,
            ["Denied by the user.", "not run: an earlier call was denied"]
        );
    }

    #[tokio::test]
    async fn a_message_while_waiting_answers_the_waiting_calls_as_not_approved() {
        let h = harness(vec![
            calls_reply(&[
                ("a", "history_search", SEARCH),
                ("b", "wiki_list", "{}"),
                ("c", "history_search", SEARCH),
            ]),
            text_reply("Sure, something else."),
        ])
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "wiki_list": "ask" } }),
        )
        .await;
        h.say("list the wiki").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("b"));

        let entries = h.say("never mind").await;
        // `a` ran before the ask; `b` and `c` are "not approved"; no "interrupted" notice.
        assert_eq!(
            kinds(&entries),
            [
                "user",
                "assistant",
                "tool_result",
                "tool_result",
                "tool_result",
                "user",
                "assistant"
            ]
        );
        let got = results(&entries);
        assert!(!got[0].2);
        for (_, output, is_error) in &got[1..] {
            assert!(*is_error);
            assert_eq!(
                output,
                "not run: the user sent a message instead of approving it"
            );
        }
        assert_valid(&entries);
        assert_eq!(awaiting(&h).await, None);
        let roles: Vec<String> = h
            .request_messages(1)
            .iter()
            .map(|m| m["role"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            roles,
            [
                "system",
                "user",
                "assistant",
                "tool",
                "tool",
                "tool",
                "user"
            ]
        );
    }

    #[tokio::test]
    async fn a_decision_on_a_missing_or_foreign_session_is_404() {
        let h = harness(vec![]).await;
        wait_on(&h, SESSION, "a").await;
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        for (app, session) in [(app_as(&h, bob), SESSION), (app(&h), 999)] {
            for allow in [true, false] {
                let (status, body) = call(
                    &app,
                    Method::POST,
                    &decision_uri(session),
                    decision("a", allow),
                )
                .await;
                assert_eq!(status, StatusCode::NOT_FOUND);
                assert_eq!(body["error"], "no such session");
            }
        }
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"), "nothing changed");
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_decision_for_another_call_or_a_session_that_isnt_waiting_is_409_and_changes_nothing()
    {
        let h = harness(vec![]).await;
        let app = app(&h);
        // Not waiting at all.
        for allow in [true, false] {
            let (status, _) = call(
                &app,
                Method::POST,
                &decision_uri(SESSION),
                decision("a", allow),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
        }
        // Waiting on `a`, answered for `b`.
        wait_on(&h, SESSION, "a").await;
        for allow in [true, false] {
            let (status, body) = call(
                &app,
                Method::POST,
                &decision_uri(SESSION),
                decision("b", allow),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert!(body["error"].as_str().unwrap().contains("isn't waiting"));
        }
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));
        assert!(h.transcript().await.is_empty());
        assert_eq!(h.chat.running_turns(), 0);
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn a_decision_while_a_turn_runs_is_409_and_leaves_the_wait_alone() {
        let g = gated(vec![text_reply("done")]);
        let h = harness(g.replies).await;
        let app = app(&h);
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        // A turn sets the wait just before it ends; an answer in that gap must wait its turn.
        wait_on(&h, SESSION, "a").await;
        for allow in [true, false] {
            let (status, _) = call(
                &app,
                Method::POST,
                &decision_uri(SESSION),
                decision("a", allow),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
        }
        assert_eq!(awaiting(&h).await.as_deref(), Some("a"));
        g.gates[0].notify_one();
        h.chat.wait_idle().await;
    }

    #[tokio::test]
    async fn allowing_without_a_key_is_503_but_denying_needs_none() {
        let fake = FakeEndpoint::start(vec![]).await;
        let db = Db::open_in_memory().unwrap();
        let machines = temp_machines(&db);
        let chat = Arc::new(Chat::new(
            db.clone(),
            inference_at(&fake, Keys::detached(&[]), Arc::clone(&machines)),
            machines,
            Arc::new(crate::files::FileStore::scratch()),
            DEFAULT_MAX_TURNS,
            crate::storage::Limits::DEFAULT,
        ));
        let user = db
            .call(|conn| {
                let user = insert_user(conn, "ann@example.com");
                sessions::create(
                    conn,
                    owner(conn, user),
                    "t",
                    "a/b",
                    &Default::default(),
                    "openrouter",
                    CallOptions::default(),
                )?;
                chat_store::insert_user(conn, 1, "go", None)?;
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, model, tool_calls)
                     VALUES (1, 'assistant', 'm',
                             '[{\"id\":\"a\",\"name\":\"wiki_list\",\"arguments\":\"{}\"}]')",
                    [],
                )?;
                sessions::set_awaiting(conn, 1, "a", None)?;
                Ok(user)
            })
            .await
            .unwrap();
        let app = routes()
            .layer(Extension(team_of(&db, user)))
            .layer(Extension(user))
            .with_state(chat);

        let (status, body) = call(&app, Method::POST, &decision_uri(1), decision("a", true)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("No OpenRouter API key")
        );
        let waiting: Option<String> = db
            .call(|conn| {
                conn.query_row("SELECT awaiting_call_id FROM chat_sessions", [], |r| {
                    r.get(0)
                })
            })
            .await
            .unwrap();
        assert_eq!(waiting.as_deref(), Some("a"), "the refusal kept the wait");

        let (status, _) = call(&app, Method::POST, &decision_uri(1), decision("a", false)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(fake.seen().is_empty());
    }

    #[tokio::test]
    async fn allowing_when_the_team_is_full_runs_the_call_once_a_slot_frees() {
        let g = gated((0..5).map(|n| text_reply(&format!("t{n}"))).collect());
        let h = harness(g.replies).await;
        let app = app(&h);
        let mut team = Vec::new();
        for _ in 0..4 {
            team.push(h.new_session("vendor/model").await);
        }
        fill(&h, &g.arrived, &team).await;
        h.db.call(|conn| {
            chat_store::insert_user(conn, SESSION, "go", None)?;
            conn.execute(
                "INSERT INTO chat_entries (session_id, kind, model, tool_calls)
                 VALUES (1, 'assistant', 'm',
                         '[{\"id\":\"a\",\"name\":\"wiki_list\",\"arguments\":\"{}\"}]')",
                [],
            )
        })
        .await
        .unwrap();
        wait_on(&h, SESSION, "a").await;

        let (status, _) = call(
            &app,
            Method::POST,
            &decision_uri(SESSION),
            decision("a", true),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        waiting(&h, SESSION).await;
        let before = kinds(&h.transcript().await);
        assert!(
            !before.contains(&"tool_result"),
            "the allowed call waits with its turn: {before:?}"
        );

        g.gates[0].notify_one();
        g.arrived.wait(4).await;
        let after = kinds(&h.transcript().await);
        assert_eq!(after.last(), Some(&"tool_result"), "{after:?}");
        for gate in &g.gates {
            gate.notify_one();
        }
        h.chat.wait_idle().await;
    }

    /// The rows a refused request must not have added to: entries, chats and queued messages.
    async fn stored_rows(h: &Harness) -> (i64, i64, i64) {
        h.db.call(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM chat_entries), (SELECT COUNT(*) FROM chat_sessions),
                        (SELECT COUNT(*) FROM chat_queue)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .await
        .unwrap()
    }

    /// The 409 a request gets at a 10 MB limit, whose account holds `held`.
    fn storage_full(held: &str) -> String {
        format!(
            "Your chats hold {held}; this server's limit for an account is 10.0 MB. Delete some \
             in Settings → Usage."
        )
    }

    #[tokio::test]
    async fn at_its_storage_limit_an_account_starts_nothing_until_it_deletes_a_chat() {
        let h = harness_with_storage(
            vec![
                calls_reply(&[("c1", "history_search", SEARCH)]),
                text_reply("Done."),
            ],
            10_000_000,
        )
        .await;
        patch_tools(
            &h,
            SESSION,
            json!({ "tool_policies": { "history_search": "ask" } }),
        )
        .await;
        h.say("first").await;
        assert_eq!(awaiting(&h).await.as_deref(), Some("c1"));
        let first: i64 =
            h.db.call(|conn| {
                conn.query_row(
                    "SELECT id FROM chat_entries WHERE session_id = ?1 AND kind = 'user'",
                    [SESSION],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        let filler = h.fill_storage(10_000_000);
        let before = stored_rows(&h).await;

        // A message, an edit, an Allow, Run anyway and a new chat: refused, as what they'd store.
        let app = app(&h);
        for (uri, body) in [
            (messages_uri(SESSION), json!({ "text": "more" })),
            (
                messages_uri(SESSION),
                json!({ "text": "again", "version_of": first }),
            ),
            (decision_uri(SESSION), decision("c1", true).unwrap()),
            (
                format!("/sessions/{SESSION}/run-anyway"),
                json!({ "call_id": "c1" }),
            ),
            ("/sessions".to_owned(), json!({ "text": "new" })),
        ] {
            let (status, body) = call(&app, Method::POST, &uri, Some(body.clone())).await;
            assert_eq!(status, StatusCode::CONFLICT, "{uri}");
            assert_eq!(body["error"], storage_full("10.0 MB").as_str(), "{uri}");
        }
        assert_eq!(stored_rows(&h).await, before);

        // Deny and export still work; then compacting by hand is refused as well.
        decide_call(&h, "c1", false).await;
        let (status, _) = call(
            &app,
            Method::GET,
            &format!("/sessions/{SESSION}/export"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let before = stored_rows(&h).await;
        let uri = format!("/sessions/{SESSION}/compact");
        let (status, body) = call(&app, Method::POST, &uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .starts_with("Your chats hold 10.0 MB;")
        );
        assert_eq!(stored_rows(&h).await, before);

        // Deleting a chat makes room, and the next message goes through.
        let (status, _) = call(&app, Method::DELETE, &format!("/sessions/{filler}"), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let entries = h.say("after").await;
        assert_eq!(texts(&entries).last().unwrap(), "Done.");
    }

    #[tokio::test]
    async fn a_message_sent_while_a_turn_runs_isnt_queued_at_the_limit_and_the_turn_ends() {
        let g = gated(vec![text_reply("Slow.")]);
        let h = harness_with_storage(g.replies, 10_000_000).await;
        h.chat
            .send(h.user, SESSION, "first".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        h.fill_storage(10_000_000);

        let (status, body) = call(
            &app(&h),
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "queued?" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .starts_with("Your chats hold 10.0 MB;")
        );
        assert_eq!(stored_rows(&h).await.2, 0, "nothing queued");
        // The reply in flight is kept: the limit is checked before a call, not after.
        g.gates[0].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        assert_eq!(kinds(&h.transcript().await), ["user", "assistant"]);
    }

    #[tokio::test]
    async fn the_servers_owner_is_never_held_to_the_storage_limit() {
        let h = harness_with_storage(vec![text_reply("Fine.")], 10_000_000).await;
        let owner_id = UserId(1);
        let chat =
            h.db.call(move |conn| {
                let session = sessions::create(
                    conn,
                    owner(conn, owner_id),
                    "owner's",
                    "vendor/model",
                    &Default::default(),
                    "openrouter",
                    CallOptions::default(),
                )?;
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'notice', ?2)",
                    rusqlite::params![session.id, "x".repeat(20_000_000)],
                )?;
                Ok(session.id)
            })
            .await
            .unwrap();
        h.chat
            .send(owner_id, chat, "still fine?".into(), None)
            .await
            .expect("the owner is never refused");
        h.chat.wait_for_turn(chat).await;
        assert_eq!(texts(&h.transcript_of(chat).await).last().unwrap(), "Fine.");
        // The owner's 20 MB isn't the second account's: its first message still goes.
        let ann = h.user;
        let held =
            h.db.call(move |conn| storage::chats(conn, storage::Limits::DEFAULT, ann))
                .await
                .unwrap();
        assert!(held.bytes < 1_000_000, "{held:?}");
    }

    // Files (`plans/chat-attachments.md`).

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const PDF: &[u8] = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n";

    fn file_json(name: &str, bytes: &[u8]) -> Value {
        use base64::Engine as _;
        json!({ "name": name, "data": base64::engine::general_purpose::STANDARD.encode(bytes) })
    }

    async fn stored_files(h: &Harness) -> i64 {
        h.db.call(|conn| conn.query_row("SELECT COUNT(*) FROM chat_files", [], |row| row.get(0)))
            .await
            .unwrap()
    }

    /// The files of the message the `n`th request to the model ends with.
    fn last_user_content(h: &Harness, n: usize) -> Value {
        h.request_messages(n).last().unwrap()["content"].clone()
    }

    #[tokio::test]
    async fn a_message_with_files_is_stored_shown_served_and_sent_to_the_model() {
        let h = harness(vec![text_reply("A picture and a table.")]).await;
        let app = app(&h);
        let body = json!({
            "text": "What are these?",
            "files": [file_json("C:\\pics\\cat.png", PNG), file_json("data.csv", b"x,y\n1,2")],
        });
        let (status, sent) = call(&app, Method::POST, &messages_uri(SESSION), Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{sent}");
        let files = sent["entry"]["files"].clone();
        assert_eq!(
            files
                .as_array()
                .unwrap()
                .iter()
                .map(|f| (
                    f["name"].as_str().unwrap(),
                    f["kind"].as_str().unwrap(),
                    f["bytes"].as_u64().unwrap()
                ))
                .collect::<Vec<_>>(),
            [
                ("cat.png", "png", PNG.len() as u64),
                ("data.csv", "text", 7)
            ]
        );
        h.chat.wait_for_turn(SESSION).await;

        // The model got the image and the table, named, ahead of the question.
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.encode(PNG);
        assert_eq!(
            last_user_content(&h, 0),
            json!([
                { "type": "text", "text": "Attached: cat.png" },
                { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{png}") } },
                { "type": "text", "text": "Attached: data.csv\nx,y\n1,2" },
                { "type": "text", "text": "What are these?" },
            ])
        );
        // The transcript and the export show them; the request view names the image's size,
        // not its bytes.
        let (_, state) = call(&app, Method::GET, &format!("/sessions/{SESSION}"), None).await;
        assert_eq!(state["entries"][0]["files"], files);
        let (_, view) = call(
            &app,
            Method::GET,
            &format!("/sessions/{SESSION}/request"),
            None,
        )
        .await;
        let shown = view["body"]["messages"].to_string();
        assert!(
            shown.contains("[image/png, 16 bytes]") && !shown.contains(&png),
            "{shown}"
        );
        let export = h.chat.export(h.mine(SESSION).await).await.unwrap();
        assert!(export.contains("\"files\":[{\"id\":"), "{export}");

        // The image is served inline, the table as a download, each sandboxed.
        let image = files[0]["id"].as_i64().unwrap();
        let table = files[1]["id"].as_i64().unwrap();
        let get = |user, file: i64| {
            let app = app_as(&h, user);
            async move {
                let request = axum::http::Request::builder()
                    .uri(format!("/sessions/{SESSION}/files/{file}"))
                    .body(axum::body::Body::empty())
                    .unwrap();
                tower::ServiceExt::oneshot(app, request).await.unwrap()
            }
        };
        let response = get(h.user, image).await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers().clone();
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "inline; filename=\"cat.png\"; filename*=UTF-8''cat.png"
        );
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; sandbox"
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            headers[header::CACHE_CONTROL],
            "private, max-age=31536000, immutable"
        );
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&bytes[..], PNG);
        let response = get(h.user, table).await;
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert!(
            response.headers()[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment; ")
        );

        // Another account gets a 404, and so does another chat's id.
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        assert_eq!(get(bob, image).await.status(), StatusCode::NOT_FOUND);
        let other = h.new_session("vendor/model").await;
        let (status, body) = call(
            &app,
            Method::GET,
            &format!("/sessions/{other}/files/{image}"),
            None,
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::NOT_FOUND, Some("no such file in this chat"))
        );
    }

    #[tokio::test]
    async fn each_refused_message_is_a_400_or_404_that_stores_nothing() {
        let h = harness(vec![]).await;
        let app = app(&h);
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>x</script></svg>";
        let eleven: Vec<Value> = (0..11)
            .map(|i| file_json(&format!("{i}.png"), PNG))
            .collect();
        let other = h.new_session("vendor/model").await;
        let refused = [
            (
                json!({ "text": " " }),
                StatusCode::BAD_REQUEST,
                "text must not be blank",
            ),
            (
                json!({ "text": "", "files": [file_json("x.svg", svg.as_bytes())] }),
                StatusCode::BAD_REQUEST,
                "x.svg: images, PDFs and text only",
            ),
            (
                json!({ "text": "", "files": [file_json("e.txt", b"")] }),
                StatusCode::BAD_REQUEST,
                "e.txt: empty",
            ),
            (
                json!({ "text": "", "files": eleven }),
                StatusCode::BAD_REQUEST,
                "at most 10 files a message",
            ),
            (
                json!({ "text": "again", "keep": [1] }),
                StatusCode::NOT_FOUND,
                "no such file in this chat",
            ),
            // Good files, refused for something else: checked before they're stored.
            (
                json!({ "text": "again", "version_of": 99, "files": [file_json("a.png", PNG)] }),
                StatusCode::BAD_REQUEST,
                "no user message 99 in this session",
            ),
        ];
        for (body, status, error) in refused {
            for session in [SESSION, other] {
                let (got, answer) = call(
                    &app,
                    Method::POST,
                    &messages_uri(session),
                    Some(body.clone()),
                )
                .await;
                assert_eq!(
                    (got, answer["error"].as_str()),
                    (status, Some(error)),
                    "{body}"
                );
            }
        }
        assert!(h.transcript().await.is_empty());
        assert_eq!(stored_files(&h).await, 0);
        let on_disk = h.chat.files.sweep(&HashSet::new()).unwrap();
        assert_eq!(
            on_disk.files, 0,
            "a refused message's files never reach the disk"
        );
        assert!(h.fake.seen().is_empty());
    }

    #[tokio::test]
    async fn kept_files_count_toward_a_messages_25_mb() {
        let h = harness(vec![]).await;
        let app = app(&h);
        // 25 MB already in the chat: keeping them is at the limit, and one more byte is over it.
        let kept: Vec<i64> =
            h.db.call(|conn| {
                let mut ids = Vec::new();
                for (n, bytes) in [(1, 20_000_000), (2, 5_000_000)] {
                    conn.execute(
                        "INSERT INTO chat_files (session_id, sha256, bytes, kind, name, tokens)
                         VALUES (?1, ?2, ?3, 'pdf', 'big.pdf', 0)",
                        rusqlite::params![SESSION, format!("{n:064x}"), bytes],
                    )?;
                    ids.push(conn.last_insert_rowid());
                }
                Ok(ids)
            })
            .await
            .unwrap();
        let body = json!({ "text": "", "keep": kept, "files": [file_json("a.txt", b"a")] });
        let (status, answer) = call(&app, Method::POST, &messages_uri(SESSION), Some(body)).await;
        assert_eq!(
            (status, answer["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some("over 25 MB together"))
        );
        assert!(h.transcript().await.is_empty());
    }

    #[tokio::test]
    async fn a_model_known_not_to_read_images_refuses_them_but_takes_a_pdf_on_openrouter() {
        // The catalog lists vendor/model as reading text only.
        let h = priced_harness(vendor_model_prices(), vec![text_reply("Read it.")]).await;
        let app = app(&h);
        let (status, body) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "", "files": [file_json("a.png", PNG)] })),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (
                StatusCode::BAD_REQUEST,
                Some("a.png: this model can't read images")
            )
        );
        assert_eq!(stored_files(&h).await, 0);
        let (status, _) = call(
            &app,
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "Summarize.", "files": [file_json("b.pdf", PDF)] })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.chat.wait_for_turn(SESSION).await;
        // OpenRouter reads it with its free engine: the catalog doesn't say the model reads files.
        let body = h.fake.seen().last().unwrap().body.clone();
        assert_eq!(
            body["plugins"],
            json!([{ "id": "file-parser", "pdf": { "engine": "cloudflare-ai" } }])
        );
    }

    #[tokio::test]
    async fn a_claude_code_chat_takes_text_only() {
        let h = harness(vec![]).await;
        h.db.call(|conn| {
            conn.execute(
                "UPDATE chat_sessions SET provider = ?2 WHERE id = ?1",
                rusqlite::params![SESSION, providers::CLAUDE_CODE_PROVIDER],
            )
        })
        .await
        .unwrap();
        let (status, body) = call(
            &app(&h),
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "look", "files": [file_json("a.png", PNG)] })),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (
                StatusCode::BAD_REQUEST,
                Some("Claude Code and Codex chats take text only")
            )
        );
        assert_eq!(stored_files(&h).await, 0);
    }

    #[tokio::test]
    async fn a_retry_keeps_its_messages_files_and_an_edit_can_drop_them() {
        let h = harness(vec![
            text_reply("one"),
            text_reply("two"),
            text_reply("three"),
        ])
        .await;
        let app = app(&h);
        let body = json!({ "text": "Compare.", "files": [file_json("a.png", PNG), file_json("b.pdf", PDF)] });
        let (_, sent) = call(&app, Method::POST, &messages_uri(SESSION), Some(body)).await;
        h.chat.wait_for_turn(SESSION).await;
        let first = sent["entry"]["id"].as_i64().unwrap();
        let ids: Vec<i64> = sent["entry"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["id"].as_i64().unwrap())
            .collect();
        let retry = json!({ "text": "Compare.", "version_of": first, "keep": ids });
        let (status, retried) = call(&app, Method::POST, &messages_uri(SESSION), Some(retry)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{retried}");
        assert_eq!(retried["entry"]["files"], sent["entry"]["files"]);
        h.chat.wait_for_turn(SESSION).await;
        // The same two rows, so their bytes count once (`chat_files_stored_insert`).
        assert_eq!(stored_files(&h).await, 2);
        assert_eq!(last_user_content(&h, 1).as_array().unwrap().len(), 5);

        let edit = json!({ "text": "Just this one.", "version_of": first, "keep": [ids[1]] });
        let (_, edited) = call(&app, Method::POST, &messages_uri(SESSION), Some(edit)).await;
        assert_eq!(edited["entry"]["files"].as_array().unwrap().len(), 1);
        assert_eq!(edited["entry"]["files"][0]["name"], "b.pdf");
        h.chat.wait_for_turn(SESSION).await;
        let content = last_user_content(&h, 2);
        assert_eq!(content[0]["text"], "Attached: b.pdf");
        assert_eq!(content.as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_message_queued_during_a_turn_keeps_its_files() {
        let g = gated(vec![text_reply("first"), text_reply("second")]);
        let h = crate::chat::test_support::harness(g.replies).await;
        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        let message = Outgoing {
            text: String::new(),
            version_of: None,
            files: vec![NewFile {
                name: "late.png".into(),
                data: {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.encode(PNG)
                },
            }],
            keep: Vec::new(),
        };
        let SendReply::Queued { message } = h
            .chat
            .send_message(h.mine(SESSION).await, message)
            .await
            .unwrap()
        else {
            panic!("expected it queued");
        };
        assert_eq!(message.files.len(), 1);
        assert_eq!(message.files[0].name, "late.png");
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        g.gates[1].notify_one();
        h.chat.wait_for_turn(SESSION).await;
        let content = last_user_content(&h, 1);
        assert_eq!(content[0]["text"], "Attached: late.png");
        assert_eq!(content[1]["type"], "image_url");
    }

    #[tokio::test]
    async fn a_25_mb_message_gets_in_under_the_body_limit() {
        let h = harness(vec![text_reply("Five pictures.")]).await;
        let image = {
            let mut bytes = PNG.to_vec();
            bytes.resize(files::MAX_IMAGE_BYTES, 0);
            bytes
        };
        let five: Vec<Value> = (0..5)
            .map(|i| file_json(&format!("{i}.png"), &image))
            .collect();
        let (status, sent) = call(
            &app(&h),
            Method::POST,
            &messages_uri(SESSION),
            Some(json!({ "text": "", "files": five })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{}", sent["error"]);
        h.chat.wait_for_turn(SESSION).await;
        assert_eq!(stored_files(&h).await, 5);
    }
}
