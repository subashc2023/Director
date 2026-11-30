//! A machine's lock (`plans/machine-trust.md`, piece 2). While it is locked, the machine runs
//! no tool, loads no instructions and makes no folder, whatever its server asks. Only its
//! owner's passkey opens it, checked here against the public keys pinned at the computer
//! (`director-machine lock on`), for a window measured on this machine's own monotonic clock.
//! A server can't add a key, lengthen the window or replay an answer: each challenge is this
//! machine's own, used once, within 2 minutes. Every use of webauthn-rs in this crate is here.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use webauthn_rs::prelude::{
    Passkey, PasskeyAuthentication, PublicKeyCredential, RequestChallengeResponse, Url, Webauthn,
    WebauthnBuilder,
};

#[cfg(any(test, feature = "test-passkey"))]
pub mod soft;

/// An unlock's window when `--hours` isn't given.
pub const DEFAULT_HOURS: u32 = 12;
/// The longest window `--hours` may set.
pub const MAX_HOURS: u32 = 72;
/// How long a challenge may wait for its answer.
const CHALLENGE_FOR: Duration = Duration::from_secs(2 * 60);
/// Most challenges waiting at once; past it, a new one is refused.
const MAX_CHALLENGES: usize = 4;

/// A machine's lock, as it reports it (`Hello`, `Changed`, `Answer::Lock`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
pub enum LockState {
    /// No lock: the machine has none.
    #[default]
    Off,
    Locked,
    /// Unlocked for this many more seconds, by the machine's own clock.
    Unlocked {
        for_secs: u64,
    },
}

/// One of the owner's passkeys as a machine pins it (`GET /api/machine/passkeys`, then
/// `machine.json`): the public key, and what the owner called it, to recognize it by.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccountPasskey {
    pub name: String,
    /// When it was added to the account. UTC, RFC 3339.
    pub created_at: String,
    pub passkey: Passkey,
}

/// A challenge the machine issued, to sign with a pinned passkey (`Op::UnlockStart`).
#[derive(Debug, Serialize, Deserialize)]
pub struct Challenge {
    /// For `Op::UnlockFinish`, within 2 minutes.
    pub id: u64,
    /// For `navigator.credentials.get`, as JSON.
    pub options: RequestChallengeResponse,
}

pub struct Lock {
    webauthn: Webauthn,
    passkeys: Vec<Passkey>,
    window: Duration,
    /// What it was made from, to tell a reloaded lock that is the same from one that changed.
    made_from: String,
    state: Mutex<State>,
}

impl std::fmt::Debug for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lock")
            .field("passkeys", &self.passkeys.len())
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct State {
    /// Until when it is open; `None`: locked.
    open_until: Option<Instant>,
    /// Challenges issued and not answered, with when each was issued.
    challenges: HashMap<u64, (Instant, PasskeyAuthentication)>,
    next_challenge: u64,
}

impl Lock {
    /// A lock opened by any of `passkeys` (at least one), made for the server at `server` (the
    /// config's origin: its https URL, or `http://localhost:<port>`, where the owner's browser
    /// signs), open for `hours` (1 to 72) per unlock, pinned at `pinned_at` (Unix time in ms, when
    /// `lock on` pinned them). It starts locked. Refused, saying why, when `server` has no domain
    /// name, since a passkey belongs to one.
    pub fn new(
        server: &str,
        passkeys: Vec<Passkey>,
        hours: u32,
        pinned_at: u64,
    ) -> Result<Lock, String> {
        if !(1..=MAX_HOURS).contains(&hours) {
            return Err(format!(
                "an unlock lasts 1 to {MAX_HOURS} hours, not {hours}"
            ));
        }
        if passkeys.is_empty() {
            return Err("a lock needs at least one passkey to open it".to_owned());
        }
        let url = Url::parse(server).map_err(|err| format!("{server} isn't a URL: {err}"))?;
        let Some(rp_id) = url.domain() else {
            return Err(format!(
                "{server} has no domain name, and passkeys belong to one; join the server by its \
                 https address, or http://localhost"
            ));
        };
        let webauthn = WebauthnBuilder::new(rp_id, &url)
            .and_then(|builder| builder.rp_name("Director").build())
            .map_err(|err| format!("passkeys can't be used for {server}: {err}"))?;
        let made_from = serde_json::to_string(&(server, &passkeys, hours, pinned_at))
            .expect("a lock's settings always serialize");
        Ok(Lock {
            webauthn,
            passkeys,
            window: Duration::from_secs(u64::from(hours) * 3600),
            made_from,
            state: Mutex::new(State::default()),
        })
    }

    /// Whether `other` was made from the same server, passkeys, hours and pin: then a reload
    /// keeps this one, and with it its unlock. Pinning again (`lock on`) makes another, which
    /// starts locked.
    pub fn is_same(&self, other: &Lock) -> bool {
        self.made_from == other.made_from
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("the lock's state is never poisoned")
    }

