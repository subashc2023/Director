//! `share` and `unshare`, and the list and the prompts that choose folders.

use crate::config::{config_path, load, save};
use crate::own_user;
use director_machine::folders::{self, SharedFolder};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

/// What `join` shares: the `--share` folders; else, on a terminal, what the owner picks from
/// the list (Enter alone: the home folder); else the home folder, as before there was a list.
pub(crate) fn join_shares(given: &[&str], terminal: bool) -> Result<Vec<PathBuf>, String> {
    if !given.is_empty() {
        return resolve_all(given);
    }
    let home = resolved_home()?;
    if !terminal {
        return Ok(vec![home]);
    }
    let choices = choices(home.clone(), local_drives());
    ask_shares(
        &choices,
        &[],
        &[home],
        "Numbers or folder paths, separated by spaces [1]:",
    )
}

/// `share [<folder>...]`: shares the folders, all or none. With none, shows the list, marking
/// what is shared, and on a terminal asks what to add.
pub(crate) fn share(given: &[&str]) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let picked = if given.is_empty() {
        let choices = choices(resolved_home()?, local_drives());
        if !std::io::stdin().is_terminal() {
            print_choices(&choices, &config.roots);
            println!("Share any of them, or another folder: director-machine share <folder>...");
            return Ok(());
        }
        ask_shares(
            &choices,
            &config.roots,
            &[],
            "Numbers or folder paths to share, separated by spaces (Enter: none):",
        )?
    } else {
        resolve_all(given)?
    };
    let added: Vec<PathBuf> = picked
        .iter()
        .filter(|root| !config.roots.contains(root))
        .cloned()
        .collect();
    if added.is_empty() {
        println!("Nothing new to share.");
    } else {
        config.roots.extend(added.iter().cloned());
        save(&path, &config)?;
        println!(
            "Shared {}; a running director-machine serves {} within 2 seconds.",
            listed(&added),
            if added.len() == 1 { "it" } else { "them" }
        );
    }
    // A program that runs as its own user is granted them, shared already or not.
    own_user::after_share(&path, &config, &picked)
}

/// `unshare <folder>...`: stops sharing the folders, all or none (`remove_shares`).
pub(crate) fn unshare(given: &[&str]) -> Result<(), String> {
    let path = config_path()?;
    let mut config = load(&path)?;
    let kept = remove_shares(&config.roots, given)?;
    let removed: Vec<PathBuf> = config
        .roots
        .iter()
        .filter(|root| !kept.contains(root))
        .cloned()
        .collect();
    config.roots = kept;
    save(&path, &config)?;
    println!(
        "Unshared {}; a running director-machine stops serving {} within 2 seconds.",
        given.join(", "),
        if given.len() == 1 { "it" } else { "them" }
    );
    own_user::after_unshare(&path, &config, &removed)
}

/// `roots` without each of `given`, matched as it resolves or as typed (a shared folder may
/// since have been removed). Refused, changing nothing, if any of them isn't shared.
fn remove_shares(roots: &[PathBuf], given: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut kept = roots.to_vec();
    for folder in given {
        let resolved = folders::resolve_folder(folder).ok();
        let before = kept.len();
        kept.retain(|root| Some(root) != resolved.as_ref() && root.as_path() != Path::new(folder));
        if kept.len() == before {
            return Err(format!("{folder} isn't shared, so nothing was unshared"));
        }
    }
    Ok(kept)
}

/// Each of `given` as `folders::resolve_folder` resolves it, each once; the first that doesn't
/// resolve refuses them all.
fn resolve_all(given: &[&str]) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::with_capacity(given.len());
    for folder in given {
        let root = folders::resolve_folder(folder)?;
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok(roots)
}

/// The home folder of the user this runs as, resolved.
fn resolved_home() -> Result<PathBuf, String> {
    let home = std::env::home_dir().ok_or("there is no home folder")?;
    folders::resolve_folder(home.to_str().ok_or("the home folder isn't Unicode")?)
}

/// A line of the list `join` and `share` offer: a folder, and what sharing it reaches.
#[derive(Debug, PartialEq)]
struct Choice {
    path: PathBuf,
    reaches: &'static str,
}

const HOME_REACHES: &str = "your home folder: documents, browser data, SSH keys";
const DRIVE_WITH_HOME_REACHES: &str =
    "whole drive: your home folder, other programs and their data";
const DRIVE_REACHES: &str = "whole drive";

