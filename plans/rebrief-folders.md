# A brief that moves a hire to other folders

Status: approved and built 2026-12-03, from the swarm eval's run 1 (`plans/swarm-eval.md`).
Done 2026-12-03: merged as #61 and deployed as director-0.1.0-8bc7d0b742.

## The problem

- **A hire's folders are fixed at its hire.** `agents_delegate` with `agent` takes a brief, a
  budget and a model or tier, and refuses `folders` ("with agent, give only brief, budget_usd and
  model or tier", `tools.rs`).
- **So a job that outgrows them can't go back to the agent that knows the code.** In run 1 the
  repo's manager gave each worker its package folder alone (`ledgerlite/ledgerlite/rounding`).
  The fourth message asked for each fix, with a test that fails first, to go to the worker that
  already knew its package. The tests live in `tests/rounding/`: three of the four workers were
  refused by `files_edit`, rightly didn't write through the shell instead, and reported themselves
  blocked. The manager wrote those tests and one fix itself, against the user's routing.
- **The guidance now says so up front** (`folders`' description and the manual: a later brief
  keeps them, so give every folder the job needs). That helps at the hire, not when the job
  changes later.

## Goal

A brief to an agent you hired may give `folders`: they replace its folders, on its machine, from
its next message.

## Not the goal

- Moving a hire to another machine, or `new_folder` on a brief.
- Folders for a harness worker that leave it with none: it must work in folders.

## Design

- **Parse.** `folders` joins what a brief with `agent` may give; `Hire::Agent` carries it. Still
  refused with `agent`: role, type, title, machine, new_folder.
- **Check.** As at the hire (`check_folders`, on the hire's own machine): each must exist inside
  one the machine shares. An empty list is refused for a brief ("folders must name at least
  one"), since a hire left without folders loses its file and shell tools mid-job. No new reach:
  the hirer could hire a new agent in the same folders.
- **Store.** In the brief's transaction, `sessions::Changes { folders, budget }`, as the Config
  tab's change is. A folder change is already a checkpoint (`chat_store::checkpoint`), so the
  hire's next message writes a fresh system prompt naming its folders. That costs one uncached
  call for the hire.
- **Say.** The result names them: "Briefed worker #7 (…), now in /a, /b, with a budget …". The
  hire's chat gets a notice: "<hirer> moved this agent to /a, /b."
- **Words.** `agent`'s description: "Then give only brief and budget_usd, folders to move it, and
  a model or tier …". `folders`: "… With agent, its new folders, on its machine." The manual's
  roles-and-hiring page, the same.

## Steps

1. Parse and check, with tests: a brief with folders moves the hire, its next request's system
   prompt names them, and an empty or unshared list changes nothing.
2. The result, the notice and the words, with the manual.

About 150 lines with tests.

## Progress

- [x] Approved 2026-12-03
- [x] Built: one commit, parse to manual. The result reads "now on <model> in <folders>" when a
  brief moves both.
