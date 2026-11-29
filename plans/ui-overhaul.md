# The UI overhaul: colour with a job, your accent wherever something is yours, rows that scan

Status: built, Parts A to F, on branch `ui-overhaul` (2026-11-27, not pushed or deployed). You
approved the picks on the open questions ("go ahead with your picks"); question 6, the white band,
is still open. What differs from the plan as first written is marked "As built". Progress is at
the end.

## Goal

In your words (2026-11-27):

- "The white background of the currently selected agent in the waterfall is garish in the dark
  mode, especially in the extra dark mode."
- "The colors that we choose in the appearance setting doesn't apply to a lot of areas. In fact,
  the director website itself should be more colorful in general."
- "Get rid of green from accents btw, that's reserved."
- "Color should be used to draw the users eyes. But here, in the events tab (in team view) for
  example, several items like agents_delegate and llm_map and files_read the names are showing
  up red. Also, sometimes the items within these tabs are formatted poorly, hard to make sense
  of it all without reading every single word."
- "We should look into the UI/UX/DX aspect of everything, and do a full pass over this."

## What's there now

Read in the code and seen on a QA daemon (127.0.0.1:7791, its own data folder, a seeded team of six
agents with 64 entries and 9 reviews) in Obsidian, Zinc dark and Zinc light, under Amber, Violet
and Blue. Seen so far: the team page, a chat, the Agents page, the Tools tab and Appearance. The
other views are Part F.

**The accent barely shows, by an earlier rule.** `plans/ui-system.md` (5) made every chosen option
neutral, to stop the Tools tab showing 30 amber "Allow"s. The cost: your accent coloured 37 rules,
almost all of them small marks (the logo's D, the avatar, an edge on the active tab, links, Send),
and everything *chosen* was `--surface-2` grey, the same grey as hover. That grey band is what
the timeline's chosen row was. (I saw grey there, not white: open question 6.)

**The colours that aren't the accent ignore it, and collide with it.** The user's bubble is always
blue, tool names always violet, the timeline's kinds and the projects' stripes are fixed hues.
Measured as the theme check measures (OKLab distance; under 0.1 reads as the same colour):

| Accent | Looks the same as | Where |
|---|---|---|
| Blue | your bubble (0.000, light), the timeline's Model (0.043, dark), project 1 (0.000, dark) | every palette |
| Violet | tool names (0.051, light), the timeline's Tool (0.062, dark), project 2 (0.041, dark) | every palette |
| Amber | project 4 (0.092) | the dark palettes |

Under Violet the timeline's Reviewer mark (the accent) and Tool bars are one colour. The fixed
colours also sit on each other: Model and project 1 (0.043), Tool and project 2 (0.066).

**Green did three jobs.** It was an accent, the colour of "worked" (tool calls, done tasks, online
machines), and also Jev's mark on the timeline and the fill of every spend meter on the Agents
page, where it says nothing about success.

**Status colour is loudest where nothing happened.** Every tool call that worked is a green-filled
block (`toolStyle` defaults to "Whole block"), so a working chat is a column of green, and the one
red block competes with twenty green ones. On the timeline seven hues compete with the red of a
failed call.

**The Events tab didn't scan.**

- A row was a three-column grid (time, agent, text). At the default width the text got about
  130 px and broke words apart: "anthropic/clau / de-sonnet-4.5".
- A tool's arguments were raw JSON, cut at 500 characters.
- A failed call painted the tool's *name* red, with no word saying why and no reason.
- Model calls, tool calls, messages and notices all looked alike: bold words, grey words.
- A brief's or a report's row shows its heading twice and none of what it says: the label is
  "Report from Worker #3" and the text under it is the stored message's first line, "Report from
  worker #3 (Draft the changelog):" (`head` in `chat/team.rs:785`, `REPORT` in `agents.rs:946`).

**Names and sizes aren't consistent.**

- A model is "Claude Sonnet 4.5" in the composer and `anthropic/claude-sonnet-4.5` on cards and
  in events.
- The timeline's label column is a fixed 13rem ("Ship the 0.2…"), and so is a card ("Manager ·
  harb…"), next to columns that now resize.
- The top bar says "Created 13 min. ago · updated 1 min. ago" on every page.

**The code (the DX part).**

- `app.css` is one file of 4,355 lines.
- The segmented control is written four times (`appearance-settings.tsx:88`, `team-view.tsx:45`,
  `tools-tab.tsx:186`, `usage-settings.tsx:392`).
- "Chosen" had no token, so each component picked its own grey.
- There is nowhere to see every token and control in every theme at once, and no kept sample
  data: this audit and the last two UI plans each hand-seeded a database.

## The rule this plan proposes: colour has three jobs

1. **Yours: the accent.** Where you are, what is chosen, what you can act on, and what you wrote.
   Its full fill stays for the one primary action and for what waits for you; its tint
   (`accent-tint`, the accent at 12% over the surface) fills what is chosen.
2. **State: three reserved hues, never an accent.** Green worked, red failed or was denied, cyan
   is running. A state is coloured only when it is worth a look: a call that worked is quiet.
3. **Which one: the projects' stripes.** Nothing else gets a hue of its own. Kinds of work (model,
   tool, review) differ by shade, shape and icon.

