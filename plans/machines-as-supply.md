# Phase C: machines as supply

Status: **approved 2026-11-15 with the four picks below; built 2026-11-15**, not pushed or
deployed; progress at the end. Parent plan: `plans/v1-roadmap.md`, phase C.
Follows phase B (`plans/host-load-and-tenancy.md`), built and pushed, not deployed.

## Goal

The user's own computers become supply, so a hosted server with no GPU runs chats on their
hardware (roadmap goals 2 and 3):

- **A chat can use a model served by one of the user's machines.** `director-machine` offers a
  model server it can reach: Ollama, llama.cpp's server, vLLM or LM Studio, on that computer or
  another one on its network. The model's reply streams back over the machine's link.
- **The link is one connection per machine:** no requests while idle, and online means connected.
- **`director-machine` starts with the computer,** without a terminal left open.

This is also how your Qwen server would be used: run `director-machine` on that box, or on any
machine that reaches it over the tailnet, and point it at the server's `/v1`. The hosted server
then needs no tailnet, and each account brings its own models. `DIRECTOR_OLLAMA_URL` stays for an
owner whose server runs beside a GPU.

Baseline: `cargo test --workspace` passes 596 tests (536 in directord), from phase B's final run
today.

## What changed since the roadmap

Re-checked in the code and the docs today:

- **L4 is cheap; streaming is what needs a new link.** An idle machine polls 144 times an hour
  (25 s waits, `machines.rs:32`). Each poll costs a token lookup and at most one write a minute
  (`machines.rs:203-237`). Phase B measured a cheap database-backed request at p50 0.8 ms, so
  that's about 0.1 s of database time per machine per hour. What the poll can't do is carry a
  model's reply as it streams: a request gets one `Reply`, sent with one POST.
- **No WebSocket library is in the build** (`Cargo.lock`). axum's `ws` feature brings
  `tokio-tungstenite` 0.29 (`axum-0.8.9/Cargo.toml:133-139, 264-266`). With it come
  `tungstenite`, `sha1`, `data-encoding`, `utf-8`, and `rand` 0.9 with `rand_core`,
  `rand_chacha` and `ppv-lite86`: about ten new crates.
- **A streamed upload needs no new crate.** `reqwest::Body::wrap` takes any `http_body::Body`
  without reqwest's `stream` feature (`reqwest-0.13.5/src/async_impl/body.rs:138`). That makes it
  a real alternative; see option 1.
- **nginx buffers a request body whole by default** (`proxy_request_buffering on`, nginx's proxy
  module docs), so a streamed upload behind a default nginx arrives in one piece at the end.
  WebSockets need the usual `Upgrade` headers there, and Caddy passes them by itself.
  `tailscale serve` proxies with Go's `httputil.ReverseProxy` (`ipn/ipnlocal/serve.go`), which
  passes upgrades through.
- **The model calls are already only two:** `GET {base}/models` and `POST {base}/chat/completions`
  (`chat_completions.rs:491`, `:572`). llama.cpp, vLLM and LM Studio serve both, so a machine
  only has to forward those two.
- **Ollama's model list gives no context window,** and an unknown window is taken as 128k
  (`compaction.rs:24`). A local server is often run at 8k to 64k, so compaction wouldn't start
  before the server refuses the request. See question 3.
- **Starting at login is documented, not built** (`README.md:240-244`).

## Assumptions and open questions (my pick first)

1. **The link: a WebSocket in place of the poll.** Option 1 has the trade-offs.
   - *Else:* keep the poll, and stream a model reply back as a chunked upload. No new crates, but
     nginx and some CDNs buffer uploads, and we'd own a framing with keepalives.
2. **`install` for Linux (systemd user unit) and macOS (launchd agent); Windows keeps the
   README's Startup-folder shortcut for now.** A console program started at logon on Windows
   opens a window. The ways around that are each worse:
   - a hidden PowerShell launcher still flashes a window at each logon;
   - a GUI-subsystem build loses its terminal output for `join` and `status`;
   - a task that runs whether you're signed in or not runs without your credentials, so the
     agent's `git push` couldn't reach Credential Manager.
   - *Else:* one of those three, which you pick.
3. **`director-machine models <url> --window <tokens>`:** the machine's owner states the server's
   context window, which the server uses for compaction and the context panel. Each server
   reports it its own way, outside the two calls (llama.cpp's `/props`, Ollama's `/api/show`).
   - *Else:* the assumed 128k, as Ollama has today.
