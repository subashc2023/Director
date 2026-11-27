//! API keys, from two places. A key saved in the app belongs to a team and lives in SQLite
//! (`provider_keys`), sealed with AES-256-GCM under a master key in `<data dir>/secret.key`. The
//! environment (and the `.env` file loaded into it at startup) holds the deployment's own keys,
//! which only the operator's teams use (`Team::deployment_keys`). A team's saved key wins.
//!
//! A slot is named by its environment variable (`providers` lists them). Callers ask for a team's
//! key in a slot at request time with `get`, so a key saved in Settings applies to the next call
//! without a restart. A saved key that no longer opens (the master key was lost or replaced) is
//! unreadable, and nothing is used for its slot: falling back to the environment would quietly
//! use a different key than the one that was saved.
//!
//! Keys stay in memory as `Secret`s and never appear in logs, errors or API responses.

use std::collections::HashMap;
use std::fmt;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::RwLock;

use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use rusqlite::params;

use crate::db::Db;
use crate::poison::exit_on_poison;
use crate::providers::{self, KeySource};
use crate::secret::Secret;
use crate::teams::Team;

const MASTER_KEY_BYTES: usize = 32;
/// AES-GCM's authentication tag.
const TAG_BYTES: usize = 16;
/// Keys shorter than this show no last four characters: they would give most of the key away.
const MIN_CHARS_FOR_LAST4: usize = 8;

/// The key that seals saved keys. Never printed, logged or cloned.
pub struct MasterKey([u8; MASTER_KEY_BYTES]);

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl MasterKey {
    /// Reads the master key from `path`, creating the file with 32 random bytes if it doesn't
    /// exist. An existing file of another size is an error: it is never overwritten, because
    /// that would make every saved key unreadable. The file is readable by its owner only (on
    /// Unix; on Windows it has the data directory's permissions).
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        let io = |what: &str, err: std::io::Error| format!("{what} {}: {err}", path.display());
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(path) {
            Ok(mut file) => {
                let mut bytes = [0u8; MASTER_KEY_BYTES];
                getrandom::fill(&mut bytes)
                    .map_err(|err| format!("generating the master key: {err}"))?;
                if let Err(err) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
                    // A half-written file would be refused at the next start; this one is ours.
                    drop(file);
                    let _ = std::fs::remove_file(path);
                    return Err(io("writing", err));
                }
                tracing::info!(path = %path.display(), "created the master key for saved API keys");
                Ok(Self(bytes))
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let bytes = std::fs::read(path).map_err(|err| io("reading", err))?;
                let bytes: [u8; MASTER_KEY_BYTES] = bytes.try_into().map_err(|_| {
                    format!(
                        "{} must be exactly {MASTER_KEY_BYTES} bytes; restore it or move it \
                         away (saved API keys can't be opened without the original)",
                        path.display()
                    )
                })?;
                Ok(Self(bytes))
            }
            Err(err) => Err(io("creating", err)),
        }
    }

    fn aead(&self) -> RandomizedNonceKey {
        RandomizedNonceKey::new(&AES_256_GCM, &self.0).expect("32 bytes is an AES-256 key")
    }

    /// `value` sealed for the slot `name`: a random 12-byte nonce, then the ciphertext and tag.
    /// The slot name is the associated data, so a sealed value can't be moved to another slot.
    /// The team isn't: whoever can write the database can also change who is in a team, so tying
    /// a sealed value to its team would stop nobody.
    fn seal(&self, name: &str, value: &str) -> Vec<u8> {
        let mut data = value.as_bytes().to_vec();
        let nonce = self
            .aead()
            .seal_in_place_append_tag(Aad::from(name.as_bytes()), &mut data)
            .expect("AES-GCM seals a short value");
        let mut sealed = nonce.as_ref().to_vec();
        sealed.extend_from_slice(&data);
        sealed
    }

    /// The key `sealed` holds for the slot `name`, or `None` if it doesn't open: wrong master
    /// key, wrong slot, damaged or not a key.
    fn open(&self, name: &str, sealed: &[u8]) -> Option<Secret> {
        if sealed.len() < NONCE_LEN + TAG_BYTES {
            return None;
        }
        let (nonce, rest) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let mut data = rest.to_vec();
        let plain = self
            .aead()
            .open_in_place(nonce, Aad::from(name.as_bytes()), &mut data)
            .ok()?;
        String::from_utf8(plain.to_vec()).ok().map(Secret::new)
    }
}

