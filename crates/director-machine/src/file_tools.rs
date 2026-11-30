//! The file tools: a call parsed from the model's arguments (`FileTool::parse`), and what each
//! does once `fs_scope` has allowed its path. Each runs on a blocking thread and reads no more of
//! the disk than its output can show.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::bytes::Regex;
use serde::Deserialize;

use crate::fs_scope::{self, ScopedPath};
use crate::{MAX_OUTPUT_CHARS, Outcome};

/// A file tool call, checked when parsed: the server parses it to decide how to handle it, and
/// the machine parses it again before running it.
#[derive(Debug, Clone, PartialEq)]
pub enum FileTool {
    ListDir {
        path: String,
    },
    /// `offset` is 1-based; both are checked by `parse`.
    ReadFile {
        path: String,
        offset: usize,
        limit: usize,
    },
    /// `path` is "." (the first folder) when the model gave none.
    Search {
        path: String,
        pattern: Pattern,
        glob: Option<String>,
    },
    WriteFile {
        path: String,
        content: String,
    },
    /// `old_text` is not empty and differs from `new_text` (`parse` checks).
    EditFile {
        path: String,
        old_text: String,
        new_text: String,
        replace_all: bool,
    },
}

/// A `search` pattern, compiled when the call is parsed. Two are equal when their source is.
#[derive(Debug, Clone)]
pub struct Pattern(Regex);

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

impl Pattern {
    /// `source` compiled, in Rust regex syntax: not empty, at most `MAX_PATTERN_CHARS`. The
    /// error is a message for the model.
    pub fn parse(source: &str) -> Result<Pattern, String> {
        if source.is_empty() {
            return Err("the pattern is empty".to_owned());
        }
        if source.chars().count() > MAX_PATTERN_CHARS {
            return Err(format!(
                "the pattern is longer than {MAX_PATTERN_CHARS} characters"
            ));
        }
        // The crate's default size limit bounds what compiling it can take.
        let regex = Regex::new(source).map_err(|err| format!("invalid pattern: {err}"))?;
        Ok(Pattern(regex))
    }

