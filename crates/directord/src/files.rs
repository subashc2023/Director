//! Files attached to user messages (`plans/chat-attachments.md`): which a user may send, how each
//! is checked, and the store that keeps their bytes on disk, once each, named by their SHA-256.
//!
//! A database row (`chat_files`, migration 62) holds a file's hash, size, kind and name; its bytes
//! are `<data dir>/files/<first 2 hex>/<64 hex>`, written before the row and never changed. A
//! crash between the two leaves a file no row names, which the next start removes (`sweep`).

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use ts_rs::TS;

use crate::chat_completions::Message;
use crate::compaction;

/// Largest image, in bytes, after the browser scales it (`plans/chat-attachments.md`, Limits).
pub const MAX_IMAGE_BYTES: usize = 5_000_000;
/// Largest PDF, in bytes. `chat_files.bytes`'s CHECK allows up to it.
pub const MAX_PDF_BYTES: usize = 20_000_000;
/// Largest text file, in bytes: about 64,000 tokens.
pub const MAX_TEXT_BYTES: usize = 256_000;
/// Most files one message holds, and most bytes together.
pub const MAX_FILES: usize = 10;
pub const MAX_MESSAGE_BYTES: usize = 25_000_000;
/// Longest name kept, in characters.
const MAX_NAME_CHARS: usize = 255;
/// The suffix of `replace_file`'s temp files.
const TEMP_SUFFIX: &str = ".director-tmp";

/// What a file is, from its bytes (`check`). Stored as its snake_case name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Pdf,
    /// UTF-8 text with no NUL byte, whatever its name says it is.
    Text,
}

impl FileKind {
    const ALL: [FileKind; 6] = [
        FileKind::Png,
        FileKind::Jpeg,
        FileKind::Gif,
        FileKind::Webp,
        FileKind::Pdf,
        FileKind::Text,
    ];

    /// Its MIME type.
    pub fn media_type(self) -> &'static str {
        match self {
            FileKind::Png => "image/png",
            FileKind::Jpeg => "image/jpeg",
            FileKind::Gif => "image/gif",
            FileKind::Webp => "image/webp",
            FileKind::Pdf => "application/pdf",
            FileKind::Text => "text/plain; charset=utf-8",
        }
    }

    pub fn is_image(self) -> bool {
        matches!(
            self,
            FileKind::Png | FileKind::Jpeg | FileKind::Gif | FileKind::Webp
        )
    }

    /// As `chat_files.kind` stores it.
    pub fn column(self) -> &'static str {
        match self {
            FileKind::Png => "png",
            FileKind::Jpeg => "jpeg",
            FileKind::Gif => "gif",
            FileKind::Webp => "webp",
            FileKind::Pdf => "pdf",
            FileKind::Text => "text",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            FileKind::Jpeg => "jpg",
            FileKind::Text => "txt",
            other => other.column(),
        }
    }

    /// The most bytes a file of this kind may have.
    fn limit(self) -> usize {
        match self {
            FileKind::Pdf => MAX_PDF_BYTES,
            FileKind::Text => MAX_TEXT_BYTES,
            _ => MAX_IMAGE_BYTES,
        }
    }

    /// The kind `bytes` are, by their magic bytes, or text; `None` for anything else.
    fn sniff(bytes: &[u8]) -> Option<FileKind> {
        let kind = match bytes {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => FileKind::Png,
            [0xff, 0xd8, 0xff, ..] => FileKind::Jpeg,
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => FileKind::Gif,
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => FileKind::Webp,
            [b'%', b'P', b'D', b'F', b'-', ..] => FileKind::Pdf,
            _ => {
                let text = std::str::from_utf8(bytes).ok()?;
                // An SVG is text, but a picture that can carry script: refused, as the plan says.
                if bytes.contains(&0) || is_svg(text) {
                    return None;
                }
                FileKind::Text
            }
        };
        Some(kind)
    }
}

impl ToSql for FileKind {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.column().into())
    }
}

impl FromSql for FileKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<FileKind> {
        let text = value.as_str()?;
        FileKind::ALL
            .into_iter()
            .find(|kind| kind.column() == text)
            .ok_or_else(|| FromSqlError::Other(format!("unknown file kind {text:?}").into()))
    }
}

