//! The calls running on a machine, by their tool call's id, so a Stop (`Op::Cancel`) can reach
//! them: shells (`shell`), MCP calls (`mcp_servers`), Python cells (`sessions`) and terminal sends
//! (`terminal`) each keep one inside their own lock.
//!
//! A machine serves one poll's requests at once, so a Stop's `Cancel` can come before the call it
//! stops: those are remembered here (the last `MAX_EARLY_CANCELS`), and the call, when it comes,
//! doesn't start.

use std::collections::{HashMap, VecDeque};

/// Most cancels kept for calls that haven't started.
pub(crate) const MAX_EARLY_CANCELS: usize = 64;

/// Why a call didn't start: the text of its result, for the model.
pub(crate) const STOPPED_BEFORE_START: &str = "not run: stopped by the user before it started";

/// The running calls' handles, by call id, and the cancels that came before their calls.
#[derive(Debug)]
pub(crate) struct CallTable<H> {
    pub(crate) running: HashMap<String, H>,
    /// Newest last.
    pub(crate) early: VecDeque<String>,
}

impl<H> Default for CallTable<H> {
    fn default() -> Self {
        Self {
            running: HashMap::new(),
            early: VecDeque::new(),
        }
    }
}

impl<H> CallTable<H> {
    /// Stops the call running for `call_id` with `stop`, which says whether it could; `false` when
    /// none runs, and then the call, if it comes later, doesn't start.
    pub(crate) fn cancel(&mut self, call_id: &str, stop: impl FnOnce(&mut H) -> bool) -> bool {
        if let Some(handle) = self.running.get_mut(call_id) {
            return stop(handle);
        }
        if self.early.len() == MAX_EARLY_CANCELS {
            self.early.pop_front();
        }
        self.early.push_back(call_id.to_owned());
        false
    }

    /// Whether a Stop came for `call_id` before its call started (`cancel`), using it up.
    pub(crate) fn take_early(&mut self, call_id: &str) -> bool {
        let at = self.early.iter().position(|id| id == call_id);
        at.and_then(|at| self.early.remove(at)).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancel_reaches_a_running_call_or_waits_for_its_call_and_the_last_64_are_kept() {
        let mut table = CallTable::<u8>::default();
        table.running.insert("a".to_owned(), 1);
        assert!(table.cancel("a", |handle| *handle == 1));
        assert!(table.early.is_empty());
        assert!(!table.cancel("a", |_| false), "it couldn't stop it");
        assert!(table.early.is_empty());

        assert!(!table.cancel("b", |_| true));
        assert!(table.take_early("b"));
        assert!(!table.take_early("b"), "used up");

        for n in 0..=MAX_EARLY_CANCELS {
            table.cancel(&format!("call-{n}"), |_| true);
        }
        assert_eq!(table.early.len(), MAX_EARLY_CANCELS);
        assert!(!table.take_early("call-0"), "the oldest was dropped");
        assert!(table.take_early(&format!("call-{MAX_EARLY_CANCELS}")));
    }
}
