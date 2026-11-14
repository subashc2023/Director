//! What the file tools do once `fs_scope` has allowed their path. Each runs on a blocking thread
//! and reads no more of the disk than its output can show.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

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
}
