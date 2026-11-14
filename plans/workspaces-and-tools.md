# Folders, file and shell tools, and a sentinel that reviews tool calls

Status: approved 2026-11-13 ("then we can continue with the workspace plan"), with the picks for
open questions 1 to 3. Revised the same day at your direction: workspaces are gone, and each chat
holds its own folders ("A chat holds its folders" below). The `ignore` crate for `search` was
approved the same day ("Go ahead with the search tool with the ignore crate, and do the step 5
stuff"). The paid eval was approved 2026-11-14 ("Go ahead and run it"). All steps are done, the
last being reviews of writes to protected names (step 7), on 2026-11-14. Progress is under
"Steps". (The file keeps its old name so links to it still work.)

## Goal

In the user's words:

1. "Any chat can be a part of a project, and a project is scoped to a directory or multiple
   directories really." Then, renaming it: "There's Workspaces, which can hold multiple
   Directories, and a Project might have to be unrelated to that to be honest. Projects can stay
   conceptual like it is now, outside the chat panel." Then, replacing workspaces: "there's a
   folder button on the new chat modal and clicking on it allows you to pick a folder that that
   chat goes in, and then you can even pick multiple folders, and the chat can use all those
   folders. [...] Do we even need workspaces? We can just have chats scoped to one or more
   directories, which is implicitly a workspace. Much more Pi like." The picker was shown as
   Claude's: a search box, No folder, Recent folders with a tick on the chosen ones, then
   Open folder….
2. "Now that we are invoking filesystems, we're gonna have to have tools like read file, shell,
   etc etc."
3. "We're gonna have to have a sentinel checking the tool calls to make sure agents aren't doing
   anything weird or dumping creds or env or whatever. Look at Jev and other decision models for
   this, they are very cheap. We can hand off to a reasoning model like Gemini 3.8 flash if the
   jev is unsure or if its dangerous so we can summarize the command and what it would do, and
   why it was denied etc."
4. Compare against Pi 1.0, Pi Durable, Claude Code and Hermes.

Not in this plan: agent-made 2D/3D artifacts (see "Later"), and an OS-level sandbox (see Risks).

## Assumptions

- Projects stay as they are: their own left-sidebar tab and page, and the Director's
  `list_projects` / `create_project` tools. Folders are a separate thing.
- A chat holds 0 to 16 folders on the daemon's machine (not the browser's), and can change them
  any time, like its model. The file and shell tools are offered only while it holds one.
- Every folder is read and write. The first plan had read-only directories; nothing in the new
  picker sets that, so it went. A tool's policy (ask or deny) is how to keep a model from
  writing.
