# Attachments in chats: images, PDFs and text files

Status: approved 2026-11-21 with every pick below, the paid check included. Building on branch
`chat-attachments`.

## Goal

You can attach images, PDFs and text files to a message, and the chat's model reads them:

- by the attach button, by pasting (a screenshot from the clipboard), or by dropping files on the
  message box;
- on a new chat's first message, in an open chat, and in the team page's chat;
- with any model that can read them, through OpenRouter, Anthropic, OpenAI, or a model server
  (Ollama or a machine's), each in its own API's format.

Files show on the message in the transcript (images as thumbnails, other files as a name you can
download). They count toward the account's storage limit, go into the backups, and are named in
exports.

## What's there now

- **The composer** (`apps/web/app/composer.tsx`) is a textarea of up to 20,000 characters. There's
  no file input, paste or drop handling.
- **The message API:** `NewChatMessage { text, version_of }` (`chat/messages.rs:8`) and
  `NewSession { text, … }` (`sessions.rs`) carry text only. A message must be non-blank.
- **The transcript:** a user entry is a `chat_entries` row with `text` (`chat_store.rs`).
  `history()` turns it into `Message::User(String)` (`chat_completions.rs:216`).
- **Three serializers** send that string: chat completions (OpenRouter and Ollama dialects,
  `chat_completions.rs:232`), OpenAI Responses (`openai.rs:199`) and Anthropic Messages
  (`anthropic.rs:379`). Claude Code and Codex get text lines over the machine's link
  (`harness/claude.rs`, `harness/codex.rs:86`).
- **The queue:** a message sent while a turn runs waits in `chat_queue` as text
  (`chat_store::queue`) and becomes an entry at the turn's next step (`deliver_queued`).
- **Storage:** migration 54's triggers count every entry's bytes into its chat's `stored_bytes`
  and its account's `chat_bytes` (`storage.rs`).
- **Backups:** `deploy/backup.sh` runs `VACUUM INTO` every hour and keeps 48 hourly snapshots plus
  the first of each day for 14 days: up to 62 full copies of `director.db`, plus a `pre-upgrade`
  copy per deploy. TOWER pulls the newest each night and keeps 30.
- **What models can read** is in the OpenRouter catalog (`input_modalities`,
  `openrouter.rs:119`), but nothing reads it. Direct Anthropic and OpenAI models are priced as a
  catalog entry already (`inference.rs:499`), so the same entry can say what they read.
- **Agents' own tools stay text-only, and this plan doesn't change that:**
  - `read_file` refuses binary files;
  - the web fetch tool refuses PDFs;
  - an MCP server's image is named, not shown.

## What it does

### Kinds and limits

| | Accepted | Per file | How it's checked |
| --- | --- | --- | --- |
| Images | PNG, JPEG, GIF, WebP | 5 MB | magic bytes |
| PDF | PDF | 20 MB | `%PDF-` |
| Text | any UTF-8 text with no NUL bytes, whatever its name (`.md`, `.csv`, `.json`, code, logs) | 256 KB (about 64,000 tokens) | valid UTF-8, no NUL |

- **The kind comes from the file's bytes,** never from its name or the browser's type. Anything
  else is refused, with the error "Images, PDFs and text only": SVG (it can carry script), HEIC,
  Office files, audio, video and archives.
- **A message** holds at most 10 files, 25 MB together. Its text may be blank when it has files.
- **Big images are scaled first.** Before upload, the browser scales PNG, JPEG and WebP images
  whose long edge is over 2,000 px down to 2,000 px. It uses `createImageBitmap` and a canvas, a
  native platform feature.
  - This keeps phone photos well under 5 MB.
  - It stays inside Anthropic's 3,000 px rule for requests with more than 20 images.
  - Models downscale bigger images anyway (Anthropic's standard tier stops at 1,568 px, its high
    resolution tier at 2,576 px), so nothing they would read is lost.
  - GIFs aren't scaled, so an animated one keeps its frames.
- **A model call** carries at most 100 files and 32 MB of them, newest first. The whole
  uncompacted history goes in every call, so this bounds each request at about 43 MB once base64
  is added, under OpenAI's 50 MB of files per request and Anthropic's 128 MB request limit.
  - An older file past the cap is sent as one line instead: `[report.pdf: not sent, past the 32
    MB a call carries]`.
  - After a compaction, files before the cut aren't sent at all. The summary is written from a
    transcript that names them.

### What each provider gets

Each file goes in its message's content, in the order attached, before the message's text. A
short text part naming it comes first (`Attached: report.pdf`), so the model can tell files apart.
A text file is that line followed by its contents, as text, for every provider. A message
without files serializes exactly as today, byte for byte, so existing chats' prompt caches don't
break.

| Wire | Image | PDF |
| --- | --- | --- |
| Anthropic Messages | `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}` | `{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":…}}` |
| OpenAI Responses | `{"type":"input_image","image_url":"data:…;base64,…"}` | `{"type":"input_file","filename":…,"file_data":"data:application/pdf;base64,…"}` |
| Chat completions, OpenRouter | `{"type":"image_url","image_url":{"url":"data:…"}}` | `{"type":"file","file":{"filename":…,"file_data":"data:…"}}`, plus a `plugins` entry (below) |
| Chat completions, Ollama and machines | `{"type":"image_url","image_url":{"url":"data:…"}}` | refused: these servers don't read PDFs |
| Claude Code, Codex | refused in this plan (open question 2) | refused |

**OpenRouter's PDF engine.** Whenever a call carries a PDF, OpenRouter gets
`"plugins":[{"id":"file-parser","pdf":{"engine":E}}]`:
- `native` when the catalog says the model reads files;
- otherwise `cloudflare-ai`, OpenRouter's free text extraction.

Without the entry, OpenRouter falls back to `mistral-ocr` at $2 per 1,000 pages, a charge you
wouldn't see coming (open question 5).

Sources, read 2026-11-21:
- Anthropic: `platform.claude.com/docs/en/build-with-claude/vision.md` and `pdf-support.md`.
- OpenAI: `developers.openai.com/api/docs/guides/images-vision` and `pdf-files`.
- OpenRouter: `openrouter.ai/docs/api/api-reference/chat/create-a-chat-completion.md` and
  `features/multimodal/pdfs`.
- Ollama: `docs.ollama.com/api/openai-compatibility`.

### When the model can't read a file

Each listed model gets `reads: Reads { images, pdfs }`, each `Option<bool>`.

| Provider | Images | PDFs |
| --- | --- | --- |
| OpenRouter | `"image"` in the catalog's `input_modalities` | always true: OpenRouter parses PDFs for any model |
| Anthropic | from the catalog entry the model is priced as; `None` without one | same as images: every active Claude model reads PDFs |
| OpenAI | from the catalog entry the model is priced as; `None` without one | same as images: `input_file` needs a model that reads images |
| Ollama and machines | `None`: their model lists don't say | `false` |

- **At send:** a file of a kind the chat's model is known not to read is refused with a 400,
  "This model can't read images" (or PDFs), and nothing is stored. Unknown (`None`) is sent; a
  server that can't read it answers with an error, shown as errors are today.
- **At each call:** a stored file of a kind the model is known not to read, because the chat's
  model changed since, is sent as a line: `[photo.png: an image this model can't read]`.
- **A file the provider refuses** (a 150-page PDF on a 200k-context Claude model, over its
  100-page limit) fails that call with the provider's message. It would fail every later call
  too, so the way out is the one that exists today: edit the message without it, which starts a
  new branch.

### What stays the same

- Agents' messages to each other (briefs, reports) stay text. A hire doesn't see the files its
  hirer was sent (open question 3).
- Agents' tools stay text-only.
- Text-only requests are unchanged.
- The page's Content-Security-Policy is unchanged: `img-src 'self' data:` already covers stored
  thumbnails and previews before sending.

## Options

### 1. Where the bytes live (pick: files on disk, named by their hash)

- **A. In `director.db`, as BLOBs.**
  - The simplest code. One write is one transaction, there's never a missing file, and today's
    backups and restores carry files without change.
  - But every hourly snapshot is a full copy, so files are stored up to 62 times on the box,
    plus TOWER's 30.
  - At 300 MB of files a month, that's 18 GB of snapshots after one month and about 220 GB after a
    year, on a disk the box shares with other production sites.
  - **Rejected.**
- **B. On disk, `<data dir>/files/<2 hex>/<sha256>`, immutable.** A database row holds the hash,
  size, kind and name. **Picked.**
  - **Writing:** the bytes are written durably first (temp file, fsync, rename), then the row in
    the message's transaction.
  - **Crashes:** a crash between the two leaves a file nothing references. The next start
    removes it: the sweep runs only at startup, when no upload is in flight.
  - **Backups:** each file is copied once into `/var/backups/director/files/`. A file leaves the
    backup folder once no kept snapshot references it.
  - **Reuse:** it reuses director-machine's `replace_file` for the durable write (made public),
    and adds no dependency.
- **C. A second SQLite file just for files.**
  - It's still copied whole by each snapshot unless backups treat it differently, so it has A's
    problem with more machinery.
  - **Rejected.**

### 2. How files reach the server (pick: base64 inside the message's JSON)

- **A. Base64 in `NewChatMessage` / `NewSession`.** **Picked.**
  - One request stores the message and its files together, so there are no orphan uploads and
    nothing to clean up.
  - A new chat's first message works the same as any other, and the queue stores a message's
    files with it.
  - The cost is a third more bytes on upload, and the body limit rises to 36 MB on those two
    routes only.
- **B. Upload first** (`POST …/files`, then send the ids).
  - It's the common pattern, but needs an "uploaded, not sent yet" state, files owned by an
    account before there's a chat to own them, and a sweeper for files never sent.
  - The composer can show previews without it (a `data:` URL from the file).
  - **Rejected.**
- **C. Multipart.** Adds `multer` through axum's `multipart` feature, for what A does with the
  installed `base64`. **Rejected.**

### 3. Claude Code and Codex (pick: later)

- Their protocols take images:
  - Claude Code's `stream-json` user message takes `image` blocks;
  - Codex's `turn/start` takes `localImage` paths.
- Neither takes PDFs the same way. The clean way is to write the files into the chat's folder on
  its machine and name their paths, which needs a new machine op.
- **This plan refuses files in those chats with "Claude Code and Codex chats take text only", and
  the composer has no attach button there.**

### 4. Images too big for the limit (pick: scale in the browser)

- Refusing them would turn away most phone photos.
- Scaling on the server needs an image library (a new dependency).
- The browser does it natively.

### 5. PDFs for OpenRouter models that can't read files (pick: the free engine)

- `cloudflare-ai` extracts the text for free. `mistral-ocr` reads scanned pages better, at $2 per
  1,000 pages, every call.
- Refusing the PDF is the third choice.

### 6. Exports (pick: name files, don't embed them)

- An export is built in memory as one string today (`Chat::export`). Embedding a chat's files,
  up to 2 GB for an account, would mean rewriting exports to stream.
- User entries in exports list their files' metadata (id, name, kind, size, sha256). The bytes
  stay downloadable from the chat.
- Streamed exports with the bytes are a follow-up.

## Interfaces

### Data (migration 62)

```sql
-- A file attached to a user message (`files`): its bytes are <data dir>/files/<2 hex>/<sha256>.
-- Immutable: messages are never edited, only given new versions.
CREATE TABLE chat_files (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL REFERENCES chat_sessions(id) ON DELETE CASCADE,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    bytes INTEGER NOT NULL CHECK (bytes BETWEEN 1 AND 20000000),
    kind TEXT NOT NULL CHECK (kind IN ('png', 'jpeg', 'gif', 'webp', 'pdf', 'text')),
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 255),
    -- The context estimate's tokens for it (`files::estimate_tokens`).
    tokens INTEGER NOT NULL CHECK (tokens >= 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
CREATE INDEX chat_files_session ON chat_files(session_id);
CREATE INDEX chat_files_sha256 ON chat_files(sha256);
-- Which message a file goes with, in order. A message's other versions (a retry, an edit) link
-- the same file, so its bytes are stored and counted once.
CREATE TABLE chat_message_files (
    file_id INTEGER NOT NULL REFERENCES chat_files(id) ON DELETE CASCADE,
    entry_id INTEGER REFERENCES chat_entries(id) ON DELETE CASCADE,
    queued_id INTEGER REFERENCES chat_queue(id) ON DELETE CASCADE,
    position INTEGER NOT NULL CHECK (position BETWEEN 0 AND 9),
    CHECK ((entry_id IS NULL) <> (queued_id IS NULL))
) STRICT;
CREATE UNIQUE INDEX chat_message_files_entry ON chat_message_files(entry_id, position)
    WHERE entry_id IS NOT NULL;
CREATE UNIQUE INDEX chat_message_files_queued ON chat_message_files(queued_id, position)
    WHERE queued_id IS NOT NULL;
CREATE INDEX chat_message_files_file ON chat_message_files(file_id);
-- Storage (migration 54's rule): a file counts 200 + its name + its bytes into its chat.
-- Triggers: chat_files_stored_insert and chat_files_stored_delete adjust
-- chat_sessions.stored_bytes; chat_files_immutable refuses any UPDATE.
```

- **Moving and removing links:**
  - `deliver_queued` moves a queued message's links to its new entry.
  - `unqueue` deletes the queued row (its links cascade), then the chat's files that no message
    links any more, in the same transaction.
- **Deleting a chat** cascades its file rows and links. Its files on disk go at the next start.

### Server

```rust
// chat_completions.rs: the variant keeps its shape, so the tests' `Message::User("hi".into())`
// still compiles.
pub enum Message { System(String), User(UserMessage), Assistant { … }, Tool { … } }

/// A user message as the model is sent it: its files, in the order attached, then its text.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    pub text: String,
    pub files: Vec<Attached>,
}
impl From<String> for UserMessage { … }   // no files
impl From<&str> for UserMessage { … }

/// A file of a user message, its bytes read from the store, or a line in its place
/// (`files::fit`).
#[derive(Clone, Debug, PartialEq)]
pub enum Attached {
    File { name: String, kind: FileKind, bytes: Arc<[u8]> },
    /// Past a call's cap, or of a kind the model can't read: sent as this text.
    Line(String),
}
```

```rust
// files.rs (new): the file store, and the checks on what a user sends.

/// png | jpeg | gif | webp | pdf | text. `media_type()` gives the MIME type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FileKind { Png, Jpeg, Gif, Webp, Pdf, Text }

/// A file as the API takes it: `data` is standard base64, no `data:` prefix.
#[derive(Deserialize, TS)]
pub struct NewFile { pub name: String, pub data: String }

/// A file as the API shows it.
#[derive(Clone, Debug, Serialize, TS)]
pub struct FileInfo { pub id: i64, pub name: String, pub kind: FileKind, pub bytes: u64 }

/// What a model can read, as its provider says; `None`: it doesn't say (sent anyway).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, TS)]
pub struct Reads { pub images: Option<bool>, pub pdfs: Option<bool> }

/// `file` decoded and checked: its kind from its bytes, its name cut to its last path part with
/// control characters dropped, at most 255 characters on a character boundary. The error says
/// what's wrong in a few words ("Images, PDFs and text only", "Over 20 MB").
pub fn check(file: NewFile) -> Result<Checked, FileError>;

/// The context estimate's tokens for a file. An image counts 1,600: Anthropic's standard cap is
/// 1,568, and its high-resolution tier's 4,784 is caught by the overflow path. A PDF counts its
/// bytes ÷ 25, at least 4,000: between a text page (about 5 KB, about 4,000 tokens) and a scanned
/// one (about 200 KB, about 1,600). Text counts its characters ÷ 4, like messages. The next
/// call's reported tokens replace the estimate either way; a call that overflows compacts and
/// retries once (`compaction::is_overflow`).
pub fn estimate_tokens(kind: FileKind, bytes: &[u8]) -> u32;

/// Replaces files a call can't carry with lines, in place. Files of a kind `reads` says the
/// model can't read go first, then whatever is past 100 files or 32 MB, counted from the newest
/// message back. A message without files is untouched.
pub fn fit(messages: &mut [Message], reads: Reads);

/// Files stored once each by content under `<data dir>/files/`.
pub struct FileStore { root: PathBuf }
impl FileStore {
    pub fn open(data_dir: &Path) -> io::Result<FileStore>;
    /// Writes `bytes` durably and returns its hash. It always writes, even when the file is
    /// already there, so how long it takes doesn't tell anyone that someone else stored it.
    pub fn put(&self, bytes: &[u8]) -> io::Result<Sha256>;
    /// Its bytes. An error when it's missing or its size isn't `bytes`.
    pub fn get(&self, sha256: &Sha256, bytes: u64) -> io::Result<Arc<[u8]>>;
    /// At startup only: removes temp files and files no row names; what it removed.
    pub fn sweep(&self, referenced: &HashSet<Sha256>) -> io::Result<Swept>;
}
```

- **File I/O runs on the blocking pool,** as database calls do (`db.call`).
- **Sending:**
  1. check every file (pure);
  2. `put` each;
  3. one transaction for the entry or queued row, the file rows and the links.

### API

- **`POST /api/sessions/:id/messages`:** `NewChatMessage` gains `files: Vec<NewFile>` (default
  `[]`) and `keep: Vec<i64>` (default `[]`).
  - `keep` names files already in this chat to attach again. A retry keeps all of the original's
    files; an edit can drop some.
  - A kept id from another chat is a 404.
- **`POST /api/sessions`:** `NewSession` gains `files`.
- **Body limit:** both routes get `DefaultBodyLimit::max(36_000_000)`. Every other route keeps
  axum's 2 MB.
- **Responses that show messages:** `ChatEntry::User` and `QueuedMessage` gain
  `files: Vec<FileInfo>`, and `ProviderModel` gains `reads: Reads`.
- **New route: `GET /api/sessions/:id/files/:file`.**
  - It checks that the signed-in account owns chat `:id` (the `owned` check every session route
    makes) and that the file is that chat's. Anything else is a 404.
  - Headers:
    - `Content-Type` is the kind's MIME type;
    - `Content-Disposition` is `inline` for images, `attachment` for PDFs and text, with the name
      RFC 5987-encoded;
    - `Content-Security-Policy: default-src 'none'; sandbox`;
    - `X-Content-Type-Options: nosniff`;
    - `Cache-Control: private, max-age=31536000, immutable`.
- **Refusals,** each a 400 that stores nothing: the kind, the size, more than 10 files, over 25 MB
  together, a model that can't read the kind, Claude Code or Codex, or blank text without files.
- **The request view** (`GET /api/sessions/:id/request`, the Prompt tab) shows each file's data as
  `[image/png, 312 KB]`, not its base64.

### Elsewhere on the server

- **Context estimate:** `chat_store::context_estimate` adds the `tokens` of files after the last
  reported call.
- **Compaction:**
  - `compaction_source` names a message's files in its transcript (`Attached: a.png, b.pdf`);
  - `kept_request` keeps its files.
- **Recall:** the history tools' user messages end with the same line.
- **Exports:** `EXPORT_FORMAT` goes from 1 to 2. User entries carry `files` (metadata and
  sha256).
- **Agents' manual** (`docs/manual/roles-and-hiring.md`) gets one line: files the user attaches
  reach only this chat, so put what a hire needs from them in its brief.

### Web

- **Composer:**
  - An attach button (a paperclip, labelled "Attach") opens a native file input with `multiple`
    and an `accept` list.
  - Pasting files into the box and dropping them on the composer attach them too. The composer
    outlines while files are dragged over it.
  - Above the text is a row of chips: a thumbnail (`data:` URL) or a PDF or text icon, the name,
    the size and ×. A refused file's chip says why in a few words, and Send waits until it's
    removed.
  - There's no button on Claude Code and Codex chats.
  - It works the same on a new chat, in a chat, and in the team page's panel.
- **Transcript:** files sit under a user message's text. Images are thumbnails (at most 240 px,
  lazy-loaded) that open full size in a new tab; PDFs and text files are chips that download.
