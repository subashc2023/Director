//! The table behind a chat's long-lived process on this machine: its Python kernel (`kernels`)
//! and its terminal (`terminal`), which outlive the call that starts them. Both are the same
//! table: the process of each owner (the server's `chat-<id>`) idle between calls, at most `max`
//! on the machine, each ended when idle for `IDLE_FOR` (`reap`), when its owner is (`end`), or
//! when the machine locks or its shell is turned off (`end_all`).
//!
//! A call holds its slot from `begin` to `finish`, starting the process in between, outside the
//! lock: the slot is reserved first, so a second start meanwhile can't pass the limit and an
//! `end` or a Stop meanwhile finds the call. Dropping a process ends it, which can take a moment,
//! so it is always dropped after the lock is released.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::calls::CallTable;

/// How long a process may sit unused before it is ended.
pub const IDLE_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// How a running call is reached: by Stop, and by its owner ending.
pub(crate) trait Handle {
    /// Stop the call; whether it could be.
    fn stop(&self) -> bool;
    /// Its owner's process is being ended: stop the call and whatever it waits on.
    fn end(&self);
}

/// Why a call didn't get to run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A Stop came for it first.
    Stopped,
    /// Its owner's process was ended first (`end`, `end_all`).
    Ended,
    /// `max` processes run on this machine already.
    Full,
}

/// What `begin` gives a call.
pub(crate) enum Begun<T> {
    /// The owner's idle process.
    Taken(T),
    /// There is none: start one. `fresh`: it replaces one that ended with its state, which the
    /// call's answer should say.
    New { fresh: bool },
}

pub(crate) struct Owned<T, H> {
    max: usize,
    /// Whether a new owner, when `max` are taken, ends the process idle longest rather than being
    /// refused: for kernels, whose state a fresh one can rebuild, not terminals, which may run a
    /// server.
    evicts: bool,
    state: Mutex<State<T, H>>,
}

struct State<T, H> {
    /// Between calls, by owner, and since when.
    idle: HashMap<String, (T, Instant)>,
    /// The calls that hold a slot: starting, waiting or running.
    calls: CallTable<Slot<H>>,
    /// Owners whose process ended with its state (`begin`'s `fresh`).
    lost: HashSet<String>,
}

struct Slot<H> {
    owner: String,
    /// Set by `attach`, once the call can be reached.
    handle: Option<H>,
    /// A Stop came before the handle did.
    stopped: bool,
    /// The owner was ended while the call held its slot: its process goes when the call ends.
    ended: bool,
}

impl<T, H: Handle> Owned<T, H> {
    pub(crate) fn new(max: usize) -> Self {
        Self::with(max, false)
    }

    /// A table whose new owner, when `max` are taken, ends the process idle longest.
    pub(crate) fn evicting(max: usize) -> Self {
        Self::with(max, true)
    }

