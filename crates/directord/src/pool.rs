//! A team's pool (`plans/work-queue.md`, 1): the money its paid calls draw on. What was put in
//! (`pool_entries`) less what the team's calls have cost since (`pools.spent_nanos`, which the
//! triggers of migration 84 add up as each cost is stored) and what its calls in flight hold
//! (`chat_sessions.reserved_nanos`). A call on a machine's own model costs nothing and never waits
//! for it (`budget::decide`).

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::money::{UsdNanos, money_from_nanos};

/// A team's pool, as Settings shows it.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Pool {
    /// All that was put in.
    pub added: UsdNanos,
    /// What the team's calls have cost since it began.
    pub spent: UsdNanos,
    /// The most the team's calls in flight can cost, held until their replies are stored.
    pub held: UsdNanos,
    /// What its next calls may spend: `added` less `spent` and `held`, never below 0.
    pub left: UsdNanos,
}

/// Team `team`'s pool; `None` for a team without one, which only a test makes.
pub fn of(conn: &Connection, team: i64) -> rusqlite::Result<Option<Pool>> {
    let row: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT (SELECT COALESCE(SUM(amount_nanos), 0) FROM pool_entries WHERE team_id = ?1),
                    p.spent_nanos,
                    (SELECT COALESCE(SUM(reserved_nanos), 0) FROM chat_sessions
                     WHERE team_id = ?1)
             FROM pools p WHERE p.team_id = ?1",
            [team],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(added, spent, held)| {
        let left = (i128::from(added) - i128::from(spent) - i128::from(held)).max(0);
        Ok(Pool {
            added: money_from_nanos(added)?,
            spent: money_from_nanos(spent)?,
            held: money_from_nanos(held)?,
            left: money_from_nanos(i64::try_from(left).unwrap_or(i64::MAX))?,
        })
    })
    .transpose()
}

/// The team session `id` is in, whose pool its calls draw on; `None` for a chat in no team.
pub fn team_of(conn: &Connection, id: i64) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT team_id FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )
    .optional()
    .map(Option::flatten)
}

/// Puts `amount` into team `team`'s pool, by `user` when a person did, and answers with the pool.
pub fn add(
    conn: &Connection,
    team: i64,
    amount: UsdNanos,
    user: Option<i64>,
) -> rusqlite::Result<Option<Pool>> {
    conn.execute(
        "INSERT INTO pool_entries (team_id, amount_nanos, kind, user_id)
         SELECT ?1, ?2, 'added', ?3 WHERE EXISTS (SELECT 1 FROM pools WHERE team_id = ?1)",
        params![team, amount.nanos(), user],
    )?;
    of(conn, team)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn usd(nanos: i64) -> UsdNanos {
        UsdNanos::from_nanos(nanos).unwrap()
    }

    /// A new team starts with $5, and its pool counts every cost its calls store, their reviews'
    /// and tools' too, less what its calls in flight hold; another team's costs and free calls
    /// don't touch it, and what is put in adds to it.
    #[tokio::test]
    async fn a_pool_is_what_was_put_in_less_what_its_teams_calls_cost_and_hold() {
        let db = Db::open_in_memory().unwrap();
        let (start, after, added) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't'), (2, 1, 'u');
                     INSERT INTO chat_sessions (id, title, model, team_id) VALUES (1, 'a', 'm', 1);
                     INSERT INTO chat_sessions (id, title, model, team_id) VALUES (2, 'b', 'm', 2);",
                )?;
                let start = of(conn, 1)?.unwrap();
                conn.execute_batch(
                    "INSERT INTO chat_entries (session_id, team_id, kind, model, provider,
                                               tool_calls, cost_nanos)
                         VALUES (1, 1, 'assistant', 'm', 'openrouter', '[]', 300),
                                (1, 1, 'assistant', 'm', 'machine', '[]', 0),
                                (1, 1, 'assistant', 'm', 'openrouter', '[]', NULL),
                                (2, 2, 'assistant', 'm', 'openrouter', '[]', 9000);
                     INSERT INTO tool_reviews (session_id, team_id, call_id, tool_name, arguments,
                                               stage, verdict, reason, cost_nanos, ms)
                         VALUES (1, 1, 'c', 'shell_run', '{}', 'screen', 'allow', 'ok', 20, 1);
                     INSERT INTO tool_spend (session_id, call_id, team_id, provider, calls,
                                             unpriced_calls, cost_nanos)
                         VALUES (1, 'c', 1, 'web', 1, 0, 1);
                     UPDATE chat_sessions SET reserved_nanos = 100 WHERE id = 1;",
                )?;
                let after = of(conn, 1)?.unwrap();
                let added = add(conn, 1, usd(2_000_000_000), None)?.unwrap();
                Ok((start, after, added))
            })
            .await
            .unwrap();
        assert_eq!(
            start,
            Pool {
                added: usd(5_000_000_000),
                spent: usd(0),
                held: usd(0),
                left: usd(5_000_000_000),
            }
        );
        assert_eq!(
            after,
            Pool {
                added: usd(5_000_000_000),
                spent: usd(321),
                held: usd(100),
                left: usd(5_000_000_000 - 421),
            }
        );
        assert_eq!(added.left, usd(7_000_000_000 - 421));
    }
}