- **Queued messages** show "+2 files".
- **Retry** keeps the files. **Edit** shows them with × to drop, but can't add new ones.
- **Not kept:** a draft's files aren't saved across a reload; its text is.

## Tests and the end-to-end check

Rust, in each file's `mod tests`:

- **`files.rs`:**
  - every accepted kind by its magic bytes;
  - refused: SVG, HEIC, a ZIP, text with a NUL, invalid UTF-8, empty, invalid base64;
  - names: a path, control characters, 300 characters, Unicode cut on a character boundary;
  - each limit exactly at and one over;
  - the token estimate's floor;
  - `put` then `get` round-trips, `put` twice is harmless, and `get` refuses a wrong size;
  - `sweep` keeps what's referenced and removes the rest, temp files included.
- **`fit`:**
  - newest first to 32 MB and to 100 files;
  - a known-unreadable kind becomes a line, and an unknown one stays;
  - a message without files is untouched.
- **`chat_store`:**
  - a message with files stores links in order;
  - `stored_bytes` and `chat_bytes` grow by 200 + name + bytes, and deleting the chat returns them
    to where they were;
  - an `UPDATE` of `chat_files` is refused;
  - queue → deliver moves the links, and unqueue removes the unlinked file rows;
  - `history` carries the files, and so does `kept_request`;
  - a retry with `keep` links the same rows and adds no bytes.
