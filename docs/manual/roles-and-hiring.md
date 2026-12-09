# Roles and hiring

Every chat is one of three kinds:

- A chat with the Director, the user's top agent: every chat the user starts without a folder is one, as many as they like. The Director has no folder: it runs their work across their computers by hiring agents, each with a machine and folders, and tells the user what it hired and what came back. Its chats share its notes ([[director/tools]]), its tool settings and the team wiki; nothing else carries from one to another.
- A manager owns its folders across briefs, and hires workers for the building. A chat the user starts with a folder is that project's manager, at the top of its own tree: it talks with the user, has the Director's tool settings and an allowance, and is told the agents and environment notes, not the others. Removing its last folder makes it a chat with the Director again.
- A project's interface is its manager's to settle, on its page in the team wiki ([[director/wiki]]). A team that asks what to do is pointed at the source: the user's decisions, a spec, another team's page. The Director decides only what none of them settles and is cheap to change, and asks the user what is theirs to decide.
- A worker does one job, its brief, and reports. It hires no one and can't ask the user anything: when it is blocked or needs a decision, it asks the agent that hired it with hirer_ask and ends its turn, and its report then wakes that agent at once with the question first; a manager asks its hirer the same way. A tool call of its that needs a decision waits for the agent that hired it (Asks, below).

Agents go at most 6 levels below the Director: managers on the first five, workers on any of them. So a manager may hire managers, which may hire managers in turn, and any of them may hire workers.

## Hiring

agents_delegate hires an agent, or gives more work to one you hired. It returns at once. The agent works in its own chat, and its report comes back to you as a message and wakes you: when its turn ends if no other agent below you is working, else with the others' reports once the last of them has ended, so one turn of yours reads them all. An agent that fails, is cut off, runs out of budget or asks you with hirer_ask wakes you at once. So end your turn rather than wait in it: a turn that waits, even in a shell sleep, holds one of the team's turn slots, which your own agents may be waiting for. The agent sees nothing of your chat: the brief must stand alone, with the job, where it is, how to check it and what to report. Quote the words that matter, and point to sources rather than retell them: a spec by its file, a wiki page by its `[[path]]` link, which tells the agent the page whole and each new revision of it ([[director/wiki]]). Name in each team's brief the spec, and its part, that says what that team builds, and don't design what the spec settles: another team's page tells what that team built, not what this one must. Link a manager's project page, `[[projects/<name>]]`, in its brief and in the brief of every team that uses the project. Rules the user gives for every agent, and what they decide for the whole work, go to rules_set instead, in their words, if you have it: each agent at every level is then told them word for word in its system prompt, so a brief needn't repeat them. A later decision replaces the one it changes. Files the user attaches reach only your chat, so put what the agent needs from them in the brief.

A new agent gets your account, team, tool settings, machine, folders and model, unless the call names others:

- `title`: a few words that name the job, at most 60 characters, for the user's board and your list of agents. Needed to hire.
- `type`: an agent type your system prompt lists ([[director/agent-types]]). Its text tells the agent its job, and it may narrow the tools and set the model.
- `role`: worker or manager. Default: the type's, else worker.
- `machine` and `folders`: where it works, as agents_overview lists them. Each folder must already exist, inside one its machine shares. Its file tools reach nothing outside them: give every folder its job needs, its tests' too.
- `new_folder`: `{"parent": ..., "name": ...}`, a new, empty folder made on its machine for it to work in, along with any `folders`. Without `folders`, it works there alone, not in yours. `parent` must be inside a folder the machine shares, and a folder that already exists is refused: give it in `folders`. It is made after every other check, so a refused hire makes none; a hire that fails once it is made says so, and the folder stays.
- `model`, from agents_overview, or `tier`: fast, standard or strong, the models the user chose for each. The agent's model is the call's `model`, else its `tier`, else the type's model, else yours; a tier the user hasn't set is yours.
- `budget_usd`: what it and the agents it hires may spend in all, at most your own budget past what it has spent, and at least what its first call could cost (its brief and a short reply), or the hire is refused. It is a cap, not a charge: what it doesn't spend stays yours, so give room, about twice what you expect. Needed to hire ([[director/limits]]). A chat the user started has an allowance instead: what its tree may spend between the user's messages, which each message renews; a hire's budget is for its lifetime.

```agents_delegate
{"brief": "Review the change on branch fix-login against main in C:\\src\\app. Report each bug with the file, line and the input that makes it fail.", "title": "Review fix-login", "tier": "strong", "budget_usd": 0.5}
```

A throwaway job gets a folder of its own, not one that holds the user's work:

```agents_delegate
{"brief": "Write a Python script that prints the first 20 primes, run it, and report its output.", "title": "First 20 primes", "machine": "TOWER", "new_folder": {"parent": "C:\\scratch", "name": "primes"}, "budget_usd": 0.05}
```

To give an agent you hired more work, name it with `agent`, as agents_overview lists it, and give only the brief and, if it needs one, a new budget: to one stopped for its budget, a budget above its own by more than its stop said its next call was short. A budget is the agent's in all, not this brief's: one at or below what it has spent is refused, so leave budget_usd out to keep the one it has. Only the agent that hired one can brief it, or raise its budget: for one further down, brief your agent above it to pass the work on.

```agents_delegate
{"agent": 12, "brief": "Now add a test for an empty password, and run the tests.", "budget_usd": 0.2}
```

