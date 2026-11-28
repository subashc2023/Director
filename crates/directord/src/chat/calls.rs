//! What a tool call does: the gate and the review, then the tools that need the chat itself
//! (hiring, `llm_map`, `models_pick`, background commands).
//!
//! The rest of the chat module uses what is marked `pub(in crate::chat)` here and nothing else.
//! This area uses `engine` to claim and launch a turn, to wake a chat and to read the stop
//! signal. It uses `api` at one point: switching a hire's model goes through `Chat::update`
//! (`hiring.rs`), the same checked path as the user's own change.

pub(super) mod background;
pub(super) mod fanout;
pub(super) mod hiring;
pub(super) mod picking;
pub(super) mod tool_calls;