- **Each serializer:**
  - the JSON for an image, a PDF and a text file;
  - OpenRouter's `plugins`, `native` vs `cloudflare-ai`;
  - Ollama gets an image and never a PDF;
  - **the existing text-only body tests pass unchanged: that is the "byte for byte" check.**
- **Routes:**
  - sending with files is accepted;
  - each refusal is a 400 that stores nothing;
  - a Claude Code chat is refused;
  - a model that can't read images is refused;
  - the file route: the owner gets the bytes with the headers above, another account a 404, the
    wrong chat a 404;
  - a 25 MB message gets in under the 36 MB limit.
- **Exports** list the files.
- **Each check is watched failing first:** with the feature reverted, the serializer tests get a
  string where they expect a content array. The route tests find no files on the stored entry:
  `NewChatMessage` ignores unknown fields, so a reverted server would drop files silently, which
  is the failure these tests exist to catch.

Web, in its existing tests: the file checks and the "scale it?" decision, as pure functions.

**End to end, free.** A QA daemon on 7797 with its own data folder, and a fake model server
behind `DIRECTOR_OLLAMA_URL` that records request bodies. A headless Edge walk, from PowerShell:

1. attach a PNG by the button, paste a screenshot, and drop a PDF and a `.csv`;
2. the chips show, and the PDF is refused for the Ollama model;
3. send the rest; the recorded body has the image part and the CSV's text, and the transcript
   shows the thumbnail and the chip;
