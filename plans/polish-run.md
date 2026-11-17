# The polish run

Status: **approved 2026-11-17 with every pick** ("Approve with picks"), and **built the same day**
(steps 1–9, `8ca13f4..7d9e0c5`). Pushed and deployed 2026-11-17 with your go-ahead (`eb9edaa`, live as
`director-0.1.0-eb9edaaa01`; see "Deploy" under Progress). Open question 1 takes its
pick: the copy changes, and downloads get a plan of their own. Open question 2 had no pick; the
approval is read as going ahead with the Tauri cut. Parent: `plans/v1-roadmap.md` ("Then the
polish run"), which comes after phase E. Phase E's deploy day is done except item 10, the first
invite, which waits for you.

## Progress

- Step 1 `8ca13f4`: redaction. The sentinel builds its own endpoint and stores "it couldn't be
  reviewed: {err}" as the review's reason, so `redact` became a method on `Endpoint` rather than
  one point in `Inference`. Every holder calls it: `Inference`'s calls and lists, the sentinel's
  two calls, and the two log lines that print a provider's text. A key that the 300-character
  cut splits is blanked too (a tail under 4 characters stays: the public `sk-`). Tests: a call,
  a cut message, a model list, a review reason. Each fails with redaction off, showing the key.
- Step 2 `94c3549`: the Tauri cut. The lock went from 616 packages to 375, with nothing added or
  changed. The README's web line now says the app can be installed (`manifest.webmanifest`,
  `standalone`). Left on disk, untracked and waiting for your OK to delete: `apps/desktop/`
  (`node_modules` and the generated `src-tauri/gen`).
- Step 3: error text.
  - The missing-key message says "No OpenRouter API key: add one in Settings → Providers." Nine
    tests asserted the variable name. They now assert the key's label, except
    `an_upstream_401_is_a_502_naming_the_variable`, a rejection message this step doesn't touch.
  - `network_failure` names the cause from the source chain. Both refused-connection tests
    failed on the old text ("error sending request").
  - **L2 changed from the pick:** one timeout of 45 s instead of per-call ones. The calls that
    wait on someone else turned out wider than machine listings. Folder listings and locks wait
    up to 10 s on the daemon, and model lists and the OpenRouter pages up to 20 s (a priced list
    can wait 20 + 20 s). Per-call timeouts would leave the next such route with the same bug. A
    timeout now says "directord didn't answer within 45 seconds"; a daemon that's down still
    fails at once. `check:api` fails if the two are merged again.
- Step 4: the first run.
  - The model menu's no-key note is now `NoKeyNote`, shared with the composer. When the chat's
    team has no key for the model's provider, the composer shows it in Send's place, and Enter
    doesn't send either.
  - The text is shorter than the plan's: "No key: add one" for a manager (the link's title says
    Settings → Providers), and "No key: ask an owner or admin" for a member. At 800 px the
    longer text squeezed both chips.
  - `chipName` is checked in `check:picker` rather than a new `check:labels`. There is no pure
    `keyNote`: what's left of it is the component's one branch, checked in the browser.
  - Checked on a fresh QA daemon. After sign-up the note shows before anything is sent. Enter
    with text sends nothing: no chat, no error, the text kept. The link opens Settings →
    Providers. After saving a placeholder key, the note goes and Send returns. The chip reads
    "Claude Haiku 5.5", titled "OpenRouter: anthropic/claude-haiku-5.5". Nothing was sent with
    the placeholder, and it was removed after.
- Step 5: phones and narrow widths. Three changes from the pick:
  - **The breakpoint is the existing 720 px one** (`NARROW` in `prefs.ts`), not a new 40rem.
    Under it the side columns take no width. A closed sidebar shows only its toggle, at its end
    of the top bar: the right toggle moved there like the left one, and the logo and account
    corners hide while their sidebar is closed. Open sidebars cover the page, as before.
  - **The chips have a floor without padding short labels.** A fixed `min-width` on a
    non-wrapping label makes the whole text the button's minimum, so it can't shrink. With
    `min-width: 0` instead, its contents spill over the next chip. So a label longer than seven
    characters (`cuttable` in `format.ts`, marked `data-long`) breaks anywhere and is clamped to
    one line. Its minimum is then 7ch: six characters and the ellipsis. Shorter labels stay as
    they are.
  - **The chip hides its thinking level under 720 px.** The level is still in its label for
    screen readers and in the menu. The docked bar is one fixed-height row, so it can't wrap;
    on the floating card, Send (or the no-key note) wraps under the chips.
  - Checked in the browser on the QA daemon, with a fake Ollama for a docked chat (nothing sent
    anywhere else), at 375×812, 800×700 with the chat list open, and 1280×800:
    - no sideways scroll, and no overlap between the chips and Send;
    - nothing spills out of a chip, and every icon stays 14 px;
    - labels show whole where they fit, and long ones keep 7–12 characters and the ellipsis;
    - short labels ("~", "o3") keep their own width;
    - on the phone, each sidebar opens over the page with its tabs, the account menu in the
      left one's footer, and its toggle back in the top bar when closed.
  - Not covered: below 360 px the docked row's minimum (about 316 px plus the bar's padding)
    no longer fits, so it scrolls sideways.
