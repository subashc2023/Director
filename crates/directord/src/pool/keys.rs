//! What a team's paid keys really have (`plans/pool-sources.md`, 1). The pool is the ceiling the
//! team sets; a key's balance is the money behind it at one provider: read from the provider
//! (OpenRouter's credits) or entered by a person from the provider's console, as of a time, less
//! what the team's calls on that provider have cost since (migration 88's triggers add it up).
//! A key with no balance here is checked by the pool alone.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::db::Db;
use crate::money::{UsdNanos, money_from_nanos};
use crate::providers::{self, Pricing};
use crate::teams::Team;

/// Where a key's balance came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "lowercase")]
pub enum ReadFrom {
    /// Read from the provider's API.
    Provider,
    /// Entered by a person, from what the provider's console showed.
    User,
}

/// A team's key's balance, as Settings shows it.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct KeyBalance {
    /// The provider whose key it is (`providers`).
    pub provider: String,
    /// What it had as of `as_of`.
    pub balance: UsdNanos,
    /// What the team's calls on that provider have cost since `as_of`.
    pub spent: UsdNanos,
    /// `balance` less `spent`, never below 0.
    pub left: UsdNanos,
    /// When `balance` was read or entered.
    pub as_of: String,
    /// The day it expires (`YYYY-MM-DD`), when it does.
    pub expires_on: Option<String>,
    pub read_from: ReadFrom,
    /// How fast it is spent, in a listing (`list`); `None` from `get`.
    pub pace: Option<Pace>,
}

/// How fast a key's money is spent, and what that leaves unused when it expires.
#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Pace {
    /// What the team's calls on the provider cost in the last 7 days.
    pub last_week: UsdNanos,
    /// What would be left when it expires, if the last 7 days' pace kept up; `None` for a key
    /// that doesn't expire, or would be spent by then.
    pub unused: Option<UsdNanos>,
}

/// Whether `provider` is one whose calls a team's key pays for, so it can have a balance.
pub fn is_paid(provider: &str) -> bool {
    providers::find(provider).is_some_and(|def| {
        def.inference_key.is_some()
            && matches!(def.pricing, Pricing::Reported | Pricing::Catalog { .. })
    })
}

const COLUMNS: &str = "provider, balance_nanos, spent_nanos, as_of, expires_on, read_from";

fn balance_from(row: &rusqlite::Row) -> rusqlite::Result<KeyBalance> {
    let balance: i64 = row.get(1)?;
    let spent: i64 = row.get(2)?;
    let read_from: String = row.get(5)?;
    Ok(KeyBalance {
        provider: row.get(0)?,
        balance: money_from_nanos(balance)?,
        spent: money_from_nanos(spent)?,
        left: money_from_nanos(balance.saturating_sub(spent).max(0))?,
        as_of: row.get(3)?,
        expires_on: row.get(4)?,
        read_from: if read_from == "provider" {
            ReadFrom::Provider
        } else {
            ReadFrom::User
        },
        pace: None,
    })
}

