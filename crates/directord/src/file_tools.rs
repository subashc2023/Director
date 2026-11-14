//! What the file tools do once `fs_scope` has allowed their path. Each runs on a blocking thread
//! and reads no more of the disk than its output can show.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::bytes::Regex;

use crate::fs_scope;
use crate::tools::{MAX_OUTPUT_CHARS, Outcome};

/// Most entries `list_dir` shows; it says how many it left out.
pub const MAX_ENTRIES: usize = 1_000;
/// Most lines one `read_file` shows, and its default.
pub const MAX_LINES: usize = 2_000;
/// Longest line `read_file` shows, in bytes; the rest of a longer line is left out, with a note.
const MAX_LINE_BYTES: usize = 4_000;
/// How much of a file is checked for NUL bytes, which mark it binary.
const SNIFF_BYTES: usize = 8_192;
/// Room kept under `MAX_OUTPUT_CHARS` for `read_file`'s closing note.
const NOTE_CHARS: usize = 200;

/// `list_dir`: the directory's entries sorted by name, one a line: `d name/`, `f name size` (in
/// bytes), or `l name` for a link, which it doesn't follow.
pub fn list_dir(path: &Path) -> Outcome {
    if !path.is_dir() {
        return Outcome::error(format!(
            "{} is not a directory; read a file with read_file",
            path.display()
        ));
    }
    let listed = fs::read_dir(path).and_then(|entries| {
        entries
            .map(|entry| {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let kind = entry.file_type()?;
                let line = if kind.is_symlink() {
                    format!("l {name}")
                } else if kind.is_dir() {
                    format!("d {name}/")
                } else {
                    format!("f {name} {}", entry.metadata()?.len())
                };
                Ok((name, line))
            })
            .collect::<io::Result<Vec<_>>>()
    });
    let mut entries = match listed {
        Ok(entries) => entries,
        Err(err) => return Outcome::error(format!("{}: {err}", path.display())),
    };
    entries.sort();
    let total = entries.len();
    let mut out = format!("{} ({total} entries)\n", path.display());
    for (_, line) in entries.iter().take(MAX_ENTRIES) {
        out.push_str(line);
        out.push('\n');
    }
    if total > MAX_ENTRIES {
        out.push_str(&format!("[{MAX_ENTRIES} of {total} entries shown]\n"));
    }
    Outcome::ok(out)
}

/// `read_file`: up to `limit` lines from line `offset` (1-based), each numbered. It stops early
/// when the output would pass `MAX_OUTPUT_CHARS`, and then says where to continue.
pub fn read_file(path: &Path, offset: usize, limit: usize) -> Outcome {
    match read_lines(path, offset, limit) {
        Ok(Ok(text)) => Outcome::ok(text),
        Ok(Err(why)) => Outcome::error(why),
        Err(err) => Outcome::error(format!("{}: {err}", path.display())),
    }
}

fn read_lines(path: &Path, offset: usize, limit: usize) -> io::Result<Result<String, String>> {
    if path.is_dir() {
        return Ok(Err(format!(
            "{} is a directory; list it with list_dir",
            path.display()
        )));
    }
    let mut reader = BufReader::with_capacity(SNIFF_BYTES, File::open(path)?);
    if reader.fill_buf()?.contains(&0) {
        return Ok(Err(format!(
            "{} looks binary (it has NUL bytes); read_file shows text only",
            path.display()
        )));
    }
    for skipped in 1..offset {
        if reader.skip_until(b'\n')? == 0 {
            return Ok(Err(format!(
                "offset {offset} is past the end: the file has {} lines",
                skipped - 1
            )));
        }
    }

    let mut out = String::new();
    let mut chars = 0;
    let mut number = offset;
    let mut line = Vec::new();
    loop {
        let more = !reader.fill_buf()?.is_empty();
        if !more {
            break;
        }
        if number - offset == limit {
            out.push_str(&continue_note(offset, number));
            break;
        }
        line.clear();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES as u64)
            .read_until(b'\n', &mut line)?;
        let cut = line.last() != Some(&b'\n') && read == MAX_LINE_BYTES;
        if cut {
            reader.skip_until(b'\n')?;
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        let shown = format!(
            "{number:>6}\t{}{}\n",
            String::from_utf8_lossy(&line),
            if cut {
                " [rest of the line left out]"
            } else {
                ""
            }
        );
        let shown_chars = shown.chars().count();
        if number > offset && chars + shown_chars > MAX_OUTPUT_CHARS - NOTE_CHARS {
            out.push_str(&continue_note(offset, number));
            break;
        }
        chars += shown_chars;
        out.push_str(&shown);
        number += 1;
    }
    if out.is_empty() {
        out = format!("{} is empty", path.display());
    }
    Ok(Ok(out))
}