Hover stays grey, so hover and chosen are never the same.

**Why kinds lose their hues.** Counting the accent, three states, four projects and three kinds
gives eleven colours that must all differ. At the chroma these colours have (about 0.13), hues
under about 45° apart are closer than 0.1, so the wheel holds about eight. The collisions above are that
arithmetic, not bad picks.

## Parts

Each part is a run of commits near 200 lines on the one branch.

### A. The three you named (built)

- **Green is no accent.** `ACCENTS` loses it; a saved Green falls back to Amber. The theme check
  keeps every accent 0.12 from `success`, as it does from `danger`, so it can't come back.
- **What is chosen takes the accent's tint.** `accent-tint` is a derived token, checked for the
  text (7:1), muted text (4.5:1) and the dots, stripes and timeline bars (3:1) that sit on it. It
  fills the timeline's chosen row, label and card, the active tabs, the chat list's current chat,
  the settings' sections, option buttons, palettes, accents and pressed chips. This replaces the
  "chosen is neutral" half of `ui-system.md` (5); the Tools tab's policy pickers and its switches
  keep their own rule, since most of them are on.
- **An event reads in two lines.** The time, the agent and what it took; then an icon for its kind,
  what it is and the rest, across the row. A failed call says **Failed** in red and its name stays
  the text's colour. Arguments read as the chat words them ("to: worker, title: Draft"), in the rows and in
  the timeline's tip.

### B. Colour roles, finished (built)

1. **Your messages are the accent's.** `bubble` is derived from the accent and its edge is the
   accent; the fixed blue goes. Appearance says Filled or Outline.
   *As built:* whole on a light palette; on a dark one the accent is a light colour made to be
   read on black, and a long message in it glared, so the fill is the accent at 40% over the
   surface with white text.
2. **A call that worked is quiet.** A plain block with a green arrow at its result, the new
   default. Failed stays red, running cyan, asking the accent. "Green block" and "Outlines" stay
   as choices; a stored "fill", the old default, becomes Quiet. Tool names lose their violet.
3. **Meters are amounts, not verdicts.** A card's spend and context fill in the accent and turn
   red from 80% of the limit, as the storage bars already did. No green.
4. **The timeline is drawn in the row's project colour:** a model call solid, a tool run at 45%,
   a review a thinner band; the Director's row, which has no project, in grey. Red, cyan and the
   accent are the only other colours on it. `seg-*` and `tool` are gone.
   *As built:* a review's colour says how it came out (red denied, the accent left to someone,
   else the row's colour), not who reviewed; who did is still in the bar's words. An ask's line
   between two rows is the accent, dashed. The context meter's parts are the accent for the
   messages and two greys for the system prompt and the tool definitions: three strengths of one
   accent can't each keep 3:1 on the meter's track, and the messages are the part a chat can
   shrink.
5. **The check holds the rule.** `hue-1` to `hue-4` are picked per theme: the first four of a pool
   of six that keep 0.1 from the accent, from red, green and cyan, and from each other. The theme
   check holds every palette and accent to that, and to 3:1 as marks. "Thinking", which was
   written in the four as text, flows in the accent. On light palettes two of the old four sat
   within 0.1 of the error red; none does now.
6. **Fuchsia** (`#a21caf`, `#e879f9`) is the accent in Green's place.

### C. Rows that scan (built)

1. **A message's row says what the message says.** For a brief or a report the daemon sends the
   first line past the line that names its sender; for an ask, the call it waits on
   (`said` in `chat/team.rs`, with its test).
2. **A failed call's row gives the reason.** `TeamWhat::Tool` has `error`, the result's first
   line when it failed; the row shows it after **Failed**, without the tool's own name in front.
3. **One short name for a model** on cards, events, the timeline's tips and the sentinel's words:
   the chat list's ("Sonnet 4.5"), with the id in the tooltip.
   *As built:* the chat list's name, not the composer's, which needs the provider's catalogue;
   the composer says "Claude Sonnet 4.5". Usage's ledger keeps ids: it tells providers apart.
4. **Events has a Failed filter,** beside All.
5. **The timeline's names resize** by their right edge (8 to 28rem, kept with the other sizes),
   and a team card's project has a line of its own.
6. **The top bar keeps one time,** "Updated 1 min. ago", with both dates in its tooltip.

### D. More colour, where it helps (built)

1. **Headings carry the accent:** a short accent rule before Timeline, Tasks, Events, a sidebar
   panel's parts and each settings section.
2. **Backgrounds lean toward the accent,** on by default, with Backgrounds: Tinted or Plain in
   Appearance.
   *As built:* not a mix, which would dim text on them: each background and thin line keeps its
   lightness and takes a little of the accent's hue (OKLab chroma 0.014 dark, 0.008 light), so
   the theme check passes tinted and plain. Mono has no hue to lean toward, and Navy keeps its
   own colour.
