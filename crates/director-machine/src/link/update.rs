//! An update asked for over the link.

use super::Started;
use director_machine::protocol::{Answer, Build, FromMachine, Reply, Sent, Shared};
use director_machine::update;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};

/// An update in progress, whichever link it came over: one at a time, and once one is in place
/// the program restarts, even if the link it came over has dropped since.
#[derive(Default)]
pub(super) struct Updating {
    pub(super) running: AtomicBool,
    /// Told once the new program is in place.
    pub(super) installed: Notify,
}

/// Answers `Op::Update` `id`: refused, `NeedsUnlock` or `Busy` at once (`update::refusal`), or
/// else the new build is fetched and, if the machine wasn't locked meanwhile, put in place on a
/// task of its own (`update::install`),
/// which a dropped link doesn't stop. Its answer goes to `out`; once it's in place,
/// `Updating::installed` tells the program to restart.
pub(super) fn start_update(
    id: u64,
    sha256: String,
    force: bool,
    shared: &Arc<Shared>,
    started: &Started,
    out: mpsc::Sender<Sent>,
) {
    let reply = move |answer| Sent::Message(FromMachine::Reply(Reply { id, answer }));
    let refused = if started.updating.running.swap(true, Ordering::SeqCst) {
        Some(Answer::Refused(
            "an update is running on this machine already".to_owned(),
        ))
    } else {
        let refused = update::refusal(shared, force);
        if refused.is_some() {
            started.updating.running.store(false, Ordering::SeqCst);
        }
        refused
    };
    if let Some(answer) = refused {
        tokio::spawn(async move {
            let _ = out.send(reply(answer)).await;
        });
        return;
    }
    eprintln!("director-machine: updating to {sha256}");
    let want = Build {
        target: update::target(),
        sha256,
    };
    let download = started
        .client
        .get(&started.download)
        .bearer_auth(&started.token);
    let (exe, updating) = (started.exe.clone(), Arc::clone(&started.updating));
    let shared = Arc::clone(shared);
    // Not on `answering`: a Ctrl+C mid-download shouldn't wait for it, and the runtime's end
    // drops it.
    tokio::spawn(async move {
        // Locked while it downloaded: the program stays as it is.
        let installed =
            update::install(download, &exe, &want, || update::refusal_to_swap(&shared)).await;
        let answer = match installed {
            Ok(()) => {
                eprintln!("director-machine: the new program is in place; restarting");
                Answer::Updated
            }
            Err(why) => {
                eprintln!("director-machine: the update failed: {why}");
                Answer::Refused(why)
            }
        };
        let in_place = matches!(answer, Answer::Updated);
        // An error means the link dropped: the server reports the update as possibly done.
        let _ = out.send(reply(answer)).await;
        if in_place {
            updating.installed.notify_one();
        } else {
            updating.running.store(false, Ordering::SeqCst);
        }
    });
}