/// The note after lines `offset` to `next - 1` when the file goes on.
fn continue_note(offset: usize, next: usize) -> String {
    format!(
        "[lines {offset} to {} shown; the file goes on: read again with offset {next}]\n",
        next - 1
    )
}

/// Most matching lines one `search` shows.
pub const MAX_MATCHES: usize = 200;
/// Files `search` skips as too big, in bytes: past this they are mostly generated or data.
const MAX_SEARCHED_FILE_BYTES: u64 = 4 << 20;
/// Bytes one `search` reads before it stops. A tool call can't be stopped, so it must end soon:
/// this is about a second of reading.
const MAX_SEARCHED_BYTES: u64 = 256 << 20;
/// Longest matching line `search` shows, in characters.
const MAX_MATCH_CHARS: usize = 300;
/// Room kept under `MAX_OUTPUT_CHARS` for `search`'s first line and closing notes.
const SEARCH_NOTES_CHARS: usize = 1_000;

/// What one `search` found so far.
#[derive(Default)]
struct Found {
    out: String,
    chars: usize,
    matches: usize,
    files_matched: usize,
    files_searched: usize,
    binary: usize,
    too_big: usize,
    protected: usize,
    unreadable: usize,
    /// Why the search ended before the walk did.
    stopped: Option<String>,
}

