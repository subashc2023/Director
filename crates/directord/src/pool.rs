//! A team's pool (`plans/work-queue.md`, 1): the money its paid calls draw on. What was put in
//! (`pool_entries`) less what the team's calls have cost since (`pools.spent_nanos`, which the
//! triggers of migration 84 add up as each cost is stored) and what its calls in flight hold
//! (`chat_sessions.reserved_nanos`). A call on a machine's own model costs nothing and never waits
//! for it (`budget::decide`). A paid call also waits once the team's calls have cost its most in
//! the clock hour (`Pool::hourly`), unless someone said go on (`go_on`): a guard against a loop
//! spending fast, not a ration.

pub mod keys;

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
    /// The most its calls may cost in a clock hour (UTC); past it, paid calls wait.
    pub hourly: UsdNanos,
    /// What its calls have cost in this clock hour.
    pub this_hour: UsdNanos,
    /// Someone said go on past `hourly` for this hour.
    pub go_on: bool,
    /// What the pool is topped up to each week (Mondays, UTC), when it is.
    pub refill_to: Option<UsdNanos>,
}

impl Pool {
    /// Whether a paid call may go now as far as the hour goes: it has room, or someone said go on.
    pub fn hour_has_room(&self) -> bool {
        self.go_on || self.this_hour < self.hourly
    }
}

/// The clock hour (UTC) as `pool_hours` keys it.
const HOUR: &str = "strftime('%Y-%m-%dT%H', 'now')";

/// Team `team`'s pool; `None` for a team without one, which only a test makes.
pub fn of(conn: &Connection, team: i64) -> rusqlite::Result<Option<Pool>> {
    let row: Option<([i64; 5], bool, Option<i64>)> = conn
        .query_row(
            &format!(
                "SELECT (SELECT COALESCE(SUM(amount_nanos), 0) FROM pool_entries
                         WHERE team_id = ?1),
                        p.spent_nanos,
                        (SELECT COALESCE(SUM(reserved_nanos), 0) FROM chat_sessions
                         WHERE team_id = ?1),
                        p.hourly_nanos,
                        (SELECT COALESCE(SUM(spent_nanos), 0) FROM pool_hours
                         WHERE team_id = ?1 AND hour = {HOUR}),
                        p.go_on_hour IS {HOUR}, p.refill_to_nanos
                 FROM pools p WHERE p.team_id = ?1"
            ),
            [team],
            |row| {
                let amounts = [
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ];
                Ok((amounts, row.get(5)?, row.get::<_, Option<i64>>(6)?))
            },
        )
        .optional()?;
    let Some(([added, spent, held, hourly, this_hour], go_on, refill_to)) = row else {
        return Ok(None);
    };
    let left = (i128::from(added) - i128::from(spent) - i128::from(held)).max(0);
    Ok(Some(Pool {
        added: money_from_nanos(added)?,
        spent: money_from_nanos(spent)?,
        held: money_from_nanos(held)?,
        left: money_from_nanos(i64::try_from(left).unwrap_or(i64::MAX))?,
        hourly: money_from_nanos(hourly)?,
        this_hour: money_from_nanos(this_hour)?,
        go_on,
        refill_to: refill_to.map(money_from_nanos).transpose()?,
    }))
}

/// Sets the most team `team`'s calls may cost in an hour, more than 0; the pool after, `None`
/// for a team without one.
pub fn set_hourly(
    conn: &Connection,
    team: i64,
    hourly: UsdNanos,
) -> rusqlite::Result<Option<Pool>> {
    conn.execute(
        "UPDATE pools SET hourly_nanos = ?2 WHERE team_id = ?1",
        params![team, hourly.nanos()],
    )?;
    of(conn, team)
}

/// Sets what team `team`'s pool is topped up to each week, or with `None` stops the top-up; the
/// pool after.
pub fn set_refill(
    conn: &Connection,
    team: i64,
    refill_to: Option<UsdNanos>,
) -> rusqlite::Result<Option<Pool>> {
    conn.execute(
        "UPDATE pools SET refill_to_nanos = ?2 WHERE team_id = ?1",
        params![team, refill_to.map(UsdNanos::nanos)],
    )?;
    of(conn, team)
}

/// Tops up each pool with a weekly top-up that hasn't had this week's: money is put in to bring
/// what it has (put in, less spent; a hold is short-lived and doesn't count) back to its
/// `refill_to`, if it has less. The teams topped up.
pub fn refill_due(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    let due: Vec<(i64, i64)> = conn
        .prepare(
            "SELECT team_id, refill_to_nanos FROM pools
             WHERE refill_to_nanos IS NOT NULL
               AND refilled_week IS NOT strftime('%Y-%W', 'now')",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut topped = Vec::new();
    for (team, refill_to) in due {
        conn.execute(
            "UPDATE pools SET refilled_week = strftime('%Y-%W', 'now') WHERE team_id = ?1",
            [team],
        )?;
        let Some(pool) = of(conn, team)? else {
            continue;
        };
        let has = i128::from(pool.added.nanos()) - i128::from(pool.spent.nanos());
        let more = i128::from(refill_to) - has;
        if more <= 0 {
            continue;
        }
        conn.execute(
            "INSERT INTO pool_entries (team_id, amount_nanos, kind) VALUES (?1, ?2, 'refill')",
            params![team, i64::try_from(more).unwrap_or(refill_to)],
        )?;
        topped.push(team);
    }
    Ok(topped)
}

/// Lets team `team`'s paid calls go on past its most an hour, for the rest of this clock hour.
pub fn go_on(conn: &Connection, team: i64) -> rusqlite::Result<Option<Pool>> {
    conn.execute(
        &format!("UPDATE pools SET go_on_hour = {HOUR} WHERE team_id = ?1"),
        [team],
    )?;
    of(conn, team)
}

/// Marks session `id` as paused for its team's pool, to go on once it has room (`ready`).
pub fn wait(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO pool_waits (session_id) VALUES (?1) ON CONFLICT DO NOTHING",
        [id],
    )?;
    Ok(())
}

