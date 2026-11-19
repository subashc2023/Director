# Providers, keys in the app, tool policy, and the call table

Status: built and merged (tool policy def6ff8, providers 5c14bc6, 2026-11-13). Branch `providers`, off `ui-polish`. The user said "go ahead and get started",
so this plan is a record, not a proposal waiting for approval. One exception: multi-tenancy (point
3) is a recommendation the user decides on; nothing of it is built here.

## Goal

The user's points, 2026-11-13:

1. **Composer and model choice.**
   - The Enter / Shift+Enter hint goes on two lines.
   - A provider selector, separate from the model selector.
   - A way to handle routers like OpenRouter: pick OpenRouter, the model, and the inference
     provider behind it (say Fireworks), choosing for speed or cost.
2. **Keys.** BYOK: a Providers section in the settings modal where users enter API keys. A key
   can also come from the environment or a `.env` file.
3. **Multi-tenancy.** How should orgs, teams and key sharing work? (Answered below.)
4. **The call table.**
   - Session totals move below the context window, to the top of the calls section.
   - The calls become a plain table with columns in, out and cost, under a total row.
   - Small costs lose their wasted zeros.
5. **Tool settings.**
   - A switch for all tools.
   - Each tool is allow, ask or deny.
   - Whether the model sees tools at all is set per toolset (a group of tools, like an MCP
     server).

## Decisions

### 1. Tool policy: visibility per toolset, allow / ask / deny per tool

- **Toolsets.** Every tool belongs to one toolset:
  - `projects`: `list_projects`, `create_project`;
  - `usage`: `get_budget`.

  A hidden toolset's tools aren't offered to the model, and they are refused if it calls them
  anyway.
- **Per-tool policy:**
  - **allow** runs the tool;
  - **deny** keeps it offered, but each call gets an error result;
  - **ask** stops the turn until the user decides.

  This follows the user's split: deny is about running, not about what the model sees.
- **Default.** Every tool defaults to allow, which is today's behaviour.
- **Bulk controls.** The "All tools" row and each toolset row set every tool below them at once.
  They show no selection when the tools below differ. There is no stored "inherit" state.
  - *Rejected:* a session default with per-tool overrides. That needs a fourth, "inherit", state
    on every tool.

### 2. "Ask" stops the turn and persists the question

When a call's policy is ask, the turn stores `awaiting_call_id` on the session and ends:

- **No turn task waits in memory.** So a restart or a closed tab loses nothing.
- **Allow** starts a turn that runs that call, then the reply's later calls (each by its policy,
  so another ask stops again), then continues the loop. That turn gets a fresh 10-call budget,
  since every resume is a human click.
- **Deny** stores "Denied by the user." as that call's result, gives the reply's later calls
  "not run", and ends the turn without another model call. The user says what to do instead,
  as in Claude Code.
- **Sending a message instead** gives the waiting call and the ones after it "not run" results,
  through the existing repair.

*Rejected:* a turn task blocked on a channel. It would be lost on restart, and it holds one of
the 4 turn slots while it waits.

### 3. Providers and routes

**A session has a provider, a model and a route.**

- The provider is where calls go and whose key pays.
- The route says which upstream serves the model, for a provider that routes. Today only
  OpenRouter routes.

**The route options:**

- **Auto** is OpenRouter's default.
- **Sort by price, throughput or latency.** OpenRouter picks across the model's providers.
- **One provider.** The endpoint's `tag`, with no fallback, so speed and price are what was
  picked. If that provider fails, the call fails with a notice.

**The picker order is provider, then model, then route,** because the model decides which
providers can serve it. The route list shows each provider's price, uptime, latency and throughput
from the endpoints route that already exists.

**This round the only provider is OpenRouter.** Direct providers (OpenAI, Anthropic, local
Ollama) come next. The request is already plain chat completions, so each one is a registry entry,
a key and a model list. The open question is cost: direct APIs don't report it.

