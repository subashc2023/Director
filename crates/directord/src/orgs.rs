//! Organizations, their members and teams, and invites to join them: the routes that change who
//! is in what. `teams` finds the team a request or a chat uses; this module manages them.
//!
//! Every query is scoped to the caller: an org they aren't in, with its teams and invites, is a
//! 404, like a missing one. Managing an org (its name, members, teams and invites) needs its
//! owner or admin role; deleting it, and making or unmaking owners, needs an owner. A personal
//! org (`teams::ensure_personal`) never changes: its one team is its owner's alone.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post, put};
use axum::{Extension, Json, Router};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::{self, Caller, UserId};
use crate::db::Db;
use crate::http::ApiError;
use crate::keys::Keys;
use crate::ledger::SPEND;
use crate::money::{PeriodSpend, UsdNanos, money_from_nanos};
use crate::pool::keys::KeyBalance;
use crate::pool::{self, Pool};
use crate::teams;

/// The team a new org starts with, its maker in it.
const EVERYONE: &str = "Everyone";
/// Most unused invites an org may have at once, so their list stays short.
const MAX_PENDING_INVITES: i64 = 100;
/// Most orgs an account owns besides its personal one: with each org's wiki limit, it bounds
/// what an account can make the server keep (`plans/storage-limits.md`). The server's owner has
/// no such cap, and an org it made for others follows its limits like anyone's.
const MAX_OWNED_ORGS: i64 = 5;
/// Most teams an org has, which share its wiki limit. An org already over it keeps its teams.
const MAX_TEAMS: i64 = 20;

/// SQLite expressions for "now" and an invite's lifetime, in the format the tables store.
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
const IN_7_DAYS: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+7 days')";

/// The org routes' services: the database, and the key store, which forgets a deleted team's
/// saved keys.
pub struct Orgs {
    db: Db,
    keys: Arc<Keys>,
}

impl Orgs {
    pub fn new(db: Db, keys: Arc<Keys>) -> Self {
        Self { db, keys }
    }
}

// ---------------------------------------------------------------------------------------------
// API types (generated to apps/web/app/bindings)
// ---------------------------------------------------------------------------------------------

/// What an account may do in an org.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// What an admin may, and deleting the org and making or unmaking owners.
    Owner,
    /// The org's name, members, teams, invites and team keys; may use every team of the org.
    Admin,
    /// Uses the teams they are in.
    Member,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Member => "member",
        }
    }

    fn manages(self) -> bool {
        match self {
            Role::Owner | Role::Admin => true,
            Role::Member => false,
        }
    }
}