4. **Claude Code and Codex subscriptions are not in this phase.** They are whole agent runtimes
   with their own loop and tools, not model supply. They fit phase D's workers, and each vendor's
   terms need reading first.
   - *Else:* add them here, after step 6.

Assumed, not asked:

- **A machine's models are its owner's.** Its owner's chats use them in any team the owner works
  in, as with folders. They cost nothing, so the team's spend shows zero. Sharing a machine with
  a team is later.
- **One model server per machine,** with no key. Ollama and llama.cpp run without one by default.
  A key option would keep the key on the machine; it's a follow-up.
- **The machine may point at another host it reaches,** such as a box on your tailnet.
  - `models` warns when the address is plain `http` to a host other than this computer:
    conversations then cross the network unencrypted unless the network itself is encrypted.
  - It refuses a URL with a user name or password in it, since `status` prints the URL.
- **No paid calls.** Every check runs against the fake streaming model server from phase B.

## Options

**1. The link.**

1. **A WebSocket in place of the poll (pick).**
   - One connection per machine carries both directions, and ping frames keep it alive through
     NAT and proxies. Online means connected.
   - A call to a machine with no link fails at once, instead of waiting out its timeout for a
     poll.
   - Its library is the one axum's own `ws` feature uses. It is the standard answer for a
     long-lived, two-way, multiplexed stream from a client behind NAT.
   - Costs about ten crates (listed above) and rewrites the relay's transport. The relay's rule
     carries over unchanged: a request not handed over didn't run, and one handed over may have.
2. **Keep the poll; stream a model reply as a chunked upload.**
   - No new crates, and it adds to a link that's proven on TOWER.
   - Costs a second transport, and our own frames (length-prefixed, with an empty frame as a
     keepalive) so a long silence survives a proxy. A local model can be silent for minutes
     while it reads a long prompt.
   - Behind a default nginx the reply arrives whole at the end, and the poll's requests stay.
3. **Send deltas in batched replies.** That's the `/live` churn phase B just removed. Rejected.

**2. How the server reaches a machine's model server.**

1. **The machine forwards the two calls, raw (pick).**
   - The server sends `List` or `Complete { body }`, never a URL or a path. The machine sends to
     the one server its owner configured, then sends back the status, the content type and
     `Retry-After`, then the body as it streams.
   - The server reads it with the code that reads a direct call today. Dialect, usage, errors and
     retries stay in one place.
   - The server can't reach other paths (Ollama's own API can delete and pull models) or other
     hosts.
2. **The machine parses the stream and sends typed deltas.** Rejected: the parser would live in
   two places, to be changed together.
3. **The server calls the model server directly** (`DIRECTOR_OLLAMA_URL`). That covers only the
   owner and needs the server on the tailnet. It stays for that case.

**3. Where a chat records that its model runs on a machine.**

1. **A new provider, `machine` ("Machines"), with the machine in a new session column (pick).**
   - The new column is `model_machine_id`, separate from `machine_id`, so the folders can be on
     TOWER and the model on another box.
   - Removing the machine clears the column. The chat then asks you to pick another model. It
     never falls back to a model elsewhere, which would send the conversation somewhere you
     didn't choose.
2. **Keep provider `ollama`, with a NULL machine meaning the server's.** Rejected: after a machine
   is removed, its chats would move to the owner's model server without anyone choosing it.
3. **The machine inside the model id (`3/qwen3`).** Rejected: model ids contain `/`, and every
   reader of a model id would have to split it.

**4. Starting at login.** `install` writes the unit and enables it with the OS's own tool, and
`uninstall` reverses both:

- **Linux:** `~/.config/systemd/user/director-machine.service` with `Restart=on-failure` and
  `RestartSec=10`, then `systemctl --user enable --now`. On a box nobody signs in to, it also
  needs `loginctl enable-linger`, which may need an admin, so `install` prints that line rather
  than running it.
- **macOS:** `~/Library/LaunchAgents/com.director.machine.plist` with `RunAtLoad` and `KeepAlive`
  on failure, loaded with `launchctl bootstrap gui/<uid>`. Logs go to
  `~/Library/Logs/director-machine.log`.
- **Both:** the unit runs the binary's absolute path with `DIRECTOR_MACHINE_CONFIG` set to the
  config file in use at install time.
- **A removed machine exits 0,** so neither service manager restarts it in a loop.

## Interfaces