enum Saved {
    Open(Secret),
    /// A row exists but doesn't open.
    Unreadable,
}

/// Where a slot's key comes from, for the API.
pub struct KeyState {
    pub source: KeySource,
    pub last4: Option<String>,
    pub in_environment: bool,
}

/// Saved keys by team id, then slot name; a slot with nothing saved is absent.
type SavedKeys = HashMap<i64, HashMap<String, Saved>>;

pub struct Keys {
    db: Db,
    master: MasterKey,
    /// The deployment's keys, read once at startup (after `.env`), by slot name.
    environment: HashMap<String, Secret>,
    /// Held only briefly, never across an await.
    saved: RwLock<SavedKeys>,
    /// Serializes saves, removals and reloads, so the database and `saved` can't end up
    /// disagreeing.
    writes: tokio::sync::Mutex<()>,
}

impl Keys {
    /// The environment's value for every slot. A slot that is set but blank, or not UTF-8, is an
    /// error naming the variable.
    pub fn read_environment() -> Result<HashMap<String, Secret>, String> {
        let mut found = HashMap::new();
        for (_, key) in providers::key_slots() {
            if let Some(secret) = Secret::from_env(key.name)? {
                found.insert(key.name.to_owned(), secret);
            }
        }
        Ok(found)
    }

    /// Opens the saved keys with `master`. A row that doesn't open is unreadable, not an error;
    /// a row for a slot this build doesn't know is left alone, and so is one no team has claimed.
    pub async fn load(
        db: Db,
        master: MasterKey,
        environment: HashMap<String, Secret>,
    ) -> rusqlite::Result<Self> {
        let saved = read_saved(&db, &master).await?;
        Ok(Self {
            db,
            master,
            environment,
            saved: RwLock::new(saved),
            writes: tokio::sync::Mutex::new(()),
        })
    }

    /// Reads the saved keys again, as `load` does: after the first sign-up gave the keys no team
    /// had claimed to its own (`teams::adopt_unclaimed`).
    pub async fn reload(&self) -> rusqlite::Result<()> {
        let _write = self.writes.lock().await;
        let saved = read_saved(&self.db, &self.master).await?;
        *self
            .saved
            .write()
            .unwrap_or_else(|_| exit_on_poison("the key store lock")) = saved;
        Ok(())
    }

    /// `value`, a secret of Director's own rather than a team's (the push key), sealed under the
    /// master key for `name`.
    pub fn seal_own(&self, name: &str, value: &str) -> Vec<u8> {
        self.master.seal(name, value)
    }

    /// What `seal_own` sealed for `name`, or `None` if it doesn't open.
    pub fn open_own(&self, name: &str, sealed: &[u8]) -> Option<Secret> {
        self.master.open(name, sealed)
    }

