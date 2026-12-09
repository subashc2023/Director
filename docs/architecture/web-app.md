# The web app

`apps/web`: a React Router app in SPA mode, served by the daemon, installable as an app (PWA).
This page covers its pages and how it follows the daemon. Part of the
[architecture map](../ARCHITECTURE.md). Its API types are generated from Rust (principle 3).

Code: `apps/web/app` (modules named below), `apps/web/app/styles/`, `apps/web/public/sw.js`;
tests in `apps/web/test`.

## The shell

- **The left strip** is Chat, Agents, Prompt and Wiki.
- **The right bar** is the open chat's: its Config, Tools and Tasks tabs and its switches. A page
  with no chat open (the Agents page, Prompt, Wiki) and the team view have none, and take its
  width.
- **The bottom bar** holds a docked composer's controls. On a phone, a page without them gives the
  bar's row to the page.
- **A curved screen.** The page covers the whole screen (`viewport-fit=cover`) and the shell pads
  by its safe areas (`--safe-*` in `base.css`), so in the home-screen app on a phone the bars'
  buttons stay clear of the screen's corners and its home indicator.

## The chat list

- It comes from the session list stream and holds the chats you started, in groups that fold:
  Starred, the Director's (no folder), a group for each machine with one for each project in it,
  Shared with you, and Archived (`chat-groups.ts`). Hires aren't listed.
- **Shared with you** lists the chats others shared with you, newest first, each with its
  owner's name and no menu ([chat](chat.md#sharing)).
- **A chat's dot** stands for its whole tree: working, asking, paused or waiting (a timer or a
  background command), in the words the Agents page uses (`status.ts`). An archived agent adds
  nothing to it.
