//! How a turn runs: claiming a chat, the loop, one model call, the prompt, a harness's turn, and
//! waking.
//!
//! The rest of the chat module uses what is marked `pub(in crate::chat)` here and nothing else.
//! This area uses `calls` at three points: a reply's tool calls go to `answer_pending`
//! (`turn.rs`), stopping a chat stops its background commands (`cancel_jobs`, `turns.rs`), and
//! shortening long results runs its calls side by side (`fanout::run_calls`, `turn_call.rs`). It
//! uses nothing of `api`. A test in `chat.rs` holds that, and the imports from `calls`.

pub(super) mod finished;
pub(super) mod folders;
pub(super) mod harness_turn;
pub(super) mod live;
pub(super) mod memory;
pub(super) mod prompt;
pub(super) mod slots;
pub(super) mod summaries;
pub(super) mod turn;
pub(super) mod turn_call;
pub(super) mod turns;
pub(super) mod wake;
