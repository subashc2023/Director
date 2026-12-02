//! The events streams that follow a chat's call in flight, and the session list stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::response::sse::Event;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::auth::UserId;
use crate::chat::engine::live::{Live, LiveSent};
use crate::chat::error::SessionError;
use crate::chat::owned::Readable;
use crate::chat::{Chat, EVENTS_CHECK, EVENTS_ENDED_WAIT, LIVE_BATCH, SESSIONS_CHECK};
use crate::chat_store::{ChatEntry, Page};

/// Held by an events stream while it's open: counted in `Chat::streams_open`.
pub(super) struct OpenStream(Arc<AtomicUsize>);

impl OpenStream {
    pub(super) fn new(streams: &Arc<AtomicUsize>) -> Self {
        streams.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(streams))
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Chat {
    /// An events stream over `chat`, sending entries after `after`, as its reader is shown them
    /// (`Chat::state`).
    pub(super) async fn follow(
        self: &Arc<Self>,
        chat: Readable,
        after: Option<i64>,
    ) -> Result<Follow, SessionError> {
        let (user, id) = (chat.user(), chat.id());
        Ok(Follow {
            _open: OpenStream::new(&self.streams),
            chat: Arc::clone(self),
            user,
            session: id,
            after,
            sent_state: None,
            sent_live: LiveSent::default(),
            live: None,
            next_check: Instant::now(),
            done: false,
        })
    }
}

/// One events stream (`GET /api/sessions/:id/events`): the session it follows, what it has sent,
/// and the running turn's call in flight. The call in flight wakes it the moment it streams, or
/// stores its reply, or the next call starts, and a read every `EVENTS_CHECK` covers the rest.
pub(super) struct Follow {
    pub(super) _open: OpenStream,
    pub(super) chat: Arc<Chat>,
    pub(super) user: UserId,
    pub(super) session: i64,
    /// The newest entry sent; the entries after it go out next.
    pub(super) after: Option<i64>,
    /// The last `state` sent, without its entries: another goes out when it changes.
    sent_state: Option<String>,
    /// What has been sent of the call in flight.
    sent_live: LiveSent,
    /// The running turn's call in flight; `None` while no turn runs, or one is still starting.
    pub(super) live: Option<watch::Receiver<Live>>,
    /// When the session is read next, whatever the call in flight does.
    next_check: Instant,
    /// The final `state` has gone out: the session's turn is over.
    pub(super) done: bool,
}

/// The session list stream (`GET /api/sessions/events`): `user`'s sessions, as `GET
/// /api/sessions` lists them, and the chats shared with them, as `GET /api/sessions/shared` does,
/// each sent at once and then each time it changes. It reads them when a turn starts or ends
/// anywhere (`Chat::list_changed`) and every `SESSIONS_CHECK`, and sends nothing while it reads
/// the same.
pub(super) struct SessionsFollow {
    pub(super) _open: OpenStream,
    pub(super) chat: Arc<Chat>,
    pub(super) user: UserId,
    pub(super) changed: watch::Receiver<()>,
    /// `Chat::closed`.
    pub(super) closed: watch::Receiver<bool>,
    /// The list last sent, as sent.
    pub(super) sent: Option<String>,
    /// The shared list last sent, as sent.
    pub(super) sent_shared: Option<String>,
}

impl SessionsFollow {
    /// The next events: `sessions`, the list, and `shared`, the shared list, each when it changed;
    /// `None` when they can't be read (a client reconnects), and once the server has stopped
    /// every turn on its way down (one that opens later still gets them once).
    pub(super) async fn next(&mut self) -> Option<Vec<Event>> {
        loop {
            if self.sent.is_some() {
                tokio::select! {
                    // The senders live as long as the chat this stream holds.
                    _ = self.changed.changed() => {}
                    () = tokio::time::sleep(SESSIONS_CHECK) => {}
                    _ = self.closed.wait_for(|closed| *closed) => return None,
                }
            }
            // Marked seen before the read, so a change during it brings another.
            self.changed.borrow_and_update();
            let read = match self.chat.sessions(self.user).await {
                Ok(sessions) => self
                    .chat
                    .shared_sessions(self.user)
                    .await
                    .map(|shared| (sessions, shared)),
                Err(err) => Err(err),
            };
            let (sessions, shared) = match read {
                Ok(lists) => lists,
                Err(err) => {
                    tracing::warn!(error = %err, "a session list stream ended");
                    return None;
                }
            };
            let mut events = Vec::new();
            for (kind, list, sent) in [
                ("sessions", sessions, &mut self.sent),
                ("shared", shared, &mut self.sent_shared),
            ] {
                let list = serde_json::to_string(&list).expect("sessions serialize");
                if sent.as_ref() != Some(&list) {
                    *sent = Some(list.clone());
                    events.push(Event::default().event(kind).data(list));
                }
            }
            if !events.is_empty() {
                return Some(events);
            }
        }
    }
}

/// What woke an events stream.
pub(super) enum Woke {
    /// The call in flight changed.
    Live,
    /// The followed turn dropped its call in flight: it has ended, its entries all stored.
    Ended,
    /// `next_check` came.
    Check,
}

impl Follow {
    /// The next events to send: a `state` when the session changed, then what's new of the call
    /// in flight. `None` once the final `state` has gone out, or when the session can't be read
    /// (deleted, or a database error; a client reconnects).
    pub(super) async fn next(&mut self) -> Option<Vec<Event>> {
        while !self.done {
            let woke = self.wait().await;
            match woke {
                Woke::Live => tokio::time::sleep(LIVE_BATCH).await,
                Woke::Ended => {
                    self.live = None;
                    tokio::time::sleep(EVENTS_ENDED_WAIT).await;
                }
                Woke::Check => {}
            }
            // The call as it is now. A read after this holds every reply it names, so a reply's
            // entry goes out before the call after it replaces its live copy.
            let live = self
                .live
                .as_mut()
                .map(|live| live.borrow_and_update().clone());
            let read = !matches!(woke, Woke::Live)
                || Instant::now() >= self.next_check
                || live.as_ref().is_some_and(|live| {
                    live.call != self.sent_live.call
                        || (live.entry.is_some() && !self.sent_live.stored)
                });
            let mut events = Vec::new();
            if read {
                match self.state().await {
                    Ok(state) => events.extend(state),
                    Err(SessionError::NotFound) => return None,
                    Err(err) => {
                        tracing::warn!(session = self.session, ?err, "an events stream ended");
                        return None;
                    }
                }
            }
            if let Some(live) = live
                && !self.done
                && live.is_news_for(&self.sent_live)
            {
                let update = live.update_for(&self.sent_live);
                self.sent_live = live.sent();
                let event = Event::default().event("live").json_data(&update);
                events.push(event.expect("a live update serializes"));
            }
            if !events.is_empty() {
                return Some(events);
            }
        }
        None
    }