    fn saved(&self) -> std::sync::RwLockReadGuard<'_, SavedKeys> {
        // Nothing runs while holding the lock that could panic.
        self.saved
            .read()
            .unwrap_or_else(|_| exit_on_poison("the key store lock"))
    }

    /// The key `team` uses for slot `name` right now: its saved one, else the deployment's when
    /// the team uses those. `None` when there is neither or the saved one is unreadable.
    pub fn get(&self, team: Team, name: &str) -> Option<Secret> {
        match self.saved().get(&team.id).and_then(|slots| slots.get(name)) {
            Some(Saved::Open(secret)) => Some(secret.clone()),
            Some(Saved::Unreadable) => None,
            None if team.deployment_keys => self.environment.get(name).cloned(),
            None => None,
        }
    }

    /// Where the key `team` uses for slot `name` comes from, and its last four characters. A
    /// team that doesn't use the deployment's keys never learns whether the environment has one.
    pub fn state(&self, team: Team, name: &str) -> KeyState {
        let environment = self.environment.get(name).filter(|_| team.deployment_keys);
        let (source, value) = match self.saved().get(&team.id).and_then(|slots| slots.get(name)) {
            Some(Saved::Open(secret)) => (KeySource::Saved, Some(secret.clone())),
            Some(Saved::Unreadable) => (KeySource::Unreadable, None),
            None => match environment {
                Some(secret) => (KeySource::Environment, Some(secret.clone())),
                None => (KeySource::Missing, None),
            },
        };
        KeyState {
            source,
            last4: value.as_ref().and_then(|secret| last4(secret.expose())),
            in_environment: environment.is_some(),
        }
    }

    /// Whether the environment sets slot `name`, for the startup log.
    pub fn in_environment(&self, name: &str) -> bool {
        self.environment.contains_key(name)
    }

    /// Saves `key` (already checked by `providers::check_key`) as `team`'s for the slot `name`,
    /// replacing what the team had saved. It is used from the next call on.
    pub async fn save(&self, team: Team, name: &str, key: &str) -> rusqlite::Result<()> {
        let _write = self.writes.lock().await;
        let sealed = self.master.seal(name, key);
        let slot = name.to_owned();
        self.db
            .call(move |conn| {
                conn.execute(
                    "INSERT INTO provider_keys (team_id, name, sealed) VALUES (?1, ?2, ?3)
                     ON CONFLICT (team_id, name) DO UPDATE SET sealed = excluded.sealed,
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                    params![team.id, slot, sealed],
                )
            })
            .await?;
        let secret = Secret::new(key.to_owned());
        self.saved
            .write()
            .unwrap_or_else(|_| exit_on_poison("the key store lock"))
            .entry(team.id)
            .or_default()
            .insert(name.to_owned(), Saved::Open(secret));
        Ok(())
    }

    /// Forgets `team`'s saved key in slot `name`, so the deployment's (if the team uses those)
    /// applies again.
    pub async fn remove(&self, team: Team, name: &str) -> rusqlite::Result<()> {
        let _write = self.writes.lock().await;
        let slot = name.to_owned();
        self.db
            .call(move |conn| {
                conn.execute(
                    "DELETE FROM provider_keys WHERE team_id = ?1 AND name = ?2",
                    params![team.id, slot],
                )
            })
            .await?;
        if let Some(slots) = self
            .saved
            .write()
            .unwrap_or_else(|_| exit_on_poison("the key store lock"))
            .get_mut(&team.id)
        {
            slots.remove(name);
        }
        Ok(())
    }

    /// Keys with a random master key, over `db`, whose environment is `environment` (slot name,
    /// value).
    #[cfg(test)]
    pub fn for_test(db: Db, environment: &[(&str, &str)]) -> Self {
        let mut master = [0u8; MASTER_KEY_BYTES];
        getrandom::fill(&mut master).unwrap();
        Self {
            db,
            master: MasterKey(master),
            environment: environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), Secret::for_test(value)))
                .collect(),
            saved: RwLock::new(HashMap::new()),
            writes: tokio::sync::Mutex::new(()),
        }
    }

    /// `for_test` over a database of its own, for tests that never look at the database. Its one
    /// account is the operator, so keys save for `Team::FIRST`.
    #[cfg(test)]
    pub fn detached(environment: &[(&str, &str)]) -> std::sync::Arc<Self> {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            crate::sessions::tests::insert_user(conn, "operator@example.com");
            Ok(())
        })
        .unwrap();
        std::sync::Arc::new(Self::for_test(db, environment))
    }
}