- Step 6: the Wiki's list and the Machines text.
  - `wiki-list.tsx` holds the list (moved from the route), `useWikiPlace` and `wikiHref`, which
    the route uses too; its `clientLoader` went.
  - Under `/wiki` the left sidebar lists the pages, with a new page's path on top as New chat
    is, then the filter.
  - The shell's `wikiChanged` counts saves and deletes, and the list reloads on each. With the
    count's bump after a save removed, a saved page wasn't listed (4e). With it, the page shows
    at once, and a deleted one goes.
  - With the sidebar closed and no page open, the page says "Show the pages to pick one or
    make one", and the link opens the sidebar (`openLeft`, which the toggle uses now too).
  - Machines says "Get director-machine from whoever runs this server" instead of pointing to
    the README.
- Step 7: the 500-entry notice, the agent type, the manual's limits.
  - L3: `SessionState.has_older` is computed only for a load without `after` that came back
    full. `chat_store::has_before` asks whether the branch has an older entry. The web keeps it
    from the first load and from each whole reload (branch switch, edit, Run anyway), and shows
    "Older entries aren't shown: this chat has more than 500." Test: 500 entries give false, 501
    true, and a read after an id false. It failed with the flag forced off.
  - L6: `Session.agent_type` is the hired type's name, and the Config tab's Agent section shows
    it as "Type". The hiring test asserts "tester", and failed with the name broken.
  - L5: `director/limits` now states the turn limits (200 calls, 2 hours) and the retries (4
    tries; waits of 2, 4 and 8 s, or what the provider asks, up to 60 s; no retry for a timeout
    or a refusal). `the_manual_states_the_turn_limits_and_the_retries` pins the numbers to the
    constants; it failed with the page saying 199.
  - Not seen in the browser yet: the notice and the Type row (left for the walk).
- Step 8: the flaky log test (L7). `load::capture::logs` installed the one global subscriber
  once and rebuilt tracing's interest cache only then. In tracing-core 0.1.36,
  `DefaultCallsite::register` adds the callsite to the list, works its interest out from the
  dispatcher it sees, then stores it, unlocked. A callsite first hit on another test's thread
  can store "never" just after the installer's rebuild set "always", and then never logs again
  in that run. The "request" line missing from this test's capture fits that, and so does it
  passing alone. Now every `logs` call rebuilds the cache, after the subscriber is surely set.
  There's no failing-first check: the race couldn't be produced on demand. The evidence is 10
  whole-suite runs in a row (`scratchpad\repeat-tests.ps1`): 697 passed and 0 failed each time,
  in 37–44 s. The script's own "runs with a failure" count read 10, but that was wrong:
  PowerShell's `-match` ignores case, so "FAILED" matched the test name
  `a_model_call_refused_failed_cut_off_…`. That says little about a race seen once before, so
  the flake isn't proven gone.
- Step 9, the walk: on a fresh QA daemon (data directory `scratchpad\qa-polish`, open sign-up,
  no keys), with the fake Ollama for a chat (nothing sent anywhere else).
  - First run on the phone: the no-key note before anything is sent; its link opens Providers.
  - Composer, with the label check, sideways scroll, overlap, and whether Send stays inside its
    card or bar (both docked and on the card, the real labels and long ones):
    - 375 px: 7–12 characters per chip;
    - 800 px with the chat list open: whole labels;
    - 1280 px with both sidebars: whole labels;
    - all clean.
  - **Found and fixed in the walk:** with both sidebars open at 800 px, the page is 200 px wide.
    There the chips' floors pushed Send out of the bar and over the right sidebar's corner.
    `.config-chips` now clips at its edge (`overflow: clip`, with room for focus rings): Send
    stays whole and clickable in the bar, and the chips are cut there. That layout has no room
    for both chips, and closing either sidebar brings them back.
  - The 500-entry notice and the Type row: seen by changing the chat's response in the browser
    (`has_older`, and a worker hired as "tester"), since 501 entries and a real hire need many
    model calls. Both rendered: the notice at the top of the transcript, "Type: tester" under
    "Role: Worker".
  - Wiki on the phone: the open sidebar lists the pages, and one made there appears at once.
  - Machines: the new text, and no README.