*Rejected for now:* adding OpenAI direct this round. Its calls would be unpriced, its `/v1/models`
mixes in embedding and audio models, and nothing here can test it without a paid key.

### 4. Keys: saved in the app, else the environment

**Each key is a slot named by its environment variable:**

- `OPENROUTER_API_KEY`;
- `OPENROUTER_MANAGEMENT_KEY`.

**Where a slot's value comes from:**

- A key saved in the app wins.
- Otherwise the process environment.
- A `.env` file in the daemon's working directory is loaded into the environment at startup, and
  doesn't override variables that are already set.

**Saved keys:**

- They are sealed with AES-256-GCM, with the key's name as associated data.
- The master key is 32 random bytes in `<data dir>/secret.key`, created at startup if missing.
  So a copy of `director.db` alone has no usable keys. That includes the QA copies.
- A saved key that no longer opens (the file was lost or replaced) shows as "unreadable".
  Nothing is used for that slot until it is saved again or removed: falling back to a different
  key than the one saved would be a surprise.

**Clients see only metadata.** They see the source (saved, environment, missing, unreadable),
whether the environment also sets the slot, and the last four characters. Never the key.

**Who can change keys.** Any signed-in account can change keys. Today that is only the owner:
sign-up closes after the first account. Invites will need an admin check here (see the tenancy
proposal).

**Dependency.** `dotenvy =0.15.7` for `.env`, because the format has quoting and escaping rules.
It is the maintained fork of `dotenv`.

**AES-GCM** comes from a crate already in `Cargo.lock`'s normal graph (`ring`) if it is there;
otherwise `aes-gcm`, pinned.

*Rejected:* the OS keychain. Services that run with nobody logged in can't always reach it, and it
is a per-OS dependency.

### 5. Costs under a dollar are shown in cents

- Under $1: cents to two significant figures. $0.00026 is "0.026¢", $0.0012 is "0.12¢", $0.123
  is "12¢".
- From $1: dollars with cents, for example "$1.23".
- Used for call and session costs only. Balances and per-million prices stay in dollars.

### 6. The context tab

Order:

1. the context window;
2. **Calls**: a table with columns step, in, out and cost;
3. a total row first, then one row per call, newest first.

A call's cache share follows its step name ("· 62% cached") when it is above 0. The model and time
are in the row's tooltip.

## Interfaces

### Schema: migration 6 (landed with this plan)

```sql
ALTER TABLE chat_sessions ADD COLUMN hidden_toolsets TEXT NOT NULL DEFAULT '[]';
ALTER TABLE chat_sessions ADD COLUMN tool_policies TEXT NOT NULL DEFAULT '{}';
ALTER TABLE chat_sessions ADD COLUMN awaiting_call_id TEXT;
ALTER TABLE chat_sessions ADD COLUMN provider TEXT NOT NULL DEFAULT 'openrouter';
ALTER TABLE chat_sessions ADD COLUMN route TEXT NOT NULL DEFAULT '{"kind":"auto"}';
CREATE TABLE provider_keys (
    name       TEXT PRIMARY KEY,
    sealed     BLOB NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
) STRICT;
```

**Migration 7** (tool agent) folds `disabled_tools` into the new columns, then drops it:

- a toolset whose tools are all disabled becomes hidden;
- every other disabled tool becomes `deny`.

### Tools (agent: tools)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Policy { Allow, Ask, Deny }