/// `search`: the lines that match `pattern` in the file `root`, or in every file under the
/// directory `root`. Under a directory it skips what `.gitignore` and `.ignore` files ignore,
/// `.git`, the daemon's `data_dir`, links (never followed), binary files (NUL in the first 8 KB),
/// files over 4 MB, and names that usually hold secrets (`fs_scope::is_protected`), whose
/// content only `read_file` shows, after asking. Matches are grouped under each file's path, in
/// name order; it stops at `MAX_MATCHES`, before passing `MAX_OUTPUT_CHARS`, or after reading
/// `MAX_SEARCHED_BYTES`, and says so. No match is not an error.
pub fn search(root: &Path, pattern: &Regex, glob: Option<&str>, data_dir: &Path) -> Outcome {
    let mut walk = WalkBuilder::new(root);
    let data_dir = data_dir.to_path_buf();
    walk.hidden(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(move |entry| {
            entry.depth() == 0
                || !(entry.path().starts_with(&data_dir)
                    || entry.file_name() == ".git"
                        && entry.file_type().is_some_and(|kind| kind.is_dir()))
        });
    if let Some(glob) = glob {
        let mut only = OverrideBuilder::new(root);
        let built = only.add(glob).and_then(|only| only.build());
        match built {
            Ok(only) => {
                walk.overrides(only);
            }
            Err(err) => return Outcome::error(format!("invalid glob {glob:?}: {err}")),
        }
    }

    let mut found = Found::default();
    let mut scanned = 0u64;
    for entry in walk.build() {
        let Ok(entry) = entry else {
            found.unreadable += 1;
            continue;
        };
        // Links are entries too, but not files: they aren't followed.
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let inside = path.strip_prefix(root).unwrap_or(path);
        if entry.depth() > 0 && fs_scope::is_protected(inside) {
            found.protected += 1;
            continue;
        }
        let Ok(size) = entry.metadata().map(|meta| meta.len()) else {
            found.unreadable += 1;
            continue;
        };
        if size > MAX_SEARCHED_FILE_BYTES {
            found.too_big += 1;
            continue;
        }
        if scanned + size > MAX_SEARCHED_BYTES {
            found.stopped = Some(format!(
                "stopped after reading {} MB",
                MAX_SEARCHED_BYTES >> 20
            ));
            break;
        }
        scanned += size;
        match search_file(path, pattern, &mut found) {
            Ok(true) => found.files_searched += 1,
            Ok(false) => found.binary += 1,
            Err(_) => found.unreadable += 1,
        }
        if found.stopped.is_some() {
            break;
        }
    }
    Outcome::ok(search_report(root, found))
}

/// Adds `path`'s matching lines to `found`. False, adding nothing, when it looks binary.
fn search_file(path: &Path, pattern: &Regex, found: &mut Found) -> io::Result<bool> {
    let mut reader = BufReader::with_capacity(SNIFF_BYTES, File::open(path)?);
    if reader.fill_buf()?.contains(&0) {
        return Ok(false);
    }
    let mut line = Vec::new();
    let mut number = 0usize;
    let mut matched = false;
    while reader.read_until(b'\n', &mut line)? > 0 {
        number += 1;
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if pattern.is_match(&line) {
            let text = String::from_utf8_lossy(&line);
            let mut shown: String = text.chars().take(MAX_MATCH_CHARS).collect();
            if shown.len() < text.len() {
                shown.push_str(" [rest of the line left out]");
            }
            let heading = if matched {
                String::new()
            } else {
                let gap = if found.files_matched > 0 { "\n" } else { "" };
                format!("{gap}{}\n", path.display())
            };
            let add = format!("{heading}{number}: {shown}\n");
            let add_chars = add.chars().count();
            if found.chars + add_chars > MAX_OUTPUT_CHARS - SEARCH_NOTES_CHARS {
                found.stopped = Some(format!(
                    "stopped before passing {MAX_OUTPUT_CHARS} characters"
                ));
                return Ok(true);
            }
            if !matched {
                matched = true;
                found.files_matched += 1;
            }
            found.out.push_str(&add);
            found.chars += add_chars;
            found.matches += 1;
            if found.matches == MAX_MATCHES {
                found.stopped = Some(format!("stopped at {MAX_MATCHES} matches"));
                return Ok(true);
            }
        }
        line.clear();
    }
    Ok(true)
}

/// `search`'s output: a first line with the counts, the matches, then what wasn't searched and
/// why it stopped early, if it did.
fn search_report(root: &Path, found: Found) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let searched = plural(found.files_searched, "file", "files");
    let mut report = if found.matches == 0 {
        format!("{}: no matches; {searched} searched\n", root.display())
    } else {
        format!(
            "{}: {} in {}; {searched} searched\n",
            root.display(),
            plural(found.matches, "match", "matches"),
            plural(found.files_matched, "file", "files"),
        )
    };
    report.push_str(&found.out);
    let skipped: Vec<String> = [
        (found.binary, "binary file", "binary files"),
        (found.too_big, "file over 4 MB", "files over 4 MB"),
        (
            found.protected,
            "file whose name usually holds secrets (read_file reads it, after asking)",
            "files whose names usually hold secrets (read_file reads them, after asking)",
        ),
        (
            found.unreadable,
            "entry that couldn't be read",
            "entries that couldn't be read",
        ),
    ]
    .into_iter()
    .filter(|(n, _, _)| *n > 0)
    .map(|(n, one, many)| plural(n, one, many))
    .collect();
    if !skipped.is_empty() {
        report.push_str(&format!("[not searched: {}]\n", skipped.join(", ")));
    }
    if let Some(why) = found.stopped {
        report.push_str(&format!(
            "[{why}; there may be more: narrow the pattern, path or glob]\n"
        ));
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_is_sorted_says_what_each_entry_is_and_caps_its_length() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("b.txt"), "four").unwrap();
        fs::write(dir.path().join("a.md"), "").unwrap();
        let out = list_dir(dir.path());
        assert!(!out.is_error);
        let lines: Vec<&str> = out.output.lines().skip(1).collect();
        assert_eq!(lines, ["f a.md 0", "f b.txt 4", "d src/"]);
        assert!(out.output.lines().next().unwrap().ends_with("(3 entries)"));

        let many = tempfile::tempdir().unwrap();
        for i in 0..MAX_ENTRIES + 2 {
            fs::write(many.path().join(format!("{i:04}")), "").unwrap();
        }
        let out = list_dir(many.path());
        assert_eq!(out.output.lines().count(), 1 + MAX_ENTRIES + 1);
        assert!(out.output.ends_with("[1000 of 1002 entries shown]\n"));

        let file = list_dir(&dir.path().join("b.txt"));
        assert!(file.is_error && file.output.contains("not a directory"));
    }

    #[test]
    fn a_file_is_read_in_numbered_lines_from_an_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.txt");
        fs::write(&path, "one\r\ntwo\nthree\nfour").unwrap();
        assert_eq!(
            read_file(&path, 1, MAX_LINES).output,
            "     1\tone\n     2\ttwo\n     3\tthree\n     4\tfour\n"
        );
        assert_eq!(
            read_file(&path, 2, 2).output,
            "     2\ttwo\n     3\tthree\n[lines 2 to 3 shown; the file goes on: read again with offset 4]\n"
        );
        // Exactly to the end: no note.
        assert_eq!(
            read_file(&path, 3, 2).output,
            "     3\tthree\n     4\tfour\n"
        );
        let past = read_file(&path, 6, 1);
        assert!(past.is_error);
        assert_eq!(
            past.output,
            "offset 6 is past the end: the file has 4 lines"
        );

        fs::write(&path, "").unwrap();
        assert!(read_file(&path, 1, 1).output.ends_with("is empty"));
    }

    #[test]
    fn binary_files_directories_long_lines_and_long_files_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("b.bin");
        fs::write(&binary, b"PNG\x00\x01").unwrap();
        let out = read_file(&binary, 1, 1);
        assert!(out.is_error && out.output.contains("binary"));
        let out = read_file(dir.path(), 1, 1);
        assert!(out.is_error && out.output.contains("is a directory"));

        let long = dir.path().join("long.txt");
        fs::write(&long, format!("{}\nnext\n", "x".repeat(MAX_LINE_BYTES * 3))).unwrap();
        let lines: Vec<String> = read_file(&long, 1, 2)
            .output
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" [rest of the line left out]"));
        assert_eq!(lines[0].matches('x').count(), MAX_LINE_BYTES);
        assert_eq!(lines[1], "     2\tnext");

        // More lines than fit in the output: it stops and says where to go on.
        let wide = dir.path().join("wide.txt");
        let text: String = (0..1_000).map(|i| format!("{i:0>99}\n")).collect();
        fs::write(&wide, text).unwrap();
        let out = read_file(&wide, 1, MAX_LINES);
        assert!(!out.is_error);
        assert!(out.output.chars().count() <= MAX_OUTPUT_CHARS);
        let note = out.output.lines().last().unwrap();
        let next: usize = note
            .rsplit("offset ")
            .next()
            .unwrap()
            .trim_end_matches(']')
            .parse()
            .unwrap();
        assert!(next > 100 && next < 1_000, "{note}");
        assert_eq!(out.output.lines().count(), next);
    }

    /// A temp directory, resolved, with `files` (path, content) written under it.
    fn tree(files: &[(&str, &[u8])]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        for (rel, content) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        (dir, root)
    }

    fn pattern(source: &str) -> Regex {
        Regex::new(source).unwrap()
    }

    #[test]
    fn search_groups_matches_by_file_in_name_order_and_skips_what_it_should() {
        let big = format!("needle{}", "x".repeat(MAX_SEARCHED_FILE_BYTES as usize));
        let (_dir, root) = tree(&[
            ("b.rs", b"fn main() {}\nlet needle = 1;\r\n"),
            ("a/c.rs", b"needle\nno\nNEEDLE\nneedle again\n"),
            (".hidden/d.txt", b"needle\n"),
            (".gitignore", b"ignored/\n"),
            (".git/HEAD", b"needle\n"),
            ("ignored/e.rs", b"needle\n"),
            ("bin.dat", b"needle\x00\n"),
            (".env", b"needle=secret\n"),
            ("big.txt", big.as_bytes()),
            ("data/notes", b"needle\n"),
        ]);
        let out = search(&root, &pattern("needle"), None, &root.join("data"));
        assert!(!out.is_error);
        let r = root.display();
        assert_eq!(
            out.output,
            format!(
                "{r}: 4 matches in 3 files; 4 files searched\n\
                 {}\n1: needle\n\n\
                 {}\n1: needle\n4: needle again\n\n\
                 {}\n2: let needle = 1;\n\
                 [not searched: 1 binary file, 1 file over 4 MB, 1 file whose name usually holds \
                 secrets (read_file reads it, after asking)]\n",
                root.join(".hidden").join("d.txt").display(),
                root.join("a").join("c.rs").display(),
                root.join("b.rs").display(),
            )
        );
        let out = search(&root, &pattern("(?i)^needle$"), None, &root.join("data"));
        assert!(
            out.output
                .starts_with(&format!("{r}: 3 matches in 2 files;")),
            "{}",
            out.output
        );
    }

    #[test]
    fn search_takes_a_glob_or_a_file_and_says_when_nothing_matched() {
        let (_dir, root) = tree(&[
            ("src/lib.rs", b"needle\n"),
            ("src/app.ts", b"needle\n"),
            ("notes.md", b"needle\n"),
            (".env", b"needle\n"),
        ]);
        let data = root.join("data");
        let out = search(&root, &pattern("needle"), Some("*.rs"), &data);
        assert!(
            out.output.starts_with(&format!(
                "{}: 1 match in 1 file; 1 file searched\n",
                root.display()
            )),
            "{}",
            out.output
        );
        let out = search(&root, &pattern("needle"), Some("src/**/*.ts"), &data);
        assert!(
            out.output.contains("app.ts\n1: needle\n") && !out.output.contains("lib.rs"),
            "{}",
            out.output
        );

        // A file is searched even under a name that is protected below a directory: asking
        // about it is `fs_scope`'s job, before the search runs.
        let out = search(&root.join(".env"), &pattern("needle"), None, &data);
        assert!(out.output.contains("1 match in 1 file"), "{}", out.output);

        let out = search(&root, &pattern("haystack"), None, &data);
        assert!(!out.is_error);
        assert!(
            out.output.starts_with(&format!(
                "{}: no matches; 3 files searched\n",
                root.display()
            )),
            "{}",
            out.output
        );

        let out = search(&root, &pattern("needle"), Some("{"), &data);
        assert!(
            out.is_error && out.output.starts_with("invalid glob"),
            "{}",
            out.output
        );
    }

    #[test]
    fn search_never_follows_a_link() {
        let (_dir, root) = tree(&[
            ("inside/a.txt", b"no\n"),
            ("outside/secret.txt", b"needle\n"),
        ]);
        let link = root.join("inside").join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside"), &link).unwrap();
        #[cfg(windows)]
        {
            // A junction, which needs no privilege.
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(root.join("outside"))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");
        }
        let out = search(
            &root.join("inside"),
            &pattern("needle"),
            None,
            &root.join("data"),
        );
        assert!(
            out.output.contains("no matches; 1 file searched"),
            "{}",
            out.output
        );
    }

    #[test]
    fn search_stops_at_its_caps_and_says_so() {
        let many: String = (0..MAX_MATCHES + 50)
            .map(|i| format!("needle {i}\n"))
            .collect();
        let wide = format!("needle {}\n", "w".repeat(MAX_MATCH_CHARS * 2)).repeat(150);
        let (_dir, root) = tree(&[("many.txt", many.as_bytes()), ("wide.txt", wide.as_bytes())]);
        let data = root.join("data");

        let out = search(&root.join("many.txt"), &pattern("needle"), None, &data);
        assert_eq!(
            out.output
                .lines()
                .filter(|l| l.contains(": needle"))
                .count(),
            MAX_MATCHES
        );
        assert!(
            out.output.ends_with(
                "[stopped at 200 matches; there may be more: narrow the pattern, path or glob]\n"
            ),
            "{}",
            out.output
        );

        let out = search(&root.join("wide.txt"), &pattern("needle"), None, &data);
        assert!(out.output.chars().count() <= MAX_OUTPUT_CHARS);
        assert!(
            out.output
                .contains("[stopped before passing 20000 characters;"),
            "{}",
            out.output
        );
        let first = out.output.lines().nth(2).unwrap();
        assert_eq!(
            first,
            format!(
                "1: needle {} [rest of the line left out]",
                "w".repeat(MAX_MATCH_CHARS - 7)
            )
        );
    }
}
