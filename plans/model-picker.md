# One model dropdown with pins, a slimmer bottom bar, Context folded into Config

Status: approved 2026-11-13, with the dropdown's layout taken from the user's screenshot (below).
All four steps built and checked, and committed (6c64e98).

Found in the browser while building step 4: the More models panel ran above the window's top and,
on a phone, past its right edge, and the rows' pin buttons were pushed out. Each panel is now
capped at the room above the button and right of it, and the list grows to fit names (up to
26rem), so side by side needs about 760px right of the button.

Found while building step 1: with Context inside Config, a model change no longer refreshed the
context (it used to refetch when the Context tab was opened), so the output reserve went stale.
The context now also refetches when the session's `updated_at` moves, which every settings
change does.

Asked for on review, before committing (built, uncommitted):

- The context meter and table drop the output reserve, and free space is the window less what
  the next call sends. The daemon still reports `output_reserve_tokens`; the web no longer
  shows it. On an API that refuses a prompt plus reply limit over the window, the chat can run
  out of room before the meter is full.
- The meter is one row per 256Ki tokens of the window or less, the window split into equal rows
  (200k: 1 row, 400k: 2, 1M: 4, 2M: 8). A row the context hasn't reached is a 2px line.
  `seg-reserve` leaves the theme data.
- The Config tab drops the Session section: the title is already the top bar's, and the creation
  time moves there, after the title. Found in the browser: at full width beside the title it cut
  the title to "Hel…" with the right sidebar open, so it wraps under the title when the two
  don't fit.
- Found in the browser: the calls table's visually hidden "Step" header, absolutely positioned
  with no positioned ancestor, stuck out below a scrolled Config tab and made the whole page
  scroll by 20px. Merging Context into Config made that common. `.panel` is now positioned, as
  `.settings-panel` already was for the same reason.

## Goal

In the user's words:

1. "If we move the model provider, model selection, thinking level to the chat text entry bottom
   bar area, and always set reply length to the highest it can go, we can trim the config tab,
   and move the contents of the context tab over here, getting rid of it entirely."
2. "Get rid of the Enter send and Shift enter new line from the bottom bar. Get rid of the tool
   counter and context usage from the bottom bar as well."
3. Then, replacing the three selects of (1): "one dropdown for model, where you can select from
   pinned models, select thinking levels from its own drop-side, and a more models section where
   I can see all models and pin and unpin".
4. On approval, with a screenshot of a menu: the pinned models, the current one checked; then one
   "Effort  Extra ›" row; then "More models ›"; each "›" opens a menu beside it.

Decided by the user when asked: pins are the account's, stored by the daemon; Settings → Models
(the visibility rules) stays and filters the More models list.

## Assumptions

- "Its own drop-side" (the screenshot): one Thinking row for the current model, showing its
  level, whose side menu lists the model's levels. Not a side menu per model. The row is called
  Thinking, as everywhere else in the app.
- The provider select goes: picking a model also picks its provider, so pins and More models
  span every provider. Each pinned row names its provider on the right, since the same model can
  come from two (Claude Haiku 5.5 on Anthropic and on OpenRouter).
- The screenshot's shortcut digits and Fast mode are not asked for and are left out; Director has
  no fast mode.
- The bottom bar keeps Send/Stop. "Working…" and "Needs approval" go with the key hint (they
  share its place): Stop already shows a turn is running, and the approval prompt is in the chat.
