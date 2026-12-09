//! What a call may spend (`plans/work-queue.md`, 1). Before each paid call, the most it can cost
//! (`Inference::worst_case`) is checked against what is left of its team's pool (`pool`), and
//! held (`chat_sessions.reserved_nanos`) until its reply is stored, whose real cost then takes
//! its place. A call that costs nothing, on a machine's own model, always goes. No agent has a
//! budget of its own: `chat_sessions.budget_nanos` is still written, as its CHECK wants, and
//! never read.
//!
//! Unknown costs count as zero, as they do in the spend: a call cut by Stop, and an attempt that
//! failed but may still be billed. A review counts once it has run. A pool can be passed by
//! those amounts.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::ledger::SPEND;
use crate::money::{UsdNanos, money_from_nanos};
use crate::pool;
use crate::sessions::DOWN;

/// A team's pool as a call is checked against it: what was put in, what is spent, and what the
/// team's calls in flight hold, other than the one being checked; and its most an hour when the
/// team's calls have cost that much in this one, and nobody said go on (`pool::Pool::hourly`).
#[derive(Clone, Debug)]
pub struct Cap {
    pub added: UsdNanos,
    pub spent: UsdNanos,
    pub held: UsdNanos,
    pub hour_spent: Option<UsdNanos>,
    /// Its monthly most, when it is kept full and this month's top-ups have put that in.
    pub topped_out: Option<UsdNanos>,
}

impl Cap {
    /// What was put in less what is spent and held, never below zero.
    fn left(&self) -> UsdNanos {
        let left = i128::from(self.added.nanos())
            - i128::from(self.spent.nanos())
            - i128::from(self.held.nanos());
        let left = left.clamp(0, i128::from(self.added.nanos().max(0)));
        let left = i64::try_from(left).expect("between 0 and what was put in");
        UsdNanos::from_nanos(left).expect("between 0 and what was put in")
    }
}

/// A pool a call didn't fit, and what it has left.
#[derive(Clone, Debug, PartialEq)]
pub struct Short {
    /// All that was put in.
    pub added: UsdNanos,
    pub left: UsdNanos,
    /// Whether the call would fit once the calls in flight land: only what they hold is short,
    /// for now.
    pub held_up: bool,
    /// The team's most an hour, when that is what's short: its calls have cost it in this one.
    pub hourly: Option<UsdNanos>,
    /// The pool's monthly most, when it is kept full and this month's top-ups have put it in.
    pub topped_out: Option<UsdNanos>,
}

impl Short {
    /// Why a call didn't fit, after "and": what the pool has left, or that the hour is spent.
    pub fn why(&self) -> String {
        match self.hourly {
            Some(hourly) => format!("the team's calls have cost its most of ${hourly} this hour"),
            None => format!("the team's pool has ${} left", self.left),
        }
    }
}

/// Whether a call that can cost up to `worst` fits `pool`: when what is spent, what is held and
/// `worst` together are within what was put in. A call that costs nothing fits however little is
/// left, or however much was spent in the hour: a machine's own model never waits for money. A
/// paid call waits while the hour is spent.
pub fn decide(pool: &Cap, worst: UsdNanos) -> Result<(), Short> {
    if let (Some(hourly), true) = (pool.hour_spent, worst > UsdNanos::ZERO) {
        return Err(Short {
            added: pool.added,
            left: pool.left(),
            held_up: false,
            hourly: Some(hourly),
            topped_out: None,
        });
    }
    let fits = |held: UsdNanos| {
        worst == UsdNanos::ZERO
            || i128::from(pool.spent.nanos()) + i128::from(held.nanos()) + i128::from(worst.nanos())
                <= i128::from(pool.added.nanos())
    };
    if fits(pool.held) {
        return Ok(());
    }
    Err(Short {
        added: pool.added,
        left: pool.left(),
        held_up: fits(UsdNanos::ZERO),
        hourly: None,
        topped_out: pool.topped_out,
    })
}

/// Holds `worst` for session `id`'s next model call, in place of what it held, when the call fits
/// its team's pool (`decide`); `Err` with the pool when it doesn't, and then nothing changes. A
/// chat in no team fits, and holds nothing. Call it in a transaction: on the one writer
/// connection the check and the hold are then one step, so two calls can't both take the last of
/// a pool.
pub fn reserve(conn: &Connection, id: i64, worst: UsdNanos) -> rusqlite::Result<Result<(), Short>> {
    let Some(pool) = pool_for_call(conn, id)? else {
        return Ok(Ok(()));
    };
    if let Err(short) = decide(&pool, worst) {
        return Ok(Err(short));
    }
    conn.execute(
        "UPDATE chat_sessions SET reserved_nanos = ?2 WHERE id = ?1",
        params![id, worst.nanos()],
    )?;
    Ok(Ok(()))
}