    pub(super) async fn wait(&mut self) -> Woke {
        let check = tokio::time::sleep_until(self.next_check);
        match &mut self.live {
            Some(live) => tokio::select! {
                changed = live.changed() => match changed {
                    Ok(()) => Woke::Live,
                    Err(_) => Woke::Ended,
                },
                () = check => Woke::Check,
            },
            None => {
                check.await;
                Woke::Check
            }
        }
    }

    /// Reads the session: a `state` event when anything changed since the last one sent, and the
    /// turn to follow (the same one while it runs, else whichever runs now).
    pub(super) async fn state(&mut self) -> Result<Option<Event>, SessionError> {
        let page = match self.after {
            Some(after) => Page::After(after),
            None => Page::Newest,
        };
        let chat = self.chat.readable(self.user, self.session).await?;
        let mut state = self.chat.state(chat, page).await?;
        self.next_check = Instant::now() + EVENTS_CHECK;
        let running = self.chat.live_receiver(self.session);
        let same =
            matches!((&self.live, &running), (Some(ours), Some(now)) if ours.same_channel(now));
        if !same {
            self.live = running;
        }
        self.done = !state.session.running;
        let entries = std::mem::take(&mut state.entries);
        let rest = serde_json::to_string(&state).expect("a session state serializes");
        if entries.is_empty() && self.sent_state.as_ref() == Some(&rest) {
            return Ok(None);
        }
        self.sent_state = Some(rest);
        self.after = entries.last().map(ChatEntry::id).or(self.after);
        state.entries = entries;
        let mut event = Event::default().event("state");
        if let Some(after) = self.after {
            event = event.id(after.to_string());
        }
        Ok(Some(
            event.json_data(&state).expect("a session state serializes"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use serde_json::{Value, json};
    use tokio::sync::Notify;
    use tower::ServiceExt;

    use super::*;
    use crate::chat::EVENTS_LIFETIME;
    use crate::chat::api::messages::SendReply;
    use crate::chat::test_support::{
        EventStream, SEARCH, SESSION, SentEvent, app, app_as, call, calls_reply, family, gated,
        harness, text_reply,
    };
    use crate::chat_completions::fake::Reply;
    use crate::sessions::tests::insert_user;
    use crate::summaries;

    /// The ids of a `state` event's entries.
    fn sent_ids(event: &SentEvent) -> Vec<i64> {
        event.data["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_i64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn the_events_stream_sends_the_call_as_it_streams_then_its_stored_reply_and_ends() {
        use crate::chat_completions::fake::{Part, sse_bytes};
        let chunk = |delta: Value, finish: Option<&str>| json!({ "model": "vendor/model", "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
        let (halfway, streamed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let reply = Reply::stream(vec![
            Part::Bytes(sse_bytes(&[
                chunk(json!({ "reasoning": "Greet é." }), None),
                chunk(json!({ "content": "Hel" }), None),
            ])),
            Part::Wait(Arc::clone(&halfway)),
            Part::Bytes(sse_bytes(&[chunk(json!({ "content": "lo!" }), None)])),
            Part::Wait(Arc::clone(&streamed)),
            Part::Bytes(sse_bytes(&[
                json!({ "model": "vendor/model", "usage": { "prompt_tokens": 5, "completion_tokens": 2, "cost": 0.000_001 },
                        "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }] }),
                json!("[DONE]"),
            ])),
        ]);
        let h = harness(vec![reply]).await;
        let app = app(&h);
        let Ok(SendReply::Started { entry }) =
            h.chat.send(h.user, SESSION, "hi".into(), None).await
        else {
            panic!("the turn starts")
        };
        h.streamed(SESSION, "Hel").await;
        let mut stream = EventStream::open(&app, &format!("?after={}", entry.id()), &[]).await;

        // The session first, running, with what came after the message: no reply yet.
        let first = stream.next().await.unwrap();
        assert_eq!(first.kind, "state");
        assert_eq!(first.data["session"]["running"], true);
        let sent: Vec<i64> = sent_ids(&first);
        let kinds: Vec<&Value> = first.data["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["kind"])
            .collect();
        assert!(kinds.iter().all(|kind| *kind != "assistant"), "{first:?}");
        let asked = *sent.last().unwrap_or(&entry.id());
        assert_eq!(first.id, Some(asked));
        // Then the call as it streams: the first update has it whole, the rest continue it.
        let (mut thinking, mut text, mut call) = (String::new(), String::new(), None);
        let mut read_live = async |stream: &mut EventStream, until: &str| {
            while text != until {
                let live = stream.next().await.unwrap();
                assert_eq!(live.kind, "live", "{live:?}");
                assert_eq!(live.data["reset"], call.is_none(), "{live:?}");
                call.get_or_insert(live.data["call"].clone());
                assert_eq!(Some(&live.data["call"]), call.as_ref());
                thinking.push_str(live.data["thinking"].as_str().unwrap());
                text.push_str(live.data["text"].as_str().unwrap());
            }
        };
        read_live(&mut stream, "Hel").await;
        // A client reconnecting now gets nothing it had again, and the call whole.
        let mut again =
            EventStream::open(&app, "?after=0", &[("last-event-id", &asked.to_string())]).await;
        assert_eq!(sent_ids(&again.next().await.unwrap()), Vec::<i64>::new());
        let live = again.next().await.unwrap();
        assert_eq!(
            (
                &live.data["reset"],
                &live.data["thinking"],
                &live.data["text"]
            ),
            (&json!(true), &json!("Greet é."), &json!("Hel"))
        );
        drop(again);
        halfway.notify_one();
        read_live(&mut stream, "Hello!").await;
        assert_eq!(thinking, "Greet é.");
        streamed.notify_one();

        // The stored reply, once, and last a state that isn't running; then the stream ends.
        let rest = stream.rest().await;
        let states: Vec<&SentEvent> = rest.iter().filter(|e| e.kind == "state").collect();
        let ids: Vec<i64> = states.iter().flat_map(|e| sent_ids(e)).collect();
        h.chat.wait_for_turn(SESSION).await;
        let reply = h.transcript().await[1].id();
        assert_eq!(ids, [reply], "{rest:?}");
        assert!(states.iter().all(|e| e.id == Some(reply)), "{rest:?}");
        let last = rest.last().unwrap();
        assert_eq!(
            (last.kind.as_str(), &last.data["session"]["running"]),
            ("state", &json!(false))
        );
    }

    #[tokio::test]
    async fn without_a_running_turn_the_events_stream_sends_one_state_from_where_the_client_is() {
        let h = harness(vec![text_reply("Hi.")]).await;
        let app = app(&h);
        h.say("hello").await;
        let entries = h.full_transcript_of(SESSION).await;
        let [.., asked, reply] = entries.as_slice() else {
            panic!("{entries:?}")
        };
        let (asked, reply) = (asked.id(), reply.id());

        let events = EventStream::open(&app, &format!("?after={asked}"), &[])
            .await
            .rest()
            .await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, "state");
        assert_eq!(events[0].data["session"]["running"], false);
        assert_eq!(
            (sent_ids(&events[0]), events[0].id),
            (vec![reply], Some(reply))
        );

        // Last-Event-ID, which a reconnecting client sends, wins over `after`.
        let events = EventStream::open(
            &app,
            &format!("?after={asked}"),
            &[("last-event-id", &reply.to_string())],
        )
        .await
        .rest()
        .await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(sent_ids(&events[0]), Vec::<i64>::new());

        let request = Request::builder()
            .uri(format!("/sessions/{SESSION}/events"))
            .header("last-event-id", "nope")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn the_events_stream_sends_a_stored_reply_before_the_next_call_replaces_it() {
        let g = gated(vec![
            calls_reply(&[("c1", "history_search", SEARCH)]),
            text_reply("1."),
        ]);
        let h = harness(g.replies).await;
        let Ok(SendReply::Started { entry }) = h
            .chat
            .send(h.user, SESSION, "work it out".into(), None)
            .await
        else {
            panic!("the turn starts")
        };
        g.arrived.wait(0).await;
        let mut stream = EventStream::open(&app(&h), &format!("?after={}", entry.id()), &[]).await;
        assert_eq!(stream.next().await.unwrap().kind, "state");
        let first = stream.next().await.unwrap();
        assert_eq!(first.kind, "live", "{first:?}");
        // The stream reads nothing while it isn't read: it sees the turn next with the reply
        // stored, its tool run and the next call started, all at once.
        g.gates[0].notify_one();
        g.arrived.wait(1).await;
        let mut before = Vec::new();
        loop {
            let event = stream.next().await.unwrap();
            if event.kind == "live" && event.data["call"] != first.data["call"] {
                break;
            }
            before.push(event);
        }
        let reply_sent = before.iter().any(|e| {
            e.kind == "state"
                && e.data["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["kind"] == "assistant")
        });
        assert!(reply_sent, "{before:#?}");
        g.gates[1].notify_one();
        stream.rest().await;
    }

    /// A label that lands while the chat's turn runs reaches its open page within a check
    /// (`EVENTS_CHECK`); while nothing changes, nothing is sent again.
    #[tokio::test]
    async fn the_events_stream_sends_a_label_when_it_lands_and_nothing_while_nothing_changes() {
        let g = gated(vec![text_reply("Done.")]);
        let h = harness(g.replies).await;
        let long = "Please look into why the nightly backup job on the server failed twice this \
                    week and tell me what to change.";
        let Ok(SendReply::Started { entry }) =
            h.chat.send(h.user, SESSION, long.into(), None).await
        else {
            panic!("the turn starts")
        };
        g.arrived.wait(0).await;
        let mut stream = EventStream::open(&app(&h), &format!("?after={}", entry.id()), &[]).await;
        let first = stream.next().await.unwrap();
        assert_eq!(
            (first.kind.as_str(), &first.data["summaries"]),
            ("state", &json!({}))
        );
        assert_eq!(stream.next().await.unwrap().kind, "live");
        // Past a check, with nothing changed.
        let quiet = EVENTS_CHECK + Duration::from_millis(500);
        let more = tokio::time::timeout(quiet, stream.next()).await;
        assert!(more.is_err(), "{more:?}");

        let id = entry.id();
        h.db.call(move |conn| {
            let labeled = summaries::Outcome::Labeled {
                label: "Nightly backup failures",
                model: "openrouter:a/b:free",
            };
            summaries::store(conn, id, &labeled).map(drop)
        })
        .await
        .unwrap();
        let next = tokio::time::timeout(EVENTS_CHECK * 3, stream.next()).await;
        let labeled = next.expect("within 3 checks").unwrap();
        assert_eq!(labeled.kind, "state");
        assert_eq!(
            labeled.data["summaries"],
            json!({ id.to_string(): "Nightly backup failures" })
        );
        g.gates[0].notify_one();
        stream.rest().await;
    }

    /// The session list stream sends your list at once, and again as soon as a turn starts or
    /// ends in it; another account's stream sends nothing for yours.
    #[tokio::test]
    async fn the_session_list_stream_sends_the_list_when_a_turn_starts_or_ends() {
        let g = gated(vec![text_reply("Done.")]);
        let h = harness(g.replies).await;
        let bob =
            h.db.call(|conn| Ok(insert_user(conn, "bob@example.com")))
                .await
                .unwrap();
        let mut ours = EventStream::open_at(&app(&h), "/sessions/events", &[]).await;
        let mut theirs = EventStream::open_at(&app_as(&h, bob), "/sessions/events", &[]).await;
        // Well before `SESSIONS_CHECK`'s read: only a change of turns brings it this soon.
        async fn soon(stream: &mut EventStream) -> Vec<(i64, bool)> {
            let next = tokio::time::timeout(Duration::from_secs(2), stream.next());
            let event = next.await.expect("within 2 s").unwrap();
            assert_eq!(event.kind, "sessions");
            event
                .data
                .as_array()
                .unwrap()
                .iter()
                .map(|s| (s["id"].as_i64().unwrap(), s["running"].as_bool().unwrap()))
                .collect()
        }
        // The shared list comes once at first, and stays empty.
        for (stream, list) in [(&mut ours, json!([SESSION])), (&mut theirs, json!([]))] {
            let ids: Vec<i64> = soon(stream).await.into_iter().map(|(id, _)| id).collect();
            assert_eq!(json!(ids), list);
            let shared = stream.next().await.unwrap();
            assert_eq!((shared.kind.as_str(), shared.data), ("shared", json!([])));
        }

        h.chat
            .send(h.user, SESSION, "go".into(), None)
            .await
            .unwrap();
        g.arrived.wait(0).await;
        assert_eq!(soon(&mut ours).await, [(SESSION, true)]);
        g.gates[0].notify_one();
        h.chat.wait_idle().await;
        assert_eq!(soon(&mut ours).await, [(SESSION, false)]);
        let more = tokio::time::timeout(Duration::from_millis(200), theirs.next()).await;
        assert!(more.is_err(), "{more:?}");
    }

    /// A chat shared with a team comes in its members' shared list, by the route and on the list
    /// stream, once it's shared, and goes when it's unshared or archived; it never comes in the
    /// owner's (`plans/chat-sharing.md`).
    #[tokio::test]
    async fn a_shared_chat_comes_and_goes_in_its_teams_shared_list() {
        let h = harness(vec![]).await;
        let (_, cousin) = family(&h).await;
        let theirs = app_as(&h, cousin);
        let mut stream = EventStream::open_at(&theirs, "/sessions/events", &[]).await;
        let mut next = async || {
            let next = tokio::time::timeout(Duration::from_secs(2), stream.next());
            let event = next.await.expect("within 2 s").unwrap();
            let ids: Vec<i64> = event
                .data
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["id"].as_i64().unwrap())
                .collect();
            (event.kind, ids, event.data)
        };
        assert_eq!(next().await.0, "sessions");
        assert_eq!(next().await.1, Vec::<i64>::new());
        let patch = |fields: Value| {
            let app = app(&h);
            async move {
                let uri = format!("/sessions/{SESSION}");
                call(&app, Method::PATCH, &uri, Some(fields)).await
            }
        };
        patch(json!({ "shared": true })).await;
        let (kind, ids, data) = next().await;
        assert_eq!((kind.as_str(), ids), ("shared", vec![SESSION]));
        assert_eq!(data[0]["shared_by"], "Test");
        let listed = |app: Router| async move {
            let (status, list) = call(&app, Method::GET, "/sessions/shared", None).await;
            assert_eq!(status, StatusCode::OK);
            list.as_array().unwrap().len()
        };
        assert_eq!(listed(theirs.clone()).await, 1);
        assert_eq!(listed(app(&h)).await, 0);

        patch(json!({ "shared": false })).await;
        assert_eq!(next().await.1, Vec::<i64>::new());
        patch(json!({ "shared": true, "archived": true })).await;
        assert_eq!(listed(theirs.clone()).await, 0);
    }

    /// An events stream that has lasted `EVENTS_LIFETIME` ends with `renew`: the client opens it
    /// again with its cookie, which a sign-out has made worthless.
    #[tokio::test]
    async fn an_events_stream_ends_with_renew_once_it_has_lasted_its_lifetime() {
        let h = harness(vec![]).await;
        let mut stream = EventStream::open_at(&app(&h), "/sessions/events", &[]).await;
        assert_eq!(stream.next().await.unwrap().kind, "sessions");
        assert_eq!(stream.next().await.unwrap().kind, "shared");
        tokio::time::pause();
        tokio::time::advance(EVENTS_LIFETIME).await;
        let rest: Vec<String> = stream.rest().await.into_iter().map(|e| e.kind).collect();
        assert_eq!(rest, ["renew"]);
    }
}