    fn with(max: usize, evicts: bool) -> Self {
        Self {
            max,
            evicts,
            state: Mutex::new(State {
                idle: HashMap::new(),
                calls: CallTable::default(),
                lost: HashSet::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T, H>> {
        // Nothing that could panic runs while it is held.
        self.state
            .lock()
            .expect("the owned processes' lock is never poisoned")
    }

    /// Takes `owner`'s idle process for `call_id`, or reserves a slot to start one in, ending
    /// the process idle longest first if `max` are taken and the table `evicts`. `Err` when the
    /// call was stopped before it began, or `max` processes run already and none can be ended.
    pub(crate) fn begin(&self, owner: &str, call_id: &str) -> Result<Begun<T>, Refusal> {
        let mut state = self.lock();
        if state.calls.take_early(call_id) {
            return Err(Refusal::Stopped);
        }
        let taken = state.idle.remove(owner).map(|(process, _)| process);
        let mut evicted = None;
        if taken.is_none() && state.idle.len() + state.calls.running.len() >= self.max {
            let oldest = state
                .idle
                .iter()
                .filter(|_| self.evicts)
                .min_by_key(|(_, (_, since))| *since)
                .map(|(owner, _)| owner.clone());
            let Some(oldest) = oldest else {
                return Err(Refusal::Full);
            };
            evicted = state.idle.remove(&oldest);
            state.lost.insert(oldest);
        }
        let fresh = taken.is_none() && state.lost.contains(owner);
        state.calls.running.insert(
            call_id.to_owned(),
            Slot {
                owner: owner.to_owned(),
                handle: None,
                stopped: false,
                ended: false,
            },
        );
        drop(state);
        drop(evicted);
        Ok(match taken {
            Some(process) => Begun::Taken(process),
            None => Begun::New { fresh },
        })
    }

    /// The call's process is ready: Stop and `end` reach it through `handle` from now on. `Err`
    /// when one came first, which the call answers; it then still `finish`es.
    pub(crate) fn attach(&self, call_id: &str, handle: H) -> Result<(), Refusal> {
        let mut state = self.lock();
        let Some(slot) = state.calls.running.get_mut(call_id) else {
            return Err(Refusal::Ended);
        };
        if slot.ended {
            return Err(Refusal::Ended);
        }
        if slot.stopped {
            return Err(Refusal::Stopped);
        }
        slot.handle = Some(handle);
        Ok(())
    }

    /// The call is over. `kept` is the process if it is still good: it goes idle, unless its owner
    /// was ended meanwhile; otherwise (or with none) it is dropped, and what it held is lost.
    pub(crate) fn finish(&self, call_id: &str, kept: Option<T>) {
        let mut state = self.lock();
        let slot = state.calls.running.remove(call_id);
        let ended = slot.as_ref().is_none_or(|slot| slot.ended);
        let owner = slot.map(|slot| slot.owner);
        let dropped = match (owner, kept) {
            (Some(owner), Some(process)) if !ended => {
                state.lost.remove(&owner);
                state.idle.insert(owner, (process, Instant::now()));
                None
            }
            (owner, kept) => {
                state.lost.extend(owner);
                kept
            }
        };
        drop(state);
        drop(dropped);
    }

    /// The call's start failed: its slot is free again, and nothing is lost.
    pub(crate) fn release(&self, call_id: &str) {
        self.lock().calls.running.remove(call_id);
    }

    /// Stops the call running for `call_id`; whether one was. Otherwise the call, if it comes
    /// later, doesn't start (`CallTable`).
    pub(crate) fn cancel(&self, call_id: &str) -> bool {
        self.lock()
            .calls
            .cancel(call_id, |slot| match &slot.handle {
                Some(handle) => handle.stop(),
                None => {
                    slot.stopped = true;
                    true
                }
            })
    }

    /// Ends `owner`'s process, idle or in a call.
    pub(crate) fn end(&self, owner: &str) {
        let mut state = self.lock();
        let idle = state.idle.remove(owner);
        for slot in state
            .calls
            .running
            .values_mut()
            .filter(|slot| slot.owner == owner)
        {
            slot.end();
        }
        state.lost.insert(owner.to_owned());
        drop(state);
        drop(idle);
    }

    /// Ends every process: the machine locked, or its shell was turned off.
    pub(crate) fn end_all(&self) {
        let mut state = self.lock();
        let idle: Vec<(String, (T, Instant))> = state.idle.drain().collect();
        let mut owners: Vec<String> = idle.iter().map(|(owner, _)| owner.clone()).collect();
        for slot in state.calls.running.values_mut() {
            slot.end();
            owners.push(slot.owner.clone());
        }
        state.lost.extend(owners);
        drop(state);
        drop(idle);
    }

    /// Ends the processes unused for `IDLE_FOR` by `now`.
    pub(crate) fn reap(&self, now: Instant) {
        let mut state = self.lock();
        let stale: Vec<String> = state
            .idle
            .iter()
            .filter(|(_, (_, since))| now.saturating_duration_since(*since) >= IDLE_FOR)
            .map(|(owner, _)| owner.clone())
            .collect();
        let mut ended = Vec::new();
        for owner in stale {
            ended.extend(state.idle.remove(&owner));
            state.lost.insert(owner);
        }
        drop(state);
        drop(ended);
    }

    /// Whether `call_id` has attached its handle: it can be stopped and ended.
    #[cfg(test)]
    pub(crate) fn is_reachable(&self, call_id: &str) -> bool {
        let state = self.lock();
        state
            .calls
            .running
            .get(call_id)
            .is_some_and(|slot| slot.handle.is_some())
    }

    /// The owners with a process now, idle or in a call, sorted.
    pub(crate) fn owners(&self) -> Vec<String> {
        let state = self.lock();
        let mut owners: Vec<String> = state
            .idle
            .keys()
            .cloned()
            .chain(state.calls.running.values().map(|slot| slot.owner.clone()))
            .collect();
        owners.sort();
        owners.dedup();
        owners
    }
}

impl<H: Handle> Slot<H> {
    fn end(&mut self) {
        self.ended = true;
        if let Some(handle) = &self.handle {
            handle.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    use super::*;

    /// A call that counts what reaches it.
    #[derive(Default)]
    struct Reached {
        stopped: AtomicU32,
        ended: AtomicU32,
    }

    struct Watch(Arc<Reached>);

    impl Handle for Watch {
        fn stop(&self) -> bool {
            self.0.stopped.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn end(&self) {
            self.0.ended.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A process that notes when it is dropped.
    struct Process(&'static str, Arc<StdMutex<Vec<&'static str>>>);

    impl Drop for Process {
        fn drop(&mut self) {
            self.1.lock().unwrap().push(self.0);
        }
    }

    fn table(max: usize) -> Owned<Process, Watch> {
        Owned::new(max)
    }

    #[test]
    fn a_slot_is_held_from_begin_to_finish_and_the_limit_counts_it() {
        let (table, dropped) = (table(2), Arc::new(StdMutex::new(Vec::new())));
        assert!(matches!(
            table.begin("a", "1"),
            Ok(Begun::New { fresh: false })
        ));
        assert!(matches!(table.begin("b", "2"), Ok(Begun::New { .. })));
        assert!(matches!(table.begin("c", "3"), Err(Refusal::Full)));
        assert_eq!(
            table.owners(),
            ["a", "b"],
            "a call that is only starting counts"
        );
        table.release("2");
        table.finish("1", Some(Process("a", Arc::clone(&dropped))));
        assert!(matches!(table.begin("c", "3"), Ok(Begun::New { .. })));
        // The idle one is taken back by its owner, with no slot of its own to find.
        let taken = table.begin("a", "4");
        assert!(matches!(taken, Ok(Begun::Taken(_))));
        assert!(dropped.lock().unwrap().is_empty());
    }

    /// A table that evicts makes room for a new owner by ending the process idle longest, whose
    /// owner's next one is fresh; with every slot in a call, it refuses as any table does.
    #[test]
    fn an_evicting_table_ends_the_longest_idle_for_a_new_owner() {
        let (table, dropped) = (
            Owned::<Process, Watch>::evicting(2),
            Arc::new(StdMutex::new(Vec::new())),
        );
        for (owner, call) in [("a", "1"), ("b", "2")] {
            table.begin(owner, call).ok().unwrap();
            table.finish(call, Some(Process(owner, Arc::clone(&dropped))));
        }
        assert!(matches!(
            table.begin("c", "3"),
            Ok(Begun::New { fresh: false })
        ));
        assert_eq!(*dropped.lock().unwrap(), ["a"]);
        assert_eq!(table.owners(), ["b", "c"]);
        // Its owner holds it in a call.
        let held = table.begin("b", "4");
        assert!(matches!(held, Ok(Begun::Taken(_))));
        assert!(matches!(table.begin("a", "5"), Err(Refusal::Full)));
        table.finish("3", Some(Process("c", Arc::clone(&dropped))));
        assert!(matches!(
            table.begin("a", "5"),
            Ok(Begun::New { fresh: true })
        ));
        assert_eq!(*dropped.lock().unwrap(), ["a", "c"]);
    }

    #[test]
    fn a_stop_before_the_call_or_before_its_handle_stops_it_and_one_after_reaches_it() {
        let table = table(4);
        assert!(!table.cancel("early"));
        assert_eq!(table.begin("a", "early").err(), Some(Refusal::Stopped));

        assert!(matches!(table.begin("a", "1"), Ok(Begun::New { .. })));
        assert!(table.cancel("1"), "a call starting is stopped");
        let reached = Arc::new(Reached::default());
        assert_eq!(
            table.attach("1", Watch(Arc::clone(&reached))),
            Err(Refusal::Stopped)
        );

        assert!(matches!(table.begin("b", "2"), Ok(Begun::New { .. })));
        table.attach("2", Watch(Arc::clone(&reached))).unwrap();
        assert!(table.cancel("2"));
        assert_eq!(reached.stopped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ending_an_owner_reaches_its_call_and_drops_its_process_when_the_call_ends() {
        let (table, dropped) = (table(4), Arc::new(StdMutex::new(Vec::new())));
        table.begin("a", "1").ok().unwrap();
        let reached = Arc::new(Reached::default());
        table.attach("1", Watch(Arc::clone(&reached))).unwrap();
        table.end("a");
        assert_eq!(reached.ended.load(Ordering::SeqCst), 1);
        table.finish("1", Some(Process("a", Arc::clone(&dropped))));
        assert_eq!(*dropped.lock().unwrap(), ["a"]);
        assert!(table.owners().is_empty());
        assert!(matches!(
            table.begin("a", "2"),
            Ok(Begun::New { fresh: true })
        ));

        // Ended before its handle: the call is told when it attaches.
        table.end("a");
        assert_eq!(
            table.attach("2", Watch(Arc::new(Reached::default()))),
            Err(Refusal::Ended)
        );
    }

    #[test]
    fn idle_processes_end_with_end_all_and_after_a_day_and_the_next_one_is_fresh() {
        let (table, dropped) = (table(4), Arc::new(StdMutex::new(Vec::new())));
        for (owner, call) in [("a", "1"), ("b", "2")] {
            table.begin(owner, call).ok().unwrap();
            table.finish(call, Some(Process(owner, Arc::clone(&dropped))));
        }
        table.reap(Instant::now() + IDLE_FOR - Duration::from_secs(1));
        assert_eq!(table.owners(), ["a", "b"]);
        table.reap(Instant::now() + IDLE_FOR);
        assert!(table.owners().is_empty());
        assert_eq!(dropped.lock().unwrap().len(), 2);
        assert!(matches!(
            table.begin("a", "3"),
            Ok(Begun::New { fresh: true })
        ));
        table.finish("3", Some(Process("a", Arc::clone(&dropped))));
        table.end_all();
        assert!(table.owners().is_empty());
        assert_eq!(dropped.lock().unwrap().len(), 3);
    }
}
