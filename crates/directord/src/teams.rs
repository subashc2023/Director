//! Organizations and teams. Every account has a personal org with one team, "Personal", made in
//! its sign-up transaction; saved keys, projects and chats belong to a team (migration 20). A
//! route finds the caller's team with the `Team` extractor, which `http::authenticate` fills in
//! from the login and the request's `?team=`; a chat uses its own team (`sessions::team`).
//! `orgs` changes who is in what.
//!
//! The first account's personal org is the operator's (`orgs.operator`): its teams use the
//! deployment's own keys (the environment and `.env`), and only that account may use "This
//! computer".
//!
//! An account may use a team it is in, and every team of an org it owns or administers (it could
//! add itself to any of them anyway). Every query here that finds a team for an account holds it
//! to that rule.

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::auth::UserId;
use crate::http::ApiError;

/// The name of a personal org and of its team.
const PERSONAL: &str = "Personal";

/// A team whose keys pay for a call, as found for an account that may use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Team {
    pub id: i64,
    /// Whether a key slot it has nothing saved in uses the deployment's own key: only the
    /// operator's teams do.
    pub deployment_keys: bool,
    /// Whether that account owns or administers the team's org, so may change the team's keys
    /// and see what it spends (`managed`).
    pub manages: bool,
}

impl Team {
    /// This team, if the account it was found for manages it; else 403.
    pub fn managed(self) -> Result<Self, ApiError> {
        if self.manages {
            Ok(self)
        } else {
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "only the owners and admins of this team's organization can do that",
            ))
        }
    }
}

/// The team a signed-in caller asked for with `?team=<id>`, else their personal team
/// (`personal`). `http::authenticate` has already answered 404 for a team they may not use.
impl<S: Send + Sync> FromRequestParts<S> for Team {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts.extensions.get::<Team>().copied().ok_or_else(|| {
            // Sign-up makes the team in the account's own transaction, and migration 20 made one
            // for every earlier account: only a damaged database gets here.
            tracing::error!("a signed-in account has no team");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        })
    }
}

fn team_from_row(row: &Row) -> rusqlite::Result<Team> {
    Ok(Team {
        id: row.get(0)?,
        deployment_keys: row.get(1)?,
        manages: row.get(2)?,
    })
}

/// Team `team`, if `user` may use it: they are in it, or own or administer its org.
pub fn usable(conn: &Connection, user: UserId, team: i64) -> rusqlite::Result<Option<Team>> {
    conn.query_row(
        "SELECT t.id, o.operator, m.role IN ('owner', 'admin') AS manages
         FROM teams t
         JOIN orgs o ON o.id = t.org_id
         JOIN org_members m ON m.org_id = t.org_id AND m.user_id = ?1
         WHERE t.id = ?2
           AND (manages OR EXISTS (
                SELECT 1 FROM team_members tm WHERE tm.team_id = t.id AND tm.user_id = ?1))",
        params![user.0, team],
        team_from_row,
    )
    .optional()
}

/// Makes `user`'s personal org and its team, with `user` as the org's owner and the team's
/// member; `operator` marks the org as the operator's. Run it in the sign-up transaction.
///
/// An org already personal to this id is completed rather than made again: deleting an account's
/// row by hand with foreign keys off (the README's lost-password step, in the sqlite3 shell)
/// leaves the org behind, and the next account gets the same id.
pub fn ensure_personal(conn: &Connection, user: UserId, operator: bool) -> rusqlite::Result<Team> {
    let org: i64 = conn.query_row(
        "INSERT INTO orgs (name, personal_of, operator) VALUES (?1, ?2, ?3)
         ON CONFLICT (personal_of) DO UPDATE SET operator = MAX(operator, excluded.operator)
         RETURNING id",
        params![PERSONAL, user.0, operator],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO org_members (org_id, user_id, role) VALUES (?1, ?2, 'owner')
         ON CONFLICT DO NOTHING",
        params![org, user.0],
    )?;
    conn.execute(
        "INSERT INTO teams (org_id, name) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![org, PERSONAL],
    )?;
    let team: i64 = conn.query_row(
        "SELECT id FROM teams WHERE org_id = ?1 AND name = ?2",
        params![org, PERSONAL],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
        params![team, user.0],
    )?;
    personal(conn, user)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

/// `user`'s personal team: the team of their personal org, which they are in. A personal org has
/// one team; were there more, this is the oldest.
pub fn personal(conn: &Connection, user: UserId) -> rusqlite::Result<Option<Team>> {
    conn.query_row(
        "SELECT t.id, o.operator, om.role IN ('owner', 'admin') FROM orgs o
         JOIN teams t ON t.org_id = o.id
         JOIN team_members m ON m.team_id = t.id AND m.user_id = o.personal_of
         JOIN org_members om ON om.org_id = o.id AND om.user_id = o.personal_of
         WHERE o.personal_of = ?1
         ORDER BY t.id LIMIT 1",
        [user.0],
        team_from_row,
    )
    .optional()
}

/// Whether team `team` is a personal org's, its owner's alone (`ensure_personal`).
pub fn is_personal(conn: &Connection, team: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM teams t JOIN orgs o ON o.id = t.org_id
                        WHERE t.id = ?1 AND o.personal_of IS NOT NULL)",
        [team],
        |row| row.get(0),
    )
}

