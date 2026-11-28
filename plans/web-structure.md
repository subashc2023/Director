# The web app: a linter, component tests, then smaller pieces

Status: approved 2026-11-28 with every pick as written; done 2026-11-28: merged in pull request
#27 as `b43cea6` and deployed as director-0.1.0-b43cea652e.

This is the web app's line in `plans/repo-cleanup.md`'s Next plans. CI exists now, so each refactor
here is checked on every pull request. Five items are left; the sixth, app.css split by area, is
already done (`apps/web/app/styles/`, six files, 4,466 lines; app.css is 19 lines of `@import`s).

## Goal

1. `pnpm check` lints the web app with Biome. Formatting waits for your answer to question 1.
2. The web app has component tests (Vitest, happy-dom and Testing Library), and the four event
   streams are covered before any of them changes.
3. `Conversation` is a component of about 450 lines. Its event stream is a `useSessionEvents` hook
   and its transcript a `Transcript` component.
4. One `useEventSource` opens, reopens and closes every event stream.
5. The shell's state is four contexts, one per concern, so a streamed entry doesn't re-render the
   settings dialog and the chat list.

Not the goal: any change you can see in the app; the server; CSS; other large components
(model-menu.tsx is 624 lines, team-view.tsx 567).

## What's there now

Line numbers are from `main` at `f3ee5f9`.

### Tests

- `apps/web/package.json:10`: `check` is `pnpm run typecheck && node --test`. The root
  `pnpm check` (package.json:7) runs it, then the web build. CI runs `pnpm check` on Ubuntu
  (`.github/workflows/ci.yml`); a run takes about 7 minutes, nearly all of it Rust.
- 23 files in `apps/web/test/*.test.mjs`, 157 tests, all passing in under a second. Each imports
  only `test` from `node:test` and `node:assert/strict`.
- They test plain modules only: formatters, `mergeTeam`, the status words, the stylesheets' tokens.
  Node strips types from `.ts` files, so a test can import `../app/status.ts`.
- **`node --test` can't test a component as it stands.** Node doesn't transform JSX or load `.tsx`
  files. The app imports without extensions (`from "./api"`, 271 times), which Node can't resolve.
  There is no DOM. `team-stream.ts:5` imports `./team.ts` with its extension just so it can be
  tested.
- No component, hook or stream has a test.

### Lint and format

- No linter or formatter. No config for either, and none in `node_modules`.
- The code is consistent anyway, as if formatted by hand to Prettier's style at 120 columns: two
  spaces, double quotes, semicolons, trailing commas.
- I measured the 129 files Biome would cover (20,091 lines, without `app/bindings`): no tabs, no
  single quotes. 149 lines pass 120 columns. 34 of them are comments or long strings, which a
  formatter leaves alone. The other 115 are code it would wrap, in about 40 files; `team.ts` has 9
  and `team-view.tsx` 13.
- What a formatter would join (lines broken by hand that fit in 120) can't be counted by reading.
  I didn't run Biome: that downloads it, which waits for your OK. Step 1 measures it read-only.
- Biome's defaults don't match: tabs and 80 columns. At 80, 2,799 lines are too long.
- No lint suppressions anywhere (`eslint-disable`, `@ts-ignore`: none), no `innerHTML`, no `!`
  non-null assertions.
- Four lint findings are certain. Biome's `useExhaustiveDependencies` reports a dependency an
  effect doesn't read, and four effects list one only to rerun: `reconnects` at
  conversation.tsx:247, sessions-stream.ts:48 and team-stream.ts:68, and `hasTranscript` at
  conversation.tsx:176.

### `Conversation`

- `conversation.tsx` is 801 lines. `Conversation` runs from :87 to :773, 687 lines, in one
  function with 24 `useState`s.
- **The event stream** (:178-247): opens `/api/sessions/:id/events` while a turn runs, applies
  `state` and `live` events, tells a drop from a `renew`, and after a refusal reads the session
  once and opens a new stream a second later.
- **The config** (:255-401): `setConfig`, `setAutopilot`, `compact` and the `ChatView` it
  publishes to the shell.
- **The actions** (:406-618): send, decide, stop, versions, run anyway, timers, jobs, the queue.
- **The transcript** (:620-641 and :702-768): turns, results, the streamed reply, the approval.

