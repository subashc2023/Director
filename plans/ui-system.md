# The UI system: one accent rule, status colours, one icon set, spacing tokens, the bottom-right corner

Status: approved 2026-11-20 ("now it's time for the big UI polish run"), taken with my first pick
on each open question below; built on branch `ui-system`. Progress is at the end.

## Goal

In your words (2026-11-19): more colour, icons and indicators, a unified style and a better style.
You also asked to "move the memory toggle and tool toggle to the empty space in the bottom right
(unless you were thinking of something else to put there)".

The review that day found a style with a clear identity: square corners, one monospace font, and
colours only as tokens, checked by a test. What it lacks is rules for how those parts are used. This
plan adds the rules, enforces them where a test can, and moves the two switches. It keeps the
identity.

## What's there now

Everything below was re-read in the code on 2026-11-19. The screenshots from that day's walk came
from a QA server on a free fake model. They aren't kept in the repo.

- **The accent marks almost everything.**
  - Every selected radio in a `.segmented` group is filled with the accent (`app.css:1613-1617`).
    That includes every tool's policy picker, so the Tools tab shows about 30 amber "Allow"s
    (`tools-tab.tsx:123-144`).
  - Meanwhile Send is a plain outlined button (`composer.tsx:260`, `.send` at `app.css:2768`).
    Only `button.primary` fills with the accent (`app.css:197-202`), and it is used in 7 places:
    sign-in, setup, reset, invites and approvals.
  - Other accent uses:
    - the logo's D (`app.css:404-406`);
    - the avatar (`app.css:1013-1023`);
    - the active tab's edge (`app.css:707-718`);
    - the Needs-you count (`app.css:687-699`);
    - every status dot (`app.css:953-978`);
    - a tool call waiting for approval (`app.css:2551`).
- **Statuses have two colours.**
  - The themes have `success`, `danger` and `tool`, plus the meter's `seg-*` colours, but nothing
    for "running" (`themes.ts:11-38`).
  - A working chat is a pulsing accent square, and one that asks you is an accent outline
    (`app.css:953-966`). At 8 px they differ only by fill.
  - The same states are mapped twice, with different words:
    - the chat list says "working", "needs approval", "paused" and "waiting"
      (`left-sidebar.tsx:257-266`);
    - the Agents page has its own `DOT` table and "Working", "Asks you", "Asks X" and "Idle"
      (`routes/agents.tsx:179-201`).
  - Machine rows show status as text only: "Online · offers models" or a muted "Offline · last
    seen …" (`machine-settings.tsx:228-236`).
- **Two icon systems.**
  - `lucide-react` 1.64.0 is installed and used in 7 files.
  - `icon.tsx` hand-draws 8 icons (older lucide paths) for 3 files: `copy.tsx:2`,
    `entry-view.tsx:9` and `message-actions.tsx:4`.
  - Sizes in use are 12, 14, 16, 18 and 22.
  - In Settings, the Organizations icon looks smaller because it *is* smaller. The nav's buttons
    are flex rows whose SVG may shrink (`app.css:1368-1377`), and "Organizations" is the one label
    long enough to squeeze it. Under 720 px the icons are hidden (`app.css:1558-1560`).
- **Spacing and type are raw values.**
  - Font size: 46 declarations using 15 values, from 0.7rem to 1.6rem.
  - Padding and margin: about 200 declarations using 19 lengths (1px to 32px, 1em, 1.5rem).
  - Gap: 60 declarations using 9 lengths.
  - Colours, by contrast, are guarded: `test/themes.test.mjs:15-20` fails on any colour literal or
    unknown variable in `app.css`.
  - Two comments still point to the test's old home, `scripts/check-themes.mjs` (`app.css:3`,
    `themes.ts:3`).
- **Empty and first-run states read as errors or dead ends.**
  - The OpenRouter panel fetches the balance and the key on every open (`openrouter-panel.tsx:16-17`)
    and shows each refusal as a red error with Retry (`Part`, `:94-116`). A new team's Providers tab
    therefore opens on two red errors, above key fields that already say "Not set"
    (`provider-settings.tsx:79-91`, `KeySource` `"missing"`).
  - The Agents page says "Nothing.", "No agents yet." and a bulleted "None"
    (`routes/agents.tsx:54`, `:74`, `:116`).
- **The font isn't bundled** (`app.css:17`). The JetBrains Mono Nerd Font is used where it is
  installed, else the system's monospace, so the look differs on every device. No UI text relies on
  the Nerd Font's icon glyphs (there are no private-use characters in `app/`). The CSP's
  `default-src 'self'` already allows a self-hosted font (`http.rs:614`).
