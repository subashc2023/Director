# UI polish: 4rem frame, settings modal, themes, per-call context

Status: built and merged (themes 9728eeb, per-call context d33852f, 2026-11-13). Branch `ui-polish`, off `workspace`. The user said "go ahead and get started",
so this plan is a record rather than a proposal waiting for approval.

## Goal

The user's ten points, 2026-11-13:

1. The frame's bars and corners are 4rem.
2. The top-left corner is the logo: a "D", with "irector" after it when the left sidebar is open.
   The top-right corner names the right sidebar's active tab. Each sidebar's tabs are large
   square icons, stacked vertically when collapsed and in a row of their own under the top bar
   when expanded.
3. Settings opens as a modal over the page instead of replacing it.
4. Settings moves from the bottom-right corner into the user menu. The modal has its own sidebar:
   Account (what `/account` was) and Appearance.
5. Theming:
   - more choice;
   - neutral zinc/obsidian darks instead of navy;
   - a guarantee that text, controls and states never end up the same colour as what is behind
     them.
6. The transcript loses the per-reply model, cost and tokens and the "This turn" line. The Context
   tab gets session totals at the top and an itemized list of every model call: tokens, cost and
   cache hit rate.
7. Less copy:
   - the model hint is cut by half or more;
   - the message box placeholder says "Send a message";
   - the Enter / Shift+Enter hint sits beside Send.
8. The footnote under the context breakdown goes.
9. The "a tool that is off isn't offered" line goes.
10. Tool descriptions stop saying they return JSON, and `get_budget`'s description is rewritten.

## Decisions

### 1. Tabs and toggles

The expand/collapse toggle is the first square of each sidebar's tab strip:

- **Left:** the strip's left end.
- **Right:** the strip's right end when expanded, and the top of the column when collapsed.

So the toggle never moves under the pointer. When the right sidebar is collapsed its top-right
corner is empty, and the bottom-right corner is always empty. The corners stay part of the frame.

Superseded later on 2026-11-13, at the user's request: the toggles moved to the top row. The left
one sits at the right end of the logo's corner when expanded, and in the top bar just outside the
logo's square when collapsed. The right one is the right end of the top-right corner, filling its
square when collapsed. The strips hold only the tabs.

### 2. The settings modal is component state, not a route

A route would replace the page behind it, and keeping the page needs "background location"
routing. The modal is a native `<dialog>` opened with `showModal()`, which gives:

- focus containment;
- Esc to close;
- an inert page behind it.

The `/settings` and `/account` routes go. Account forms call the API directly instead of through
route actions.

### 3. Themes are data in TypeScript, applied as CSS custom properties

`themes.ts` holds:

- the palettes: light Zinc and Stone; dark Zinc, Obsidian and Navy (the old dark, kept as an
  option);
- the accents: Amber, Blue, Green, Violet and Mono, each with a light and a dark shade.

`prefs.ts` applies the chosen palette and accent to `<html>` with `style.setProperty`. CSP allows
this, since it is CSSOM, not a `style` attribute. `app.css` holds no colour literals: `body` falls
back to the system colours `Canvas` / `CanvasText` until the tokens are applied.

`--on-accent` is computed: black or white, whichever contrasts more with the accent.

*Rejected:* palettes as CSS blocks checked by parsing CSS. Parsing to check contrast is more
fragile than checking data.

### 4. The colour guarantee is a check in `pnpm check`

`scripts/check-themes.mjs` runs under Node 24, which strips types natively. It fails when either
of these breaks:

- **Contrast.** Every palette × accent combination meets the contrast rules below.
- **Colour use in `app.css`.** The file has no colour literals, and every `var(--x)` it uses is a
  token or a layout variable.

The contrast rules use the WCAG 2 ratio unless noted:

