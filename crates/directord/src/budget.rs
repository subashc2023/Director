//! Agents' budgets (`plans/foreman.md`). An agent's budget caps what its tree spends: its own
//! model calls and their reviews, and every agent's below it. Before each model call, the most
//! the call can cost (`Inference::worst_case`) is checked against what is left of the chat's
//! budget and of every budget above it, and held (`chat_sessions.reserved_nanos`) until its reply
//! is stored, whose real cost then takes its place. A plain chat has no budget, and nothing is
//! checked; since every chat nobody hired became the Director's (migration 41), only a test
//! makes one.
//!
//! A hire's budget is for its lifetime. A chat with the Director's is an allowance
//! (`plans/director-chats.md`): it counts what its tree spent since the user's last message in
//! it, so each message the user sends there starts a fresh one. A report from an agent doesn't.
//!
//! Unknown costs count as zero, as they do in the spend: a call cut by Stop, and an attempt that
//! failed but may still be billed. A review counts once it has run. A budget can be passed by
//! those amounts.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::chat_store::{self, StepNote};
use crate::ledger::SPEND;
use crate::money::{UsdNanos, money_from_nanos};
use crate::pool;
use crate::sessions::{self, AgentRef, DOWN};

/// Whose budget a call is checked against.
#[derive(Clone, Debug, PartialEq)]
pub enum Whose {
    /// An agent's: an allowance per message from the user, as a chat the user started has;
    /// else a hire's budget for its lifetime.
    Agent { agent: AgentRef, allowance: bool },
    /// The pool of the chat's team (`pool`), which a call that costs nothing always fits.
    Pool,
}

impl std::fmt::Display for Whose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Whose::Agent { agent, .. } => write!(f, "the budget of {agent}"),
            Whose::Pool => f.write_str("the team's pool"),
        }
    }
}

/// A budget a call is checked against: whose it is, and what its tree has spent and holds.
#[derive(Clone, Debug)]
pub struct Cap {
    pub whose: Whose,
    pub budget: UsdNanos,
    pub spent: UsdNanos,
    /// Held for calls in flight in its tree, other than the one being checked.
    pub reserved: UsdNanos,
}

impl Cap {
    /// The budget less what is spent and held, never below zero.
    fn left(&self) -> UsdNanos {
        let left = i128::from(self.budget.nanos())
            - i128::from(self.spent.nanos())
            - i128::from(self.reserved.nanos());
        let left = left.clamp(0, i128::from(self.budget.nanos().max(0)));
        let left = i64::try_from(left).expect("between 0 and the budget");
        UsdNanos::from_nanos(left).expect("between 0 and the budget")
    }
}

/// The budget a call didn't fit, and what it has left.
#[derive(Clone, Debug, PartialEq)]
pub struct Short {
    pub whose: Whose,
    pub budget: UsdNanos,
    pub left: UsdNanos,
    /// Whether the call would fit every cap once the calls in flight land: only what they hold
    /// is short, for now.
    pub held_up: bool,
}

/// Whether a call that can cost up to `worst` fits every cap in `chain` (the chat's own budget
/// first, then each above it): when what is spent, what is held and `worst` together are within
/// each one's budget. A call that costs nothing fits a pool however little is left in it: a
/// machine's own model never waits for money. `Err` with the first it doesn't fit.
pub fn decide(chain: &[Cap], worst: UsdNanos) -> Result<(), Short> {
    let fits = |cap: &Cap, held: UsdNanos| {
        (cap.whose == Whose::Pool && worst == UsdNanos::ZERO)
            || i128::from(cap.spent.nanos()) + i128::from(held.nanos()) + i128::from(worst.nanos())
                <= i128::from(cap.budget.nanos())
    };
    let Some(short) = chain.iter().find(|cap| !fits(cap, cap.reserved)) else {
        return Ok(());
    };
    Err(Short {
        whose: short.whose.clone(),
        budget: short.budget,
        left: short.left(),
        held_up: chain.iter().all(|cap| fits(cap, UsdNanos::ZERO)),
    })
}