4. reload; open the image; download the CSV;
5. queue a message with a file while a turn runs; it is delivered with its file;
6. retry keeps the file, and an edit drops it;
7. a Claude Code chat has no attach button;
8. Settings → Usage shows the chat's storage grown;
9. delete the chat and restart; the file is gone from `files/`.

**Backups.** In the release's Linux Docker image, against a scratch data folder:
1. `backup.sh` copies files into `files/` beside the snapshots and checks that each one the
   snapshot names is there;
2. pruning removes a file no kept snapshot names;
3. `restore.sh` puts the snapshot's files back.

**Paid check** (needs your OK; about $0.03). One image and one PDF, each with a question only the
file answers ("What number is in the picture?", "What's the heading on page 2?"), to:
- OpenRouter, with a cheap vision model;
- Anthropic, with Claude Haiku 5.5;
- OpenAI, with its cheapest vision model.

It also runs an Ollama vision model on a machine, if one has it.

**Full checks:** `pnpm check`.

## Steps

Each step is a commit that leaves `pnpm check` green, structural before behavioral. Steps 2 to 5
are each over the 200-line guide, which is why this is a plan.

1. **Structural.**
   - `Message::User(UserMessage)`, with no files yet;
   - `file_tools::replace_file` made public.
   - No behavior change: the existing tests pass unchanged.
