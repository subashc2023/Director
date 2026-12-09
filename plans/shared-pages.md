# Quiet agents and shared pages

Status: approved 2026-12-04, after reading the company eval's run 1 (`plans/company-eval.md` on
the `company-eval` branch). Done, and deployed 2026-12-09 as director-0.1.0-432f8a289e; the
company eval's run 2 read it (`plans/company-eval.md`, Findings).

## The problem

Run 1 (`c1`): 14 messages from the user to the Director, Haiku 5.5 in every seat, seven managers.

- **The Director's chat is mostly agents talking.** Agents' messages woke the Director 65 times
  (64 reports and one ask), against the user's 14. It replied to 53 of those 65 turns, and the user
  saw every reply: 43,090 characters of progress notes, three times the 14,198 of its replies to
  the user's own messages. The reports show inline as well: 120,900 more characters.
- **Most of those replies are relays.** For example: "I've sent them to platform and client"
  and "Ledgerlite raised three gaps, and I've settled them for platform". The Director carries
  what one team learned to another, in its own words.
- **The relays went wrong.** The Director retold specs 43 and 44 to the client's manager with
  invented names, an invented option and no command (entry 1254). That manager never opened the
  specs. The client fails 6 hidden tests and the handbook 3 because of it. The Director also
  settled two interfaces itself: the api dropped `currency`, and the importers' `--json` list
  ends with a reject.
- **The user's decisions lived in briefs.** 70 briefs carried them. `rules_set` held only the
  five rules, because its description says rules, not decisions.
- **The wiki went unused.** It got 4 of 888 tool calls: three papercuts. A manager is told to keep
  its notes in `.director/notes.md` and to file "what the whole team will want again" in the wiki.
  Nobody is told to read what another team filed, and nothing tells them it changed.
- **An approval the user holds shows only on the Agents page and in the asking agent's own
  chat,** not in the chat the user is in.

## Goal

- **The chat holds only what the Director and the user say to each other:** the user's messages,
  the Director's reply to each, its message when the work ends, a question or news it sends while
  agents still work, and the approvals waiting on the user anywhere in its tree. Everything else
  the agents said folds into one line per stretch of work.
- **Agents say less to each other.** What one team settles, other teams read on its page instead
  of hearing it retold. A team that needs another's work waits on that team's page, not on the
  Director.
- **The user's decisions reach every agent word for word,** not through briefs.