```rust
// director-machine/src/protocol.rs: one text frame per message, JSON.

pub enum Op {
    // ...today's five, unchanged...
    /// One call to the model server this machine offers (`director-machine models`). Answered
    /// with `Head`, body frames and `End`; `Reply(Refused)` when it offers none.
    Model { call: ModelCall },
}

pub enum ModelCall {
    /// GET {root}/models
    List,
    /// POST {root}/chat/completions with this JSON body, as the server built it. The machine
    /// checks that it is a JSON object and nothing more.
    Complete { body: String },
}

/// Server to machine.
pub enum ToMachine {
    Request(Request),
    /// Drop model call `id`: closing its connection is the model server's cue to stop generating.
    /// No answer.
    Abort { id: u64 },
}

/// Machine to server. A model call's body goes in binary frames: the request id (8 bytes,
/// big-endian), then bytes.
pub enum FromMachine {
    /// The first message on each connection.
    Hello { models: Option<Offered> },
    Reply(Reply),
    /// Model call `id`'s response began.
    Head { id: u64, status: u16, event_stream: bool, retry_after_secs: Option<u64> },
    /// Its body ended. `error`: the model server's connection broke first.
    End { id: u64, error: Option<String> },
}

pub struct Offered {
    /// Tokens, as `models --window` set it; `None`: unknown.
    pub window: Option<u32>,
}

pub fn body_frame(id: u64, bytes: &[u8]) -> Vec<u8>;
/// `None` for a frame shorter than 8 bytes.
pub fn read_body_frame(frame: &[u8]) -> Option<(u64, &[u8])>;
```

```rust
// machines.rs
// GET /api/machine/link: the machine's token in `Authorization: Bearer`, checked before the
// upgrade; then a WebSocket. It replaces GET /api/machine/requests and POST /api/machine/replies.
// It takes no cookie, so a web page can't open it for a signed-in user (browsers can't set the
// header on a WebSocket). A machine's newer connection replaces its older one. The server pings
// every 30 s and closes a link silent for 75 s; the machine reconnects with the backoff it has
// today.
const PING_EVERY: Duration = Duration::from_secs(30);
const SILENT_FOR: Duration = Duration::from_secs(75);
/// Most bytes in one message from a machine: the reply route's limit today.
const MAX_FROM_MACHINE: usize = 2 << 20;

// GET /api/machines/{id}/models -> ProviderModels. 404 when the machine isn't the caller's; 503
// while it is offline or offers no models; 504 when it doesn't answer in 20 s; 502 otherwise.

pub struct Machine {
    // ...
    /// Connected, with a model server set (`director-machine models`).
    pub offers_models: bool,
}
// `online` now means connected. `last_seen_at` is written when the link opens and when it closes.
// Removing a machine also clears `model_machine_id` on its owner's chats.

// relay.rs: same calls, over links instead of polls.
impl Relay {
    /// Machine `id`'s link opened: its requests go to the returned `Link`, which writes them in
    /// order. An earlier link is closed, and what it had handed over fails `NoAnswer`. Dropping the
    /// `Link` closes the line: requests not written fail `Offline`, written ones `NoAnswer`.
    pub fn open(&self, id: i64, offered: Option<Offered>) -> Link;
    pub async fn call(&self, id: i64, op: Op, timeout: Duration) -> Result<Answer, RelayError>;
    /// A model call; `timeout` covers it to its last byte, as a direct call's does.
    pub async fn stream(&self, id: i64, call: ModelCall, timeout: Duration)
        -> Result<Streamed, RelayError>;
    pub fn offered(&self, id: i64) -> Option<Offered>;
    pub fn is_online(&self, id: i64) -> bool;
}
/// A model call's response from a machine: the head, then its body in order. Dropping it before
/// the end sends `Abort`. A request counts as handed over once its link has written it.
pub struct Streamed {
    pub status: u16,
    pub event_stream: bool,
    pub retry_after: Option<Duration>,
    // body: a bounded channel of chunks
}
// `RelayError` and `MAX_PENDING` (64 per machine) are unchanged. `ONLINE_FOR` goes.
```

