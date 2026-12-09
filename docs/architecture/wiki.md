# The team wiki, the Director's notes, memory and the manual

What agents and people share in the database rather than on a machine: a team's wiki pages, the
Director's notes and memory pages (which are wiki pages too), and Director's own manual. Part of the
[architecture map](../ARCHITECTURE.md). How agents are told to use them is in the manual itself,
`docs/manual/wiki.md` and `docs/manual/tools.md`.

Code: `wiki.rs` with `wiki/find.rs` (search) and `wiki/links.rs` (links), `notes.rs`, `memory.rs`
and `memory/` (what's due, the transcript a run reads, its calls' prompts and checks, imports),
`chat/engine/memory.rs` and `memory/import.rs` (the worker), `chat/api/memory.rs`, `context.rs`
(what a chat is told), `docs/manual/*.md`; in `director-machine`, `transcripts.rs`; the web app's
`routes/wiki.tsx`, `routes/wiki-graph.tsx`, `wiki-list.tsx`, `routes/prompt.tsx` and
`director-settings.tsx` (Memory).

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
  `wiki_find`, `wiki_search`, `wiki_write`, `wiki_edit` and `wiki_delete`, which read and edit as
  the file tools do. `wiki_find` ranks pages by words ([search](#search)); `wiki_search` matches a
  regex line by line. `wiki_edit` matches by `director_machine::file_tools::replace_text`;
  `wiki_delete` deletes from the revision it read, as a person's `DELETE` does. A change and its
  result are one transaction. The reads run on the read connections
  ([database](database.md#read-connections)), so a search of a large wiki holds no turn up.
- **Guarded pages.** A model's change (a delete included) to `index`, `agents/*` or `skills/*`,
  which shape what every agent in the team is told, asks the user first whatever its policy, as a
  write to a protected file name does. People edit them freely.
- **For people:** `GET /api/teams/:id/wiki?prefix=`, `GET/PUT/DELETE
  /api/teams/:id/wiki/page?path=`, `GET .../wiki/revisions?path=`, `GET .../wiki/find?q=&prefix=`
  and `GET .../wiki/graph`. A `PUT` or `DELETE` names
  the revision it was made from, and another one now is a 409, so two people's changes never
  overwrite each other unseen. Only the team's members reach it; anyone else gets a 404.
- **The index.** A chat offered the wiki tools is told its team's `index` page in its system entry
  (8,000 characters at most, cut with a marker), labelled as the team's shared knowledge to
  consult and keep current. A new revision of it comes with the chat's next checkpoint
  ([context](context.md#checkpoints)).
- **Project pages.** `projects/<name>` is a project's page, kept by its manager: what it offers
  the other teams and needs from them ([agents](agents.md#briefs-and-reports)).
- **Skills and types** in the wiki (`skills/*`, `agents/*`) are in [context](context.md#instruction-files-and-skills)
  and [agents](agents.md#agent-types).
- **The web app's Wiki page** (`routes/wiki.tsx`, from the left strip) lists a team's pages, shows
  one rendered as markdown (as replies are) with an editor, and its history, where a past revision
  shows as written and an agent's change links to its chat. The sidebar's Search filters the list
  by path and, under it, In pages lists `find`'s hits with their snippets, 250 ms after typing
  stops. A page's `[[path]]` links open in place, a missing page's marked; under the page,
  Linked from lists its backlinks.

## Pages a brief links

A hire follows the pages its brief linked, then the ones its hirer follows and the `projects/`
pages its hirer wrote (`sessions::Settings::pages`,
[agents](agents.md#briefs-and-reports)): its system prompt's chat part tells them after the index
(`context::pages_block`), whole while they're at most 4 pages and 16,000 characters together
(`MAX_TOLD_PAGES`, `MAX_PAGES_CHARS`), then by name, and one not written yet as such. Each page's
revision is in the context snapshot (`ContextSnapshot::pages`), read at every message
(`prompt::followed`): a new one is a checkpoint ([context](context.md#checkpoints)), so the hire's
next message gets a fresh prompt holding it. A chat may also wait on a page with `wake_after`
([agents](agents.md#waking-later)).

## Search

`wiki/find.rs`, `plans/wiki-search-and-links.md`. Migration 70's FTS5 index ranks a team's pages
by words.

- **The index** (`wiki_fts`) holds every team's live pages: its team as `t` and the id (a word no
  page's text is likely to hold, unlike a bare number), its path and its text, porter stemmed, so
  "deploying" finds "deploy". Its content is the view `wiki_live`, not a copy, so snippets read the
  pages themselves; a deleted page keeps its row with `text` NULL, and the view leaves it out, as
  FTS5 needs its content to match the index row for row. Triggers on `wiki_pages` keep it,
  cascades included ([database](database.md#triggers)).
- **A query** names its team as that column, so FTS5 reads only the team's hits, and joins the
  pages on the team as well. Its words are always quoted, so an operator, a column filter or a `*`
  in them is text. A phrase in double quotes stays a phrase, and the last word also matches as the
  start of a word once it has 3 letters.
- **Ranking:** `bm25` with a match in the path worth five in the text; at most 20 pages, each with
  a snippet whose matched words are marked. The manual's pages are built in, so they have an index
  of their own, in memory, made the same way, and come after the team's.
- **A misspelled word.** When nothing matches, each word no page has gives way to the closest term
  in the index's vocabulary (`wiki_terms`): within an edit distance of 1 up to 5 letters and 2
  beyond, compared stem to stem, a swap counting as one edit. The vocabulary is every team's, so a
  term is only taken when the team's pages or the manual have it. The result says which words it
  searched past.
- **Its cost**, measured on a scratch database at the limits (two teams of 2,000 pages, 240 MB of
  text): the index is 85 MB; a page's write updates it in a few milliseconds; a word on every page
  is the slowest search, 136 to 185 ms, a rarer one 30 to 60 ms; the closest-word scan reads the
  vocabulary in about 200 ms.

## Links

`wiki/links.rs`. `[[path]]` in a page, or `[[path|label]]` to show the label, links to page `path`,
which may not exist yet.

- **What counts:** a path that holds no bracket, `|` or line break and passes `check_path`,
  trimmed; never inside a fenced code block or a code span. The web app's parser
  (`markdown.ts`'s `parseMarkdown` with `wikiLinks`) reads the same, and both have the same cases
  in their tests.
- **The table** (`wiki_links`, migration 71) holds each live page's targets by path. `wiki::write`
  replaces a page's links in its transaction, leaving out a link to itself; a delete leaves none,
  and a purge or a team's deletion cascades. Migration 71's Rust step filled it for the pages there
  were (`BACKFILLS`, [database](database.md#the-schema)). Neither it nor the search index counts
  against the wiki's limit: both are made from the pages.
- **What agents see:** `wiki_read` ends a page with `[linked from: …]` (at most 20, then how many
  more), and `wiki_write` and `wiki_edit` name the links that lead nowhere.
- **For people:** a page's `GET` and `PUT` give its `linked_from` and its `missing` links, and
  `GET .../wiki/graph` every live page (the manual's included), every link, and each page a link
  leads to that doesn't exist.
- **The graph** (`routes/wiki-graph.tsx`) is the wiki's first view: `/wiki` with no page opens
  it, and a page's Graph button goes back to it. It shows the pages as
  dots, sized by the pages linking to them, laid out by `d3-force` until it settles
  (`wiki-graph.ts`). `index` is pinned in the middle; the manual's pages are grey and missing pages
  hollow. Pointing at a dot lights its links and fades the rest; a dot opens its page, or a missing
  page's editor.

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

## Memory

`plans/memory-from-chats.md`. What each chat nobody hired taught, kept as memory pages once it
goes quiet: `notes/memory/<topic>` in the account's personal team's wiki, one topic a page.

- **A page** starts `# <Name>: <what it holds>`, then a fact a bullet, each ending with its date;
  related pages link as `[[notes/memory/…]]`. At most 6,000 characters, and 200 pages an account
  (`memory::MAX_PAGES`).
- **Which chats** (`memory::next_due`): a chat nobody hired (the Director's, a root manager's, a
  scheduled run), not a No memory chat nor an import, quiet for 30 minutes or archived, with no
  turn running and nothing queued. Accounts have it on until they turn it off
  (`director_settings.memory`); turned back on, what was said meanwhile is skipped
  (`memory::skip_to_now`). The chats from before memory wait for Remember past chats
  (`memory_from`).
- **A run** (`Chat::run_memory`, one task for the server) reads the chat past its last run
  (`memory_runs.through_id`): the user's messages, agents' reports, the replies and a line a tool
  call, never tool results or thinking (`memory::transcript`), in parts of at most 60,000 tokens.
  On the account's fast tier, at its weakest thinking level, an extract call a part answers with
  facts and their pages, then a merge call a page (at most 8 a run) writes the page whole.
- **Checks in code** (`memory::distil::check_page`): a `# ` title, the size, at most half the
  bullets lost, and lines that look like secrets dropped. A page changed meanwhile is merged once
  more from its new text.
- **Paid as the chat's work.** A run holds its worst case against the chat's team's pool
  (`budget::reserve`) and records what it spent in `tool_spend` (call `memory-<head>`). A failed
  run is tried again in 10 minutes, three times; a run the pool can't hold waits for the chat's
  next entry.
- **Provenance** is the revision: its `session_id` is the chat it came from.
- **What chats are told.** After the notes, a chat with the `notes` tools is told the pages'
  list, each one's path and first line, the most recently changed first, at most 4,000
  characters (`context::memory_block`); a changed list comes with the next checkpoint.
  `notes_read`, `notes_write` and `notes_edit` take `memory/<topic>`, and `notes_find` ranks the
  notes and memory pages by words (`wiki/find.rs`, under `notes/`).
- **Settings → Director → Memory** (`GET /api/memory`): on or off, the fast tier it runs on, the
  pages, this month's cost, Remember past chats (`POST /api/memory/past`), and the imports.
- **Imports** (`memory::import`). A machine lists the Claude Code and Codex transcripts of
  sessions that ran in a folder it shares (`Op::Transcripts`) and reads one already cut down to
  what was said (`Op::ReadTranscript`, at most 1 MB an answer). Settings lists each machine's
  sessions with an upper bound of what reading the new ones costs (`GET /api/memory/machines`).
  `POST /api/memory/imports` starts one: a chat of its own ("Memory from" the machine), whose
  calls draw on the personal team's pool and whose Stop, spend and notices are a chat's. When no
  chat is due, the worker reads the next part of the oldest import's next transcript with
  something new and remembers it as a chat (`Chat::import_next`); `memory_transcripts` holds how
  far each was read.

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
- **Links.** Its pages refer to each other as `[[director/…]]` links.
- **Held to the code** (`wiki.rs`'s tests): each fenced example parses with the parser its info
  string names (`agent-type`, `skill`, or a tool's name for its arguments); each snake_case word
  is a tool, an old name or a word of a tool's parameters; the tools page names every tool; the
  agent types page names each built-in type; each limit it states is the constant's. Each
  paragraph is one line, and the files have LF line ends. Run them with
  `cargo test -p directord manual`.

Plans: `plans/superagent.md`, `plans/unified-director.md`, `plans/self-fix-loop.md`,
`plans/storage-limits.md`, `plans/wiki-search-and-links.md`.