| Foreground                    | On                                          | At least                  |
| ----------------------------- | ------------------------------------------- | ------------------------- |
| `--fg`                        | `--bg`, `--surface`, `--surface-2`, `--raised`, `--control` | 7                         |
| `--fg-muted`, `--danger`      | the same five                               | 4.5                       |
| `--accent`                    | the same five                               | 3 (WCAG 1.4.11, non-text) |
| `--on-accent`                 | `--accent`                                  | 4.5                       |
| `--line-strong`               | `--bg`, `--surface`, `--raised`             | 3                         |
| each `--seg-*`                | `--surface`, `--surface-2`                  | 3                         |
| `--surface-2`                 | `--surface`                                 | 1.15                      |
| `--line`                      | `--bg`, `--surface`                         | 1.3                       |

Two pairs must also be far enough apart in OKLab:

- the `--seg-*` colours from each other;
- `--accent` from `--danger`.

Control borders are `--line-strong`; the old controls used `--line`, which was nearly invisible on
navy.

### 5. Cache hits come from OpenRouter's usage

`usage.prompt_tokens_details.cached_tokens` and `cache_write_tokens` are always included
(OpenRouter's usage-accounting docs, read 2026-11-13).

### 6. Context refresh during a turn

The per-call list comes from the context route. The UI refetches it whenever a new transcript
entry arrives, not only when a turn starts and ends: one loopback GET per entry.

## Interfaces

### Daemon (agent: daemon)

- **Migration 5:**
  ```sql
  ALTER TABLE chat_entries ADD COLUMN cached_tokens INTEGER;
  ALTER TABLE chat_entries ADD COLUMN cache_write_tokens INTEGER;
  ```
  Both are NULL when not reported.
- **`Completion`** gains `cached_tokens: Option<u32>` and `cache_write_tokens: Option<u32>`,
  parsed from `usage.prompt_tokens_details`. `insert_assistant` stores them.
- **`SessionSpend`** gains `cached_tokens: u32`, the sum. Its `prompt_tokens` stays the total
  prompt tokens, cached ones included.
- **`SessionContext`** gains `calls: Vec<ModelCall>`, newest first, at most `MAX_LISTED_CALLS` =
  200. `spend.model_calls` gives the full count.
  ```rust
  #[derive(Debug, PartialEq, Serialize, TS)]
  #[ts(export)]
  pub struct ModelCall {
      /// The assistant entry's id.
      pub id: i64,
      pub created_at: String,
      /// The model that answered, as the endpoint reported it.
      pub model: String,
      pub prompt_tokens: Option<u32>,
      pub completion_tokens: Option<u32>,
      /// Prompt tokens read from the provider's prompt cache.
      pub cached_tokens: Option<u32>,
      /// Prompt tokens written to the cache (models with explicit caching only).
      pub cache_write_tokens: Option<u32>,
      /// Total cost, BYOK charge included; None when not reported.
      pub cost: Option<UsdNanos>,
      /// Names of the tools this call asked to run, in order; empty when it only replied.
      pub tools: Vec<String>,
  }
  ```
- **`ChatEntry`** is unchanged.
- **Tool descriptions:** no "as JSON" or "Returns … as JSON"; `get_budget` gets one short
  sentence. The tool outputs are unchanged.

### UI

- **Theme module.** `themes.ts` (agent: themes) exports:
  - `type ThemeMode = "light" | "dark"`;
  - `type TokenName`, a union of the token names without `--`;
  - `interface Palette { id; label; mode; colors: Record<Exclude<TokenName, "accent" | "on-accent">, string> }`;
  - `interface Accent { id; label; light: string; dark: string }`;
  - `const PALETTES: readonly Palette[]` and `const ACCENTS: readonly Accent[]`;
  - `function themeTokens(palette, accent): Record<TokenName, string>`.

  `theme-check.ts` exports `themeProblems(palettes, accents, tokensFor): string[]` (it takes the
  data as parameters, so it needs only type imports) and
  `cssProblems(css: string, knownVars: readonly string[]): string[]`.
- **The tokens:**
  - surfaces: `bg`, `surface`, `surface-2`, `raised`, `control`;
  - text: `fg`, `fg-muted`, `danger`;
  - lines: `line`, `line-strong`;
  - accent: `accent`, `on-accent`;
  - context meter: `seg-system`, `seg-tools`, `seg-messages`, `seg-reserve`;
  - effects: `shadow` (a box-shadow value) and `backdrop` (the dialog's backdrop colour).
- **Prefs.** `Prefs` gains `lightPalette`, `darkPalette` and `accent`, defaulting to zinc, zinc and
  amber. `theme` stays the mode: system, light or dark.
- **`ChatView`** gains `lastEntryId: number`, the context refetch key.

## Tests and end-to-end check

**Daemon:**

- parsing `cached_tokens` and `cache_write_tokens`, present and absent;
- the context route lists calls newest first, each with its tools, capped at 200, with the cached
  total;
- migration 5 runs on a version-4 database.

**UI:**

- `check-themes` passes, and fails when a palette colour is changed to break a rule (shown once);
- typecheck and build pass.

**Live, on a copy of the database with a free model:**

- the frame is 4rem;
- the tab strips sit in both states, and the toggles stay put;
- Settings opens as a modal from the user menu, with Account and Appearance;
- each palette and accent applies and survives a reload;
- after a turn the Context tab lists the calls with tokens, cost and cache %;
- the transcript shows no meta lines;
- the mobile layout works.

## Steps

1. A commit with this plan.
2. Daemon (agent): migration 5, parsing, `ModelCall`, tool text.
3. Themes (agent): `themes.ts`, `theme-check.ts`, `scripts/check-themes.mjs`, and a
   `check:themes` script. Not wired into the root `check` until `app.css` is migrated.
4. UI (me): the 4rem frame, logo, tab strips, settings dialog and user menu, the per-call context
   list, and the copy.
5. Merge. Then migrate `app.css` to the tokens, wire Appearance and `check-themes` into
   `pnpm check`, and run the live check.

## Risks

- **Migration 5** adds nullable columns, so older builds can still read the database; no backup
  is needed beyond the existing one.
- **Prefs:** a stored `theme` keeps working; new fields fall back to their defaults.
- **Routes:** `/settings` and `/account` stop existing, and bookmarks to them land on the 404
  page.

## Progress

- `f418f06` Plan.
- `9e2e89a` Theme data and the contrast check (agent, merged as `9728eeb`).
  - 25 palette × accent pairs pass.
  - A deliberately broken `fg-muted` failed 25 checks.
- `6a9b374` and `660758b` Migration 5, the per-call list and the tool text (agent, merged as
  `d33852f`).
  - 206 daemon tests pass.
  - Making the parser ignore `cached_tokens` fails the parsing test and the context-route test;
    I ran this after the merge.
- `af31fee` The UI, plus a follow-up commit with fixes from the live check.

### Live check

On a copy of the database, with the free model, on port 7787. The user's own daemon was holding
7777.

Verified:

- the 4rem frame and the logo;
- the strips in both states, with the toggle staying put;
- the settings modal from the user menu:
  - a profile save updates the user corner;
  - Esc closes it;
- Obsidian with Blue, then Light with Stone and Green, each surviving a reload;
- a live turn adds its two calls to the Context list as entries arrive;
- the transcript has no meta lines;
- the phone layout, and the right sidebar as an overlay;
- no console errors.

Fixed during the check:

- the sign-ins table's visually hidden header stretched the dialog's scroll area;
- the settings panel kept its scroll position between tabs;
- the key hint squeezed the chips to their icons on a short line, so it now hides first, through a
  container query;
- the session's "0% cached" counted calls that reported no cache data.

## Deviations

- **Bars on narrow screens.** Under 720px the bars are 3rem, not 4rem. Two 4rem sidebars took a
  third of a 375px phone.
- **Corners.** The top-right corner is empty while the right sidebar is collapsed, and the
  bottom-right corner is always empty.
