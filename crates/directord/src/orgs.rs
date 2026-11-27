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
use crate::money::{PeriodSpend, money_from_nanos};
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
    Json(input): Json<OrgName>,
) -> Result<(StatusCode, Json<Org>), ApiError> {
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
    Path(id): Path<i64>,
    Json(input): Json<OrgName>,
) -> Result<StatusCode, ApiError> {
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
    Path(id): Path<i64>,
    Json(input): Json<TeamName>,
) -> Result<StatusCode, ApiError> {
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
    Path(id): Path<i64>,
    Json(input): Json<TeamName>,
) -> Result<StatusCode, ApiError> {
    let name = auth::parse_name(&input.name).map_err(ApiError::bad_request)?;
    in_tx(&orgs.db, move |tx| {
        let org = require_team(tx, user, id)?.manage()?;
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
        require_team(tx, user, id)?.manage()?;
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
        require_team(tx, user, id)?.admin()?;
        Ok(spend_of(tx, id)?)
    })
    .await?;
    Ok(Json(spend))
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
        let org = require_team(tx, user, id)?.manage()?;
        role_of(tx, UserId(member), org.id)?;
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
        let org = require_team(tx, user, id)?.fixed()?;
        if member != user.0 {
            org.manage()?;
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
    Path((id, invite)): Path<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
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
    Json(input): Json<InviteToken>,
) -> Result<Json<Org>, ApiError> {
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

fn no_such_invite_link() -> ApiError {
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

/// The caller's place in team `team`'s org; 404 when they aren't in that org.
fn require_team(conn: &Connection, user: UserId, team: i64) -> Result<Membership, ApiError> {
    let org: Option<i64> = conn
        .query_row("SELECT org_id FROM teams WHERE id = ?1", [team], |row| {
            row.get(0)
        })
        .optional()?;
    org.map(|org| membership(conn, user, org))
        .transpose()?
        .flatten()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))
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
    use super::*;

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
}
