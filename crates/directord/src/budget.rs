//! Agents' budgets (`plans/foreman.md`). An agent's budget caps what its model calls and their
//! reviews spend. Before each model call, the most the call can cost (`Inference::worst_case`)
//! is checked against what is left, and held (`chat_sessions.reserved_nanos`) until its reply is
//! stored, whose real cost then takes its place. A plain chat has no budget, and nothing is
//! checked.
//!
//! Unknown costs count as zero, as they do in the spend: a call cut by Stop, and an attempt that
//! failed but may still be billed. A review counts once it has run. A budget can be passed by
//! those amounts.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use ts_rs::TS;

use crate::money::UsdNanos;
use crate::sessions;

/// A budget a call is checked against, with what is already spent and held from it.
#[derive(Clone, Copy, Debug)]
pub struct Cap {
    pub budget: UsdNanos,
    pub spent: UsdNanos,
    /// Held for calls in flight, other than the one being checked.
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Short {
    pub budget: UsdNanos,
    pub left: UsdNanos,
}

/// Whether a call that can cost up to `worst` fits every cap in `chain` (the chat's own budget
/// first, then each above it): when what is spent, what is held and `worst` together are within
/// each one's budget. `Err` with the first it doesn't fit.
pub fn decide(chain: &[Cap], worst: UsdNanos) -> Result<(), Short> {
    for cap in chain {
        let total = i128::from(cap.spent.nanos())
            + i128::from(cap.reserved.nanos())
            + i128::from(worst.nanos());
        if total > i128::from(cap.budget.nanos()) {
            return Err(Short {
                budget: cap.budget,
                left: cap.left(),
            });
        }
    }
    Ok(())
}

/// Holds `worst` for session `id`'s next model call, in place of what it held, when the call fits
/// its budget (`decide`); `Err` with the budget it doesn't fit, and then nothing changes. A chat
/// with no budget fits, and holds nothing. Call it in a transaction: on the one writer connection
/// the check and the hold are then one step, so two calls can't both take the last of a budget.
pub fn reserve(conn: &Connection, id: i64, worst: UsdNanos) -> rusqlite::Result<Result<(), Short>> {
    let Some(cap) = cap(conn, id)? else {
        return Ok(Ok(()));
    };
    // The call takes the place of what the chat held: a chat has one call in flight at most.
    let chain = [Cap {
        reserved: UsdNanos::ZERO,
        ..cap
    }];
    if let Err(short) = decide(&chain, worst) {
        return Ok(Err(short));
    }
    conn.execute(
        "UPDATE chat_sessions SET reserved_nanos = ?2 WHERE id = ?1",
        params![id, worst.nanos()],
    )?;
    Ok(Ok(()))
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
    pub budget: UsdNanos,
    /// What its model calls and their reviews have cost (`SessionSpend::total`).
    pub spent: UsdNanos,
    /// The most its call in flight can cost, held until the reply is stored.
    pub reserved: UsdNanos,
    /// What its next calls may spend: the budget less what is spent and held, never below 0.
    pub left: UsdNanos,
}

/// Session `id`'s budget; `None` for a plain chat.
pub fn of(conn: &Connection, id: i64) -> rusqlite::Result<Option<AgentBudget>> {
    Ok(cap(conn, id)?.map(|cap| AgentBudget {
        budget: cap.budget,
        spent: cap.spent,
        reserved: cap.reserved,
        left: cap.left(),
    }))
}

/// Session `id`'s budget with what is spent and held from it; `None` for a plain chat.
fn cap(conn: &Connection, id: i64) -> rusqlite::Result<Option<Cap>> {
    let row: Option<(i64, i64)> = conn
        .query_row(
            "SELECT budget_nanos, reserved_nanos FROM chat_sessions
             WHERE id = ?1 AND budget_nanos IS NOT NULL",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((budget, reserved)) = row else {
        return Ok(None);
    };
    Ok(Some(Cap {
        budget: sessions::money_from_nanos(budget)?,
        spent: sessions::spend(conn, id)?.total,
        reserved: sessions::money_from_nanos(reserved)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd(nanos: i64) -> UsdNanos {
        UsdNanos::from_nanos(nanos).unwrap()
    }

    fn cap(budget: i64, spent: i64, reserved: i64) -> Cap {
        Cap {
            budget: usd(budget),
            spent: usd(spent),
            reserved: usd(reserved),
        }
    }

    /// Every chain of up to three caps on a small grid of amounts, and every worst case on it: a
    /// call is allowed exactly when it takes no cap past its budget, and a refusal names the
    /// first cap it would.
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
            chains.push(vec![*a]);
            // Longer chains on fewer caps, which keeps the run short.
            for b in caps.iter().step_by(7) {
                chains.push(vec![*a, *b]);
                for c in caps.iter().step_by(11) {
                    chains.push(vec![*a, *b, *c]);
                }
            }
        }
        for chain in &chains {
            for worst in amounts {
                let first_short = chain.iter().find(|cap| !fits(cap, worst));
                let expected = first_short.map(|cap| Short {
                    budget: cap.budget,
                    left: usd(
                        (cap.budget.nanos() - cap.spent.nanos() - cap.reserved.nanos()).max(0),
                    ),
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
                budget: usd(10),
                left: usd(5),
            })
        );
        // A budget already passed (a review counts once it has run, or the budget was lowered)
        // has nothing left, and takes no more calls, free ones included.
        let passed = [cap(10, 12, 0)];
        assert_eq!(
            decide(&passed, usd(0)),
            Err(Short {
                budget: usd(10),
                left: usd(0),
            })
        );
    }

    /// A chat's next hold takes the place of its last, which a call that failed or was refused as
    /// too long leaves while the turn goes on.
    #[tokio::test]
    async fn a_chats_next_hold_takes_the_place_of_its_last() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let (held, refused) = db
            .call(|conn| {
                conn.execute(
                    "INSERT INTO chat_sessions (title, model, role, budget_nanos)
                     VALUES ('test', 'm', 'foreman', 10)",
                    [],
                )?;
                let id = conn.last_insert_rowid();
                reserve(conn, id, usd(6))?.unwrap();
                reserve(conn, id, usd(7))?.unwrap();
                let held = of(conn, id)?.unwrap();
                Ok((held, reserve(conn, id, usd(11))?))
            })
            .await
            .unwrap();
        assert_eq!(
            held,
            AgentBudget {
                budget: usd(10),
                spent: usd(0),
                reserved: usd(7),
                left: usd(3),
            }
        );
        // What it held doesn't count against the call that replaces it.
        assert_eq!(
            refused,
            Err(Short {
                budget: usd(10),
                left: usd(10),
            })
        );
    }
}