/// Whether `text`'s root element is `<svg`, after any byte order mark, white space, XML
/// declaration, comments and doctype.
fn is_svg(text: &str) -> bool {
    let mut rest = text.trim_start_matches('\u{feff}');
    loop {
        rest = rest.trim_start();
        let skipped = [("<?", "?>"), ("<!--", "-->"), ("<!", ">")]
            .into_iter()
            .find_map(|(open, close)| {
                let after = rest.strip_prefix(open)?;
                Some(
                    after
                        .find(close)
                        .map_or("", |end| &after[end + close.len()..]),
                )
            });
        match skipped {
            Some(after) => rest = after,
            None => break,
        }
    }
    rest.get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("<svg"))
}

/// A file as the API takes it: `data` is standard base64, with no `data:` prefix.
#[derive(Deserialize, TS)]
#[ts(export)]
pub struct NewFile {
    pub name: String,
    pub data: String,
}

/// A file as the API shows it. `GET /api/sessions/:id/files/:id` has its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FileInfo {
    pub id: i64,
    pub name: String,
    pub kind: FileKind,
    pub bytes: u64,
}

/// `name` as a `Content-Disposition` header gives it: an ASCII `filename` with anything else as
/// `_`, for old clients, and the name itself as RFC 5987's `filename*`.
pub fn disposition_name(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| match c {
            ' ' | '!' | '#'..='[' | ']'..='~' => c,
            _ => '_',
        })
        .collect();
    let encoded: String = name
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'&'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~' => char::from(byte).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect();
    format!("filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// A file decoded and checked (`check`).
#[derive(Debug, PartialEq)]
pub struct Checked {
    pub name: String,
    pub kind: FileKind,
    pub bytes: Vec<u8>,
}

/// `file` decoded and checked: its kind from its bytes, within its kind's limit, and its name
/// cut to its last path part with control characters dropped, at most 255 characters. The error
/// names the file and says what's wrong in a few words.
pub fn check(file: NewFile) -> Result<Checked, String> {
    let NewFile { name, data } = file;
    let refused = |why: &str| format!("{}: {why}", clean_name(&name, "file"));
    // Decoded size is at most 3/4 of the base64: a file far over every limit isn't decoded.
    if data.len() / 4 * 3 > MAX_PDF_BYTES + 3 {
        return Err(refused("over 20 MB"));
    }
    let bytes = STANDARD
        .decode(data.as_bytes())
        .map_err(|_| refused("not base64"))?;
    if bytes.is_empty() {
        return Err(refused("empty"));
    }
    let kind = FileKind::sniff(&bytes).ok_or_else(|| refused("images, PDFs and text only"))?;
    if bytes.len() > kind.limit() {
        return Err(refused(match kind {
            FileKind::Pdf => "over 20 MB",
            FileKind::Text => "over 256 KB",
            _ => "over 5 MB",
        }));
    }
    let default = format!("file.{}", kind.extension());
    Ok(Checked {
        name: clean_name(&name, &default),
        kind,
        bytes,
    })
}

/// A message's files checked (`check`), at most `MAX_FILES` of them and `MAX_MESSAGE_BYTES`
/// together.
pub fn check_all(files: Vec<NewFile>) -> Result<Vec<Checked>, String> {
    if files.len() > MAX_FILES {
        return Err(format!("at most {MAX_FILES} files a message"));
    }
    let checked = files
        .into_iter()
        .map(check)
        .collect::<Result<Vec<_>, _>>()?;
    if checked.iter().map(|file| file.bytes.len()).sum::<usize>() > MAX_MESSAGE_BYTES {
        return Err("over 25 MB together".into());
    }
    Ok(checked)
}

/// `raw`'s last path part, without control characters or surrounding space, at most
/// `MAX_NAME_CHARS` characters; `default` when nothing is left.
fn clean_name(raw: &str, default: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let kept: String = last.chars().filter(|c| !c.is_control()).collect();
    let cut: String = kept.trim().chars().take(MAX_NAME_CHARS).collect();
    match cut.is_empty() {
        true => default.to_owned(),
        false => cut,
    }
}

/// The context estimate's tokens for a file of `kind` with `bytes`. An image counts 1,600:
/// Anthropic's standard cap is 1,568, and its high-resolution tier's 4,784 is caught by the
/// overflow path. A PDF counts its bytes ÷ 25, at least 4,000: between a text page (about 5 KB,
/// about 4,000 tokens) and a scanned one (about 200 KB, about 1,600). Text counts its characters
/// ÷ 4, like messages. A call's reported tokens replace the estimate either way, and a call that
/// overflows compacts and tries once more (`compaction::is_overflow`).
pub fn estimate_tokens(kind: FileKind, bytes: &[u8]) -> u32 {
    match kind {
        FileKind::Pdf => u32::try_from(bytes.len() / 25)
            .unwrap_or(u32::MAX)
            .max(4_000),
        FileKind::Text => compaction::tokens(String::from_utf8_lossy(bytes).chars().count()),
        _ => 1_600,
    }
}

/// A SHA-256, as `chat_files.sha256` stores it: 64 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    pub fn of(bytes: &[u8]) -> Sha256 {
        Sha256(sha2::Sha256::digest(bytes).into())
    }

    /// `hex` as a hash: exactly 64 lowercase hex digits.
    pub fn parse(hex: &str) -> Option<Sha256> {
        let digits = hex.as_bytes();
        if digits.len() != 64 {
            return None;
        }
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        let mut hash = [0u8; 32];
        for (out, pair) in hash.iter_mut().zip(digits.chunks(2)) {
            *out = (digit(pair[0])? << 4) | digit(pair[1])?;
        }
        Some(Sha256(hash))
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({self})")
    }
}

