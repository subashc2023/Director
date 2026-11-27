//! Whether each account is here: a tab says so while it's visible and used, and says it's
//! leaving when it's hidden (`plans/notifications.md`, Away). Kept in memory: after a restart,
//! everyone is away until their tabs' next beat.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use ts_rs::TS;

use super::Notifier;
use crate::auth::UserId;
use crate::http::ApiError;
use crate::poison::exit_on_poison;

/// A tab beats every 30 seconds; one silent for this long is gone.
const HERE_FOR: Duration = Duration::from_secs(90);
/// A tab that hid still counts this long, so switching away for a moment buzzes nothing.
const LEAVING_GRACE: Duration = Duration::from_secs(30);
/// The most tabs an account keeps: the oldest beyond it are forgotten.
const MAX_TABS: usize = 32;
const MAX_TAB_CHARS: usize = 64;

/// Each account's tabs, and until when each counts as here.
#[derive(Default)]
pub struct Presence(Mutex<HashMap<i64, HashMap<String, Instant>>>);

impl Presence {
    /// `tab` of `user`'s is here (visible and used) or leaving (hidden), at `now`.
    pub fn beat(&self, user: UserId, tab: &str, here: bool, now: Instant) {
        let mut accounts = self.lock();
        let tabs = accounts.entry(user.0).or_default();
        tabs.retain(|_, until| *until > now);
        if here {
            tabs.insert(tab.to_owned(), now + HERE_FOR);
        } else if let Some(until) = tabs.get_mut(tab) {
            *until = (*until).min(now + LEAVING_GRACE);
        }
        while tabs.len() > MAX_TABS {
            let oldest = tabs
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(tab, _)| tab.clone());
            tabs.remove(&oldest.expect("more than none"));
        }
        if tabs.is_empty() {
            accounts.remove(&user.0);
        }
    }

    /// Whether any tab of `user`'s counts as here at `now`.
    pub fn here(&self, user: UserId, now: Instant) -> bool {
        self.lock()
            .get(&user.0)
            .is_some_and(|tabs| tabs.values().any(|until| *until > now))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, HashMap<String, Instant>>> {
        self.0
            .lock()
            .unwrap_or_else(|_| exit_on_poison("the presence lock"))
    }
}

/// `POST /api/presence`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct PresenceBeat {
    /// A random name the tab gave itself.
    pub tab: String,
    /// Visible and used, or hidden.
    pub here: bool,
}

/// `POST /api/presence`: 204.
pub async fn beat(
    State(notifier): State<Arc<Notifier>>,
    Extension(user): Extension<UserId>,
    Json(beat): Json<PresenceBeat>,
) -> Result<StatusCode, ApiError> {
    if beat.tab.is_empty() || beat.tab.chars().count() > MAX_TAB_CHARS {
        return Err(ApiError::bad_request(
            "a tab is named by 1 to 64 characters",
        ));
    }
    notifier
        .presence
        .beat(user, &beat.tab, beat.here, Instant::now());
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADA: UserId = UserId(1);

    #[test]
    fn a_tab_counts_until_it_goes_quiet_or_a_moment_after_it_hides() {
        let presence = Presence::default();
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        assert!(!presence.here(ADA, start));
        presence.beat(ADA, "laptop", true, start);
        assert!(presence.here(ADA, at(89)) && !presence.here(ADA, at(90)));
        assert!(!presence.here(UserId(2), at(1)), "presence is per account");

        // Hidden: here for the grace, then away; a second tab keeps the account here.
        presence.beat(ADA, "laptop", false, at(10));
        assert!(presence.here(ADA, at(39)) && !presence.here(ADA, at(40)));
        presence.beat(ADA, "phone", true, at(20));
        presence.beat(ADA, "laptop", false, at(21));
        assert!(presence.here(ADA, at(100)));
        // A hidden tab that never said it was here doesn't count.
        presence.beat(ADA, "tablet", false, at(200));
        assert!(!presence.here(ADA, at(200)));
    }

    #[test]
    fn an_account_keeps_its_newest_tabs() {
        let presence = Presence::default();
        let start = Instant::now();
        for tab in 0..40u64 {
            presence.beat(
                ADA,
                &tab.to_string(),
                true,
                start + Duration::from_secs(tab),
            );
        }
        let accounts = presence.lock();
        let tabs = &accounts[&ADA.0];
        assert_eq!(tabs.len(), MAX_TABS);
        assert!(tabs.contains_key("39") && !tabs.contains_key("7"));
    }
}