/// The CHECK on `org_members.role` and `invites.role` keeps them to these names.
impl FromSql for Role {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "owner" => Ok(Role::Owner),
            "admin" => Ok(Role::Admin),
            "member" => Ok(Role::Member),
            other => Err(FromSqlError::Other(
                format!("unknown role {other:?}").into(),
            )),
        }
    }
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Org {
    pub id: i64,
    pub name: String,
    /// The caller's personal org: its one team is theirs alone, and it takes no members, teams
    /// or invites.
    pub personal: bool,
    /// The caller's role in it.
    pub role: Role,
    /// Owners, then admins, then members, each by name.
    pub members: Vec<Member>,
    /// By name.
    pub teams: Vec<OrgTeam>,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Member {
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub role: Role,
}

/// A team as its org lists it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct OrgTeam {
    pub id: i64,
    pub name: String,
    /// The `Member::user_id`s of the accounts in it, ascending. The org's owners and admins may
    /// use it too, in it or not.
    pub members: Vec<i64>,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct OrgName {
    /// Trimmed; 1 to 100 characters.
    pub name: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct TeamName {
    /// Trimmed; 1 to 100 characters, and no other team of the org's.
    pub name: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct MemberUpdate {
    pub role: Role,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct NewInvite {
    /// `admin` or `member`.
    pub role: Role,
    /// Teams of the org whoever accepts joins; one named twice counts once.
    pub team_ids: Vec<i64>,
}

/// An unused invite, as the org's owners and admins see it.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Invite {
    pub id: i64,
    pub role: Role,
    /// The teams whoever accepts joins, ascending; a team deleted since drops out.
    pub team_ids: Vec<i64>,
    /// The name of the account that made it.
    pub invited_by: String,
    pub created_at: String,
    pub expires_at: String,
}

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct CreatedInvite {
    pub invite: Invite,
    /// Shown only now: the server keeps its hash. The link to send is `/invite#<token>` on the
    /// server's address.
    pub token: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct InviteToken {
    pub token: String,
}

/// What a team paid for: the model calls of chats while they were in it, the sentinel's reviews
/// of their tool calls included, by when the calls were made, in UTC.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct TeamSpend {
    /// Recorded costs, BYOK charges included: since midnight, since Monday, since the 1st, and
    /// ever.
    pub spend: PeriodSpend,
    /// Every model call it paid for.
    pub model_calls: u32,
    /// Those that came with no cost, which `spend` leaves out.
    pub unpriced_calls: u32,
}

/// What an invite offers, for whoever holds its link.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct InvitePreview {
    /// The org's name.
    pub org: String,
    pub role: Role,
    /// The names of the teams it joins, by name.
    pub teams: Vec<String>,
    /// The name of the account that made it.
    pub invited_by: String,
    pub expires_at: String,
}

// ---------------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------------

/// The org, team and invite routes. Each checks the caller's role itself; `invites/lookup` is
/// the one that needs no login (`http::is_public`).
pub fn routes() -> Router<Arc<Orgs>> {
    Router::new()
        .route("/orgs", get(list_orgs).post(create_org))
        .route("/orgs/{id}", patch(rename_org).delete(delete_org))
        .route(
            "/orgs/{id}/members/{user}",
            patch(set_role).delete(remove_member),
        )
        .route("/orgs/{id}/teams", post(create_team))
        .route("/orgs/{id}/invites", get(list_invites).post(create_invite))
        .route("/orgs/{id}/invites/{invite}", delete(revoke_invite))
        .route("/teams/{id}", patch(rename_team).delete(delete_team))
        .route("/teams/{id}/spend", get(team_spend))
        .route(
            "/teams/{id}/pool",
            get(team_pool).post(add_to_pool).patch(set_pool),
        )
        .route("/teams/{id}/pool/go-on", post(go_on))
        .route("/teams/{id}/pool/keys", get(key_balances))
        .route(
            "/teams/{id}/pool/keys/{provider}",
            put(enter_key_balance).delete(forget_key_balance),
        )
        .route(
            "/teams/{id}/members/{user}",
            put(add_team_member).delete(remove_team_member),
        )
        .route("/invites/lookup", post(lookup))
        .route("/invites/accept", post(accept))
}

/// The orgs the caller is in, personal first, then by name.
async fn list_orgs(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Org>>, ApiError> {
    Ok(Json(orgs.db.call(move |conn| list(conn, user)).await?))
}

/// Makes an org with the caller as its owner, and a team "Everyone" with them in it.
async fn create_org(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<OrgName>,
) -> Result<(StatusCode, Json<Org>), ApiError> {
    caller.require_full()?;
    let name = auth::parse_name(&input.name).map_err(ApiError::bad_request)?;
    let org = in_tx(&orgs.db, move |tx| {
        if owns_most(tx, user)? {
            return Err(ApiError::bad_request(format!(
                "you own {MAX_OWNED_ORGS} organizations, the most an account may; delete one first"
            )));
        }
        let id: i64 = tx.query_row(
            "INSERT INTO orgs (name) VALUES (?1) RETURNING id",
            [&name],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO org_members (org_id, user_id, role) VALUES (?1, ?2, 'owner')",
            params![id, user.0],
        )?;
        let team: i64 = tx.query_row(
            "INSERT INTO teams (org_id, name) VALUES (?1, ?2) RETURNING id",
            params![id, EVERYONE],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
            params![team, user.0],
        )?;
        Ok(detail(tx, &require(tx, user, id)?)?)
    })
    .await?;
    tracing::info!(org_id = org.id, user_id = user.0, "organization created");
    Ok((StatusCode::CREATED, Json(org)))
}

async fn rename_org(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<OrgName>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    let name = auth::parse_name(&input.name).map_err(ApiError::bad_request)?;
    in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        tx.execute(
            "UPDATE orgs SET name = ?2 WHERE id = ?1",
            params![org.id, name],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes the org with its teams, their saved keys and projects, and its invites. The chats in
/// its teams move to their accounts' personal teams first, since a chat needs a team.
async fn delete_org(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.own()?;
        let team_ids: Vec<i64> = tx
            .prepare("SELECT id FROM teams WHERE org_id = ?1")?
            .query_map([org.id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        for team in team_ids {
            teams::move_chats_home(tx, team)?;
        }
        tx.execute("DELETE FROM orgs WHERE id = ?1", [org.id])?;
        Ok(())
    })
    .await?;
    orgs.keys.reload().await?;
    tracing::info!(org_id = id, user_id = user.0, "organization deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Whether `user` owns `MAX_OWNED_ORGS` orgs besides their personal one, so may own no more;
/// never for the server's owner.
fn owns_most(conn: &Connection, user: UserId) -> rusqlite::Result<bool> {
    if teams::is_operator(conn, user)? {
        return Ok(false);
    }
    let owned: i64 = conn.query_row(
        "SELECT COUNT(*) FROM org_members m JOIN orgs o ON o.id = m.org_id
         WHERE m.user_id = ?1 AND m.role = 'owner' AND o.personal_of IS NULL",
        [user.0],
        |row| row.get(0),
    )?;
    Ok(owned >= MAX_OWNED_ORGS)
}

/// Changes a member's role. Making or unmaking an owner needs an owner, and the last owner
/// stays one; nobody is made the owner of more than `MAX_OWNED_ORGS` orgs.
async fn set_role(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, member)): Path<(i64, i64)>,
    Json(input): Json<MemberUpdate>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        let current = role_of(tx, UserId(member), org.id)?;
        if (current == Role::Owner || input.role == Role::Owner) && org.role != Role::Owner {
            return Err(owners_only());
        }
        if current == Role::Owner && input.role != Role::Owner {
            keep_an_owner(tx, org.id)?;
        }
        if current != Role::Owner && input.role == Role::Owner && owns_most(tx, UserId(member))? {
            return Err(ApiError::bad_request(format!(
                "that account owns {MAX_OWNED_ORGS} organizations, the most an account may"
            )));
        }
        tx.execute(
            "UPDATE org_members SET role = ?3 WHERE org_id = ?1 AND user_id = ?2",
            params![org.id, member, input.role.as_str()],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes a member out of the org and its teams; the caller can always take themselves out
/// (leave). Their chats in its teams stay there and make no model calls until moved to a team
/// they may use (`sessions::team`). An owner goes only by an owner, and the last one stays.
async fn remove_member(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, member)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let mut org = require(tx, user, id)?.fixed()?;
        if member != user.0 {
            org = org.manage()?;
        }
        if role_of(tx, UserId(member), org.id)? == Role::Owner {
            if org.role != Role::Owner {
                return Err(owners_only());
            }
            keep_an_owner(tx, org.id)?;
        }
        tx.execute(
            "DELETE FROM team_members
             WHERE user_id = ?2 AND team_id IN (SELECT id FROM teams WHERE org_id = ?1)",
            params![org.id, member],
        )?;
        tx.execute(
            "DELETE FROM org_members WHERE org_id = ?1 AND user_id = ?2",
            params![org.id, member],
        )?;
        Ok(())
    })
    .await?;
    tracing::info!(
        org_id = id,
        user_id = member,
        by = user.0,
        "member left the organization"
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn create_team(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<TeamName>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    let name = auth::parse_name(&input.name).map_err(ApiError::bad_request)?;
    in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        let teams: i64 = tx.query_row(
            "SELECT COUNT(*) FROM teams WHERE org_id = ?1",
            [org.id],
            |row| row.get(0),
        )?;
        if teams >= MAX_TEAMS && !teams::is_operator(tx, user)? {
            return Err(ApiError::bad_request(format!(
                "this organization has {MAX_TEAMS} teams, the most it may have; delete one first"
            )));
        }
        let made = tx
            .query_row(
                "INSERT INTO teams (org_id, name) VALUES (?1, ?2) ON CONFLICT DO NOTHING
                 RETURNING id",
                params![org.id, name],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        made.map(|_| ()).ok_or_else(|| team_name_taken(&name))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename_team(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<TeamName>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    let name = auth::parse_name(&input.name).map_err(ApiError::bad_request)?;
    in_tx(&orgs.db, move |tx| {
        let place = require_team(tx, user, id)?.manage()?;
        let (id, org) = (place.team(), place.org());
        let taken: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM teams WHERE org_id = ?1 AND name = ?2 AND id <> ?3)",
            params![org.id, name, id],
            |row| row.get(0),
        )?;
        if taken {
            return Err(team_name_taken(&name));
        }
        tx.execute(
            "UPDATE teams SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes the team with its saved keys and projects. Its chats move to their accounts'
/// personal teams first, since a chat needs a team.
async fn delete_team(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.manage()?.team();
        teams::move_chats_home(tx, id)?;
        tx.execute("DELETE FROM teams WHERE id = ?1", [id])?;
        Ok(())
    })
    .await?;
    orgs.keys.reload().await?;
    tracing::info!(team_id = id, user_id = user.0, "team deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// What the team paid for (`TeamSpend`), for its org's owners and admins; a personal team's
/// owner sees their own.
async fn team_spend(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<TeamSpend>, ApiError> {
    let spend = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        Ok(spend_of(tx, id)?)
    })
    .await?;
    Ok(Json(spend))
}

/// The team's pool (`pool::Pool`), for its org's owners and admins; a personal team's owner sees
/// their own.
async fn team_pool(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<Pool>, ApiError> {
    let pool = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        pool::of(tx, id)?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the team has no pool"))
    })
    .await?;
    Ok(Json(pool))
}

/// Money put into a team's pool.
#[derive(Deserialize, TS)]
#[ts(export)]
pub struct PoolAdd {
    /// More than 0, in nanodollars.
    pub amount: UsdNanos,
}

/// Puts money into the team's pool, for its org's owners and admins (and a personal team's
/// owner), and answers with the pool.
async fn add_to_pool(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<PoolAdd>,
) -> Result<Json<Pool>, ApiError> {
    caller.require_full()?;
    if input.amount <= UsdNanos::ZERO {
        return Err(ApiError::bad_request("amount must be more than 0"));
    }
    let pool = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        pool::add(tx, id, input.amount, Some(user.0))?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the team has no pool"))
    })
    .await?;
    tracing::info!(team_id = id, user_id = user.0, "added to the pool");
    Ok(Json(pool))
}

/// What `PATCH /teams/{id}/pool` changes.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct PoolUpdate {
    /// Left out: unchanged. The most the team's calls may cost in a clock hour: more than 0, in
    /// nanodollars.
    #[ts(optional)]
    pub hourly: Option<UsdNanos>,
    /// Left out: unchanged. What the pool is topped up to each week, in nanodollars; 0 stops it.
    #[ts(optional)]
    pub refill_to: Option<UsdNanos>,
    /// Left out: unchanged. Keeps the pool full, topped up to `refill_to` whenever it falls below
    /// a fifth of it, at most this much a calendar month, in nanodollars; 0 goes back to weekly.
    #[ts(optional)]
    pub keep_full_most: Option<UsdNanos>,
}

/// Sets the team's most an hour and its weekly top-up, for its org's owners and admins (and a
/// personal team's owner).
async fn set_pool(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<PoolUpdate>,
) -> Result<Json<Pool>, ApiError> {
    caller.require_full()?;
    if input.hourly.is_some_and(|hourly| hourly <= UsdNanos::ZERO) {
        return Err(ApiError::bad_request("hourly must be more than 0"));
    }
    if input.refill_to.is_some_and(|to| to < UsdNanos::ZERO) {
        return Err(ApiError::bad_request("refill_to must be 0 or more"));
    }
    if input
        .keep_full_most
        .is_some_and(|most| most < UsdNanos::ZERO)
    {
        return Err(ApiError::bad_request("keep_full_most must be 0 or more"));
    }
    let pool = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        if let Some(hourly) = input.hourly {
            pool::set_hourly(tx, id, hourly)?;
        }
        if let Some(to) = input.refill_to {
            pool::set_refill(tx, id, (to > UsdNanos::ZERO).then_some(to))?;
        }
        if let Some(most) = input.keep_full_most {
            pool::set_keep_full(tx, id, (most > UsdNanos::ZERO).then_some(most))?;
            pool::keep_full(tx, id)?;
        }
        pool::of(tx, id)?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the team has no pool"))
    })
    .await?;
    Ok(Json(pool))
}

/// Lets the team's paid calls go on past its most an hour, for the rest of this hour; its chats
/// waiting for it go on within a minute (`pool::ready`).
async fn go_on(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<Pool>, ApiError> {
    caller.require_full()?;
    let pool = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        pool::go_on(tx, id)?
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the team has no pool"))
    })
    .await?;
    tracing::info!(team_id = id, user_id = user.0, "pool goes on past its hour");
    Ok(Json(pool))
}

/// The team's keys' balances (`pool::keys`), for whoever sees its pool.
async fn key_balances(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<KeyBalance>>, ApiError> {
    let balances = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        Ok(pool::keys::list(tx, id)?)
    })
    .await?;
    Ok(Json(balances))
}

/// A key's balance as a person read it in the provider's console.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct KeyBalanceInput {
    /// 0 or more, in nanodollars.
    pub balance: UsdNanos,
    /// The day it expires, `YYYY-MM-DD`; left out, it doesn't.
    #[ts(optional)]
    pub expires_on: Option<String>,
}

/// Sets the team's balance on `provider`'s key as of now, for whoever manages its pool.
async fn enter_key_balance(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, provider)): Path<(i64, String)>,
    Json(input): Json<KeyBalanceInput>,
) -> Result<Json<KeyBalance>, ApiError> {
    caller.require_full()?;
    if !pool::keys::is_paid(&provider) {
        return Err(ApiError::bad_request("not a provider a key pays for"));
    }
    if input.balance < UsdNanos::ZERO {
        return Err(ApiError::bad_request("balance must be 0 or more"));
    }
    let balance = in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        if let Some(day) = &input.expires_on {
            let valid: bool = tx.query_row("SELECT date(?1) IS ?1", [day], |row| row.get(0))?;
            if !valid {
                return Err(ApiError::bad_request(
                    "expires_on must be a day, YYYY-MM-DD",
                ));
            }
        }
        Ok(pool::keys::enter(
            tx,
            id,
            &provider,
            input.balance,
            input.expires_on.as_deref(),
        )?)
    })
    .await?;
    Ok(Json(balance))
}