    pub fn regex(&self) -> &Regex {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathArguments {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArguments {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
}

/// Longest `search` pattern, in characters.
const MAX_PATTERN_CHARS: usize = 1_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFileArguments {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFileArguments {
    path: String,
    old_text: String,
    new_text: String,
    #[serde(default)]
    replace_all: bool,
}

impl FileTool {
    /// Parses a call to the tool `name` as the model wrote it; `Ok(None)` when `name` isn't a
    /// file tool. The error is a message for the model.
    pub fn parse(name: &str, arguments: &str) -> Result<Option<FileTool>, String> {
        let invalid = |err: serde_json::Error| format!("invalid arguments for {name}: {err}");
        let tool = match name {
            "list_dir" => {
                let args: PathArguments = serde_json::from_str(arguments).map_err(invalid)?;
                FileTool::ListDir { path: args.path }
            }
            "read_file" => {
                let args: ReadFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                let offset = args.offset.unwrap_or(1);
                let limit = args.limit.unwrap_or(MAX_LINES);
                if offset == 0 {
                    return Err("offset counts from 1".to_owned());
                }
                if limit == 0 || limit > MAX_LINES {
                    return Err(format!("limit must be 1 to {MAX_LINES}"));
                }
                FileTool::ReadFile {
                    path: args.path,
                    offset,
                    limit,
                }
            }
            "search" => {
                let args: SearchArguments = serde_json::from_str(arguments).map_err(invalid)?;
                FileTool::Search {
                    path: args.path.unwrap_or_else(|| ".".to_owned()),
                    pattern: Pattern::parse(&args.pattern)?,
                    glob: args.glob,
                }
            }
            "write_file" => {
                let args: WriteFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                FileTool::WriteFile {
                    path: args.path,
                    content: args.content,
                }
            }
            "edit_file" => {
                let args: EditFileArguments = serde_json::from_str(arguments).map_err(invalid)?;
                if args.old_text.is_empty() {
                    return Err(
                        "old_text is empty; to write a whole file, use write_file".to_owned()
                    );
                }
                if args.old_text == args.new_text {
                    return Err(
                        "old_text and new_text are the same: nothing would change".to_owned()
                    );
                }
                FileTool::EditFile {
                    path: args.path,
                    old_text: args.old_text,
                    new_text: args.new_text,
                    replace_all: args.replace_all,
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(tool))
    }

    /// The path as the model gave it.
    pub(crate) fn path(&self) -> &str {
        match self {
            FileTool::ListDir { path }
            | FileTool::ReadFile { path, .. }
            | FileTool::Search { path, .. }
            | FileTool::WriteFile { path, .. }
            | FileTool::EditFile { path, .. } => path,
        }
    }

    /// Whether it changes the disk: its path then goes through `fs_scope::resolve_for_writing`,
    /// and the server marks it running while it runs, since after a crash or a lost answer it
    /// may or may not have run.
    pub fn writes(&self) -> bool {
        match self {
            FileTool::ListDir { .. } | FileTool::ReadFile { .. } | FileTool::Search { .. } => false,
            FileTool::WriteFile { .. } | FileTool::EditFile { .. } => true,
        }
    }

    /// Runs the tool on `path`, which `fs_scope` allowed; `data_dir` is the serving program's,
    /// resolved, which a tool that walks directories skips. Blocks.
    pub(crate) fn run(&self, path: &ScopedPath, data_dir: &Path) -> Outcome {
        match self {
            FileTool::ListDir { .. } => list_dir(path.path()),
            FileTool::ReadFile { offset, limit, .. } => read_file(path.path(), *offset, *limit),
            FileTool::Search { pattern, glob, .. } => {
                search(path.path(), &pattern.0, glob.as_deref(), data_dir)
            }
            FileTool::WriteFile { content, .. } => write_file(path.path(), content),
            FileTool::EditFile {
                old_text,
                new_text,
                replace_all,
                ..
            } => edit_file(path.path(), old_text, new_text, *replace_all),
        }
    }
}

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

/// Opens the file at `path` to read, if it is a regular one; otherwise why not, ending with
/// `directory` for a directory. On Unix it opens without waiting (`O_NONBLOCK`, which a regular
/// file ignores) and then checks what it opened, so a named pipe, whose open and reads may wait
/// for good, is refused even if swapped in after a check.
pub(crate) fn open_regular(path: &Path, directory: &str) -> io::Result<Result<File, String>> {
    if fs::metadata(path)?.is_dir() {
        return Ok(Err(format!(
            "{} is a directory; {directory}",
            path.display()
        )));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(Err(format!(
            "{} is not a regular file (a pipe, socket or device), which the file tools don't open",
            path.display()
        )));
    }
    Ok(Ok(file))
}

fn read_lines(path: &Path, offset: usize, limit: usize) -> io::Result<Result<String, String>> {
    let file = match open_regular(path, "list it with list_dir")? {
        Ok(file) => file,
        Err(why) => return Ok(Err(why)),
    };
    let mut reader = BufReader::with_capacity(SNIFF_BYTES, file);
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

/// Largest file `edit_file` changes, in bytes: it holds the file in memory twice.
const MAX_EDITED_BYTES: u64 = 16 << 20;

/// `write_file`: makes `content` the whole of the file at `path`, creating any missing parent
/// directories, or replacing the file crash-safely (`replace_file`), keeping its permissions.
/// A directory at `path` is an error.
pub fn write_file(path: &Path, content: &str) -> Outcome {
    let existing = match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => {
            return Outcome::error(format!(
                "{} is a directory; write_file writes a file",
                path.display()
            ));
        }
        Ok(meta) => Some(meta.permissions()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Outcome::error(format!("{}: {err}", path.display())),
    };
    let parent = path.parent().expect("a resolved file path has a parent");
    let written = fs::create_dir_all(parent)
        .and_then(|()| replace_file(path, content.as_bytes(), existing.clone()));
    if let Err(err) = written {
        return Outcome::error(format!("{}: {err}", path.display()));
    }
    let lines = content.lines().count();
    Outcome::ok(format!(
        "{} {} ({lines} {}, {} bytes)",
        if existing.is_some() {
            "replaced"
        } else {
            "created"
        },
        path.display(),
        if lines == 1 { "line" } else { "lines" },
        content.len()
    ))
}

/// `edit_file`: replaces `old` with `new` in the text file at `path`, once (it must occur
/// exactly once) or, with `replace_all`, everywhere (at least once). The file is replaced
/// crash-safely, keeping its permissions, a UTF-8 byte-order mark, and CRLF line endings: when
/// every line of the file ends in CRLF, `old` and `new` match and land with CRLF whichever
/// ending they were written with. `old` must not be empty or equal `new` (`Tool::parse` checks).
pub fn edit_file(path: &Path, old: &str, new: &str, replace_all: bool) -> Outcome {
    match edit(path, old, new, replace_all) {
        Ok(Ok(done)) => Outcome::ok(done),
        Ok(Err(why)) => Outcome::error(why),
        Err(err) => Outcome::error(format!("{}: {err}", path.display())),
    }
}

fn edit(
    path: &Path,
    old: &str,
    new: &str,
    replace_all: bool,
) -> io::Result<Result<String, String>> {
    let shown = path.display();
    let mut file = match open_regular(path, "edit_file edits a file")? {
        Ok(file) => file,
        Err(why) => return Ok(Err(why)),
    };
    let meta = file.metadata()?;
    if meta.len() > MAX_EDITED_BYTES {
        return Ok(Err(format!(
            "{shown} is over {} MB, too big for edit_file; write_file replaces a file whole",
            MAX_EDITED_BYTES >> 20
        )));
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    // Closed before replace_file renames over it: Windows won't replace a file still open.
    drop(file);
    if bytes[..bytes.len().min(SNIFF_BYTES)].contains(&0) {
        return Ok(Err(format!(
            "{shown} looks binary (it has NUL bytes); edit_file edits text"
        )));
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(Err(format!(
            "{shown} isn't UTF-8 text, which edit_file needs"
        )));
    };
    let shown = shown.to_string();
    let (edited, replaced) = match replace_text(&text, (old, new, replace_all), ("file", &shown)) {
        Ok(done) => done,
        Err(why) => return Ok(Err(why)),
    };
    replace_file(path, edited.as_bytes(), Some(meta.permissions()))?;
    Ok(Ok(format!("edited {shown}: {replaced}")))
}

/// `text` with `old` replaced by `new`, once or (`replace_all`) everywhere, and what was
/// replaced ("replaced 1 occurrence, at line 3"), as `edit_file` does it: a leading byte order
/// mark stays, and when all of the text's lines end in CRLF, `old` and `new` match and land as
/// CRLF too. The error, for the model, names the `noun` ("file", "page") called `shown`.
pub fn replace_text(
    text: &str,
    (old, new, replace_all): (&str, &str, bool),
    (noun, shown): (&str, &str),
) -> Result<(String, String), String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text),
    };
    let crlf = body.contains("\r\n") && body.matches("\r\n").count() == body.matches('\n').count();
    let lf = |s: &str| {
        if crlf {
            s.replace("\r\n", "\n")
        } else {
            s.to_owned()
        }
    };
    let (body, old, new) = (lf(body), lf(old), lf(new));

    let count = body.matches(old.as_str()).count();
    if count == 0 {
        return Err(format!(
            "old_text isn't in {shown}; read the {noun} again and copy the text exactly, with \
             its whitespace and indentation"
        ));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_text is in {shown} {count} times; give more of the text around it so it \
             matches once, or set replace_all"
        ));
    }
    let first = body.find(old.as_str()).expect("counted above");
    let line = body[..first].matches('\n').count() + 1;
    let edited = if replace_all {
        body.replace(old.as_str(), &new)
    } else {
        body.replacen(old.as_str(), &new, 1)
    };
    let edited = if crlf {
        edited.replace('\n', "\r\n")
    } else {
        edited
    };
    let replaced = if count == 1 {
        format!("replaced 1 occurrence, at line {line}")
    } else {
        format!("replaced {count} occurrences, the first at line {line}")
    };
    Ok((format!("{bom}{edited}"), replaced))
}

/// Makes `bytes` the content of the file at `path` so that a crash leaves either the old file
/// or the new one, never a mix: a temp file beside it is written, given `permissions` (the old
/// file's, if any; Unix only), flushed to disk, then renamed over it durably. On failure the
/// temp file is removed, and the error says if that failed too. The temp file's name is
/// `.<name>.<16 hex>.director-tmp`. `path` must have a parent and a name.
pub fn replace_file(
    path: &Path,
    bytes: &[u8],
    permissions: Option<fs::Permissions>,
) -> io::Result<()> {
    let dir = path.parent().expect("a resolved file path has a parent");
    let name = path.file_name().expect("a resolved file path has a name");
    let mut tag = [0u8; 8];
    getrandom::fill(&mut tag).map_err(|err| io::Error::other(err.to_string()))?;
    let temp = dir.join(format!(
        ".{}.{:016x}.director-tmp",
        name.to_string_lossy(),
        u64::from_le_bytes(tag)
    ));
    // Windows's one permission, read-only, is one the rename would refuse: say so plainly.
    #[cfg(windows)]
    if permissions.as_ref().is_some_and(fs::Permissions::readonly) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        #[cfg(unix)]
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        rename_durably(&temp, path)
    })();
    written.map_err(|err| match fs::remove_file(&temp) {
        Ok(()) => err,
        Err(left) if left.kind() == io::ErrorKind::NotFound => err,
        Err(left) => io::Error::new(
            err.kind(),
            format!(
                "{err} (and the temp file {} is left: {left})",
                temp.display()
            ),
        ),
    })
}

/// Renames `from` over `to` and returns once the rename is on disk: on Windows with
/// `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`, elsewhere by syncing the
/// directory after `rename`. `update` swaps the program's own file with it too.
#[cfg(windows)]
pub(crate) fn rename_durably(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    // Both paths are resolved drive paths; the `\\?\` form lifts the 260-character limit.
    let wide = |path: &Path| -> Vec<u16> {
        let verbatim = path
            .as_os_str()
            .encode_wide()
            .take(2)
            .eq("\\\\".encode_utf16());
        let prefix: &OsStr = if verbatim {
            "".as_ref()
        } else {
            r"\\?\".as_ref()
        };
        prefix
            .encode_wide()
            .chain(path.as_os_str().encode_wide())
            .chain([0])
            .collect()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated UTF-16 strings that outlive the call, which only reads them.
    let moved = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) fn rename_durably(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    File::open(to.parent().expect("a resolved file path has a parent"))?.sync_all()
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
    fn file_tool_arguments_are_checked_and_defaulted() {
        assert_eq!(
            FileTool::parse("read_file", r#"{"path":"a.txt"}"#),
            Ok(Some(FileTool::ReadFile {
                path: "a.txt".into(),
                offset: 1,
                limit: MAX_LINES
            }))
        );
        assert_eq!(
            FileTool::parse("list_dir", r#"{"path":"."}"#),
            Ok(Some(FileTool::ListDir { path: ".".into() }))
        );
        for bad in [
            r#"{"path":"a","offset":0}"#,
            r#"{"path":"a","limit":0}"#,
            r#"{"path":"a","limit":2001}"#,
            r#"{"path":"a","offset":-1}"#,
            r#"{"offset":1}"#,
            r#"{"path":"a","extra":1}"#,
        ] {
            assert!(FileTool::parse("read_file", bad).is_err(), "{bad}");
        }
        assert_eq!(FileTool::parse("calculate", "{}"), Ok(None));
    }

    #[test]
    fn writing_tools_are_checked_when_parsed_and_say_they_write() {
        let write = FileTool::parse("write_file", r#"{"path":"a.txt","content":"hi\n"}"#)
            .unwrap()
            .unwrap();
        assert_eq!(
            write,
            FileTool::WriteFile {
                path: "a.txt".into(),
                content: "hi\n".into()
            }
        );
        let edit = FileTool::parse(
            "edit_file",
            r#"{"path":"a.txt","old_text":"hi","new_text":"bye"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            edit,
            FileTool::EditFile {
                path: "a.txt".into(),
                old_text: "hi".into(),
                new_text: "bye".into(),
                replace_all: false
            }
        );
        for file in [write, edit] {
            assert!(file.writes());
        }
        let read = FileTool::parse("read_file", r#"{"path":"a"}"#)
            .unwrap()
            .unwrap();
        assert!(!read.writes());

        for (name, arguments, expected) in [
            ("write_file", r#"{"path":"a"}"#, "missing field"),
            (
                "edit_file",
                r#"{"path":"a","old_text":"","new_text":"x"}"#,
                "old_text is empty",
            ),
            (
                "edit_file",
                r#"{"path":"a","old_text":"x","new_text":"x"}"#,
                "the same",
            ),
            (
                "edit_file",
                r#"{"path":"a","old_text":"x","new_text":"y","all":true}"#,
                "unknown field",
            ),
        ] {
            let err = FileTool::parse(name, arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

    #[test]
    fn a_search_pattern_is_compiled_when_parsed_and_the_path_defaults_to_the_first_folder() {
        let Ok(Some(FileTool::Search {
            path,
            pattern,
            glob,
        })) = FileTool::parse("search", r#"{"pattern":"fn \\w+"}"#)
        else {
            panic!("search parses");
        };
        assert_eq!((path.as_str(), glob), (".", None));
        assert!(pattern.0.is_match(b"pub fn run("));
        assert_eq!(
            FileTool::parse("search", r#"{"pattern":"x","path":"src","glob":"*.rs"}"#).unwrap(),
            FileTool::parse("search", r#"{"glob":"*.rs","path":"src","pattern":"x"}"#).unwrap()
        );
        let long = serde_json::json!({ "pattern": "a".repeat(MAX_PATTERN_CHARS + 1) }).to_string();
        for (arguments, expected) in [
            (r#"{"pattern":"("}"#, "invalid pattern"),
            (r#"{"pattern":""}"#, "the pattern is empty"),
            (r#"{"path":"."}"#, "missing field"),
            (r#"{"pattern":"x","regex":true}"#, "unknown field"),
            (long.as_str(), "longer than 1000"),
        ] {
            let err = FileTool::parse("search", arguments).unwrap_err();
            assert!(err.contains(expected), "{arguments}: {err}");
        }
    }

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

    /// A named pipe is refused before it is opened, by every tool that reads: opening one for
    /// reading waits for a writer, and reading it waits for an end, either of which may never
    /// come.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_rather_than_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (done, answers) = std::sync::mpsc::channel();
        let path = pipe.clone();
        std::thread::spawn(move || {
            let _ = done.send(read_file(&path, 1, MAX_LINES));
            let _ = done.send(edit_file(&path, "a", "b", false));
        });
        for _ in 0..2 {
            let out = answers
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("answered, not waiting on the pipe");
            assert!(out.is_error, "{}", out.output);
            assert!(out.output.contains("not a regular file"), "{}", out.output);
        }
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

    /// The names in `dir`, sorted: a replaced file must leave no temp file behind.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn write_file_creates_with_parents_or_replaces_and_leaves_no_temp_file() {
        let (_dir, root) = tree(&[("old.txt", b"old\n")]);
        let new = root.join("a").join("b").join("new.txt");
        let out = write_file(&new, "one\ntwo\n");
        assert!(!out.is_error, "{}", out.output);
        assert_eq!(
            out.output,
            format!("created {} (2 lines, 8 bytes)", new.display())
        );
        assert_eq!(fs::read_to_string(&new).unwrap(), "one\ntwo\n");

        let old = root.join("old.txt");
        let out = write_file(&old, "é");
        assert_eq!(
            out.output,
            format!("replaced {} (1 line, 2 bytes)", old.display())
        );
        assert_eq!(fs::read_to_string(&old).unwrap(), "é");
        assert!(write_file(&old, "").output.contains("(0 lines, 0 bytes)"));
        assert_eq!(names_in(&root), ["a", "old.txt"]);

        let out = write_file(&root.join("a"), "x");
        assert!(
            out.is_error && out.output.contains("is a directory"),
            "{}",
            out.output
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root) = tree(&[("run.sh", b"echo old\n")]);
        let script = root.join("run.sh");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!write_file(&script, "echo new\n").is_error);
        assert!(!edit_file(&script, "new", "newer", false).is_error);
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_read_only_or_locked_file_is_left_as_it_was() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_dir, root) = tree(&[("readonly.txt", b"old\n"), ("locked.txt", b"old\n")]);
        let readonly = root.join("readonly.txt");
        let writable = fs::metadata(&readonly).unwrap().permissions();
        let mut permissions = writable.clone();
        permissions.set_readonly(true);
        fs::set_permissions(&readonly, permissions).unwrap();
        let out = write_file(&readonly, "new\n");
        assert!(
            out.is_error && out.output.ends_with("the file is read-only"),
            "{}",
            out.output
        );
        assert_eq!(fs::read_to_string(&readonly).unwrap(), "old\n");
        fs::set_permissions(&readonly, writable).unwrap();

        // Held open sharing only reads (FILE_SHARE_READ, 1), the file reads but the rename over
        // it fails, and the temp file goes.
        let locked = root.join("locked.txt");
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&locked)
            .unwrap();
        let out = edit_file(&locked, "old", "new", false);
        assert!(out.is_error, "{}", out.output);
        drop(held);
        assert_eq!(fs::read_to_string(&locked).unwrap(), "old\n");
        assert_eq!(names_in(&root), ["locked.txt", "readonly.txt"]);
    }

    #[test]
    fn edit_file_replaces_exact_text_once_or_everywhere_and_says_where() {
        let (_dir, root) = tree(&[("f.rs", b"fn a() {}\nfn b() {}\n\nfn a2() {}\n")]);
        let f = root.join("f.rs");
        let read = || fs::read_to_string(&f).unwrap();

        let out = edit_file(&f, "fn b() {}", "fn b() { todo!() }", false);
        assert_eq!(
            out.output,
            format!("edited {}: replaced 1 occurrence, at line 2", f.display())
        );
        assert_eq!(read(), "fn a() {}\nfn b() { todo!() }\n\nfn a2() {}\n");

        let out = edit_file(&f, "fn a", "fn x", false);
        assert!(
            out.is_error && out.output.contains("2 times"),
            "{}",
            out.output
        );
        let out = edit_file(&f, "fn a", "fn x", true);
        assert_eq!(
            out.output,
            format!(
                "edited {}: replaced 2 occurrences, the first at line 1",
                f.display()
            )
        );
        assert_eq!(read(), "fn x() {}\nfn b() { todo!() }\n\nfn x2() {}\n");

        let out = edit_file(&f, "fn  b", "fn c", false);
        assert!(
            out.is_error && out.output.contains("isn't in"),
            "{}",
            out.output
        );
        let out = edit_file(&f, "fn zz", "fn c", true);
        assert!(
            out.is_error && out.output.contains("isn't in"),
            "{}",
            out.output
        );
        assert_eq!(names_in(&root), ["f.rs"]);
    }

    #[test]
    fn edit_file_keeps_crlf_endings_and_a_byte_order_mark() {
        let (_dir, root) = tree(&[
            ("crlf.txt", b"\xef\xbb\xbfone\r\ntwo\r\nthree\r\n"),
            ("mixed.txt", b"one\r\ntwo\nthree\n"),
        ]);
        let crlf = root.join("crlf.txt");
        // Written with LF, as models do; it matches and lands as CRLF.
        let out = edit_file(&crlf, "one\ntwo\n", "one\n1.5\ntwo\n", false);
        assert!(!out.is_error, "{}", out.output);
        assert_eq!(
            fs::read(&crlf).unwrap(),
            b"\xef\xbb\xbfone\r\n1.5\r\ntwo\r\nthree\r\n"
        );
        // Written with CRLF works too.
        assert!(!edit_file(&crlf, "1.5\r\n", "", false).is_error);
        assert_eq!(
            fs::read(&crlf).unwrap(),
            b"\xef\xbb\xbfone\r\ntwo\r\nthree\r\n"
        );

        // Mixed endings are matched exactly as given, and the rest is left alone.
        let mixed = root.join("mixed.txt");
        assert!(
            edit_file(&mixed, "one\ntwo", "x", false)
                .output
                .contains("isn't in")
        );
        assert!(!edit_file(&mixed, "two\nthree", "2\n3", false).is_error);
        assert_eq!(fs::read(&mixed).unwrap(), b"one\r\n2\n3\n");
    }

    #[test]
    fn edit_file_refuses_what_isnt_a_text_file() {
        let (_dir, root) = tree(&[("b.bin", b"x\x00y"), ("latin1.txt", b"caf\xe9\n")]);
        let out = edit_file(&root.join("b.bin"), "x", "z", false);
        assert!(
            out.is_error && out.output.contains("binary"),
            "{}",
            out.output
        );
        let out = edit_file(&root.join("latin1.txt"), "caf", "cafe", false);
        assert!(
            out.is_error && out.output.contains("isn't UTF-8"),
            "{}",
            out.output
        );
        let out = edit_file(&root, "x", "z", false);
        assert!(
            out.is_error && out.output.contains("is a directory"),
            "{}",
            out.output
        );
        let out = edit_file(&root.join("missing.txt"), "x", "z", false);
        assert!(out.is_error, "{}", out.output);
        assert_eq!(fs::read(root.join("latin1.txt")).unwrap(), b"caf\xe9\n");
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