/// `home`, then each of `drives`, each saying what sharing it reaches.
fn choices(home: PathBuf, drives: Vec<PathBuf>) -> Vec<Choice> {
    let drives = drives.into_iter().map(|drive| Choice {
        reaches: if home.starts_with(&drive) {
            DRIVE_WITH_HOME_REACHES
        } else {
            DRIVE_REACHES
        },
        path: drive,
    });
    std::iter::once(Choice {
        path: home.clone(),
        reaches: HOME_REACHES,
    })
    .chain(drives)
    .collect()
}

/// This computer's local drives, resolved: on Windows its fixed and removable drives (not
/// network drives, which a machine can't share, nor a card reader with no card); elsewhere `/`.
#[cfg(windows)]
fn local_drives() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

    // SAFETY: no arguments; it returns a bit mask of the drive letters in use.
    let letters = unsafe { GetLogicalDrives() };
    (b'A'..=b'Z')
        .filter(|letter| letters & (1 << (letter - b'A')) != 0)
        .filter_map(|letter| {
            let root = format!("{}:\\", char::from(letter));
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated UTF-16 string that outlives the call, which only reads it.
            let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
            if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
                return None;
            }
            folders::resolve_folder(&root).ok()
        })
        .collect()
}

#[cfg(not(windows))]
fn local_drives() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

/// Prints `choices`, numbered from 1, marking those in `shared`.
fn print_choices(choices: &[Choice], shared: &[PathBuf]) {
    let width = choices
        .iter()
        .map(|choice| choice.path.display().to_string().chars().count())
        .max()
        .unwrap_or(0);
    for (number, choice) in (1..).zip(choices) {
        let path = choice.path.display().to_string();
        let mark = if shared.contains(&choice.path) {
            "  (shared)"
        } else {
            ""
        };
        println!("  {number:>2}  {path:<width$}  {}{mark}", choice.reaches);
    }
}

/// Shows `choices`, marking those in `shared`, and asks `question` until the answer parses
/// (`parse_answer`, with `default` for Enter alone). Refused at the end of input.
fn ask_shares(
    choices: &[Choice],
    shared: &[PathBuf],
    default: &[PathBuf],
    question: &str,
) -> Result<Vec<PathBuf>, String> {
    println!("Share which folders? Chats' file tools and shell work in what you share.");
    print_choices(choices, shared);
    let stdin = std::io::stdin();
    loop {
        print!("{question} ");
        std::io::stdout()
            .flush()
            .map_err(|err| format!("writing the question: {err}"))?;
        let mut line = String::new();
        let read = stdin
            .read_line(&mut line)
            .map_err(|err| format!("reading the answer: {err}"))?;
        if read == 0 {
            return Err("no answer came, so nothing changed".to_owned());
        }
        match parse_answer(&line, choices, default) {
            Ok(picked) => return Ok(picked),
            Err(why) => eprintln!("{why}"),
        }
    }
}

/// The folders `answer` names: numbers from `choices` (counting from 1) and folder paths,
/// separated by spaces, a path with spaces in double quotes; each folder once, in the order
/// given. Blank, it is `default`. A number off the list, or a folder `folders::resolve_folder`
/// refuses, refuses the whole answer.
fn parse_answer(
    answer: &str,
    choices: &[Choice],
    default: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let words = split_words(answer)?;
    if words.is_empty() {
        return Ok(default.to_vec());
    }
    let mut picked = Vec::with_capacity(words.len());
    for word in words {
        let path = match word.parse::<usize>() {
            Ok(number) => number
                .checked_sub(1)
                .and_then(|at| choices.get(at))
                .map(|choice| choice.path.clone())
                .ok_or_else(|| {
                    format!(
                        "{number} isn't on the list, which goes 1 to {}",
                        choices.len()
                    )
                })?,
            Err(_) => folders::resolve_folder(&word)?,
        };
        if !picked.contains(&path) {
            picked.push(path);
        }
    }
    Ok(picked)
}

