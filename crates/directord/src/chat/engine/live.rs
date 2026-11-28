//! The call in flight (`Live`): what a turn's model call has streamed in so far.

use std::sync::atomic::AtomicU64;

use serde::Serialize;
use tokio::sync::watch;
use ts_rs::TS;

use super::turns::TurnState;
use crate::chat::Chat;

/// Numbers each model call, so an update for one call is never taken as more of another's, in
/// this session or the next turn.
pub(super) static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

/// The model call a turn has in flight, as far as it has streamed in: what an events stream's
/// `live` updates carry. The turn writes it; each stream reads it.
#[derive(Clone, Debug, Default)]
pub(in crate::chat) struct Live {
    /// From `NEXT_CALL`; 0 before the turn's first call.
    pub(in crate::chat) call: u64,
    pub(super) thinking: String,
    pub(in crate::chat) text: String,
    /// The reply's entry, once it is stored.
    pub(in crate::chat) entry: Option<i64>,
    /// The turn is waiting for a slot (`Slots`): it has made no call yet.
    pub(in crate::chat) waiting: bool,
}

/// What an events stream has sent of the call in flight: its number, the lengths of its
/// thinking and text (bytes), whether its stored entry was named, and whether it was waiting.
#[derive(Default)]
pub(in crate::chat) struct LiveSent {
    pub(in crate::chat) call: u64,
    pub(super) thinking: usize,
    pub(super) text: usize,
    pub(in crate::chat) stored: bool,
    pub(super) waiting: bool,
}

impl Live {
    /// Whether this is more than `sent`.
    pub(in crate::chat) fn is_news_for(&self, sent: &LiveSent) -> bool {
        self.call != sent.call
            || self.thinking.len() != sent.thinking
            || self.text.len() != sent.text
            || (self.entry.is_some() && !sent.stored)
            || self.waiting != sent.waiting
    }

    /// What is new since `sent`: the rest of the call, or all of it (`reset`) when `sent` was
    /// another call.
    pub(in crate::chat) fn update_for(&self, sent: &LiveSent) -> LiveUpdate {
        let rest = |all: &str, from: usize| all.get(from..).map(str::to_owned);
        let (reset, thinking, text) = match (
            self.call == sent.call,
            rest(&self.thinking, sent.thinking),
            rest(&self.text, sent.text),
        ) {
            (true, Some(thinking), Some(text)) => (false, thinking, text),
            _ => (true, self.thinking.clone(), self.text.clone()),
        };
        LiveUpdate {
            call: self.call,
            reset,
            thinking,
            text,
            entry: self.entry,
            waiting: self.waiting,
        }
    }

    pub(in crate::chat) fn sent(&self) -> LiveSent {
        LiveSent {
            call: self.call,
            thinking: self.thinking.len(),
            text: self.text.len(),
            stored: self.entry.is_some(),
            waiting: self.waiting,
        }
    }
}

/// The call in flight, as far as it has streamed since the last `live` event.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct LiveUpdate {
    /// The call in flight, or the turn's last one.
    pub call: u64,
    /// `thinking` and `text` are the call's whole: a new call, or the stream's first update.
    pub reset: bool,
    /// What's new of the call's thinking and text.
    pub thinking: String,
    pub text: String,
    /// The call's reply entry, once stored: the client shows it in place of the live text.
    pub entry: Option<i64>,
    /// The turn is waiting for a free slot (its team's or the server's); no call is made yet.
    pub waiting: bool,
}

impl Chat {
    /// The call in flight of the session's running turn, unless it has none: no turn, one still
    /// starting, or one that has just dropped it on ending.
    pub(in crate::chat) fn live_receiver(&self, id: i64) -> Option<watch::Receiver<Live>> {
        match self.lock().sessions.get(&id) {
            Some(TurnState::Running { task, live, .. })
                if !task.is_finished() && live.has_changed().is_ok() =>
            {
                Some(live.clone())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_update_continues_what_was_sent_or_sends_the_call_whole() {
        let mut live = Live {
            call: 7,
            thinking: "Greet é.".into(),
            text: "Hel".into(),
            ..Live::default()
        };
        let first = live.update_for(&LiveSent::default());
        assert!(first.reset);
        assert_eq!(
            (first.thinking.as_str(), first.text.as_str()),
            ("Greet é.", "Hel")
        );
        let sent = live.sent();
        assert!(!live.is_news_for(&sent));

        live.text.push_str("lo!");
        live.entry = Some(3);
        assert!(live.is_news_for(&sent));
        let next = live.update_for(&sent);
        assert_eq!(
            (next.reset, next.thinking.as_str(), next.text.as_str()),
            (false, "", "lo!")
        );
        assert_eq!(next.entry, Some(3));

        // What was sent of another call doesn't apply, even where its lengths would fit.
        let other = Live {
            call: 8,
            text: "Hello, again".into(),
            ..Live::default()
        };
        let update = other.update_for(&live.sent());
        assert!(update.reset);
        assert_eq!(update.text, "Hello, again");
    }
}