- The key hint stays as the message box's screen-reader description (visually hidden).
- "The highest it can go" is the model's own `max_output_tokens`. Where the provider doesn't say
  (Ollama, OpenRouter's auto router), there is no known highest, so the daemon's default (8,192)
  stays. Making the daemon itself default to the model's limit (or omit it where the API allows)
  would change what an unset limit means; not in this plan.
- The tab keeps the name Config, as the user called it, though it will hold no settings.

## Open questions

1. Rename the Config tab (it will show the model's facts, the context window and the calls)?
   "Session" fits. Kept as Config until you say.
2. Pins of a new account: none. The current model always shows in the pinned list, so the list
   is never empty; while there are no pins, a line says to pin from More models.

## Decisions

### Pins are a list per account, like visibility rules

Shape: `{ provider, model }`, in the order pinned. Migration 15:

```sql
CREATE TABLE model_pins (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    pins       TEXT NOT NULL CHECK (json_valid(pins) AND json_type(pins) = 'array'),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
```

A new `pins.rs`, built like `visibility.rs`: the daemon stores and checks; clients apply.

*Rejected:*

- Pins as visibility rules (pinned = shown): with no rule a model is shown, so every model would
  start pinned. Rules also have scopes (group, family) that pins don't need.
- A `pins` column on `model_visibility`: two concerns in one row, no smaller.
- A row per pin: the list is read and replaced whole, as with the rules.
- Browser storage: the desktop app and each browser would disagree (the user's choice).

### Interfaces

```
GET /api/models/pins -> { pins: ModelPin[] }
PUT /api/models/pins    { pins: ModelPin[] } -> { pins: ModelPin[] }
```

```rust
/// A model pinned to the top of the account's model dropdown.
pub struct ModelPin {
    /// A provider id (`providers::find`).
    pub provider: String,
    /// One of the provider's model ids (`providers::check_model`).
    pub model: String,
}
pub struct ModelPins { pub pins: Vec<ModelPin> }
```

`PUT` replaces the list. 400 for an unknown provider, a model id `check_model` refuses, a pin
listed twice, or more than 200 pins (a short list by intent; the bound keeps the body small).
422 for a body of the wrong shape (`deny_unknown_fields`). Account-scoped by `Extension<UserId>`
behind the existing login layer, like `/models/visibility`.

### The dropdown

One button in the bottom bar: the model's name, then its thinking level when it has levels
("Claude Opus 5.5 · High"), with the provider in its tooltip. It opens a popover (the Popover
API, which the user menu and the copy menu already use) above the button, placed when it opens
as the copy menu is.

- **Pinned:** the pins in the order pinned, each with its provider's name on the right; the
  current model is always there (first, when it isn't pinned) and checked. Choosing a row picks
  the model. A pin whose provider no longer lists it shows its id, can't be picked, and can be
  unpinned from More models.
- **Thinking ›**, when the current model has levels: its side menu has "Default (high)", then
  the levels, the current one checked. Choosing one sets the level.
- **More models ›**: its side menu has a search field, then every provider's models: the ones
  the visibility rules show (the current model kept, and pins the list lacks, so they can be
  unpinned), sorted by name (OpenRouter's names start with their author, so they group by it).
  Each row picks the model by its name and has a pin button (`aria-pressed`). A provider
  without a key links to Settings → Providers; a list that failed says so with Retry.
- With a mouse, hovering a "›" row opens its side menu; a click or tap opens it too. Where the
  two panels don't fit beside each other (under about 760px to the right of the button), the
  side menu replaces the list, with a Back row.
- Keys: Up/Down move through the open panel, Right opens a side menu, Left closes it, Escape
  closes the popover (light dismiss).
- Plain buttons, not ARIA menu roles: a menu item can't hold a pin button. Rows that open a side
  menu carry `aria-expanded`; the current model and level carry `aria-current`.
- *Rejected:* a native `<select>` (options can't hold a pin button or open a side menu); a menu
  library such as Radix (a dependency for one component the platform covers).

### Choosing a model

One pure function, `pickConfig(provider, model, effort)` in `model-picker.ts`, decides what a pick
sends: the model and its provider; the current thinking level if the model takes it, else the
model's default; and `max_output_tokens` = the model's own limit (null when the provider doesn't
say). A draft's first message sends the same limit for the model it uses. Existing chats keep
their stored limit until a model is picked. The Reply length select goes.

### Lists of every provider's models

The pins and More models need every ready provider's list, not only the open chat's. The
workspace keeps one `Loadable` per provider for the page, each with its own Retry: the open
chat's provider's list loads as now; the others when the dropdown first opens. Settings → Models
keeps loading its own.

### The rest of the bar and the right sidebar

- The bar: the dropdown, then Send/Stop. A refused config change shows in the composer's alert
  line, since the bar is where changes are made now.
- The Config tab: the current model's facts (provider, name, context, prices, priced as), the
  context window and the calls table (the Context tab as it is). The session's title and
  creation time were here too, until review moved them to the top bar. The Context tab goes; a stored `rightTab: "context"` falls back to Config, and the
  context refetches while Config is open.

## Tests

- Rust (`cargo test`), `pins`: an account starts with none and gets back what it saved, in
  order; each account sees and replaces only its own; every limit refused (unknown provider, bad
  model id, a repeated pin, 201 pins, wrong shapes) and nothing changed by a refusal; the limits
  are inclusive (200 pins, a 200-character id); deleting an account deletes its pins; the route
  needs a login (`http::tests`). `db`: migration 15 on a version-14 database.
- Node (`pnpm check`), `check-model-picker.mjs`: a pick carries a level the new model takes and
  drops one it doesn't; the limit is the model's own, or null when unknown; the pinned list adds
  the current model first when it isn't pinned and keeps the pinned order; pinning appends and
  unpinning removes; More models sorts by name, keeps pins the list lacks, and searches names
  and ids.
- End to end, in the browser on a QA daemon (port 7787, a fresh data dir), no paid calls: pin a
  model from More models (OpenRouter's catalog is free to read), pick it from Pinned, change its
  level from the Thinking side menu, unpin it, reload and see the pins kept; send a message only
  through the fake Ollama. Then the Config tab with a finished turn's context and calls. Phone
  width and light mode checked by screenshot.

## Steps

Each leaves `pnpm check` green.

1. Web: the bar loses the key hint, the tools and context counters and the status text; the
   Context tab folds into Config; the Reply length select goes and picks send the model's limit
   (`pickConfig`, with its check). Until step 4, the provider, model and thinking selects stay
   in Config. *(Done.)*
2. Docs for step 1: README's feature line, ARCHITECTURE's reply-length paragraph. *(Done.)*
3. Daemon: migration 15, `pins.rs`, the route, its tests, the ts-rs bindings. *(Done.)*
4. Web: the workspace's pins (loaded once, saved in order, like the rules) and every provider's
   list; the dropdown in the bar; the selects leave Config. ARCHITECTURE gains the pins.
   *(Done.)*

## Risks, rollback, observable changes

- Migration 15 adds a table, so an older build refuses the database, as with every migration.
  The daemon keeps no copy of its own: the rollback is a copy of `director.db` (with its `-wal`
  file) made before the new build first starts.
- A reply may now use the model's whole output limit: a call's timeout grows with it (120 s per
  8,192 tokens, so about 16 minutes at 64k and the 30-minute cap from about 123k), and the
  context window shows that much as the output reserve. Anthropic models older than 4.5 refuse a
  prompt plus `max_tokens` over the window; the listed Claude models are newer.
- A pinned model a provider has dropped still shows, so it can be unpinned.
- Hover-opened side menus can close while the mouse crosses to them diagonally; a short close
  delay covers it.
- Observable: the bar and right sidebar change as above; `/api/models/pins` is new; the Context
  tab and the Reply length select are gone.