impl ToSql for Sha256 {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.to_string().into())
    }
}

impl FromSql for Sha256 {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Sha256> {
        let text = value.as_str()?;
        Sha256::parse(text)
            .ok_or_else(|| FromSqlError::Other(format!("not a SHA-256: {text:?}").into()))
    }
}

/// A stored file as a message names it: what reading it needs (`FileStore::get`).
#[derive(Clone, Debug, PartialEq)]
pub struct StoredFile {
    pub name: String,
    pub kind: FileKind,
    pub sha256: Sha256,
    pub bytes: u64,
}

/// A file just put in the store (`FileStore::put`), to be stored with a message as a row of its
/// chat (`chat_store::link_files`).
#[derive(Clone, Debug, PartialEq)]
pub struct NewStored {
    pub name: String,
    pub kind: FileKind,
    pub sha256: Sha256,
    pub bytes: u64,
    /// `estimate_tokens`'s.
    pub tokens: u32,
}

/// A file a message is stored with: a new one, or one of the same chat's attached again (a
/// retry's or an edit's: `chat_files.id`).
#[derive(Clone, Debug, PartialEq)]
pub enum Attach {
    New(NewStored),
    Again(i64),
}

/// A file of a user message as a model call carries it.
#[derive(Clone, Debug, PartialEq)]
pub enum Attached {
    /// As stored, its bytes not read yet: what `chat_store::history` gives, and what the request
    /// view shows.
    Stored(StoredFile),
    /// Its bytes, read from the store for the call (`read_in`).
    File {
        name: String,
        kind: FileKind,
        bytes: Arc<[u8]>,
    },
    /// Sent as this text in its place: past what a call carries, or of a kind the model can't
    /// read (`fit`).
    Line(String),
}

/// Most files one model call carries, and most bytes of them, newest first (`fit`): with base64,
/// a request stays under OpenAI's 50 MB of files and Anthropic's 128 MB.
pub const CALL_FILES: usize = 100;
pub const CALL_BYTES: u64 = 32_000_000;

/// What a model reads, as its provider says; `None`: it doesn't say, and files are sent anyway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Reads {
    pub images: Option<bool>,
    pub pdfs: Option<bool>,
}

impl Reads {
    /// Whether the model is known not to read a file of `kind`. Every model reads text.
    pub fn refuses(self, kind: FileKind) -> bool {
        let reads = match kind {
            FileKind::Pdf => self.pdfs,
            FileKind::Text => None,
            _ => self.images,
        };
        reads == Some(false)
    }

    /// Why a file of `kind` can't be sent to the model, for the user: `None` when it can.
    pub fn refusal(self, kind: FileKind) -> Option<&'static str> {
        match self.refuses(kind) {
            false => None,
            true if kind == FileKind::Pdf => Some("this model can't read PDFs"),
            true => Some("this model can't read images"),
        }
    }
}