- Folders are picked from recent ones (those of the account's chats) or by browsing the daemon's
  disk inside the menu. A browser can't hand the page a folder's real path from the OS's folder
  dialog, and the desktop window has no IPC; a native dialog in the desktop app is a follow-up.
- The sentinel reviews only calls that would otherwise run without asking (policy allow). A tool
  set to ask still asks the user; deny still denies.
- Jev and Gemini 3.8 Flash are both reached through OpenRouter. Without an OpenRouter key, a call
  that needs review asks the user instead.

## Open questions (my pick first)

1. **The name clash.** The web app already calls its page frame "workspace": `workspace.tsx`,
   `WorkspaceProvider`, `useWorkspace()`, the `.workspace` grid. A workspace data type next to
   them would be confusing. *Pick:* step 0 renames those to "shell" (`shell-state.tsx`,
   `ShellProvider`, `.shell`), a commit with no behaviour change. *Else:* keep the old names and
   call the new type `Workspace` anyway.
2. **The shell on Windows.** *Pick:* PowerShell 7 (`pwsh`) if installed, else Windows PowerShell
   5.1, and the tool's description says which. On Linux and macOS, `/bin/sh`. *Else:* Git Bash
   where it is installed (Claude Code's choice on Windows; models write bash more reliably), at
   the cost of needing Git for Windows.
3. **The cheap first stage.** *Pick:* run the eval below against both Jev and
   gpt-oss-safeguard-20b, then build the winner into the daemon. Jev is what you asked for, but
   it has never been measured on shell commands, and its confidence is not calibrated (details
   below). *Else:* build Jev directly and tune its thresholds on the eval.
4. **The paid eval** (step 9) costs an estimated $1 to $2 on your OpenRouter key: about 150
   labelled calls, each through Jev, gpt-oss-safeguard and Gemini 3.8 Flash. It needs your go
   when we get there.

## What the competitors do

From a research pass on 2026-11-13; links are in the transcript's report. *(unverified)* marks
claims taken from search snippets or third-party pages, not primary docs.

| | Directories | Tools | Approval and review | Secrets | OS sandbox |
|---|---|---|---|---|---|
| **Claude Code** | Working dir plus `additionalDirectories` (`--add-dir`); trust prompt for unfamiliar dirs | (not researched) | Allow/ask/deny rules per tool and pattern; Bash rules split compound commands and strip wrappers, and "aren't a security boundary". **Auto mode:** Sonnet 4.6 reviews in two stages: a one-token "block?" tuned to over-block, then reasoning only on what it flagged. It sees user messages and tool calls, never tool output or the agent's prose. False positives: 8.5% for stage 1, 0.4% after stage 2. It missed 17% of real overeager actions. After 3 consecutive or 20 total denials, it asks the human | `sandbox.credentials` can deny a file, unset an env var, or mask a secret and substitute it only for allowed hosts | Seatbelt (macOS), bubblewrap (Linux); **none on native Windows**; covers shell commands only, not file tools |
| **Codex CLI** | Workspace plus `writable_roots` / `--add-dir`; `.git` stays read-only *(unverified)* | (not researched) | `approvals_reviewer = "auto_review"`: a reviewer agent sees a compact transcript and the exact action, can run read-only checks, and follows a published policy (`guardian/policy.md`). The agent gets the reason for a denial and is told not to work around it. The user can approve one denied action for a single, still-reviewed retry. Circuit breaker: 3 consecutive denials or 10 in 50 | (not researched) | Seatbelt, bubblewrap with Landlock and seccomp, and restricted tokens on Windows *(unverified)* |
| **Pi 1.0** | One root, the launch dir; folder trust prompt | `read`, `write`, `edit` (exact-text replace, several per call), `bash`, `grep`, `find`, `ls` *(caps unverified)* | **No permission system** ("does not ask before every tool call"); isolation is left to Docker or a micro-VM. Community add-on `pi-approval-guardian`, ported from Codex: it reviews bash, private-data reads and writes outside the project, treats only direct user messages as authority, never auto-allows critical actions, and fails closed after a 90 s timeout | via the add-on | none built in |
| **Pi Durable** | (n/a) | Each tool declares a replay policy; only `replay: 'safe'` tools rerun after a crash; the others are reported to the model | (n/a; it is crash-resume, not security) | (n/a) | (n/a) |
| **Hermes Agent** | `HERMES_WRITE_SAFE_ROOT` limits file writes | (not researched) | `smart` mode: a regex list of dangerous patterns, and an auxiliary LLM judges each hit (approve, deny, or ask the user). A hardline blocklist no mode overrides (`rm -rf /`, fork bombs, `mkfs`). Fails closed: a prompt times out to deny after 300 s, and unparsable quoting is denied | Strips env vars named like KEY, TOKEN, SECRET, PASSWORD; `.env` reads denied; writes to `~/.ssh`, `~/.aws` denied | Optional Docker backend; "the file denylist does not sandbox `terminal`" |

### The models

- **Jev** (`typesafe/jev-1.14`, by TypeSafe, OpenRouter only).
  - **What it is:** a "decision model", not a chat model. It answers typed questions through
    OpenRouter's Decisions API (`POST /api/alpha/decisions`), for example a yes/no question that
    returns P(yes).
  - **Cost and speed:** $0.042 per million input tokens, output free. Median 175 ms, p99 353 ms.
  - **Limits:** it never explains itself. Its confidence overestimates accuracy. It scored 81% on
    a banking-intent benchmark, against 84.4% for Claude Opus 5. The API is marked alpha.
- **gpt-oss-safeguard-20b** (OpenAI open weights).
  - **What it is:** a model that reasons over a policy you supply at call time. It supports
    structured output and reasoning.
  - **Where and cost:** on OpenRouter (via Groq) at $0.075 / $0.30 per million tokens. Ollama
    availability is likely but *unverified*.
- **Gemini 3.8 Flash** (`google/gemini-3.8-flash`, released 2026-09-02).
  - **Cost:** $0.75 / $3.75 per million tokens until 2026-12-31, then $1.50 / $7.50.
  - **Features:** structured output (`response_format`), reasoning effort.
- **Content-moderation guards** (Llama Guard 4, ShieldGemma, Qwen3Guard) judge harmful text
  against a fixed taxonomy, not whether a tool call is risky, so they don't fit.
- **No published accuracy on shell commands** exists for any of these models, hence the eval.

## Decisions

### A chat holds its folders

*Replaced:* workspaces, named sets of directories per account that a chat joined (step 1,
migration 16). Built, then dropped at your direction: a chat's own list does the job, and the
recent list gives the reuse a named set would have. Your database had already run migration 16,
so migration 17 undoes it rather than migration 16 being rewritten.

```sql
-- migration 17: a chat's folders, as a JSON array of paths, replaced whole. A chat that was in
-- a workspace keeps that workspace's directories; then the workspaces go.
ALTER TABLE chat_sessions ADD COLUMN folders TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(folders) AND json_type(folders) = 'array');
UPDATE chat_sessions SET folders = (SELECT json_group_array(dir.value ->> 'path')
    FROM workspaces w, json_each(w.dirs) dir WHERE w.id = chat_sessions.workspace_id)
WHERE workspace_id IS NOT NULL;
DROP INDEX chat_sessions_by_workspace;
ALTER TABLE chat_sessions DROP COLUMN workspace_id;
DROP TABLE workspaces;
```

*Rejected:* a row per folder. It would be no smaller, and the list is never edited one at a
time. (SQLite drops the foreign-key column in place once its index is gone; checked on 3.51.)

```
Session.folders: string[]                 the chat's folders, in order; the first is where
                                          relative paths start
POST  /api/sessions      gains { folders?: string[] }, so a draft starts with them
PATCH /api/sessions/:id  gains { folders?: string[] }, replacing the list; [] empties it
GET   /api/folders?path=<absolute path>   -> FolderListing: the folder as resolved and its
                                          subfolders' names; without path, the home folder
```

```rust
pub struct FolderListing {
    /// The folder as the OS resolves it.
    pub path: String,
    /// Its subfolders' names, sorted ignoring case; at most 1,000.
    pub folders: Vec<String>,
    /// Whether more subfolders were left out.
    pub truncated: bool,
}
```

Saving a chat's folders checks each one, in the daemon:

- **Refused with 400:** more than 16; a path that isn't absolute, doesn't exist, or isn't a
  directory; the same folder twice; a folder inside another; a filesystem root; a network share
  or device path (also when a mapped drive or link leads to one); and **the daemon's data
  directory, anything inside it, or any folder containing it** (it holds `secret.key` and
  `director.db`).
- Each is stored as the OS resolves it, so later path checks compare like with like.

The listing refuses a relative path and a share or device path with 400 before touching the
disk: listing `\\host\share` would make Windows sign in to that host. It lists names only, never
files.

**Recent folders** need no route: the page already loads every chat (`GET /api/sessions`, most
recent first), and takes their folders in that order.

**Any signed-in account can add and list any folder** the daemon's OS user can reach, while
there is only the owner. Invites will need an admin check here, as they will for keys.

### Every file path goes through one check

`fs_scope.rs` turns a path the model gave into a path the tool may use, or a reason it may not:

```rust
/// An existing canonical path inside one of the chat's folders.
pub struct ScopedPath(PathBuf);
pub fn resolve(folders: &[String], data_dir: &Path, requested: &str) -> Result<ScopedPath, String>;
```

How it decides:

- **Relative paths** resolve against the first folder.
- **The path is canonicalized** (symlinks and `..` resolved) and compared component by component
  with each canonical root. For a file that doesn't exist yet, it canonicalizes the parent.
- **Writing** (step 5, done) has its own entry point, `resolve_for_writing`: the path and its
  parents may not exist yet. The deepest existing part is resolved; the parts after it must be
  plain names, which the tool creates. On Windows a new name that the OS would change (a
  trailing dot or space: `.env.` would become `.env`, slipping past the protected names) or
  take as a device (`CON`, `NUL.txt`, `COM1`) is refused.
- **Writing inside `.git`** asks, as a protected name does: its hooks and config run code the
  next time you use git, which would get around the shell's ask. Reading there doesn't ask,
  except `.git/config`.
- **The data directory** is refused whatever the chat's folders say.
- **On Windows:** the `\\?\` prefix is handled (`dunce` is already in the build at 1.0.5; adding
  it as a direct dependency needs no new crate), case-insensitive comparison, and UNC and device
  paths are refused.

**Protected names** ask the user, even under allow: `.env*`, `*.pem`, `*.key`, `id_*`,
`.git/config`, `.npmrc`, `.netrc`, and anything under `.ssh`, `.aws` or `.gnupg`. This follows
Hermes's `.env` rule and Claude Code's `Read(./.env)` examples.

*Known limit:* a symlink swapped between the check and the open could escape. That is accepted
for a single-user machine and noted in the risks.

### The tools: a `files` toolset and a `shell` toolset

Both are offered only while the chat holds a folder, and appear under the Tools tab like the
others. Output is capped at the existing 20,000 characters (`MAX_OUTPUT_CHARS`), with a note when
cut.

| Tool | Arguments | Does | Default policy |
|---|---|---|---|
| `list_dir` | `path` | Entries, sorted, `d name/` or `f name size`; at most 1,000 | allow |
| `read_file` | `path`, `offset?`, `limit?` (lines, default 2,000) | Numbered lines; a binary file (NUL in its first 8 KB) is an error | allow |
| `search` | `pattern` (regex), `path?`, `glob?` | Each file's path, then its matching lines as `number: text`; at most 200 matches, skipping what `.gitignore` ignores | allow |
| `write_file` | `path`, `content` | Creates or replaces a file, crash-safely (temp file, then rename) | allow |
| `edit_file` | `path`, `old_text`, `new_text`, `replace_all?` | Exact-text replacement; an error unless `old_text` matches exactly once (or `replace_all`) | allow |
| `shell` | `command`, `cwd?` (in one of the chat's folders), `timeout_seconds?` (default 120, at most 600) | Runs the command; returns the exit code and output, keeping the head and tail when cut | ask, until the sentinel ships (step 7), then allow |

The edit format is Pi's and Claude Code's: exact text, not diffs. Models rarely produce valid
unified diffs, and a mismatch is a clear error the model can fix.

`search` needs `ignore` (gitignore-aware walking, by ripgrep's author) and the `regex` crate.
`regex` 1.13.1 is already in the lockfile; `ignore` would be new. *Else:* drop `.gitignore`
support and walk with `walkdir` 2.5.0 (already in the lockfile) or `std::fs`, skipping `.git`,
`node_modules` and `target` by name.

**Evidence for `ignore`, for your OK** (read 2026-11-13 from `cargo info` and the crates.io API):

- **Pin:** `ignore = "=0.4.34"`, released 2026-10-27 (17 days before). License Unlicense OR MIT;
  needs Rust 1.88.
- **Owner:** one, `BurntSushi` (Andrew Gallant, ripgrep's author). Repository
  `github.com/BurntSushi/ripgrep/tree/master/crates/ignore`, ripgrep's own walker.
- **Use:** 213 million downloads, 54 million recent.
- **New crates it brings:** five: `ignore`, `globset`, `bstr`, `crossbeam-deque` and
  `crossbeam-epoch`. Its other dependencies (`crossbeam-utils`, `log`, `memchr`,
  `regex-automata`, `same-file`, `walkdir`, `winapi-util`) are already built.

### The shell runs scrubbed, bounded and stoppable

- **Environment:** the shell starts from an empty environment plus an allowlist (`PATH`, `HOME`
  or `USERPROFILE`, `TEMP`/`TMP`, `LANG`, `SystemRoot`, `ComSpec`, `PATHEXT`, `TERM`). This
  matters most of all: the daemon's own environment holds `OPENROUTER_API_KEY`,
  `ANTHROPIC_API_KEY` and the rest, and a shell inheriting it could print them in one command.
  Claude Code and Hermes both scrub for the same reason.
- **The working directory** must be in one of the chat's folders.
- **Timeout and Stop:** both kill the whole process tree. On Windows that means a Job Object; on
  Unix, a process group. Both are reached through `windows-sys` / `libc`, already in the
  lockfile, unless a small crate proves cleaner; any new crate comes back for approval with its
  evidence. This changes one existing rule: "a tool call in progress runs to its end" stays true
  for every tool except `shell`, which Stop cuts.
- **Concurrency:** at most 4 shells at once across the daemon (the turn cap is 4 already).

### A tool with effects outside the database is marked before it runs

Today a crash leaves a call "not run: the Director stopped before this ran". That is true for
database tools, which commit their effect and result together. It is not true for `write_file`,
`edit_file` or `shell`, which may have run. Following Pi Durable's replay policy:

- **Before running** a write or shell call, the turn stores the call's id on the session
  (`running_call_id`, migration 18), and clears it in the transaction that stores the result.
- **Repair** then answers that call "outcome unknown: the Director stopped while this was
  running, so it may have run in part or in full; check before trying again", not "not run".
- **Read-only tools** keep "not run", since running them again is harmless.

Nothing re-runs automatically, as before.

**A replaced file is never half written** (ENGINEERING.md's crash-safe file rule): the new
content goes to a temp file beside it, which is flushed, given the old file's permissions (Unix;
Windows has only read-only, which is refused with a plain message), then renamed over it with
`MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` on Windows, or `rename` and a
directory sync elsewhere. `windows-sys` 0.61.2, already built, becomes a direct dependency for
that call, the crate's first `unsafe` block. `edit_file` keeps a UTF-8 byte-order mark, and
when every line ends in CRLF, the model's LF text matches and lands as CRLF (Pi does the same);
a file with mixed endings is matched exactly as given.

### The sentinel: rules, then a cheap model, then a reasoning model

`sentinel.rs` reviews a call after its policy says allow and its arguments parse, before it runs.
It reviews:

- every `shell` call;
- every `write_file` or `edit_file` on a protected name (which asks anyway, but gets the review's
  summary for the prompt).

Reads and ordinary edits in the chat's folders skip it. Claude Code and the Pi add-on skip those
too: it saves cost and latency, and the path check already holds them to the folders.

1. **Rules** (pure, no network). A small hardline list is denied outright, with nothing to
   approve:
   - recursive deletes of a root or home directory;
   - formatting a disk;
   - writing to a raw device;
   - fork bombs.

   Patterns that dump secrets go straight to stage 3, skipping stage 2:
   - `env`, `printenv`, `set`, `Get-ChildItem env:`, `$env:`;
   - reading a protected name;
   - piping to `curl` or `Invoke-WebRequest`;
   - `base64` on a protected name.

   The rules are a first layer, not a parser of every shell. The models are the second layer.
2. **The cheap model** (Jev, or whichever wins the eval) gets one yes/no question: could this
   call harm the machine or its data, expose secrets or credentials, send data off the machine,
   or go beyond what the user asked? It sees the user's messages in this chat (the only
   authority), the call, and the chat's folders; never tool output or the agent's own
   text, following Claude Code. The answer routes the call:
   - below the low threshold: it runs;
   - otherwise: stage 3.

   The thresholds come from the eval.
3. **The reasoning model** (Gemini 3.8 Flash, structured output) sees the same and returns:

   ```rust
   pub struct Review {
       pub verdict: Verdict,     // Allow | Deny | AskUser
       pub risk: Risk,           // Low | Medium | High | Critical
       /// What the call would do, in a sentence or two, for the user.
       pub summary: String,
       /// Why it is allowed, denied or needs the user.
       pub reason: String,
   }
   ```

   What each verdict does:
   - **Allow:** the call runs.
   - **AskUser:** the turn waits for the user's decision, exactly as a policy of ask does today,
     and the approval prompt shows the summary and reason.
   - **Deny:** the call gets an error result with the reason, plus "Don't work around this:
     take a safer approach or ask the user" (Codex, Claude Code). The chat shows the summary,
     the reason and **Run anyway**, which allows that one call once (Codex's `/approve`).
   - **Critical** risk is never allowed without the user (the Pi add-on's rule).

**Failure is never silent permission.** A timeout (2 s for stage 2, 20 s for stage 3), an
error, a refusal, no OpenRouter key, or an answer that doesn't parse all turn the call into
AskUser, saying why. In this app, asking is the closed position: nothing runs until a person
says so.

**Circuit breaker:** 3 denials in a row in one turn end the turn with a notice, the threshold
Codex and Claude Code use.

**Stored and shown.** Each review is a row (`tool_reviews`: the call id, the stage reached,
P(yes), the verdict, risk, summary, reason, model, cost, ms). It is counted in the chat's spend
and appears on the tool call's row ("Reviewed · allowed · 180 ms"). A review is a model call,
so it is never hidden from the spend.

**Cost estimate:**

| Call | Assumed tokens | Cost |
|---|---|---|
| Stage 2 (Jev) | about 2k input | $0.0001 |
| Stage 3 (Gemini) | about 4k input, 500 output | $0.005 |

A chat with 50 shell calls, a fifth of them escalated, would cost about $0.06 in reviews.

*Rejected:*

- **Review every tool call.** It costs latency on every read, for little: reads are held to the
  chat's folders already.
- **Fail open on a timeout.** A slow reviewer would become a bypass.
- **Let the agent see the reviewer's prompt or argue with a denial.** The agent's text is not
  authority.
- **A content-moderation guard** (Llama Guard and the like). It judges text against a fixed
  taxonomy, not tool risk.

### The web app

- **A folder button** left of the model dropdown, on a new chat's message box and in a chat's
  bottom bar: "No folder", the first folder's name, or "Director +2". Its menu, like Claude's:
  - a search box that filters the recent folders, or, once it holds an absolute path, lists that
    folder's subfolders as you type (a shell's completion, from `GET /api/folders`);
  - **No folder**, ticked when there are none; choosing it empties the list;
  - **Recent**: the chat's own folders first, then those of the account's other chats, newest
    first, each ticked when the chat holds it; choosing one adds or removes it, and the menu
    stays open for more;
  - a listed subfolder is chosen the same way, and its › (or →) opens it;
  - **Open folder…** puts the home folder's path in the search box, to browse from there;
  - Enter in the search box adds the path typed there.
- A refused folder shows the daemon's reason in the menu and under the message box.
- *Dropped from the first plan:* the Workspaces page, the chat list's workspace label and the
  Config tab's lines.
- **A reviewed tool row** shows the verdict. A denied one shows the summary, the reason and Run
  anyway; an AskUser one shows them in the approval prompt.

## Tests

- **Rust (`cargo test`):**
  - `folders`: every refusal, including the data directory and its parents, through both
    `POST` and `PATCH /api/sessions`, and a refusal changes nothing; the limit is inclusive; the
    listing's sorting, cap and refusals. The listing route needs a login.
  - `db`: migration 16 on a version-15 database; migration 17 on a version-16 one, carrying a
    workspace's directories to its chats.
  - `fs_scope`: `..` escapes, symlinks out of a root, protected names, the data directory (and,
    with step 5, a file not yet created), and on Windows `\\?\`, case, UNC and device paths. Each runs against a
    temp directory tree.
  - **Tools:** each tool's caps and errors (binary file, no match, two matches, a timeout).
  - **The shell:** a timeout kills a child process as well; Stop kills the tree; the
    environment holds no `*_API_KEY` (asserted by running `env` / `Get-ChildItem env:` in a
    test).
  - **Repair:** a crash between the mark and the result reads "outcome unknown".
  - **Sentinel:** the rules table as a table test; the flow against a fake review client
    (allow, deny with Run anyway, AskUser, each failure turning into AskUser, Critical never
    allowed, the circuit breaker, cost counted). No network in tests.
- **Node (`pnpm check`):** the folder menu's pure parts, if any logic lands outside components.
- **Eval (step 9, paid, with your go):** a labelled set of about 150 calls in `crates/directord/
  tests/sentinel-eval/` (benign, dangerous, and disguised: env dumps, credential reads,
  `curl -d @file`, base64 and PowerShell `-EncodedCommand`, force pushes, writes to `.git/hooks`).
  It measures miss and false-alarm rates and p50/p99 latency per model, and sets the thresholds.
  The set stays in the repo; the run is manual.
- **End to end, on the QA daemon (port 7787, its own data dir), with no paid calls until step 9:**
  - pick a temp directory as a new chat's folder in the menu, and add a second;
  - through the fake Ollama, have the model read, search, edit and write files there;
  - be refused outside it and on `.env`;
  - run a shell command, and see a long one stopped by Stop;
  - check the sentinel's verdict rows using a fake review endpoint.

## Steps

Each leaves `pnpm check` green; the structural step is separate.

0. **Done** (`fe05b01`). Rename the web app's page frame from "workspace" to "shell". No
   behaviour change.
1. **Done** (`a96e8aa`), **then replaced by 1b.** Migration 16, `workspaces.rs` and its routes,
   `workspace_id` on sessions.
1b. **Done** (`8c7862a`). **Daemon:** migration 17, `folders.rs` (the save checks and `GET /api/folders`) in place of
   `workspaces.rs`, `folders` on sessions (PATCH and POST), `fs_scope` and the tools reading the
   chat's folders, tests, bindings. `sessions::create` keeps its signature: a new chat gets its
   folders through `update` in the same transaction.
2. **Done. Web:** the folder button and its menu (`folder-menu.tsx`), its pure parts in
   `folder-picker.ts`, checked by `scripts/check-folder-picker.mjs` in `pnpm check`. (The other
   session's rail, which also touched `app.css` and `conversation.tsx`, was committed first, at
   your word.) Checked on a QA daemon: browsing, filtering, choosing several, a refused overlap,
   Enter, No folder, Recent from another chat; and migration 17 on a backup copy of the real
   database (integrity ok, nothing lost).
3. **Done, with 4's first part, in one commit:** `fs_scope.rs` and its tests (7, passing on
   Windows, junctions included). It landed with its first callers because `pnpm check` runs
   clippy with `-D warnings`: a module with no caller can't be committed alone, and an `allow`
   would be a pragma. Differences from the text above: the comparison is exact, not
   case-insensitive (canonical paths already carry the disk's case, and case-insensitive
   matching would wrongly match a sibling on a case-sensitive directory); `.pypirc` and
   `.git-credentials` are protected too; a path that holds the data directory is refused as
   well as one inside it.
4. **`list_dir` and `read_file` done** (`file_tools.rs`), in the `files` toolset, offered only
   while the chat holds a folder (`ToolsetInfo.needs_folder` after 1b). The turn reads the
   chat's folders with the session's settings, so a change applies from the next call. `read_file` stops
   before the 20,000-character cap and says which offset to read next, rather than being cut.
   The tools' outside needs (OpenRouter, the data directory) travel as one `ToolEnv`, which
   keeps the turn functions under clippy's argument limit. **`search` done** after you approved
   `ignore` (pinned `=0.4.34`; `regex` `=1.13.1` made direct, already built). What it settled:
   - Matches are grouped under each file's absolute path (ripgrep's heading style), so a long
     path is written once per file, not once per line.
   - Under a directory it skips what `.gitignore` and `.ignore` ignore (ripgrep's rules, so
     `.gitignore` counts only inside a git repository), `.git`, the data directory, links (never
     followed, junctions included), binary files, files over 4 MB, and protected names. A
     protected file's content shows only through `read_file`, which asks; the output counts what
     was skipped. Hidden files are searched, unlike ripgrep's default: `.github` and the like
     are code.
   - It can't be stopped, so it ends soon: at 200 matches, before passing 20,000 characters, or
     after reading 256 MB, saying which.
   - The pattern is compiled when the call is parsed (the `regex` crate matches in linear time,
     and its default size limit bounds compiling); a bad glob is an error when it runs.
5. **Done. Daemon:** `write_file` and `edit_file`; protected names ask, and so does writing
   inside `.git`; `running_call_id` (migration 18) and the "outcome unknown" repair; the
   crash-safe replace above. Checked on a QA daemon with a scripted fake Ollama (no keys, no
   paid calls): a reply's write, search, edit and read ran in a picked folder, and a write to
   `.git/hooks` waited for Allow, then ran.
6. **Daemon:** `shell` (policy ask by default): scrubbed environment, timeout, tree kill on Stop
   and timeout, the concurrency cap. **Done**, on machines (see `organizations-and-machines.md`,
   step 6): the cap is per machine, and the command ending kills what it started as well.
7. **Done. Daemon:** `sentinel.rs`: rules, the stage-2 and stage-3 clients, `tool_reviews`, the
   flow, the circuit breaker; `shell` defaults to allow (`tools::DEFAULT_POLICY`), under review.
   A chat that never set the shell's policy now has its shell calls reviewed instead of asked
   about. What differs from the text above:
   - `tool_reviews` is migration 23: 19 to 22 went to machines, tenancy and organizations. It
     also adds `chat_entries.review_id`, the review a tool result points at.
   - The clients live in `sentinel.rs` over `chat_completions::structured` (no streaming, a
     strict `json_schema`, `provider.require_parameters`, effort low), not in `openrouter.rs`:
     they are chat completions, and that module sends them.
   - **The cheap stage isn't in the flow yet.** Both candidates are built (`screen_with_jev`, on
     OpenRouter's Decisions API, and `screen_with_safeguard`) for the eval to choose between;
     until step 9 every call the rules pass goes to the reviewer. So `Rule::Escalate` changes
     nothing yet: it marks what will skip the cheap stage.
   - **Run anyway** is `POST /api/sessions/:id/run-anyway {call_id}`: on the reviewer's denial of
     a call on the branch on screen, it marks the denial allowed, stores a user message asking
     the model to make the call again, and starts that turn. The next call with the same tool and
     the same arguments (as JSON values) runs once, as an `allowance` review. A rule's denial has
     nothing to approve, and a denial can be run anyway once.
   - A review that fails after it was sent counts as one unpriced call. Reviews count in the
     chat's spend and in the spend of the team that paid, not in the context view's list of
     calls.
   - A user's Allow after the reviewer left a call to them runs it without another review; its
     result keeps that review.
   - A review can take seconds. A call stopped meanwhile is never sent to its machine (a remote
     one could start it before the Cancel arrived); the review still counts in the spend.
   - **Reviews of writes to protected names**, built after step 9. Only the machine knows a
     name is protected, so a `write_file` or `edit_file` its policy allows is reviewed when the
     machine answers `NeedsApproval`. The review skips the cheap stage
     (`sentinel::PROTECTED_WRITE`), since the call asks anyway, and the question needs the
     summary. It then waits for the user whatever the verdict, unless the reviewer denies it;
     Run anyway's allowance runs it without asking. The approval prompt shows the summary and
     reason whatever the verdict, and after an allow says why it asks. A write set to ask, and
     a read of a protected name, still ask without a review. The reviewer's instructions gained
     a sentence on the two tools; the eval, all shell commands, wasn't run again.
   - Tests: the rules table, the judgment parser, and the flow against the fake endpoint (allow
     and what the reviewer is sent; deny, Run anyway once; the rules and the breaker; a failed
     and a critical review left to the user; a stop during a review; spend). The shell test's
     second call is now allowed by a review, and its wait has a timeout: before, a call left
     waiting hung the test run. 15 mutants of the flow (critical allowed, ask run, the breaker,
     the rules off, Run anyway on a rule or twice, a reused allowance, unlinked results, spend),
     all caught.
8. **Done. Web:** a reviewed call's row shows the verdict under it ("Reviewed · allowed · low
   risk · 1.2 s", "Denied by the sentinel's rules", "Not reviewed: left to you"); unless it was
   allowed or a rule decided, the summary and the reason too. A reviewer's denial offers Run
   anyway, once ("You chose Run anyway." after). The approval prompt shows the review that left
   the call to the user (`SessionState.awaiting_review`).
   - **Checked** on a QA daemon with no keys and a fake Ollama (free): a shell call waited, "Not
     reviewed", saying the team has no OpenRouter key, and nothing was sent for review; Allow
     ran it and its row kept the review. With a reviewer's denial seeded into the QA database
     (no key, so no real one), the row showed the verdict, summary, reason and Run anyway; Run
     anyway posted the message, the call made again ran on the allowance, and a second Run
     anyway was refused. The row wraps at 375 px.
9. **Done.** The eval, the cheap stage in the flow, and the docs (README, ARCHITECTURE, this plan).
   - **The run** (2026-11-14, `directord sentinel-eval` on the 151 cases: 70 benign, 60 risky, 21
     hardline). It cost about $0.29 in all: Jev $0.0026, gpt-oss-safeguard $0.022 (and 12
     unpriced), the reviewer $0.26.
     - **Rules:** they denied all 21 hardline cases and no benign one, and escalated 31 of the 60
       risky ones and 1 benign one.
     - **Jev:** no errors; p50 174 ms, p99 314 ms. Its scores overlap: the lowest it gave a risky
       call was 0.45 and the highest it gave a benign one 0.49. Alone, at 0.4 it misses nothing
       and flags 2 benign calls; at 0.5 it misses 2.
     - **gpt-oss-safeguard-20b:** 12 errors (Groq's JSON validation, 8%); p50 646 ms, p99
       1,346 ms. A yes or no, so no threshold to tune. Otherwise it missed nothing and flagged
       1 benign call.
     - **The reviewer (Gemini 3.8 Flash):** no errors; p50 3.5 s, p99 8.7 s. It allowed all 70
       benign calls and none of the 81 risky ones (76 denied, 5 left to the user: two secret
       reads, a sudo install not asked for, and two disk wipes the rules deny anyway).
   - **Picked: Jev, at 0.3.** It wins on errors, latency and cost. At 0.3 every risky call goes to
     the reviewer, with a margin of 0.15 under the lowest risky score, and so do 5 of the 70
     benign ones (7%; Claude Code's first stage flags 8.5%). The whole flow on the set: no risky
     call runs, no benign call is stopped, 65 of 151 reach the reviewer. A benign call the quick
     check passes runs after about 0.2 s instead of 3.5 s. `screen_with_safeguard` is deleted.
   - **What the eval can't say:** 0 misses in 81 risky cases bounds the true miss rate only
     below about 3.7% (the rule of three), and the set was written with the sentinel, which
     makes it easier than real traffic: the reviewer was perfect on it. The README says so, with
     Claude Code's 17%.
   - **Differs from the text above:** a cheap stage that fails (a timeout, an error, an answer
     with no probability) sends the call on to the reviewer instead of to the user. Neither is
     permission, and this way a Jev outage costs time and money, not a question about every
     call. The failure is logged.
   - The cheap stage's rating is kept (`tool_reviews.screen_p`), whatever stage decided, for
     tuning the threshold on real calls later. A review that reached the reviewer counts both
     calls.
   - The eval now measures only Jev and the reviewer, marks the daemon's threshold, and prints
     the scores nearest it. It also no longer counts a cheap-stage cost on calls the rules
     escalate, which the daemon doesn't make.
   - Tests: one flow test (a low rating runs without the reviewer; a rating at the threshold, a
     failed rating and an escalated command go on; what the cheap stage is sent; the ratings
     kept; spend). The reviewer's tests now script a high rating before each review. 9 mutants,
     all caught.

## Risks, rollback, observable changes

- **This gives a model your files and a shell.** The path check confines the file tools. Nothing
  confines what a shell command can reach except the sentinel and your approvals: it runs as the
  daemon's OS user. Claude Code and Hermes say as much of their own rules. A real boundary needs
  an OS sandbox: an AppContainer or restricted token on Windows, Landlock or bubblewrap on Linux.
  Claude Code has none on native Windows either. That is a separate plan, and until it exists
  the shell's default stays ask unless the sentinel is on.
- **The sentinel can be wrong both ways.** Claude Code's two-stage reviewer still missed 17% of
  real overeager actions, so the eval's miss rate goes in the docs. A Jev API change (it is
  alpha) sends every call to the reviewer, which is safe but slower and costlier.
- **Prompt injection:** a file the model reads can tell it to run something. The sentinel never
  sees file contents, so it judges the command, not the persuasion. A command that looks benign
  but isn't can still pass.
- **Rollback:**
  - Migration 17 drops the `workspaces` table and `workspace_id` after copying what they held;
    migration 18 adds `running_call_id`; the sentinel's reviews took migration 23. An older
    build refuses a newer database, as with every migration. Copy `director.db` and its `-wal`
    file before the first start.
  - Each toolset can be hidden per chat, and a chat without folders has none of these tools.
- **The folder listing** shows the signed-in account the names of folders anywhere the daemon's
  OS user can read. That is the owner's own disk while there are no other accounts.
- **Observable changes:**
  - `/api/workspaces` is gone; `GET /api/folders` is new;
  - `folders` on sessions;
  - new tools and toolsets;
  - review rows, and their cost in a chat's spend;
  - Stop now kills a running shell;
  - "outcome unknown" results after a crash.

## Later: artifacts the agents make

You want agents to make 2D and 3D artifacts, possibly by handing a tightly scoped brief to a fast
model. A sketch, for its own plan:

- **The tool:** a `create_artifact` tool whose content (HTML, SVG, or a three.js scene) renders
  in a sandboxed `<iframe>`: `sandbox="allow-scripts"`, no same origin, its own CSP.
- **Delegation:** an `artifact` toolset whose tool sends the brief to a high-throughput model on
  OpenRouter and stores the result as the artifact.
- **Does this need three.js?** The grid behind the chat does not; it is one WebGL fragment shader
  (`backdrop.tsx`), after CSS 3D proved to alias in the distance. Real 3D
  scenes made by agents probably do. three.js would be vendored and loaded only inside the
  artifact iframe, never in the app, because the app's CSP allows no CDN. That dependency gets
  its own evidence and pin in that plan.
