# A new folder for a hire

Status: **approved as planned, built, pushed and deployed** (2026-11-19 UTC; see Progress). This plan
follows from chat 12's papercut
`papercuts/hire-folder-discovery`. The papercut's first ask, `agents_overview` listing the folders each
machine shares, is already built on branch `chat-12-fixes` (3d62d07). This plan covers its other two asks.

## Goal

The Director, in a chat with no folders, needed a scratch folder for a throwaway job on TOWER and
on fedora. It couldn't make one:

- `agents_delegate` refuses a folder that doesn't exist ("C:\dev\director-tooltest does not
  exist").
- The Director has no file or shell tools.

So it gave the worker all of `C:\dev`, where the user's real repositories are, and asked it to stay in a
subfolder. That gave the hire far more reach than the job needed.

Done means: a hirer can hire an agent into a **new, empty folder** that it names inside a shared folder. The hire
works in that folder alone, unless the hirer also gives it others. The hirer doesn't need to give it a parent
folder it doesn't need.

## What exists already (read from the code)

- **Hiring checks folders on the machine.** `Chat::hire` (`chat/hiring.rs`) sends the given `folders` to
  the hire's machine as `Op::CheckFolders` (`Chat::check_folders` in `chat.rs`). The machine resolves each
  folder and refuses:
  - a missing folder;
  - one it doesn't share;
  - a filesystem root;
  - its own data folder;
  - overlaps;
  - more than 16 folders.

  The check is in `director-machine/src/folders.rs`, `check`. A hirer may already name **any existing
  folder** its machine shares, without asking anyone.
- **The machine already makes folders.** `Op::MakeFolder { parent, name }` is the web folder menu's New
  folder (`folders::make_folder`). It makes one level only, and refuses:
  - a parent the machine doesn't share;
  - anything in its data folder;
  - an existing folder, so two requests can't both make it;
  - a name that isn't one plain part.

  It waits while the machine is locked (`needs_unlock`). The web route is
  `POST /api/machines/:id/folders` (`machines.rs`, `make_folder`), on the caller's own machines only. That
  is the same set a hire can be on (`machine_named`).
- **Protected names are checked on every file call, wherever the folder is.** `.ssh`, `.aws` and `.gnupg`
  anywhere in a path, secret-looking file names, and writes inside `.git` are checked against the folder's
  path (`fs_scope::is_protected`), and those calls go to the user. A new folder doesn't change that.
- **This computer serves only the operator,** and nothing on a server with a public URL
  (`Machines::this_computer_refusal`).

## Options and picks

### 1. How a hire gets a folder that doesn't exist yet

