# The road to v1: review, hosting, harness, agents

Status: **approved 2026-11-14.** Phases A to D are built (`plans/harness-core.md`,
`plans/host-load-and-tenancy.md`, `plans/machines-as-supply.md`, `plans/foreman.md`). Phase E
(`plans/managed-deployment.md`) is built and live at director.subash.us: deploy day's items 1 to
9 are done, and item 10, the first invite, was done by 2026-12-02. The polish run
(`plans/polish-run.md`) was approved, built, pushed and deployed 2026-11-17
(`director-0.1.0-eb9edaaa01`).

## Goal

In your words (2026-11-14), v1 is:

1. A user chats with agents in a harness as good as any of their other harnesses.
2. Across any of their computers.
3. Unifying all their supplies of tokens.
4. And all their demands of tokens.
5. Managed by one foreman agent who runs the whole factory and hands work down a hierarchy:
   managers own a scope (a folder, a project) and a durable workspace, and hire managers and
   workers from the token pool; workers are ephemeral and do one job (build, review, CI, fix).

It must be multi-tenant managed, self-hostable and BYOK (provided tokens maybe later), light on
the host, and modular, minimal, opinionated and polished, in the spirit of Mario Zechner's
"Building pi in a world of slop".

This plan is the review you asked for (what holds, what doesn't, with evidence), the hosting
decision, and the order of work to v1. Each phase gets its own plan before it is built.

## How this was checked

- **Code:** two read-only reviews traced the agent loop and the tenancy and hosting flows with
  `file:line` evidence. I re-checked every claim used below in the code.
- **Live run:** a QA daemon on 127.0.0.1:7787 with open sign-up, an owner and a second account,
  and scripted stand-ins for Ollama. One logged every request body; one streamed 240 tokens over
  6 s. It cost nothing.
- **Platform limits:** gathered from the official docs, and I re-read the ones the decision rests
  on: Vercel's duration table, Cloudflare's Durable Object lifecycle page and the Agents page.

## What holds today

- **Small, honest core.**
  - The system prompt is 579 characters with no folders. Four tools add 1,023 characters of JSON.
  - Every call is stored with its tokens, cache hits and cost to the nanodollar.
  - Stop cuts the call in flight.
  - A crash leaves "not run" or "outcome unknown" results, never a lie.
  - Edits branch instead of overwriting.
- **The four pi tools exist:** `read_file`, `write_file`, `edit_file` and `shell`, plus
  `list_dir` and `search`. Truncation is always visible to the model; `read_file` says where to
  continue.
- **Tenant isolation of keys and disks.**
  - A non-operator team never falls back to the deployment's keys (`keys.rs:195-201`).
  - The server's own disk is refused to everyone else (`machines.rs:149`).
  - Saved keys are sealed with AES-GCM.
- **Light at rest.**
  - The QA daemon used 30 MB working set (7 MB private) after 20 model calls and two accounts.
  - Your 7777 daemon uses 16 MB.
  - An idle open tab makes no requests after the page loads (measured over 30 s). The one
    exception is Settings → Machines, which refreshes every 5 s.
- **Machines.** Outbound-only, folder-fenced, with a sentinel on every shell command and an
  environment allowlist. Proven end to end on TOWER.

## What doesn't hold

Ordered by how much each blocks the five goals.

### Harness (goal 1)

| # | Gap | Evidence | Why it matters |
|---|---|---|---|
| H1 | A turn stops after **10 model calls** | `chat.rs:64`. Live run: "Stopped after 10 model calls without a final answer." | A real coding task takes 30 to 200 steps, so the harness can't finish ordinary work. pi, Claude Code and Codex have no step cap. |
| H2 | History is **cut silently** at 200,000 characters (about 50k tokens), whatever the model's window | `chat_store.rs:28`, `487-504` | A 1M-token model gets 50k tokens of memory. Old turns vanish without the model or the user knowing. There is no compaction. This is the context manipulation Mario's talk is about. |
| H3 | **No AGENTS.md, CLAUDE.md or skills** | Nothing in any crate | The agent doesn't know the repo's rules. These are table stakes in every other harness. |
| H4 | The **system prompt changes mid-session** and isn't a coding prompt | `chat.rs:160-185`; the date at `chat_store.rs:561`; tools listed twice | The UTC date and the tool list are rebuilt for every call. At midnight, or when a folder is added, the cached prefix breaks. It says "chief of staff of a business's AI workforce" and names no folder or OS. |
| H5 | **No steering** while a turn runs | A send while running gets 409 (`chat.rs:341`) | Other harnesses queue or inject your message. Here you can only Stop and resend. |
| H6 | **One provider error ends the turn** | No retry in `inference.rs` | A 429 or "overloaded" in step 40 of a long task loses the turn. |
| H7 | **The exact request isn't visible**, and a session can't be exported | `/context` gives estimates only; no export route | You can't see what the model saw, or take a session to another tool. |
| H8 | **No extensibility** | Tools are hard-coded (`tools.rs:161`) | No custom tools, MCP or hooks. |

### Host load (your "light on the host" requirement)

| # | Gap | Evidence |
|---|---|---|
| L1 | Streaming costs about **21 requests per second per tab** | One 6 s streamed reply cost 141 requests in 9 s: 127 to `/live`, 9 entry polls and 3 context reads. Each takes the single database lock about twice. One SSE response per turn would carry the same tokens. |
| L2 | Every query goes through **one SQLite connection behind one mutex** | `db.rs:496`, `544`. Sign-in checks, polls and turns all queue on it. |
| L3 | The UI is sent **uncompressed and revalidated on every load** | The 219 KB entry script has an ETag but no `Cache-Control`. tower-http has only `fs` and `trace` (`Cargo.toml:30`). The build is 591 KB. |
| L4 | Each idle machine **long-polls every 25 s** | `machines.rs:32`. That is about 144 requests an hour per machine, each a database read. |

### Multi-tenant (managed hosting)

| # | Gap | Evidence |
|---|---|---|
| T1 | **Four turns at once, server-wide** | `chat.rs:73`. A fifth gets 429 whoever's it is, so one tenant can take every slot. |
| T2 | **Every account can use the server's Ollama** | `providers.rs:161-170`. Live run: the open-sign-up guest's turn ran on it. It's also how the server's base URL reaches every user. |
| T3 | **No per-IP limits** on sign-up, sign-in, machine join or invite lookup, and no body-size limit | `auth.rs:414-464`; `http.rs:299-309` |
| T4 | **No spend caps or quotas** | Spend is summed after the call (`orgs.rs:931`). That's fine for BYOK, but provided tokens need a check before the call. |
| T5 | **No account lifecycle** | No password reset, email change, account deletion or data export (`README.md:75`) |
| T6 | **Turn state lives only in memory** | `chat.rs:508`. A crash leaves sessions looking idle until their next message. There is no startup repair. |
| T7 | **No ops basics** | No backups, metrics or per-request logs at `info`. `/health` doesn't check the database. |

### First-run polish (seen in the live run)

- A new owner with no keys only learns they need one after sending, from a red line naming an
  environment variable.
- At 800 px the composer's folder and model chips truncate to "No…" and "Anthr…".
- The Projects, Usage and Calculator toolsets are on by default for everyone. Calculator is a
  test tool.

## Hosting: options and my pick

The workload is long waits on model streams: many steps per turn, a turn up to an hour, each
call up to 30 minutes. Machines hold a connection all day. CPU per request is tiny.

| | Fit for hour-long turns | Fit for all-day machine links | Self-host | Cost to get there |
|---|---|---|---|---|
| **A. One Rust binary, made edge-shaped** (any small VM, Fly, Hetzner, a home box, or Cloudflare Containers) | Native: a turn is a task | Native | The same binary | Small: phases B and C below |
| **B. Port the server to Cloudflare Workers + Durable Objects** (Rust via workers-rs 0.9) | One Durable Object per chat, checkpointed each step. Each pending fetch keeps the object alive for at most 15 minutes, and duration is billed while it waits. | Good: hibernating WebSockets bill nothing while idle | Weak. workerd self-hosts Workers code (its README suggests systemd), but warns it "is not a hardened sandbox" and doesn't document Durable Object storage outside Cloudflare. | A rewrite of every I/O path: workers-rs has no tokio runtime, so reqwest and rusqlite give way to its Fetch and SQL storage. Two hosts to keep if self-host stays native. |
| **C. Rebuild in TypeScript on Cloudflare's Agents SDK**, which now ships a durable Pi harness | pi's own loop, run durably | Good | Weak, as in B | Rewrite the 40k-line server. The Pi harness is marked "experimental and its API can change in minor releases". |
| **D. Vercel** | Functions stop at 800 s (30 min in beta, Node, Bun and Python only, not Rust). Turns would need Vercel Workflows. | Poor: WebSockets close at the duration limit | No | A TypeScript rewrite plus an external database and Workflows |

**Pick: A now.** Edge hosting doesn't make this workload lighter.

- **Why moving doesn't help.** The host's job is waiting on model streams, and a 30 MB Rust
  process already waits about as cheaply as anything can. Time to first token is set by the
  model, not by the 50 ms to the server.
- **Where the load actually is:** L1 to L4, which a port wouldn't fix and phase B removes
  anyway.
- **Edge-shaped means:**
  - one stream per turn instead of `/live` churn;
  - machines on WebSockets;
  - durable turn state;
  - per-tenant limits;
  - static files that a CDN can cache.

  That is the same shape B or C would need, so this work isn't thrown away if we move.
- **Rejected D:** it fights the workload on every axis.
- **Revisit B or C when there is a measured reason:** more tenants than one VM holds, or a need
  for scale-to-zero pricing. After phase B, measure that ceiling with a load test of concurrent
  streaming turns, which I haven't run.

## Order of work

Each phase gets its own `plans/<phase>.md` with interfaces, tests and steps, and waits for your
approval. Every step leaves `pnpm check` green.

**Phase A — Harness core (goal 1).** It comes first because the foreman, managers and workers
will all run this same loop.

1. **Turn limits (H1).**
   - Replace the 10-call cap with limits on steps, wall time and spend per turn. Proposed
     defaults: 200 calls, 2 hours, and no spend cap with BYOK.
   - Each limit is visible, and the user can raise it per chat.
   - Raise the 16 tool calls per reply to 64.
2. **Context (H2).**
   - Size the history from the model's own context window.
   - Mark any cut in the transcript.
   - Then add compaction as an explicit step: `/compact` by hand, and automatically near the
     window. It is stored as a summary entry that both the user and the model see, and the
     earlier entries stay readable. Nothing is ever dropped silently.
3. **A stable prompt (H4).**
   - Write a short coding-capable base prompt: role, folders, OS and current directory, without
     repeating tool descriptions.
   - Freeze it per session; a folder or tool change appends a visible entry instead of rewriting
     it.
   - The date goes in that entry, not in the prompt.
4. **Instructions and skills (H3).**
   - When a chat starts, and when they change, read `AGENTS.md` / `CLAUDE.md` from its folders
     and store them as one visible entry.
   - Skills are markdown files. The model sees each one's name and description and reads the
     file when it needs it, as pi does.
5. **Steering (H5).** A message sent while a turn runs is queued, shown as queued, and delivered
   at the next step boundary.
6. **Retries (H6).** Retry 429, 5xx and "overloaded" with backoff, shown as a notice.
7. **Visibility (H7).**
   - Each call's exact request body can be viewed, stored compressed.
   - `GET /api/sessions/:id/export` returns JSONL.

**Phase B — Host load and tenancy (the managed-service floor).**

1. **One stream per turn (L1).** A turn's tokens and entries go over one SSE response instead of
   the `/live` long poll plus the 1 s entries poll.
2. **Static files (L3).** gzip/brotli, and `Cache-Control: immutable` on hashed assets.
3. **A read pool beside the single writer connection (L2).** WAL allows concurrent readers.
4. **Limits per account and per team (T1),** with a queue, and the server-wide cap from config.
5. **Keyless providers (T2).** Ollama on the server is for the operator's teams only. Phase C
   moves local models to machines.
6. **Abuse (T3).** Per-IP limits on the public routes before any Argon2 hash, a cap on the hash
   queue, and body-size limits.
7. **Durable turn state (T6).** A running turn is a row with a heartbeat. Startup repairs what a
   crash left.
8. **Account lifecycle (T5).** An operator-issued reset link (like invites, so no email is
   needed yet), account deletion and export.

**Phase C — Machines as supply (goals 2 and 3).**

- A WebSocket link (L4).
- `director-machine install` as a service.
- The machine's own Ollama or llama.cpp offered as supply, so local models run on the user's own
  hardware, not the host's.
- Later, its Claude Code and Codex subscriptions over their stdio protocols. ARCHITECTURE.md
  already plans those adapters.

**Phase D — The foreman (goals 4 and 5).** Its own plan. The shape I'd propose:

- **Agents.**
  - An agent is a chat session with a role (`foreman`, `manager` or `worker`), a parent, a
    scope (a machine and folder) and a budget. There is no new runtime: every agent runs the
    phase A loop.
  - Each account's foreman is its default chat.
- **Delegating.** The foreman and managers get one more tool, `delegate`. It takes a role, a
  scope, a brief, a model and a budget, and it starts a child session.
- **Reporting.** A child's final reply returns to its parent as a visible entry, and that
  entry starts the parent's next turn.
- **Managers.**
  - A manager's durable workspace is its scope folder.
  - Its memory is that folder's `AGENTS.md` and notes, which it edits itself: plain markdown
    in files, no vector store.
  - Compaction keeps its session going indefinitely.
- **Workers** end after reporting.
- **The ledger.** Every call is already attributed to a session, so spend rolls up the tree:
  demand per agent, supply per key, machine and subscription. A child's budget is reserved from
  its parent's when it starts and reconciled when it ends, as ARCHITECTURE.md's broker
  describes.
- **The UI** shows the tree. Every agent is a chat you can open, steer or stop.

**Phase E — Managed deployment.**

- One VM behind Caddy.
- Backups (SQLite online backup together with `secret.key`) and metrics.
- A load test to find the ceiling, which decides whether B or C is ever needed.

**Then the polish run,** over flows that will no longer change shape:

- first-run onboarding;
- narrow widths;
- empty states;
- error copy;
- the cuts below.

## Open questions (my pick first)

1. **Hosting.**
   - *Pick:* A, with B or C only on a measured trigger.
   - *Else:* commit to Cloudflare now (B to keep Rust, C to adopt pi's loop). That replaces
     phases A and B with a port.
2. **Unattended turns.** ARCHITECTURE.md decision 8 says "no automatic resume", because that
   would spend money with nobody watching. A foreman hierarchy runs turns nobody started.
   - *Pick:* allow them, with a budget on every agent as the guard: a child can't spend past its
     reservation, and the foreman's budget is set by you.
   - *Else:* every child turn asks you first. That is safe, but it isn't a factory.
3. **Turn limit defaults.**
   - *Pick:* 200 model calls, 2 hours, no spend cap with BYOK.
   - *Else:* no step cap at all, like pi, with only Stop.
4. **Cuts.** Mario's "learn to say no".
   - *Pick:* remove the Calculator toolset from users (keep it for tests).
   - Fold Projects into agent scopes in phase D.
   - Move the OpenRouter-only Usage views under Settings → Providers. Usage then becomes the
     ledger across every supply.
   - Retire the Tauri app, since the PWA does what it does.
   - *Else:* keep any of these.
5. **Shell safety default.** pi trusts by default and leaves security to you.
   - *Pick:* keep the sentinel on by default. A hosted server running commands on your machines
     is a different risk from a local CLI. Allow, ask and deny stay per tool.
   - *Else:* off by default, on per chat.
6. **The polish run.**
   - *Pick:* after phases A and B, so we don't polish screens the foreman will reshape.
   - Fix only the first-run key prompt now if you want it sooner.

## Risks

- **Phase A changes what the model sees on every call.** Compaction and the frozen prompt need
  care around prompt caching and Claude's thinking signatures. Each step will be measured on
  real calls, which need your approval because they're paid.
- **Unattended agents spend money** (question 2). Budgets need to be enforced before the call,
  not summed after.
- **Staying on A means one VM is a single point of failure** until phase E adds backups and a
  restore drill.
- **Not measured here:** behavior with many concurrent turns (the cap of 4 blocks testing it), and
  real providers' streaming rates. I estimated the request rate from a scripted stream.

## Rollback

This plan changes nothing by itself. Each phase's steps are separate commits that `git revert`
cleanly. Phase B's database changes are additive migrations.

## Not in v1

- Billing for provided tokens: phase B4 and the ledger make it possible later.
- Email delivery, SSO.
- An OS sandbox for the shell.
- A TUI and chat channels: ARCHITECTURE.md keeps them as later clients.