- **Its menu** stars, renames, shares, archives or deletes it (`chat-menu.tsx`, the same menu as
  the Agents page's cards). Share with {team} is for a chat in a team other than your personal
  one, and asks first, saying what the team will see; a shared chat has a mark in the list.
- **A project tag.** A chat you started with a folder is tagged with its project in the chat list
  and its top bar (`labels.ts`'s `projectName`).

## A chat

- **A chat shared with you** opens read only: Shared by {name} where the composer would be, Copy
  without Edit, Retry or other versions, no Allow, Deny or Run anyway, and no right bar. Its team
  view opens too. Continue in my chat opens a new chat of yours with the shared one attached as a
  Markdown file, its messages and replies without tool calls, results or thinking
  (`continue-chat.ts`).

- **A new chat's banner,** over the empty draft, says what's left to set up, one thing at a time
  (`onboarding.ts`, `onboarding-banner.tsx`). No models yet, while nothing can run a model for the
  draft's team (no ready key, no machine serving models): Add a key (or ask an owner or admin, for
  a member) and Add a machine. Then, while the account has no machine, Bring your own machines,
  with Not now kept on that device.

- **Its model** to start with, until one is picked, is the one on the chat you started and used
  last (a hire's or a schedule's run doesn't count), with its level and limit, while its provider
  can still run for the draft's team; else the daemon's default, `DIRECTOR_MODEL`
  (`model-picker.ts`'s `lastChatModel`).
- **The bottom-right corner** holds the open chat's Memory, Tools and Autopilot switches
  (`right-sidebar.tsx`). A draft's Memory is its own to set, and a chat keeps the one it started
  with; Tools shows or hides every toolset; Autopilot is a draft's or a chat's to set, and a hire
  has its chat's ([sentinel](sentinel.md#autopilot)).
- **The rail** on the transcript's left has a line per message of yours, which jumps to it
  (`message-rail.tsx`). It shows from the second.
- **Markdown.** Replies, stored and streaming, and what a brief or a report says, render as
  markdown. `markdown.ts` parses with marked's lexer into a closed tree of its own, where raw HTML
  stays text, an image becomes a link, and a link goes only to an `https:`, `http:` or `mailto:`
  URL; `markdown-view.tsx` renders the tree. No text becomes HTML. The user's own messages,
  thinking, tool rows and the context rows stay plain text.
- **Cards and links** (`conversation.tsx`, `composer.tsx`):
  - briefs and reports show as cards linking to their sender, and a wake's card heading isn't a
    link;
  - an `agents_delegate` result links to its agent;
  - a paused chat says why above the composer, and so do a chat's timer (with ×) and its running
    background commands (each with Stop);
  - Stop on an agent with agents is "Stop all", shown beside Send while only its agents work.
- **Attachments.** The message box takes files by Attach, a paste or a drop, as chips.
  - A big PNG, JPEG or WebP is scaled to 2,000 px first.
  - A file the daemon would refuse, or the model can't read, says why on its chip and holds Send
    (`attachments.ts` mirrors the daemon's checks).
  - A sent message's images show as thumbnails that open full size, its other files as chips that
    download (`file-chips.tsx`). Retry sends them again, and Edit can drop some.
- **The Config tab** shows a hire's role and hirer, an agent's type, what it and its agents have
  spent, and the agents it hired. Its Tools are the Director's in a chat with it, for every chat
  (`right-sidebar.tsx`).
- **The Tasks tab** shows the chat's task list, each task handed to a hire opening into the hire's
  own, from its tree's team stream (`tasks-tab.tsx`).
- **Following.** An open chat starts following its events when the list says a turn started
  there.

## Settings

A dialog over the page (`settings-dialog.tsx`), its pages grouped by whose settings they are:

| Group | Pages |
| --- | --- |
| You | Profile, Security, Notifications, Appearance |
| Agents | Director, Models, Machines |
| Teams | Organizations, Providers, Usage |
| Server | All accounts (the server's owner alone) |

- Its header names the open page and what it applies to. Under 720px it shows the list or one
  page, with a Back button.
- **Settings → Director** sets who answers asks, the context limits and what compacts, each on a
  row, and links to the Prompt tab for its notes and the Tools tab for its tools.
- **Settings → Machines** shows each online machine's hardware (its GPUs with their memory, else
  its CPU, and its RAM) and Free, or Busy with why ("Busy · on battery"), from `GET /api/machines`
  (`machine-settings.tsx`, [machines](machines.md#what-it-has-and-when-its-free)).
- **Settings → Usage** shows the account's storage, then for each team it manages its pool
  (`pool-settings.tsx`, [spend](spend.md#the-pool)): what is left of what was put in, this hour's
  spend against its most with Go on once it's spent, and forms to add money, set the most an hour
  and a top-up: "Top up to" a level, weekly, or kept full with "Most a month" (and what this
  month's top-ups put in). Under it, its keys (`key-balances.tsx`,
  [spend](spend.md#keys-balances)): a line each ("Anthropic: about $41.00 left · expires Jan 31 ·
  about $20.00 unused at this pace"), Forget, and a form to enter one with its expiry. Then the
  teams' spend and the ledger.
- **Settings → Appearance** is per device (`prefs.ts`, in `localStorage`): the mode, the palettes,
  the accent, tinted backgrounds, Corners (Square, or Round from `styles/corners.css`, the one
  file that sets a radius), and how tool calls, your messages and the chat's width show.

## Needs you

The count of asks the user holds (`awaiting_approval` with `awaiting_with` null) plus paused
chats, computed in the browser from the session list stream with no request of its own
(`needsYou(sessions)`). An archived agent and everything below it count for nothing. It shows on
the Agents item in the left strip, in the tab's title ("(2) Director") and, where the browser has
it, as the installed app's badge (`navigator.setAppBadge`).

## The Agents page

`routes/agents.tsx`, `projects.ts`. What needs you, then the board as cards in a grid the page's
width (one column on a phone), those that need you first; then the tickets and the schedules.

- **A card** is a manager, yours or hired, or a chat with the Director once it has hired anyone,
  with the agents it hired as rows (a worker whose hirer isn't listed gets its own card). Until
  then a chat with the Director is only in the chat list. It shows its project and machine,
  state, title (two lines at most), kind, model and who started it; what it and its agents
  spent; context against its model's window, and the cache share; the asks it holds; its last
  report (three lines, as markdown); and when it was last active.
- **Its left edge** is its project's colour: one of the theme's four `hue-*` tokens, by a hash of
  the folder's path (`themes.ts` picks the four so none looks like the accent or like a state).
  The Director's is a plain line.
- **Opening.** A card's title and its hire rows open the team view with that agent chosen
  (`/team/:id`).
- **Its menu** archives or unarchives any agent, and stars or deletes a chat you started. Archived
  cards fold under "Archived (n)" at the end.
- **Tickets** (`tickets-section.tsx`, from `GET /api/tickets`, [agents](agents.md#tickets)):
  waiting and running ones first, in the daemon's order, each with its state (Waiting, Running,
  Needs you, Done, Failed or Dropped), priority, machine, "by an agent" and when it last moved;
  its result, folded past a short line; Open chat; and Drop on a waiting one. Ended ones follow,
  five shown and the rest folded. The list reads again with the board, and every 30 s.
- **Add ticket** opens its form (`ticket-editor.tsx`): a title, the brief, a priority (Now, Soon
  or Whenever), the GB of GPU it needs (empty for none), and the chat's own folder and model
  menus, as the schedule form has them
  (`draft-setup.ts`).
- **Save as ticket,** on a message of yours (`message-actions.tsx`), opens that form on the
  Agents page with the message as its brief.

## The team view

`routes/team.tsx`, `team-view.tsx`, `team.ts`, `team-stream.ts`. A page of its own, `/team/:id`,
showing the tree agent `:id` is in from its root, with `:id` chosen.

- **Reaching it.** The Agents page's cards open it. A chat whose tree has a hire links to it from
  the top bar ("Team"), and it links back to the chosen agent's chat ("Chat"). From it, the chat
  list opens another chat's team view while that chat has a hire (`chat-groups.ts`'s `chatPath`).
- **Its data.** It follows the tree's team stream ([agents](agents.md#the-team-view)), the whole
  window first and then only new events.
- **The timeline,** at the top: a row per agent, depth first, the archived folded into one, with
  its model calls (from `call_ms`; a call stored before that existed is "about"), reviews, tool
  runs, waits for a decision, and a running turn growing on the daemon's clock.
  - A row's bars are its project's colour: a call solid, a tool run paler, a review a thinner
    band. Red is a tool that failed or a call that was denied, cyan what runs now, and the accent
    a call left to someone and the wait for their answer.
  - An agent waiting for its hires draws nothing: the briefs and reports that join its row to
    theirs show the hand-off.
  - Idle gaps over two minutes are cut from the axis. "This run" starts at the newest message you
    sent; "All" is the tree's history.
- **Below,** on the left, the agents as cards (kind, project, state, model, tasks done and the one
  being worked on, spend), over the chosen agent's chat. Choosing a row, card, task or event opens
  that agent's `/team/:id` with the stream kept.
- **Then a column each:**
  - Tasks: the root's list, each task handed to an agent opening into that agent's own;
  - Events: the window's spend (models; Jev's screens; the reviews Jev passed on), then the events
    newest first. A tool call and its review are one row ("Jev 0.62 → reviewer … · medium risk ·
    allowed", Jev's cost and the reviewer's apart), and a failed call shows the first line of its
    result. They filter by kind, to what failed, or to the chosen agent.
- **Narrow screens.** Under 64 rem, Tasks goes over Events; under 720 px, one of Team, Chat, Tasks
  and Events shows at a time.

## Streams and shared state

- **Every server-sent stream** (the chat list, a turn's events, a tree's team, sign-ins to
  approve) opens through `useEventSource` (`event-source.ts`). The browser reconnects by itself
  after a drop and after the daemon's `renew`. A refused stream reads once and opens again a second
  later, or stays closed where it has no read (the sign-in stream).
- **The shell's state** is four contexts, read by `useOpenChat`, `useChatList`, `useCatalogs` and
  `usePage` (`shell-state.tsx`), so a streamed entry renders again only what reads the open chat.
- **Tests** are in `apps/web/test`, run by Vitest: the plain modules' as `.test.mjs` in Node,
  components and hooks as `.test.tsx` in happy-dom, with a fake EventSource and fetch
  (`test/support`).
- **The theme** is tokens (`app.css`, `themes.ts`); a test holds the palettes to their contrast
  minimums and the stylesheets to the tokens (README, Check).

Plans: `plans/ui-polish.md`, `plans/markdown-rendering.md`, `plans/message-actions.md`,
`plans/model-picker.md`, `plans/settings-overhaul.md`, `plans/corners.md`,
`plans/unified-director.md`, `plans/team-view.md`, `plans/web-structure.md`,
`plans/chat-attachments.md`, `plans/workspace.md`, `plans/ui-overhaul.md`, `plans/ui-system.md`,
`plans/work-queue.md`.
