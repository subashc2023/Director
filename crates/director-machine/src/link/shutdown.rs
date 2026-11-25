//! What ends the program from outside: Ctrl+C everywhere, and where the OS has them SIGTERM
//! (`launchctl bootout`, `director-machine uninstall`, logging out), SIGHUP (a closing terminal)
//! and Windows' console close and shutdown. `serve_server` then stops everything the program
//! started: on macOS nothing else would, as each child leads a process group of its own.

use std::sync::Arc;
use tokio::sync::Notify;

/// Completes when a signal that ends the program arrives. The listeners are in place when this
/// returns, so a signal that comes before the future is first polled isn't lost. Needs a runtime.
pub(super) fn shutdown_signal() -> impl Future<Output = ()> + Send {
    /// Completes when `$signal`, if it could be listened for at all, arrives.
    macro_rules! arrives {
        ($signal:expr) => {
            async {
                if let Some(signal) = $signal.as_mut()
                    && signal.recv().await.is_some()
                {
                    return;
                }
                std::future::pending::<()>().await
            }
        };
    }

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt()).ok();
        let mut terminate = signal(SignalKind::terminate()).ok();
        let mut hangup = signal(SignalKind::hangup()).ok();
        async move {
            tokio::select! {
                () = arrives!(interrupt) => {}
                () = arrives!(terminate) => {}
                () = arrives!(hangup) => {}
            }
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_c, ctrl_close, ctrl_shutdown};
        let mut interrupt = ctrl_c().ok();
        let mut close = ctrl_close().ok();
        let mut shutdown = ctrl_shutdown().ok();
        async move {
            tokio::select! {
                () = arrives!(interrupt) => {}
                () = arrives!(close) => {}
                () = arrives!(shutdown) => {}
            }
        }
    }
}

/// Starts listening (`shutdown_signal`) and tells `told` when one arrives. Told with a
/// permit, so a signal that comes while the program is busy between two waits is still heard.
pub(super) fn watch_for_shutdown(told: &Arc<Notify>) {
    let arrived = shutdown_signal();
    let tell = Arc::clone(told);
    tokio::spawn(async move {
        arrived.await;
        eprintln!("director-machine: stopping");
        tell.notify_one();
    });
}