### Event streams

There are four, not three:

| Where | Stream | On a refusal | Other |
| --- | --- | --- | --- |
| conversation.tsx:193 | a session's events | reads the session, reopens after 1 s | drop vs `renew`; closes when the turn ends |
| sessions-stream.ts:23 | the chat list | reads the list, reopens after 1 s | `refresh` drops an answer older than the stream's |
| team-stream.ts:39 | a tree's team | reads the team, reopens after 1 s | `onopen` marks the next event whole |
| signin-requests.tsx:22 | sign-ins to approve | stops (a limited login gets 403) | reopens itself on `renew` |

The first three copy one pattern: a `reconnects` counter in state, a `cancelled` flag, a retry
timer and the same `onerror`. The fourth is its own.

### `ShellContext`

- shell-state.tsx:319-384: one `ShellState` of 33 fields, given by `ShellProvider` (:395-528) as
  one memoized value (:460-526).
- 32 files call `useShell()`, 50 times.
- Every consumer re-renders when any field changes. `view` changes with every new entry and every
  start or end of a turn (`lastEntryId`, `running`), and `sessions` with every push of the list.
  So the left sidebar, and every other component that calls `useShell`, re-renders while a reply
  streams.
- The concerns: the open chat (`view`, `setView`, `bottomSlot`, `context`); the chat list
  (`sessions`, `refreshSessions`, `waiting`); catalogs (defaults, tools, providers, machines, model
  machines, orgs, teams, models, model lists, pins, visibility, the Director); and the page
  (`settings`, the wiki counter, `limited`).
- The catalogs read the open chat: providers and model lists follow `view.teamId` (:412-413) and
  the models `view.provider` (:429-443). So the catalogs' provider sits inside the open chat's.

## Options and picks

1. **The test runner.**
   - **Vitest** (my pick). It runs tests through Vite, so `.tsx`, extensionless imports,
     `import.meta.env` and the CSS imports work as in the build, with nothing of ours to keep.
     It has fake timers and `vi.stubGlobal`. Its config leaves out the `reactRouter()` plugin,
     which isn't meant to run under Vitest.
   - `node --test` with a loader hook we write: Vite's own transformer for `.tsx`, our resolver
     for extensionless imports, and happy-dom registered by hand. No Vitest, but about 60 lines
     of glue that each new kind of import (assets, `?url`, `import.meta.env`) can break.
   - Playwright against a running app. Real, but slow, needs a daemon, and isn't a component test.
2. **The DOM.**
   - **happy-dom** (my pick). Faster and smaller than jsdom, and it has `ResizeObserver`, which
     conversation.tsx:165, entry-view.tsx:265 and message-rail.tsx:64 use.
   - jsdom. The usual default, but heavier, and it lacks `ResizeObserver` too.
   - Either way, tests use a fake `EventSource` of ours, not the DOM's: a test decides when the
     stream drops, renews or is refused.
3. **The 23 existing tests.**
   - **Move them to Vitest in the end** (my pick): one import line each, so `check` runs one
     runner. `node:assert` works under Vitest, so no test body changes.
   - Keep both runners. No churn, but two commands and two ways to write a test.
4. **Biome's formatter.** Biome formats and lints in one tool, with no plugins.
   - **Lint now; format later as one mechanical commit, after you see the count** (my pick).
     Step 1 lints and, read-only, measures the formatter set to match the current style. If you
     then say yes, the last step reformats everything in one commit that does nothing else. Its
     hash goes in `.git-blame-ignore-revs`, so `git blame` and GitHub skip it, and it isn't
     reviewed by hand or counted toward 200 lines. From then on `pnpm check` fails unformatted code.
   - Lint only, never format. No churn, but style drifts as more agents write code.
   - Format only the files a change touches (`biome check --changed`). No big commit, but each
     pull request carries unrelated reformatting for years.
   - Biome's defaults (tabs, 80 columns). Rewrites nearly every line.
   - ESLint and Prettier instead. Two tools, a dozen packages and plugins, and slower; Biome does
     both and needs no plugin for React's hooks rules.