/// Forgets the team's balance on `provider`'s key; its calls are checked by the pool alone.
async fn forget_key_balance(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, provider)): Path<(i64, String)>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let id = require_team(tx, user, id)?.admin()?.team();
        pool::keys::forget(tx, id, &provider)?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Puts a member of the team's org in it; already in it is fine.
async fn add_team_member(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, member)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let place = require_team(tx, user, id)?.manage()?;
        let id = place.team();
        role_of(tx, UserId(member), place.org().id)?;
        tx.execute(
            "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![id, member],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes an account out of the team; the caller can always take themselves out. Not in it is
/// fine. Their chats in it stay there, as when they leave the org.
async fn remove_team_member(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, member)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let place = require_team(tx, user, id)?.fixed()?;
        let id = place.team();
        if member != user.0 {
            place.manage()?;
        }
        tx.execute(
            "DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2",
            params![id, member],
        )?;
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Makes an invite to the org, and answers with its token, which is never shown again.
async fn create_invite(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(input): Json<NewInvite>,
) -> Result<(StatusCode, Json<CreatedInvite>), ApiError> {
    // An invite makes an account even where sign-up is closed: not from a limited login.
    caller.require_full()?;
    if input.role == Role::Owner {
        return Err(ApiError::bad_request(
            "an invite can make an admin or a member; make an owner from the member list",
        ));
    }
    let wanted: BTreeSet<i64> = input.team_ids.into_iter().collect();
    let (token, token_hash) = auth::new_token()?;
    let invite = in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        let known: BTreeSet<i64> = tx
            .prepare("SELECT id FROM teams WHERE org_id = ?1")?
            .query_map([org.id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        if let Some(unknown) = wanted.difference(&known).next() {
            return Err(ApiError::bad_request(format!(
                "no team {unknown} in this organization"
            )));
        }
        tx.execute(
            &format!("DELETE FROM invites WHERE org_id = ?1 AND expires_at <= {NOW}"),
            [org.id],
        )?;
        let pending: i64 = tx.query_row(
            "SELECT count(*) FROM invites WHERE org_id = ?1",
            [org.id],
            |row| row.get(0),
        )?;
        if pending >= MAX_PENDING_INVITES {
            return Err(ApiError::bad_request(format!(
                "this organization has {MAX_PENDING_INVITES} unused invites; revoke some first"
            )));
        }
        let invite: i64 = tx.query_row(
            &format!(
                "INSERT INTO invites (org_id, role, token_hash, created_by, expires_at)
                 VALUES (?1, ?2, ?3, ?4, {IN_7_DAYS}) RETURNING id"
            ),
            params![org.id, input.role.as_str(), token_hash, user.0],
            |row| row.get(0),
        )?;
        for team in &wanted {
            tx.execute(
                "INSERT INTO invite_teams (invite_id, team_id) VALUES (?1, ?2)",
                params![invite, team],
            )?;
        }
        Ok(pending_invites(tx, org.id, Some(invite))?
            .pop()
            .expect("the invite was made in this transaction"))
    })
    .await?;
    tracing::info!(
        org_id = id,
        invite_id = invite.id,
        user_id = user.0,
        "invite created"
    );
    Ok((StatusCode::CREATED, Json(CreatedInvite { invite, token })))
}

/// The org's unused, unexpired invites, newest first.
async fn list_invites(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Path(id): Path<i64>,
) -> Result<Json<Vec<Invite>>, ApiError> {
    let invites = in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        Ok(pending_invites(tx, org.id, None)?)
    })
    .await?;
    Ok(Json(invites))
}

async fn revoke_invite(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Path((id, invite)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    caller.require_full()?;
    in_tx(&orgs.db, move |tx| {
        let org = require(tx, user, id)?.manage()?;
        let deleted = tx.execute(
            "DELETE FROM invites WHERE id = ?1 AND org_id = ?2",
            params![invite, org.id],
        )?;
        if deleted == 0 {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "no such invite"));
        }
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What the invite `token` names offers. Needs no login: the invite page shows it before its
/// visitor signs in or up.
async fn lookup(
    State(orgs): State<Arc<Orgs>>,
    Json(input): Json<InviteToken>,
) -> Result<Json<InvitePreview>, ApiError> {
    let preview = orgs
        .db
        .call(move |conn| {
            let Some(found) = find_invite(conn, &input.token)? else {
                return Ok(None);
            };
            let teams = conn
                .prepare(
                    "SELECT t.name FROM invite_teams it JOIN teams t ON t.id = it.team_id
                     WHERE it.invite_id = ?1 ORDER BY t.name",
                )?
                .query_map([found.id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(Some(InvitePreview {
                org: found.org_name,
                role: found.role,
                teams,
                invited_by: found.invited_by,
                expires_at: found.expires_at,
            }))
        })
        .await?
        .ok_or_else(no_such_invite_link)?;
    Ok(Json(preview))
}

/// Joins the invite's org as the caller (`join`).
async fn accept(
    State(orgs): State<Arc<Orgs>>,
    Extension(user): Extension<UserId>,
    Extension(caller): Extension<Caller>,
    Json(input): Json<InviteToken>,
) -> Result<Json<Org>, ApiError> {
    caller.require_full()?;
    let org = in_tx(&orgs.db, move |tx| join(tx, user, &input.token)).await?;
    Ok(Json(org))
}

// ---------------------------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------------------------

/// Runs `f` in one transaction, committed only if it succeeds. A failed query is a 500 (`From`
/// for `ApiError`), and rolls the transaction back like any other error.
async fn in_tx<T, F>(db: &Db, f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Transaction) -> Result<T, ApiError> + Send + 'static,
{
    db.call(move |conn| {
        let tx = conn.transaction()?;
        let result = f(&tx);
        if result.is_ok() {
            tx.commit()?;
        }
        Ok(result)
    })
    .await?
}

/// The caller's place in an org.
struct Membership {
    id: i64,
    name: String,
    role: Role,
    personal: bool,
}

impl Membership {
    /// Refuses any change to a personal org.
    fn fixed(self) -> Result<Self, ApiError> {
        if self.personal {
            Err(ApiError::bad_request(
                "a personal organization doesn't change; make an organization to work with others",
            ))
        } else {
            Ok(self)
        }
    }

    /// Refuses unless the caller owns or administers the org; a personal one too, whose owner
    /// they are.
    fn admin(self) -> Result<Self, ApiError> {
        if self.role.manages() {
            Ok(self)
        } else {
            Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "only the organization's owners and admins can do that",
            ))
        }
    }

    /// Refuses unless the caller manages the org (owner or admin), and it isn't personal.
    fn manage(self) -> Result<Self, ApiError> {
        self.fixed()?.admin()
    }

    /// Refuses unless the caller owns the org, and it isn't personal.
    fn own(self) -> Result<Self, ApiError> {
        let org = self.fixed()?;
        if org.role == Role::Owner {
            Ok(org)
        } else {
            Err(owners_only())
        }
    }
}

fn owners_only() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "only the organization's owners can do that",
    )
}

fn team_name_taken(name: &str) -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        format!("this organization already has a team named {name:?}"),
    )
}

pub(crate) fn no_such_invite_link() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "this invite was used, revoked or has expired; ask for a new one",
    )
}

fn membership(conn: &Connection, user: UserId, org: i64) -> rusqlite::Result<Option<Membership>> {
    conn.query_row(
        "SELECT o.id, o.name, m.role, o.personal_of IS NOT NULL
         FROM orgs o JOIN org_members m ON m.org_id = o.id AND m.user_id = ?2
         WHERE o.id = ?1",
        params![org, user.0],
        |row| {
            Ok(Membership {
                id: row.get(0)?,
                name: row.get(1)?,
                role: row.get(2)?,
                personal: row.get(3)?,
            })
        },
    )
    .optional()
}

/// The caller's place in org `org`; 404 when they aren't in it.
fn require(conn: &Connection, user: UserId, org: i64) -> Result<Membership, ApiError> {
    membership(conn, user, org)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such organization"))
}

use self::place::require_team;

/// A team the caller may act on, as a value only its check makes (`plans/ownership-by-type.md`):
/// the fields are private to this module.
mod place {
    use axum::http::StatusCode;
    use rusqlite::{Connection, OptionalExtension};

    use super::{Membership, membership};
    use crate::auth::UserId;
    use crate::http::ApiError;

    /// Team `team()`, with the caller's place in its org (`org()`).
    pub(super) struct TeamPlace {
        team: i64,
        org: Membership,
    }

    impl TeamPlace {
        pub(super) fn team(&self) -> i64 {
            self.team
        }

        pub(super) fn org(&self) -> &Membership {
            &self.org
        }

        /// As `Membership::fixed`.
        pub(super) fn fixed(self) -> Result<Self, ApiError> {
            let org = self.org.fixed()?;
            Ok(Self { org, ..self })
        }

        /// As `Membership::admin`.
        pub(super) fn admin(self) -> Result<Self, ApiError> {
            let org = self.org.admin()?;
            Ok(Self { org, ..self })
        }

        /// As `Membership::manage`.
        pub(super) fn manage(self) -> Result<Self, ApiError> {
            let org = self.org.manage()?;
            Ok(Self { org, ..self })
        }
    }