    /// Whether it is open at `now`.
    pub fn is_open(&self, now: Instant) -> bool {
        self.state().open_until.is_some_and(|until| now < until)
    }

    /// How it stands at `now`, as the machine reports it.
    pub fn report(&self, now: Instant) -> LockState {
        match self.state().open_until {
            Some(until) if now < until => LockState::Unlocked {
                for_secs: (until - now).as_secs_f64().ceil() as u64,
            },
            _ => LockState::Locked,
        }
    }

    /// A new challenge for one of the pinned passkeys to sign. Refused while `MAX_CHALLENGES`
    /// issued in the last 2 minutes are unanswered.
    pub fn challenge(&self, now: Instant) -> Result<Challenge, String> {
        let mut state = self.state();
        state
            .challenges
            .retain(|_, (issued, _)| now.duration_since(*issued) < CHALLENGE_FOR);
        if state.challenges.len() >= MAX_CHALLENGES {
            return Err(
                "too many unlocks are waiting on this machine; try again in 2 minutes".to_owned(),
            );
        }
        let (options, pending) = self
            .webauthn
            .start_passkey_authentication(&self.passkeys)
            .map_err(|err| format!("starting an unlock failed: {err}"))?;
        state.next_challenge += 1;
        let id = state.next_challenge;
        state.challenges.insert(id, (now, pending));
        Ok(Challenge { id, options })
    }

    /// Opens the lock until `now` plus its window, if `credential` answers challenge `id`:
    /// issued here less than 2 minutes before, signed by a pinned passkey for this server's
    /// origin, with the user verified. The challenge is used up either way. Why not, otherwise.
    pub fn unlock(
        &self,
        id: u64,
        credential: &PublicKeyCredential,
        now: Instant,
    ) -> Result<LockState, String> {
        let mut state = self.state();
        let pending = state
            .challenges
            .remove(&id)
            .filter(|(issued, _)| now.duration_since(*issued) < CHALLENGE_FOR)
            .map(|(_, pending)| pending)
            .ok_or("that unlock expired or was used; start it again")?;
        self.webauthn
            .finish_passkey_authentication(credential, &pending)
            .map_err(|err| format!("the passkey didn't open this machine: {err}"))?;
        state.open_until = Some(now + self.window);
        drop(state);
        Ok(self.report(now))
    }

    /// Whether its window ended by `now` and this wasn't said yet: true once per unlock, after
    /// which it is locked as `close` leaves it. What runs is then stopped, as a Lock now does
    /// (`protocol::end_if_locked`).
    pub fn window_ended(&self, now: Instant) -> bool {
        let mut state = self.state();
        let ended = state.open_until.is_some_and(|until| now >= until);
        if ended {
            state.open_until = None;
        }
        ended
    }