/// Holds `worst` for session `id`'s next model call, in place of what it held, when the call fits
/// its budget and every budget above it (`decide`); `Err` with the first it doesn't fit, and then
/// nothing changes. A chat with no budget fits, and holds nothing. Call it in a transaction: on
/// the one writer connection the check and the hold are then one step, so two calls can't both
/// take the last of a budget.
pub fn reserve(conn: &Connection, id: i64, worst: UsdNanos) -> rusqlite::Result<Result<(), Short>> {
    let chain = chain_for_call(conn, id)?;
    if chain.is_empty() {
        return Ok(Ok(()));
    }
    if let Err(short) = decide(&chain, worst) {
        return Ok(Err(short));
    }
    conn.execute(
        "UPDATE chat_sessions SET reserved_nanos = ?2 WHERE id = ?1",
        params![id, worst.nanos()],
    )?;
    Ok(Ok(()))
}

/// The most session `id`'s next model call can hold (`reserve`): the least that its budget, every
/// budget above it and its team's pool have left. `None` for a chat with neither.
pub fn room(conn: &Connection, id: i64) -> rusqlite::Result<Option<UsdNanos>> {
    Ok(chain_for_call(conn, id)?.iter().map(Cap::left).min())
}

/// `chain`, then the pool of the chat's team when it has one, less what session `id` holds: its
/// next call takes the place of that, in every tree the chat is in and in its team's pool, as a
/// chat has one call in flight at most.
fn chain_for_call(conn: &Connection, id: i64) -> rusqlite::Result<Vec<Cap>> {
    let mut chain = chain(conn, id)?;
    let team = pool::team_of(conn, id)?;
    if let Some(pool) = team.map(|team| pool::of(conn, team)).transpose()?.flatten() {
        chain.push(Cap {
            whose: Whose::Pool,
            budget: pool.added,
            spent: pool.spent,
            reserved: pool.held,
        });
    }
    if chain.is_empty() {
        return Ok(chain);
    }
    let held = money_from_nanos(conn.query_row(
        "SELECT reserved_nanos FROM chat_sessions WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?)?;
    Ok(chain
        .into_iter()
        .map(|cap| Cap {
            reserved: cap
                .reserved
                .checked_sub(held)
                .expect("a tree holds at least what one of its chats holds"),
            ..cap
        })
        .collect())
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

/// An agent's budget, as its Config tab shows it.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct AgentBudget {
    /// A chat with the Director's: its allowance per message from the user.
    pub budget: UsdNanos,
    /// What its model calls and their reviews have cost, and every agent's below it; a chat with
    /// the Director's, since the user's last message in its tree.
    pub spent: UsdNanos,
    /// The most the calls in flight in its tree can cost, held until their replies are stored.
    pub reserved: UsdNanos,
    /// What its next calls may spend: the least that its budget, or any budget above it, has
    /// left once what is spent and held is taken off; never below 0.
    pub left: UsdNanos,
    /// The agent above whose budget leaves less than its own, which `left` is then; `null` when
    /// its own leaves the least.
    pub capped_by: Option<AgentRef>,
}

/// Session `id`'s budget; `None` for a plain chat.
pub fn of(conn: &Connection, id: i64) -> rusqlite::Result<Option<AgentBudget>> {
    let chain = chain(conn, id)?;
    let Some(own) = chain.first() else {
        return Ok(None);
    };
    let tightest = chain
        .iter()
        .skip(1)
        .filter(|cap| cap.left() < own.left())
        .min_by_key(|cap| cap.left());
    Ok(Some(AgentBudget {
        budget: own.budget,
        spent: own.spent,
        reserved: own.reserved,
        left: tightest.unwrap_or(own).left(),
        capped_by: tightest.and_then(|cap| match &cap.whose {
            Whose::Agent { agent, .. } => Some(agent.clone()),
            Whose::Pool => None,
        }),
    }))
}

/// Session `id`'s own budget and what its tree spent against it, as `of` counts them, without the
/// budgets above it, which `of` also sums: what the board shows (`agents::board`). `None` without
/// a budget.
pub fn own(conn: &Connection, id: i64) -> rusqlite::Result<Option<(UsdNanos, UsdNanos)>> {
    let row: Option<(AgentRef, i64, bool)> = conn
        .query_row(
            "SELECT id, title, role, budget_nanos, parent_id IS NULL AS per_message
             FROM chat_sessions WHERE id = ?1 AND budget_nanos IS NOT NULL AND role IS NOT NULL",
            [id],
            |row| {
                Ok((
                    sessions::agent_from_row(row)?,
                    row.get("budget_nanos")?,
                    row.get("per_message")?,
                ))
            },
        )
        .optional()?;
    row.map(|(agent, budget, per_message)| {
        cap(conn, agent, budget, per_message).map(|cap| (cap.budget, cap.spent))
    })
    .transpose()
}

/// What session `id`'s tree has spent since it began, whatever its budget counts: for a chat the
/// user started, the spend of every message, which its allowance forgets. `None` without a budget.
pub fn in_all(conn: &Connection, id: i64) -> rusqlite::Result<Option<UsdNanos>> {
    let agent = conn
        .query_row(
            "SELECT id, title, role FROM chat_sessions
             WHERE id = ?1 AND budget_nanos IS NOT NULL AND role IS NOT NULL",
            [id],
            sessions::agent_from_row,
        )
        .optional()?;
    agent
        .map(|agent| cap(conn, agent, 0, false).map(|cap| cap.spent))
        .transpose()
}

/// The share of a hire's budget, in percent, past which it is told so (`note`).
pub const NOTE_PERCENT: i64 = 80;

/// What a hire whose tree has spent `NOTE_PERCENT` of its budget is told on the first tool result
/// of its next step, once per budget (a raise is a new one): so a job that needs more ends its
/// turn with a report, not mid-step when a call no longer fits (`plans/swarm-eval.md`, runs 11
/// to 14). `None` under the share, once told, and for a chat without a budget or one the user
/// started, whose allowance their next message renews.
pub fn note(conn: &Connection, id: i64) -> rusqlite::Result<Option<StepNote>> {
    let hired = conn
        .query_row(
            "SELECT parent_id IS NOT NULL FROM chat_sessions WHERE id = ?1",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    if hired != Some(true) {
        return Ok(None);
    }
    let Some((budget, spent)) = own(conn, id)? else {
        return Ok(None);
    };
    let most = i128::from(budget.nanos()) * i128::from(NOTE_PERCENT);
    if budget.nanos() <= 0
        || i128::from(spent.nanos()) * 100 < most
        || chat_store::budget_told(conn, id, budget)?
    {
        return Ok(None);
    }
    // To the cent, as a person would say it.
    let about = |amount: UsdNanos| {
        const CENT: i64 = 10_000_000;
        UsdNanos::from_nanos(amount.nanos().saturating_add(CENT / 2) / CENT * CENT)
            .unwrap_or(amount)
    };
    Ok(Some(StepNote {
        text: format!(
            "[Your budget: ${} of ${} spent. If the job needs more than what's left, finish the \
             step you're on and end your turn with what's done, what's left, and about what it \
             needs.]",
            about(spent),
            about(budget)
        ),
        level: None,
        budget: Some(budget),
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

/// The budgets that cap session `id`'s calls: its own, then each above it, each with what its
/// tree has spent and holds. Empty for a plain chat, which has no budget and no agent above it.
fn chain(conn: &Connection, id: i64) -> rusqlite::Result<Vec<Cap>> {
    let agents: Vec<(AgentRef, i64, bool)> = conn
        .prepare_cached(
            "WITH RECURSIVE up(id, depth) AS (
                 SELECT id, 0 FROM chat_sessions WHERE id = ?1 AND budget_nanos IS NOT NULL
                 UNION ALL
                 SELECT s.parent_id, up.depth + 1 FROM chat_sessions s JOIN up ON s.id = up.id
                 WHERE s.parent_id IS NOT NULL
             )
             SELECT s.id, s.title, s.role, s.budget_nanos, s.parent_id IS NULL AS per_message
             FROM up JOIN chat_sessions s ON s.id = up.id ORDER BY up.depth",
        )?
        .query_map([id], |row| {
            Ok((
                sessions::agent_from_row(row)?,
                row.get("budget_nanos")?,
                row.get("per_message")?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    agents
        .into_iter()
        .map(|(agent, budget, per_message)| cap(conn, agent, budget, per_message))
        .collect()
}

/// `agent`'s budget of `budget` nanodollars, with what its tree has spent and holds against it:
/// since the user's newest message in the tree when it is an allowance (`per_message`), else in
/// all.
fn cap(
    conn: &Connection,
    agent: AgentRef,
    budget: i64,
    per_message: bool,
) -> rusqlite::Result<Cap> {
    // An allowance counts from the user's newest message in the tree: entries after it (ids grow
    // with time, in every chat), and reviews made from its time on, on the server's one clock. A
    // lifetime budget counts from entry 0 and the dawn of time.
    let (spent, reserved): (i64, i64) = conn.query_row(
        &format!(
            "WITH RECURSIVE {DOWN},
             since(id, at) AS (
                 SELECT id, created_at FROM chat_entries
                 WHERE ?2 AND session_id IN down AND kind = 'user'
                   AND from_session_id IS NULL
                 UNION ALL SELECT 0, ''
                 ORDER BY 1 DESC LIMIT 1
             ),
             {SPEND}
             SELECT (SELECT COALESCE(SUM(cost), 0) FROM spend
                     WHERE session_id IN down
                       AND CASE WHEN entry_id IS NULL THEN at >= (SELECT at FROM since)
                                ELSE entry_id > (SELECT id FROM since) END),
                    (SELECT COALESCE(SUM(reserved_nanos), 0) FROM chat_sessions
                     WHERE id IN down)"
        ),
        params![agent.id, per_message],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(Cap {
        whose: Whose::Agent {
            agent,
            allowance: per_message,
        },
        budget: money_from_nanos(budget)?,
        spent: money_from_nanos(spent)?,
        reserved: money_from_nanos(reserved)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::Role;

    fn usd(nanos: i64) -> UsdNanos {
        UsdNanos::from_nanos(nanos).unwrap()
    }

    fn agent(id: i64) -> AgentRef {
        AgentRef {
            id,
            title: format!("Agent {id}"),
            role: Role::Manager,
        }
    }

    fn agent_of(cap: &Cap) -> AgentRef {
        match &cap.whose {
            Whose::Agent { agent, .. } => agent.clone(),
            Whose::Pool => unreachable!("only agents' caps here"),
        }
    }

    fn cap(budget: i64, spent: i64, reserved: i64) -> Cap {
        Cap {
            whose: Whose::Agent {
                agent: agent(budget * 100 + spent * 10 + reserved),
                allowance: false,
            },
            budget: usd(budget),
            spent: usd(spent),
            reserved: usd(reserved),
        }
    }

    /// Every chain of up to three caps on a small grid of amounts, and every worst case on it: a
    /// call is allowed exactly when it takes no cap past its budget, a refusal names the first
    /// cap it would, and says whether only what calls in flight hold is short.
    #[test]
    fn a_call_is_allowed_exactly_when_it_fits_every_cap_and_a_refusal_names_the_first_short() {
        let amounts = [0, 1, 2, 5];
        let budgets = [1, 2, 5];
        let mut caps = Vec::new();
        for budget in budgets {
            for spent in amounts {
                for reserved in amounts {
                    caps.push(cap(budget, spent, reserved));
                }
            }
        }
        let fits = |cap: &Cap, worst: i64| {
            cap.spent.nanos() + cap.reserved.nanos() + worst <= cap.budget.nanos()
        };
        let mut chains: Vec<Vec<Cap>> = vec![vec![]];
        for a in &caps {
            chains.push(vec![a.clone()]);
            // Longer chains on fewer caps, which keeps the run short.
            for b in caps.iter().step_by(7) {
                chains.push(vec![a.clone(), b.clone()]);
                for c in caps.iter().step_by(11) {
                    chains.push(vec![a.clone(), b.clone(), c.clone()]);
                }
            }
        }
        for chain in &chains {
            for worst in amounts {
                let first_short = chain.iter().find(|cap| !fits(cap, worst));
                let held_up = chain
                    .iter()
                    .all(|cap| cap.spent.nanos() + worst <= cap.budget.nanos());
                let expected = first_short.map(|cap| Short {
                    whose: Whose::Agent {
                        agent: agent_of(cap),
                        allowance: false,
                    },
                    budget: cap.budget,
                    left: usd(
                        (cap.budget.nanos() - cap.spent.nanos() - cap.reserved.nanos()).max(0),
                    ),
                    held_up,
                });
                assert_eq!(
                    decide(chain, usd(worst)).err(),
                    expected,
                    "{chain:?} {worst}"
                );
            }
        }
    }

    #[test]
    fn a_call_that_fills_a_budget_exactly_fits_and_a_nanodollar_more_does_not() {
        let chain = [cap(10, 3, 2)];
        assert_eq!(decide(&chain, usd(5)), Ok(()));
        assert_eq!(
            decide(&chain, usd(6)),
            Err(Short {
                whose: Whose::Agent {
                    agent: agent_of(&chain[0]),
                    allowance: false,
                },
                budget: usd(10),
                left: usd(5),
                // Without the 2 held, 3 + 6 fits.
                held_up: true,
            })
        );
        // A budget already passed (a review counts once it has run, or the budget was lowered)
        // has nothing left, and takes no more calls, free ones included.
        let passed = [cap(10, 12, 0)];
        assert_eq!(
            decide(&passed, usd(0)),
            Err(Short {
                whose: Whose::Agent {
                    agent: agent_of(&passed[0]),
                    allowance: false,
                },
                budget: usd(10),
                left: usd(0),
                held_up: false,
            })
        );
    }

    /// A pool with nothing left still takes a call that costs nothing, a machine's own model's,
    /// where an agent's budget past its end takes none.
    #[test]
    fn an_empty_pool_takes_a_free_call_and_no_other() {
        let pool = Cap {
            whose: Whose::Pool,
            budget: usd(10),
            spent: usd(12),
            reserved: usd(0),
        };
        assert_eq!(decide(std::slice::from_ref(&pool), usd(0)), Ok(()));
        assert_eq!(
            decide(&[pool], usd(1)),
            Err(Short {
                whose: Whose::Pool,
                budget: usd(10),
                left: usd(0),
                held_up: false,
            })
        );
        assert!(decide(&[cap(10, 12, 0)], usd(0)).is_err());
    }

    /// A worker (budget 8) hired by a foreman (budget 10): each holds its call against its own
    /// budget and every budget above it, a chat's next hold takes the place of its last (which a
    /// call refused as too long leaves while the turn goes on), and a tree's spend counts in the
    /// budget of every agent above it.
    #[tokio::test]
    async fn a_hold_counts_against_every_budget_above_and_takes_the_place_of_the_last() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let read = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                         VALUES (1, 'Foreman', 'm', 'foreman', 10);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                         VALUES (2, 'Worker', 'm', 'worker', 8, 1);",
                )?;
                reserve(conn, 2, usd(6))?.unwrap();
                reserve(conn, 2, usd(7))?.unwrap();
                let held = (of(conn, 2)?.unwrap(), of(conn, 1)?.unwrap());
                // What it held doesn't count against the call that replaces it.
                let past_its_own = reserve(conn, 2, usd(9))?;
                conn.execute(
                    "INSERT INTO chat_entries
                         (session_id, kind, model, provider, tool_calls, cost_nanos)
                     VALUES (1, 'assistant', 'm', 'openrouter', '[]', 5)",
                    [],
                )?;
                let capped = of(conn, 2)?.unwrap();
                let past_the_foremans = reserve(conn, 2, usd(6))?;
                Ok((held, past_its_own, capped, past_the_foremans))
            })
            .await
            .unwrap();
        let (held, past_its_own, capped, past_the_foremans) = read;
        let (worker, foreman) = (
            AgentRef {
                id: 2,
                title: "Worker".into(),
                role: Role::Worker,
            },
            AgentRef {
                id: 1,
                title: "Foreman".into(),
                role: Role::Foreman,
            },
        );
        assert_eq!(
            held,
            (
                AgentBudget {
                    budget: usd(8),
                    spent: usd(0),
                    reserved: usd(7),
                    left: usd(1),
                    capped_by: None,
                },
                AgentBudget {
                    budget: usd(10),
                    spent: usd(0),
                    reserved: usd(7),
                    left: usd(3),
                    capped_by: None,
                }
            )
        );
        assert_eq!(
            past_its_own,
            Err(Short {
                whose: Whose::Agent {
                    agent: worker,
                    allowance: false,
                },
                budget: usd(8),
                left: usd(8),
                held_up: false,
            })
        );
        // The foreman spent 5 of its 10, and the worker holds 7 of it.
        assert_eq!(
            capped,
            AgentBudget {
                budget: usd(8),
                spent: usd(0),
                reserved: usd(7),
                left: usd(0),
                capped_by: Some(foreman.clone()),
            }
        );
        assert_eq!(
            past_the_foremans,
            Err(Short {
                whose: Whose::Agent {
                    agent: foreman,
                    allowance: true,
                },
                budget: usd(10),
                left: usd(5),
                held_up: false,
            })
        );
    }

    /// A chat with the Director (allowance 10) and the worker it hired (budget 8): the chat's
    /// allowance counts its tree's calls and reviews since the user's newest message anywhere in
    /// it, which a report from the worker isn't; the worker's budget counts all of its own. What
    /// each tree spent in all counts every call and review.
    #[tokio::test]
    async fn an_allowance_counts_from_the_users_newest_message_in_the_tree_and_a_budget_from_the_start()
     {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (before, after_message, after_report, after_message_to_worker) = db
            .call(|conn| {
                let spend = |session: i64, cost: i64| {
                    conn.execute(
                        "INSERT INTO chat_entries
                             (session_id, kind, model, provider, tool_calls, cost_nanos)
                         VALUES (?1, 'assistant', 'm', 'openrouter', '[]', ?2)",
                        params![session, cost],
                    )
                };
                // Reviews are counted by time, so messages and reviews say when they were made.
                let message = |session: i64, from: Option<i64>, at: &str| {
                    conn.execute(
                        "INSERT INTO chat_entries
                             (session_id, kind, text, from_session_id, created_at)
                         VALUES (?1, 'user', 'go', ?2, ?3)",
                        params![session, from, at],
                    )
                };
                let review = |session: i64, cost: i64, at: &str| {
                    conn.execute(
                        "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments,
                                                   stage, verdict, reason, cost_nanos, ms,
                                                   created_at)
                         VALUES (?1, 'c', 'shell_run', '{}', 'screen', 'allow', 'ok', ?2, 1, ?3)",
                        params![session, cost, at],
                    )
                };
                let both = |conn: &Connection| {
                    Ok::<_, rusqlite::Error>((
                        of(conn, 1)?.unwrap().spent,
                        of(conn, 2)?.unwrap().spent,
                    ))
                };
                conn.execute_batch(
                    "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                         VALUES (1, 'Chat', 'm', 'foreman', 10);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                         VALUES (2, 'Worker', 'm', 'worker', 8, 1);",
                )?;
                message(1, None, "2026-01-01T00:00:01.000Z")?;
                spend(1, 1)?;
                spend(2, 2)?;
                review(2, 1, "2026-01-01T00:00:00.500Z")?;
                let before = both(conn)?;
                message(1, None, "2026-01-01T00:00:02.000Z")?;
                spend(2, 3)?;
                review(1, 1, "2026-01-01T00:00:02.500Z")?;
                let after_message = both(conn)?;
                message(1, Some(2), "2026-01-01T00:00:03.000Z")?;
                spend(1, 1)?;
                let after_report = both(conn)?;
                message(2, None, "2026-01-01T00:00:04.000Z")?;
                let after_message_to_worker = both(conn)?;
                assert_eq!(in_all(conn, 1)?, Some(usd(9)));
                assert_eq!(in_all(conn, 2)?, Some(usd(6)));
                Ok((before, after_message, after_report, after_message_to_worker))
            })
            .await
            .unwrap();
        // The worker's review came before the user's message, so only its budget counts it.
        assert_eq!(before, (usd(3), usd(3)));
        assert_eq!(after_message, (usd(4), usd(6)));
        assert_eq!(after_report, (usd(5), usd(6)));
        // The user's word to an agent in the tree is a message in it too.
        assert_eq!(after_message_to_worker, (usd(0), usd(6)));
    }

    /// Runs 11 to 14 of the swarm eval: a manager stopped cold with a few cents left. Past 80% a
    /// hire is told once per budget; a raise is a new one; the user's own chat isn't told.
    #[tokio::test]
    async fn a_hire_past_most_of_its_budget_is_told_once_per_budget() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let told = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO chat_sessions (id, title, model, role, budget_nanos)
                         VALUES (1, 'Foreman', 'm', 'foreman', 10000000000);
                     INSERT INTO chat_sessions (id, title, model, role, budget_nanos, parent_id)
                         VALUES (2, 'Manager', 'm', 'manager', 2000000000, 1);",
                )?;
                let spend = |nanos: i64| {
                    conn.execute(
                        "INSERT INTO chat_entries
                             (session_id, kind, model, provider, tool_calls, cost_nanos)
                         VALUES (2, 'assistant', 'm', 'openrouter', '[]', ?1)",
                        [nanos],
                    )
                };
                spend(1_590_000_000)?;
                let under = text_of(conn, 2)?;
                spend(30_000_000)?;
                let past = note(conn, 2)?;
                // Its next step's first result takes the note.
                chat_store::set_step_note(conn, 2, past.as_ref())?;
                let call = crate::chat_completions::ToolCall {
                    id: "c".into(),
                    name: "files_read".into(),
                    arguments: "{}".into(),
                };
                chat_store::insert_tool_result(
                    conn,
                    2,
                    &call,
                    &director_machine::Outcome::ok("r".into()),
                    None,
                )?;
                let again = text_of(conn, 2)?;
                conn.execute(
                    "UPDATE chat_sessions SET budget_nanos = 3000000000 WHERE id = 2",
                    [],
                )?;
                let raised = text_of(conn, 2)?;
                spend(800_000_000)?;
                let past_the_raise = text_of(conn, 2)?;
                // The user's chat spent all of its allowance.
                conn.execute(
                    "INSERT INTO chat_entries
                         (session_id, kind, model, provider, tool_calls, cost_nanos)
                     VALUES (1, 'assistant', 'm', 'openrouter', '[]', 9000000000)",
                    [],
                )?;
                let users = text_of(conn, 1)?;
                Ok((
                    under,
                    past.map(|n| (n.text, n.budget)),
                    again,
                    raised,
                    past_the_raise,
                    users,
                ))
            })
            .await
            .unwrap();
        let (under, past, again, raised, past_the_raise, users) = told;
        assert_eq!(under, None, "$1.59 of $2: under 80%");
        assert_eq!(
            past,
            Some((
                "[Your budget: $1.62 of $2.00 spent. If the job needs more than what's left, \
                 finish the step you're on and end your turn with what's done, what's left, and \
                 about what it needs.]"
                    .into(),
                Some(usd(2_000_000_000))
            ))
        );
        assert_eq!(again, None, "told once");
        assert_eq!(raised, None, "$1.62 of $3: under 80%");
        assert!(
            past_the_raise.is_some_and(|text| text.starts_with("[Your budget: $2.42 of $3.00")),
            "a raise is told again"
        );
        assert_eq!(users, None, "an allowance isn't told");
    }

    fn text_of(conn: &Connection, id: i64) -> rusqlite::Result<Option<String>> {
        note(conn, id).map(|note| note.map(|note| note.text))
    }
}