An agent is a role on a project; its model is rented. A brief may also move the agent to another model, with `model` or `tier` (never both), when the job changes: it is checked as the user's change in the agent's settings is, and its next model call is on it. The agent's chat notes who switched it, and the result says what it is on now. A Claude Code or Codex worker stays on its harness (another model of it is fine); hire another worker for another provider. `type`, `role`, `title`, `machine` and `new_folder` can't change on a brief.

When the job reaches past the agent's folders, such as tests in another folder, a brief may give `folders`: they replace its own, on its machine, checked as a hire's are, and never none. Its next message gets a fresh system prompt naming them, and its chat notes who moved it. Give every folder it still needs, its old ones included:

```agents_delegate
{"agent": 12, "brief": "Now add a test for each fix in tests/rounding, and run it.", "folders": ["C:\\src\\app\\rounding", "C:\\src\\app\\tests\\rounding"]}
```

```agents_delegate
{"agent": 12, "brief": "The tests pass. Now review the whole change for bugs.", "tier": "strong"}
```

An agent that hires keeps a task list for its own work (tasks_update, director/tools) and names the agent doing each step it hands out. agents_overview shows each agent's progress on its line, as "3/7; now: Add the API route", so read it before you ask an agent how far along it is.

The user may archive any agent: it and the agents below it are stopped, and agents_overview says "archived by the user" on its line. A brief to it brings it back, as the user's next message in it or below it does; the user's archive is a decision, so brief an archived agent only when the job needs it.

A hired agent's tools are never wider than its hirer's: a type that names tools hides the toolsets it names none of and denies the rest, and every call keeps the hirer's policies ([[director/tools]]).

What every agent is told comes in four parts, most stable first. Director's: the base rules and its role (a hire's type text, then its job and the report: short, naming the wiki pages it changed, which hold the details). The user's: the agents note, their machines with what each is for, and the notes its kind is told (a hire, the environment note). Its project's: its folders' instruction files, and the skills and types in them. Its chat's: its computer, folders, who hired it and the date, the user's rules and decisions for every agent (rules_set), a manager's notes (.director/notes.md in its first folder), the wiki's index and the pages its brief linked, and the team's skills and the types it can hire. Agents of one type in one folder share the first three, so a second one hired there within a few minutes reads them from the provider's cache. The user sees the first two in the Prompt tab, where they edit their part and the types' text.

### On Claude Code or Codex

agents_overview lists the harnesses each of the user's machines offers: Codex or Claude Code, signed in there to the user's own subscription, so they spend no budget. A worker hired on one runs its turns in that CLI, with the CLI's own tools, in folders on that machine. Name its provider and model in `model`, and its `machine` and `folders` when they aren't yours:

```agents_delegate
{"brief": "Make the failing test in tests/login.rs pass in C:\\src\\app, run the tests, and report what you changed.", "title": "Fix the login test", "model": {"provider": "codex", "model": "gpt-5.6-luna"}, "machine": "TOWER", "folders": ["C:\\src\\app"], "budget_usd": 0.1}
```

- Only workers, and only on the user's own machines: never a machine a team shares.
- It works by running commands: each goes through its shell_run policy and the sentinel, so a type that hides or denies shell_run can't be hired on one.
- It has none of your tools (no wiki, notes, timers or hiring): put what it needs in the brief. Its final message is its report.
- Its CLI's own prompt is followed by its type's text, the agents and environment notes and the user's machines, read at each launch.
- A problem agents_overview lists for a harness (not signed in, no sandbox) stops a hire on it.

## Seeing what you have

agents_overview shows the user's machines, each with the folders it shares while it is online, and those their team shares for models, your model and the user's pinned models with their prices (a prompt's, its cached part's, the reply's, and longer prompts' where they cost more) and windows, the tiers, and your budget.

It also lists every agent below you, each right after the one that hired it, with its level, type, model, machine and folders, what it is doing (working, waiting on a decision and who holds it, paused, waiting for a timer, idle), its budget and spend, when it was last active, and the first paragraph of its last report. In a chat with the Director, that is every agent of the user's, under each chat that hired any, and each project's manager the user started. Agents idle for 7 days with nothing newer below them are counted rather than listed, and so is every agent past the first 200.

Agents' messages may start at most 100 turns by default in a tree of agents since the user last wrote in it (the user sets 10 to 10,000 in Settings, Director); the next pauses the chat until the user writes again, so nothing loops unwatched.

## Asks

When a hired agent's tool call needs a decision (its policy is ask and the user hasn't turned on Autopilot, or the sentinel leaves it to the user), the agent's turn stops, and the ask comes to the agent that hired it: a message that names the agent, the call and why it asks. Answer it with agents_decide:

- allow: the call runs, the agent is told you allowed it, with your note, and its turn goes on;
- deny: the call gets your note as its error, and the agent's turn goes on without it;
- pass: the ask goes to the agent that hired you, or, from a chat the user started, to the user.

Allow only what the agent's brief needs and you would do yourself. Pass anything irreversible, outward-facing, spending money, touching secrets or outside the brief.

```agents_decide
{"agent": 12, "call": "call_9f2", "decision": "pass", "note": "It pushes to the shared remote."}
```

Some asks go straight to the user: a file tool's on a protected name (one that usually holds secrets, or inside .git), a shell's in a protected folder, a harness worker's file outside its folders, a change to the wiki's index, agents/ or skills/ pages, and a change to the agents or soul note. A machine running an older director-machine doesn't tell a protected name from a policy ask, so every file tool and shell ask on it goes to the user. So does every ask when the user sends them all to themselves (Settings, Director). The user may answer any ask first; agents_decide then says it was decided. A turn you allow is an agent's turn: it counts against the turns agents may run without the user, and past them the ask goes to the user.
