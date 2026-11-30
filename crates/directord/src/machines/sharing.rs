//! Sharing a machine's models with a team, and who may run a model on a machine.

use axum::Extension;
use axum::Json;
use axum::extract::Path as UrlPath;
use axum::extract::State;
use axum::http::StatusCode;
use rusqlite::Connection;
use rusqlite::params;
use serde::Serialize;
use std::sync::Arc;
use ts_rs::TS;

use super::Machines;
use super::OnMachine;
use super::find;
use super::no_such_machine;
use crate::auth::UserId;
use crate::http::ApiError;
use crate::teams;
use rusqlite::OptionalExtension;

/// `GET /api/teams/:id/machines`: a machine whose models the team's chats may run on because its
/// owner shares them with the team. Never its folders, lock, OS or model server.
#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct TeamMachine {
    pub id: i64,
    pub name: String,
    /// Its owner's account name.
    pub owner: String,
    /// Whether it is the caller's.
    pub mine: bool,
    /// Whether its link is open now.
    pub online: bool,
    /// Whether it is online and offers a model server, whose models
    /// `GET /api/machines/:id/models?team=` lists.
    pub offers_models: bool,
}

/// Whether a chat may run its model on a machine now (`model_access`).
#[derive(Debug, PartialEq)]
pub enum ModelAccess {
    Usable(OnMachine),
    /// The machine exists, but it isn't the chat's account's, and isn't shared with the chat's
    /// team now.
    NotShared,
    /// No such machine.
    Gone,
}

/// Whether a chat of `user`'s in team `team` may run its model on machine `id`. Yes when the
/// machine is `user`'s own, in any team; or when its owner shares its models with `team`
/// (`machine_model_teams`) and both its owner and `user` may use `team` now (`teams::usable`), so
/// a share stops counting while its owner is out of the team, and counts again once they are
/// back. This is the only place that decides: every path that names a model machine calls it,
/// and so does each model call, through `sessions::settings`. Folders and the shell keep `find`,
/// owner only.
pub fn model_access(
    conn: &Connection,
    user: UserId,
    team: i64,
    id: i64,
) -> rusqlite::Result<ModelAccess> {
    let found = conn
        .query_row(
            "SELECT m.user_id, m.name, m.os,
                    EXISTS (SELECT 1 FROM machine_model_teams s
                            WHERE s.machine_id = m.id AND s.team_id = ?2)
             FROM machines m WHERE m.id = ?1",
            params![id, team],
            |row| {
                let owner: i64 = row.get(0)?;
                let machine = OnMachine {
                    id,
                    name: row.get(1)?,
                    os: row.get(2)?,
                };
                Ok((UserId(owner), machine, row.get::<_, bool>(3)?))
            },
        )
        .optional()?;
    Ok(match found {
        None => ModelAccess::Gone,
        Some((owner, machine, _)) if owner == user => ModelAccess::Usable(machine),
        Some((owner, machine, true))
            if teams::usable(conn, owner, team)?.is_some()
                && teams::usable(conn, user, team)?.is_some() =>
        {
            ModelAccess::Usable(machine)
        }
        Some(_) => ModelAccess::NotShared,
    })
}

/// A machine shared with a team, as `shared_with` finds it.
pub struct SharedMachine {
    pub machine: OnMachine,
    pub owner: UserId,
    /// The owner's account name.
    pub owner_name: String,
}