- **Small things:**
  - The neon-grid backdrop sits behind every page (`routes/shell.tsx:138`), so it fills empty
    pages such as Agents and shows around the chat column.
  - "Account" and "Accounts" sit next to each other in Settings (`settings-dialog.tsx:37`, `:46`).
  - An open chat's top bar shows "Created 11/19/2026, 11:59:55 AM" (`routes/shell.tsx:127-129`).
  - On the Tools tab, the reads/writes tag wraps under long tool names but not short ones
    (`.switch-label` wraps, `app.css:1309-1315`).
  - Wide tables scroll sideways on a phone with no sign that they do (`.table-scroll`,
    `app.css:1756`).
  - There are two icon-button classes. `.icon-btn` has a base rule (`app.css:807`); `.icon-button`
    has only contextual ones, so the composer's × buttons get the default button look.
- **The two switches.**
  - The app has exactly two switch controls (`role="switch"`):
    - the draft's No memory switch, written inline (`conversation.tsx:661-672`);
    - `ToolSwitch` (`tools-tab.tsx:146-170`), which draws "All tools" and each toolset.
  - The bottom-right corner is an empty `<div className="corner br" />` (`routes/shell.tsx:155`),
    and has been since Settings left it (`plans/ui-polish.md`, Deviations).
  - Under 720 px the corner is hidden while the right sidebar is closed. It shows only at the
    bottom of the open sidebar's overlay (`app.css:738-775`).
- **Size today:** the built UI's JavaScript and CSS are 659,367 bytes, or 182,066 bytes with
  brotli (`apps/web/build`, built 2026-11-19 11:47).

## Assumptions

- **The identity stays:** square, no `border-radius`, one monospace face, colours only as tokens,
  and the five palettes and five accents.
- **No server change.** Every item here lives in `apps/web`. The bindings and the API stay as they
  are.
- **The "tool toggle" is the Tools tab's "All tools" switch.**
  - It and No memory are the app's only two switches, and they have the same markup.
  - Read together, the pair says what a chat can reach: its memory, and its tools.
  - The other reading, the right strip's Tools tab button, is open question 1.

## A measurement that changes the brief: no warning colour fits beside the amber accent

The brief proposed a new `warning` token for Ask, apart from the accent. I measured the candidates
against the check's own rules: the WCAG ratio on every surface, and OKLab distance at least 0.12
from the accent and from `danger`, the bar `theme-check.ts:50` sets for accent against danger.

| Mode | Candidate | vs amber accent | vs `danger` | Verdict |
|---|---|---|---|---|
| dark | `#f97316` orange | 0.155 | 0.080 | too close to danger |
| dark | `#fdba74` light orange | 0.048 | 0.171 | too close to the accent |
| dark | `#facc15` yellow | 0.057 | 0.245 | too close to the accent |
| light | `#9a3412` dark orange | 0.127 | 0.066 | too close to danger |
| light | `#854d0e` brown | 0.101 | 0.124 | too close to the accent |

Under the default Amber accent, any warning hue sits too close to either the accent or `danger`. So
this plan's pick is that **attention is the accent** (option B under 4 below), and the only new
token is `info`, for "running".

Candidates for `info` that pass:
- Dark, `#22d3ee`: at least 7.69:1 on every dark surface, at least 0.132 from every accent, 0.272
  from the user bubble, 0.163 from `success`.
- Light, `#0369a1`: at least 4.73:1 on every light surface, at least 0.120 from every accent, 0.171
  from `success`.

## Options and picks

### 1. What goes in the bottom-right corner

- **A. Both switches, Memory and Tools (my pick).** This is your request.
  - The bottom-left corner says who you are; the bottom-right then says what this chat can reach.
  - The draft card loses the switch row under it, and the Tools tab loses its top switch. Its
    "All tools" policy picker stays at the top of the tab.
  - So nothing is shown twice.
- **B. A plus a context meter** (for example "4%" with a thin bar), next to the plan for
  compaction warnings. It is useful, but it's a third thing in a small corner, and the Config tab
  already shows the meter. It's an option, not the pick (open question 4).
- **C. The right strip's Tools button.** This is open question 1.

### 2. The corner in each state

