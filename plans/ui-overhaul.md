# The UI overhaul: colour with a job, your accent wherever something is yours, rows that scan

Status: Part A built on branch `ui-overhaul` (2026-11-27, not pushed). Parts B to F are proposed
and wait for your answers to the open questions. Progress is at the end.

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

Each part is a pull request of commits near 200 lines. A is built.

### A. The three you named (built)

- **Green is no accent.** `ACCENTS` loses it; a saved Green falls back to Amber. The theme check
  keeps every accent 0.12 from `success`, as it does from `danger`, so it can't come back.
- **What is chosen takes the accent's tint.** `accent-tint` is a derived token, checked for the
  text (7:1), muted text (4.5:1) and the dots, stripes and timeline bars (3:1) that sit on it. It
  fills the timeline's chosen row, label and card, the active tabs, the chat list's current chat,
  the settings' sections, option buttons, palettes, accents and pressed chips. This replaces the
  "chosen is neutral" half of `ui-system.md` (5); the Tools tab's policy pickers keep their own
  rule.
- **An event reads in two lines.** The time, the agent and what it took; then an icon for its kind,
  what it is and the rest, across the row. A failed call says **Failed** in red and its name stays
  the text's colour. Arguments read as the chat words them ("to: worker, title: Draft"), in the rows and in
  the timeline's tip.

### B. Colour roles, finished

1. **Your messages are the accent's** (open question 1). The bubble fills with the accent or is
   outlined in it; the fixed blue `bubble` token goes.
2. **A call that worked is quiet** (open question 2). Finished calls get a third style, the new
   default: a plain block with a green tick. Failed stays red, running cyan, asking the accent.
   "Whole block" and "Outline only" stay as choices.
3. **Meters are amounts, not verdicts.** Spend, context and storage fill in the accent and turn
   red near the limit. No green.
4. **The timeline is drawn in the row's project colour** (open question 3): a model call solid, a
   tool run at half strength, a review as the half-height band it already is; the Director's row,
   which has no project, in grey. Red (failed), cyan (running now) and the accent (waits for you)
   are then the only other colours on it. The context meter's three parts become three strengths
   of the accent. `seg-*` and `tool` go.
5. **The check holds the rule.** Each project colour stays 0.1 from the accent and from each
   state, picking four from a pool per accent, so no accent looks like a project.
6. **Accents in Green's place** (open question 4). Run through the check on 2026-11-27: Fuchsia
   (`#a21caf`, `#e879f9`) and Indigo (`#4f46e5`, `#818cf8`) pass in every palette. Pink, Rose and
   Orange are too near red; Teal and Lime too near green; Sky and Teal too near the cyan of
   "running".

### C. Rows that scan

1. **A message's row says what the message says.** For a brief, a report or an ask, the daemon
   sends the first line past the heading. (`chat/team.rs`, with its test.)
2. **A failed call's row gives the reason.** `TeamWhat::Tool` gains the result's first line when
   it failed (a new field; the bindings follow), shown after **Failed**.
3. **One name for a model everywhere:** the composer's, with the id in the tooltip.
4. **Events gets a Failed filter,** beside Calls, Tools, Sentinel and Messages.
5. **The timeline's label column resizes,** as the columns do, and a card's project name wraps
   rather than cuts.
6. **The top bar keeps one time,** "updated 1 min. ago", with the rest in its tooltip.

### D. More colour, where it helps

1. **Headings carry the accent:** a short accent rule before Timeline, Tasks, Events and each
   settings section.
2. **Surfaces lean toward the accent** (open question 5): each palette's greys mixed a few percent
   toward the accent, computed in `themes.ts` so the check covers the result.
3. **Small marks follow:** text selection, the caret and the scrollbar under the pointer.

### E. The code

1. **One `Segmented`** for the four. A `.chosen` rule set that every chosen thing shares.
2. **`app.css` splits by area** (base, shell, chat, team, settings), joined by Vite; the theme test
   reads them all.
3. **A `/style` page,** in dev builds only: every token and every control, to screenshot per theme.
4. **Sample data kept in the repo:** the seed this audit used, as `scripts/seed-ui.py`, for a fresh
   data folder only.

### F. The rest of the walk

The settings' other sections, sign-in and setup, the wiki and prompt pages, and the phone layout,
each in every palette. What it finds is fixed under the three jobs above; anything that needs a
decision comes back to you first.

## Options that lost

- **Keep kinds' hues and move the accents away from them.** Blue and Violet would have to go,
  which leaves Amber and Mono.
- **Derive every colour from the accent by turning the hue wheel.** It fits the brief best, but
  eleven colours don't fit the wheel (above), and contrast would vary by accent.
- **A new warning colour.** `ui-system.md` measured it: nothing fits between Amber and red.
  "Waits for you" stays the accent.

## Open questions

1. **Your messages:** the accent, filled (my pick), or keep a fixed blue as a third choice?
2. **Finished tool calls:** quiet by default (my pick), or keep the green block as the default?
3. **The timeline:** the row's project colour, with shade for model and tool (my pick), or keep a
   hue per kind and accept that it matches some accents?
4. **New accents:** add Fuchsia (my pick; Indigo passes too, but sits between Blue and Violet), or
   leave four?
5. **Tinted surfaces:** on, subtle, with an Off choice in Appearance (my pick), or off by default?
6. **The white band.** On the QA daemon the chosen row was grey (`#1c1c1f` on Obsidian's
   `#0a0a0b`), never white, in Chromium. If yours is white, which browser is it? Safari isn't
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