/// `balance`'s pace: what team `team`'s calls on its provider cost in the last 7 days, and what
/// that pace leaves unused by the end of the day it expires.
fn pace(conn: &Connection, team: i64, balance: &KeyBalance) -> rusqlite::Result<Pace> {
    let (week, days): (i64, Option<f64>) = conn.query_row(
        "SELECT (SELECT COALESCE(SUM(cost_nanos), 0) FROM chat_entries
                 WHERE team_id = ?1 AND provider = ?2 AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days'))
              + (SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_spend
                 WHERE team_id = ?1 AND provider = ?2 AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days'))
              + CASE WHEN ?2 = 'openrouter' THEN
                    (SELECT COALESCE(SUM(cost_nanos), 0) FROM tool_reviews
                     WHERE team_id = ?1 AND created_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days'))
                ELSE 0 END,
                julianday(?3, '+1 day') - julianday('now')",
        params![
            team,
            balance.provider,
            balance.expires_on
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let last_week = money_from_nanos(week)?;
    let unused = days.and_then(|days| {
        let spent = (week as f64 / 7.0) * days.max(0.0);
        let unused = balance.left.nanos() as f64 - spent;
        (unused >= 1.0).then(|| UsdNanos::from_nanos(unused as i64).ok())?
    });
    Ok(Pace { last_week, unused })
}

/// Team `team`'s keys' balances, by provider, each with its pace.
pub fn list(conn: &Connection, team: i64) -> rusqlite::Result<Vec<KeyBalance>> {
    let mut balances: Vec<KeyBalance> = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM key_balances WHERE team_id = ?1 ORDER BY provider"
        ))?
        .query_map([team], balance_from)?
        .collect::<rusqlite::Result<_>>()?;
    for balance in &mut balances {
        balance.pace = Some(pace(conn, team, balance)?);
    }
    Ok(balances)
}

/// Team `team`'s balance on `provider`'s key, when it has one.
pub fn get(conn: &Connection, team: i64, provider: &str) -> rusqlite::Result<Option<KeyBalance>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM key_balances WHERE team_id = ?1 AND provider = ?2"),
        params![team, provider],
        balance_from,
    )
    .optional()
}

/// Sets team `team`'s balance on `provider`'s key to `balance` as of now, as a person entered it,
/// with the day it expires, if any. What was spent before no longer counts.
pub fn enter(
    conn: &Connection,
    team: i64,
    provider: &str,
    balance: UsdNanos,
    expires_on: Option<&str>,
) -> rusqlite::Result<KeyBalance> {
    conn.execute(
        "INSERT INTO key_balances (team_id, provider, balance_nanos, expires_on, read_from)
         VALUES (?1, ?2, ?3, ?4, 'user')
         ON CONFLICT DO UPDATE SET balance_nanos = excluded.balance_nanos, spent_nanos = 0,
             as_of = excluded.as_of, expires_on = excluded.expires_on, read_from = 'user'",
        params![team, provider, balance.nanos(), expires_on],
    )?;
    Ok(get(conn, team, provider)?.expect("just written"))
}

/// Sets team `team`'s balance on `provider`'s key to `balance` as of now, as the provider said;
/// an expiry a person entered stays.
pub fn read(
    conn: &Connection,
    team: i64,
    provider: &str,
    balance: UsdNanos,
) -> rusqlite::Result<KeyBalance> {
    conn.execute(
        "INSERT INTO key_balances (team_id, provider, balance_nanos, read_from)
         VALUES (?1, ?2, ?3, 'provider')
         ON CONFLICT DO UPDATE SET balance_nanos = excluded.balance_nanos, spent_nanos = 0,
             as_of = excluded.as_of, read_from = 'provider'",
        params![team, provider, balance.nanos()],
    )?;
    Ok(get(conn, team, provider)?.expect("just written"))
}

/// A paid provider refused one of team `team`'s calls for want of credit
/// (`ChatError::PaymentRequired`), whichever call it was: a turn's or a compaction's, a title's,
/// `llm_map`'s, memory's or the sentinel's. Its key has nothing left as of now, so the team's next
/// calls on it wait for money (`pool::ready`) until a read or a person says it has some. Nothing
/// for a provider no key pays for.
pub fn out_of_credit(conn: &Connection, team: i64, provider: &str) -> rusqlite::Result<()> {
    if is_paid(provider) {
        read(conn, team, provider, UsdNanos::ZERO)?;
    }
    Ok(())
}

/// `out_of_credit` from a caller that goes on either way: a failure to write it is logged.
pub async fn refused_for_credit(db: &Db, team: i64, provider: &'static str) {
    if let Err(err) = db
        .call(move |conn| out_of_credit(conn, team, provider))
        .await
    {
        tracing::warn!(team, provider, error = %err, "an empty key couldn't be marked so");
    }
}