    /// Team `team`, with the caller's place in its org; 404 when they aren't in that org.
    pub(super) fn require_team(
        conn: &Connection,
        user: UserId,
        team: i64,
    ) -> Result<TeamPlace, ApiError> {
        let org: Option<i64> = conn
            .query_row("SELECT org_id FROM teams WHERE id = ?1", [team], |row| {
                row.get(0)
            })
            .optional()?;
        org.map(|org| membership(conn, user, org))
            .transpose()?
            .flatten()
            .map(|org| TeamPlace { team, org })
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))
    }
}

/// `user`'s role in org `org`; 404 when they aren't in it.
fn role_of(conn: &Connection, user: UserId, org: i64) -> Result<Role, ApiError> {
    membership(conn, user, org)?
        .map(|found| found.role)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such member"))
}

/// Refuses when the org has one owner: about to stop being one, they must stay.
fn keep_an_owner(conn: &Connection, org: i64) -> Result<(), ApiError> {
    let owners: i64 = conn.query_row(
        "SELECT count(*) FROM org_members WHERE org_id = ?1 AND role = 'owner'",
        [org],
        |row| row.get(0),
    )?;
    if owners > 1 {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "an organization keeps at least one owner: make someone else an owner first, or \
             delete the organization",
        ))
    }
}