5. **One `useEventSource`.**
   - **One hook for all four streams** (my pick). It takes a URL (null opens nothing), its named
     events, an optional `onOpen`, and an optional `refused` read. It tells a drop from a
     `renew`, and after a refusal runs the read and opens a new stream a second later; with no
     read, it stops, which is what the sign-in stream does now. Handlers are kept in a ref, so a
     render doesn't reopen the stream. The `reconnects` counters go, and with them three of the
     four lint findings.
   - The three that match, leaving the sign-in stream as it is. Smaller, but it keeps a second way.
6. **Splitting the shell.**
   - **Four contexts, one per concern, each with its hook** (my pick): `useOpenChat`,
     `useChatList`, `useCatalogs`, `usePage`. `useShell` stays while the consumers move, then goes.
   - One context, the file split in four. Easier to read, but every consumer still re-renders.
   - A selector library (use-context-selector, Zustand). Re-renders only what reads a field, but
     it's a dependency, and four contexts get most of the gain.

## Dependencies

All are dev dependencies, pinned exactly like the rest of package.json, at the release current
when their step lands. None reaches the build's output.

| Package | Step | Why |
| --- | --- | --- |
| `@biomejs/biome` | 1 | lint, and format if question 1 says yes; one native binary |
| `vitest` | 2 | the runner; a release whose peer range includes Vite 8 |
| `happy-dom` | 2 | the DOM |
| `@testing-library/react` | 2 | render components and hooks |
| `@testing-library/dom` | 2 | Testing Library's peer |

