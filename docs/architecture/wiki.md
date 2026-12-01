# The team wiki, the Director's notes and the manual

What agents and people share in the database rather than on a machine: a team's wiki pages, the
Director's notes (which are wiki pages too), and Director's own manual. Part of the
[architecture map](../ARCHITECTURE.md). How agents are told to use them is in the manual itself,
`docs/manual/wiki.md` and `docs/manual/tools.md`.

Code: `wiki.rs`, `notes.rs`, `context.rs` (what a chat is told), `docs/manual/*.md`; the web app's
`routes/wiki.tsx` and `routes/prompt.tsx`.

## The team wiki

Pages a team's people and agents share, in the database, so every member reaches them whatever
machine they use.

- **A page** is a path (lowercase segments of `a-z0-9._-` joined by `/`, at most 200 characters)
  and its text (at most 64,000 characters). A team keeps at most 2,000 pages.
- **Revisions.** Every change is a revision naming who made it, a person or an agent's chat. A
  page keeps its newest 200.
- **Storage.** An org's wikis share one limit, history included
  ([accounts](accounts.md#storage-limits)).
- **The tools.** The `wiki` toolset, in the chat's team, has `wiki_list`, `wiki_read`,
  `wiki_search`, `wiki_write`, `wiki_edit` and `wiki_delete`, which read and edit as the file
  tools do. `wiki_edit` matches by `director_machine::file_tools::replace_text`; `wiki_delete`
  deletes from the revision it read, as a person's `DELETE` does. A change and its result are one
  transaction.
- **Guarded pages.** A model's change (a delete included) to `index`, `agents/*` or `skills/*`,
  which shape what every agent in the team is told, asks the user first whatever its policy, as a
  write to a protected file name does. People edit them freely.
- **For people:** `GET /api/teams/:id/wiki?prefix=`, `GET/PUT/DELETE
  /api/teams/:id/wiki/page?path=` and `GET .../wiki/revisions?path=`. A `PUT` or `DELETE` names
  the revision it was made from, and another one now is a 409, so two people's changes never
  overwrite each other unseen. Only the team's members reach it; anyone else gets a 404.
- **The index.** A chat offered the wiki tools is told its team's `index` page in its system entry
  (8,000 characters at most, cut with a marker), labelled as the team's shared knowledge to
  consult and keep current. A new revision of it comes with the chat's next checkpoint
  ([context](context.md#checkpoints)).
- **Skills and types** in the wiki (`skills/*`, `agents/*`) are in [context](context.md#instruction-files-and-skills)
  and [agents](agents.md#agent-types).
- **The web app's Wiki page** (`routes/wiki.tsx`, from the left strip) lists a team's pages, shows
  one rendered as markdown (as replies are) with an editor, and its history, where a past revision
  shows as written and an agent's change links to its chat.

## The Director's notes

`notes.rs`. Five short notes the Director keeps across every chat with it, as current agents keep
`AGENTS.md` and the like:

| Note | Holds |
| --- | --- |
| `agents` | The user's standing instructions |
| `soul` | Who the Director is: tone, values, boundaries |
| `user` | What it has learned about the user |
| `environment` | The user's machines, folders, accounts, services and conventions |
| `memory` | Decisions, lessons and facts worth keeping |

- **Where.** They are pages under `notes/` in the account's personal team's wiki, so they have its
  revisions, editor and search. The `notes` toolset reaches them from a chat in any team.
- **Size.** A write over 6,000 characters is refused, so the Director condenses. A longer page a
  person wrote is cut there when a chat is told it.
- **Guarded.** A change to `agents` or `soul`, the user's own, asks first whatever its policy,
  from a `notes` tool or a wiki tool.
- **Who is told what** (`notes::told`), in the system entry's account part, with how to keep
  them:

  | Chat | Told |
  | --- | --- |
  | A chat with the `notes` tools | Every note |
  | A chat with the Director without them (a No memory chat) | `agents` and `soul` |
  | A hire, and a project's manager | `agents` and `environment` |
  | A Claude Code or Codex worker | `agents` and `environment`, with its type's text and the machines, appended to its CLI's own prompt at each launch (cut to fit Claude Code's command line) |

- **Precedence.** The `agents` note comes first, and the folders' instruction files win where
  they differ.
- **Changes.** A changed note, or a machine's changed About line, comes with the chat's next
  checkpoint, found by its SHA-256 as an instruction file's change is.
- **The Prompt tab.** `GET /api/prompt?kind=&team=` shows what every new chat of a kind is told,
  built as its prompt is. There the notes, the types' pages and the machines' About lines are
  edited; the project's part and the chat's are named by their pieces, as each chat fills them in.

## The manual

Every team's wiki also has Director's own manual under `director/`: `docs/manual/*.md`, built into
the binary.

- **Served** by `wiki::read` and `wiki::list` beside the team's pages, so the tools, the API and
  the web app reach it as any page (`wiki_list`'s description points to it).
- **Read only.** `wiki::write` refuses to change it: a 400 to a person, and the web app shows it
  read only.
- **What it covers:** roles and hiring, agent types and skills, the wiki, tools, limits,
  compaction and recall, papercuts, and self-fix.
- **Papercuts.** Every chat offered `wiki_write` is told to file what gets in its way as a page
  under `papercuts/` (`context::PAPERCUTS_PROMPT`), which the Agents page counts per team.
- **Self-fix.** `director/self-fix` turns papercuts into draft pull requests. It holds the
  one-time setup (a folder beside the user's clone with a `fix` worktree and a shared build
  folder) and the `papercut-fixer` type the Director installs in the team's `agents/`. That type
  has a worker change the source, runs the checks, has a reviewer review it, then pushes a
  `fix/<name>` branch and opens the pull request.
- **Held to the code** (`wiki.rs`'s tests): each fenced example parses with the parser its info
  string names (`agent-type`, `skill`, or a tool's name for its arguments); each snake_case word
  is a tool, an old name or a word of a tool's parameters; the tools page names every tool; the
  agent types page names each built-in type; each limit it states is the constant's. Each
  paragraph is one line, and the files have LF line ends. Run them with
  `cargo test -p directord manual`.

Plans: `plans/superagent.md`, `plans/unified-director.md`, `plans/self-fix-loop.md`,
`plans/storage-limits.md`.