/// The most session `id`'s next model call can hold (`reserve`): what its team's pool has left.
/// `None` for a chat in no team.
pub fn room(conn: &Connection, id: i64) -> rusqlite::Result<Option<UsdNanos>> {
    Ok(pool_for_call(conn, id)?.map(|pool| pool.left()))
}

/// The pool of session `id`'s team, less what the session holds: its next call takes the place
/// of that, as a chat has one call in flight at most. `None` for a chat in no team.
fn pool_for_call(conn: &Connection, id: i64) -> rusqlite::Result<Option<Cap>> {
    let Some(team) = pool::team_of(conn, id)? else {
        return Ok(None);
    };
    let Some(pool) = pool::of(conn, team)? else {
        return Ok(None);
    };
    let own = money_from_nanos(conn.query_row(
        "SELECT reserved_nanos FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?)?;
    Ok(Some(Cap {
        added: pool.added,
        spent: pool.spent,
        held: pool
            .held
            .checked_sub(own)
            .expect("a team holds at least what one of its chats holds"),
        hour_spent: (!pool.hour_has_room()).then_some(pool.hourly),
        topped_out: pool.keep_full_most.filter(|_| pool.month_topped_out()),
    }))
}

/// Paid work a tool did for a call, beside the chat's own model calls (`tool_spend`, migration
/// 49): a web search, or llm_map's calls.
pub struct ToolSpend<'a> {
    pub call_id: &'a str,
    /// The team that paid.
    pub team: Option<i64>,
    /// A service (`providers::services`) or the provider the calls went to.
    pub provider: &'a str,
    pub model: Option<&'a str>,
    /// For provider `machine`, the machine its model ran on.
    pub machine: Option<i64>,
    pub calls: u32,
    /// Of `calls`, those that came with no cost, which `cost` leaves out.
    pub unpriced_calls: u32,
    pub cost: UsdNanos,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

/// Records `spend` in session `id`, where every sum of spend counts it. Call it in the
/// transaction that stores the call's result, which lets go of the hold too (`release`).
pub fn record_tool_spend(conn: &Connection, id: i64, spend: &ToolSpend) -> rusqlite::Result<()> {
    let tokens = |n: Option<u64>| n.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    conn.execute(
        "INSERT INTO tool_spend (session_id, call_id, team_id, provider, model, machine_id, calls,
                                 unpriced_calls, cost_nanos, prompt_tokens, completion_tokens)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            spend.call_id,
            spend.team,
            spend.provider,
            spend.model,
            spend.machine,
            spend.calls,
            spend.unpriced_calls,
            spend.cost.nanos(),
            tokens(spend.prompt_tokens),
            tokens(spend.completion_tokens),
        ],
    )?;
    Ok(())
}

/// Lets go of what session `id` holds: its call's reply is stored, or its turn is over. Call it in
/// the transaction that stores the reply, so the reply's cost takes the hold's place at once.
pub fn release(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE chat_sessions SET reserved_nanos = 0 WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// What an agent's tree has cost, as its Config tab shows it.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct AgentSpend {
    /// What its model calls, their reviews and its tools' paid work have cost since it began,
    /// and every agent's below it.
    pub spent: UsdNanos,
    /// The most the calls in flight in its tree can cost, held until their replies are stored.
    pub held: UsdNanos,
}