```rust
// providers.rs
pub enum Base {
    Fixed(&'static str),
    Variable(&'static str),
    /// The session's model machine, through its link.
    Machine,
}
// REGISTRY gains:
//   { id: "machine", label: "Machines", base: Base::Machine, keys: &[], inference_key: None,
//     wire: ChatCompletions(Dialect::Ollama), pricing: Free }
// It is left out of GET /api/providers, which describes one root and its keys; the picker finds
// machines in GET /api/machines. Dialect::Ollama's doc says it is any OpenAI-compatible local
// server's dialect.
pub enum NotReady {
    // ...
    /// Provider `machine` with no machine: it was removed.
    /// "This chat's model was on a machine that was removed; pick another model."
    NoMachine,
}
// A machine with no link answers the call with `unavailable` ("gufo is offline; start
// director-machine there..."). That error is `ChatError::Unavailable`, so a turn retries it with
// backoff, as it does a 5xx.

// inference.rs: a call's route replaces `(team, provider)` in ready, complete, request_body and
// context_window. `Inference::new` takes the `Machines` handle; `main` builds it first.
pub struct Route<'a> {
    pub team: Team,
    pub provider: &'static ProviderDef,
    /// For `Base::Machine`: the session's model machine.
    pub machine: Option<&'a OnMachine>,
}
// context_window: a machine's `Offered::window`.

// chat_completions.rs (step 1, structural): sending and reading split, so the same reader takes
// the status, content type, Retry-After and body chunks from a reqwest response or a `Streamed`.
```

```sql
-- Migration 27
ALTER TABLE chat_sessions ADD COLUMN model_machine_id INTEGER REFERENCES machines(id)
    CHECK (model_machine_id IS NULL OR provider = 'machine');
```

```rust
// sessions.rs
pub struct Session {
    // ...
    /// With provider `machine`: the machine (GET /api/machines) its model runs on. `null`
    /// otherwise, or once that machine was removed; the chat then makes no call until another
    /// model is picked.
    pub model_machine_id: Option<i64>,
}
// NewSession.model_machine_id: Option<i64>; SessionUpdate.model_machine_id: Option<Option<i64>>
// (left out: unchanged). Provider `machine` needs one of the caller's machines; another provider
// takes none, and moving to one clears it.
```

`director-machine`:

```
director-machine models <url> [--window <tokens>]   offer this model server to your chats
director-machine models off
director-machine install                            start at login (Linux, macOS)
director-machine uninstall
```

- `status` shows the model server and its window.
- `run` exits 0 when the server refuses its token (the machine was removed).

UI:

- **The model dropdown** gets a Machines section: a group for each online machine that offers
  models, listing `GET /api/machines/:id/models` when the dropdown opens. Picking a model sets the
  provider, the model and the machine. Machine models aren't pinned or hidden in this phase.
- **The composer's model chip** names the machine: "qwen3-coder · gufo".
- **Settings → Machines** marks a machine that offers models, and its help mentions `models`.
- **Sending** in a chat whose model machine is offline says so, as the folder menu does.

## Tests

In the repo, beside their neighbors. Each is watched failing with its step reverted, by a mutant
script as in phases A and B.

- **Protocol:** every new message round-trips as JSON, and an unknown one is refused. A body frame
  round-trips its id and bytes, and a frame under 8 bytes is refused.
- **Relay,** on tokio's paused clock:
  - a call to a machine with no link is `Offline` at once;
  - a request not yet written when the link drops is `Offline`; a written one is `NoAnswer`;
  - a newer link replaces the older, whose written requests fail `NoAnswer`;
  - a streamed call gets its head, then its chunks in order, then the end;
  - dropping it early writes `Abort`;
  - a machine can't answer or stream another machine's request;
  - the 64-request bound holds.

  Today's relay tests carry over, with the poll replaced by a link.
- **Link,** a real WebSocket on a local port:
  - no token, or a wrong one, is a 401 with no upgrade;
  - a request and its reply cross;
  - a link that stops answering pings is closed, and its machine goes offline;
  - a message from a machine over 2 MB closes the link.
- **The program:**
  - `Complete` posts its body to `{root}/chat/completions` and streams the answer back as it
    arrives; `List` gets `{root}/models`;
  - an `Abort` closes the connection to the model server (a fake server sees it closed);
  - without `models`, `Model` is refused;
  - `models` refuses a URL with credentials and warns on plain http to another host;
  - the unit file and the plist come out as specified.
- **Chats:**
  - a turn on provider `machine`, through a machine served in process over a fake model server,
    stores the reply at zero cost with its deltas in order;
  - Stop aborts the call, and the fake model server sees its connection closed;
  - a turn with the machine offline gets the retry notices, then the failure;
  - a removed machine leaves its chats asking for another model;
  - another account's machine is refused at create and at update;
  - the CHECK refuses `model_machine_id` beside another provider;
  - a session's window is the machine's `--window`.

**End to end, free.** A script in the scratchpad runs the QA daemon on 7787, a release
`director-machine` with its own config folder, and the fake streaming model server (240 tokens
over 6 s), with `models http://127.0.0.1:11536/v1 --window 32768`:

- **Idle:** over 60 s the machine makes no HTTP requests (the daemon's request log), and the
  Machines list shows it online. Today it makes two or three polls in that time.
- **A chat on the machine's model:** the reply streams as the browser shows it, is stored at cost
  0, and the context panel shows the 32,768 window.
- **Stop mid-reply:** the fake model server sees its connection closed within a second.
- **Killing `director-machine` mid-reply:** the Machines list shows it offline at once, and the
  turn notes the failure and retries. Restarted, it reconnects, and the folder menu and file tools
  work as before.
- **`install`:** on Linux in WSL's Ubuntu if systemd runs there: it installs, starts, survives a
  restart of the unit, and uninstalls. macOS can't be checked here.

## Steps

Each step leaves `cargo test --workspace`, fmt, clippy and `pnpm check` green, and carries its docs
(`docs/ARCHITECTURE.md`, `README.md`):

1. **Structural:** sending and reading a model call split in `chat_completions`, with no change in
   behavior and the existing tests unchanged.
2. **The link,** server and program together: the WebSocket replaces the poll, with the same ops
   and answers. The poll and reply routes go. This step adds the dependencies.
3. **The program offers models:** `models`, `Hello`, `Op::Model` forwarding with streamed answers,
   and `Abort`.
4. **The server uses them:**
   - provider `machine` and migration 27;
   - `Route`;
   - `GET /api/machines/:id/models`;
   - removal clears `model_machine_id`;
   - the session fields;
   - the window.
5. **The web app:** the Machines section in the model dropdown, the chip, and Settings → Machines.
6. **`install` and `uninstall`,** and exit 0 on removal.
7. **The end-to-end checks,** with their numbers recorded here.

New dependencies, all in step 2:

- **directord:** axum's `ws` feature.
- **director-machine:** `tokio-tungstenite = { version = "=0.29.0", default-features = false,
  features = ["connect", "rustls-tls-native-roots"] }`. This is the same package and version
  axum's `ws` feature uses, with rustls and the OS trust store, as reqwest already uses there.

Why the existing ones won't do: reqwest has no WebSocket client, and nothing in the build speaks
the protocol. `cargo tree` before and after goes in the commit message.

## Risks, rollback, observable changes

- **Proxies.**
  - Caddy passes WebSockets by itself.
  - `tailscale serve` uses Go's reverse proxy, which passes upgrades. I'll check it at the deploy,
    which needs your approval.
  - nginx needs the `Upgrade` and `Connection` headers set. The README will give the lines.
- **Old programs stop working.** A `director-machine` from before step 2 gets a 404 on its poll
  and logs it; it needs rebuilding. TOWER's needs rebuilding at the deploy, which waits for your
  approval.
- **One connection carries everything for a machine.** A 64 MB write delays its other traffic
  briefly. Streams are bounded per call, and the whole stream is bounded by `MAX_STREAM_BYTES`, as
  a direct call is.
- **What a server can make a machine do:** run its model server's two calls. That costs the
  machine's power and GPU time, never another path or another host. A machine can send any bytes
  as a model reply, and they're read by the code that already reads providers' replies as
  untrusted.
- **Conversations go to the machine's model server,** which is the machine owner's own choice per
  chat.
- **Migration 27 makes the database unreadable to older builds,** as every migration does. Rolling
  back after a deploy means restoring the backup taken before it. Each step is otherwise one
  `git revert`.
- **Observable changes:**
  - machines connect over `GET /api/machine/link`, and the poll and reply routes are gone;
  - online means connected, and a call to an offline machine fails at once;
  - a new provider, `machine`, and new routes;
  - `director-machine` gains `models`, `install` and `uninstall`, and exits 0 when its machine is
    removed;
  - TS bindings: `Session`, `NewSession` and `SessionUpdate` gain `model_machine_id`, and
    `Machine` gains `offers_models`.

## Not in this phase

- **Claude Code and Codex subscriptions,** unless you pick that in question 4.
- **Sharing a machine's models with a team.**
- **Pinning and hiding machine models in the picker.**
- **A key for a machine's model server.**
- **Recording which machine served each reply,** for the ledger: phase D.
- **Renaming the "Ollama" label** for `DIRECTOR_OLLAMA_URL`.
- **Windows `install`,** unless you pick one of the ways in question 2.

## Progress

Approved 2026-11-15 with the four picks: a WebSocket, `install` for Linux and macOS, `--window`,
subscriptions later.

1. **Done (5ee3450).** `chat_completions` reads any `Incoming` (status, event stream or not,
   `Retry-After`, body pieces): `read_completion`, `read_model_list`, `read_answer`,
   `read_capped`. `Direct` is the endpoint's own response. Tests unchanged, 596 pass.
2. **Done.** The link replaces the poll. Decisions made while building it:
   - A request counts as taken once the link's writer takes it, before it is on the wire: a
     write that then fails reports "may have run" for it, the cautious side.
   - A newer link takes over the requests the older hadn't taken; those it had taken fail
     `NoAnswer`.
   - The daemon's timings are fields on `Machines` that a test shortens
     (`with_link_times`, as `Chat::with_limits`), so silence is tested on a real socket in
     under a second.
   - On Ctrl+C the program stops reading, stops shells, and closes the link once the answers
     are written, as the poll version's "finishes answering what it started" did.
   - New crates (lockfile): tokio-tungstenite and tungstenite 0.29.0, sha1, data-encoding,
     base64 0.22.1, rand 0.9.5 with rand_core, rand_chacha and ppv-lite86, zerocopy and its
     derive. Ten, as estimated, plus zerocopy-derive.
3. **Done.** The program offers a model server; the relay streams model calls.
   - **Moved here from step 4:** `GET /api/machines/:id/models`, the provider `machine` in the
     registry, and `Inference` holding the `Machines` handle. The relay's streaming had no caller
     otherwise, and the build refuses dead code; no allow was added. A session still can't pick
     provider `machine` (`base_for` answers `NoMachine`) until step 4.
   - An `End` with no `Head` is a call that failed before any response (the model server
     couldn't be reached); a body channel that closes without `End` is a broken one, never
     read as complete.
   - Each response holds at most 16 unread pieces (`BODY_PIECES`); past that, reading the link
     waits, which slows the model server's connection rather than buffering the reply.
   - The machine checks only that a completion's body is a JSON object, and follows no
     redirect.
4. **Done.** Chats run on a machine's model.
   - `Route` owns its `OnMachine` (a clone of the session's) rather than borrowing it, so a turn
     can carry it beside the settings it came from.
   - A machine's models are its owner's in any team, so picking provider `machine` skips the
     server-provider check (`base_for`); readiness is having a machine. An offline machine is
     still ready: its call fails `Unavailable`, which a turn tries again.
   - Removal clears `model_machine_id` and keeps provider `machine`, so the chat answers "pick
     another model" (503) instead of moving anywhere on its own.
5. **Done (dda9a29).** The web app. Machine models sit at the end of More models, one section per
   online machine that offers them ("On gufo"); the model lists are kept per source (a provider,
   or `machine:<id>`), so the Config tab treats a machine's model like any other. Checked in the
   browser: the chip ("fake-… · gufo"), the section with the chat's model ticked, the Config tab
   (gufo, 33K tokens, free), Settings → Machines ("Online · offers models"), and the offline note.
6. **Done (663885d).** `install` and `uninstall`; `run` exits 0 once removed. Checked on WSL's
   Ubuntu with systemd (`wsl-install-check.sh`): the unit starts, runs again after a restart, exits
   0 and stays stopped (0 restarts, 15 s on) once its server refuses the token, and uninstall
   removes it. Its stand-in server had to speak HTTP/1.1: the WebSocket client refuses an HTTP/1.0
   answer before reading its status, which directord never sends. macOS not checked.
7. **Done.** The end-to-end check (`e2e-phase-c.mjs`, release builds, the QA daemon on 7787, a
   real director-machine, the fake model server streaming 240 tokens over 6 s), run three times
   with the same results:
   - **Idle:** 0 requests from the machine over 60 s; its one request was the link's upgrade.
     It stayed online throughout.
   - **A chat on its model:** 120 to 121 live updates over 7.5 to 7.8 s; the whole reply stored;
     cost 0; the context window 32,768, as stated.
   - **Stop mid-reply:** the model server saw its connection closed 1 to 3 ms after the Stop
     request.
   - **Killing director-machine mid-reply:** the list showed it offline 62 to 66 ms later; the
     turn noted the failure and tried again. Restarted, it linked again and the folder menu
     worked.
   - **Removal:** director-machine exited 0; the chat kept provider `machine`, lost its machine,
     and sending answered 503 "pick another model". The machine's log never held its token.
   - **Not checked:** `tailscale serve` passing the WebSocket (at the deploy, which needs your
     approval), macOS's `install`.