#[derive(Serialize, TS)]
pub struct ToolsetInfo { pub id: String, pub label: String, pub tools: Vec<ToolInfo> }
// ToolInfo is unchanged: name, description, writes.
```

- **`GET /api/tools`** returns `Vec<ToolsetInfo>`, in offer order.
- **`Session` loses `disabled_tools` and gains:**
  - `hidden_toolsets: Vec<String>`: known ids, sorted, unique;
  - `tool_policies: BTreeMap<String, Policy>`: every known tool, unset ones as `allow`;
  - `awaiting_approval: Option<String>`: the tool call id the stopped turn waits on. Set only
    while no turn runs.
- **`NewSession`:**
  - replaces `disabled_tools` with `hidden_toolsets: Vec<String>`;
  - adds `tool_policies: BTreeMap<String, Policy>`, the entries to set.
- **`SessionUpdate`:**
  - `hidden_toolsets: Option<Vec<String>>` replaces the list;
  - `tool_policies: Option<BTreeMap<String, Policy>>` is merged in.
- **`POST /api/sessions/{id}/decision`** takes `Decision { call_id: String, allow: bool }`, as
  JSON only.

  | Case                                         | Answer                                                   |
  | -------------------------------------------- | -------------------------------------------------------- |
  | allow                                        | 202, and the turn resumes                                |
  | deny                                         | 204                                                      |
  | the session isn't waiting on `call_id`, or a turn is running | 409                                      |
  | not found                                    | 404                                                      |
  | allow, without a key                         | 503, as `send`                                           |
  | allow, with too many turns                   | 429, as `send`                                           |

**A turn handles a reply's calls in order:**

1. stopped: "not run";
2. over the 16-call cap: "not run";
3. unknown, or its toolset hidden: an error result;
4. deny: an error result;
5. invalid arguments: an error result;
6. ask: stop and wait;
7. allow: run it.

### Providers and keys (agent: providers)

```rust
#[derive(Serialize, TS)]
pub struct ProviderInfo {
    pub id: String,        // "openrouter"
    pub label: String,     // "OpenRouter"
    pub routes: bool,      // forwards calls to other providers; sessions can pick a route
    pub keys: Vec<KeyInfo>,
}
#[derive(Serialize, TS)]
pub struct KeyInfo {
    pub name: String,      // the environment variable; also the key's id in the API
    pub label: String,     // "API key", "Management key"
    pub used_for: String,  // short: what needs it
    pub source: KeySource, // where the value in use comes from
    pub last4: Option<String>,
    pub in_environment: bool,
}
#[derive(Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum KeySource { Saved, Environment, Missing, Unreadable }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Route { Auto, Sort { by: RouteSort }, Provider { tag: String } }
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RouteSort { Price, Throughput, Latency }
```

- **Routes:**
  - `GET /api/providers` returns `Vec<ProviderInfo>`;
  - `PUT /api/providers/keys/{name}` takes `{ "key": string }` and returns `KeyInfo`;
  - `DELETE /api/providers/keys/{name}` returns `KeyInfo`.

  An unknown name is 404. A blank key, one over 1,000 characters, or one with whitespace or
  control characters is 400.
- **`Session`** gains `provider: String` and `route: Route`.
- **`NewSession` and `SessionUpdate`** gain `provider: Option<String>` and `route: Option<Route>`.
  - A route other than `auto` needs a provider that routes.
  - A model change doesn't reset the route; the UI does.
- **`SessionDefaults`** gains `provider`.
- **The OpenRouter request** gets a `provider` object from the route. The agent checks the field
  names against OpenRouter's docs.
- **The key source.** `OpenRouter` and `ChatCompletions` read their keys from the key store at
  call time, so a key saved in Settings applies to the next call. A missing key's message names
  both ways to set it: Settings → Providers, or the environment variable.

### UI (me)

- **Composer:** the key hint on two lines.
- **Context tab:** the window first, then the calls table; `formatCost` for costs.
- **Tools tab:**
  - an "All tools" row with a visibility switch and allow / ask / deny;
  - each toolset with the same two controls;
  - each tool with allow / ask / deny.
- **Conversation:** a call waiting on the user shows Allow and Deny.
- **Config tab:** Provider, Model and Route selects. The route list shows each provider's numbers.
- **Settings modal:** a Providers tab, with each key's source, last four characters, and Save and
  Remove.

## Multi-tenancy proposal (not built; the user decides)

### How others do it

From their docs, read 2026-11-13. "Unconfirmed" means the docs didn't show it.

| Product    | Levels                                   | Who adds provider keys                                             | Access                                                        | Budgets                                                            | Personal provider keys                       |
| ---------- | ---------------------------------------- | ------------------------------------------------------------------ | ------------------------------------------------------------- | ------------------------------------------------------------------ | -------------------------------------------- |
| OpenRouter | org → workspaces; admin, member          | BYOK per workspace; admins manage every org key                    | Members see only their own API keys; credits pooled           | Per-workspace guardrail; per-key credit limits                     | Members make OpenRouter keys, not provider keys |
| LiteLLM    | org → team → user → virtual key          | Proxy admin; team BYOK is Enterprise                               | Teams get models, not raw keys                                | `max_budget` at team, user and key; per member in a team           | No                                           |
| Portkey    | org → workspaces                         | Org admins, and workspace admins, as "integrations"                | Enabled per workspace, with a model allow-list; write-only    | Per workspace per integration                                      | Unconfirmed                                  |
| Dify       | one workspace; owner, admin, editor, member | Owner and admins                                                | Shared with the whole workspace                               | Unconfirmed                                                        | Unconfirmed                                  |
| Open WebUI | instance; groups                         | Admins (instance-wide)                                             | Models shared with users or groups                            | None found                                                         | In the browser only, if the admin allows it  |
| LibreChat  | instance                                 | The operator (environment), or each user (`user_provided`)          | Environment keys are shared with everyone                     | None                                                               | Yes, encrypted, with an expiry               |

Keys are encrypted at rest with a server-held key in LiteLLM (`LITELLM_SALT_KEY`) and LibreChat
(`CREDS_KEY`); Portkey keeps them in a vault and decrypts them only at request time.

### Recommendation

**Org → teams → members, with keys held by the org and granted to teams.**

- **Org.** The tenant boundary. Every row carries `org_id`, and every query filters on it.
  - A self-hosted install is one org, made at setup.
  - Managed hosting is many orgs on one deployment.
- **Membership roles:**
  - **owner:** billing, deleting the org;
  - **admin:** keys, teams, budgets;
  - **member.**
- **Teams.** Flat groups of members. A team isn't a tenant: it is what a key is granted to and
  what a budget attaches to.
- **Keys.** An org key is managed by admins and granted to the whole org or to chosen teams;
  members never see it. Keys are write-only after saving.
  - Personal provider keys are rare server-side; only LibreChat stores them. Leave them out until
    someone asks.
- **Choosing a key.** A session picks one of the keys it may use, defaulting to the org's.
  Granting is how keys "trickle down"; there is no hidden precedence chain.
- **Budgets.** One per grant, and optionally per member.
  - Director enforces it from recorded call costs.
  - For OpenRouter, an admin can instead mint a child key per team with a credit limit, so
    OpenRouter enforces it.
    - The provisioning API is `POST /api/v1/keys` with `name` and `limit`; `PATCH` sets
      `limit_reset`, `include_byok_in_limit` and `disabled`.
    - It needs a management key, which in an OpenRouter org only an admin can make.
- **The environment's keys** belong to the deployment.
  - **Self-hosted:** they are the single org's keys.
  - **Managed:** they are the operator's, and are never offered to customer orgs.

What it takes: invites, membership and roles, `org_id` on every table, grants, and
per-grant spend. A slice of its own, after direct providers.

## Tests and end-to-end check

- **Daemon (tools):**
  - policy order per call;
  - the ask, then allow, then resume path, and the ask, then deny path, each leaving a valid
    transcript;
  - a message while waiting gives "not run";
  - decision errors: 404, 409, 503 and 429;
  - migration 7's folding;
  - a hidden toolset is neither offered nor run.
- **Daemon (providers):**
  - seal and open round trip;
  - a wrong master key or wrong name fails to open;
  - which source wins (saved over environment);
  - an unreadable key isn't used;
  - the routes: list, save, remove, 404 and 400;
  - a key saved after startup is used by the next model call;
  - each route's `provider` object in the request;
  - `.env` loading doesn't override an existing variable.
- **UI:** typecheck, the theme check, and the build. `formatCost` checked by a scratch run.
- **Live, on a copy of the database, with a free model:**
  - ask, then allow, resuming the turn;
  - ask, then deny;
  - hide a toolset;
  - a route sorted by throughput, and one pinned provider;
  - save, then remove, a key in Settings;
  - the calls table;
  - the two-line hint.

## Steps

1. This plan and migration 6.
2. In parallel:
   - tools agent: policy, decision route, migration 7;
   - providers agent: key store, `.env`, providers, route;
   - me: hint, cost format, calls table.
3. Merge. Then the Tools tab, approval buttons, provider and route pickers, and the Providers
   settings tab.
4. Live check, docs, report.

## Risks

- **Migrations 6 and 7** change `chat_sessions` and drop `disabled_tools`, so older builds can't
  read the database afterwards. `data/backup-before-workspace-2026-11-13/` predates them.
- **Losing `secret.key`** makes saved keys unreadable, and they must be entered again.
  Environment keys are unaffected.
- **`.env` loading** reads a file the daemon didn't before. `.env` is added to `.gitignore`.
- **Pinned routes** fail instead of falling back when that provider is down. The notice says so.

## Progress

- `38a5f5d` This plan and migration 6.
- `94983b4` The calls table, costs in cents, and the two-line key hint.
- `92b4c99` Tool policy (agent). Making ask behave as allow failed 6 of its tests.
- `440e1ca` Providers, keys and routes (agent). Making the environment win over saved keys failed 3
  of its tests.
- `def6ff8` and `5c14bc6` merge both.
  - `sessions::update` takes a `Changes` struct, because 8 arguments fail clippy.
  - 207 tests before, 264 after; none dropped.
- `694eb74` The UI for all of it, then a commit with the live check's fixes and the docs.

### Live check

On a copy of the database (schema 5, so migrations 6 and 7 ran on real rows), with the free model,
on port 7787.

Verified:

- **Asking:**
  - a draft's "ask" on `create_project` carried into the new session;
  - the turn stopped with Allow and Deny on the call;
  - "Needs approval" in the composer, and a ring on the chat in the list.
- **Allow** resumed the turn, and the reply arrived live.
- **Deny** answered the call with an error, added "Stopped: a tool call was denied.", and made no
  model call.
- **Hiding Projects:**
  - the chip read "1 tool";
  - "All tools" showed off;
  - the model's call anyway got "isn't offered", with no ask.
- **The calls table:** a total, then 5 rows with in, out and cost.
- **Routes:**
  - Fastest, then the model's one provider pinned (`nvidia/nvfp4`). Both calls succeeded, so
    OpenRouter accepts `sort` and `order` with `allow_fallbacks: false`;
  - the stored route read back.
- **Settings → Providers:**
  - both keys showed "From …" with their last four characters;
  - a made-up management key showed "Saved here … Overrides …";
  - the database files hold its slot name but not the key;
  - Remove went back to the environment's key.
- **Layout:** the two-line key hint beside Send, and the Tools panel on a phone.
- **No console errors.**

Fixed during the check:

- **Allow's 202 response.** It has no body, and the UI's `api()` parsed it as JSON. Now any
  response with `Content-Length: 0` is empty.
- **"Saved."** stayed after a Remove.
- **The two key forms** sat too close together.

## Deviations

- **Deny adds a notice.** Besides the results, deny writes "Stopped: a tool call was denied."
  Without it, the next message's repair would report a false interruption.
- **An approved call** is still refused if its toolset was hidden while it waited.
- **`last4`** is empty for keys under 8 characters, since four characters would give most of
  them away.
- **AES-GCM comes from `aws-lc-rs`**, already in the graph through rustls, rather than `ring`,
  which isn't in the normal graph.
- **A PATCH that changes the provider or route** checks the resulting pair before writing, so two
  racing PATCHes could store a route on a provider that doesn't route. That can't happen while
  OpenRouter is the only provider.
- **The `confirm()` before Remove** was checked with a stub. The browser pane dismisses native
  dialogs.
