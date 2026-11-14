//! Projects: the units of work the Director creates and hands to managers. Each belongs to a
//! team; an account sees the projects of the teams it is in, and a chat's Director those of the
//! chat's team.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Json, Router};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::auth::UserId;
use crate::db::Db;
use crate::http::ApiError;
use crate::teams::Team;

/// Longest accepted project name, in Unicode scalar values.
/// The web UI's input `maxLength` mirrors it.
const NAME_MAX_CHARS: usize = 200;

#[derive(Debug, Serialize, TS)]
#[ts(export)]
pub struct Project {
    pub id: i64,
    pub name: String,
    /// UTC timestamp, RFC 3339 with milliseconds, e.g. `2026-11-12T20:41:07.123Z`.
    pub created_at: String,
}

#[derive(Deserialize, TS)]
#[ts(export)]
pub struct NewProject {
    /// Surrounding whitespace is trimmed; the rest must be 1 to 200 characters.
    pub name: String,
}

pub fn routes() -> Router<Db> {
    Router::new().route("/projects", get(list).post(create))
}

/// The projects of every team the caller is in, oldest first. Unpaginated: a business has tens
/// of projects, not thousands.
async fn list(
    State(db): State<Db>,
    Extension(user): Extension<UserId>,
) -> Result<Json<Vec<Project>>, ApiError> {
    let projects = db
        .call(move |conn| {
            conn.prepare_cached(
                "SELECT p.id, p.name, p.created_at FROM projects p
                 JOIN team_members m ON m.team_id = p.team_id AND m.user_id = ?1
                 ORDER BY p.id",
            )?
            .query_map([user.0], project_from_row)?
            .collect()
        })
        .await?;
    Ok(Json(projects))
}

/// `team`'s projects, oldest first. Takes a connection so a caller can read inside its own
/// transaction.
pub fn of_team(conn: &Connection, team: Team) -> rusqlite::Result<Vec<Project>> {
    conn.prepare_cached("SELECT id, name, created_at FROM projects WHERE team_id = ?1 ORDER BY id")?
        .query_map([team.id], project_from_row)?
        .collect()
}

/// Creates the project in the caller's team.
async fn create(
    State(db): State<Db>,
    team: Team,
    Json(input): Json<NewProject>,
) -> Result<(StatusCode, Json<Project>), ApiError> {
    let name = parse_name(&input.name).map_err(ApiError::bad_request)?;
    let project = db.call(move |conn| insert(conn, team, &name)).await?;
    tracing::info!(
        project_id = project.id,
        team_id = team.id,
        "project created"
    );
    Ok((StatusCode::CREATED, Json(project)))
}

/// The name a project is created with: `raw` trimmed, 1 to 200 characters. The error is the
/// reason, ready to show to whoever supplied the name. Shared by the route and the Director's
/// `create_project` tool.
pub fn parse_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("name must not be empty".to_owned());
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(format!("name must be at most {NAME_MAX_CHARS} characters"));
    }
    Ok(name.to_owned())
}

/// Inserts `team`'s project named `name`, which must come from `parse_name`. Takes a connection,
/// so a caller can run it inside its own transaction.
pub fn insert(conn: &Connection, team: Team, name: &str) -> rusqlite::Result<Project> {
    conn.query_row(
        "INSERT INTO projects (team_id, name) VALUES (?1, ?2) RETURNING id, name, created_at",
        params![team.id, name],
        project_from_row,
    )
}

fn project_from_row(row: &Row) -> rusqlite::Result<Project> {
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        created_at: row.get(2)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_trimmed_and_bounded() {
        assert_eq!(parse_name("  Alpha \n").unwrap(), "Alpha");
        assert!(parse_name("").is_err());
        assert!(parse_name(" \t ").is_err());
        // The limit counts characters, not bytes: 200 four-byte characters are accepted.
        assert!(parse_name(&"🦀".repeat(NAME_MAX_CHARS)).is_ok());
        assert!(parse_name(&"a".repeat(NAME_MAX_CHARS + 1)).is_err());
    }
}