- **Deploy, 2026-11-17 04:58 UTC, with your go-ahead:** `eb9edaa` to director.subash.us as
  `director-0.1.0-eb9edaaa01`, by `release-linux.ps1` and `upgrade.sh`, as for `a64eb64`.
  - **Before:** the box was quiet (no turns or streams, load 0.06). The deploy kit and the schema
    code hadn't changed since `a64eb64`, and the box's units match the kit except the bridge
    socket's address, which `install.sh` set. The unpacked tarball held the new texts in
    `directord` and in the web assets.
  - **The run:** the sum checked on the box. `upgrade.sh` took `pre-upgrade-20261117T045835Z.db`,
    switched and passed its health check in 1.5 s. The old daemon stopped at 04:58:35.263 and the
    new one listened at 35.400; machine 3 relinked at 37.011. As the script does after a good
    upgrade, it pruned the oldest release (`13f6dbfc75`) and the previous pre-upgrade snapshot.
  - **After:**
    - schema 39 and `quick_check` ok, on both the snapshot and the live database;
    - 0 restarts and 0 warnings or errors;
    - from TOWER, all 85 tries of the public `/api/health` answered 200, one every 0.5 s across
      the restart;
    - the live site serves this build's `conversation-CFLvdG04.js`, with the 500-entry notice and
      the no-key note;
    - the other sites answered 200, 307 or 404 at their roots. I had no earlier list to compare
      them with, and the upgrade doesn't touch Caddy or their stacks.
  - **Rollback:** point `current` back at `director-0.1.0-a64eb64f61` and restart `directord`.
    No migration ran, so the snapshot isn't needed for it.

## Goal

A new user gets from sign-up to a first answer without help, on a phone and on a laptop. Then a
shared team key can't leak through an error. Then the roadmap's last cut (the Tauri app) is made,
and the low findings that were held for this run are closed.

"Done" is the walk below passing on a fresh data directory at 375, 800 and 1280 px, plus
`pnpm check` and the new tests.

## What the walk found

2026-11-17, on `a64eb64`: a QA daemon on 127.0.0.1:7797 over a fresh data directory, with open
sign-up and no keys. Sign-up as owner, then a chat, Settings and the Wiki at each width.

| # | Seen | Where |
|---|---|---|
| F1 | Sign-up lands in a new chat with **"Anthropic: Claude Haiku 5.5"** chosen and no key anywhere. Nothing says so until you send. Then a red line says **"No OpenRouter API key: add one in Settings → Providers or set OPENROUTER_API_KEY"**. The chip reads like the Anthropic provider, but the call goes to OpenRouter. On a hosted server only the operator can set a variable. The text isn't a link, though the Models tab and the model menu already link the same words. | `providers.rs:261-268`; tests `providers.rs:658`, `chat.rs:7559`; `main.rs:64` (the default model) |
| N1 | **375 px:** both icon strips stay, about 100 px of 375. The composer's folder chip shows "N" and the model chip **shows nothing**, leaving "· Medium". | `app.css` `.config-line`, the 719.98 px query |
| N2 | **800 px with the chat list open:** "No f…" and "Anthropic: C…", while the main area has room. The roadmap's 800 px finding still holds when the panel is open. | the same |
| E1 | Settings → Machines, empty: "Install director-machine on the computer **(see the README)**". A hosted user has no README, and the repository is private. | `machine-settings.tsx:242` |
| E2 | Under the **Wiki** tab, the left panel still shows the chat list ("+ New chat", "No chats yet."), and the Wiki page has a second list of its own. That second list doesn't show a page just made until the open page changes (superagent phase 4e). | `left-sidebar.tsx:60-64` |