2. **Store and schema.**
   - migration 62 and its triggers;
   - `files.rs` (`check`, `estimate_tokens`, `FileStore`, the startup sweep);
   - `chat_store` links, `history`, `kept_request` and the queue.
   - Nothing in the API yet.
3. **The wires.**
   - the three serializers;
   - `fit`;
   - `Reads` on `ProviderModel` and on each call;
   - OpenRouter's PDF engine.
4. **The API.**
   - `files` and `keep` on both send routes, with the body limit and the refusals;
   - the file route;
   - the request view;
   - the context estimate, the compaction transcript, recall and exports.
5. **The web app.** The composer, the transcript, queued messages, retry and edit, and the
   bindings.
6. **Backups.** `backup.sh`, `restore.sh`, `pull-backup.ps1` and `docs/hosting.md`, checked in the
   Docker image.
7. **Docs.**
   - `docs/ARCHITECTURE.md`: the chat, providers and models, security and access, and the web
     app;
   - the README;
   - the manual's line;
   - the plans index.
8. **Checks.** `pnpm check`, the free walk, then the paid check after your OK.

## Risks, rollback and what changes for you

- **Memory.** Each model call holds at most 32 MB of files, about 80 MB with base64 and the JSON
  around it. A send holds up to 36 MB of body and 25 MB decoded. Ten turns running at once peak
  near 800 MB. The per-call cap is the bound; nothing is cached between calls (the OS page cache
  keeps the files warm).