/// Replaces the stored files a call can't carry with lines, in place: first the files of a kind
/// the model is known not to read (`reads`), then, counting from the newest message back, those
/// past `CALL_FILES` or `CALL_BYTES`. A message without files is left as it is.
pub fn fit(messages: &mut [Message], reads: Reads) {
    let (mut files, mut bytes) = (0, 0);
    for message in messages.iter_mut().rev() {
        let Message::User(user) = message else {
            continue;
        };
        for file in &mut user.files {
            let Attached::Stored(stored) = file else {
                continue;
            };
            let name = &stored.name;
            let line = if reads.refuses(stored.kind) {
                let what = match stored.kind {
                    FileKind::Pdf => "a PDF",
                    _ => "an image",
                };
                format!("[{name}: {what} this model can't read]")
            } else if files == CALL_FILES {
                format!("[{name}: not sent, past the {CALL_FILES} files a call carries]")
            } else if bytes + stored.bytes > CALL_BYTES {
                let most = crate::storage::size(CALL_BYTES);
                format!("[{name}: not sent, past the {most} a call carries]")
            } else {
                files += 1;
                bytes += stored.bytes;
                continue;
            };
            *file = Attached::Line(line);
        }
    }
}

/// Reads the bytes of every stored file in `messages` from `store`, in place. It reads from
/// disk: call it on the blocking pool. The error names the file that couldn't be read.
pub fn read_in(store: &FileStore, messages: &mut [Message]) -> Result<(), String> {
    for message in messages {
        let Message::User(user) = message else {
            continue;
        };
        for file in &mut user.files {
            let Attached::Stored(stored) = file else {
                continue;
            };
            let bytes = store
                .get(&stored.sha256, stored.bytes)
                .map_err(|err| format!("{}: {err}", stored.name))?;
            *file = Attached::File {
                name: std::mem::take(&mut stored.name),
                kind: stored.kind,
                bytes,
            };
        }
    }
    Ok(())
}

/// Whether any message of `messages` has a file.
pub fn any(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|message| matches!(message, Message::User(user) if !user.files.is_empty()))
}

/// Whether any message of `messages` carries a PDF to send (`Attached::File` or `Stored`).
pub fn any_pdf(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message {
        Message::User(user) => user.files.iter().any(|file| match file {
            Attached::Stored(stored) => stored.kind == FileKind::Pdf,
            Attached::File { kind, .. } => *kind == FileKind::Pdf,
            Attached::Line(_) => false,
        }),
        _ => false,
    })
}

/// A piece of a user message's content, as each wire writes its own (`parts`).
#[derive(Debug, PartialEq)]
pub enum Part<'a> {
    Text(String),
    /// `data` is base64, or for a file not read in, what the request view shows in its place
    /// (`[image/png, 312 KB]`).
    Image {
        media_type: &'static str,
        data: String,
    },
    Pdf {
        name: &'a str,
        data: String,
    },
}

/// A part's `data` as a `data:` URL, as OpenAI and chat completions take a file.
pub fn data_url(media_type: &str, data: &str) -> String {
    format!("data:{media_type};base64,{data}")
}

/// `user`'s content as parts: each file in the order attached, after a line naming it
/// (`Attached: report.pdf`), then its text unless it's empty. A text file is that line and its
/// contents, as text.
pub fn parts(user: &crate::chat_completions::UserMessage) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    for file in &user.files {
        let (name, kind, data) = match file {
            Attached::Line(line) => {
                parts.push(Part::Text(line.clone()));
                continue;
            }
            Attached::File { name, kind, bytes } => {
                let data = match kind {
                    FileKind::Text => String::from_utf8_lossy(bytes).into_owned(),
                    _ => STANDARD.encode(bytes),
                };
                (name, *kind, data)
            }
            Attached::Stored(stored) => {
                let size = crate::storage::size(stored.bytes);
                let data = format!("[{}, {size}]", stored.kind.media_type());
                (&stored.name, stored.kind, data)
            }
        };
        match kind {
            FileKind::Text => parts.push(Part::Text(format!("Attached: {name}\n{data}"))),
            FileKind::Pdf => {
                parts.push(Part::Text(format!("Attached: {name}")));
                parts.push(Part::Pdf { name, data });
            }
            _ => {
                parts.push(Part::Text(format!("Attached: {name}")));
                parts.push(Part::Image {
                    media_type: kind.media_type(),
                    data,
                });
            }
        }
    }
    if !user.text.is_empty() {
        parts.push(Part::Text(user.text.clone()));
    }
    parts
}