No `@testing-library/user-event` (`fireEvent` is enough here), no `@vitejs/plugin-react` (Vite
transforms `.tsx` by `tsconfig.json`'s `jsx: react-jsx`), no coverage tool.

**CI time.** Biome lints 129 files in well under a second. Vitest starts in a few seconds per run;
the component tests should add 10 to 20 seconds to a 7-minute run. The install grows by Vitest's
tree, cached by `pnpm/action-setup`. The release builds install dev dependencies too (Vite is
one), so they download a little more and ship nothing more. Step 2 writes the measured times in
Progress.

## Steps

Each step is one commit of about 200 lines, not counting the lockfile or moves, and leaves
`pnpm check` green. Each test lands before the change it protects.

1. **Biome lints in `pnpm check`.** `@biomejs/biome`, and `apps/web/biome.json`: the recommended
   rules, the formatter off, CSS and JSON off, `app/bindings` ignored. The web `check` starts with
   `biome lint`. Findings are fixed, or a rule that fights deliberate code is switched off in
   biome.json with a one-line reason. The four `useExhaustiveDependencies` findings get a
   `biome-ignore` with a reason; steps 6 and 7 remove three. If the fixes pass 200 lines, they
   split by rule. Progress records the count by rule, and what `biome format` (no `--write`) would
   change set to two spaces, 120 columns, double quotes and trailing commas: files and lines.
2. **Vitest, happy-dom and Testing Library, with the chat list's tests.**
   `apps/web/vitest.config.ts` (happy-dom; `test/**/*.test.tsx`; no `reactRouter()`).
   `test/support/event-source.ts`, a fake `EventSource` that records each instance and can open,
   send an event, drop (readyState CONNECTING, as a browser does) and refuse (CLOSED).
   `tsconfig.json` includes `test`. `check` runs `vitest run` after `node --test`.
   `useSessions`' tests: a `sessions` event shows the list; a refusal reads `/sessions` and opens
   a new stream a second later (fake timers); `refresh`'s answer is dropped if the stream sent a
   list after it was asked; unmounting closes the stream.
3. **The team stream's and the sign-in stream's tests.** `useTeam`: the first event after each
   open is whole, the next ones merge; `session` null opens nothing; another tree's team shows as
   none; a refusal reads the team and reopens. `SignInRequests`: a limited login opens nothing; a
   `renew` opens a new stream; the oldest request shows in the dialog.
4. **The chat's stream tests.** `ShellContext` is exported, and `test/support/shell.tsx` renders
   inside a memory router with a shell value tests can change. Window stubs for `scrollIntoView`.
   `Conversation` with a running session: a `state` event adds its entries; `live` events stream
   the reply and a `reset` starts it over; a `state` that isn't running closes the stream; a drop
   shows "Lost touch", a `renew` doesn't; a refusal reads the session and reopens after a second,
   from the newest entry (`after=`); a draft opens no stream. Tests find things by role and text.
5. **`useSessionEvents`.** The stream (conversation.tsx:178-247) with `live`, `streamError` and
   `reconnects` moves to `app/session-events.ts`. `Conversation` gives it the session, whether it
   runs, the newest entry's id and what to do with a `state`. Mostly a move; step 4's tests pass
   unchanged.
6. **`useEventSource`, with `useSessions` and `useTeam` on it.** `app/event-source.ts` per pick 5,
   with its own tests against the fake: named events, null opens nothing, drop and `renew`,
   refused with and without a read, a new handler doesn't reopen, unmount closes. Steps 2 and 3's
   tests pass unchanged.
7. **`useSessionEvents` and `SignInRequests` on `useEventSource`.** The last `reconnects`
   counter and the last `biome-ignore` for them go. Steps 3 and 4's tests pass unchanged.
8. **`Transcript`.** The turns, results and streamed reply (conversation.tsx:620-641, :702-768)
   move to `app/transcript.tsx`. `Conversation` ends near 450 lines. A test renders a transcript
   with a tool call waiting for approval and finds Allow. Mostly a move.
9. **The shell's tests.** `ShellProvider` with `fetch` stubbed: the providers load for the open
   chat's team; the context numbers reload when a new entry arrives; `refreshSessions` reads the
   list; `useShell` outside the provider throws.
10. **Four contexts.** shell-state.tsx splits per pick 6, nested so the catalogs read the open
    chat. `useShell` merges the four, so no consumer changes yet. A test: a component that reads
    only the chat list doesn't re-render when the open chat's view changes. Step 9's tests pass
    unchanged.
11. **The consumers move to the narrow hooks,** a batch of files per commit (32 files, 50 calls),
    then `useShell` goes. Probably two commits.
12. **One runner** (question 3). The 23 `.test.mjs` files import `test` from `vitest`, Vitest
    includes them, and `check` drops `node --test`. 157 tests before and after.
13. **The reformat,** only if question 1 says yes. The formatter on, as measured in step 1;
    `biome format --write` in one commit with nothing else, its hash in `.git-blame-ignore-revs`;
    the web `check` runs `biome ci`, which lints and checks the format.

## Risks, rollback and what you'll see

- **Tests through the whole `Conversation` are wide.** They render the composer and the entry
  views too, so a markup change elsewhere can fail them. Finding by role and text keeps that down.
- **The fake `EventSource` is ours.** If it doesn't act like a browser, the tests pass and the app
  breaks. It models only what the code reads: CONNECTING after a drop, CLOSED after a refusal,
  named events and `onopen`. Step 4's tests are written against today's code, so they show
  whether it's close enough before anything changes.
- **Lint rules can churn.** A rule switched off says why in biome.json; turning one back on later
  is a one-line change with its fixes.
- **The four contexts.** A field put in the wrong context shows as a type error, since each hook
  returns only its own. The catalogs reading the open chat is the one ordering to keep; step 9
  covers it.
- **The reformat** touches most files at once and conflicts with any branch open at the time. It
  lands when nothing else is in flight.
- **Rollback:** revert the commits. Removing a dev dependency is a package.json line and the
  lockfile. No schema, data, route or binding changes.
- **Deploy:** nothing requires one. It can go out with the next.
- **What you'll see:** nothing in the app. In the repo: `biome.json`, `vitest.config.ts`,
  `test/support/`, about 40 new tests, `session-events.ts`, `event-source.ts`, `transcript.tsx`,
  a shorter `conversation.tsx`, and a `pnpm check` that lints and is 10 to 20 seconds longer.

## Out of scope

- CSS and JSON in Biome; the root `scripts/*.mjs`; `app/bindings` (generated by `cargo test`).
- Browser tests (Playwright), coverage targets, React Compiler.
- The rest of `Conversation`: its config (:255-401) as a `useChatView` hook (question 6), and its
  actions.
- Other large components: model-menu.tsx, team-view.tsx, org-settings.tsx.

## Open questions (my pick first)

1. **Biome's formatter:** lint now; reformat as one commit in `.git-blame-ignore-revs` after you
   see step 1's count. Or: lint only; or format only touched files.
2. **The runner:** Vitest, not `node --test` with a loader of ours.
3. **The 23 existing tests:** moved to Vitest (step 12), so there's one runner.
4. **The DOM:** happy-dom, not jsdom.
5. **The sign-in stream on `useEventSource`:** yes, so all four streams share it.
6. **`Conversation`'s config as a `useChatView` hook too:** not in this plan. After step 8 it is
   about 450 lines, and a config hook would take it near 300; a short plan of its own if you want
   it.

## Progress

- 2026-11-28: approved with every pick (`fa79a76`). All 13 steps are built on the branch
  `web-structure`; you said yes to the reformat after step 1's count.
- Step 1 (`5d5b20e`): Biome 2.6.9. The first run found 69: `noArrayIndexKey` 18,
  `useExhaustiveDependencies` 12, `useSemanticElements` 9, `useAriaPropsSupportedByRole` 8,
  `noAutofocus` 6, `useKeyWithClickEvents` 4, two each of `useTemplate`, `useOptionalChain`,
  `noImplicitAnyLet` and `useIterableCallbackReturn`, and one each of `useHookAtTopLevel`,
  `noAmbiguousAnchorText`, `useAriaPropsForRole` and `noAriaHiddenOnFocusable`. 16 are fixed; 9
  keep a `biome-ignore` with its reason; 44 are rules switched off in the config with theirs:
  `noAutofocus`, `useSemanticElements`, `noArrayIndexKey`, and the dependency rule's report of a
  dependency an effect doesn't read (11 of its 12, each an effect listed to run again, which
  React's own lint allows). So the `reconnects` ignores the plan expected were never needed. The
  config is `biome.jsonc`: Biome refuses comments in `biome.json`.
- The reformat, measured read-only (two spaces, 120 columns, double quotes, trailing commas): 66
  of the 129 files, +804 −311 lines. 93 of the lines it replaces are over 120 columns; the rest
  are joins and re-indents.
- Step 2 (`5e0c197`): Vitest 5.1.2, happy-dom 21.0.4, @testing-library/react 16.3.3 and /dom
  10.4.2. `node --test` had to name its files, since Node also runs the `.ts` under `test/`. The
  support adds a fetch stub whose responses read on promises alone, and `settle()`. Locally Biome
  lints in under 0.1 s and the component tests run in about half a second; CI's added time shows
  on the pull request.
- Steps 3 (`596b535`) and 4 (`1d69e73`) as planned. Each new test was checked by breaking the code
  it covers.
- Step 5 (`9d4289d`): the hook reads the newest entry and the state handler through React's
  `useEffectEvent`, not a ref.
- Step 6 (`8134ef3`): `useEventSource` reopens inside its effect, so no counter in state. It also
  takes a `query` read at each open (the chat's `after=`) and gives each event's handler a way to
  close the stream (a state that isn't running).
- Step 7 (`8207064`): one change you could notice in a log, none on screen: the sign-in stream no
  longer opens a new EventSource on `renew`; the browser reconnects when the daemon ends it, as for
  the other three. Its renew test says so, and a new one checks that a refused stream isn't asked
  again.
- Step 8 (`ecc2abb`): `Conversation` is 561 lines, not about 450: the plan counted more than
  moved. The rest is its config and its actions (question 6).
- Steps 9 to 11 (`c48da10`, `8b7c329`, `aeb5389`, `8aea3d8`): one `ShellProvider` keeps the state
  and gives four memoized values, so no nesting of providers was needed. `models` is memoized now:
  a harness chat's list was new each render, and would have changed the catalogs with every view.
- Step 12 (`96f8c85`): Vitest runs the module tests as a project in Node and the components in
  happy-dom: 157 and 41, 198 in all. The README, AGENTS.md and ARCHITECTURE (The web app) say so.
- Step 13 (`ff9597d`, then `1b02f61`): the reformat, on the branch's code, changed 73 of 145 files,
  +843 −323, in a commit with nothing else, listed in `.git-blame-ignore-revs`. The next commit
  turns the formatter on in `biome.jsonc` and has the web check run `biome ci`, so unformatted
  code now fails it.
- 2026-11-28: merged in pull request #27 (`b43cea6`) once its CI and then `main`'s passed, and
  deployed as director-0.1.0-b43cea652e.