| Option | For | Against |
|---|---|---|
| **A. `new_folder: {parent, name}` on `agents_delegate`** (pick) | It is exactly `Op::MakeFolder` and the web's New folder: no protocol change, no machine update, no path parsing on the server. The model says outright that it wants a new folder. | One more field on `agents_delegate`. |
| B. `create_folders: true`, which makes any folder in `folders` that's missing (the papercut's wording) | Reads naturally. | The server is on Linux and TOWER is Windows, so splitting `C:\dev\x` into a parent and a name needs per-OS parsing on the server, or a new op that every machine has to update for. A typo in a path quietly becomes a new folder. |
| C. A scratch folder every machine always shares, such as `~/.director/scratch/<agent>` (the papercut's third ask) | No new field. | It shares a folder the machine's owner didn't share. `director-machine share`, run on the machine itself, is where the owner draws that line. Every machine would need an update, and the folders would need a rule for cleaning them up. |
| D. A general `folders_make` tool | Any agent could use it. | A new tool, toolset, policy and manual entry, when only a hirer with no folders needs it, and only for a hire. An agent with folders already makes subfolders with its file or shell tools. |

A covers C's use case without widening anything: you share one scratch folder per machine yourself
(`director-machine share ~/director-scratch`), and the Director makes one folder inside it for each job.

### 2. What decides whether the folder may be made

- **Pick: `agents_delegate`'s own policy, and nothing more.** A new, empty folder `parent/name` gives the hire
  less reach than naming `parent` itself, which a hirer can already do without asking. On disk it is one empty
  folder, in a folder the machine shares and outside its data folder. A locked machine refuses it. You can set
  `agents_delegate` to ask in the Director's tool settings.
- Rejected: asking the user every time. It would add a new kind of ask for something that isn't a tool call,
  only to guard an action that grants less than what is allowed today.
- Rejected: counting it as the hirer's `file_write`. The Director has no file tools, so this would always be
  denied.

### 3. `new_folder` together with `folders`

- **Pick: allowed.** The hire works in the new folder and in the given ones, for example a scratch folder
  plus a repository it reads.
- With `new_folder`, the hirer's own folders are **not** added by default. The point is to give the hire
  less reach.

### 4. When the folder is made

- **Pick: last, after every other check passes** (type, role, depth, machine, the given folders, model,
  harness, tools), and just before the hire is stored.
- If the folder were made first, a refusal for something else, such as a wrong model name, would leave the
  folder behind. A retry with the same `new_folder` would then fail with "already exists".
- Three things can still leave the new empty folder behind with no hire, and each result says so:
  - The full folder check after making finds the new folder overlapping a given folder (`parent` is a given
    folder or inside one).
  - The machine doesn't answer in time.
  - A Stop pauses the hirer meanwhile.

## The flow, in `Chat::hire`

1. Parse (`tools.rs`). `new_folder` is refused together with `agent`, like the other options that only apply
   to a new hire. Unknown keys inside it are refused.
2. Folders. If `folders` is given, check it as today. Without `folders`: when `new_folder` is given the list
   is empty, and otherwise it's the hirer's own when on the same machine, as today.
   - If `folders.len() + 1 > MAX_FOLDERS` with `new_folder`, refuse before anything is made.
   - The harness check counts `new_folder` as a folder.
3. All the other checks, unchanged.
4. **Make it.** Call `Chat::make_folder(user, machine, new_folder)`: `Op::MakeFolder` on the hire's machine,
   with `FOLDER_TIMEOUT` (10 s). It returns the folder as the machine resolves it, or a message for the
   model:
   - Refused by the machine (exists, not shared, bad name, data folder, or an older director-machine that
     says to update): the machine's reason. For "already exists" it adds "; give it in folders instead".
   - Locked: `NOT_RUN_LOCKED`, already worded for a model.
   - No answer: "outcome unknown: TOWER didn't answer in time, so the folder may or may not have been made;
     hire again with it in folders if it was" (`unanswered_tool`'s wording).
   - Offline or busy: `unavailable`.
   - This computer: refused first, as `check_folders` does.
5. Check `folders + [made]` again with `check_folders`. This catches an overlap and stores the paths as
   resolved. On failure: "made <path>, which stays; <why>".
6. Store the hire, unchanged. If paused meanwhile: `PAUSED_MEANWHILE` plus " (made <path>, which stays)".
7. The result is today's line: "Hired worker #14 (…) on TOWER in C:\dev\scratch\job, …". It starts with
   "Made C:\dev\scratch\job. " so the hirer knows the folder is new.

## Interfaces

```rust
// tools.rs
pub struct NewAgent {
    // ...existing fields...
    /// A folder to make for it on its machine (`Op::MakeFolder`), new and empty, which it works
    /// in along with `folders`; the hirer's own folders aren't added. Made after every other
    /// check, so a refused hire leaves none behind but in the cases `Chat::hire` names.
    pub new_folder: Option<machines::NewFolder>,
}
// DelegateArguments gains `new_folder: Option<machines::NewFolder>` (already
// `deny_unknown_fields`), refused with `agent`.

// chat.rs, beside check_folders
/// Makes `folder` on `machine` (`None`: this computer) for a hire (`Op::MakeFolder`): the new
/// folder as the machine resolves it, or why not, as a message for the model.
async fn make_folder(&self, user: UserId, machine: Option<&OnMachine>, folder: NewFolder)
    -> rusqlite::Result<Result<String, String>>;
```

It reuses `machines::NewFolder {parent, name}`, the web's New folder input, because the meaning is the same.
There is no schema change, no protocol change and no new dependency.

`agents_delegate`'s schema gains:

```json
"new_folder": {
  "type": "object",
  "properties": {
    "parent": { "type": "string", "description": "An existing folder inside one the machine shares (agents_overview)." },
    "name": { "type": "string", "description": "The new folder's name: one part, no separators." }
  },
  "required": ["parent", "name"],
  "additionalProperties": false,
  "description": "A new, empty folder to make on that machine for it to work in, with any folders. Refused if it already exists. Without folders, it works in this one alone."
}
```

The manual (`docs/manual/roles-and-hiring.md`, Hiring) gets one bullet saying the same, plus an example: a
scratch job in `new_folder` inside a shared scratch folder.

## Tests and the end-to-end check

All tests are in `chat.rs`'s and `tools.rs`'s `mod tests`, next to the existing hiring and folder tests:

- **`tools.rs`:**
  - `new_folder` with `agent` is refused ("with agent, give only brief and budget_usd").
  - An unknown key inside `new_folder` is refused.
- **`chat.rs`, a new test.** It uses the stand-in machine Laptop, served in-process sharing only `remote/`,
  the same fixture as `a_chat_on_a_machine_works_in_its_folders_there_and_says_when_it_is_offline` (`chat.rs:12640`). A foreman hires
  on Laptop with `new_folder {parent: remote/ws, name: "job"}`:
  - The folder exists on disk.
  - The hire's stored folders are exactly `[remote/ws/job]`, resolved, without the hirer's folders.
  - The result starts with "Made".

  Reverting the feature fails this test, because the unknown field would be refused.
- **The same test, refused calls in one reply** (the pattern of `a_hire_that_cant_be_says_why_and_hires_no_one`):
  - An existing name: refused with "already exists; give it in folders instead". No hire is made.
  - A parent Laptop doesn't share: "isn't shared on this machine". Nothing is made.
  - An unknown `type` with a `new_folder`: refused for the type, and **the folder doesn't exist**. This is the
    ordering check: it fails if the folder is made before the other checks.
  - `folders: [ws]` plus `new_folder` in `ws`: the overlap error says the folder was made and stays. No hire
    is made.
  - 16 folders plus `new_folder`: refused, and nothing is made.
- **Locked machine:** I will check in step 1 whether the in-process stand-in can be locked. If it can't, the
  locked case is covered only by the end-to-end check.
- **End-to-end, free.** I'll set up a QA daemon on port 7787 with its own data folder, never the real one. A
  director-machine joins it from a temporary config (`DIRECTOR_MACHINE_CONFIG`) and shares one temporary
  folder. A fake model answers the Director's turn with `agents_delegate` plus `new_folder`. Then I check:
  - the folder on disk;
  - the hire's machine and folders, as the server's sessions API returns them;
  - that the same call again says it already exists;
  - with the machine locked (`director-machine lock on`), that the call is refused with the locked message.

  Afterwards, I stop everything and delete the temporary folders.
- `pnpm check` before reporting done.

## Steps

1. **One behavioral commit, about 230 lines with tests:**
   - `new_folder` on `agents_delegate`: parsing, schema and description;
   - `Chat::make_folder`;
   - the reordered make step in `hire`;
   - the manual;
   - the tests above.

   Nothing here is purely structural, so there is no refactor commit. `pnpm check` must pass.
2. The free end-to-end check (no commit).
3. Merge `chat-12-fixes` into `direct-providers`, push and deploy. **Each waits for your OK.** New tool
   descriptions reach new chats only.

## Risks

- **A model fills your shared folders with empty folders.** Each one comes with a hire, which needs a
  budget. Each shows in the hire's place line and on the Agents page. Remove one by hand, or with an agent's
  file tools.
- **A made folder stays when the hire then fails** (an overlap, no answer, or a Stop). It is empty, and the
  result names it.
- **This is a new path for a model to write to a disk without a file-tool call.** Option 2 explains why that
  widens no one's reach. It still goes through `agents_delegate`'s policy, the machine's shares, the lock and
  the data-folder refusal.
- **An older director-machine** refuses `MakeFolder` with its own "update" message. MakeFolder shipped with
  machine trust (2026-11-16), and TOWER and fedora were updated on 2026-11-19.

## Rollback

Revert the commit. Folders already made stay, and they are empty or hold a hire's work. There is no schema
or protocol change to undo. A chat created while the feature was live keeps `new_folder` in its frozen tool
list. After a rollback, using it gets "unknown field `new_folder`", which is harmless.

## Observable changes

- `agents_delegate` gains `new_folder`, in new chats only.
- The manual's Hiring section gains `new_folder`.
- A hire's result can start with "Made <folder>."
- Machines now receive `MakeFolder` from hires, not only from the web's New folder.

## Open questions (my pick first)

1. What gates making the folder: **`agents_delegate`'s policy only**, or ask the user every time?
2. `new_folder` with `folders`: **allowed**, or only on its own?
3. The interface: **`new_folder: {parent, name}`**, or the papercut's `create_folders: true`?
4. A scratch folder: **not built.** You share one per machine yourself (`director-machine share
   ~/director-scratch` on fedora, and for example `C:\dev\scratch` on TOWER).

## Progress

- 2026-11-19: approved with every pick as written.
- Step 1 built as 7802092 on `chat-12-fixes`: 308 lines added and 35 removed, over the estimated 230.
  The new test in `chat.rs` is 150 of them. Changes from the plan:
  - `Hire::New` is boxed, because `NewAgent` grew past clippy's enum size limit.
  - "Already exists" is told apart by `director_machine::folders::ALREADY_EXISTS` rather than by
    matching a literal.
  - `harness_hire` takes `has_folders: bool`, so `new_folder` counts as a folder.
  - The ordering case refuses a bad model rather than a bad type: the type is checked before
    `folders`, the model after.
  - Checked by making the test fail on purpose: making the folder before the model check, adding
    the hirer's folders, and skipping the second check each fail it.
  - The locked case is a scratch test, deleted after it passed. The stand-in can be locked, but only
    with a passkey registered first, and `director-machine lock on` needs one on the QA account.
- `pnpm check` exit 0 in 135 s (849 directord tests).
- Step 2, the end-to-end check, passed all 11 checks on a QA daemon on port 7787. A real
  director-machine joined from its own config. Checked:
  - the folder is on disk;
  - the hire is on that machine, in that folder alone;
  - its report came back;
  - the same call again says the folder already exists;
  - with the machine stopped, the call says it's offline.

  The QA folder is deleted.
- Step 3, on your "Merge push and deploy", with the chat-12 fixes alone (model picking's eight
  local commits stay local):
  - **Merged** as 39c9a2f onto `origin/direct-providers` (6d06c9a), not into the local branch,
    whose checkout holds another session's uncommitted work.
  - **Two budget tests failed on the merge.** Model picking step 1's tool text (on origin) and
    this branch's text together put a first call just over the foreman's $0.01. Model picking's
    own fix, fc0aee0 (test helpers only: an 800-token reply limit), is cherry-picked as 7593775.
    With it, `pnpm check` exit 0 in 94 s (871 directord tests).
  - **Pushed** `6d06c9a..7593775` to `direct-providers`.
  - **Deployed** 08:24:26 UTC as director-0.1.0-7593775392 by `upgrade.sh` (snapshot
    pre-upgrade-20261119T082426Z.db; rollback: `upgrade.sh` with director-0.1.0-3932658ab7, no
    migrations in between). It also ships what origin held undeployed: model picking step 1
    (8fada0c) and the web rail (6d06c9a).
  - **Checked after deploy:**
    - The new daemon listened 0.17 s after the old one stopped, on the socket.
    - No errors or 5xx in the log.
    - The page, its 10 assets, `/chats`, `/agents`, `/settings` and health answer 200.
    - TOWER and fedora relinked within 1.7 s on their old builds.
  - **Machine builds:** the release's director-machine builds differ from theirs, so the Machines
    page offers an update. It isn't needed: their "already exists" answer is the same text.

## Not in this plan

- Listing a machine's subfolders for an agent. The overview's shared folders were the ask, and a hire can
  list folders inside its own.
- Cleaning up made folders.
- Updating the papercut page on the production wiki. That waits for your OK after the deploy.