/// `text` split at whitespace, a double-quoted part kept whole and its quotes dropped. An
/// unclosed quote is refused.
fn split_words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut in_word) = (false, false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quoted {
        return Err("a quote isn't closed".to_owned());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// `roots` for a message: comma-separated, whole drives marked.
pub(crate) fn listed(roots: &[PathBuf]) -> String {
    let shares: Vec<SharedFolder> = roots.iter().map(|root| SharedFolder::of(root)).collect();
    listed_shares(&shares)
}

pub(crate) fn listed_shares(shares: &[SharedFolder]) -> String {
    if shares.is_empty() {
        return "nothing".to_owned();
    }
    let named: Vec<String> = shares
        .iter()
        .map(|share| match share.whole_drive {
            true => format!("{} (whole drive)", share.path),
            false => share.path.clone(),
        })
        .collect();
    named.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::{folders, text};

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_in_proc_sys_or_dev_cant_be_shared() {
        for given in ["/proc", "/sys", "/dev"] {
            let err = join_shares(&[given], false).unwrap_err();
            assert!(err.contains("/proc, /sys or /dev"), "{given}: {err}");
        }
    }

    #[test]
    fn join_shares_what_it_is_given_else_the_home_folder() {
        let (_dir, [a, b, _]) = folders();
        // Each given folder, once, as resolved; neither a terminal nor anything to ask.
        let given = format!("{}/../b", text(&a));
        assert_eq!(
            join_shares(&[text(&a), &given, text(&b)], false),
            Ok(vec![a.clone(), b.clone()])
        );
        // One that doesn't resolve refuses them all, before any code is used.
        let missing = format!("{}/nope", text(&a));
        assert!(join_shares(&[text(&a), &missing], false).is_err());
        // Without a terminal or --share: the home folder, as before.
        assert_eq!(join_shares(&[], false), Ok(vec![resolved_home().unwrap()]));
    }

    #[test]
    fn the_list_says_what_each_choice_reaches() {
        let root = std::env::home_dir()
            .unwrap()
            .ancestors()
            .last()
            .unwrap()
            .to_path_buf();
        let home = resolved_home().unwrap();
        let elsewhere = PathBuf::from(if cfg!(windows) { r"Q:\" } else { "/elsewhere" });
        let listed = choices(home.clone(), vec![root.clone(), elsewhere.clone()]);
        assert_eq!(
            listed,
            [
                Choice {
                    path: home,
                    reaches: HOME_REACHES
                },
                Choice {
                    path: root,
                    reaches: DRIVE_WITH_HOME_REACHES
                },
                Choice {
                    path: elsewhere,
                    reaches: DRIVE_REACHES
                },
            ]
        );
        // The drives offered, each a root: C:\ on Windows (where a network drive isn't one),
        // `/` elsewhere.
        let drives = local_drives();
        let first = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(drives.contains(&PathBuf::from(first)), "{drives:?}");
        assert!(drives.iter().all(|drive| drive.parent().is_none()));
    }

    #[test]
    fn an_answer_is_numbers_and_folders_or_enter_for_the_default() {
        let (_dir, [a, b, spaced]) = folders();
        let choices = [
            Choice {
                path: a.clone(),
                reaches: HOME_REACHES,
            },
            Choice {
                path: b.clone(),
                reaches: DRIVE_REACHES,
            },
        ];
        let answer = |text: &str| parse_answer(text, &choices, std::slice::from_ref(&a));
        assert_eq!(answer("2"), Ok(vec![b.clone()]));
        assert_eq!(answer(" 2  1\n"), Ok(vec![b.clone(), a.clone()]));
        // A typed folder, a quoted one with a space, and the same folder twice.
        let typed = format!("1 \"{}\" {} 1", text(&spaced), text(&b));
        assert_eq!(
            answer(&typed),
            Ok(vec![a.clone(), spaced.clone(), b.clone()])
        );
        // Enter alone: the default.
        assert_eq!(answer("\n"), Ok(vec![a.clone()]));
        for (bad, says) in [
            ("0", "isn't on the list"),
            ("3", "isn't on the list, which goes 1 to 2"),
            ("1 nope", "not an absolute path"),
            ("\"unclosed", "quote isn't closed"),
        ] {
            let err = answer(bad).unwrap_err();
            assert!(err.contains(says), "{bad}: {err}");
        }
        let missing = format!("{}/nope", text(&a));
        assert!(answer(&missing).unwrap_err().contains("does not exist"));
    }

    #[test]
    fn unsharing_is_all_or_none() {
        let (dir, [a, b, spaced]) = folders();
        let roots = vec![a.clone(), b.clone(), spaced.clone()];
        assert_eq!(
            remove_shares(&roots, &[text(&a), text(&spaced)]),
            Ok(vec![b.clone()])
        );
        // A folder removed since it was shared is matched as typed.
        std::fs::remove_dir(&b).unwrap();
        assert_eq!(
            remove_shares(&roots, &[text(&b)]),
            Ok(vec![a.clone(), spaced.clone()])
        );
        // One that isn't shared, or the same one twice, changes nothing.
        let other = dir.path().to_str().unwrap();
        for given in [[text(&a), other], [text(&a), text(&a)]] {
            let err = remove_shares(&roots, &given).unwrap_err();
            assert!(err.contains("nothing was unshared"), "{err}");
        }
    }
}