| State | The corner shows |
|---|---|
| Right sidebar open (24rem) | Two switches in a row: **Memory** and **Tools**. |
| Right sidebar collapsed (4rem square) | One square button with two small glyphs, `Brain` and `Wrench`; a glyph is dimmed and struck through when off. It opens a popover above the corner with the same two switches, as the account corner's menu does on the left (`left-sidebar.tsx:299-319`). |
| A draft | Memory is live. Tools is live. |
| An open chat | Memory is disabled and shows the chat's own setting: a chat keeps the memory it started with (`session.memory`). Its title says "Set when it starts". Tools is live. |
| No chat on the page (Agents, Wiki) | Empty, as today. |
| Under 720 px | The corner exists only at the bottom of the open right sidebar (`app.css:739`, `:771`), so the switches are there: open the panel, then switch. Each row is the bar's height (3rem), which is a fair touch target. |

- **Keyboard and screen readers.**
  - Both are native checkboxes with `role="switch"` and visible labels.
  - The disabled Memory switch keeps `aria-disabled` and its title, so its state stays readable.
  - The collapsed button's label names both states, for example "Memory on, tools on". It opens a
    `popover="auto"` panel with `aria-label="Memory and tools"`, and Esc and an outside click
    close it, as with the account menu.
- **The Tools switch keeps today's meaning.**
  - It is on when no toolset is hidden, and turning it on or off shows or hides them all.
  - In a chat with the Director it changes every chat with the Director, as the Tools tab says
    today. The corner says so in its title, "For every chat with the Director", not in more words
    on screen.

### 3. Labels

- **A. Positive labels, "Memory" and "Tools" (my pick).** Both read the same way: on means the chat
  has it. The current "No memory" switch is on when memory is off, the opposite of the switch
  beside it.
- **B. Keep "No memory".** It matches the docs' name for such a chat ("a No memory chat"), but
  then the corner's two switches mean opposite things when on.

Either way, the Tools tab's "no memory" tag on locked toolsets stays.

### 4. Status colours

- **A. Add `warning` and `info`, with warning apart from the accent.** The measurement above shows
  that no warning colour fits under the default Amber accent.
- **B. Attention is the accent, and add `info` (my pick).**
  - The accent's meaning becomes "act here": the one primary action on a view, and what waits for
    you.
  - `info` means running, and muted means paused, waiting or idle.
  - One token is added, and the theme test holds it, its tint and its distances.
- **C. A warning that is amber under every accent but Amber, and is the accent under Amber.** It
  keeps "yellow means attention" under the other accents, at the cost of a derived token whose
  colour depends on the accent.

One vocabulary, in a pure module (`status.ts`), drawn by one `StatusDot`:

| What | Tone | Shape | Words |
|---|---|---|---|
| A chat or agent working | `info` | pulsing square | Working |
| An ask you hold | `accent` | solid square | Needs you |
| An ask an agent holds | `fg-muted` | ring | Asks {agent} |
| Paused | `fg-muted` | solid square | Paused |
| Waiting for a timer or a command | `fg-muted` | ring | Waiting |
| Idle | none | none | Idle |
| A machine online | `success` | solid square | Online |
| A machine offline | `fg-muted` | ring | Offline |
| A key set, or not set | `success`, or `fg-muted` | solid, or ring | Set, or Not set |

Tool rows keep green for ok and red for failed (`app.css:2537-2546`). A running call gets an
`info` border, and a call waiting for approval keeps its accent border.

### 5. The accent rule

