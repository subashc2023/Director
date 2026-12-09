# Memory from past chats: what each chat taught, kept as notes in the wiki

Status: approved 2026-12-02 ("Yes, build it"), with Phase 2 after Phase 1 and memory on by
default (Decided). The user chose it as the next plan ("Plan memory"), after
[wiki-search-and-links](wiki-search-and-links.md), which was built as its base: ranked search to
find the page a new fact belongs on, and links to tie the pages together.

## The problem

- **The Director forgets between chats.** Each chat starts from the five notes. Anything else said
  in an earlier chat (a decision, a preference, how a project builds) is gone unless the model chose
  to write it into a note mid-task. It rarely does. On the server, after 28 chats over three
  weeks, the `memory` note is 659 characters, `environment` is 772 and `user` was never written.
- **One note can't hold it.** The `memory` note is one page of at most 6,000 characters, told whole
  to every chat. It's a digest, not a store: past a few dozen facts it has to drop some.
- **One chat can't search another.** `history_search` reads one branch and the agents below it.
  The Director's tenth chat can't find what its third decided.
- **Most of the user's history is elsewhere.** The Claude Code transcripts on the user's Mac are
  592 MB in 241 files from the last month. Without tool results and thinking, their messages are
  about 12 million characters, system reminders included. Director's own chats on the server
  hold 130,000 characters of messages. None of the Claude Code history reaches Director.

## Goal

1. **What a chat taught is kept once the chat goes quiet.** A worker reads the chat's new messages
   and replies and picks out what will matter again:
   - decisions and their reasons;
   - the user's preferences;
   - facts about their projects, people and machines;
   - lessons learned the hard way.

   It merges them into memory pages, one topic a page, in the account's personal wiki.
2. **Memory pages are notes.** They live under `notes/memory/`, so the `notes` toolset reaches them
   from a chat in any team. The wiki shows, searches, links and graphs them as it does any page.