/// The teams whose OpenRouter balance is due a read from OpenRouter: one never read, or only
/// entered by a person (a read is the truth, where the team has a management key); one read over
/// 15 minutes ago whose calls cost anything in the last hour; and one read empty over a minute
/// ago, so the chats waiting on it go on soon after it is topped up.
pub fn due_reads(conn: &Connection) -> rusqlite::Result<Vec<Team>> {
    conn.prepare(
        "SELECT t.id, o.operator FROM teams t JOIN orgs o ON o.id = t.org_id
         LEFT JOIN key_balances k ON k.team_id = t.id AND k.provider = 'openrouter'
         WHERE k.team_id IS NULL OR k.read_from = 'user'
            OR (k.as_of < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-15 minutes')
                AND EXISTS (SELECT 1 FROM pool_hours h WHERE h.team_id = t.id
                            AND h.hour >= strftime('%Y-%m-%dT%H', 'now', '-1 hour')))
            OR (k.spent_nanos >= k.balance_nanos
                AND k.as_of < strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 minute'))
         ORDER BY t.id",
    )?
    .query_map([], |row| {
        Ok(Team {
            id: row.get(0)?,
            deployment_keys: row.get(1)?,
            manages: true,
        })
    })?
    .collect()
}

/// Forgets team `team`'s balance on `provider`'s key: its calls are checked by the pool alone.
/// Whether there was one.
pub fn forget(conn: &Connection, team: i64, provider: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "DELETE FROM key_balances WHERE team_id = ?1 AND provider = ?2",
        params![team, provider],
    )? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd(nanos: i64) -> UsdNanos {
        UsdNanos::from_nanos(nanos).unwrap()
    }

    /// A key's balance counts down by what the team's calls on that provider cost after it was
    /// set: not another provider's, another team's, or a free call's. Setting it again starts
    /// the count afresh; a read keeps the expiry a person entered.
    #[tokio::test]
    async fn a_keys_balance_counts_down_by_its_teams_calls_on_that_provider() {
        let db = Db::open_in_memory().unwrap();
        let (entered, after, reread, forgot, none) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't'), (2, 1, 'u');
                     INSERT INTO chat_sessions (id, title, model, team_id) VALUES (1, 'a', 'm', 1);
                     INSERT INTO chat_sessions (id, title, model, team_id) VALUES (2, 'b', 'm', 2);
                     INSERT INTO chat_entries (session_id, team_id, kind, model, provider,
                                               tool_calls, cost_nanos)
                         VALUES (1, 1, 'assistant', 'm', 'anthropic', '[]', 7);",
                )?;
                let entered = enter(conn, 1, "anthropic", usd(1000), Some("2099-01-31"))?;
                enter(conn, 1, "openrouter", usd(500), None)?;
                enter(conn, 2, "anthropic", usd(50), None)?;
                conn.execute_batch(
                    "INSERT INTO chat_entries (session_id, team_id, kind, model, provider,
                                               tool_calls, cost_nanos)
                         VALUES (1, 1, 'assistant', 'm', 'anthropic', '[]', 300),
                                (1, 1, 'assistant', 'm', 'machine', '[]', 0),
                                (1, 1, 'assistant', 'm', 'anthropic', '[]', 20),
                                (2, 2, 'assistant', 'm', 'anthropic', '[]', 9);
                     INSERT INTO tool_reviews (session_id, team_id, call_id, tool_name, arguments,
                                               stage, verdict, reason, cost_nanos, ms)
                         VALUES (1, 1, 'c', 'shell_run', '{}', 'screen', 'allow', 'ok', 4, 1);",
                )?;
                let after = list(conn, 1)?;
                let reread = read(conn, 1, "anthropic", usd(900))?;
                let forgot = forget(conn, 1, "openrouter")?;
                let none = get(conn, 1, "openrouter")?;
                Ok((entered, after, reread, forgot, none))
            })
            .await
            .unwrap();
        assert_eq!(
            (
                entered.left,
                entered.expires_on.as_deref(),
                entered.read_from
            ),
            (usd(1000), Some("2099-01-31"), ReadFrom::User),
            "what was spent before it was set doesn't count"
        );
        let [anthropic, openrouter] = &after[..] else {
            panic!("{after:?}");
        };
        assert_eq!((anthropic.spent, anthropic.left), (usd(320), usd(680)));
        assert_eq!(
            (openrouter.spent, openrouter.left),
            (usd(4), usd(496)),
            "the sentinel's reviews go to OpenRouter"
        );
        assert_eq!(
            (
                reread.spent,
                reread.left,
                reread.expires_on.as_deref(),
                reread.read_from
            ),
            (usd(0), usd(900), Some("2099-01-31"), ReadFrom::Provider)
        );
        assert!(forgot);
        assert_eq!(none, None);
        assert_eq!(
            anthropic.pace,
            Some(Pace {
                last_week: usd(327),
                unused: None
            }),
            "the week's calls, those before it was set too; and it'd be spent by its day"
        );
        assert_eq!(
            reread.pace, None,
            "a pace is in a listing only, not on the way to a call"
        );
    }

    /// A key that expires says what the last week's pace would leave of it by its day.
    #[tokio::test]
    async fn a_keys_pace_says_what_would_go_unused_by_its_day() {
        let db = Db::open_in_memory().unwrap();
        let listed = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');
                     INSERT INTO chat_sessions (id, title, model, team_id) VALUES (1, 'a', 'm', 1);
                     INSERT INTO chat_entries (session_id, team_id, kind, model, provider,
                                               tool_calls, cost_nanos, created_at)
                         VALUES (1, 1, 'assistant', 'm', 'anthropic', '[]', 7000000000,
                                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 day')),
                                (1, 1, 'assistant', 'm', 'anthropic', '[]', 99000000000,
                                 '2000-01-01T00:00:00.000Z');",
                )?;
                // $1 a day, and 10 to 11 days to go: about $40 of $50 unused.
                let day: String =
                    conn.query_row("SELECT date('now', '+10 days')", [], |row| row.get(0))?;
                enter(conn, 1, "anthropic", usd(50_000_000_000), Some(&day))?;
                list(conn, 1)
            })
            .await
            .unwrap();
        let pace = listed[0].pace.clone().unwrap();
        assert_eq!(pace.last_week, usd(7_000_000_000));
        let unused = pace.unused.unwrap().nanos();
        assert!(
            (39_000_000_000..=40_000_000_000).contains(&unused),
            "{unused}"
        );
    }

    #[test]
    fn only_a_provider_a_key_pays_for_has_a_balance() {
        assert!(is_paid("openrouter") && is_paid("anthropic") && is_paid("openai"));
        assert!(!is_paid("ollama") && !is_paid("machine") && !is_paid("claude-code"));
        assert!(!is_paid("nobody"));
    }

    /// A refusal for want of credit empties the team's key on that provider, read from the
    /// provider as of now; a free provider's has no balance to empty.
    #[tokio::test]
    async fn out_of_credit_empties_a_paid_key_only() {
        let db = Db::open_in_memory().unwrap();
        let (emptied, free) = db
            .call(|conn| {
                conn.execute_batch(
                    "INSERT INTO orgs (id, name) VALUES (1, 'o');
                     INSERT INTO teams (id, org_id, name) VALUES (1, 1, 't');",
                )?;
                enter(conn, 1, "anthropic", usd(1000), Some("2099-01-31"))?;
                out_of_credit(conn, 1, "anthropic")?;
                out_of_credit(conn, 1, "ollama")?;
                Ok((get(conn, 1, "anthropic")?, get(conn, 1, "ollama")?))
            })
            .await
            .unwrap();
        let emptied = emptied.unwrap();
        assert_eq!(
            (emptied.left, emptied.read_from),
            (UsdNanos::ZERO, ReadFrom::Provider)
        );
        assert_eq!(emptied.expires_on.as_deref(), Some("2099-01-31"));
        assert!(free.is_none());
    }
}