- **Cost.** Files go in every call until a compaction, as text does. Anthropic, OpenAI and
  OpenRouter cache the repeated prefix, and the Usage page shows the spend.
- **Disk.**
  - Live: `files/` grows with what's attached, and the storage limits bound it per account.
  - Box backups: one more copy of each file.
  - TOWER: it keeps every file it pulls (open question 7).
  - Before deploying, with your OK, I'd check the box's free space.
- **Security.**
  - Files are served same-origin, so:
    - the kind comes from the bytes;
    - SVG is refused;
    - images are shown only through `<img>`;
    - PDFs and text download rather than open;
    - the response is sandboxed with `nosniff`.
  - Paths come only from a hex hash, so they can't escape `files/`.
  - The file route makes the same ownership check as every chat route.
  - `put` always writes, so its timing doesn't reveal that the same file is already stored.
- **A file deleted by hand from `files/`:** a call that needs it fails, naming the file, and its
  chip shows it's missing. Nothing else breaks.
- **Rollback.** Migration 62 is additive, but an older build won't open schema 62.
  1. Point `/opt/director/current` at the previous release first.
  2. Run `restore.sh` with the pre-upgrade snapshot.
  3. Messages and files sent after the upgrade are lost from the database. Their files stay in
     `files/` unused.
- **What changes for you:**
  - an attach button, paste and drop in the message box;
  - files on messages;
  - API fields added (`files`, `keep`, `reads`) and a new route;
  - schema 62;
  - a `files/` folder in the data folder and in the backups;
  - a 36 MB body limit on the two send routes;
  - export format 2.