/// What a startup sweep removed (`FileStore::sweep`).
#[derive(Debug, Default, PartialEq)]
pub struct Swept {
    pub files: usize,
    pub bytes: u64,
    /// Files it couldn't remove, each logged: they stay until a later start.
    pub failed: usize,
}

/// Files stored once each by content under `<data dir>/files/`.
pub struct FileStore {
    root: PathBuf,
    /// A test's store lives in a folder removed with it.
    #[cfg(test)]
    _scratch: Option<tempfile::TempDir>,
}

impl FileStore {
    /// The store in `data_dir`, with its folder and its 256 subfolders made if they aren't there,
    /// so a write never makes one.
    pub fn open(data_dir: &Path) -> io::Result<FileStore> {
        let root = data_dir.join("files");
        #[cfg(unix)]
        let made = !root.exists();
        fs::create_dir_all(&root)?;
        for first in 0..=255u8 {
            fs::create_dir_all(root.join(format!("{first:02x}")))?;
        }
        // The new folders' entries, on disk before any file is written into them.
        #[cfg(unix)]
        {
            fs::File::open(&root)?.sync_all()?;
            if made {
                fs::File::open(data_dir)?.sync_all()?;
            }
        }
        Ok(FileStore {
            root,
            #[cfg(test)]
            _scratch: None,
        })
    }

    /// A store in a temp folder of its own, removed when it is dropped.
    #[cfg(test)]
    pub fn scratch() -> FileStore {
        let dir = tempfile::tempdir().expect("a temp folder can be made");
        let mut store = FileStore::open(dir.path()).expect("the store opens");
        store._scratch = Some(dir);
        store
    }

    fn path(&self, sha256: &Sha256) -> PathBuf {
        let hex = sha256.to_string();
        self.root.join(&hex[..2]).join(hex)
    }

    /// Writes `bytes` durably (`replace_file`) and returns its hash. It always writes, even when
    /// the file is already there, so how long it takes doesn't tell anyone that someone else
    /// stored the same file.
    pub fn put(&self, bytes: &[u8]) -> io::Result<Sha256> {
        let sha256 = Sha256::of(bytes);
        director_machine::file_tools::replace_file(&self.path(&sha256), bytes, None)?;
        Ok(sha256)
    }