- **The accent fills** only the one primary action on a view: Send, and Allow on an approval. It
  also fills attention counts (Needs you) and the brand (the logo's D, the avatar).
- **A selected option is neutral:** (replaced by [ui-overhaul](ui-overhaul.md): what is chosen
  takes the accent's tint; the policy pickers below keep their rule) a `--fg` border, a
  `--surface-2` fill and bold text. That goes
  for Appearance's choices, the policy pickers and every `.segmented` group. Palette and accent
  swatches keep their own preview, with the same outline when chosen.
- **Navigation shows where you are** with the accent edge it has today (the tabs and the settings
  nav).
- **Policy pickers show meaning, not choice.**
  - Allow, the default, is quiet.
  - Ask, chosen, is outlined in the accent.
  - Deny, chosen, is outlined in `danger`.

  So a glance at the Tools tab shows only what differs from the default.
- **Stop** is outlined in `danger` while a turn runs.

### 6. Icons

- **One set: `lucide-react`,** already installed. `icon.tsx` goes. Its eight glyphs map to
  lucide's `Copy`, `PenLine`, `RotateCw`, `Check`, `ChevronDown`, `Shield`, `Wrench` and
  `CornerDownRight` (all checked in 1.64.0); a few strokes differ slightly from the old paths.
- **Three sizes,** exported as `ICON_SIZE`: `inline` 14, `menu` 16 and `bar` 22. The 12 and 18
  used today become 14 and 16.
- **No icon shrinks:** `svg.lucide { flex: none }`. That fixes Organizations.
- **Icons where they carry meaning:**
  - **Toolset headers on the Tools tab,** and on a tool row in place of the wrench, from a table
    keyed by toolset id:

    | Toolset | Icon |
    |---|---|
    | history | `History` |
    | wiki | `BookOpen` |
    | notes | `NotebookPen` |
    | files | `FileText` |
    | shell | `SquareTerminal` |
    | agents | `Network` |
    | models | `Trophy` |
    | wake | `AlarmClock` |
    | context | `Gauge` |
    | web | `Globe` |
    | llm | `Layers` |
    | python | `Code` |
    | terminal | `Terminal` |
    | an MCP server | `Plug` |
    | an id the table doesn't know | `Wrench` |

    The server owns the toolset ids. A new toolset gets the wrench until the table names it.
  - **Reads and writes** become `Eye` and `PenLine`, each with its word for screen readers, in
    place of the wrapping tag.
  - **Status dots** on machine rows and key rows (the table in 4).
- **Not OS logos.** Lucide has `Apple` but no Windows or Linux mark, and one brand out of three
  would read as a bug. The OS stays as text.

### 7. Spacing and type as tokens

- **Tokens in `app.css`'s `:root`,** next to the layout variables. They aren't colours, so not in
  `themes.ts`.
  - Space: `--space-1` to `--space-9` = 2, 4, 6, 8, 10, 12, 16, 24 and 32 px. These are the values
    in use; 10 px is kept because it appears 34 times.
  - Text: `--text-xs` 0.75rem, `--text-sm` 0.85rem, `--text-md` 1rem, `--text-lg` 1.15rem,
    `--text-xl` 1.3rem and `--text-2xl` 1.6rem (the logo).
- **The check,** in `cssProblems`:
  - It covers `font-size`, `padding*`, `margin*`, `gap`, `row-gap` and `column-gap`.
  - A value may hold only `0`, `auto`, `inherit`, `em` lengths (prose spacing that scales with the
    text), `1px` (hairline alignment), and `var()` of a known token. Lengths inside
    `calc()`/`min()`/`max()` follow the same rule.
  - It is turned on only once `app.css` passes, as the colour check was.
- **Two passes,** so that one changes nothing on screen:
  1. **A codemod** on a real CSS parser (PostCSS, already in the tree under Vite, run from a
     script that isn't committed) replaces exact matches with their token. Nothing moves.
  2. **Snapping the rest by hand,** with screenshots before and after:
     - space: 3→4, 5→6, 7→8, 14→16, 18→16, 20→24, 22→24, 28→32, 1.5rem→24px;
     - text: 0.7→xs, 0.8→sm, 0.9 and 0.95→md, 1.05 and 1.1→lg, 1.25→xl, 1.4 and 1.5→xl or 2xl,
       whichever matches the screenshot.

### 8. Empty states and the first run

- **`EmptyState`:** one muted line and at most one action.
  - Agents:
    - "Nothing waits for you."
    - "No agents yet. The Director hires them as it works."
    - Papercuts: "No papercuts." instead of a bulleted None.
  - Providers: the OpenRouter panel draws a part only when its key is set (`KeyInfo.source` isn't
    `"missing"`). Otherwise there is one line, "Balance needs the management key.", and no request
    is made. A refusal while the key is set stays a red error with Retry.
  - Each key form leads with its `StatusDot` (Set or Not set).
- **The first run:** a short checklist on the empty draft, shown only while you have no chats and
  something is missing.
  - "Add a key" opens Settings → Providers. It is done when a provider is ready (`providerReady`).
  - "Add a machine (optional)" opens Settings → Machines.
  - Picking a model needs no step: the default model is chosen once a key works.
  - It is a pure function, so it is tested; the UI only draws it.

### 9. The font (open question 6)

- **A. Bundle JetBrains Mono (my pick).**
  - It's the face the CSS already asks for, under the SIL OFL 1.1.
  - It would be one variable `woff2` (every weight the CSS uses, 400 to 800) with its `OFL.txt`,
    in `public/fonts/`, under `@font-face` with `font-display: swap`.
  - It's served immutable like every asset, and no npm package is needed.
  - Its size isn't measured yet. My estimate is around 100 KB, which would be about half again
    the current brotli total. It is fetched once, then cached.
- **B. A proportional face for prose** (replies, settings text), with mono for code, tool rows and
  numbers. It reads better in long replies, but it changes the identity, so it's your call.
- **C. Keep the system fallback.** Free, but the app looks different on every device.

### 10. Small items

- **The backdrop** draws only on the empty draft (`view?.session === null`). Elsewhere the page is
  plain `--bg`, and the WebGL canvas doesn't run.
- **"Accounts" becomes "All accounts."**
- **The top bar** shows "Created 3 h ago" (`timeAgo`), with the full date in its tooltip and
  `dateTime`.
- **A tool's reads/writes** is an icon, so the row never wraps (6).
- **Wide tables** get a fade at whichever edge has more content: CSS only, a `--surface`
  gradient with `background-attachment: local`, so no script and no colour literal.
- **One icon-button class.** `.icon-button` folds into `.icon-btn`, the one with a base rule.
- **The two stale comments** point to `test/themes.test.mjs`.

### 11. Shared components, where three real uses exist

- **`Switch`** (`switch.tsx`): today's two copies, plus the corner.
- **`StatusDot` and `status.ts`:** the chat list, the Agents page, machines and keys.
- **`EmptyState`:** six or more places.
- **Not new components:**
  - **Buttons** stay CSS classes (`button.primary`, `.danger`, `.link`, `.icon-btn`). `.send`
    merges into `primary`.
  - **Tags** stay `.tag`.
  - **`.segmented`** is already one class.

  A component around a class adds nothing.

## Interfaces

```ts
// shell-state.tsx: ChatView gains
/** Whether the chat reaches past itself (other chats, the wiki, the notes). A draft's is its switch. */
memory: boolean;
/** Sets a draft's memory; null once the chat exists, which keeps the memory it started with. */
setMemory: ((on: boolean) => void) | null;
// lockedToolsets stays, derived from memory as now.

// tools-tab.tsx: what the Tools tab and the corner share
/** The chat's toolsets: the built-in ones, then its machine's MCP servers as last reported. */
export function useToolsets(view: ChatView): Loadable<ToolsetInfo[]>;
/** Shows (on) or hides every toolset, as the "All tools" switch did. */
export function setAllToolsets(view: ChatView, toolsets: readonly ToolsetInfo[], on: boolean): void;

// switch.tsx
export function Switch(props: {
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  /** A few words on hover, e.g. why it is disabled. */
  title?: string;
  children: ReactNode;
}): JSX.Element;

// status.ts: pure, no JSX, so node --test runs it
export type Tone = "info" | "accent" | "muted" | "success" | "danger";
export interface Dot {
  tone: Tone;
  shape: "pulse" | "solid" | "ring";
  /** What the dot means, for screen readers and its tooltip. */
  label: string;
}
export function sessionDot(session: Session, titles: ReadonlyMap<number, string>): Dot | null; // null: idle
export function boardDot(state: BoardState, titles: ReadonlyMap<number, string>): Dot | null;
export function machineDot(machine: Pick<Machine, "online">): Dot;
export function keyDot(key: Pick<KeyInfo, "source">): Dot;

// status-dot.tsx
export function StatusDot({ dot }: { dot: Dot }): JSX.Element; // data-tone, data-shape, role="img"

// empty-state.tsx
export function EmptyState(props: { text: string; action?: { label: string; onClick: () => void } }): JSX.Element;

// first-run.ts: pure
export type FirstRunStep = "key" | "machine";
/** What's left to set up, shown only while the account has no chats. */
export function firstRunSteps(input: { chats: number; providerReady: boolean; machines: number }): FirstRunStep[];

// icons.ts
export const ICON_SIZE = { inline: 14, menu: 16, bar: 22 } as const;
/** A toolset's icon; Wrench for an id this table doesn't know, Plug for an MCP server. */
export function toolsetIcon(id: string): LucideIcon;

// right-sidebar.tsx
/** The bottom-right corner: the open chat's Memory and Tools switches, or nothing without a chat. */
export function RightBottomCorner(): JSX.Element | null;
```

- **Tokens:** `themes.ts`'s `TokenName` gains `info` and the derived `info-tint`. Every palette
  lists `info`.
- **Theme rules** (`theme-check.ts`):
  - `info` on every surface and tint: at least 4.5;
  - `info` against each accent, `bubble`, `success` and `danger`: OKLab at least 0.1, the
    segments' bar.
- **CSS:** `test/themes.test.mjs`'s `LAYOUT_VARS` gains the `space-*` and `text-*` names.

## Tests and the end-to-end check

**Committed** (`apps/web/test/*.test.mjs`, the size of their neighbours):

- **`themes.test.mjs`:** the new `info` rules pass for all 25 palette × accent pairs. I'll break one
  palette's `info` once and watch it fail.
- **`theme-check` rules:**
  - Three fixture strings for the spacing and type rule: a raw `padding: 10px` and a raw
    `font-size: 0.8rem` are named, and tokens, `0`, `1px`, `em` and `calc(var(--bar) - 1px)` pass.
  - Then `app.css` itself passes.
- **`status.test.mjs`:**
  - every `Session` combination (running, held by you, held by an agent, paused, timer, jobs,
    idle) maps to the one dot in the table, the order of precedence included;
  - every `BoardState` kind does too;
  - machines and keys too.
- **`first-run.test.mjs`:** no chats and no key gives both steps; a key gives the machine step
  only; any chat gives none.

**End to end,** free, in a scratch script that is deleted after:
- **Setup:** a QA server on 127.0.0.1:7797 with its own data folder, the paid keys removed from its
  environment, and a fake OpenAI-compatible model as its Ollama. Headless Edge drives it over CDP.
- **Screenshots** at 1440×900 in dark and light, and at 390×844, of the draft, an open chat with a
  tool call, the Tools tab, Agents, Settings → Providers on a team with no keys, and Machines. I
  compare them with the 2026-11-19 set.
- **DOM and accessibility assertions,** from `Accessibility.getFullAXTree`:
  - a draft's corner has two switches named Memory and Tools;
  - an open chat's Memory switch is disabled;
  - Tools off hides every toolset on the Tools tab, and on shows them again;
  - the collapsed corner's button opens the popover, and Esc closes it;
  - on a phone, the switches are in the open panel's corner;
  - Tab reaches both switches after the composer;
  - a new team's Providers tab makes no `/openrouter/*` request (from the network log) and shows no
    `role="alert"`;
  - the backdrop's canvas exists only on the draft.
- **`pnpm check`** at every step, and the build size before and after (step 8 says what the font
  adds).

## Steps

Each step leaves `pnpm check` green and is one commit of about 200 lines; the codemod in step 2 is
mechanical and its script is shown in the commit message. Structural steps come first.

1. **Structural: the shared parts.**
   - `Switch` replaces its two copies.
   - `status.ts`, `StatusDot` and `status.test.mjs` take over both dot tables with today's colours
     and words, so nothing on screen changes.
   - `icon.tsx` is replaced by lucide imports and `ICON_SIZE`.
   - The two stale comments are fixed.
2. **Structural: spacing and type tokens, exact matches only,** by codemod. Nothing moves.
3. **Behavioural: status.**
   - Add `info` and `info-tint`, with their rules.
   - `status.ts` switches to the new table: working is `info`, and the Agents page and the list
     use the same words.
   - Machine and key dots; the running tool-row border.
4. **Behavioural: the accent rule.**
   - Selected options become neutral, and the policy pickers show only Ask and Deny.
   - Send becomes primary, and Stop gets the danger outline.
   - `.send` merges into `primary`, and `.icon-button` into `.icon-btn`.
5. **Behavioural: the corner.**
   - `ChatView.memory` and `setMemory`, `useToolsets`, `setAllToolsets` and `RightBottomCorner`.
   - The draft card's switch row and the Tools tab's top switch go.
6. **Behavioural: empty states and the first run.** `EmptyState`, the OpenRouter panel's gating,
   the key dots, the Agents copy, `first-run.ts` and its test.
7. **Behavioural: small items.**
   - The backdrop only on the draft, and "All accounts".
   - The top bar's relative time.
   - Toolset icons, and reads/writes as icons.
   - Table scroll shadows; `svg.lucide { flex: none }`.
8. **Behavioural: snap the remaining spacing and type, and turn the check on,** with screenshots
   before and after.
9. **The font,** only if you pick 9A or 9B, with its measured size in the commit message.

Then the end-to-end check, its numbers recorded here under Progress.

## Risks, rollback, what you'll see

- **What you'll see:**
  - Fewer amber fills: the Tools tab is mostly neutral, with only Ask and Deny marked.
  - Send is filled.
  - Running things are cyan or blue, and what waits for you is the accent.
  - The Memory and Tools switches sit in the bottom-right corner.
  - Toolsets and tool rows have icons, and machines and keys have dots.
  - A new team's Providers tab is quiet, and the first run shows a checklist.
  - The grid shows only on a new chat, and the top bar's time is relative.
  - After step 8, small spacing shifts (2 to 4 px) across the app.
- **Risks:**
  - **The Tools switch in the corner changes every chat with the Director.** Its title says so,
    but a corner switch reads as "this chat". If that confuses you in use, question 1's other
    reading, or a "Shared" tag, is the fix.
  - **On a phone, Memory moves into the panel,** a step further away than under the draft card
    (question 3).
  - **The spacing check** makes a raw length in `app.css` a failing test. A real one-off must
    become a token first, which is the point, and a cost.
  - **The font,** if picked, adds bytes to the first load.
- **Rollback:**
  - Each step is its own commit and reverts cleanly.
  - No stored preference, binding or API changes, so a revert needs nothing else.
  - The corner keeps `session.memory` and the Director's `hidden_toolsets` exactly as they are,
    so chats made either side of a revert are the same.
- **Nothing here needs approval beyond this plan.** No deploy, no paid calls.

## Not in this plan

- A proportional font for prose (question 6's B), unless you pick it.
- A context meter in the corner (question 4).
- Logos for providers or operating systems: lucide has none to match.
- A component library or Storybook. The parts above are a few files.
- Any server change.

## Open questions (my pick first)

1. **What is the "tool toggle"?**
   - *Pick:* the Tools tab's "All tools" switch, the app's other switch.
   - *Else:* the right strip's Tools button (`right-sidebar.tsx:7-10`). Moving it would leave
     Config alone in the strip.
2. **Status colours.**
   - *Pick:* attention is the accent, plus `info` (4B), since no warning colour fits beside the
     Amber accent (measured above).
   - *Else:* C, a warning derived from the accent.
   - *Or:* change the default accent away from Amber, and then add a real amber warning.
3. **On a phone:**
   - *Pick:* the switches live in the open panel's corner.
   - *Else:* under 720 px, Memory stays under the draft card, and the corner has only Tools.
4. **A context meter in the corner?**
   - *Pick:* not now; the Config tab has it.
   - *Else:* add it beside the switches as 1B, once the compaction-warnings plan settles what it
     should show.
5. **Labels:**
   - *Pick:* "Memory" and "Tools", both on when the chat has them.
   - *Else:* keep "No memory".
6. **The font:**
   - *Pick:* bundle JetBrains Mono (9A).
   - *Else:* add a proportional face for prose (9B), or keep the fallback (9C).
7. **The Tools switch when some toolsets are hidden:**
   - *Pick:* as today, off unless all are shown.
   - *Else:* show "9 of 12" beside it.
8. **"Accounts":**
   - *Pick:* "All accounts".
   - *Else:* "Server".

## Progress

Built on branch `ui-system` from db35e55. Each step's check: `pnpm --filter @director/web check`,
then a QA server on 127.0.0.1:7797 (scratchpad `ui/qa.mjs`: fake model on 11537, fresh data
folder, no keys; headless Edge over CDP; 24+ screens' screenshots and layout dumps, compared with
`ui/compare.mjs`; assertions in `ui/checks.mjs` and `ui/corner-checks.mjs`).

1. **Shared parts** (2d71ae2): `Switch`, `status.ts` + `StatusDot` (+ `status.test.mjs`), lucide
   for `icon.tsx`'s eight glyphs, every size from `ICON_SIZE`. Against db35e55 the only box that
   moved is Settings' close icon (18 → 16 px). Found and fixed: the pulse's reduced-motion rule
   never applied (same specificity, earlier in the file).
2. **Tokens, exact matches** (555d059, codemod in the commit message): 246 spacing and 30 type
   lengths. Every element's box, font size, padding, margin and gap equal step 1's on all 24
   screens.
3. **Status** (4855c2c): `info` #22d3ee / #0369a1 and `info-tint`; one table. Deviations: a paused dot keeps
   its reason (Stopped, Out of turns, Out of budget) instead of "Paused"; a key that can't be
   decrypted is a danger dot, "Unreadable".
4. **The accent rule** (dd0c1a8): chosen options, swatches and (beyond the plan's list, under its rule) on
   switches are neutral; policies mark only Ask (accent) and Deny (danger); Send is primary, Stop
   danger. Deviation: `.send` stays as the composer's end slot (Unlock uses it too); merging its
   layout into `primary` would have moved sign-in's button. One `.icon-btn`: every box equal to
   step 3's except Settings' close keeps its 36 px through `.settings-head .icon-btn`.
5. **The corner** (faa408c): as planned, plus the shell's children reordered so Tab goes from the
   composer to its controls and then Memory and Tools (it crossed the whole Tools tab first).
6. **Empty states and the first run** (9dc2d4b): as planned. Deviation: no `EmptyState`; no empty
   state needs an action, so it would only wrap the `<p className="muted">` each already is.
7. **Small items** (308495c): as planned. Deviation: a tool's reads/writes icon goes before its
   name, and a long name breaks after an underscore (`<wbr>`), never mid-word; after the name, the
   icon wrapped under long names at the panel's width.
8. **Snap and check** (scripts in the commit message): 10 exact edits first (a value kept in `em`
   or `calc` of a token, or a layout size named: `--avatar`, `--left-phone-w`), then 46 snaps by
   the table (29 spacing, 17 type; 1.4rem → xl, 1.5rem → 2xl, the nearest). Deviation: the compact
   Allow/Ask/Deny takes 7 → 6 px, not 8: at 8 `history_search` wrapped beside it; at 6 the names
   that wrapped in step 7 fit on one line. `cssProblems` now names any other length in a spacing or
   type property; on the pre-snap file it reports 54.
9. **The font** (9A): JetBrains Mono 2.305, `JetBrainsMono[wght].woff2` from JetBrains/JetBrainsMono
   at 02bb50b (master's "Built fonts"; the v2.304 tag has no variable woff2), its git blob hash
   checked against GitHub's: 113,672 bytes, weights 100-800, the OFL in its name table. 111 KB on
   top of the build's 207 KB brotli, fetched once. Deviation: it sits in `app/fonts/` (with
   `OFL.txt`), not `public/fonts/`: `url()` from app.css makes Vite name it by content under
   `/assets/`, which the server caches for a year, while `public/` files are `no-cache`. Italic is
   the browser's slant (the italic file would be another 123 KB). The installed Nerd Font names
   stay as fallbacks, so where it exists the swap moves nothing.
10. **Found reading the branch's diff:** the corner's Tools switch read "on" only with no hidden
    toolsets at all. The Director's settings are shared by chats on every machine, so an MCP server
    hidden in a chat on another machine kept it off in a chat that doesn't have that server, and
    turning it on couldn't clear it (the old All tools switch had the same flaw). It now reads the
    chat's own toolsets (`allShown`).

QA harness lessons: headless Edge needs `--disable-features=BackForwardCache` (cached pages kept
their event streams open and new navigations stalled after about 15 pages); its launcher exits,
so the harness stops Edge by its profile path; the daemon gives up on a model call after 120 s,
so a "running" chat is started per screen set. Once, a screen was captured before the theme's
tokens were on `<html>`; the harness now waits for them (cause not found, see Follow-ups).

**End to end** (8d8fc73, the QA server above): 44 checks pass, every assertion this plan lists
plus the font's (one face, 100-800, loaded from `/assets/` with a year's cache) and the Tools
switch's (on with another machine's MCP server hidden; the build before 8d8fc73 fails both). 34
screens in dark and light at 1440×900 and at 390×844, compared step by step. Build: code and CSS
204 KB → 207 KB brotli, plus the font's 111 KB. `pnpm check` passes: fmt, clippy with warnings
as errors, 1112 Rust tests, 90 web tests, the build.

**Deployed.** On "merge and deploy" (2026-11-20): direct-providers fast-forwarded to c39ead5 and
pushed; `release-linux.ps1` built director-0.1.0-c39ead50aa (no crate changed, so the Rust build
was cached); `upgrade.sh` installed it at 11:04:03 UTC (snapshot
`pre-upgrade-20261120T110403Z.db`), and both machines relinked within 1.5 s, with no errors in the
log. On director.subash.us afterwards:
- `/assets/JetBrainsMono-BeqGHA24.woff2` answers 200, `font/woff2`, 113,672 bytes, `public,
  max-age=31536000, immutable`;
- in the user's Chrome, JetBrains Mono is loaded at 100-800, and Memory and Tools sit in the
  bottom-right corner, both on, with all 13 toolsets shown.

No schema change; machines need no update. Rollback: director-0.1.0-c413242976 is still in
`/opt/director/releases` with the same schema, so point `/opt/director/current` back at it and
restart directord (`upgrade.sh` refuses a release that's already installed).

Follow-ups:

- The capture without the theme's tokens: not seen again in later runs, cause unknown. If a user
  ever sees an unthemed first paint, start from `prefs.ts`'s `apply` (app.css falls back to the
  browser's Canvas colours until it runs).
- A first visit draws in the fallback until the font arrives (`swap`); a `<link rel="preload">`
  from `root.tsx` would start the fetch before the CSS is parsed. Not measured on a slow link.
- Italic is the browser's slant of the upright face; the italic file is another 123 KB.
- The QA harness (screens, layout compare, 44 checks) lives in the session's scratchpad, not the
  repo; keeping it in `apps/web/scripts/` would make the next UI change cheaper to check.
- 9B (a proportional face for prose) is still your call.