/// Moves the chats in team `team` to their accounts' personal teams (`personal`). Run it before
/// deleting the team, in the same transaction: a chat with an account needs a team.
pub fn move_chats_home(conn: &Connection, team: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE chat_sessions SET team_id = (
             SELECT t.id FROM orgs o
             JOIN teams t ON t.org_id = o.id
             JOIN team_members m ON m.team_id = t.id AND m.user_id = o.personal_of
             WHERE o.personal_of = chat_sessions.user_id
             ORDER BY t.id LIMIT 1)
         WHERE team_id = ?1",
        [team],
    )
}

/// Whether `user` is the operator: the account whose personal org is marked as the operator's.
/// Only the operator may use "This computer", the daemon's own disk.
pub fn is_operator(conn: &Connection, user: UserId) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM orgs WHERE operator = 1 AND personal_of = ?1)",
        [user.0],
        |row| row.get(0),
    )
}

/// What "This computer" answers someone who isn't the operator.
pub const NOT_THE_OPERATOR: &str =
    "this computer's folders are only for the server's first account; pick one of your machines";

/// Gives `user` and their `team` what nobody owns: chats without an account (the one from before
/// accounts), projects and saved keys without a team (migration 20 found no account to give them
/// to), and chats of `user`'s id without a team (left by an account deleted by hand before that
/// migration; `user` now has its id). Returns how many saved keys it took, which the key store
/// must then read (`Keys::reload`). The first account's sign-up transaction calls it.
pub fn adopt_unclaimed(conn: &Connection, user: UserId, team: Team) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE chat_sessions SET user_id = ?1, team_id = ?2
         WHERE user_id IS NULL OR (user_id = ?1 AND team_id IS NULL)",
        params![user.0, team.id],
    )?;
    conn.execute(
        "UPDATE projects SET team_id = ?1 WHERE team_id IS NULL",
        [team.id],
    )?;
    conn.execute(
        "UPDATE provider_keys SET team_id = ?1 WHERE team_id IS NULL",
        [team.id],
    )
}

#[cfg(test)]
impl Team {
    /// The operator's team as the first sign-up makes it in an empty database.
    pub const FIRST: Team = Team {
        id: 1,
        deployment_keys: true,
        manages: true,
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::sessions::tests::insert_user;

    #[tokio::test]
    async fn each_account_gets_its_own_team_and_only_the_first_is_the_operator() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let anns = personal(conn, ann)?.unwrap();
            let bobs = personal(conn, bob)?.unwrap();
            assert_eq!(anns, Team::FIRST);
            assert_ne!(anns.id, bobs.id);
            assert!(!bobs.deployment_keys);
            assert!(is_operator(conn, ann)?);
            assert!(!is_operator(conn, bob)?);
            // There is one operator.
            assert!(
                conn.execute(
                    "UPDATE orgs SET operator = 1 WHERE personal_of = ?1",
                    [bob.0]
                )
                .is_err()
            );
            // Out of the team, an account has no team to work in.
            conn.execute("DELETE FROM team_members WHERE user_id = ?1", [bob.0])?;
            assert_eq!(personal(conn, bob)?, None);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_org_left_by_a_hand_deleted_account_is_completed_not_made_again() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ann = insert_user(conn, "ann@example.com");
            let before = personal(conn, ann)?.unwrap();
            conn.pragma_update(None, "foreign_keys", false)?;
            conn.execute("DELETE FROM users", [])?;
            conn.execute("DELETE FROM team_members", [])?;
            conn.pragma_update(None, "foreign_keys", true)?;
            let again = insert_user(conn, "ann.again@example.com");
            assert_eq!(again, ann, "an empty table gives the same id");
            assert_eq!(personal(conn, again)?, Some(before));
            let orgs: i64 = conn.query_row("SELECT count(*) FROM orgs", [], |r| r.get(0))?;
            assert_eq!(orgs, 1);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_first_account_adopts_what_nobody_owns_and_nothing_else() {
        let db = Db::open_in_memory().unwrap();
        db.call(|conn| {
            conn.execute_batch(
                "INSERT INTO chat_sessions (title, model) VALUES ('before accounts', 'a/b');
                 INSERT INTO projects (name) VALUES ('unclaimed');
                 INSERT INTO provider_keys (name, sealed) VALUES ('OPENROUTER_API_KEY', x'00');",
            )?;
            let ann = insert_user(conn, "ann@example.com");
            let team = personal(conn, ann)?.unwrap();
            let bob = insert_user(conn, "bob@example.com");
            let bobs = personal(conn, bob)?.unwrap();
            conn.execute(
                "INSERT INTO chat_sessions (user_id, team_id, title, model) VALUES (?1, ?2, 'bob', 'a/b')",
                params![bob.0, bobs.id],
            )?;
            assert_eq!(adopt_unclaimed(conn, ann, team)?, 1);
            let owners: Vec<(i64, i64)> = conn
                .prepare("SELECT user_id, team_id FROM chat_sessions ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            assert_eq!(owners, [(ann.0, team.id), (bob.0, bobs.id)]);
            let teams: Vec<i64> = conn
                .prepare("SELECT team_id FROM projects UNION ALL SELECT team_id FROM provider_keys")?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            assert_eq!(teams, [team.id, team.id]);
            // Nothing is left to adopt.
            assert_eq!(adopt_unclaimed(conn, bob, bobs)?, 0);
            Ok(())
        })
        .await
        .unwrap();
    }
}
