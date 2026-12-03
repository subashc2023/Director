//! Each chat's scratch folder (`plans/eval-leftovers.md`, 6): a folder of its own in this
//! machine's temp folder, for the files it doesn't keep (scripts, test output, copies), instead of
//! the temp folder every chat and program shares. The server names it (`Op::Run`'s `scratch`), and
//! this program makes it, private to the user it runs as, on first use. Its file tools, shell and
//! Python reach it as one more of the chat's folders, never the first, and its commands get it as
//! their temp folder (`TMPDIR`; `TEMP` and `TMP` on Windows). One unused for `KEPT_FOR` is
//! deleted (`Scratch::sweep`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// The folder in the temp folder that holds the chats' scratch folders.
pub const ROOT: &str = "director-scratch";
/// How long a scratch folder is kept after its last use.
pub const KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How often the scratch folders are swept: at the first request after the program starts, then
/// at the first a day later.
const SWEEP_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// The file whose time says when a scratch folder was last used: a folder's own time changes only
/// when a name in it does.
const USED: &str = ".director-used";
/// The most characters a scratch folder's name has.
const MAX_NAME_CHARS: usize = 64;

/// The chats' scratch folders on this machine.
#[derive(Debug)]
pub struct Scratch {
    /// Where they are: `ROOT` in the temp folder, or a test's.
    root: PathBuf,
    /// When they were last swept.
    swept: Mutex<Option<Instant>>,
}

impl Default for Scratch {
    fn default() -> Self {
        Self::in_root(std::env::temp_dir().join(ROOT))
    }
}

impl Scratch {
    /// The scratch folders in `root`.
    pub fn in_root(root: PathBuf) -> Self {
        Self {
            root,
            swept: Mutex::new(None),
        }
    }

    /// Chat `name`'s scratch folder, made private to this user (and the root too) on first use,
    /// and marked used now; resolved, as a chat's folders are. Why not, for the model: a name
    /// that isn't plain, or a root another user holds.
    pub fn folder(&self, name: &str) -> Result<PathBuf, String> {
        check_name(name)?;
        let why = |err: io::Error| format!("the scratch folder couldn't be made: {err}");
        make_private(&self.root).map_err(why)?;
        let dir = self.root.join(name);
        make_private(&dir).map_err(why)?;
        std::fs::write(dir.join(USED), b"").map_err(why)?;
        dunce::canonicalize(&dir).map_err(why)
    }

    /// Deletes the scratch folders unused for `KEPT_FOR`, on a thread of its own, when the last
    /// sweep was `SWEEP_EVERY` ago or there was none. `now` is when the request came.
    pub fn sweep_if_due(&self, now: Instant) {
        {
            let mut swept = self.swept.lock().expect("no sweep panics holding it");
            if swept.is_some_and(|at| now.duration_since(at) < SWEEP_EVERY) {
                return;
            }
            *swept = Some(now);
        }
        let root = self.root.clone();
        std::thread::spawn(move || sweep(&root, SystemTime::now()));
    }
}

/// Whether `name` is a scratch folder's name the server may send: 1 to `MAX_NAME_CHARS` ASCII
/// letters, digits, `-` and `_`. So it is one plain part, which can't climb out of the root.
pub fn check_name(name: &str) -> Result<(), String> {
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    match plain && (1..=MAX_NAME_CHARS).contains(&name.len()) {
        true => Ok(()),
        false => Err(format!(
            "a scratch folder's name is 1 to {MAX_NAME_CHARS} letters, digits, - and _"
        )),
    }
}

/// Makes folder `dir` if it isn't there, and makes sure it is a folder of this user's that only
/// it may enter: in a temp folder other users write to, one of theirs (or a link) by that name
/// would let them read or plant what a chat writes.
fn make_private(dir: &Path) -> io::Result<()> {
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a folder",
            dir.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // SAFETY: geteuid has no preconditions and can't fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me {
            return Err(io::Error::other(format!(
                "{} belongs to another user",
                dir.display()
            )));
        }
        if meta.mode() & 0o777 != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Deletes the folders in `root` last used (`USED`, else their own time) `KEPT_FOR` before `now`.
/// How many it deleted. What can't be read or deleted is left for the next sweep.
fn sweep(root: &Path, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut deleted = 0;
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let used = std::fs::metadata(dir.join(USED))
            .and_then(|used| used.modified())
            .or_else(|_| meta.modified());
        let old = used.is_ok_and(|used| {
            now.duration_since(used)
                .is_ok_and(|since| since >= KEPT_FOR)
        });
        if old && std::fs::remove_dir_all(&dir).is_ok() {
            deleted += 1;
        }
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scratch_folder_is_made_private_on_first_use_and_a_bad_name_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = Scratch::in_root(temp.path().join(ROOT));
        let dir = scratch.folder("s1-42").unwrap();
        assert!(dir.is_dir());
        let made = temp.path().join(ROOT).join("s1-42");
        assert_eq!(dir, dunce::canonicalize(made).unwrap());
        assert!(dir.join(USED).is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for made in [dir.as_path(), dir.parent().unwrap()] {
                let mode = std::fs::metadata(made).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{}", made.display());
            }
        }
        // Again: the same folder, what it holds kept.
        std::fs::write(dir.join("kept.txt"), "x").unwrap();
        assert_eq!(scratch.folder("s1-42").unwrap(), dir);
        assert!(dir.join("kept.txt").is_file());
        for bad in ["", "..", "a/b", "a\\b", ".hidden", "a b", &"x".repeat(65)] {
            assert!(scratch.folder(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_root_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, temp.path().join(ROOT)).unwrap();
        let scratch = Scratch::in_root(temp.path().join(ROOT));
        let why = scratch.folder("s1-42").unwrap_err();
        assert!(why.contains("is not a folder"), "{why}");
    }

    #[test]
    fn a_sweep_deletes_the_folders_unused_for_a_week() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(ROOT);
        let scratch = Scratch::in_root(root.clone());
        let (old, new) = (
            scratch.folder("old").unwrap(),
            scratch.folder("new").unwrap(),
        );
        let week_ago = SystemTime::now() - KEPT_FOR - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(old.join(USED))
            .unwrap()
            .set_modified(week_ago)
            .unwrap();
        assert_eq!(sweep(&root, SystemTime::now()), 1);
        assert!(!old.exists() && new.is_dir());
        // A week on, the other goes too.
        assert_eq!(sweep(&root, SystemTime::now() + KEPT_FOR), 1);
        assert!(!new.exists());
    }

    #[test]
    fn a_sweep_is_due_at_the_first_request_then_daily() {
        let temp = tempfile::tempdir().unwrap();
        let scratch = Scratch::in_root(temp.path().join(ROOT));
        let start = Instant::now();
        scratch.sweep_if_due(start);
        let at = || *scratch.swept.lock().unwrap();
        assert_eq!(at(), Some(start));
        scratch.sweep_if_due(start + Duration::from_secs(60));
        assert_eq!(at(), Some(start), "not again within the day");
        let next = start + SWEEP_EVERY;
        scratch.sweep_if_due(next);
        assert_eq!(at(), Some(next));
    }
}