    /// Locks it now.
    pub fn close(&self) {
        self.state().open_until = None;
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    use super::soft::SoftPasskey;
    use super::*;

    const SERVER: &str = "http://localhost:7787";

    /// A passkey registered for `SERVER`, as the account would hold it, and the soft
    /// authenticator that holds its key.
    fn registered() -> (Passkey, SoftPasskey) {
        let (soft, passkey) = SoftPasskey::enroll(SERVER);
        (passkey, soft)
    }

    fn answer(soft: &mut SoftPasskey, challenge: &Challenge) -> PublicKeyCredential {
        let options = serde_json::to_value(&challenge.options).unwrap();
        serde_json::from_value(soft.sign(&options)).unwrap()
    }

    #[test]
    fn a_pinned_passkey_opens_it_for_its_window_and_no_longer() {
        let (passkey, mut soft) = registered();
        let lock = Lock::new(SERVER, vec![passkey], 12, 0).unwrap();
        let start = Instant::now();
        assert!(!lock.is_open(start));
        assert_eq!(lock.report(start), LockState::Locked);
        let challenge = lock.challenge(start).unwrap();
        let state = lock
            .unlock(challenge.id, &answer(&mut soft, &challenge), start)
            .unwrap();
        assert_eq!(
            state,
            LockState::Unlocked {
                for_secs: 12 * 3600
            }
        );
        let twelve_hours = Duration::from_secs(12 * 3600);
        assert!(lock.is_open(start + twelve_hours - Duration::from_millis(1)));
        assert_eq!(
            lock.report(start + twelve_hours - Duration::from_millis(1)),
            LockState::Unlocked { for_secs: 1 }
        );
        assert!(!lock.is_open(start + twelve_hours));
        assert_eq!(lock.report(start + twelve_hours), LockState::Locked);
        // Locking closes it at once.
        let challenge = lock.challenge(start).unwrap();
        lock.unlock(challenge.id, &answer(&mut soft, &challenge), start)
            .unwrap();
        lock.close();
        assert!(!lock.is_open(start));
        // Its window's end is told once, then it is simply locked; a lock closed by hand has
        // no end to tell.
        assert!(!lock.window_ended(start + twelve_hours));
        let challenge = lock.challenge(start).unwrap();
        lock.unlock(challenge.id, &answer(&mut soft, &challenge), start)
            .unwrap();
        assert!(!lock.window_ended(start + twelve_hours - Duration::from_millis(1)));
        assert!(lock.window_ended(start + twelve_hours));
        assert!(!lock.window_ended(start + twelve_hours));
        assert_eq!(lock.report(start), LockState::Locked);
    }

    #[test]
    fn every_bad_unlock_is_refused_and_leaves_it_locked() {
        let (passkey, mut soft) = registered();
        let lock = Lock::new(SERVER, vec![passkey], 1, 0).unwrap();
        let start = Instant::now();
        let refused = |lock: &Lock, id: u64, credential: PublicKeyCredential, at: Instant| {
            let err = lock.unlock(id, &credential, at).unwrap_err();
            assert!(!lock.is_open(at), "{err}");
            err
        };

        // A challenge answered twice, or after 2 minutes.
        let challenge = lock.challenge(start).unwrap();
        let signed = answer(&mut soft, &challenge);
        let reused = serde_json::from_value(serde_json::to_value(&signed).unwrap()).unwrap();
        lock.unlock(challenge.id, &signed, start).unwrap();
        lock.close();
        assert!(refused(&lock, challenge.id, reused, start).contains("expired or was used"));
        let challenge = lock.challenge(start).unwrap();
        let late = answer(&mut soft, &challenge);
        assert!(refused(&lock, challenge.id, late, start + CHALLENGE_FOR).contains("expired"));

        // A key that isn't pinned.
        let (_, mut stranger) = registered();
        let challenge = lock.challenge(start).unwrap();
        let theirs = answer(&mut stranger, &challenge);
        refused(&lock, challenge.id, theirs, start);

        // Another origin, or without the user verifying.
        soft.origin = "http://evil.localhost:7787".to_owned();
        let challenge = lock.challenge(start).unwrap();
        let elsewhere = answer(&mut soft, &challenge);
        refused(&lock, challenge.id, elsewhere, start);
        soft.origin = SERVER.to_owned();
        soft.verifies = false;
        let challenge = lock.challenge(start).unwrap();
        let unverified = answer(&mut soft, &challenge);
        refused(&lock, challenge.id, unverified, start);
        soft.verifies = true;

        // A changed signature.
        let challenge = lock.challenge(start).unwrap();
        let mut forged = serde_json::to_value(answer(&mut soft, &challenge)).unwrap();
        let mut signature = URL_SAFE_NO_PAD
            .decode(forged["response"]["signature"].as_str().unwrap())
            .unwrap();
        // A bit inside the signature's first integer.
        signature[10] ^= 1;
        forged["response"]["signature"] = URL_SAFE_NO_PAD.encode(signature).into();
        refused(
            &lock,
            challenge.id,
            serde_json::from_value(forged).unwrap(),
            start,
        );

        // At most 4 waiting; old ones make room.
        for _ in 0..MAX_CHALLENGES {
            lock.challenge(start).unwrap();
        }
        assert!(lock.challenge(start).unwrap_err().contains("too many"));
        assert!(lock.challenge(start + CHALLENGE_FOR).is_ok());
    }

    #[test]
    fn a_lock_needs_passkeys_a_domain_and_hours_from_1_to_72() {
        let (passkey, _) = registered();
        for (server, passkeys, hours, says) in [
            (SERVER, vec![passkey.clone()], 0, "1 to 72 hours"),
            (SERVER, vec![passkey.clone()], 73, "1 to 72 hours"),
            (SERVER, vec![], 12, "at least one passkey"),
            (
                "http://127.0.0.1:7787",
                vec![passkey.clone()],
                12,
                "no domain name",
            ),
            ("not a url", vec![passkey.clone()], 12, "isn't a URL"),
        ] {
            let err = Lock::new(server, passkeys, hours, 0).unwrap_err();
            assert!(err.contains(says), "{server} {hours}: {err}");
        }
        // The same settings make the same lock; other hours or keys don't, nor pinning again.
        let a = Lock::new(SERVER, vec![passkey.clone()], 12, 0).unwrap();
        assert!(a.is_same(&Lock::new(SERVER, vec![passkey.clone()], 12, 0).unwrap()));
        assert!(!a.is_same(&Lock::new(SERVER, vec![passkey.clone()], 13, 0).unwrap()));
        assert!(!a.is_same(&Lock::new(SERVER, vec![passkey.clone()], 12, 1).unwrap()));
        let (other, _) = registered();
        assert!(!a.is_same(&Lock::new(SERVER, vec![passkey, other], 12, 0).unwrap()));
    }

    #[test]
    fn its_state_crosses_as_json_tagged_with_state() {
        for (state, json) in [
            (LockState::Off, serde_json::json!({ "state": "off" })),
            (LockState::Locked, serde_json::json!({ "state": "locked" })),
            (
                LockState::Unlocked { for_secs: 5 },
                serde_json::json!({ "state": "unlocked", "for_secs": 5 }),
            ),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), json);
            assert_eq!(serde_json::from_value::<LockState>(json).unwrap(), state);
        }
    }
}
