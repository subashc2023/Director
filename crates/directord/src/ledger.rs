//! The ledger (`GET /api/ledger`, `plans/foreman.md`): where the model calls of an account's
//! chats went over the last 30 days, and which chats made them. Supply is each team that paid and
//! where its calls went: a provider's API, a machine's model server, a harness, a service a tool
//! paid, or the sentinel's reviews. Demand is each chat's tree, by the chat at its top, and one row
//! for every deleted chat's. Models is each model, by where it ran. All three sum the same calls,
//! so their totals match. A deleted chat's calls stay, summed by day (`deleted_spend`), as in a
//! team's spend (`orgs`). It runs on a read connection (`Db::read`).

use axum::extract::State;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, Row};
use serde::Serialize;
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::money::{UsdNanos, money_from_nanos};
use crate::providers;

/// The days the ledger covers, in UTC: today and the 29 before it.
const DAYS: u32 = 30;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Ledger {
    /// The first day counted, `YYYY-MM-DD` in UTC; the last is today.
    pub since: String,
    /// Each team that paid and where its calls went, most cost first.
    pub supply: Vec<SupplyRow>,
    /// Each chat's tree that made calls, by the chat at its top, most cost first.
    pub demand: Vec<DemandRow>,
    /// Each model the calls went to, by where it ran, most cost first.
    pub models: Vec<ModelRow>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct SupplyRow {
    /// The team that paid, named as the web app names teams: "Personal", or its org's name and
    /// its own. `null` once the team is deleted.
    pub team: Option<String>,
    pub source: SupplySource,
    pub calls: u32,
    /// Those that came with no cost, which `cost` leaves out.
    pub unpriced_calls: u32,
    pub cost: UsdNanos,
    /// Prompt tokens, cached ones included, of the calls that reported them; `null` when none
    /// did. The sentinel's reviews keep no token counts. A JavaScript number: a busy account can
    /// pass a `u32` in 30 days, and nothing comes near 2^53.
    #[ts(type = "number | null")]
    pub prompt_tokens: Option<u64>,
    #[ts(type = "number | null")]
    pub completion_tokens: Option<u64>,
}

/// Where a supply row's calls went.
#[derive(Debug, PartialEq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SupplySource {
    /// A provider's API, by its id (`providers`) and label.
    Provider { id: String, label: String },
    /// A machine's model server (provider `machine`).
    Machine { id: i64, name: String },
    /// The model server of a machine since removed.
    RemovedMachine,
    /// A coding CLI on one of the account's machines (`providers::Base::Harness`): the
    /// provider's id and label, and the machine's: "Codex · TOWER". Paid by its owner's
    /// subscription, so its cost is 0.
    Harness {
        provider: String,
        label: String,
        machine_id: i64,
        machine: String,
    },
    /// The sentinel's reviews of tool calls.
    Reviews,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct DemandRow {
    /// The chat at the top of the tree, standing for all of it; `null` for the row of every
    /// deleted chat, titled `DELETED_CHATS`.
    pub session_id: Option<i64>,
    pub title: String,
    /// An agent tree: the Director's calls and those of every agent below it.
    pub tree: bool,
    pub calls: u32,
    /// Those that came with no cost, which `cost` leaves out.
    pub unpriced_calls: u32,
    pub cost: UsdNanos,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct ModelRow {
    pub source: SupplySource,
    /// The model as its provider named it; `null` for the sentinel's reviews, one row for every
    /// model they used: a review keeps only the model whose verdict it is.
    pub model: Option<String>,
    pub calls: u32,
    /// Those that came with no cost, which `cost` leaves out.
    pub unpriced_calls: u32,
    pub cost: UsdNanos,
    /// As `SupplyRow`'s.
    #[ts(type = "number | null")]
    pub prompt_tokens: Option<u64>,
    /// Of `prompt_tokens`, those read from the provider's prompt cache, of the calls that
    /// reported them; `null` when none did.
    #[ts(type = "number | null")]
    pub cached_tokens: Option<u64>,
    #[ts(type = "number | null")]
    pub completion_tokens: Option<u64>,
}

pub fn routes() -> Router<Db> {
    Router::new().route("/ledger", get(show))
}

/// The signed-in account's ledger.
async fn show(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Ledger>, ApiError> {
    Ok(Json(db.read(move |conn| ledger(conn, user)).await?))
}

/// The demand row of every deleted chat's calls.
pub const DELETED_CHATS: &str = "Deleted chats";

/// What counts as spend, once: the CTE `spend`, one row per model call (an assistant or compaction
/// entry), per review that made any (`tool_reviews`, with its own count of them) and per tool's
/// paid work (`tool_spend`: a search's provider is its service). Every reader of spend (a
/// budget, a team, the ledger, a session, `sessions::delete`) filters it, so a new paid source is
/// added here and nowhere else. Write it after `WITH` (or `WITH RECURSIVE`) and any CTEs before.
///
/// `entry_id` is the entry's id, null for the others. `provider`, `machine_id` and `model` are
/// where a call went (null for a review); the entry's machine is its own `model_machine_id`. No
/// other kind of entry holds a cost (`chat_entries`' CHECK). A review that made no calls
/// (`calls` 0: it was decided by a rule) still counts for its cost, but isn't a call to list, so
/// the readers that list calls (`calls_cte`, `sessions::delete`) take `calls > 0`.
pub(crate) const SPEND: &str = "spend(session_id, team_id, entry_id, at, review, provider,
          machine_id, model, calls, unpriced, cost, prompt, cached, completion) AS (
        SELECT session_id, team_id, id, created_at, 0, provider, model_machine_id, model, 1,
               cost_nanos IS NULL, cost_nanos, prompt_tokens, cached_tokens, completion_tokens
        FROM chat_entries WHERE kind IN ('assistant', 'compaction')
        UNION ALL
        SELECT session_id, team_id, NULL, created_at, 1, NULL, NULL, NULL, model_calls,
               unpriced_calls, cost_nanos, NULL, NULL, NULL
        FROM tool_reviews
        UNION ALL
        SELECT session_id, team_id, NULL, created_at, 0, provider, machine_id, model, calls,
               unpriced_calls, cost_nanos, prompt_tokens, NULL, completion_tokens
        FROM tool_spend
    )";

/// Every model call made in account ?1's chats since day ?2, as table `calls`: a row of `spend`
/// each, with the chat's tree root (`root`), the team that paid, and where the call went
/// (`provider`, `machine_id` and `model`; all null for a review); then deleted chats' calls, a row
/// per group `sessions::delete` kept, with no root. A harness's replies name no machine
/// (`chat_store::insert_assistant`): theirs is their chat's, which a harness worker can't move.
///
/// It reads only the window's calls, through the indexes by chat and time (`chat_entries_spend`,
/// `tool_reviews_by_session`). `p.session_id IN (SELECT id FROM mine)` is there so SQLite pushes
/// the account's chats, and `p.at >= ?2` the window, into `spend`'s arms; the join alone would
/// scan every account's rows. A test holds it to that plan.
fn calls_cte() -> String {
    format!(
        "WITH RECURSIVE
    mine(id, root) AS (
        SELECT id, id FROM chat_sessions WHERE user_id = ?1 AND parent_id IS NULL
        UNION ALL
        SELECT s.id, mine.root FROM chat_sessions s JOIN mine ON s.parent_id = mine.id
    ),
    {SPEND},
    calls(root, team_id, review, provider, machine_id, model, calls, unpriced, cost, prompt,
          cached, completion) AS (
        SELECT mine.root, p.team_id, p.review, p.provider,
               CASE WHEN p.entry_id IS NOT NULL AND p.provider IN ('claude-code', 'codex')
                    THEN s.machine_id ELSE p.machine_id END,
               p.model, p.calls, p.unpriced, p.cost, p.prompt, p.cached, p.completion
        FROM mine JOIN spend p ON p.session_id = mine.id
             JOIN chat_sessions s ON s.id = mine.id
        WHERE p.session_id IN (SELECT id FROM mine) AND p.calls > 0 AND p.at >= ?2
        UNION ALL
        SELECT NULL, team_id, review, provider, machine_id, model, calls, unpriced_calls,
               cost_nanos, prompt_tokens, cached_tokens, completion_tokens
        FROM deleted_spend WHERE user_id = ?1 AND day >= ?2
    )"
    )
}

/// `user`'s ledger as of now.
pub fn ledger(conn: &Connection, user: UserId) -> rusqlite::Result<Ledger> {
    let since: String = conn.query_row(
        &format!("SELECT date('now', '-{} days')", DAYS - 1),
        [],
        |row| row.get(0),
    )?;
    let calls = calls_cte();
    let supply = conn
        .prepare(&format!(
            "{calls}
             SELECT o.personal_of IS NOT NULL, o.name, t.name, c.review, c.provider,
                    c.machine_id, m.name, SUM(c.calls), SUM(c.unpriced),
                    COALESCE(SUM(c.cost), 0), SUM(c.prompt), SUM(c.completion)
             FROM calls c
             LEFT JOIN teams t ON t.id = c.team_id
             LEFT JOIN orgs o ON o.id = t.org_id
             LEFT JOIN machines m ON m.id = c.machine_id
             GROUP BY c.team_id, c.review, c.provider, c.machine_id
             ORDER BY 10 DESC, 8 DESC, c.team_id, c.review, c.provider, c.machine_id"
        ))?
        .query_map(rusqlite::params![user.0, since], supply_row)?
        .collect::<Result<_, _>>()?;
    // Deleted chats' calls have no root, so they group together.
    let demand = conn
        .prepare(&format!(
            "{calls}
             SELECT c.root, s.title, s.role IS NOT NULL, SUM(c.calls), SUM(c.unpriced),
                    COALESCE(SUM(c.cost), 0)
             FROM calls c LEFT JOIN chat_sessions s ON s.id = c.root
             GROUP BY c.root
             ORDER BY 6 DESC, 4 DESC, c.root DESC"
        ))?
        .query_map(rusqlite::params![user.0, since], |row| {
            let session_id: Option<i64> = row.get(0)?;
            Ok(DemandRow {
                session_id,
                title: match session_id {
                    Some(_) => row.get(1)?,
                    None => DELETED_CHATS.to_owned(),
                },
                tree: row.get::<_, Option<bool>>(2)?.unwrap_or(false),
                calls: count(row.get(3)?),
                unpriced_calls: count(row.get(4)?),
                cost: money_from_nanos(row.get(5)?)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let models = conn
        .prepare(&format!(
            "{calls}
             SELECT c.review, c.provider, c.machine_id, m.name, c.model, SUM(c.calls),
                    SUM(c.unpriced), COALESCE(SUM(c.cost), 0), SUM(c.prompt), SUM(c.cached),
                    SUM(c.completion)
             FROM calls c LEFT JOIN machines m ON m.id = c.machine_id
             GROUP BY c.review, c.provider, c.machine_id, c.model
             ORDER BY 8 DESC, 6 DESC, c.review, c.provider, c.machine_id, c.model"
        ))?
        .query_map(rusqlite::params![user.0, since], |row| {
            Ok(ModelRow {
                source: call_source(row, 0)?,
                model: row.get(4)?,
                calls: count(row.get(5)?),
                unpriced_calls: count(row.get(6)?),
                cost: money_from_nanos(row.get(7)?)?,
                prompt_tokens: tokens(row.get(8)?)?,
                cached_tokens: tokens(row.get(9)?)?,
                completion_tokens: tokens(row.get(10)?)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(Ledger {
        since,
        supply,
        demand,
        models,
    })
}

/// Where a group of calls went, from four columns starting at `first`: `calls.review`,
/// `calls.provider`, `calls.machine_id` and the machine's name.
fn call_source(row: &Row, first: usize) -> rusqlite::Result<SupplySource> {
    if row.get(first)? {
        return Ok(SupplySource::Reviews);
    }
    // Every assistant and compaction entry names its provider.
    let provider: String = row.get(first + 1)?;
    let source = match (provider.as_str(), row.get(first + 2)?, row.get(first + 3)?) {
        ("machine", Some(id), Some(name)) => SupplySource::Machine { id, name },
        ("machine", _, _) => SupplySource::RemovedMachine,
        (id, Some(machine_id), Some(machine)) if providers::harness_of(id).is_some() => {
            SupplySource::Harness {
                label: providers::find(id).map_or(id, |def| def.label).to_owned(),
                provider: provider.clone(),
                machine_id,
                machine,
            }
        }
        (id, _, _) => SupplySource::Provider {
            // A service's calls (`tool_spend`) are a supply of their own.
            label: providers::label_of(id).to_owned(),
            id: provider,
        },
    };
    Ok(source)
}

fn supply_row(row: &Row) -> rusqlite::Result<SupplyRow> {
    let personal: bool = row.get(0)?;
    let org: Option<String> = row.get(1)?;
    let team: Option<String> = row.get(2)?;
    Ok(SupplyRow {
        team: team.map(|team| match org {
            Some(org) if !personal => format!("{org} · {team}"),
            _ => team,
        }),
        source: call_source(row, 3)?,
        calls: count(row.get(7)?),
        unpriced_calls: count(row.get(8)?),
        cost: money_from_nanos(row.get(9)?)?,
        prompt_tokens: tokens(row.get(10)?)?,
        completion_tokens: tokens(row.get(11)?)?,
    })
}

/// A sum of token counts, which are never negative (`chat_entries`' CHECK).
fn tokens(sum: Option<i64>) -> rusqlite::Result<Option<u64>> {
    sum.map(|n| {
        u64::try_from(n)
            .map_err(|err| crate::db::column_error(0, rusqlite::types::Type::Integer, err))
    })
    .transpose()
}

/// Call counts past u32 are far beyond any real account; they stop at the maximum.
fn count(n: i64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::sessions::tests::insert_user;
    use crate::teams;

    async fn get_ledger(db: &Db, user: UserId) -> Value {
        let app = routes().layer(Extension(user)).with_state(db.clone());
        let res = app
            .oneshot(
                Request::get("/ledger")
                    .header(header::HOST, "127.0.0.1:7777")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A harness worker's replies are supply of their own, on its chat's machine: "Codex · gufo",
    /// with its tokens and no cost.
    #[test]
    fn the_ledger_reads_its_windows_calls_by_chat_and_time() {
        let db = Db::open_in_memory().unwrap();
        let plan: Vec<String> = db
            .call_now(|conn| {
                conn.prepare(&format!(
                    "EXPLAIN QUERY PLAN {} SELECT count(*) FROM calls",
                    calls_cte()
                ))?
                .query_map(rusqlite::params![1, "2026-11-01"], |row| row.get(3))?
                .collect()
            })
            .unwrap();
        let plan = plan.join("\n");
        for index in [
            "chat_entries_spend (session_id=? AND created_at>?)",
            "tool_reviews_by_session (session_id=? AND created_at>?)",
        ] {
            assert!(plan.contains(index), "{index}:\n{plan}");
        }
    }

    #[tokio::test]
    async fn a_harness_workers_calls_are_supply_on_its_machine() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| {
                let ada = insert_user(conn, "ada@example.com");
                let mine = teams::personal(conn, ada)?.unwrap().id;
                conn.execute_batch(&format!(
                    "INSERT INTO machines (id, user_id, name, os, token_hash)
                         VALUES (7, {ada}, 'gufo', 'linux', 'h');
                     INSERT INTO chat_sessions (id, user_id, team_id, title, model, provider,
                                                machine_id)
                         VALUES (1, {ada}, {mine}, 'Worker', 'gpt-5.6-luna', 'codex', 7);
                     INSERT INTO chat_entries (session_id, kind, model, tool_calls, provider,
                                               team_id, cost_nanos, prompt_tokens,
                                               completion_tokens)
                         VALUES (1, 'assistant', 'gpt-5.6-luna', '[]', 'codex', {mine}, 0, 30, 3),
                                (1, 'assistant', 'gpt-5.6-luna', '[]', 'codex', {mine}, 0, NULL,
                                 NULL);",
                    ada = ada.0,
                ))?;
                Ok(ada)
            })
            .await
            .unwrap();
        let ledger = get_ledger(&db, ada).await;
        let supply = &ledger["supply"][0];
        assert_eq!(
            supply["source"],
            json!({"kind": "harness", "provider": "codex", "label": "Codex", "machine_id": 7,
                   "machine": "gufo"})
        );
        assert_eq!(
            (&supply["calls"], &supply["cost"], &supply["prompt_tokens"]),
            (&json!(2), &json!(0), &json!(30))
        );
    }

    /// A tool's paid work (`tool_spend`): a search, a service's own supply, and a fan-out's calls
    /// to a provider. Both count in the ledger, the chat's spend, its budget and its hirer's
    /// track record, and stay in the ledger once the chat is deleted.
    #[tokio::test]
    async fn a_tools_paid_work_counts_wherever_spend_is_added_up_and_outlives_its_chat() {
        let db = Db::open_in_memory().unwrap();
        let ada = db
            .call(|conn| {
                let ada = insert_user(conn, "ada@example.com");
                let mine = teams::personal(conn, ada)?.unwrap().id;
                conn.execute_batch(&format!(
                    "INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos, parent_id, provider)
                         VALUES (1, {ada}, {mine}, 'Boss', 'm', 'foreman', 20000000, NULL,
                                 'openrouter'),
                                (2, {ada}, {mine}, 'Finder', 'x/y', 'worker', 17000000, 1,
                                 'openrouter');
                     INSERT INTO tool_spend (session_id, call_id, team_id, provider, model, calls,
                                             unpriced_calls, cost_nanos, prompt_tokens,
                                             completion_tokens)
                         VALUES (2, 'c1', {mine}, 'tavily', NULL, 2, 0, 16000000, NULL, NULL),
                                (2, 'c2', {mine}, 'openrouter', 'x/y', 3, 1, 300, 30, 6);",
                    ada = ada.0,
                ))?;
                Ok(ada)
            })
            .await
            .unwrap();

        let tavily = json!({ "kind": "provider", "id": "tavily", "label": "Tavily" });
        let openrouter = json!({ "kind": "provider", "id": "openrouter", "label": "OpenRouter" });
        let supply = json!([
            { "team": "Personal", "source": tavily, "calls": 2, "unpriced_calls": 0,
              "cost": 16_000_000, "prompt_tokens": null, "completion_tokens": null },
            { "team": "Personal", "source": openrouter, "calls": 3, "unpriced_calls": 1,
              "cost": 300, "prompt_tokens": 30, "completion_tokens": 6 },
        ]);
        let ledger = get_ledger(&db, ada).await;
        assert_eq!(ledger["supply"], supply);
        assert_eq!(
            (&ledger["models"][0]["model"], &ledger["models"][1]["model"]),
            (&Value::Null, &json!("x/y"))
        );
        assert_eq!(
            (&ledger["demand"][0]["calls"], &ledger["demand"][0]["cost"]),
            (&json!(5), &json!(16_000_300))
        );
        db.call(move |conn| {
            let spend = crate::sessions::context(conn, 2, "x/y".into(), 0, 0, 0, None)?.spend;
            assert_eq!(
                (spend.total.nanos(), spend.model_calls, spend.unpriced_calls),
                (16_000_300, 5, 1)
            );
            assert_eq!((spend.prompt_tokens, spend.completion_tokens), (30, 6));
            // 16,000,300 of the worker's 17,000,000, and of the foreman's 20,000,000 above it.
            let worst = UsdNanos::from_nanos(1_000_000).unwrap();
            assert!(crate::budget::reserve(conn, 2, worst)?.is_err());
            let record = crate::agents::track_record(conn, ada)?;
            assert_eq!(record[0].spent.nanos(), 16_000_300);
            crate::sessions::delete(conn, ada, 1).map(drop)
        })
        .await
        .unwrap();
        let ledger = get_ledger(&db, ada).await;
        assert_eq!(ledger["supply"], supply, "as before the delete");
        assert_eq!(
            (&ledger["demand"][0]["title"], &ledger["demand"][0]["cost"]),
            (&json!(DELETED_CHATS), &json!(16_000_300))
        );
    }

    /// Ada's foreman and its worker, her plain chat paid by an org's team, her chat whose one
    /// review made no model call, and Bob's chat. Each kind of call: a provider's, a compaction,
    /// a machine's, a removed machine's, reviews, one unpriced, and one the day before the
    /// ledger begins; two models of one provider, and cached tokens on some calls.
    #[tokio::test]
    async fn supply_demand_and_models_sum_the_same_calls_of_the_accounts_chats_in_30_days() {
        let db = Db::open_in_memory().unwrap();
        let (ada, bob, since) = db
            .call(|conn| {
                let ada = insert_user(conn, "ada@example.com");
                let bob = insert_user(conn, "bob@example.com");
                let mine = teams::personal(conn, ada)?.unwrap().id;
                let bobs = teams::personal(conn, bob)?.unwrap().id;
                conn.execute_batch(&format!(
                    "INSERT INTO orgs (id, name) VALUES (50, 'Acme');
                     INSERT INTO teams (id, org_id, name) VALUES (51, 50, 'Ops');
                     INSERT INTO machines (id, user_id, name, os, token_hash)
                         VALUES (7, {ada}, 'gufo', 'linux', 'h');
                     INSERT INTO chat_sessions (id, user_id, team_id, title, model, role,
                                                budget_nanos, parent_id)
                         VALUES (1, {ada}, {mine}, 'Boss', 'm', 'foreman', 10, NULL),
                                (2, {ada}, {mine}, 'Fixer', 'm', 'worker', 5, 1),
                                (3, {ada}, {mine}, 'Notes', 'm', NULL, NULL, NULL),
                                (4, {bob}, {bobs}, 'Bob''s', 'm', NULL, NULL, NULL),
                                (5, {ada}, {mine}, 'Quiet', 'm', NULL, NULL, NULL);
                     INSERT INTO chat_entries (id, session_id, kind, text, model, tool_calls,
                                               provider, model_machine_id, team_id, cost_nanos,
                                               prompt_tokens, completion_tokens, created_at)
                         VALUES
                         (1, 1, 'user', 'go', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
                          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                         (2, 1, 'assistant', NULL, 'm', '[]', 'anthropic', NULL, {mine}, 100,
                          10, 1, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                         (3, 2, 'assistant', NULL, 'm', '[]', 'anthropic', NULL, {mine}, 200,
                          20, 2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                         (4, 2, 'assistant', NULL, 'm', '[]', 'machine', 7, {mine}, 0, 30, 3,
                          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                         (5, 3, 'assistant', NULL, 'm', '[]', 'openrouter', NULL, 51, NULL, 40,
                          4, date('now', '-29 days') || 'T00:00:00.000Z'),
                         (6, 3, 'assistant', NULL, 'm', '[]', 'openrouter', NULL, 51, 400, 50, 5,
                          date('now', '-30 days') || 'T23:59:59.999Z'),
                         (7, 3, 'assistant', NULL, 'm', '[]', 'machine', NULL, 51, 0, 1, 1,
                          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                         (8, 4, 'assistant', NULL, 'm', '[]', 'anthropic', NULL, {bobs}, 1000,
                          60, 6, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
                     INSERT INTO chat_entries (session_id, kind, text, model, provider, team_id,
                                               cost_nanos, prompt_tokens, completion_tokens,
                                               first_kept_id, tokens_before)
                         VALUES (1, 'compaction', 'summary', 'm', 'anthropic', {mine}, 10, 5, 1,
                                 2, 99);
                     INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments,
                                               team_id, stage, verdict, reason, cost_nanos,
                                               model_calls, unpriced_calls, ms)
                         VALUES (2, 'a', 'shell', '{{}}', {mine}, 'review', 'allow', 'ok', 50,
                                 2, 0, 1),
                                (5, 'b', 'shell', '{{}}', NULL, 'rule', 'allow', 'ok', 0, 0, 0,
                                 1),
                                (3, 'c', 'shell', '{{}}', 51, 'screen', 'allow', 'ok', 0, 1, 1,
                                 1);
                     INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments,
                                               team_id, stage, verdict, reason, cost_nanos,
                                               model_calls, unpriced_calls, ms, created_at)
                         VALUES (3, 'd', 'shell', '{{}}', 51, 'screen', 'allow', 'ok', 9, 1, 0,
                                 1, date('now', '-30 days') || 'T23:59:59.999Z');
                     UPDATE chat_entries SET model = 'n' WHERE id = 3;
                     UPDATE chat_entries SET cached_tokens = 4 WHERE id = 2;
                     UPDATE chat_entries SET cached_tokens = 2 WHERE kind = 'compaction';",
                    ada = ada.0,
                    bob = bob.0,
                ))?;
                let since: String =
                    conn.query_row("SELECT date('now', '-29 days')", [], |row| row.get(0))?;
                Ok((ada, bob, since))
            })
            .await
            .unwrap();

        let ledger = get_ledger(&db, ada).await;

        let provider =
            |id: &str, label: &str| json!({ "kind": "provider", "id": id, "label": label });
        let supply = |team: &str, source: Value, calls, unpriced, cost, tokens: Value| {
            json!({ "team": team, "source": source, "calls": calls, "unpriced_calls": unpriced,
                    "cost": cost, "prompt_tokens": tokens[0], "completion_tokens": tokens[1] })
        };
        // Tokens: prompt, cached, completion.
        let model = |source: Value, model: Value, calls, unpriced, cost, tokens: Value| {
            json!({ "source": source, "model": model, "calls": calls, "unpriced_calls": unpriced,
                    "cost": cost, "prompt_tokens": tokens[0], "cached_tokens": tokens[1],
                    "completion_tokens": tokens[2] })
        };
        assert_eq!(
            ledger,
            json!({
                "since": since,
                "supply": [
                    supply("Personal", provider("anthropic", "Anthropic"), 3, 0, 310, json!([35, 4])),
                    supply("Personal", json!({ "kind": "reviews" }), 2, 0, 50, json!([null, null])),
                    supply("Personal", json!({ "kind": "machine", "id": 7, "name": "gufo" }), 1, 0,
                           0, json!([30, 3])),
                    supply("Acme · Ops", json!({ "kind": "removed_machine" }), 1, 0, 0,
                           json!([1, 1])),
                    supply("Acme · Ops", provider("openrouter", "OpenRouter"), 1, 1, 0,
                           json!([40, 4])),
                    supply("Acme · Ops", json!({ "kind": "reviews" }), 1, 1, 0, json!([null, null])),
                ],
                "demand": [
                    { "session_id": 1, "title": "Boss", "tree": true, "calls": 6,
                      "unpriced_calls": 0, "cost": 360 },
                    { "session_id": 3, "title": "Notes", "tree": false, "calls": 3,
                      "unpriced_calls": 2, "cost": 0 },
                ],
                // Reviews are one row across teams; ties in cost and calls go by source.
                "models": [
                    model(provider("anthropic", "Anthropic"), json!("n"), 1, 0, 200,
                          json!([20, null, 2])),
                    model(provider("anthropic", "Anthropic"), json!("m"), 2, 0, 110,
                          json!([15, 6, 2])),
                    model(json!({ "kind": "reviews" }), json!(null), 3, 1, 50,
                          json!([null, null, null])),
                    model(json!({ "kind": "removed_machine" }), json!("m"), 1, 0, 0,
                          json!([1, null, 1])),
                    model(json!({ "kind": "machine", "id": 7, "name": "gufo" }), json!("m"), 1,
                          0, 0, json!([30, null, 3])),
                    model(provider("openrouter", "OpenRouter"), json!("m"), 1, 1, 0,
                          json!([40, null, 4])),
                ],
            })
        );
        let sum = |rows: &Value, field: &str| -> i64 {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|row| row[field].as_i64().unwrap())
                .sum()
        };
        for field in ["calls", "unpriced_calls", "cost"] {
            assert_eq!(
                sum(&ledger["supply"], field),
                sum(&ledger["demand"], field),
                "{field}"
            );
            assert_eq!(
                sum(&ledger["supply"], field),
                sum(&ledger["models"], field),
                "{field}"
            );
        }

        // Bob's has his call alone.
        let theirs = get_ledger(&db, bob).await;
        assert_eq!(
            (
                &theirs["supply"][0]["cost"],
                theirs["supply"].as_array().unwrap().len()
            ),
            (&json!(1000), 1)
        );
        assert_eq!(theirs["demand"][0]["title"], "Bob's");

        // Deleting Notes and the Boss's tree changes no total: their calls are one row now.
        db.call(move |conn| {
            for chat in [3, 1] {
                assert!(crate::sessions::delete(conn, ada, chat)?);
            }
            Ok(())
        })
        .await
        .unwrap();
        let after = get_ledger(&db, ada).await;
        assert_eq!(
            (&after["supply"], &after["models"]),
            (&ledger["supply"], &ledger["models"])
        );
        assert_eq!(
            after["demand"],
            json!([{ "session_id": null, "title": DELETED_CHATS, "tree": false, "calls": 9,
                     "unpriced_calls": 2, "cost": 360 }])
        );
        assert_eq!(get_ledger(&db, bob).await, theirs);
    }
}
