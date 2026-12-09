//! What a request does: the routes, sending and deciding, a chat's settings, the views and the
//! event streams.
//!
//! This area uses `engine` and `calls`. Neither imports from it, which a test in `chat.rs`
//! holds. `calls` calls one method defined here, `Chat::update` (see `calls.rs`); the test can't
//! see a method call.

pub(super) mod export;
pub(super) mod memory;
pub(super) mod messages;
pub(super) mod prompt_view;
pub(super) mod routes;
pub(super) mod schedules;
pub(super) mod settings;
pub(super) mod streams;
pub(super) mod team;
pub(super) mod tickets;