Held up: Settings works at 375 px (its tabs scroll sideways). The side panels slide over the
content on a phone. The empty chat list, Usage ("No model calls.") and Models (a linked "No …
key") are fine.

### Lows held for this run

| # | Finding | Evidence |
|---|---|---|
| L1 | **A provider's error text isn't redacted on the chat path.** `openrouter.rs:616` swaps the key for `[redacted]` in OpenRouter's account-API errors. Model calls (`chat_completions.rs`, `anthropic.rs`, `openai.rs`) pass the provider's text through to the chat. A provider that echoes the key would show a **team's shared key to every member**, though "Teams share provider keys without revealing them". | superagent review; code read |
| L2 | `api()` has one 10 s timeout for every call, and a timeout reads **"Can't reach directord at …"**, the same as a dead server. Slow machine listings hit it. | `api.ts:3`, `:32` |
| L3 | A chat over **500 entries** shows the newest 500 with no notice. | `chat_store.rs:30` `PAGE_LIMIT` |
| L4 | A refused or reset connection says **"the model is unavailable: error sending request"**: reqwest's top-level text, with the cause in its source chain. | `chat_completions.rs:827`, `openrouter.rs` `transport_error` |
| L5 | The manual's `director/limits` page leaves out the turn limits (200 model calls, 2 hours) and retries (4 tries per call, waits of up to 60 s). The model can't tell a user why a turn stopped. | `docs/manual/limits.md`; `chat.rs:99-110` |
| L6 | The Config tab doesn't show a hired agent's **agent type**, though the context snapshot carries it. | `bindings/ContextSnapshot.ts`; `right-sidebar.tsx` |
| L7 | **Flaky log test:** `http::tests::a_request_logs_its_route_pattern_and_status_never_its_path` failed once and passed alone. `load::capture::logs` uses a thread-local subscriber. | superagent review |

### The cut: retire the Tauri app

This was the roadmap's question 4 pick, "the PWA does what it does". It touches:

- `apps/desktop/` (deleted);
- the workspace member in `Cargo.toml:3`;
- the `desktop` script in `package.json:8`;
- `README.md:41`, `:49`, `:69-72`, and `.gitignore:9`;
- comments in `app.css:138`, `vite.config.ts:8` and `react-router.config.ts:4`;
- `docs/ARCHITECTURE.md`: the diagram line, and decision 5 marked retired with the date. The
  decision stays as a record rather than being deleted.

`Cargo.lock` drops the desktop crate's tree (about 286 crates; the shared ones stay). The
pnpm lockfile drops `@tauri-apps/cli`. directord is unchanged: `tauri://localhost` and
`http://tauri.localhost` appear only in `http.rs`'s origin test, as origins that are refused,
and they stay there. There is no CI to change.

## Options and picks

1. **The first run (F1).**
   - *Pick:* when the chosen model's provider isn't ready for this account, the composer says
     so **before you send**. In place of Send it shows the model menu's existing note: "No key:
     add one in Settings → Providers" (a link that opens that tab). A member whose team holds
     no key sees "No key in this team; its organization's owners and admins add them." This
     reuses `providerReady` and `setSettings`. The server's message drops "or set
     OPENROUTER_API_KEY", since the README covers the variables for operators. The chip drops
     OpenRouter's "Vendor: " prefix ("Claude Haiku 5.5"), and its title names the provider.
   - *Else (a):* a first-run page after sign-up asking for a key. That's a new route and state,
     and it still leaves a later keyless chat to the red line.
   - *Else (b):* keep the full catalog name on the chip. It's honest about the vendor, but it's
     the longest label and the one that gets cut.
2. **Phones (N1, N2).**
   - *Pick:* under 40rem the collapsed icon strips are hidden, but the two panel toggles stay
     in the top bar. They already open each panel over the content with its tabs in a row, and
     the account menu is in the open left panel's footer, so nothing is lost. The composer's config line wraps under
     30rem: the chips on one row, Send on the next. A chip shrinks to its icon and at least six
     characters, never to nothing.
   - *Else:* a bottom tab bar on phones. That's a new navigation for two tabs.
3. **The Wiki's list (E2).**
   - *Pick:* under `/wiki` the left panel lists the wiki's pages (with the filter and New page),
     and the Wiki page drops its own list. The list lives in shell state, so it refreshes when a
     page is saved. That fixes 4e.
   - *Else:* keep both lists, and only refresh the page's list after a save.
4. **Machines on a hosted server (E1).** See open question 1.
5. **The 500-entry window (L3).**
   - *Pick:* `SessionState` gains `has_older: bool`. The chat shows "Older entries aren't
     shown: this chat has more than 500." at its top.
   - *Else:* "Load older" with a `before` cursor. That's real paging in the client, a follow-up
     if you want it.
6. **Timeouts in `api()` (L2).**
   - *Pick:* a timeout says "directord didn't answer within N s", and only a network failure
     says "Can't reach directord". Calls that wait on machines (listings) pass a longer
     timeout, through an optional `timeoutMs` that those callers use.
   - *Else:* one longer timeout for everything. That makes a dead server slower to report.

## Open questions (my pick first)

1. **How does a hosted user get `director-machine`?** The Linux build is already in every
   release tarball. Windows and macOS builds are made only from source.
   - *Pick:* the copy says what's true without the README: "Ask whoever runs this server for the
     director-machine program, then run the join command there." Serving downloads gets a plan
     of its own.
   - *Else:* directord serves the Linux binary from its release at
     `/download/director-machine-linux-x86_64`, and the page shows a `curl` line. Windows still
     needs a build.
2. **Do you still use the desktop window anywhere?** If so, the Tauri cut waits.

## Interfaces

- `providers::missing_key_message(name)`: "No {provider} {key}: add one in Settings →
  Providers." The variable name is no longer in the text.
- One redaction point. `Inference::endpoint` (`inference.rs:497`) builds every call's key and
  header secrets before any wire sees them. Each use of the endpoint (model calls at `:307`,
  `:385`; model lists at `:420`, `:434`) maps its error through
  `ChatError::redact(self, &Endpoint)`, which replaces each secret's text with `[redacted]`, as
  `openrouter.rs:616` does.
- `transport_error` (both clients): a connection that fails without a timeout names its cause
  from the source chain: "couldn't connect: connection refused", and the same for reset or DNS.
  The URL still stays out.
- `SessionState.has_older: bool`, a binding change: true when the branch has entries before
  the first one returned.
- `api(path, init, { timeoutMs })`: the third argument is optional. Its timeout error is
  distinct from a network failure.
- Web, pure and checked by script like `check:picker`:
  - `chipLabel(model)`: OpenRouter's "Vendor: Name" becomes "Name";
  - `keyNote(provider, managesTeam)`: which no-key note to show, or none.

## Tests and the end-to-end check

- directord (each fails if its change is reverted):
  - a fake provider that answers 401 with the key in its body. The chat entry's text and the
    API response say `[redacted]`, and the key appears in neither.
  - `missing_key_message` has no variable name. Its existing test,
    `a_missing_key_message_names_both_fixes` (`providers.rs:655`), changes its expected text
    and its name: an agreed behavior change.
  - a refused connection says "couldn't connect: connection refused".
    `a_dead_endpoint_is_unavailable` checks only the variant, so the text gets its own
    assertion.
  - `has_older` with 500 entries and with 501.
  - L7: the log test captures through a per-test global dispatcher. Then 20 runs of the http
    tests in a row, recorded.
- web: `check:labels` for `chipLabel` and `keyNote`, wired into `pnpm check`.
- **The walk again** (a scratch script, headless Chrome over CDP as in the earlier QA, on a fresh
  data directory, no paid calls):
  - first run: before sending, the composer shows the no-key note. Its link opens Settings →
    Providers. After a fake key is saved, Send returns.
  - 375×812, 800×700 with the chat list open, and 1280×800: no sideways scroll on the page.
    The folder and model chips each show at least six characters. Screenshots go in Progress.
  - Wiki: the panel lists pages, and a page just made appears there at once.
  - Machines, empty: the new text.

## Steps

Each step is its own commit and leaves `pnpm check` green.

1. **L1, redaction.** A security fix, so it goes first, with its test.
2. **The Tauri cut:** structural, with no behavior change in directord or the web.
3. **Error text:** the missing-key message, L4's causes, and L2's timeouts.
4. **The first run (F1):** the composer's no-key note, and the chip label.
5. **Phones (N1, N2):** CSS only, checked by the walk.
6. **The Wiki's list (E2)** and the Machines copy (E1).
7. **L3** `has_older` and its notice. **L6** the agent type in Config. **L5** the manual's limits.
8. **L7**, the flaky test.
9. The walk, then one deploy, with your approval at that time.

## Risks, rollback and what you'll see

- **Risks:**
  - Hiding the strips on phones changes navigation there. The walk checks every section is
    still reachable.
  - Dropping "Vendor: " could make two models look alike. The menu still groups by provider,
    and the chip's title names it.
- **Rollback:** each step reverts on its own. `has_older` is an added field. There's no
  migration.
- **What you'll see:**
  - new error texts (the variable name gone, connection causes named, timeouts told apart);
  - the no-key note before sending;
  - shorter model chips;
  - the phone layout;
  - the Wiki list in the panel;
  - the 500-entry notice;
  - the agent type in Config;
  - no desktop app, and no `pnpm desktop`.
- **No new dependency.**

## Not in this plan

- Serving `director-machine` downloads (open question 1's else).
- Paging older entries.
- **Ops follow-ups:**
  - `upgrade.sh` doesn't install or warn about unit-file differences;
  - the leftover `replaced-*` folders in `/var/lib/director`;
  - fail2ban;
  - closing port 22 behind CI over Tailscale.
- P2's paid check, which waits for your approval.
