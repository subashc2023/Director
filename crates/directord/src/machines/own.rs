//! One of the signed-in account's own machines, as a value only the ownership check makes
//! (`plans/ownership-by-type.md`). An `OnMachine` isn't one: a shared machine's models make one
//! too. The field is private to this file.

use std::ops::Deref;

use rusqlite::{Connection, OptionalExtension, params};

use super::OnMachine;
use crate::auth::UserId;

/// `user`'s own machine, as it was when `find` read it.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnMachine {
    machine: OnMachine,
}

impl OwnMachine {
    pub fn into_machine(self) -> OnMachine {
        self.machine
    }
}

impl Deref for OwnMachine {
    type Target = OnMachine;

    fn deref(&self) -> &OnMachine {
        &self.machine
    }
}

/// `user`'s machine `id`, or `None` if there is none or it is someone else's.
pub fn find(conn: &Connection, user: UserId, id: i64) -> rusqlite::Result<Option<OwnMachine>> {
    conn.query_row(
        "SELECT name, os FROM machines WHERE id = ?1 AND user_id = ?2",
        params![id, user.0],
        |row| {
            Ok(OwnMachine {
                machine: OnMachine {
                    id,
                    name: row.get(0)?,
                    os: row.get(1)?,
                },
            })
        },
    )
    .optional()
}