3. **Small marks follow:** selected text is the accent's fill, the text cursor the accent, and a
   scrollbar the accent under the pointer.

### E. The code (built)

1. **One `Segmented`** (`segmented.tsx`) for the four.
   *As built:* no shared `.chosen` rule. What the chosen things share is the `accent-tint` token;
   one selector list for all of them would have to out-rank each component's hover rule across
   six files.
2. **The stylesheet is a file per area:** `styles/` base, shell, panels, settings, chat and team,
   in the order they were, listed by `app.css`. The theme test checks each one.
3. **A `/style` page,** in development only: every token of the theme in use and the main things
   drawn with them, under Appearance's own controls.
4. **Sample data kept in the repo:** `scripts/seed-ui.py`, for a fresh data folder only.

### F. The rest of the walk (done, with gaps)

Seen on the QA daemon: the Agents, Wiki and Prompt pages; the settings' Director, Usage, Models,
Providers and Appearance sections; and the team page and a chat at phone width. Found and fixed:

- A tool's argument that is a list or an object was raw JSON in a row. It reads in a line now
  ("title: Fix anchors, status: done; title: Rebuild").
- A team card said "Manager ·" over its project's name.
- A notice and another agent's message had the accent's edge, and an ask's card, which waits for
  you, had none. Swapped.

Not seen: sign-in, setup, invite and reset (outside the shell, and the QA account was signed in;
their rules were only read), Settings' Account, Organizations, Machines and All accounts, and
anything in Safari.

## Options that lost

- **Keep kinds' hues and move the accents away from them.** Blue and Violet would have to go,
  which leaves Amber and Mono.
- **Derive every colour from the accent by turning the hue wheel.** It fits the brief best, but
  eleven colours don't fit the wheel (above), and contrast would vary by accent.
- **A new warning colour.** `ui-system.md` measured it: nothing fits between Amber and red.
  "Waits for you" stays the accent.

## Open questions

1. to 5. Answered on 2026-11-27: build each as picked (the accent for your messages; quiet tool
   calls; the timeline in the project's colour; Fuchsia; tinted backgrounds with an Off choice).
6. **The white band.** On the QA daemon the chosen row was grey (`#1c1c1f` on Obsidian's
   `#0a0a0b`), never white, in Chromium. If yours was white, which browser is it? Safari isn't
   checked yet.

## Verification

- `pnpm check` after each commit's part.
- The theme test for every palette and accent, with each new token's rules.
- Before and after screenshots of the team page, a chat and the Agents page on the QA daemon, in
  Obsidian, Zinc dark and Zinc light, under each accent.
- Part C's server changes each get a test in `chat/team.rs`.

## Progress

- 2026-11-27: the audit above; Part A in three commits on `ui-overhaul` (5a0c838, 4881c51,
  2943f45). The web checks pass (134 tests). Seen on the QA daemon in Obsidian under Amber and
  Violet and in Zinc light under Blue. Not pushed.
- 2026-11-27: Parts B to F, after "go ahead with your picks".
  - B: fea0a92 (messages), 9cab69c (quiet calls), 82a06b7 (meters), f1b5978 (timeline), 81063f4
    (project colours and the check), 93abdbb (Fuchsia).
  - C: 8f87293 (the daemon: `said`, `TeamWhat::Tool::error`), c4106f6 (the reason and the Failed
    filter), e28d0a6 (model names), 459ef27 (top bar), 9b87151 (names resize).
  - D: b1d6423 (backgrounds), ea5456c (headings, selection, caret, scrollbar).
  - E: 1dbba35 (`Segmented`), 8bed990 (the stylesheet's files), 47580b3 (`/style`), 4112a73 (the
    seed).
  - F: 5ed6259.
  - `pnpm check` passes on the branch. Seen on the QA daemon in Obsidian under Amber and Fuchsia,
    Zinc dark under Fuchsia and Zinc light under Blue. Not pushed or deployed.
- 2026-11-29: the owner found the accent missing from much of the app, the right sidebar most of
  all, and chose one rule: what is on, chosen or a link is the accent's. This ends the exception
  for the Tools tab above.
  - A switch that is on is filled with the accent; its thumb is `on-accent`.
  - A tool's policy: Allow is chosen like any option (the accent's tint and edge), Ask is filled
    with the accent, and Deny is outlined in red on its tint.
  - A link in text (an `<a>` with no class) is the accent; a styled link (a card's title, a file
    chip) keeps its colour.
  - Light Amber is darker (`#9a5f08`, was `#a8680a`): as text it was 4.1:1 on the page.
    theme-check.ts now wants the accent at 4.5:1 on `bg`, `surface` and `raised`.
  - Left as they are, since they mean something else: green, red and cyan states, the projects'
    colours, the context meter's grey parts, tags and plain buttons.