/// The machines shared with team `team` whose models `user`'s chats there may use now
/// (`model_access`), `user`'s own included: by name, then owner.
pub fn shared_with(
    conn: &Connection,
    user: UserId,
    team: i64,
) -> rusqlite::Result<Vec<SharedMachine>> {
    let rows = conn
        .prepare_cached(
            "SELECT m.id, m.user_id, u.name FROM machine_model_teams s
             JOIN machines m ON m.id = s.machine_id
             JOIN users u ON u.id = m.user_id
             WHERE s.team_id = ?1
             ORDER BY m.name COLLATE NOCASE, u.name COLLATE NOCASE, m.id",
        )?
        .query_map([team], |row| {
            Ok((row.get::<_, i64>(0)?, UserId(row.get(1)?), row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, UserId, String)>>>()?;
    let mut shared = Vec::new();
    for (id, owner, owner_name) in rows {
        if let ModelAccess::Usable(machine) = model_access(conn, user, team, id)? {
            shared.push(SharedMachine {
                machine,
                owner,
                owner_name,
            });
        }
    }
    Ok(shared)
}

/// The teams machine `id`'s models are shared with, by id, ascending: every share its owner
/// made, those that don't count while they are out of the team included (`model_access`).
pub(super) fn model_teams(conn: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(
        "SELECT team_id FROM machine_model_teams WHERE machine_id = ?1 ORDER BY team_id",
    )?
    .query_map([id], |row| row.get(0))?
    .collect()
}

/// Clears the model machine of every chat whose model runs on machine `id`, whoever's chat it
/// is, so the machine can be deleted (`chat_sessions.model_machine_id` holds it). Those chats keep
/// provider `machine`, so they make no call until another model is picked.
pub fn clear_model_machine(conn: &Connection, id: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE chat_sessions SET model_machine_id = NULL WHERE model_machine_id = ?1",
        [id],
    )
}

/// `PUT /api/machines/:id/model-teams/:team`: shares the models of one of the caller's machines
/// with a team they may use (`teams::usable`), so its members' chats in that team may run their
/// models on it (`model_access`); its folders, shell and lock stay the caller's. 404 when the
/// machine isn't theirs or they may not use the team; 400 for a personal team. Sharing again
/// changes nothing.
pub(super) async fn share_models(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath((id, team)): UrlPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let added = machines
        .db
        .call(move |conn| {
            let Some(machine) = find(conn, user, id)? else {
                return Ok(Err(no_such_machine()));
            };
            let id = machine.id;
            if teams::usable(conn, user, team)?.is_none() {
                return Ok(Err(ApiError::new(StatusCode::NOT_FOUND, "no such team")));
            }
            if teams::is_personal(conn, team)? {
                return Ok(Err(ApiError::bad_request(
                    "a personal team is yours alone; share with a team of an organization",
                )));
            }
            let added = conn.execute(
                "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)
                 ON CONFLICT DO NOTHING",
                params![id, team],
            )?;
            Ok(Ok(added > 0))
        })
        .await??;
    if added {
        tracing::info!(machine_id = id, team_id = team, "machine's models shared");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/teams/:id/machines`: the machines whose models the caller's chats in team `id` may
/// run on because their owners share them with it, the caller's own included (`shared_with`).
/// 404 for a team the caller may not use.
pub(super) async fn team_machines(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(team): UrlPath<i64>,
) -> Result<Json<Vec<TeamMachine>>, ApiError> {
    let shared = machines
        .db
        .call(move |conn| {
            if teams::usable(conn, user, team)?.is_none() {
                return Ok(None);
            }
            shared_with(conn, user, team).map(Some)
        })
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such team"))?;
    let listed = shared
        .into_iter()
        .map(|shared| {
            let id = shared.machine.id;
            TeamMachine {
                id,
                name: shared.machine.name,
                owner: shared.owner_name,
                mine: shared.owner == user,
                online: machines.is_online(id),
                offers_models: machines.offered(id).is_some(),
            }
        })
        .collect();
    Ok(Json(listed))
}

/// `DELETE /api/machines/:id/model-teams/:team`: stops sharing a machine's models with a team.
/// Its owner may, and so may the team's managers (`Team::manages`), who can already change its
/// keys. The team's chats on it make no call from their next one (`model_access`), and go on if
/// it is shared again. 403 for a member of the team who doesn't manage it; 404 when the caller
/// may use neither the machine nor the team. Not shared already: 204.
pub(super) async fn unshare_models(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath((id, team)): UrlPath<(i64, i64)>,
) -> Result<StatusCode, ApiError> {
    let removed = machines
        .db
        .call(move |conn| {
            if find(conn, user, id)?.is_none() {
                match teams::usable(conn, user, team)? {
                    None => return Ok(Err(no_such_machine())),
                    Some(found) => {
                        if let Err(refused) = found.managed() {
                            return Ok(Err(refused));
                        }
                    }
                }
            }
            let removed = conn.execute(
                "DELETE FROM machine_model_teams WHERE machine_id = ?1 AND team_id = ?2",
                params![id, team],
            )?;
            Ok(Ok(removed > 0))
        })
        .await??;
    if removed {
        tracing::info!(
            machine_id = id,
            team_id = team,
            "machine's models no longer shared"
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

impl Machines {
    /// Whether a chat of `user`'s in team `team` may run its model on machine `id`
    /// (`model_access`).
    pub async fn model_access(
        &self,
        user: UserId,
        team: i64,
        id: i64,
    ) -> rusqlite::Result<ModelAccess> {
        self.db
            .call(move |conn| model_access(conn, user, team, id))
            .await
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{Method, StatusCode};
    use serde_json::json;
    use std::sync::Arc;

    use super::*;
    use crate::db::Db;
    use crate::http::router;
    use crate::http::test_support::{
        EMAIL, acme_with_invite, as_account, sign_up_as, sign_up_invited, team_id, test_state,
    };
    use crate::machines::OnMachine;
    use crate::sessions::tests::insert_user;
    use crate::teams;
    use rusqlite::params;

    /// Who may run a model on a machine: its owner in any team, and others only in a team its
    /// owner shares it with, while the owner may still use that team.
    #[test]
    fn a_machines_models_are_its_owners_anywhere_and_a_teams_while_shared_with_it() {
        let db = Db::open_in_memory().unwrap();
        db.call_now(|conn| {
            let ana = insert_user(conn, "ana@example.com");
            let bob = insert_user(conn, "bob@example.com");
            let cy = insert_user(conn, "cy@example.com");
            let home = |user| teams::personal(conn, user).map(|team| team.unwrap().id);
            let (ana_home, bob_home) = (home(ana)?, home(bob)?);
            // Acme: Ana a member of Engineering, Bob a member of Engineering and Sales, Cy an
            // admin in neither.
            let acme: i64 = conn.query_row(
                "INSERT INTO orgs (name) VALUES ('Acme') RETURNING id",
                [],
                |r| r.get(0),
            )?;
            let team = |name: &str| {
                conn.query_row(
                    "INSERT INTO teams (org_id, name) VALUES (?1, ?2) RETURNING id",
                    params![acme, name],
                    |r| r.get::<_, i64>(0),
                )
            };
            let (engineering, sales) = (team("Engineering")?, team("Sales")?);
            conn.execute(
                "INSERT INTO org_members (org_id, user_id, role)
                 VALUES (?1, ?2, 'member'), (?1, ?3, 'member'), (?1, ?4, 'admin')",
                params![acme, ana.0, bob.0, cy.0],
            )?;
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?3), (?1, ?4), (?2, ?4)",
                params![engineering, sales, ana.0, bob.0],
            )?;
            let gufo: i64 = conn.query_row(
                "INSERT INTO machines (user_id, name, os, token_hash)
                 VALUES (?1, 'gufo', 'linux', 'h') RETURNING id",
                [ana.0],
                |r| r.get(0),
            )?;
            let on_gufo = ModelAccess::Usable(OnMachine {
                id: gufo,
                name: "gufo".to_owned(),
                os: "linux".to_owned(),
            });
            let access = |user, team| model_access(conn, user, team, gufo);

            // Its owner's in any team, shared or not; nobody else's yet.
            assert_eq!(access(ana, ana_home)?, on_gufo);
            assert_eq!(access(ana, engineering)?, on_gufo);
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            conn.execute(
                "INSERT INTO machine_model_teams (machine_id, team_id) VALUES (?1, ?2)",
                [gufo, engineering],
            )?;
            // Shared with Engineering: its members' and managers' there, and nowhere else.
            assert_eq!(access(bob, engineering)?, on_gufo);
            assert_eq!(access(cy, engineering)?, on_gufo);
            assert_eq!(access(bob, sales)?, ModelAccess::NotShared);
            assert_eq!(access(bob, bob_home)?, ModelAccess::NotShared);
            // While Ana is out of Engineering, the share doesn't count; back, it does.
            conn.execute(
                "DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2",
                [engineering, ana.0],
            )?;
            let listed = |user| {
                shared_with(conn, user, engineering).map(|shared| {
                    shared
                        .iter()
                        .map(|s| (s.machine.id, s.owner))
                        .collect::<Vec<_>>()
                })
            };
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            assert_eq!(listed(bob)?, []);
            assert_eq!(access(ana, ana_home)?, on_gufo);
            conn.execute(
                "INSERT INTO team_members (team_id, user_id) VALUES (?1, ?2)",
                [engineering, ana.0],
            )?;
            assert_eq!(access(bob, engineering)?, on_gufo);
            assert_eq!(listed(bob)?, [(gufo, ana)]);
            // Nor for someone who may no longer use the team.
            conn.execute(
                "DELETE FROM team_members WHERE team_id = ?1 AND user_id = ?2",
                [engineering, bob.0],
            )?;
            assert_eq!(access(bob, engineering)?, ModelAccess::NotShared);
            assert_eq!(
                model_access(conn, ana, ana_home, gufo + 1)?,
                ModelAccess::Gone
            );
            Ok(())
        })
        .unwrap();
    }

    /// A machine's owner shares its models with a team of an org; its owner or the team's
    /// managers stop sharing, and nobody else does either.
    #[tokio::test]
    async fn a_machines_owner_shares_its_models_and_the_owner_or_the_teams_managers_stop() {
        let state = test_state();
        let db = state.db.clone();
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, user, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let bob_id = user["id"].as_i64().unwrap();
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        let ada_home = team_id(&orgs[0], "Personal");
        let (gufo, bobs) = db
            .call(move |conn| {
                let add = |user: i64, name: &str| {
                    conn.query_row(
                        "INSERT INTO machines (user_id, name, os, token_hash)
                         VALUES (?1, ?2, 'linux', ?2) RETURNING id",
                        rusqlite::params![user, name],
                        |r| r.get::<_, i64>(0),
                    )
                };
                Ok((add(1, "gufo")?, add(bob_id, "box")?))
            })
            .await
            .unwrap();
        let share = |cookie: &str, method: Method, machine: i64, team: i64| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            let uri = format!("/api/machines/{machine}/model-teams/{team}");
            async move { as_account(&app, &cookie, method, &uri, None).await.0 }
        };
        let model_teams = |cookie: &str| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            async move {
                let (_, list) = as_account(&app, &cookie, Method::GET, "/api/machines", None).await;
                list["machines"][0]["model_teams"].clone()
            }
        };

        // Only its owner shares it, with a team of an org they may use.
        assert_eq!(
            share(&bob, Method::PUT, gufo, everyone).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            share(&ada, Method::PUT, gufo, 9_999).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            share(&ada, Method::PUT, gufo, ada_home).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            share(&bob, Method::PUT, bobs, ada_home).await,
            StatusCode::NOT_FOUND
        );
        for _ in 0..2 {
            assert_eq!(
                share(&ada, Method::PUT, gufo, everyone).await,
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(model_teams(&ada).await, json!([everyone]));

        // A member of the team who doesn't manage it can't stop it; a stranger to both sees
        // neither.
        assert_eq!(
            share(&bob, Method::DELETE, gufo, everyone).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            share(&bob, Method::DELETE, gufo, ada_home).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(model_teams(&ada).await, json!([everyone]));
        // The team's manager stops a member's share, and the owner their own.
        assert_eq!(
            share(&bob, Method::PUT, bobs, backend).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(model_teams(&bob).await, json!([backend]));
        assert_eq!(
            share(&ada, Method::DELETE, bobs, backend).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(model_teams(&bob).await, json!([]));
        for _ in 0..2 {
            assert_eq!(
                share(&ada, Method::DELETE, gufo, everyone).await,
                StatusCode::NO_CONTENT
            );
        }
        assert_eq!(model_teams(&ada).await, json!([]));
    }

    /// A team's members see the machines shared with it, by name and owner and nothing else of
    /// them, and list a shared machine's models for that team alone, while it is shared.
    #[tokio::test]
    async fn a_teams_members_see_the_machines_shared_with_it_and_their_models_there() {
        use director_machine::folders::Roots;
        use director_machine::models::ModelServer;
        use director_machine::protocol::{Offered, Shared};

        use crate::chat_completions::fake::{FakeEndpoint, Reply as Scripted};

        let list = || Scripted::json(200, json!({ "data": [{ "id": "qwen3:8b" }] }));
        let fake = FakeEndpoint::start(vec![list(), list()]).await;
        let state = test_state();
        let (db, machines) = (state.db.clone(), Arc::clone(&state.machines));
        let app = router(state, None).unwrap();
        let ada = sign_up_as(&app, EMAIL).await;
        let (_, [everyone, backend], token) = acme_with_invite(&app, &ada, "member").await;
        let (_, _, bob) = sign_up_invited(&app, "bob@example.com", &token).await;
        let (_, orgs) = as_account(&app, &ada, Method::GET, "/api/orgs", None).await;
        let ada_home = team_id(&orgs[0], "Personal");
        let gufo: i64 = db
            .call(|conn| {
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (1, 'gufo', 'linux', 'gufo') RETURNING id",
                    [],
                    |r| r.get(0),
                )
            })
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let shared = Shared::new(dunce::canonicalize(root.path()).unwrap(), Roots::All);
        let server = Arc::new(ModelServer::new(
            fake.base.as_str().trim_end_matches('/').to_owned(),
        ));
        let offered = Offered {
            window: Some(32_768),
        };
        let serving = tokio::spawn({
            let machines = Arc::clone(&machines);
            async move {
                machines
                    .serve_in_process(gufo, shared, Some((server, offered)), None)
                    .await;
            }
        });
        while !machines.is_online(gufo) {
            tokio::task::yield_now().await;
        }
        let get = |cookie: &str, uri: String| {
            let (app, cookie) = (app.clone(), cookie.to_owned());
            async move { as_account(&app, &cookie, Method::GET, &uri, None).await }
        };
        let team_machines = |team: i64| format!("/api/teams/{team}/machines");
        let models = |team: Option<i64>| match team {
            Some(team) => format!("/api/machines/{gufo}/models?team={team}"),
            None => format!("/api/machines/{gufo}/models"),
        };

        // Not shared yet: Bob sees no machine, nor its models.
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, models(Some(everyone))).await.0,
            StatusCode::NOT_FOUND
        );
        let share = format!("/api/machines/{gufo}/model-teams/{everyone}");
        let (status, _) = as_account(&app, &ada, Method::PUT, &share, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Shared with Everyone: its name, its owner, and whether it serves; nothing else of it.
        let shared_one = |mine: bool| {
            json!([{ "id": gufo, "name": "gufo", "owner": "Ada", "mine": mine,
                     "online": true, "offers_models": true }])
        };
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, shared_one(false))
        );
        assert_eq!(
            get(&ada, team_machines(everyone)).await,
            (StatusCode::OK, shared_one(true))
        );
        assert_eq!(
            get(&bob, team_machines(backend)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, team_machines(ada_home)).await.0,
            StatusCode::NOT_FOUND
        );
        // Its models, for Everyone alone: not for Bob's personal team, nor Backend.
        let (status, body) = get(&bob, models(Some(everyone))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["models"][0]["id"], "qwen3:8b");
        assert_eq!(get(&bob, models(None)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            get(&bob, models(Some(backend))).await.0,
            StatusCode::NOT_FOUND
        );
        // Its owner's own, in any team.
        let (status, body) = get(&ada, models(None)).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Unshared, it's gone from Everyone's list and its models with it.
        let (status, _) = as_account(&app, &ada, Method::DELETE, &share, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            get(&bob, team_machines(everyone)).await,
            (StatusCode::OK, json!([]))
        );
        assert_eq!(
            get(&bob, models(Some(everyone))).await.0,
            StatusCode::NOT_FOUND
        );
        serving.abort();
    }
}