/// The chats paused for their pool (`wait`) that may go on now, each with its pool: still
/// paused, in a team whose pool has money left and room in the hour, and whose key for the
/// chat's provider has money left, when its balance is known (`keys`). Takes them off the list,
/// and any no longer paused; the caller unpauses and wakes them.
pub fn ready(conn: &Connection) -> rusqlite::Result<Vec<(i64, Pool)>> {
    let waiting: Vec<(i64, Option<i64>, String, bool)> = conn
        .prepare(
            "SELECT w.session_id, s.team_id, s.provider, s.paused IS 'budget' FROM pool_waits w
             JOIN chat_sessions s ON s.id = w.session_id ORDER BY w.session_id",
        )?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut ready = Vec::new();
    for (id, team, provider, paused) in waiting {
        let pool = team.map(|team| of(conn, team)).transpose()?.flatten();
        let key = match team {
            Some(team) => keys::get(conn, team, &provider)?,
            None => None,
        };
        let room = pool
            .as_ref()
            .is_none_or(|pool| pool.left > UsdNanos::ZERO && pool.hour_has_room())
            && key.is_none_or(|key| key.left > UsdNanos::ZERO);
        if paused && !room {
            continue;
        }
        conn.execute("DELETE FROM pool_waits WHERE session_id = ?1", [id])?;
        if let (true, Some(pool)) = (paused, pool) {
            ready.push((id, pool));
        }
    }
    Ok(ready)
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
                hourly: usd(5_000_000_000),
                this_hour: usd(0),
                go_on: false,
                refill_to: None,
            }
        );
        assert_eq!(
            after,
            Pool {
                added: usd(5_000_000_000),
                spent: usd(321),
                held: usd(100),
                left: usd(5_000_000_000 - 421),
                hourly: usd(5_000_000_000),
                this_hour: usd(321),
                go_on: false,
                refill_to: None,
            }
        );
        assert_eq!(added.left, usd(7_000_000_000 - 421));
    }

    /// A weekly top-up brings a pool back to its level once a week, and not past it: a pool with
    /// more is left as it is.
    #[tokio::test]
    async fn a_weekly_top_up_brings_the_pool_back_to_its_level_once_a_week() {
        let db = Db::open_in_memory().unwrap();
        let (first, again, left, rich) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't'), (2, 1, 'u');
                     UPDATE pools SET spent_nanos = 4000000000 WHERE team_id = 1;",
                )?;
                set_refill(conn, 1, Some(usd(20_000_000_000)))?;
                set_refill(conn, 2, Some(usd(1_000_000_000)))?;
                let first = refill_due(conn)?;
                let again = refill_due(conn)?;
                let left = of(conn, 1)?.unwrap().left;
                // Next week: the week it last topped up is an old one.
                conn.execute("UPDATE pools SET refilled_week = '2000-01'", [])?;
                set_refill(conn, 1, None)?;
                let rich = refill_due(conn)?;
                Ok((first, again, left, rich))
            })
            .await
            .unwrap();
        assert_eq!(first, [1], "team 2 has its $5, more than $1");
        assert_eq!(again, Vec::<i64>::new(), "once a week");
        assert_eq!(left, usd(20_000_000_000));
        assert_eq!(
            rich,
            Vec::<i64>::new(),
            "team 1's top-up is off, team 2 has enough"
        );
    }

    /// A chat paused for its pool goes on once the pool has money and the hour has room: money
    /// added, then the hour spent holds it, and go on lets it go. One no longer paused is just
    /// taken off the list.
    #[tokio::test]
    async fn a_chat_waiting_for_its_pool_is_ready_once_it_has_money_and_room_in_the_hour() {
        let db = Db::open_in_memory().unwrap();
        let steps = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     INSERT INTO chat_sessions (id, title, model, team_id, role, budget_nanos,
                                                paused)
                         VALUES (1, 'a', 'm', 1, 'foreman', 1, 'budget'),
                                (2, 'b', 'm', 1, 'foreman', 1, NULL);
                     UPDATE pools SET spent_nanos = 5000000000 WHERE team_id = 1;",
                )?;
                wait(conn, 1)?;
                wait(conn, 2)?;
                let ids = |conn: &Connection| -> rusqlite::Result<Vec<i64>> {
                    Ok(ready(conn)?.into_iter().map(|(id, _)| id).collect())
                };
                let empty = ids(conn)?;
                let left: i64 =
                    conn.query_row("SELECT count(*) FROM pool_waits", [], |r| r.get(0))?;
                add(conn, 1, usd(1_000_000_000), None)?;
                conn.execute(
                    "INSERT INTO pool_hours (team_id, hour, spent_nanos)
                     VALUES (1, strftime('%Y-%m-%dT%H', 'now'), 5000000000)",
                    [],
                )?;
                let hour_spent = ids(conn)?;
                go_on(conn, 1)?;
                let gone_on = ids(conn)?;
                let after = ids(conn)?;
                Ok((empty, left, hour_spent, gone_on, after))
            })
            .await
            .unwrap();
        let (empty, left, hour_spent, gone_on, after) = steps;
        assert_eq!(
            (empty, left),
            (vec![], 1),
            "the one no longer paused is taken off"
        );
        assert_eq!(hour_spent, Vec::<i64>::new());
        assert_eq!(gone_on, [1]);
        assert_eq!(after, Vec::<i64>::new(), "once");
    }
}