/// Session `id`'s spend; `None` for a plain chat, which isn't an agent.
pub fn of(conn: &Connection, id: i64) -> rusqlite::Result<Option<AgentSpend>> {
    let agent: bool = conn
        .query_row(
            "SELECT role IS NOT NULL FROM chat_sessions WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false);
    if !agent {
        return Ok(None);
    }
    let (spent, held): (i64, i64) = conn.query_row(
        &format!(
            "WITH RECURSIVE {DOWN}, {SPEND}
             SELECT (SELECT COALESCE(SUM(cost), 0) FROM spend WHERE session_id IN down),
                    (SELECT COALESCE(SUM(reserved_nanos), 0) FROM chat_sessions
                     WHERE id IN down)"
        ),
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(Some(AgentSpend {
        spent: money_from_nanos(spent)?,
        held: money_from_nanos(held)?,
    }))
}

/// What session `id`'s own calls have cost since it began (its model calls, their reviews and
/// its tools' paid work), its hires' left out: where a tree's spend went.
pub fn itself(conn: &Connection, id: i64) -> rusqlite::Result<UsdNanos> {
    let spent = conn.query_row(
        &format!("WITH {SPEND} SELECT COALESCE(SUM(cost), 0) FROM spend WHERE session_id = ?1"),
        [id],
        |row| row.get(0),
    )?;
    money_from_nanos(spent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd(nanos: i64) -> UsdNanos {
        UsdNanos::from_nanos(nanos).unwrap()
    }

    fn pool(added: i64, spent: i64, held: i64) -> Cap {
        Cap {
            added: usd(added),
            spent: usd(spent),
            held: usd(held),
            hour_spent: None,
            topped_out: None,
        }
    }

    /// Every pool on a small grid of amounts, and every worst case on it: a call is allowed
    /// exactly when it costs nothing or takes the pool no further than what was put in, and a
    /// refusal says whether only what calls in flight hold is short.
    #[test]
    fn a_call_is_allowed_exactly_when_it_is_free_or_fits_the_pool() {
        let amounts = [0, 1, 2, 5];
        for added in [1, 2, 5] {
            for spent in amounts {
                for held in amounts {
                    let cap = pool(added, spent, held);
                    for worst in amounts {
                        let expected = (worst > 0 && spent + held + worst > added).then(|| Short {
                            added: usd(added),
                            left: usd((added - spent - held).max(0)),
                            held_up: spent + worst <= added,
                            hourly: None,
                            topped_out: None,
                        });
                        assert_eq!(decide(&cap, usd(worst)).err(), expected, "{cap:?} {worst}");
                    }
                }
            }
        }
    }

    /// A pool with nothing left still takes a call that costs nothing, a machine's own model's.
    #[test]
    fn an_empty_pool_takes_a_free_call_and_no_other() {
        let passed = pool(10, 12, 0);
        assert_eq!(decide(&passed, usd(0)), Ok(()));
        assert_eq!(
            decide(&passed, usd(1)),
            Err(Short {
                added: usd(10),
                left: usd(0),
                held_up: false,
                hourly: None,
                topped_out: None,
            })
        );
    }

    /// Once the hour is spent, a paid call waits however much the pool has; a free one goes.
    #[test]
    fn a_spent_hour_holds_a_paid_call_and_not_a_free_one() {
        let spent = Cap {
            hour_spent: Some(usd(5)),
            ..pool(100, 10, 0)
        };
        assert_eq!(decide(&spent, usd(0)), Ok(()));
        assert_eq!(
            decide(&spent, usd(1)),
            Err(Short {
                added: usd(100),
                left: usd(90),
                held_up: false,
                hourly: Some(usd(5)),
                topped_out: None,
            })
        );
    }

    /// Two chats in a team with $10, one with a hire of its own: each holds its call against the
    /// pool, a chat's next hold takes the place of its last, and an agent's spend is its tree's.
    #[tokio::test]
    async fn every_chat_in_a_team_holds_against_its_pool_and_a_hold_takes_the_place_of_the_last() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let read = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     UPDATE pool_entries SET amount_nanos = 10 WHERE team_id = 1;
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, team_id)
                         VALUES (1, 'Foreman', 'm', 'foreman', 1, 1),
                                (3, 'Other', 'm', 'foreman', 1, 1);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id,
                                                team_id)
                         VALUES (2, 'Worker', 'm', 'worker', 1, 1, 1);",
                )?;
                reserve(conn, 2, usd(6))?.unwrap();
                reserve(conn, 2, usd(7))?.unwrap();
                let room_of_the_other = room(conn, 3)?;
                let past_the_pool = reserve(conn, 3, usd(4))?;
                conn.execute(
                    "INSERT INTO chat_entries
                         (session_id, team_id, kind, model, provider, tool_calls, cost_nanos)
                     VALUES (2, 1, 'assistant', 'm', 'openrouter', '[]', 2)",
                    [],
                )?;
                Ok((room_of_the_other, past_the_pool, of(conn, 1)?, of(conn, 2)?))
            })
            .await
            .unwrap();
        let (room_of_the_other, past_the_pool, foreman, worker) = read;
        assert_eq!(room_of_the_other, Some(usd(3)));
        assert_eq!(
            past_the_pool,
            Err(Short {
                added: usd(10),
                left: usd(3),
                held_up: true,
                hourly: None,
                topped_out: None,
            })
        );
        let spent = Some(AgentSpend {
            spent: usd(2),
            held: usd(7),
        });
        assert_eq!(
            (foreman, worker),
            (
                spent,
                Some(AgentSpend {
                    spent: usd(2),
                    held: usd(7)
                })
            )
        );
    }
}