/// The orgs `user` is in, personal first, then by name.
fn list(conn: &Connection, user: UserId) -> rusqlite::Result<Vec<Org>> {
    let ids: Vec<i64> = conn
        .prepare_cached(
            "SELECT o.id FROM orgs o JOIN org_members m ON m.org_id = o.id AND m.user_id = ?1
             ORDER BY o.personal_of IS NULL, o.name, o.id",
        )?
        .query_map([user.0], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    ids.into_iter()
        .filter_map(|id| membership(conn, user, id).transpose())
        .map(|found| detail(conn, &found?))
        .collect()
}

/// The org `org`, as the caller in it sees it.
fn detail(conn: &Connection, org: &Membership) -> rusqlite::Result<Org> {
    let members = conn
        .prepare_cached(
            "SELECT u.id, u.name, u.email, m.role FROM org_members m JOIN users u ON u.id = m.user_id
             WHERE m.org_id = ?1
             ORDER BY CASE m.role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END, u.name, u.id",
        )?
        .query_map([org.id], |row| {
            Ok(Member {
                user_id: row.get(0)?,
                name: row.get(1)?,
                email: row.get(2)?,
                role: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut teams: Vec<OrgTeam> = conn
        .prepare_cached("SELECT id, name FROM teams WHERE org_id = ?1 ORDER BY name, id")?
        .query_map([org.id], |row| {
            Ok(OrgTeam {
                id: row.get(0)?,
                name: row.get(1)?,
                members: Vec::new(),
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut in_teams = conn.prepare_cached(
        "SELECT tm.team_id, tm.user_id FROM team_members tm JOIN teams t ON t.id = tm.team_id
         WHERE t.org_id = ?1 ORDER BY tm.user_id",
    )?;
    for pair in in_teams.query_map([org.id], |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)))? {
        let (team, user) = pair?;
        if let Some(team) = teams.iter_mut().find(|t| t.id == team) {
            team.members.push(user);
        }
    }
    Ok(Org {
        id: org.id,
        name: org.name.clone(),
        personal: org.personal,
        role: org.role,
        members,
        teams,
    })
}

/// Org `org`'s unexpired invites, newest first; with `only`, just that one.
fn pending_invites(
    conn: &Connection,
    org: i64,
    only: Option<i64>,
) -> rusqlite::Result<Vec<Invite>> {
    let mut invites: Vec<Invite> = conn
        .prepare_cached(&format!(
            "SELECT i.id, i.role, u.name, i.created_at, i.expires_at
             FROM invites i JOIN users u ON u.id = i.created_by
             WHERE i.org_id = ?1 AND i.expires_at > {NOW} AND (?2 IS NULL OR i.id = ?2)
             ORDER BY i.id DESC"
        ))?
        .query_map(params![org, only], |row| {
            Ok(Invite {
                id: row.get(0)?,
                role: row.get(1)?,
                team_ids: Vec::new(),
                invited_by: row.get(2)?,
                created_at: row.get(3)?,
                expires_at: row.get(4)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut teams = conn
        .prepare_cached("SELECT team_id FROM invite_teams WHERE invite_id = ?1 ORDER BY team_id")?;
    for invite in &mut invites {
        invite.team_ids = teams
            .query_map([invite.id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
    }
    Ok(invites)
}

/// When the current UTC day, week and month began, as SQLite computes them from `'now'`. A week
/// starts on Monday: six days back, then forward to the first Monday.
const TODAY: &str = "date('now')";
const THIS_WEEK: &str = "date('now', '-6 days', 'weekday 1')";
const THIS_MONTH: &str = "date('now', 'start of month')";

/// What team `team` paid for: its assistant and compaction entries (`chat_entries.team_id`), the
/// sentinel's reviews (`tool_reviews.team_id`, each its own count of calls), the paid work of its
/// tools (`tool_spend`, likewise), and what deleted chats had of all three (`deleted_spend`, by
/// day), summed by when the calls were made, in UTC as the stored timestamps are.
fn spend_of(conn: &Connection, team: i64) -> rusqlite::Result<TeamSpend> {
    let (today, week, month, ever, calls, unpriced): (i64, i64, i64, i64, i64, i64) = conn
        .query_row(
            &format!(
                "WITH {SPEND}
                 SELECT
                     COALESCE(SUM(CASE WHEN at >= {TODAY} THEN cost END), 0),
                     COALESCE(SUM(CASE WHEN at >= {THIS_WEEK} THEN cost END), 0),
                     COALESCE(SUM(CASE WHEN at >= {THIS_MONTH} THEN cost END), 0),
                     COALESCE(SUM(cost), 0),
                     COALESCE(SUM(calls), 0),
                     COALESCE(SUM(unpriced), 0)
                 FROM (SELECT at, cost, calls, unpriced FROM spend WHERE team_id = ?1
                       UNION ALL
                       SELECT day, cost_nanos, calls, unpriced_calls
                       FROM deleted_spend WHERE team_id = ?1)"
            ),
            [team],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?;
    // Call counts past u32 are far beyond any real team; they stop at the maximum.
    let count = |n: i64| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(TeamSpend {
        spend: PeriodSpend {
            today: money_from_nanos(today)?,
            this_week: money_from_nanos(week)?,
            this_month: money_from_nanos(month)?,
            all_time: money_from_nanos(ever)?,
        },
        model_calls: count(calls),
        unpriced_calls: count(unpriced),
    })
}

/// An unexpired invite, as its token finds it.
struct FoundInvite {
    id: i64,
    org: i64,
    org_name: String,
    role: Role,
    invited_by: String,
    expires_at: String,
}

/// The unexpired invite `token` names, if any.
/// Whether `token` names an invite that can still be used.
pub(crate) fn invite_is_live(conn: &Connection, token: &str) -> rusqlite::Result<bool> {
    Ok(find_invite(conn, token)?.is_some())
}

fn find_invite(conn: &Connection, token: &str) -> rusqlite::Result<Option<FoundInvite>> {
    if !auth::is_token_shaped(token) {
        return Ok(None);
    }
    conn.query_row(
        &format!(
            "SELECT i.id, i.org_id, o.name, i.role, u.name, i.expires_at
             FROM invites i JOIN orgs o ON o.id = i.org_id JOIN users u ON u.id = i.created_by
             WHERE i.token_hash = ?1 AND i.expires_at > {NOW}"
        ),
        [auth::hash_token(token)],
        |row| {
            Ok(FoundInvite {
                id: row.get(0)?,
                org: row.get(1)?,
                org_name: row.get(2)?,
                role: row.get(3)?,
                invited_by: row.get(4)?,
                expires_at: row.get(5)?,
            })
        },
    )
    .optional()
}

/// Joins `user` to the org of the invite `token` names, with its role and teams, and deletes the
/// invite. 404 when `token` names no unexpired invite; 409 when `user` is already in its org,
/// and then the invite stays usable for someone else. Run it in a transaction: accepting runs it
/// in its own, and signing up with an invite in the one that makes the account.
pub fn join(conn: &Connection, user: UserId, token: &str) -> Result<Org, ApiError> {
    let invite = find_invite(conn, token)?.ok_or_else(no_such_invite_link)?;
    if membership(conn, user, invite.org)?.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("you're already in {}", invite.org_name),
        ));
    }
    conn.execute(
        "INSERT INTO org_members (org_id, user_id, role) VALUES (?1, ?2, ?3)",
        params![invite.org, user.0, invite.role.as_str()],
    )?;
    conn.execute(
        "INSERT INTO team_members (team_id, user_id)
         SELECT team_id, ?2 FROM invite_teams WHERE invite_id = ?1",
        params![invite.id, user.0],
    )?;
    conn.execute("DELETE FROM invites WHERE id = ?1", [invite.id])?;
    tracing::info!(
        org_id = invite.org,
        invite_id = invite.id,
        user_id = user.0,
        "invite accepted"
    );
    Ok(detail(conn, &require(conn, user, invite.org)?)?)
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::{Value, json};
    use std::sync::Arc;

    use super::*;
    use crate::auth::UserId;
    use crate::db::Db;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, HOST, PASSWORD, acme_with_invite, api_only, as_account, org_named, send, sign_up_as,
        sign_up_invited, signed_in, test_state,
    };

    /// A tool's paid work counts in the team that paid for it, before and after its chat goes.
    #[tokio::test]
    async fn a_teams_spend_counts_its_tools_paid_work() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call(|conn| {
            let ada = crate::sessions::tests::insert_user(conn, "ada@example.com");
            let team = teams::personal(conn, ada)?.unwrap().id;
            conn.execute(
                "INSERT INTO chat_sessions (id, user_id, team_id, title, model)
                     VALUES (1, ?1, ?2, 't', 'a/b')",
                rusqlite::params![ada.0, team],
            )?;
            conn.execute(
                "INSERT INTO tool_spend (session_id, call_id, team_id, provider, calls,
                                         unpriced_calls, cost_nanos)
                     VALUES (1, 'c', ?1, 'tavily', 3, 1, 16000000)",
                [team],
            )?;
            let counted = |conn: &Connection| -> rusqlite::Result<(u64, u32, u32)> {
                let spend = spend_of(conn, team)?;
                Ok((
                    spend.spend.all_time.nanos().try_into().unwrap(),
                    spend.model_calls,
                    spend.unpriced_calls,
                ))
            };
            assert_eq!(counted(conn)?, (16_000_000, 3, 1));
            crate::sessions::delete(conn, ada, 1)?;
            assert_eq!(
                counted(conn)?,
                (16_000_000, 3, 1),
                "folded into deleted_spend"
            );
            Ok(())
        })
        .await
        .unwrap();
    }

    /// The period starts, with `'now'` replaced by fixed days: a Sunday, a Monday, a Saturday, a
    /// Sunday whose week began the month before, and a leap day.
    #[test]
    fn a_period_starts_at_midnight_on_the_day_monday_and_the_first() {
        let conn = Connection::open_in_memory().unwrap();
        let start = |expression: &str, day: &str| -> String {
            let sql = format!(
                "SELECT {}",
                expression.replace("'now'", &format!("'{day}'"))
            );
            conn.query_row(&sql, [], |row| row.get(0)).unwrap()
        };
        for (day, week, month) in [
            ("2026-11-15", "2026-11-09", "2026-11-01"),
            ("2026-11-09", "2026-11-09", "2026-11-01"),
            ("2026-11-14", "2026-11-09", "2026-11-01"),
            ("2026-03-01", "2026-02-23", "2026-03-01"),
            ("2024-02-29", "2024-02-26", "2024-02-01"),
        ] {
            assert_eq!(start(TODAY, day), day);
            assert_eq!(start(THIS_WEEK, day), week, "{day}");
            assert_eq!(start(THIS_MONTH, day), month, "{day}");
        }
    }

    #[tokio::test]
    async fn blank_name_is_a_400_with_a_json_error() {
        let (status, body) = send(
            &signed_in().await,
            Method::POST,
            "/api/orgs",
            HOST,
            Some(json!({ "name": "   " })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(body["error"].is_string());
    }

    #[tokio::test]
    async fn an_invite_link_brings_a_second_account_into_an_org_once() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;

        // The maker owns the new org and is in its first team.
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        assert_eq!(orgs[0]["personal"], true, "personal first: {orgs}");
        let org = org_named(&orgs, "Acme");
        assert_eq!(
            (&org["role"], &org["personal"]),
            (&json!("owner"), &json!(false))
        );
        assert_eq!(org["teams"][1]["members"], json!([1]), "{org}");
        // A team's name is its org's alone.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/teams"),
            Some(json!({ "name": "Backend" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Its holder sees what it offers before signing in, without a login.
        let lookup = json!({ "token": token });
        let (status, preview) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(lookup.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(
            preview,
            json!({
                "org": "Acme", "role": "member", "teams": ["Backend", "Everyone"],
                "invited_by": "Ada", "expires_at": preview["expires_at"],
            })
        );
        // Its admins see it, and never its token again.
        let (_, invites) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/orgs/{acme}/invites"),
            None,
        )
        .await;
        assert_eq!(invites[0]["team_ids"], json!([everyone, backend]));
        assert!(!invites.to_string().contains(&token));

        // Sign-up stays closed without an invite, and an invite doesn't take a used email.
        let (status, _) = send(
            &app,
            Method::POST,
            "/api/auth/signup",
            HOST,
            Some(json!({ "name": "Bob", "email": "bob@example.com", "password": PASSWORD })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, reply, _) = sign_up_invited(&app, EMAIL, &token).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");

        // With it, the new account joins the org, in the invite's teams, with the invite's role.
        let (status, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        assert_eq!(status, StatusCode::CREATED, "{user}");
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        assert_eq!(orgs.as_array().unwrap().len(), 2, "{orgs}");
        assert_eq!(orgs[0]["personal"], true);
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["role"], "member");
        let bob_id = user["id"].as_i64().unwrap();
        for team in org["teams"].as_array().unwrap() {
            assert!(
                team["members"].as_array().unwrap().contains(&json!(bob_id)),
                "{team}"
            );
        }
        // It isn't the operator.
        let operator: bool = db
            .call(move |conn| crate::teams::is_operator(conn, UserId(bob_id)))
            .await
            .unwrap();
        assert!(!operator);

        // Used, the invite is gone.
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(lookup.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = sign_up_invited(&app, "carol@example.com", &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, invites) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/orgs/{acme}/invites"),
            None,
        )
        .await;
        assert_eq!(invites, json!([]));

        // Accepting while already in the org is refused, and leaves the invite for someone else.
        let (status, created) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/invites"),
            Some(json!({ "role": "admin", "team_ids": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let second = json!({ "token": created["token"] });
        let (status, _) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/invites/accept",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Expired, it does nothing.
        db.call(|conn| {
            conn.execute(
                "UPDATE invites SET expires_at = '2000-01-01T00:00:00.000Z'",
                [],
            )
        })
        .await
        .unwrap();
        let (status, _) = as_account(
            &app,
            "",
            Method::POST,
            "/api/invites/lookup",
            Some(second.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = sign_up_invited(
            &app,
            "carol@example.com",
            created["token"].as_str().unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A minute later, so this computer's ten public requests are back (`public_limit`): a
        // token that isn't one, and no login on accepting.
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        tokio::time::resume();
        for token in ["", "not-a-token", &"ab".repeat(32)] {
            let (status, _) = as_account(
                &app,
                "",
                Method::POST,
                "/api/invites/lookup",
                Some(json!({ "token": token })),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{token}");
        }
        let (status, _) =
            as_account(&app, "", Method::POST, "/api/invites/accept", Some(second)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_org_has_at_most_100_unused_invites_and_expired_ones_dont_count() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, _, _) = acme_with_invite(&app, &ada, "member").await;
        db.call(move |conn| {
            for n in 0..99 {
                conn.execute(
                    "INSERT INTO invites (org_id, role, token_hash, created_by, expires_at)
                     VALUES (?1, 'member', ?2, 1, '9999-01-01T00:00:00.000Z')",
                    rusqlite::params![acme, format!("hash {n}")],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let uri = format!("/api/orgs/{acme}/invites");
        let invite = || {
            as_account(
                &app,
                &ada,
                Method::POST,
                &uri,
                Some(json!({ "role": "member", "team_ids": [] })),
            )
        };
        let (status, reply) = invite().await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert!(reply.to_string().contains("100 unused"), "{reply}");
        db.call(|conn| {
            conn.execute(
                "UPDATE invites SET expires_at = '2000-01-01T00:00:00.000Z' WHERE token_hash = 'hash 0'",
                [],
            )
        })
        .await
        .unwrap();
        let (status, reply) = invite().await;
        assert_eq!(status, StatusCode::CREATED, "{reply}");
    }

    #[tokio::test]
    async fn roles_decide_who_changes_an_org_and_an_org_keeps_an_owner() {
        let app = api_only();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let ada_id = 1;
        let manage = |id: i64| -> Vec<(Method, String, Option<Value>)> {
            vec![
                (
                    Method::PATCH,
                    format!("/api/orgs/{acme}"),
                    Some(json!({ "name": "Mine" })),
                ),
                (
                    Method::POST,
                    format!("/api/orgs/{acme}/teams"),
                    Some(json!({ "name": "New" })),
                ),
                (
                    Method::POST,
                    format!("/api/orgs/{acme}/invites"),
                    Some(json!({ "role": "member", "team_ids": [] })),
                ),
                (Method::GET, format!("/api/orgs/{acme}/invites"), None),
                (
                    Method::PATCH,
                    format!("/api/teams/{backend}"),
                    Some(json!({ "name": "Ops" })),
                ),
                (Method::DELETE, format!("/api/teams/{backend}"), None),
                (
                    Method::PUT,
                    format!("/api/teams/{backend}/members/{id}"),
                    None,
                ),
                (
                    Method::DELETE,
                    format!("/api/teams/{everyone}/members/{id}"),
                    None,
                ),
                (
                    Method::PATCH,
                    format!("/api/orgs/{acme}/members/{id}"),
                    Some(json!({ "role": "member" })),
                ),
                (
                    Method::DELETE,
                    format!("/api/orgs/{acme}/members/{id}"),
                    None,
                ),
                (Method::DELETE, format!("/api/orgs/{acme}"), None),
            ]
        };

        // A member changes nothing of the org's, or of anyone else's place in it: an owner's
        // (Ada's) or another member's (Dave's).
        let (_, invite) = as_account(
            &app,
            &ada,
            Method::POST,
            &format!("/api/orgs/{acme}/invites"),
            Some(json!({ "role": "member", "team_ids": [everyone] })),
        )
        .await;
        let (_, dave, _) =
            sign_up_invited(&app, "dave@example.com", invite["token"].as_str().unwrap()).await;
        let dave_id = dave["id"].as_i64().unwrap();
        for target in [ada_id, dave_id] {
            for (method, uri, body) in manage(target) {
                let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {reply}");
            }
        }
        // An account outside it can't tell it exists.
        let (_, carol_user, carol) = {
            let (_, created) = as_account(
                &app,
                &ada,
                Method::POST,
                "/api/orgs",
                Some(json!({ "name": "Carol's way in" })),
            )
            .await;
            let (_, invite) = as_account(
                &app,
                &ada,
                Method::POST,
                &format!("/api/orgs/{}/invites", created["id"]),
                Some(json!({ "role": "member", "team_ids": [] })),
            )
            .await;
            sign_up_invited(&app, "carol@example.com", invite["token"].as_str().unwrap()).await
        };
        for (method, uri, body) in manage(bob_id) {
            let (status, reply) = as_account(&app, &carol, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {reply}");
        }
        let (status, _) = as_account(
            &app,
            &carol,
            Method::POST,
            "/api/invites/accept",
            Some(json!({ "token": token })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the invite was used");

        // A member can leave a team.
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["teams"][0]["name"], "Backend");
        assert_eq!(org["teams"][0]["members"], json!([]));

        // An admin manages members and teams, but not owners.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &format!("/api/orgs/{acme}/members/{bob_id}"),
            Some(json!({ "role": "admin" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PUT,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{bob_id}"),
                Some(json!({ "role": "owner" })),
            ),
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                Some(json!({ "role": "member" })),
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                None,
            ),
            (Method::DELETE, format!("/api/orgs/{acme}"), None),
        ] {
            let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {reply}");
        }
        // An account must be in the org to join one of its teams. An invite can't make an owner,
        // nor join a team of another org (team 1 is Ada's personal one).
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PUT,
            &format!("/api/teams/{backend}/members/{}", carol_user["id"]),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for body in [
            json!({ "role": "owner", "team_ids": [] }),
            json!({ "role": "member", "team_ids": [backend, 1] }),
        ] {
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::POST,
                &format!("/api/orgs/{acme}/invites"),
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        }

        // The last owner can neither stop being one nor leave.
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                Some(json!({ "role": "admin" })),
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{acme}/members/{ada_id}"),
                None,
            ),
        ] {
            let (status, reply) = as_account(&app, &ada, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {reply}");
            assert!(reply.to_string().contains("one owner"), "{reply}");
        }
        // With a second owner, the first can leave, and the org and its teams are gone for them.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &format!("/api/orgs/{acme}/members/{bob_id}"),
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/orgs/{acme}/members/{ada_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        assert!(!orgs.to_string().contains("Acme"), "{orgs}");
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let org = org_named(&orgs, "Acme");
        assert_eq!(org["members"].as_array().unwrap().len(), 2, "{org}");
        assert_eq!(
            org["teams"][1]["members"],
            json!([bob_id, dave_id]),
            "{org}"
        );

        // A personal org doesn't change.
        let personal = orgs[0]["id"].as_i64().unwrap();
        let mine = orgs[0]["teams"][0]["id"].as_i64().unwrap();
        for (method, uri, body) in [
            (
                Method::PATCH,
                format!("/api/orgs/{personal}"),
                Some(json!({ "name": "X" })),
            ),
            (
                Method::POST,
                format!("/api/orgs/{personal}/teams"),
                Some(json!({ "name": "X" })),
            ),
            (
                Method::POST,
                format!("/api/orgs/{personal}/invites"),
                Some(json!({ "role": "member", "team_ids": [] })),
            ),
            (Method::DELETE, format!("/api/teams/{mine}"), None),
            (
                Method::DELETE,
                format!("/api/teams/{mine}/members/{bob_id}"),
                None,
            ),
            (
                Method::DELETE,
                format!("/api/orgs/{personal}/members/{bob_id}"),
                None,
            ),
            (Method::DELETE, format!("/api/orgs/{personal}"), None),
        ] {
            let (status, reply) = as_account(&app, &bob, method.clone(), &uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {reply}");
        }
    }

    /// Bob is a member of Acme, in its team Everyone but not Backend; Ada owns it.
    #[tokio::test]
    async fn a_member_chats_in_a_team_it_may_use_and_never_sees_or_changes_its_keys() {
        let app = api_only();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{backend}/members/{bob_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let bobs_own = orgs[0]["teams"][0]["id"].as_i64().unwrap();

        // Only the org's owners and admins save or remove a team's keys.
        let key = |team: i64| format!("/api/providers/keys/OPENROUTER_API_KEY?team={team}");
        let save = json!({ "key": "sk-or-team-key-1234" });
        let (status, _) =
            as_account(&app, &bob, Method::PUT, &key(everyone), Some(save.clone())).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = as_account(&app, &ada, Method::PUT, &key(everyone), Some(save)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = as_account(&app, &bob, Method::DELETE, &key(everyone), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // A member sees that the team has one, but none of it; Ada, its last four characters.
        let openrouter_key = |listing: &Value| listing[0]["keys"][0].clone();
        let providers = format!("/api/providers?team={everyone}");
        let (_, listing) = as_account(&app, &bob, Method::GET, &providers, None).await;
        assert!(!listing.to_string().contains("1234"), "{listing}");
        assert_eq!(openrouter_key(&listing)["source"], "saved", "{listing}");
        let (_, listing) = as_account(&app, &ada, Method::GET, &providers, None).await;
        assert_eq!(openrouter_key(&listing)["last4"], "1234");
        // The team's OpenRouter account is for its managers to read (with the key, the address
        // nothing listens on fails it).
        let status_of_key = format!("/api/openrouter/key?team={everyone}");
        let (status, _) = as_account(&app, &bob, Method::GET, &status_of_key, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = as_account(&app, &ada, Method::GET, &status_of_key, None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        // A team the member left, or never could use, is no team to work in.
        for uri in [
            format!("/api/providers?team={backend}"),
            "/api/providers?team=1".to_owned(),
            "/api/providers?team=999".to_owned(),
        ] {
            let (status, _) = as_account(&app, &bob, Method::GET, &uri, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
        let (status, _) = as_account(&app, &bob, Method::GET, "/api/providers?team=x", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Its owner may use a team without being in it.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::GET,
            &format!("/api/providers?team={backend}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // A chat runs in a team its account may use: the one it names, else its personal team,
        // which has no key here.
        let chat = |team: Option<i64>| json!({ "text": "hi", "team_id": team });
        let (status, reply) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/sessions",
            Some(chat(Some(everyone))),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
        assert_eq!(reply["session"]["team_id"], everyone);
        let session = reply["session"]["id"].as_i64().unwrap();
        let (status, reply) =
            as_account(&app, &bob, Method::POST, "/api/sessions", Some(chat(None))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
        for team in [backend, 1] {
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::POST,
                "/api/sessions",
                Some(chat(Some(team))),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
            let (status, reply) = as_account(
                &app,
                &bob,
                Method::PATCH,
                &format!("/api/sessions/{session}"),
                Some(json!({ "team_id": team })),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        }
        // It can move to another of them.
        let (status, reply) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/sessions/{session}"),
            Some(json!({ "team_id": bobs_own })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["team_id"], bobs_own);
    }

    /// A team's managers enter what a paid key has, with when it expires, and forget it; a
    /// member can't, and only a provider a key pays for, with a real day, is taken.
    #[tokio::test]
    async fn a_teams_managers_enter_and_forget_a_keys_balance() {
        let state = test_state();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, _, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let keys = format!("/api/teams/{everyone}/pool/keys");
        let anthropic = format!("{keys}/anthropic");
        let body = |balance: i64, expires: &str| {
            Some(json!({ "balance": balance, "expires_on": expires }))
        };

        let (status, reply) = as_account(
            &app,
            &ada,
            Method::PUT,
            &anthropic,
            body(40_000_000_000, "2027-01-31"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            (&reply["left"], &reply["expires_on"], &reply["read_from"]),
            (
                &json!(40_000_000_000_i64),
                &json!("2027-01-31"),
                &json!("user")
            )
        );
        for (path, body, error) in [
            (
                format!("{keys}/ollama"),
                body(1, "2027-01-31"),
                "not a provider a key pays for",
            ),
            (
                anthropic.clone(),
                body(1, "2027-02-30"),
                "expires_on must be a day, YYYY-MM-DD",
            ),
            (
                anthropic.clone(),
                body(-1, "2027-01-31"),
                "balance must be 0 or more",
            ),
        ] {
            let (status, reply) = as_account(&app, &ada, Method::PUT, &path, body).await;
            assert_eq!(
                (status, reply["error"].as_str()),
                (StatusCode::BAD_REQUEST, Some(error))
            );
        }
        let (status, reply) = as_account(&app, &ada, Method::GET, &keys, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply.as_array().map(Vec::len), Some(1));
        for (method, body) in [
            (Method::GET, None),
            (Method::PUT, body(1, "2027-01-31")),
            (Method::DELETE, None),
        ] {
            let path = if method == Method::GET {
                &keys
            } else {
                &anthropic
            };
            let (status, _) = as_account(&app, &bob, method, path, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "a member neither sees nor sets"
            );
        }
        let (status, _) = as_account(&app, &ada, Method::DELETE, &anthropic, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, reply) = as_account(&app, &ada, Method::GET, &keys, None).await;
        assert_eq!(reply, json!([]));
    }

    #[tokio::test]
    async fn money_is_put_into_a_teams_pool_by_its_managers_and_only_they_see_it() {
        let state = test_state();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, _, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let pool = format!("/api/teams/{everyone}/pool");
        let add = |amount: i64| Some(json!({ "amount": amount }));

        let (status, reply) = as_account(&app, &ada, Method::GET, &pool, None).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["left"], json!(5_000_000_000_i64), "a new team's $5");
        let (status, reply) =
            as_account(&app, &ada, Method::POST, &pool, add(20_000_000_000)).await;
        assert_eq!(
            (status, &reply["added"], &reply["left"]),
            (
                StatusCode::OK,
                &json!(25_000_000_000_i64),
                &json!(25_000_000_000_i64)
            )
        );
        for nothing in [0, -1] {
            let (status, reply) = as_account(&app, &ada, Method::POST, &pool, add(nothing)).await;
            assert_eq!(
                (status, reply["error"].as_str()),
                (StatusCode::BAD_REQUEST, Some("amount must be more than 0"))
            );
        }
        for (method, body) in [(Method::GET, None), (Method::POST, add(1))] {
            let (status, _) = as_account(&app, &bob, method, &pool, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "a member neither sees nor adds"
            );
        }

        // Its most an hour: $5 unless set, and go on lifts it for the hour.
        let (_, reply) = as_account(&app, &ada, Method::GET, &pool, None).await;
        assert_eq!(
            (&reply["hourly"], &reply["go_on"]),
            (&json!(5_000_000_000_i64), &json!(false))
        );
        let hourly = Some(json!({ "hourly": 2_000_000_000 }));
        let (status, reply) = as_account(&app, &ada, Method::PATCH, &pool, hourly).await;
        assert_eq!(
            (status, &reply["hourly"]),
            (StatusCode::OK, &json!(2_000_000_000))
        );
        let zero = Some(json!({ "hourly": 0 }));
        let (status, _) = as_account(&app, &ada, Method::PATCH, &pool, zero).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // A weekly top-up, and 0 to stop it.
        for (to, set) in [
            (20_000_000_000_i64, json!(20_000_000_000_i64)),
            (0, json!(null)),
        ] {
            let body = Some(json!({ "refill_to": to }));
            let (status, reply) = as_account(&app, &ada, Method::PATCH, &pool, body).await;
            assert_eq!((status, &reply["refill_to"]), (StatusCode::OK, &set));
            assert_eq!(reply["hourly"], json!(2_000_000_000), "left out, it stays");
        }
        // Kept full, and 0 to go back to weekly.
        let body =
            Some(json!({ "refill_to": 20_000_000_000_i64, "keep_full_most": 50_000_000_000_i64 }));
        let (status, reply) = as_account(&app, &ada, Method::PATCH, &pool, body).await;
        assert_eq!(
            (status, &reply["keep_full_most"]),
            (StatusCode::OK, &json!(50_000_000_000_i64))
        );
        let body = Some(json!({ "refill_to": 0, "keep_full_most": 0 }));
        let (_, reply) = as_account(&app, &ada, Method::PATCH, &pool, body).await;
        assert_eq!(reply["keep_full_most"], json!(null));
        let go_on = format!("{pool}/go-on");
        let (status, reply) = as_account(&app, &ada, Method::POST, &go_on, None).await;
        assert_eq!((status, &reply["go_on"]), (StatusCode::OK, &json!(true)));
        let (status, _) = as_account(&app, &bob, Method::POST, &go_on, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_teams_spend_is_the_calls_it_paid_for_and_only_its_managers_see_it() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        // Bob's chat in Everyone made calls now, just before midnight, and long ago, one of them
        // unpriced; then it moved to Backend, which paid for one more and for two sentinel
        // reviews, one of which failed unpriced. A user message costs nothing.
        let session = db
            .call(move |conn| {
                let session: i64 = conn.query_row(
                    "INSERT INTO chat_sessions (user_id, team_id, title, model)
                 VALUES (?1, ?2, 't', 'a/b') RETURNING id",
                    rusqlite::params![bob_id, everyone],
                    |r| r.get(0),
                )?;
                for (team, cost, at) in [
                    (everyone, Some(1), "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                    (
                        everyone,
                        Some(10),
                        "strftime('%Y-%m-%dT%H:%M:%fZ', date('now'), '-1 second')",
                    ),
                    (everyone, Some(100), "'2000-01-01T00:00:00.000Z'"),
                    (everyone, None, "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                    (backend, Some(1000), "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')"),
                ] {
                    conn.execute(
                        &format!(
                            "INSERT INTO chat_entries (session_id, kind, model, tool_calls,
                                                   cost_nanos, team_id, created_at)
                         VALUES (?1, 'assistant', 'a/b', '[]', ?2, ?3, {at})"
                        ),
                        rusqlite::params![session, cost, team],
                    )?;
                }
                for (cost, unpriced) in [(10_000, 0), (0, 1)] {
                    conn.execute(
                    "INSERT INTO tool_reviews (session_id, call_id, tool_name, arguments, team_id,
                                               stage, verdict, reason, cost_nanos, model_calls,
                                               unpriced_calls, ms)
                     VALUES (?1, 'c', 'shell', '{}', ?2, 'review', 'allow', 'r', ?3, 1, ?4, 5)",
                    rusqlite::params![session, backend, cost, unpriced],
                )?;
                }
                conn.execute(
                    "INSERT INTO chat_entries (session_id, kind, text) VALUES (?1, 'user', 'hi')",
                    [session],
                )?;
                conn.execute(
                    "UPDATE chat_sessions SET team_id = ?2 WHERE id = ?1",
                    rusqlite::params![session, backend],
                )?;
                Ok(session)
            })
            .await
            .unwrap();

        let spend = |team: i64| format!("/api/teams/{team}/spend");
        let (status, reply) = as_account(&app, &ada, Method::GET, &spend(everyone), None).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let periods = &reply["spend"];
        assert_eq!(
            (&periods["today"], &periods["all_time"]),
            (&json!(1), &json!(111))
        );
        // Yesterday's call counts this week and month unless one began today.
        for period in ["this_week", "this_month"] {
            assert!([json!(1), json!(11)].contains(&periods[period]), "{reply}");
        }
        assert_eq!(
            (&reply["model_calls"], &reply["unpriced_calls"]),
            (&json!(4), &json!(1))
        );
        let everyones = reply;
        let (_, reply) = as_account(&app, &ada, Method::GET, &spend(backend), None).await;
        assert_eq!(
            (
                &reply["spend"]["all_time"],
                &reply["model_calls"],
                &reply["unpriced_calls"]
            ),
            (&json!(11_000), &json!(3), &json!(1))
        );
        // Bob deletes his chat: each team still spent what it paid for, in every period.
        let chat = format!("/api/sessions/{session}");
        let (status, _) = as_account(&app, &bob, Method::DELETE, &chat, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(&app, &bob, Method::GET, &chat, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            as_account(&app, &ada, Method::GET, &spend(everyone), None)
                .await
                .1,
            everyones
        );
        assert_eq!(
            as_account(&app, &ada, Method::GET, &spend(backend), None)
                .await
                .1,
            reply
        );
        // A member doesn't see it, and an account outside the org can't tell the team exists;
        // everyone sees their personal team's.
        let (status, _) = as_account(&app, &bob, Method::GET, &spend(everyone), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, orgs) = as_account(&app, &bob, Method::GET, "/api/orgs", None).await;
        let bobs_own = orgs[0]["teams"][0]["id"].as_i64().unwrap();
        let (status, reply) = as_account(&app, &bob, Method::GET, &spend(bobs_own), None).await;
        assert_eq!((status, &reply["model_calls"]), (StatusCode::OK, &json!(0)));
        let (status, _) = as_account(&app, &ada, Method::GET, &spend(bobs_own), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn deleting_a_team_moves_its_chats_home_and_takes_its_keys_and_projects() {
        let state = test_state();
        let (db, inference) = (state.db.clone(), Arc::clone(&state.inference));
        let keys = inference.keys();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, _) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob = UserId(user["id"].as_i64().unwrap());
        let team = |id| crate::teams::Team {
            id,
            deployment_keys: false,
            manages: false,
        };
        // Bob's chats in both teams, and a project and a saved key in each.
        let chats = db
            .call(move |conn| {
                let mut chats = Vec::new();
                for id in [everyone, backend] {
                    let chat = crate::sessions::create(
                        conn,
                        crate::sessions::Owner {
                            user: bob,
                            team: team(id),
                        },
                        "a chat",
                        "test/model",
                        &Default::default(),
                        "openrouter",
                        Default::default(),
                    )?;
                    chats.push(chat.id);
                    // The table outlived the Projects feature (migration 28).
                    conn.execute(
                        "INSERT INTO projects (team_id, name) VALUES (?1, 'A project')",
                        [id],
                    )?;
                }
                Ok(chats)
            })
            .await
            .unwrap();
        for id in [everyone, backend] {
            keys.save(team(id), "OPENAI_API_KEY", "sk-team-key-1234")
                .await
                .unwrap();
        }

        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/teams/{backend}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let bobs_personal = db
            .call(move |conn| crate::teams::personal(conn, bob))
            .await
            .unwrap()
            .unwrap()
            .id;
        let chat_teams = |db: Db| {
            let chats = chats.clone();
            async move {
                db.call(move |conn| {
                    chats
                        .iter()
                        .map(|id| {
                            conn.query_row(
                                "SELECT team_id FROM chat_sessions WHERE id = ?1",
                                [id],
                                |r| r.get::<_, i64>(0),
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .await
                .unwrap()
            }
        };
        assert_eq!(chat_teams(db.clone()).await, [everyone, bobs_personal]);
        assert!(keys.get(team(backend), "OPENAI_API_KEY").is_none());
        assert!(keys.get(team(everyone), "OPENAI_API_KEY").is_some());
        let projects: i64 = db
            .call(|conn| conn.query_row("SELECT count(*) FROM projects", [], |r| r.get(0)))
            .await
            .unwrap();
        assert_eq!(projects, 1);

        // Deleting the org does the same for each of its teams, and only its owner may.
        let (status, _) = as_account(
            &app,
            &ada,
            Method::DELETE,
            &format!("/api/orgs/{acme}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(chat_teams(db.clone()).await, [bobs_personal, bobs_personal]);
        assert!(keys.get(team(everyone), "OPENAI_API_KEY").is_none());
        let left: (i64, i64, i64) = db
            .call(|conn| {
                conn.query_row(
                    "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM invites),
                            (SELECT count(*) FROM orgs)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .await
            .unwrap();
        assert_eq!(left, (0, 0, 2), "the two personal orgs stay");
    }

    #[tokio::test]
    async fn an_account_owns_at_most_five_orgs_and_an_org_has_at_most_twenty_teams() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        // Ada owns the server; Bob joins her Acme as an admin.
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, _, token) = acme_with_invite(&app, &ada, "admin").await;
        let (status, bob_user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        assert_eq!(status, StatusCode::CREATED, "{bob_user}");
        let bob_id = bob_user["id"].as_i64().unwrap();
        let new_org = |name: String| Some(json!({ "name": name }));

        // Five orgs of his own, besides his personal one; the sixth is refused.
        let mut first = None;
        for n in 1..=5 {
            let (status, org) = as_account(
                &app,
                &bob,
                Method::POST,
                "/api/orgs",
                new_org(format!("Bob {n}")),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{org}");
            first = first.or(org["id"].as_i64());
        }
        let (status, body) = as_account(
            &app,
            &bob,
            Method::POST,
            "/api/orgs",
            new_org("Bob 6".into()),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("you own 5 organizations, the most an account may; delete one first")
            )
        );
        // Nor can he be made the owner of a sixth.
        let member = format!("/api/orgs/{acme}/members/{bob_id}");
        let (status, body) = as_account(
            &app,
            &ada,
            Method::PATCH,
            &member,
            Some(json!({ "role": "owner" })),
        )
        .await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("that account owns 5 organizations, the most an account may")
            )
        );
        // The server's owner has no such cap.
        for n in 1..=6 {
            let (status, _) = as_account(
                &app,
                &ada,
                Method::POST,
                "/api/orgs",
                new_org(format!("Ada {n}")),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
        }

        // Twenty teams an org: Everyone and 19 more; the 21st is refused.
        let first = first.unwrap();
        let teams = format!("/api/orgs/{first}/teams");
        let team = |name: String| Some(json!({ "name": name }));
        for n in 2..=20 {
            let (status, body) =
                as_account(&app, &bob, Method::POST, &teams, team(format!("T{n}"))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        }
        let (status, body) = as_account(&app, &bob, Method::POST, &teams, team("T21".into())).await;
        assert_eq!(
            (status, &body["error"]),
            (
                StatusCode::BAD_REQUEST,
                &json!("this organization has 20 teams, the most it may have; delete one first")
            )
        );
        // An org already past it, as one made before the cap, keeps working and doesn't grow.
        let old: i64 = db
            .call(move |conn| {
                conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, 'Old') RETURNING id",
                    [first],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap();
        let renamed = Some(json!({ "name": "Older" }));
        let (status, _) = as_account(
            &app,
            &bob,
            Method::PATCH,
            &format!("/api/teams/{old}"),
            renamed,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = as_account(&app, &bob, Method::POST, &teams, team("T22".into())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = as_account(
            &app,
            &bob,
            Method::DELETE,
            &format!("/api/teams/{old}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        // In an org of hers, the server's owner adds teams past it.
        let acme_teams = format!("/api/orgs/{acme}/teams");
        for n in 3..=21 {
            let (status, _) =
                as_account(&app, &ada, Method::POST, &acme_teams, team(format!("A{n}"))).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "A{n}");
        }
    }

    /// A limited login may read orgs but change none of them (`Caller::require_full`). Every
    /// handler `routes` names is in the table, so a route added without a row fails here.
    #[tokio::test]
    async fn a_limited_login_may_change_no_org_team_or_invite() {
        use crate::auth::{LoginHow, NEEDS_FULL_LOGIN};
        use crate::http::test_support::{app_with_db, login_made};

        let (app, db) = app_with_db();
        let ada = sign_up_as(&app, EMAIL).await;
        let (acme, [everyone, _], token) = acme_with_invite(&app, &ada, "member").await;
        let limited = login_made(&db, EMAIL, LoginHow::Email).await;
        let name = || Some(json!({ "name": "Renamed" }));
        let member = format!("/api/orgs/{acme}/members/1");
        let team_member = format!("/api/teams/{everyone}/members/1");
        // Each handler, its call, and whether it changes anything: a limited login may only read.
        let table: Vec<(&str, Method, String, Option<Value>, bool)> = vec![
            ("list_orgs", Method::GET, "/api/orgs".into(), None, false),
            ("create_org", Method::POST, "/api/orgs".into(), name(), true),
            (
                "rename_org",
                Method::PATCH,
                format!("/api/orgs/{acme}"),
                name(),
                true,
            ),
            (
                "delete_org",
                Method::DELETE,
                format!("/api/orgs/{acme}"),
                None,
                true,
            ),
            (
                "set_role",
                Method::PATCH,
                member.clone(),
                Some(json!({ "role": "admin" })),
                true,
            ),
            ("remove_member", Method::DELETE, member, None, true),
            (
                "create_team",
                Method::POST,
                format!("/api/orgs/{acme}/teams"),
                name(),
                true,
            ),
            (
                "list_invites",
                Method::GET,
                format!("/api/orgs/{acme}/invites"),
                None,
                false,
            ),
            (
                "create_invite",
                Method::POST,
                format!("/api/orgs/{acme}/invites"),
                Some(json!({ "role": "member", "team_ids": [everyone] })),
                true,
            ),
            (
                "revoke_invite",
                Method::DELETE,
                format!("/api/orgs/{acme}/invites/1"),
                None,
                true,
            ),
            (
                "rename_team",
                Method::PATCH,
                format!("/api/teams/{everyone}"),
                name(),
                true,
            ),
            (
                "delete_team",
                Method::DELETE,
                format!("/api/teams/{everyone}"),
                None,
                true,
            ),
            (
                "team_spend",
                Method::GET,
                format!("/api/teams/{everyone}/spend"),
                None,
                false,
            ),
            (
                "team_pool",
                Method::GET,
                format!("/api/teams/{everyone}/pool"),
                None,
                false,
            ),
            (
                "add_to_pool",
                Method::POST,
                format!("/api/teams/{everyone}/pool"),
                Some(json!({ "amount": 1_000_000_000 })),
                true,
            ),
            (
                "set_pool",
                Method::PATCH,
                format!("/api/teams/{everyone}/pool"),
                Some(json!({ "hourly": 1_000_000_000 })),
                true,
            ),
            (
                "go_on",
                Method::POST,
                format!("/api/teams/{everyone}/pool/go-on"),
                None,
                true,
            ),
            (
                "key_balances",
                Method::GET,
                format!("/api/teams/{everyone}/pool/keys"),
                None,
                false,
            ),
            (
                "enter_key_balance",
                Method::PUT,
                format!("/api/teams/{everyone}/pool/keys/anthropic"),
                Some(json!({ "balance": 1 })),
                true,
            ),
            (
                "forget_key_balance",
                Method::DELETE,
                format!("/api/teams/{everyone}/pool/keys/anthropic"),
                None,
                true,
            ),
            (
                "add_team_member",
                Method::PUT,
                team_member.clone(),
                None,
                true,
            ),
            (
                "remove_team_member",
                Method::DELETE,
                team_member,
                None,
                true,
            ),
            (
                "lookup",
                Method::POST,
                "/api/invites/lookup".into(),
                Some(json!({ "token": token })),
                false,
            ),
            (
                "accept",
                Method::POST,
                "/api/invites/accept".into(),
                Some(json!({ "token": token })),
                true,
            ),
        ];

        let source = include_str!("orgs.rs");
        let start = source.find("pub fn routes()").unwrap();
        let routes = &source[start..start + source[start..].find("\n}\n").unwrap()];
        let mut named: Vec<&str> = ["get(", "post(", "patch(", "put(", "delete("]
            .iter()
            .flat_map(|method| routes.match_indices(method))
            .map(|(at, method)| {
                let rest = &routes[at + method.len()..];
                &rest[..rest.find(')').unwrap()]
            })
            .collect();
        let mut listed: Vec<&str> = table.iter().map(|row| row.0).collect();
        named.sort_unstable();
        listed.sort_unstable();
        assert_eq!(named, listed);

        for (handler, method, uri, body, changes) in table {
            let (status, reply) = as_account(&app, &limited, method, &uri, body).await;
            if changes {
                assert_eq!(status, StatusCode::FORBIDDEN, "{handler}: {reply}");
                assert_eq!(reply["error"], NEEDS_FULL_LOGIN, "{handler}");
            } else {
                assert!(status.is_success(), "{handler}: {status} {reply}");
            }
        }
    }
}