- **Machines:** no new director-machine is needed.

## Open questions (my pick first)

1. **Where the bytes live.** Pick: on disk by hash, backed up once.
   - Alternative: in `director.db`, simpler but copied into every snapshot (Options, 1).
2. **Claude Code and Codex.** Pick: later, in a plan of its own: files written into the chat's
   folder on its machine and named by path.
   - Alternative: in this plan, which adds a machine op and needs the new director-machine.
3. **Files for hires.** Pick: later. An agent could pass a file it was sent to a hire it briefs
   (`agents_delegate` with file ids).
   - Alternative: in this plan.
4. **Limits.** Pick: 5 MB per image after scaling, 20 MB per PDF, 256 KB per text file, 10 files
   and 25 MB per message, 100 files and 32 MB per call.
5. **PDFs for OpenRouter models that can't read files.** Pick: the free `cloudflare-ai` engine.
   - Alternatives: `mistral-ocr` at $2 per 1,000 pages, or refuse.
6. **Exports.** Pick: name the files, don't embed them; streamed exports with the bytes later.
7. **TOWER's pulled files.** Pick: kept, all of them. Pruning safely there needs to know which
   of its 30 snapshots name each file, and TOWER has no `sqlite3` to ask.
8. **The paid check** at the end, about $0.03.

