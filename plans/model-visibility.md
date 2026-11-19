# Model visibility, a bigger settings dialog, price notes, tool group outlines

Status: built and merged (9101d9f, 2026-11-13) from branch `worktree-agent-a5bdd57d8606b6b5d`. The user asked for
these four things in their own words; this file records the decisions they were built on.

## Goal

1. "We should also add model listings to the settings panel where we can select what models even
   show up in the model selector outside. We should be able to enable/disable all models in a
   provider, as well as per subprovider (for proxies), as well as specific families within each
   provider (i.e. i only want to enable GPT 6 and 6.1, or I want to only enable Claude's 5.5
   series)."
2. "The settings modal should be bigger as well."
3. "Get rid of all flavor text saying 'costs are estimated from openrouters price list'. Add a
   little i in a circle next to each model where it's an estimate from openrouters price list and
   have that message show there instead. For ollama, we don't have to say runs locally, calls
   cost nothing. Everyone knows that."
4. "Make the cartouche around groups of tools more visible on the tool sidebar as well."

## Decisions

### Groups and families come from the daemon

`families.rs` derives both from a model id, so the settings tree and the picker agree and the
derivation is unit-tested in Rust. `inference::ProviderModel` gains:

- `group: Option<String>`: for OpenRouter, the author (the id before the first "/"); `None` for
  the direct providers.
- `family: String`: "GPT 6.1", "Claude 5.5", "Gemini 3.5", "Llama 3.2", "Qwen 3".

The name is the first token's letters; the version is the first run of numbers of at most two
digits after it (`claude-haiku-5-5` is 5.5), ended by a date or a word. `4o` and `v4` count as
written. Words before the version stay in the label (`gpt-image-1.5` is "GPT image 1.5"), so
OpenAI's image, audio and chat models don't share "GPT 1.5"; Claude's tiers are the exception, so
a version's tiers share a family. This was checked against OpenAI's and OpenRouter's real lists
(the first version skipped every word and lumped `gpt-realtime-2.1` with chat models). The
function's comment lists the known misses (a tier word other than Claude's makes its own family,
as `gemini-flash-1.5` does): a miss only puts a model in a narrower or odder family, and the model
is still listed and still has its own checkbox.

*Rejected:* deriving them in the web app (two implementations to keep in step, untestable from
Rust), and a hand-kept table of families (rots with every release).

### Rules are the account's, stored by the daemon

Shape, per rule: `{ provider, group, family, model, shown }`. Unset `group`, `family` and `model`
mean "all". The most specific matching rule decides: a rule naming a model beats one naming a
family, which beats a group, which beats the provider. With no matching rule a model is shown, so
a rule written at a family also covers models that appear later. A scope may appear once, so the
winner never depends on order.

Stored in migration 13, `model_visibility(user_id PRIMARY KEY, rules JSON array)`: one row per
account, the whole list replaced as one. *Rejected:* a row per rule (the list is only ever read
and replaced whole, and 5,000 rows would need their own replace transaction), and browser
storage (the desktop app and the browser would disagree).

Resolution is applied by clients, in `apps/web/app/model-visibility.ts`; the daemon stores and
validates the rules and `/providers/{id}/models` stays complete. It is tested by
`apps/web/scripts/check-model-visibility.mjs`, part of `pnpm check`. It is not in Rust because
nothing in the daemon applies the rules, and an unused function fails `clippy -D warnings`.

### Interfaces

```
GET /api/models/visibility -> { rules: VisibilityRule[] }
PUT /api/models/visibility    { rules: VisibilityRule[] } -> { rules: VisibilityRule[] }
```

```ts
type VisibilityRule = { provider: string; group: string | null; family: string | null;
  model: string | null; shown: boolean };
```

`PUT` replaces the list. 400 when a rule names no provider (`providers::find`), a group, family
or model is empty or over 200 characters, a scope repeats, or there are more than 5,000 rules; 422
for a body of the wrong shape. Account-scoped like the session routes (`Extension<UserId>`).

### Web

- Settings has a Models tab. For each provider whose key is ready it shows a tri-state checkbox
  tree: provider, then group (OpenRouter only), then family, then model. Toggling a node writes
  one rule for it and removes the rules beneath it; the PUT goes out on each change. Nodes show
  "12 of 40 shown" and collapse (`<details>`, children rendered only when open, so OpenRouter's
  470 models stay cheap). Every node starts closed, the provider's own "All … models" node
  included, so the other providers stay in view below OpenRouter. A provider without a key links
  to the Providers tab.
- The right sidebar's model picker lists only shown models. The session's current model stays
  listed even when hidden, so the select never shows another model.
- The workspace loads the rules once and shares them, with a save that applies at once and
  queues its PUTs in order.

### Price notes

The provider-level lines ("Costs are estimated from OpenRouter's price list.", "Runs locally;
calls cost nothing.") are gone from Settings and the Config tab. A model priced as an estimate (a
provider whose `pricing` is `estimated`, and a price found) gets a circled "i" next to its prices,
in the Config tab's model facts and in each row of the Models tab. It is inline SVG drawn in
`currentColor`, so it follows the tokens; its tooltip and accessible name are "Estimated from
OpenRouter's price list" and the catalog entry it is priced as. Nothing for OpenRouter or Ollama.

### Settings size and tool groups

The settings dialog is `min(64rem, 100vw - 2rem)` wide and most of the viewport high, scrolling
inside; on a phone it is the viewport less a margin. Each toolset in the Tools tab has a border in
`--line-strong`, padding and space between groups.

## Tests

Rust (`cargo test`):

- `families`: the author, and the family of OpenRouter-style and bare ids (real-looking ones, the
  known misses included), dates, tags, sizes, `4o`, `v3.1`, `o3`, ids with no letters.
- `inference`: a model list carries group and family.
- `visibility`: save and read back; each account sees and replaces only its own; every limit
  refused (unknown provider, empty and over-long fields, repeated scope, 5,001 rules, wrong
  shapes) and nothing changed by a refusal; the limits are inclusive; deleting an account deletes
  its rules; the routes need a login (`http::tests`).
- `db`: migration 13 on a version-12 database.

Node (`pnpm check`): `check-model-visibility.mjs`: most specific wins, no rule means shown, a
family rule covers a model added later, a node toggle removes the rules beneath it and keeps the
rest, tri-state counts, the picker keeps the current model.

Not covered by a test: the dialog's size, the outline and the ⓘ's look (browser QA).

## Risks

- Migration 13 adds a table, so an older build refuses the database (as with every migration); the
  pre-upgrade copy of `director.db` is the rollback.
- A wrong family puts a model in a broader group than expected. It is never hidden by that alone:
  with no rule everything is shown, and every model keeps its own checkbox.
- Hiding every model of the provider a session uses leaves that session's model alone (it stays in
  the list), and the picker for another provider is empty until one is shown.
- A rule for a model a provider has since dropped stays until the node is toggled; it matches
  nothing.