3. **The Director finds them.** A chat that keeps notes is told the list of memory pages (each
   one's path and first line), and `notes_find` ranks them by words, as `wiki_find` does.
4. **Past chats too.** Chats from before this plan are remembered when the user asks in Settings,
   which first shows how many there are and an estimate of the cost.
5. **Phase 2: Claude Code and Codex transcripts.** When the user starts an import, the same worker
   reads a machine's Claude Code and Codex transcripts.

## Not the goal

- **Memory a team shares.** A chat is private to its account, so what it taught goes to the
  account's personal wiki, never into a shared team's. An agent still files what the team needs in
  the team's wiki itself, as the manual says.
- **Hires' chats.** A hire's report reaches its hirer's chat, which is remembered; the hire's own
  steps aren't.
- **Searching past chats word for word** (`history_search` across chats). Memory pages carry the
  gist and name the chat each change came from. Ranked search of chats is still its own plan.
- **Meaning search (embeddings)**, as in wiki-search-and-links.
- **Forgetting with the chat.** Deleting a chat leaves what was remembered from it (Risks).
- **Memory decay** (Beads' summaries of old closed work). A page is condensed by its merge when it
  fills up; nothing ages out on a clock.

## Design

### Where memory lives

1. **Pages** are `notes/memory/<topic>` in the account's personal team's wiki:
   `notes/memory/projects/director`, `notes/memory/people/ana`, `notes/memory/machines/gufo`,
   `notes/memory/topics/rust-builds`. The `memory` note (`notes/memory`) stays the Director's own
   short digest, told whole. The pages under it are the store, listed and searched.
2. **Shape.**
   - **The first line** is `# <Name>: <what the page holds>`, which the list shows.
   - **The facts** follow as bullets. Each stands alone and ends with the date it was learned:
     `- A release waits for main's CI to pass on the merge commit (2026-12-02).`
   - **Related pages** are `[[notes/memory/…]]` links, so the graph ties them together.
3. **Limits.** A page is at most 6,000 characters, as a note is. An account keeps at most 200
   memory pages, within the team's 2,000. Code checks both; the model isn't trusted to.
4. **Provenance is the revision.** A change the worker makes from chat X is a revision whose
   `session_id` is X. The page's history already shows that chat and links to it.
   - **What chat X taught** is its revisions under `notes/memory/`.
   - **Deleting the chat** leaves those revisions with neither a person nor a chat, as it does
     the chat's other wiki edits now.

### Which chats, and when

5. **Remembered:** a chat nobody hired (the Director's, a manager's or a scheduled run), while the
   account's memory is on. A No memory chat never is: it already sees no other chat, notes or
   wiki.
6. **Due** when all of these hold:
   - its branch has entries past its watermark, among them a message from the user or an agent's
     report;
   - no turn runs and nothing is queued;
   - its newest entry is 30 minutes old (an archived chat is due at once).

   A chat that goes on is remembered again later, from where the last run stopped.
7. **The watermark** (`memory_runs.through_id`) is the newest entry a run read. A run reads the
   branch on screen (from the head back) past it. Switching to an older branch later reads
   nothing new; an edit or retry makes newer entries, which are read.
8. **Older chats.** A chat with no message since memory was turned on (`director_settings.memory_from`)
   waits until the user clicks Remember past chats in Settings, which first shows how many chats
   that is and an estimate.

### The worker

`memory.rs` holds the pure parts: the transcript, the prompts, the parsing and the checks.
`chat/engine/memory.rs` holds `Chat::run_memory`, one task for the server, as `run_summaries` is.

9. **The model** is the account's fast tier (`tiers::Tier::Fast`). With none set, memory waits and
   Settings says why. It never uses the free models that write titles: a title that's off costs
   nothing, but a wrong fact is told to every later chat.
10. **What it reads.** The transcript holds:
    - the chat's title and date;
    - the user's messages, each cut at 8,000 characters;
    - agents' reports, cut at 2,000;
    - the replies' text;
    - each tool call as one line naming the tool and its first argument
      (`[files_edit crates/directord/src/wiki.rs]`);
    - a line naming each day, so facts are dated.

    It leaves out tool results, thinking, and system and context entries. They are most of a
    chat's text, and a web page's text read by a tool is where an injected instruction would
    come from. It leaves out compactions too: the store keeps every entry they summarize. A long
    chat goes in parts of at most 60,000 tokens, oldest first.
11. **Two kinds of call**, with no tools.
    - **Extract**, once per part.
      - **It's sent** the transcript, the memory pages' list, and the `user` and `environment`
        notes, so it doesn't file what they already say.
      - **It answers in JSON:** facts, each with its text, the page it belongs on (an existing
        path or a new one) and the day the chat said it. "Nothing worth keeping" is a valid
        answer, and the usual one.
      - **The rules:**
        - only what the chat shows, with the user's words over the agent's guesses;
        - only what will matter in another chat;
        - never a key, password or token;
        - at most 12 facts per part.
    - **Merge**, once for each page the facts touch (at most 8 per run, the pages with the most
      facts first).
      - **It's sent** the page as it is (or that it's new) and the new facts with their days.
      - **It answers** with the page's whole new text, in the shape above and under the limit. A
        new fact that says what a bullet says is one bullet; one that contradicts a bullet
        replaces it. It condenses the oldest facts first when the page is full.
12. **Checks in code**, before a write:
    - the path is a valid `notes/memory/` path, and the page and the account's count fit their
      limits;
    - the first line is a title;
    - a line that looks like a secret is dropped: an `sk-`, `ghp_`, `AKIA` or `xox` prefix, a
      `-----BEGIN` block, or a long run of base64 or hex;
    - a page whose new text would lose more than half its bullets at once is refused, since that
      model probably answered with only the new facts.

    A refused page waits for the next run.
13. **The write** is `wiki::write`, from the revision the merge read, and the revision names the
    chat. If the Director or the user changed the page meanwhile, it's merged again once, then
    waits.
14. **Spend.** The calls are the chat's paid work.
    - **Held against the chat's budget first** (`budget::reserve`), as compaction's calls are.
    - **Recorded in `tool_spend`**, with `call_id` `memory-<through_id>`, paid by the chat team's
      keys. The chat, its team and the ledger all count them.
    - **A chat whose allowance is spent** waits for the user's next message in it.

    Since work-queue step 2 (5fcbb07, 2026-12-09) a chat has no budget or allowance of its own:
    `budget::reserve` holds these calls against the team's pool, as it does every paid call.
15. **Pacing and failures** follow the summaries worker's:
    - **Order:** one chat at a time, the most recently due first.
    - **A provider's limit:** wait 60 s, doubling to an hour.
    - **Any other failure:** try again in 10 minutes. After 3 failures the run is marked failed
      with its error, which Settings shows, and the chat tries again when it next gets a message.
16. **Its cost**, estimated.
    - **One run:** a chat's transcript, as read above, is 5,000 to 30,000 tokens. At a fast tier
      priced around $1 in and $5 out per million tokens, a run is 2 to 5 cents.
    - **The server's past chats:** the 14 chats nobody hired would cost under a dollar.
    - **Phase 2:** the Mac's Claude Code history would cost about $5 to $10.
    - **Measured** by the live run (Progress).

### What chats are told, and the tools

17. **The list.** After the notes, a chat that keeps them is told its memory pages:
    - each page's path and first line, the most recently changed first;
    - at most 4,000 characters, and how many pages didn't fit.

    A changed list comes with the next checkpoint (found by its SHA-256, as a note's change is).
18. **`notes_find`** ranks the account's notes and memory pages by words (`wiki::find` with the
    prefix `notes/`), past a typo, as `wiki_find` does.
19. **`notes_read`, `notes_write` and `notes_edit`** take `memory/<topic>` beside the five names.
    - **Uses:** the Director reads a page the list names, writes down what the user asks it to
      remember now, and fixes or removes what's wrong.
    - **No asking:** a memory page's change asks no one first, as the `memory` note's doesn't.
20. **The prompt** (`context::notes_block`) adds three things:
    - memory pages are kept for you from past chats;
    - look there before asking the user something they may already have said;
    - when the user says a memory is wrong, fix its page.
21. **The manual** gets a `director/memory` page: what's remembered and when, the pages' shape,
    the tools, and how to correct a memory.

### The web app

22. **Settings → Director → Memory:**
    - on or off (on by default);
    - the model it uses: the fast tier, or Set a fast tier;
    - what it did: chats remembered, waiting, and failed with why, and this month's cost;
    - Remember past chats, with the count and the estimate.
23. **The Wiki** already shows the pages under `notes/memory/`. Their history links each change to
    its chat, and the graph draws the pages and their links.

### Phase 2: Claude Code and Codex transcripts

24. **On the machine:** two new read-only ops, which list and read only the transcripts of
    sessions that ran in a folder the machine shares.
    - **`Op::Transcripts`** lists Claude Code's (`~/.claude/projects/*/*.jsonl`) and Codex's
      (`~/.codex/sessions/**/*.jsonl`) transcripts, each with:
      - its path, size and last change;
      - the folder the session ran in;
      - the first line of its first message.
    - **`Op::ReadTranscript { path, from }`** returns the conversation from a line on, at most 1 MB
      per answer. It's already cut down as in step 10:
      - the user's text, without `<system-reminder>` and command blocks;
      - the replies' text;
      - tool calls as lines;
      - no tool results or thinking.
    - **Why parse on the machine:** about 12 MB crosses the link instead of 592 MB.
    - **Tests:** each format, on recorded lines.
25. **Started by the user, never by a model.** Settings → Director → Memory lists each machine
    with transcripts, with how many there are and an estimate. Import starts one.
    - **The import is a chat of its own** ("Memory from gufo"), with an allowance the user sets.
      Its spend, its Stop and its budget are a chat's, and it reports what it did as notices.
      (Since work-queue step 2, an import has no allowance: it draws on the team's pool, and the
      API refuses a `budget` field.)
    - **Each transcript is remembered as a chat is.** Its revisions name the import chat, and its
      facts name the session's folder and date.
    - **`memory_imports`** holds the line each transcript was read to, so a later import reads only
      what's new.
26. **What it sends where.** A transcript's text goes to the fast tier's provider, which may not be
    the provider the transcript was first sent to. The import's screen says so before it starts.

### Schema

27. **Migration 72** adds two things.
    - **`memory_runs`:** `session_id` (the primary key), `through_id`, `attempts`, `error`,
      `retry_at` and `updated_at`. A row is deleted with its chat.
    - **`director_settings`:** `memory` (`on` or `off`) and `memory_from`.

28. **Migration 73**, Phase 2's, adds two tables.
    - **`memory_imports`:** an import: its chat (the primary key, deleted with it), its machine,
      `error` and `retry_at` while it waits, and `ended_at`.
    - **`memory_transcripts`:** how far each transcript on a machine was read: `next_line`, and
      the file's last change once it was read to its end. Deleted with its machine.

## Options that lost

- **The Director writes memory itself, mid-chat,** as it does now. It rarely does (659 characters
  in 28 chats), and when it does, it spends the user's turn.
- **A memory agent:** a hire with the wiki tools for each chat, finding pages with `wiki_find` and
  editing them.
  - **For it:** it reuses the agent loop and shows its work.
  - **Against it:** a tool loop on a fast model wanders and costs several times two calls, and a
    hire per chat crowds the board. Code calls `wiki::find` itself where it needs to.
- **A store of its own:** Beads' issues, with ids and typed edges, in a table. That's a second store
  beside the wiki, needing its own search, history, editor and graph, all of which the wiki has.
- **Typed links** (Beads' discovered-from, supersedes and related), which wiki-search-and-links left
  to this plan. Each already has a form here:
  - where a fact was found is its revision's chat;
  - a fact that changes is a new revision;
  - related pages are `[[path]]` links.

  A `kind` on `wiki_links` would carry nothing those don't.
- **Into the chat's team's wiki.** A chat is private to its account, and a shared team's wiki would
  show it to the team.
- **A `memory/` prefix outside `notes/`.** The notes toolset is what reaches the personal wiki from
  a chat in a shared team, and a second toolset would duplicate it.
- **Telling every page whole:** up to 200 pages of 6,000 characters. The list and `notes_find`
  cost a few hundred tokens until a page is needed. Beads' `bd prime` tells 1,000 to 2,000.
- **Remembering each message as it comes.** What a chat decided often settles at its end, and 30
  minutes of quiet batches it.
- **Free models**, as titles use: see step 9.
- **Phase 2 through `files_read`.** `ReadText` stops at 4 MB, and the files are mostly tool results
  that the worker would throw away.

## Risks

- **A wrong memory is told to every later chat.**
  - **Facts are dated,** and come from what the chat shows.
  - **Only paths and first lines are told** to every chat, not the facts.
  - **The user sees and edits every page** in the Wiki, and the Director fixes one when told.
  - **Each change names its chat.**
- **An injected instruction kept as memory**, from a reply that quotes a web page.
  - **Tool results are never read** (step 10).
  - **A memory page is read as data,** as a note is, and every call is still under the
    sentinel's watch.
- **A secret kept.** The rules and the line check (step 12) catch the common shapes, not all of
  them. The pages are only in the personal wiki.
- **Deleting a chat keeps what it taught.** Settings and the manual say so. Each change's history
  shows its chat, so the user can find a memory and remove it.
- **Cost after the user leaves.** It's held against the chat's own budget, runs on the fast tier,
  and Settings shows it per month.
- **A merge that loses facts.** It's refused when more than half go at once (step 12), and the
  history keeps every revision.

## Decided

1. **Phase 2 is in,** after Phase 1: Claude Code and Codex transcripts from machines.
2. **Memory is on by default.**

## Progress

- [x] Migration 72, with a test that a run's row goes with its chat.
- [x] The transcript a run reads (step 10). Tests: tool results, thinking and system entries left
  out; parts; the watermark; branches.
- [x] Extract and merge: the prompts, the parsing and the checks in step 12, against a fake model.
- [x] The worker. Tests:
  - which chats are due;
  - the hold and `tool_spend`;
  - the write, with the chat's revision;
  - a page changed meanwhile;
  - pacing and failures.
- [x] `notes_find`, memory pages through the notes tools, and the list in the system entry. The
  new tool's definition took the Director's tools past their 29,000-character test, so the notes
  tools' descriptions were cut back to fit.
- [x] Settings → Director → Memory, and Remember past chats, tried on a local server: the switch,
  the fast tier's problem, the pages, this month's cost, and Remember. Turned back on, memory
  skips what was said while it was off (`memory::skip_to_now`), which the design hadn't said.
- [x] The manual's `director/memory`, the architecture docs and the README.
- [ ] A live run on the server's past chats: what it kept and what it cost, then fixes to the
  prompts.
- [ ] Settings' counts of chats remembered, waiting and failed with why (Design 22), and the
  estimate before Remember past chats (Goal 4, Design 8). Not built: Settings shows the pages,
  this month's cost and the last error, and Remember shows the count alone (found 2026-12-09).
- [x] Phase 2: the ops and their parsers, the import chat, and its screen.
  - Tried on one machine's own Claude Code sessions: 14 transcripts, 281 MB, listed in 4 ms and
    read in 0.4 s as 1.4 MB said, a two-hundredth. Settings' figure assumes a fiftieth, so it
    shows "up to". No Codex sessions were on hand: its parser follows Codex's rollout format,
    wrapped and older, on recorded-style lines.
  - An import's Stop is its chat's Stop, which pauses it; the user's next word there resumes it.
  - An import's own chat is never remembered.
