//! What the server does when a lock is poisoned. A panic while holding a shared lock (the
//! database connection, the chat turns) leaves it poisoned, and from then on every request that
//! takes it would panic, each confined to its own task, so the process would stay up but broken.
//! So the server exits instead and systemd's `Restart=on-failure` starts it again
//! (deploy/directord.service).

/// The exit status when a lock was poisoned: `EX_SOFTWARE`, an internal error.
pub const EXIT_POISONED: i32 = 70;

/// Logs that the lock `what` is poisoned and exits the process with `EXIT_POISONED`. Use as
/// `lock().unwrap_or_else(|_| exit_on_poison("the database connection"))`.
pub fn exit_on_poison(what: &str) -> ! {
    tracing::error!("{what} is poisoned: an earlier panic held it; exiting to be restarted");
    std::process::exit(EXIT_POISONED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CHILD: &str = "DIRECTORD_TEST_POISON_CHILD";

    /// A query that panics poisons the connection, and the next call exits the process with
    /// `EXIT_POISONED`. Runs the database in a child process, since the exit would end the test.
    #[test]
    fn a_poisoned_database_connection_exits_the_process() {
        if std::env::var_os(CHILD).is_some() {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let db = std::sync::Arc::new(Db::open_in_memory().unwrap());
                let other = std::sync::Arc::clone(&db);
                let first = tokio::spawn(async move {
                    other
                        .call(|_| -> rusqlite::Result<()> { panic!("poison") })
                        .await
                });
                assert!(first.await.is_err());
                let _ = db.call(|_| Ok(())).await;
            });
            // Reached only if the lock did not exit.
            std::process::exit(0);
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "poison::tests::a_poisoned_database_connection_exits_the_process",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("the child did not exit within 30 seconds");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(status.code(), Some(EXIT_POISONED));
    }
}