    /// The bytes of the file `sha256`, which has `bytes` of them. An error when it's missing or
    /// its size isn't `bytes`.
    pub fn get(&self, sha256: &Sha256, bytes: u64) -> io::Result<Arc<[u8]>> {
        let read = fs::read(self.path(sha256))?;
        if read.len() as u64 != bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{sha256} is {} bytes, not {bytes}", read.len()),
            ));
        }
        Ok(read.into())
    }

    /// At startup only, before anything is served, so no write is in flight: removes the temp
    /// files a crash left and the files no row names (`referenced`). Names it doesn't know are
    /// left alone. A file it can't remove (one held open by a virus scanner, say) is logged and
    /// skipped: it costs only disk, which isn't worth the server not starting.
    pub fn sweep(&self, referenced: &HashSet<Sha256>) -> io::Result<Swept> {
        let mut swept = Swept::default();
        for folder in fs::read_dir(&self.root)? {
            let folder = folder?;
            if !folder.file_type()?.is_dir() {
                continue;
            }
            for file in fs::read_dir(folder.path())? {
                let file = file?;
                let name = file.file_name();
                let Some(name) = name.to_str() else { continue };
                let unreferenced = Sha256::parse(name).is_some_and(|sha256| {
                    !referenced.contains(&sha256) && folder.file_name().to_str() == Some(&name[..2])
                });
                if unreferenced || name.ends_with(TEMP_SUFFIX) {
                    let path = file.path();
                    match file.metadata().and_then(|meta| {
                        fs::remove_file(&path)?;
                        Ok(meta.len())
                    }) {
                        Ok(bytes) => {
                            swept.files += 1;
                            swept.bytes += bytes;
                        }
                        Err(err) => {
                            tracing::warn!(path = %path.display(), %err, "can't remove a file no message names");
                            swept.failed += 1;
                        }
                    }
                }
            }
        }
        Ok(swept)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chat_completions::UserMessage;

    /// A message with an image, a PDF and a text file read in, and a file sent as a line: each
    /// wire's tests check its JSON for it.
    pub(crate) fn sample() -> Message {
        let file = |name: &str, kind, bytes: &[u8]| Attached::File {
            name: name.into(),
            kind,
            bytes: bytes.into(),
        };
        Message::User(UserMessage {
            text: "What are these?".into(),
            files: vec![
                file("a.png", FileKind::Png, b"png"),
                file("b.pdf", FileKind::Pdf, b"pdf"),
                file("c.csv", FileKind::Text, b"x,y"),
                Attached::Line("[d.png: an image this model can't read]".into()),
            ],
        })
    }

    fn stored(name: &str, kind: FileKind, bytes: u64) -> Attached {
        Attached::Stored(StoredFile {
            name: name.into(),
            kind,
            sha256: Sha256::of(name.as_bytes()),
            bytes,
        })
    }

    fn user(files: Vec<Attached>) -> Message {
        Message::User(UserMessage {
            text: "t".into(),
            files,
        })
    }

    fn files_of(message: &Message) -> &[Attached] {
        match message {
            Message::User(user) => &user.files,
            other => panic!("not a user message: {other:?}"),
        }
    }

    #[test]
    fn a_call_carries_the_newest_files_up_to_32_mb() {
        let mut messages = vec![
            user(vec![stored("old.pdf", FileKind::Pdf, 20_000_000)]),
            Message::System("between".into()),
            user(vec![stored("mid.pdf", FileKind::Pdf, 12_000_000)]),
            user(vec![stored("new.png", FileKind::Png, 5_000_000)]),
            Message::User("no files".into()),
        ];
        let untouched = messages[4].clone();
        fit(&mut messages, Reads::default());
        assert_eq!(
            files_of(&messages[0]),
            [Attached::Line(
                "[old.pdf: not sent, past the 32.0 MB a call carries]".into()
            )]
        );
        assert_eq!(
            files_of(&messages[2]),
            [stored("mid.pdf", FileKind::Pdf, 12_000_000)]
        );
        assert_eq!(
            files_of(&messages[3]),
            [stored("new.png", FileKind::Png, 5_000_000)]
        );
        assert_eq!(messages[4], untouched);
    }

    #[test]
    fn a_call_carries_the_newest_100_files() {
        let ten = |n: usize| {
            user(
                (0..10)
                    .map(|i| stored(&format!("{n}-{i}.png"), FileKind::Png, 1))
                    .collect(),
            )
        };
        let mut messages = vec![user(vec![stored("oldest.png", FileKind::Png, 1)])];
        messages.extend((0..10).map(ten));
        fit(&mut messages, Reads::default());
        assert_eq!(
            files_of(&messages[0]),
            [Attached::Line(
                "[oldest.png: not sent, past the 100 files a call carries]".into()
            )]
        );
        let lines = messages[1..]
            .iter()
            .flat_map(files_of)
            .filter(|file| matches!(file, Attached::Line(_)))
            .count();
        assert_eq!(lines, 0);
    }

    #[test]
    fn a_kind_the_model_cant_read_is_a_line_and_one_it_may_read_is_sent() {
        let all = || {
            vec![user(vec![
                stored("a.png", FileKind::Png, 9),
                stored("b.pdf", FileKind::Pdf, 9),
                stored("c.md", FileKind::Text, 9),
            ])]
        };
        let no_images = Reads {
            images: Some(false),
            pdfs: None,
        };
        let mut messages = all();
        fit(&mut messages, no_images);
        assert_eq!(
            files_of(&messages[0]),
            [
                Attached::Line("[a.png: an image this model can't read]".into()),
                stored("b.pdf", FileKind::Pdf, 9),
                stored("c.md", FileKind::Text, 9),
            ]
        );
        let no_pdfs = Reads {
            images: Some(true),
            pdfs: Some(false),
        };
        let mut messages = all();
        fit(&mut messages, no_pdfs);
        assert_eq!(
            files_of(&messages[0])[1],
            Attached::Line("[b.pdf: a PDF this model can't read]".into())
        );
        assert_eq!(
            no_pdfs.refusal(FileKind::Pdf),
            Some("this model can't read PDFs")
        );
        assert_eq!(
            no_images.refusal(FileKind::Gif),
            Some("this model can't read images")
        );
        assert_eq!(no_images.refusal(FileKind::Pdf), None);
    }

    #[test]
    fn files_are_read_in_from_the_store_and_a_missing_one_is_named() {
        let store = FileStore::scratch();
        let sha256 = store.put(b"png").unwrap();
        let mut found = vec![user(vec![Attached::Stored(StoredFile {
            name: "a.png".into(),
            kind: FileKind::Png,
            sha256,
            bytes: 3,
        })])];
        read_in(&store, &mut found).unwrap();
        assert_eq!(
            files_of(&found[0]),
            [Attached::File {
                name: "a.png".into(),
                kind: FileKind::Png,
                bytes: b"png".as_slice().into(),
            }]
        );
        let mut missing = vec![user(vec![stored("gone.png", FileKind::Png, 3)])];
        let err = read_in(&store, &mut missing).unwrap_err();
        assert!(err.starts_with("gone.png: "), "{err}");
    }

    fn new(name: &str, bytes: &[u8]) -> NewFile {
        NewFile {
            name: name.into(),
            data: STANDARD.encode(bytes),
        }
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const JPEG: &[u8] = b"\xff\xd8\xff\xe0\0\x10JFIF";
    const GIF: &[u8] = b"GIF89a\x01\0\x01\0";
    const WEBP: &[u8] = b"RIFF\x24\0\0\0WEBPVP8 ";
    const PDF: &[u8] = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n";

    #[test]
    fn each_kind_is_known_by_its_bytes_whatever_its_name() {
        let cases: [(&[u8], FileKind); 6] = [
            (PNG, FileKind::Png),
            (JPEG, FileKind::Jpeg),
            (GIF, FileKind::Gif),
            (b"GIF87a\x01\0", FileKind::Gif),
            (WEBP, FileKind::Webp),
            (PDF, FileKind::Pdf),
        ];
        for (bytes, kind) in cases {
            let checked = check(new("misnamed.txt", bytes)).unwrap();
            assert_eq!((checked.kind, checked.bytes.as_slice()), (kind, bytes));
        }
        let text = "a,b\n1,2 — ✓\n".as_bytes();
        assert_eq!(check(new("data.png", text)).unwrap().kind, FileKind::Text);
    }

    #[test]
    fn anything_else_is_refused() {
        let svg = "\u{feff}<?xml version=\"1.0\"?>\n<!-- a -->\n<!DOCTYPE svg>\n<SVG xmlns=\"x\"/>";
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0";
        let zip = b"PK\x03\x04\x14\0\0\0\x08\0";
        let refused: [(&str, &[u8], &str); 7] = [
            ("a.svg", svg.as_bytes(), "a.svg: images, PDFs and text only"),
            ("b.heic", heic, "b.heic: images, PDFs and text only"),
            ("c.zip", zip, "c.zip: images, PDFs and text only"),
            (
                "d.txt",
                b"text\0with a NUL",
                "d.txt: images, PDFs and text only",
            ),
            (
                "e.txt",
                b"\xc3\x28 invalid",
                "e.txt: images, PDFs and text only",
            ),
            ("f.txt", b"", "f.txt: empty"),
            ("g.png", b"", "g.png: empty"),
        ];
        for (name, bytes, why) in refused {
            assert_eq!(check(new(name, bytes)), Err(why.to_owned()), "{name}");
        }
        let not_base64 = NewFile {
            name: "h.png".into(),
            data: "data:image/png;base64,AAAA".into(),
        };
        assert_eq!(check(not_base64), Err("h.png: not base64".into()));
        // An SVG named inside a text file's words is still text.
        let words = "Use <svg> for icons.";
        assert_eq!(
            check(new("i.md", words.as_bytes())).unwrap().kind,
            FileKind::Text
        );
    }

    #[test]
    fn a_name_is_its_last_path_part_without_control_characters_and_cut() {
        let name = |raw: &str| check(new(raw, PDF)).unwrap().name;
        assert_eq!(name("C:\\Users\\me\\report.pdf"), "report.pdf");
        assert_eq!(name("../../etc/pass\u{7}wd\n.pdf"), "passwd.pdf");
        assert_eq!(name("  "), "file.pdf");
        assert_eq!(name("dir/"), "file.pdf");
        let long = name(&"é".repeat(300));
        assert_eq!(long.chars().count(), 255);
        assert!(long.chars().all(|c| c == 'é'));
    }

    #[test]
    fn each_limit_holds_at_its_edge() {
        let image = |len: usize| {
            let mut bytes = PNG.to_vec();
            bytes.resize(len, 0);
            new("p.png", &bytes)
        };
        assert!(check(image(MAX_IMAGE_BYTES)).is_ok());
        assert_eq!(
            check(image(MAX_IMAGE_BYTES + 1)),
            Err("p.png: over 5 MB".into())
        );
        let pdf = |len: usize| {
            let mut bytes = PDF.to_vec();
            bytes.resize(len, b' ');
            new("d.pdf", &bytes)
        };
        assert!(check(pdf(MAX_PDF_BYTES)).is_ok());
        assert_eq!(
            check(pdf(MAX_PDF_BYTES + 1)),
            Err("d.pdf: over 20 MB".into())
        );
        // Far over: refused before decoding.
        assert_eq!(
            check(pdf(MAX_PDF_BYTES * 2)),
            Err("d.pdf: over 20 MB".into())
        );
        let text = |len: usize| new("t.txt", "x".repeat(len).as_bytes());
        assert!(check(text(MAX_TEXT_BYTES)).is_ok());
        assert_eq!(
            check(text(MAX_TEXT_BYTES + 1)),
            Err("t.txt: over 256 KB".into())
        );

        let small = || new("s.png", PNG);
        assert!(check_all((0..MAX_FILES).map(|_| small()).collect()).is_ok());
        assert_eq!(
            check_all((0..=MAX_FILES).map(|_| small()).collect()).unwrap_err(),
            "at most 10 files a message"
        );
        // Five 5 MB images are 25 MB; one byte more is over.
        let five: Vec<NewFile> = (0..5).map(|_| image(MAX_IMAGE_BYTES)).collect();
        assert!(check_all(five).is_ok());
        let mut over: Vec<NewFile> = (0..4).map(|_| image(MAX_IMAGE_BYTES)).collect();
        over.push(image(MAX_IMAGE_BYTES));
        over.push(small());
        assert_eq!(check_all(over).unwrap_err(), "over 25 MB together");
    }

    #[test]
    fn tokens_are_estimated_by_kind_with_a_floor_for_pdfs() {
        assert_eq!(estimate_tokens(FileKind::Png, &[0; 5_000_000]), 1_600);
        assert_eq!(estimate_tokens(FileKind::Pdf, PDF), 4_000);
        assert_eq!(estimate_tokens(FileKind::Pdf, &[0; 1_000_000]), 40_000);
        assert_eq!(estimate_tokens(FileKind::Text, "ü".repeat(9).as_bytes()), 3);
    }

    #[test]
    fn a_hash_round_trips_as_lowercase_hex() {
        let sha256 = Sha256::of(b"abc");
        let hex = sha256.to_string();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Sha256::parse(&hex), Some(sha256));
        assert_eq!(Sha256::parse(&hex.to_uppercase()), None);
        assert_eq!(Sha256::parse(&hex[1..]), None);
    }

    #[test]
    fn the_store_writes_reads_and_sweeps() {
        let store = FileStore::scratch();
        let kept = store.put(b"kept").unwrap();
        let gone = store.put(b"gone").unwrap();
        // Writing the same file again is harmless.
        assert_eq!(store.put(b"kept").unwrap(), kept);
        assert_eq!(&*store.get(&kept, 4).unwrap(), b"kept");
        let wrong = store.get(&kept, 5).unwrap_err();
        assert_eq!(wrong.kind(), io::ErrorKind::InvalidData);
        let path = store.path(&kept);
        assert!(path.starts_with(store.root.join(&kept.to_string()[..2])));

        // A crash's temp file, and a name the store doesn't know, beside them.
        let folder = path.parent().unwrap();
        fs::write(
            folder.join(format!(".x.0123456789abcdef{TEMP_SUFFIX}")),
            b"t",
        )
        .unwrap();
        fs::write(folder.join("notes.txt"), b"n").unwrap();
        // One it can't remove (a folder by a stored file's name) is skipped, not fatal.
        let stuck = Sha256::of(b"stuck");
        fs::create_dir(store.path(&stuck)).unwrap();
        let swept = store.sweep(&HashSet::from([kept])).unwrap();
        assert_eq!(
            swept,
            Swept {
                files: 2,
                bytes: 5,
                failed: 1
            }
        );
        assert_eq!(&*store.get(&kept, 4).unwrap(), b"kept");
        assert_eq!(
            store.get(&gone, 4).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(folder.join("notes.txt").exists());
    }
}