What the next company-eval run on Haiku 5.5 should show (run 1's figure in brackets):

| Measure | Target |
| --- | --- |
| The Director's messages the user sees, per message of theirs | at most 2 (4.6) |
| Reports into the Director, per message of the user's | at most half of run 1's (4.6) |
| Decisions followed everywhere | 7 of 7 (6 of 7) |
| The client's spec tests | all pass (6 fail) |

## Not the goal

- **Managers messaging each other.** No agent-to-agent message beyond the brief, the report and the
  ask.
- **Lanes,** or a second pane for the agents. The aim is fewer messages, not messages sorted.
- **How a manager hears from its workers.** Reports below the Director stay as they are.
- **A new store.** The pages are the team wiki's.

## Design

### 1. What the user sees in the chat

This applies to a chat nobody hired: the Director's, a project's manager the user started, and a
scheduled run.

- **A turn the user's message started** shows its reply, as now.
- **A turn an agent's message started** (a report, an ask, or a timer's or a job's wake) is the
  Director's own work. Its text stays in its context and in the team view, but it isn't a message
  to the user. Two things from such a turn are shown:
  - **The end of the work.** A reply with text that ends its turn while nothing else in the tree
    works or waits (`idle_tree`, which finished-work notifications already use) is shown as the
    answer to the user's message. The server marks it as it stores it (`chat_entries.to_user`),
    so an open chat gets the mark with the entry, and shows it the same way after a reload.
  - **`user_tell`,** a new tool: a message to the user while agents still work. It is for a
    question only they can answer, or news they must have now, such as a failure or a cost past
    what they set. It shows as the Director's message, and it reaches their devices when they're
    away, as finished work does.
- **The fold.** Between two shown messages, everything else (reports, asks between agents,
  the Director's notes and tool calls) is one row: "Working · 6 agents" while it runs, "14 min ·
  12 reports" after. The row opens in place, and links to the team view.
- **Approvals.** An ask the user holds anywhere in the tree shows in the chat as a card naming the
  agent, the call and why, with the answers the asking chat's own card has. Needs you and the
  push stay as they are.
- **Notices** (a pause, a budget stop) show as now.
- **What the Director is told:** an agent's message is not the user, and the user reads nothing
  it writes in reply except its reply when the team finishes, and what it sends with
  `user_tell`. It shouldn't narrate progress, because the user's board shows it, and it should end
  such a turn with no text.

### 2. The user's decisions go on the rules

`rules_set` becomes the user's rules and decisions for every agent: what the user decided for the
whole work, in their words, and a later decision replaces the one it changes.

- The tool's description, `rules_block`, the Director's prompt and the manual say so.
- The limit rises from 4,000 to 8,000 characters (`sessions::MAX_RULES_CHARS`). The column's
  CHECK can't change in place, so a migration moves the rules to a new column with the new limit.
- The mechanism is unchanged: it is stored on the root chat and told word for word in every
  agent's system prompt, and a change is a checkpoint. Run 1 shows it works: 5 of 5 rules reached
  every agent, and the codeword was on 13 of 13 reports.

### 3. A page per project

`projects/<name>` in the team wiki holds what a project offers the others. Its manager keeps it.

- **What it holds:** its interface (functions, ops, commands, data shapes, error forms), each
  with an example from a real run, and what it needs from other projects. It doesn't hold the
  manager's working notes, which stay in `.director/notes.md`.
- **Kept current:** a manager's hire lines tell it to update its project's page before it
  reports, whenever the interface changed.
- **Named in the brief:** the Director links each manager's page in its brief, as
  `[[projects/ledgerlite]]`, and links a project's page in the brief of every team that uses
  that project.

### 4. Pages a brief links are told to the hire

This is a push, not a pull: the wiki went unused because nothing brought a page to an agent.

- **The links:** a brief's `[[path]]` links (`wiki::links::targets`) become the pages the hire
  follows (`chat_sessions.pages`). A later brief with links replaces the list, and a brief with
  none keeps it.
- **The hirer's too** (added 2026-12-08, after run 2, where 6 of 75 briefs linked a page): after
  the brief's links a hire follows the pages its hirer follows and the `projects/` pages its
  hirer wrote, 8 in all, so a project's page reaches the manager's hires without a link.
- **Told whole:** each page is told in the chat's part of the system prompt, after the index, at
  most 4 pages and 16,000 characters together. A page past that is named, not told.
- **Kept current:** the pages' revisions are in the context snapshot, as the index's is. A new
  revision makes the hire's next message a checkpoint, with a fresh system prompt that holds it.
- **Point, don't retell:** the Director is told to give the source rather than a summary of it: a
  page by its link, a spec by its file. A brief says what to do and links where the facts are.

### 5. Waiting on a page: how teams coordinate without the Director

`wake_after` gains `page`: the chat wakes when that page of its team's wiki changes, or after
`minutes` at the latest.

- **While it waits,** it counts as working, as with a timer, so it doesn't report and its hirer
  isn't woken.
- **When anyone writes the page** (`wiki::write`, a person or an agent), the timers in that team
  waiting on that path fire. Each is told which page changed, its revision and who wrote it.
- **Run 1 with this:** the client's manager would wait on `[[projects/api]]`, instead of reporting
  "blocked on the api" and waiting for the Director to brief it again.
- **Bounded:** one timer per chat, as now, with `minutes` as the deadline. Each wake counts against
  the tree's turns without the user.

### 6. Short reports

A report says what was done, how it was checked, which pages changed and what is left. The
details are on the pages. The hire lines (`report`) say so. The 20,000-character cut stays.

### 7. Teams settle their own interfaces

The Director is told that a project's interface is its manager's to settle, on its page. When a
team asks what to do, the Director points it at the source: the user's decisions, a spec, another
team's page. It decides itself only what none of them settles and is cheap to change. What is the
user's to decide goes to them with `user_tell`.

## Options that lost

- **Lanes** (the user's messages and the agents' kept apart). The user prefers fewer messages to
  sorting them. The fold keeps the rest one click away.
- **The prompt alone** ("don't narrate"). Run 1's Director replied to 53 of 64 reports, and a model
  can't know whether the user is reading. What the user sees is decided in code; the prompt only
  saves the tokens.
- **Only `user_tell` reaches the user,** the end of the work included. The answer to the user's
  message would then depend on the model remembering a tool. The end of the work is a fact the
  server already knows.
- **Waking a hirer only when all its hires are done.** That would cut wakes, but a blocked team
  would wait for the slowest one, and the Director couldn't start the next team when one finishes.
  Waits on pages remove the relay wakes instead.
- **Managers messaging each other** (a message to a sibling). That makes a second conversation
  graph that can loop, and what was said is lost to whoever joins later. A page holds what was
  settled, for everyone, with its history.
- **A `decisions` wiki page told to every agent,** instead of the rules. It would last across
  chats and show in the Wiki, but the rules already reach every agent word for word. A page that
  shapes what every agent is told asks the user at each change, which is the noise this plan
  removes. Memory already carries decisions to later chats with the Director.
- **Every agent told every project page.** Most agents need one or two pages, and every agent would
  pay for all of them.

## Tests

- **Turn ends:** a turn that ends with the tree finished marks its reply `to_user`, whatever
  started it. One that ends with a hire still working or waiting doesn't.
- **`user_tell`:** shows as the Director's message and tells the notifier. A hire isn't offered
  it.
- **Vitest:** the fold holds what lies between shown messages, a marked reply and a `user_tell`
  show, and an ask the user holds below shows as a card.
- **Rules:** 8,000 characters are taken, 8,001 refused, and the prompt names decisions.
- **Links:** a brief's links become the hire's pages, and are told in its prompt, cut at the
  limits. A new revision makes the next message a checkpoint, and a brief without links keeps the
  list.
- **Waits:** a write to the page fires the timer with its note. A write to another page or in
  another team doesn't. `minutes` still fires it, and the waiter counts as working.
- **The manual** stays held to the code (`cargo test -p directord manual`).
- **In the browser,** on a local server with its own data folder: a seeded tree, a report that
  doesn't show, the finished reply that does, and an ask from a worker that shows in the
  Director's chat.

## Steps

Each step is one commit of about 200 lines.

1. **Marking the finished reply:** migration (`chat_entries.to_user`), the mark at a turn's end,
   the Director's lines, and tests.
2. **`user_tell`:** the tool, the notifier, the manual's tools page, and tests. The tool adds
   to the Director's tool characters: raise `MOST_DIRECTOR_TOOL_CHARS` in the same commit, saying
   why.
3. **The chat:** the fold, the shown messages and the approval cards (`entry-view.tsx`,
   `conversation.tsx`), with Vitest.
4. **Rules and decisions:** the descriptions, `rules_block`, the limit and the manual.
5. **Pages a brief links:** migration (`chat_sessions.pages`), the context block, the checkpoint
   change, and tests.
6. **Project pages, short reports, teams settle their own interfaces:** the manager type's text,
   the hire lines, the Director's prompt, and the manual's `roles-and-hiring` and `wiki`.
7. **Waiting on a page:** migration (`chat_timers.page`), the firing from `wiki::write`, the tool's
   description, the manual, and tests.
8. **The docs:** `architecture/chat.md`, `agents.md`, `wiki.md`, `tools.md`.
9. **The company eval reads it:** scorecard lines for the measures above, plus page reads, writes
   and waits, and `user_tell`s. A run is asked for apart, with its quote. A Haiku run cost $1.16
   in run 1, and is the like-for-like comparison.

## Risks and rollback

- **Models ignore the pages, as they ignored the wiki.** This is why pages are pushed (linked
  pages are told, and the waits are the only way to wait on another team), and why the eval
  measures their use.
- **Cache writes.** A followed page's new revision gives each follower a fresh system prompt, so
  its next call writes its whole context to the cache again: about $0.15 for a 60,000-token
  context on Sonnet 5.5, $0.0075 on Haiku 5.5. Only the agents whose briefs link a page follow it,
  so a change reaches the few that use it. The scorecard's cache writes show what it costs.
- **A question hidden in a folded turn.** The Director might write a question as plain text instead
  of using `user_tell`. The finished reply still shows at the end, and the scorecard counts
  questions written outside `user_tell`.
- **Schema:** three new nullable columns, one per step that needs it, and the rules column rebuilt
  with its new limit. Rolling back is reverting the commits; the columns stay unused, and rules
  past 4,000 characters stay until the next `rules_set`.
- **Behavior:** a user who wants every report can open the fold or the team view. Nothing is
  deleted.

## Progress

- [x] Marking the finished reply
- [x] `user_tell`
- [x] The chat: fold, shown messages, approval cards
- [x] Rules and decisions
- [x] Pages a brief links
- [x] Project pages, short reports, settling interfaces
- [x] Waiting on a page
- [x] The docs
- [x] The company eval's lines (on the `company-eval` branch, its own commit)
