//! Stand-in until the accounts branch merges: only the type chat sessions need. The real
//! module replaces this file at the merge.

/// The signed-in user. The auth middleware puts it in request extensions; handlers take
/// `Extension<UserId>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserId(pub i64);