/// Every team's saved keys, opened with `master`; see `Keys::load`.
async fn read_saved(db: &Db, master: &MasterKey) -> rusqlite::Result<SavedKeys> {
    let rows: Vec<(i64, String, Vec<u8>)> = db
        .call(|conn| {
            conn.prepare(
                "SELECT team_id, name, sealed FROM provider_keys WHERE team_id IS NOT NULL",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect()
        })
        .await?;
    let mut saved = SavedKeys::new();
    for (team, name, sealed) in rows {
        if providers::find_key(&name).is_none() {
            continue;
        }
        let state = match master.open(&name, &sealed) {
            Some(secret) => Saved::Open(secret),
            None => Saved::Unreadable,
        };
        saved.entry(team).or_default().insert(name, state);
    }
    Ok(saved)
}

/// The last four characters, for a key long enough that they don't give it away.
fn last4(key: &str) -> Option<String> {
    let chars: Vec<char> = key.chars().collect();
    (chars.len() >= MIN_CHARS_FOR_LAST4).then(|| chars[chars.len() - 4..].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const API: &str = "OPENROUTER_API_KEY";
    const MANAGEMENT: &str = "OPENROUTER_MANAGEMENT_KEY";

    fn master(byte: u8) -> MasterKey {
        MasterKey([byte; MASTER_KEY_BYTES])
    }

    /// Keys over `db`, opened with `master` and the given environment, as at startup.
    async fn load(db: &Db, master: MasterKey, environment: &[(&str, &str)]) -> Keys {
        let environment = environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Secret::for_test(value)))
            .collect();
        Keys::load(db.clone(), master, environment).await.unwrap()
    }

    /// A database with two accounts: the operator, whose team is `Team::FIRST`, and another,
    /// whose team is returned.
    async fn two_teams() -> (Db, Team) {
        let db = Db::open_in_memory().unwrap();
        let other = db
            .call(|conn| {
                let first = crate::sessions::tests::insert_user(conn, "ann@example.com");
                assert_eq!(crate::teams::personal(conn, first)?, Some(Team::FIRST));
                let other = crate::sessions::tests::insert_user(conn, "bob@example.com");
                Ok(crate::teams::personal(conn, other)?.unwrap())
            })
            .await
            .unwrap();
        (db, other)
    }

    #[test]
    fn a_sealed_key_opens_with_the_same_master_key_and_slot() {
        let sealed = master(7).seal(API, "sk-or-v1-secret");
        assert_eq!(
            master(7).open(API, &sealed).unwrap().expose(),
            "sk-or-v1-secret"
        );
        // A random nonce: sealing the same value twice gives different bytes.
        assert_ne!(sealed, master(7).seal(API, "sk-or-v1-secret"));
        // The layout: 12-byte nonce, ciphertext of the same length as the key, 16-byte tag.
        assert_eq!(sealed.len(), 12 + "sk-or-v1-secret".len() + 16);
        assert!(
            !sealed
                .windows(b"secret".len())
                .any(|window| window == b"secret")
        );
    }

    #[test]
    fn a_wrong_master_key_a_wrong_slot_or_damage_does_not_open() {
        let sealed = master(7).seal(API, "sk-one");
        assert!(master(8).open(API, &sealed).is_none());
        assert!(master(7).open(MANAGEMENT, &sealed).is_none());
        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(master(7).open(API, &damaged).is_none());
        for short in [&sealed[..0], &sealed[..27]] {
            assert!(master(7).open(API, short).is_none());
        }
    }

    #[test]
    fn the_master_key_file_is_created_once_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.key");
        let first = MasterKey::load_or_create(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 32);
        assert_eq!(bytes, first.0);
        // Loading again gives the same key and leaves the file alone.
        assert_eq!(MasterKey::load_or_create(&path).unwrap().0, first.0);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // A file of another size is an error, and stays as it was.
        let odd = dir.path().join("odd.key");
        std::fs::write(&odd, b"too short").unwrap();
        let err = MasterKey::load_or_create(&odd).unwrap_err();
        assert!(err.contains("exactly 32 bytes"), "{err}");
        assert_eq!(std::fs::read(&odd).unwrap(), b"too short");
    }

    #[tokio::test]
    async fn a_saved_key_wins_over_the_environment_and_removing_it_falls_back() {
        let (db, _) = two_teams().await;
        let team = Team::FIRST;
        let keys = load(&db, master(1), &[(API, "sk-env-1234567")]).await;
        assert_eq!(keys.get(team, API).unwrap().expose(), "sk-env-1234567");
        assert!(matches!(
            keys.state(team, API).source,
            KeySource::Environment
        ));

        keys.save(team, API, "sk-saved-abcdefg").await.unwrap();
        assert_eq!(keys.get(team, API).unwrap().expose(), "sk-saved-abcdefg");
        let state = keys.state(team, API);
        assert!(matches!(state.source, KeySource::Saved));
        assert_eq!(state.last4.as_deref(), Some("defg"));
        assert!(state.in_environment);

        keys.remove(team, API).await.unwrap();
        assert_eq!(keys.get(team, API).unwrap().expose(), "sk-env-1234567");
        assert!(matches!(
            keys.state(team, API).source,
            KeySource::Environment
        ));
        // Another slot was never touched.
        assert!(keys.get(team, MANAGEMENT).is_none());
        assert!(matches!(
            keys.state(team, MANAGEMENT).source,
            KeySource::Missing
        ));
    }

    #[tokio::test]
    async fn a_teams_saved_key_is_its_own_and_only_the_operator_uses_the_environment() {
        let (db, other) = two_teams().await;
        let keys = load(&db, master(1), &[(API, "sk-env-1234567")]).await;
        // The other team neither uses nor learns of the deployment's key.
        assert!(keys.get(other, API).is_none());
        let state = keys.state(other, API);
        assert!(matches!(state.source, KeySource::Missing));
        assert!(!state.in_environment);

        keys.save(other, API, "sk-other-abcdefg").await.unwrap();
        assert_eq!(keys.get(other, API).unwrap().expose(), "sk-other-abcdefg");
        assert_eq!(
            keys.get(Team::FIRST, API).unwrap().expose(),
            "sk-env-1234567"
        );
        // Removing the operator's own key leaves the other team's alone, and the reverse.
        keys.save(Team::FIRST, API, "sk-first-1234567")
            .await
            .unwrap();
        keys.remove(Team::FIRST, API).await.unwrap();
        assert_eq!(keys.get(other, API).unwrap().expose(), "sk-other-abcdefg");
        keys.remove(other, API).await.unwrap();
        assert!(keys.get(other, API).is_none());

        // After a restart each team still has its own.
        keys.save(other, API, "sk-other-abcdefg").await.unwrap();
        let restarted = load(&db, master(1), &[]).await;
        assert_eq!(
            restarted.get(other, API).unwrap().expose(),
            "sk-other-abcdefg"
        );
        assert!(restarted.get(Team::FIRST, API).is_none());
    }

    #[tokio::test]
    async fn a_reload_reads_keys_a_team_was_given_meanwhile() {
        let (db, other) = two_teams().await;
        let keys = load(&db, master(1), &[]).await;
        keys.save(other, API, "sk-other-abcdefg").await.unwrap();
        db.call(|conn| conn.execute("UPDATE provider_keys SET team_id = NULL", []))
            .await
            .unwrap();
        // Unclaimed, a key belongs to no team.
        keys.reload().await.unwrap();
        assert!(keys.get(other, API).is_none());
        db.call(|conn| conn.execute("UPDATE provider_keys SET team_id = 1", []))
            .await
            .unwrap();
        keys.reload().await.unwrap();
        assert_eq!(
            keys.get(Team::FIRST, API).unwrap().expose(),
            "sk-other-abcdefg"
        );
    }

    #[tokio::test]
    async fn saved_keys_survive_a_restart_and_a_lost_master_key_makes_them_unreadable() {
        let (db, _) = two_teams().await;
        let team = Team::FIRST;
        load(&db, master(1), &[])
            .await
            .save(team, API, "sk-saved-abcdefg")
            .await
            .unwrap();

        let restarted = load(&db, master(1), &[]).await;
        assert_eq!(
            restarted.get(team, API).unwrap().expose(),
            "sk-saved-abcdefg"
        );

        // The same database under another master key: the row is there but doesn't open, and the
        // environment's key is not used in its place.
        let replaced = load(&db, master(2), &[(API, "sk-env-1234567")]).await;
        assert!(replaced.get(team, API).is_none());
        let state = replaced.state(team, API);
        assert!(matches!(state.source, KeySource::Unreadable));
        assert_eq!(state.last4, None);
        assert!(state.in_environment);

        // Saving again repairs it; removing clears it.
        replaced.save(team, API, "sk-new-key-123456").await.unwrap();
        assert_eq!(
            replaced.get(team, API).unwrap().expose(),
            "sk-new-key-123456"
        );
        replaced.remove(team, API).await.unwrap();
        assert_eq!(replaced.get(team, API).unwrap().expose(), "sk-env-1234567");
    }

    #[tokio::test]
    async fn a_sealed_value_moved_to_another_slot_is_unreadable_there() {
        let (db, _) = two_teams().await;
        let team = Team::FIRST;
        load(&db, master(1), &[])
            .await
            .save(team, API, "sk-saved-abcdefg")
            .await
            .unwrap();
        db.call(|conn| {
            conn.execute(
                "UPDATE provider_keys SET name = 'OPENROUTER_MANAGEMENT_KEY'",
                [],
            )
        })
        .await
        .unwrap();
        let keys = load(&db, master(1), &[]).await;
        assert!(keys.get(team, MANAGEMENT).is_none());
        assert!(matches!(
            keys.state(team, MANAGEMENT).source,
            KeySource::Unreadable
        ));
    }

    #[test]
    fn short_keys_show_no_last_four_characters() {
        assert_eq!(last4("sk-or-v1-abcd").as_deref(), Some("abcd"));
        assert_eq!(last4("12345678").as_deref(), Some("5678"));
        assert_eq!(last4("1234567"), None);
        assert_eq!(last4(""), None);
    }

    #[test]
    fn the_master_key_never_prints() {
        assert_eq!(format!("{:?}", master(9)), "[redacted]");
    }
}