## Progress

- 2026-11-21: plan written. ENGINEERING.md sections read: Design, Errors, Tests, Networks, data
  and state, Security.
- 2026-11-21: approved as written ("Approved"), with my picks for all eight open questions.
- 2026-11-21: step 1 committed (6586797).
- 2026-11-21: steps 2 to 4 committed as one. Clippy's dead-code lint fails on store code that
  nothing calls yet, so the store, the wires and the API land together. Where they differ from
  the plan:
  - `history` hands back `Attached::Stored` (name, kind, hash, size); the call reads the bytes
    off the database connection, and the request view shows a placeholder for them;
  - exports list each file's `FileInfo`, without its hash;
  - a file past the call's cap says "past the 32.0 MB a call carries";
  - `ChatEntry` and `QueuedMessage` carry their files from this commit, and the web's harness
    models read neither images nor PDFs, so the web typechecks.
- 2026-11-21: a review of steps 2 to 4 (a fresh agent, then each finding checked here) led to
  b60175f:
  - the context estimate counted every chat's queued files (`entry_id IS NULL`);
  - a refused send left its files on disk until the next start: `attach` now only checks, and
    `store` writes once nothing else can refuse the message;
  - kept files count toward the 25 MB;
  - the startup sweep logs a file it can't remove instead of stopping the start;
  - the file route's Cache-Control was overwritten by the API middleware's `no-store`, and file
    ids are AUTOINCREMENT so a kept URL never names other bytes.

  Its claim that Anthropic takes 32 MB requests and 5 MB images was checked against the docs:
  the first-party API takes 128 MB and 10 MB (base64), as planned.
- 2026-11-21: step 5 (53bc37f), with eba9b5a: a chat started with files alone is titled by its
  first file (the walk showed an empty title). Step 6 (ce1239b): backup.sh takes a lock, since
  the timer's run and upgrade.sh's can meet and one's pruning could remove another's new copies.
  Step 7: the docs.
- 2026-11-21: step 8.
  - `pnpm check` passed (directord 1027 tests, director-machine 175, web 122, the build).
  - The free walk (headless Edge, QA daemon on 7797, a fake Ollama-dialect model): 24 checks,
    then a restart removed exactly the deleted chat's 3 files. Its second run found that a send
    cleared files attached while it was on its way; fixed in 40368bf, and the walk now holds a
    send's answer back to check it (it fails on the build before the fix).
  - Backups: 16 checks in a Debian container; pull-backup.ps1, 9 checks under PowerShell 7 and
    Windows PowerShell 5.1 against a container standing in for the server.
  - The paid check passed for $0.00206: z-ai/glm-5.3-flash on OpenRouter, Claude Haiku 5.5 and
    GPT-5 nano each read the number in a picture (4817) and the heading on a PDF's page 2. No
    machine with an Ollama vision model was tried.
- 2026-11-21: on a touch screen a message's buttons show only by holding its text, so a message of
  files alone had no Edit or Retry. Its buttons now stay, without Copy (nothing to copy); checked
  with touch emulated in headless Edge, failing on the build before.
- 2026-11-21: merged (direct-providers fast-forwarded to 7386cdb) and pushed. A copy of the box's
  08:00 UTC snapshot migrated 61 -> 62: the two new tables, empty; every other table's rows
  unchanged; integrity ok. Deployed 08:34:47 UTC as director-0.1.0-7386cdb7fd (snapshot
  pre-upgrade-20261121T083447Z.db): schema 62, both machines linked again, no warnings, the file
  route answers 401 without a login, and a run of director-backup.service under systemd passed.
  No machine update is needed. Rollback: point /opt/director/current at director-0.1.0-74833ea788
  first, then restore.sh with that snapshot.
