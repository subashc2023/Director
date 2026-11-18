# Upgrades without a public 502

Status: **approved 2026-11-18 as written; built, checked end to end, pushed and deployed**
(Progress, at the end). Since 17:55:43 UTC the box's systemd holds the daemon's socket. The next
deploy, at 18:29:03 UTC, restarted it under a public poll and lost no request (open question 3).

## Goal

An upgrade or restart of `directord` on director.subash.us fails no request. Today, for about
0.1 s at each restart, nothing listens on 127.0.0.1:7777, and a request that comes in then gets a
502 from Caddy. A request can also be cut without an answer at the moment the old daemon stops.
After this change, both kinds of request wait the ~0.2 s for the new daemon instead of failing.

## What happens now

**On the box, 2026-11-18 16:27:24 UTC** (the markdown deploy, `plans/markdown-rendering.md`):
- The old daemon logged "directord stopped" at 24.230. The new one logged "directord listening"
  at 24.353.
- At 24.325 the bridge logged "Failed to connect to remote host: Connection refused". It's the
  only such line in its journal since 2026-11-15, across every deploy since.
- One of 120 public `/api/health` tries got that 502. The restore drill in
  `plans/managed-deployment.md` measured the same gap (0.17 s) and expected a 502 inside it,
  but its tries missed it.

**Reproduced in a container.** Debian trixie with systemd 257.13 as PID 1, the same systemd
version as the box. It ran the release `director-0.1.0-d1063a41fc`, installed with its own
`deploy/` units as `install.sh --behind-proxy` does, with the bridge on 127.0.0.1:7778. Two
pollers ran through the bridge while `directord` restarted 20 times, 2 s apart. One opened a
connection per request, at about 1,950 a second. The other kept one connection open, as Caddy's
pool does, and never retried. Two runs:

| | Fresh connections | One kept open |
|---|---|---|
| Refused (connection reset by the bridge) | 2,327 and 2,427 | 2,418 |
| Cut with no answer | 7 and 7 | 15 |
| Answered 200 | 83,600 and 76,022 | 134,140 |

- **The gap** was 81 to 119 ms per restart.
  - About 65 ms of it runs from the old daemon's last line to systemd's "Started". That covers
    the process exiting, systemd stopping and starting the unit, and the unit's sandbox being
    set up.
  - About 35 ms is the new daemon's startup before it binds: opening the database, repairs and
    keys (`main.rs` `run`, before `TcpListener::bind`).
- **Refused:** nothing listens on 7777, so `systemd-socket-proxyd` can't connect and closes the
  connection Caddy made to it. Caddy answers 502.
- **Cut with no answer:** these happen at the instant of "shutting down". axum 0.8.9's
  `with_graceful_shutdown` stops accepting and calls `graceful_shutdown()` on every connection
  at the same moment (`serve/mod.rs:286-297, 407-409`). In hyper 1.12.0, that closes any
  connection whose keep-alive state is `Idle` (`proto/h1/conn.rs:903-911, 1164`).
  - A connection accepted microseconds earlier, whose request hasn't been read yet, is `Idle`.
  - So is a kept-open connection between two requests.
  - The client's request is lost. Caddy, a Go client, retries a lost GET on a pooled connection,
    but not a POST.

**What reconnects lands after the gap**, which is why it's rarely seen:
- **Browsers:** the event streams use EventSource's own retry, about 3 s in Chrome. The daemon
  sets no `retry:`, and `conversation.tsx` and `shell-state.tsx` wait 1 s after a refusal.
- **Machines:** a link retries after a jittered 0.5 to 1 s (`director-machine` `MAX_BACKOFF`).
- **What hits the gap** is a request a person or a page makes in that ~0.1 s.

## Options

**A. Socket activation, and stop accepting before closing anything (pick).**
- **How it works:** systemd holds 127.0.0.1:7777 in a new `directord.socket` and passes it to
  `directord` as fd 3. The socket stays open while the daemon restarts, so new connections wait
  in the kernel's queue (4,096 on the box) and the new daemon accepts them.
- **The other half, in the daemon:** at shutdown it stops accepting first. Then, for a short
  settle, each open connection ends after its next answer (`Connection: close`). Only then does
  it close what's left.
- **Probe:** to check the mechanism before planning on it, I ran a socket unit and a Python
  stand-in that does exactly this (`sa-server.py`), behind the same kind of bridge. Across 20
  restarts under both pollers, all 69,710 and 135,058 requests got 200, with 0 bridge refusals.
  The stand-in's stops took 7 to 16 ms.
- **One thing the probe showed:** a queued connection waits for as long as the old process takes
  to exit. A first version of the stand-in hung 42 s on a kept-open connection, and 4 queued
  connections hit the poller's 10 s timeout. So the daemon's stop time is what a request waits.
- **It covers more than deploys:** a crash restart (`Restart=on-failure`, `RestartSec=2`) and a
  slow migration at startup also become a wait instead of 502s.
- **Cost:**
  - one unit file;
  - about 80 lines in `main.rs`, with one `unsafe` (adopting fd 3);
  - about 15 lines of shell;
  - README lines;
  - a one-time change to the box's units.

**B. Caddy retries (`lb_try_duration`).** Caddy's docs say a retry is always allowed when the
connection to the upstream failed. When it succeeded but the round trip failed, only GETs are
retried by default (`lb_retry_match`). Two things rule it out:
- **The bridge accepts first,** so to Caddy every failure here is "connected, then the round trip
  failed". POSTs, like a sent message, would still 502. Widening `lb_retry_match` to POST would
  resend a request whose first try reached a daemon that then died, which could send a message
  twice.
- **It changes the shared Caddy:** the site block is ours, but the reload is the other stack's.

Not chosen.

**C. Bind before the startup work.** This moves `TcpListener::bind` to the top of `run`, so new
connections queue in the backlog while the database opens. It saves about 35 of the ~100 ms, and
leaves the cut connections as they are. Not chosen. Under A it doesn't matter, since the socket
is already open.

**D. Start the new daemon before stopping the old** (`SO_REUSEPORT`). There's one SQLite
database, and the turns, timers and machine links would run twice. No.

**E. Accept the gap.** This is a real option, so here is the arithmetic.
- **How often it hits:** a deploy leaves ~0.1 s, and this week ran about 3 deploys a day.
  Someone clicking every 5 s while a deploy runs has about a 2% chance of a hit.
- **What a hit costs:** one failed request that never reached the daemon, so retrying it is
  safe. The page shows an error, or "Lost touch with directord" for a moment.
- **What makes it worse:** a longer startup, such as a slow migration, makes the gap longer. So
  do crash restarts (2 s or more), and more people using it.

A is the pick because it removes the whole class of failure for about 100 lines, using systemd's
standard mechanism. But E costs little today, and choosing it is reasonable.

**Not chosen either:** dropping the bridge by having `directord.socket` listen on the Docker
bridge's address too. The daemon only takes loopback (`main.rs:116`), and that rule stays. The
bridge already forwards each connection to 127.0.0.1:7777, which becomes the held socket.

## Design

**In `crates/directord/src/main.rs`:**

```rust
/// The daemon's listening socket. Under systemd socket activation (`deploy/directord.socket`)
/// it's the socket systemd passed, which stays open while the daemon restarts, so connections
/// that arrive meanwhile wait in its queue instead of being refused. Otherwise it's `addr`,
/// bound here. Either way it must be on `addr`, which upgrade.sh and restore.sh read
/// (DIRECTOR_ADDR) to reach /api/health, and so on loopback.
async fn listener(addr: SocketAddr) -> Result<tokio::net::TcpListener, BoxError>;

/// How many sockets systemd passed this process (sd_listen_fds(3)): LISTEN_FDS when LISTEN_PID
/// is `pid`, else 0. More than one is an error: the unit has one ListenStream. The variables
/// stay set (removing them needs `unsafe` once threads run), and a child process ignores them,
/// since LISTEN_PID isn't its pid.
fn passed_sockets(listen_pid: Option<&str>, listen_fds: Option<&str>, pid: u32) -> Result<usize, String>;

/// Hands out `inner`'s connections until `stopped` is true, then none. What arrives after that
/// waits in the socket's queue: for the next daemon when systemd holds the socket. A socket the
/// daemon bound itself closes at exit, and what waited is reset, as today.
struct Draining { inner: tokio::net::TcpListener, stopped: watch::Receiver<bool> }
impl axum::serve::Listener for Draining { type Io = tokio::net::TcpStream; type Addr = SocketAddr; /* … */ }

/// After the stop work, how long open connections get before what's left is closed: long enough
/// for a connection accepted just before to have its request read, and for a kept-open one to
/// get its next request answered with `Connection: close`. Requests that arrive meanwhile wait,
/// so it adds to a restart's wait. Ceiling: a connection idle for all of it is closed as now, and
/// a request written to it in that same instant is lost. Go clients, Caddy among them, resend it
/// unless it's a POST.
const SETTLE: Duration = Duration::from_millis(100);
```

**Adopting fd 3,** in `listener`, on Unix only (on Windows the daemon always binds):

```rust
// SAFETY: sd_listen_fds(3): systemd passes fds 3.. open to the process LISTEN_PID names, and
// only this takes fd 3.
let passed = unsafe { OwnedFd::from_raw_fd(3) };
// A copy marked close-on-exec (F_DUPFD_CLOEXEC), so nothing the daemon starts inherits the
// listening socket; fd 3 itself then closes.
let socket = std::net::TcpListener::from(passed.try_clone()?);
```

Then `set_nonblocking(true)` and `tokio::net::TcpListener::from_std`, and its `local_addr()` is
checked against `addr`. A mismatch, such as `DIRECTOR_ADDR=127.0.0.1:8000` with the socket on
7777, refuses to start and names both addresses. A wrong socket type (a datagram socket, say)
isn't checked: no `libc` call is used to ask. It would fail at the first `accept`, and only our
own unit file sets the type.

**The shutdown order in `serve`:**
1. The signal: "shutting down".
2. `chat.shutdown()`, `machines.close()` and `stop_jobs_here()`, as now. New connections are
   still accepted and served meanwhile, so today's "requests are still served while turns stop"
   (up to 5 s) holds.
3. Stop: `Draining` stops handing out connections, and a response layer adds `Connection: close`
   to every answer from then on. hyper ends a connection after an answer that carries it (its
   server encoder marks such an answer the last, `role.rs:847-849`).
4. `SETTLE`.
5. axum's graceful shutdown closes what's idle and lets what's busy finish, as now.

**Units** (`deploy/`):
- **New `directord.socket`:** `ListenStream=127.0.0.1:7777`. It's the address `DIRECTOR_ADDR`
  must match, stated in the unit and in `env.example`.
- **`directord.service`:** `Requires=directord.socket` and `After=directord.socket`. Starting the
  service then starts the socket first, and stopping the socket stops the service. The service
  stays enabled for `multi-user.target`, because the daemon runs timers, wakes and machine links
  with no web request to start it.
- **`install.sh`:** installs the socket and enables it without starting it. The first
  `upgrade.sh` starts both.
- **`restore.sh` and the rollback in `upgrade.sh`** stop `directord.socket` as well as the
  service before moving the database, and start both after.
  - The probe showed why: systemd warned "Stopping 'gap-probe.service', but its triggering units
    are still active". A request that came during the swap would start the daemon on a database
    half moved.
  - During a restore, connections are refused as they are today. A restore is a planned outage.
- **`upgrade.sh` refuses a release that can't take the socket** (no `deploy/directord.socket` in
  it) when `directord.socket` is installed. Such a build binds 7777 itself, finds it taken by
  systemd, and can't start. This only matters for the first release after the cutover.
  - The rollback's target is the release that was just running, so after the cutover it can
    always take the socket.
- **A start limit on `directord.service`** (5 starts in 30 s), added after end-to-end check 6
  (Progress): without it a daemon that can't start leaves requests waiting in the socket's queue.
- **`README.md`:** the install, upgrade and restore steps.

## Tests

**Committed, sized like `main.rs`'s neighbors:**
- **`passed_sockets`, as a table:** the pid matches with 1; another process's pid; no variables;
  `0`; `2` (an error); not a number (an error).
- **The address check, on a socket bound to 127.0.0.1:0:** the same address is accepted;
  another port, or a non-loopback address, is refused, naming both addresses.
- **`Draining`:** before the stop it hands out a connection. After it, `accept` stays pending
  for 50 ms while a client has connected.
- **The existing `serve` test gains:** after the signal and the stop work, an answer on a
  kept-open connection carries `Connection: close`.
- **Mutations, each watched failing, then restored:**
  - `passed_sockets` ignoring LISTEN_PID;
  - `Draining` ignoring the stop;
  - the `Connection: close` layer removed;
  - the address check removed.

**End-to-end, in the scratch container** (scratchpad `restart-gap/`: `Dockerfile`, `setup.sh`,
`measure.sh`, `poll.py`, `probe.sh`, `sa-server.py`). It runs the Linux release built from the
branch with the branch's `deploy/` units.
1. **20 restarts under both pollers.** Pass: 0 refused and 0 cut on both, against the table
   above, and 0 bridge refusals. The journal shows the daemon took the passed socket.
   - **If cut connections remain,** the fallback is a longer `SETTLE`, measured. It's not a
     retry in the poller.
2. **A request in flight, and an event stream open, across a restart.** The request is answered.
   The stream ends at the stop, as today, and its reconnect is answered by the new daemon.
3. **`restore.sh` under the socket:** it restores, then answers. During the swap connections are
   refused, and there's no start mid-swap.
4. **A failed upgrade:** a tarball whose `directord` exits at once. `upgrade.sh` rolls back to the
   previous release, and requests during it wait, then get answered.
5. **The refusal:** `upgrade.sh` with `director-0.1.0-d1063a41fc`, a release without the socket,
   while the socket units are installed, refuses before switching.
6. **A daemon that can't start at all,** such as a bad `DIRECTOR_ADDR`. Once systemd's start
   limit is hit, connections must be refused, not left hanging. The socket unit should fail with
   `service-start-limit-hit`; to be checked.
7. **Windows:** `cargo run` still binds as before (no LISTEN_* variables), and the `serve` test
   passes there.

## Steps

Each leaves `pnpm check` green.
1. **Daemon: take the socket systemd passes** (`listener`, `passed_sockets`), with their tests.
   Without LISTEN_* nothing changes.
2. **Daemon: stop accepting before closing anything** (`Draining`, `Connection: close`, `SETTLE`),
   with its tests. This is the one behavior change visible without systemd: during the ~0.1 s
   after the stop work, new connections wait, then are reset at exit, instead of being refused
   outright.
3. **Deploy kit:**
   - `directord.socket` and the service's `Requires=`;
   - `install.sh`, `restore.sh` and `upgrade.sh`;
   - `env.example` and the README.
4. **The end-to-end check above,** recorded here.
5. **On the box, each with your OK:**
   1. Push.
   2. Deploy with `upgrade.sh` as usual. This build still binds 7777 itself under the old units,
      so this restart has the gap one last time.
   3. **Switch the units:**
      - copy `directord.socket` and the new `directord.service` into `/etc/systemd/system`;
      - run `daemon-reload`;
      - stop `directord`;
      - enable and start `directord.socket`;
      - start `directord`.

      About a second of refusals, once. `upgrade.sh` and `restore.sh` come with each release, so
      only the units need copying.
   4. **Check:**
      - `ss -ltnp` shows systemd holding 127.0.0.1:7777;
      - the journal says the daemon took the passed socket;
      - one restart under a fast poll run on the box through the bridge shows no failures. That's
        a production restart, so it needs its own OK.

## Risks, rollback, observable changes

- **A restart now makes requests wait instead of failing.** The wait is `SETTLE`, plus ~65 ms of
  systemd, plus ~35 ms of startup, about 0.2 s. If turns are running, add up to 5 s for them to
  stop, during which new connections are still served. Caddy has no response timeout, so nothing
  times out at these lengths.
- **A daemon down for good:**
  - Requests during a failed upgrade wait for the 30 s health check and the rollback, instead of
    getting 502s.
  - If it can't start at all, the unit's start limit (5 in 30 s) fails the socket after about
    10 s, so requests are refused again (end-to-end check 6). Until then they wait.
- **Stopping only the service doesn't keep it stopped:** under the socket, `systemctl stop
  directord` alone lets the next request start it again, and systemd warns about it. The scripts
  stop both, and the README says so.
- **Going back to a build from before this change** needs the units undone first: disable and
  stop `directord.socket`, put the old `directord.service` back, `daemon-reload`, then switch
  `current` and restart. This build without the socket units binds as before, so undoing just
  the units is enough to leave socket activation.
- **Observable changes:**
  - a new unit `directord.socket`, and `Requires=` on `directord.service`;
  - a start limit on `directord.service`: a crash loop stops after 5 starts in 30 s instead of
    being retried every 2 s for good, and more than 5 restarts by hand in 30 s trip it too;
  - `install.sh` enables one more unit;
  - `upgrade.sh` can refuse a release, with a message;
  - answers during a shutdown's settle carry `Connection: close`;
  - the "listening" log line says whether the socket was passed or bound;
  - no schema, API or dependency change.

## Open questions

1. Is `SETTLE` at 100 ms right? The longer it is, the fewer kept-open connections get closed
   while idle, and the longer each restart's wait.
2. When to switch the box's units. It's about a second of refusals, once, and fits right after
   the deploy in step 5.
3. Should the check after the switch include one extra restart of production under a fast poll,
   or wait for the next real deploy?

## Checked for this plan

- **Read:**
  - `deploy/directord.service`, `director-bridge.socket`, `director-bridge.service`,
    `upgrade.sh`, `restore.sh`, `install.sh`, `Caddyfile`, `env.example`;
  - `main.rs` (`run`, `serve`, `shutdown_signal`, the `serve` test);
  - the README's install section;
  - the two web event-stream clients;
  - `director-machine`'s link backoff;
  - axum 0.8.9's `serve` and `Listener`;
  - hyper 1.12.0's `disable_keep_alive` and `is_idle`, and how its server encoder treats
    `Connection: close`;
  - Caddy's `reverse_proxy` docs (`lb_retry_match`, the timeouts).
- **On the box, read-only:**
  - the journals of `directord` and `director-bridge` at 16:27:24;
  - `ss -ltnp`;
  - `systemctl --version` (257.13, the container's too);
  - `somaxconn` (4,096).
- **Run:** the container measurements and the stand-in probe above. No daemon code was changed,
  and no unit on the box was touched.
- **Not run when this was planned:** anything with the change itself; the "after" numbers above
  are the stand-in's. `directord`'s own are in Progress.

## Progress

All on `direct-providers`, pushed 2026-11-18 (`d1063a4..c5fb653`) with this plan's commits.

**Built 2026-11-18:**
- `34f81e6`, step 1: the daemon takes the socket systemd passes.
- `8b42c93`, step 2: it stops accepting before closing anything.
- `96bfc7b`, step 3: the deploy kit.
- `fdadde5`: the start limit, which end-to-end check 6 showed was missing.
- `a5e821d`: the shutdown test's new wait got a time limit, as every test wait here has.

**Where it differs from the design above:**
- **`listener` also returns where the socket came from,** "passed by systemd" or "bound here",
  for the "listening" line. `passed_sockets` takes each variable as read, empty when unset,
  rather than an `Option<&str>`.
- **An upgrade's answer (101) gets no `Connection: close`:** it would replace
  `Connection: upgrade` and break the handshake. A machine's link that starts during the settle
  ends at once, since the relay is closed by then.
- **A start limit on `directord.service`, 5 starts in 30 s.** It wasn't in the design.
  - **What check 6 showed:** systemd's default, 5 in 10 s, never trips at `RestartSec=2`. So a
    daemon that can't start was retried every 2 s for good, with the socket open, and every
    request waited in its queue. Through Caddy, which has no response timeout, that's a page that
    hangs instead of a 502.
  - **With the limit,** systemd gives up after about 10 s and fails the socket
    (`service-start-limit-hit`), and requests are refused.
  - **The trade:** a crash loop is no longer retried for good. More than 5 restarts by hand in
    30 s trip it too.
  - **The scripts:** `upgrade.sh`'s rollback and `restore.sh` run `reset-failed` before they
    start the daemon. The README says how to bring it back.

**Tests:**
- **New in `main.rs`:**
  - the `passed_sockets` table;
  - the address check;
  - `Draining`;
  - in the shutdown test, a kept-open connection answered until an answer carries
    `Connection: close`.
- **Mutations, each watched failing for its own reason, then restored:**

  | Mutation | Failure |
  |---|---|
  | `passed_sockets` ignores LISTEN_PID | `"41" "1"`: `Ok(1)`, not `Ok(0)` |
  | `Draining` ignores the stop | "after the stop, nothing is handed out" |
  | No `Connection: close` | the kept-open connection fails with hyper's `IncompleteMessage`, the cut this fixes (again after `a5e821d`) |
  | No address check | `unwrap_err()` on an `Ok` |

- **Runs:**
  - `pnpm check` passed on step 2: 990 Rust tests, and the web checks and build.
  - Steps 3 and 4 change only `deploy/`, the README and ARCHITECTURE.md.
  - After `a5e821d`: fmt and clippy on `directord` are clean, and 699 of its tests pass (the
    `tests::` filter).

**End-to-end in the scratch container** (Debian trixie, systemd 257.13), on
`director-0.1.0-fdadde5658`. Checks 1-6 first ran on `director-0.1.0-96bfc7b480`, before the
start limit. There check 1 restarted every 2 s, and every request was answered too: 73,247,
128,582 and 7,003. The release was installed with its own `install.sh --behind-proxy
127.0.0.1:7778` and `upgrade.sh`.

| Check | Result |
|---|---|
| 1. 20 restarts, 7 s apart, under three pollers | Every request answered: 251,780 fresh GETs, 441,474 kept-open GETs and 26,506 kept-open POSTs. 0 bridge refusals. All 20 daemons took the passed socket. Each restart's wait, "shutting down" to "listening": 191-216 ms. |
| A real `upgrade.sh`, under the same pollers | All answered: 25,627 and 46,011 GETs, 2,465 POSTs. It waited 197 ms. |
| 2. An event stream across a restart | Ended cleanly at the stop (curl exit 0). Opened again: 200, with its first event from the new daemon. |
| 3. `restore.sh` | It stops the daemon, closes the socket, moves the database, reopens the socket and starts the daemon, with no start in between. In that ~36 ms, 78 connections were refused: a restore is a planned outage. |
| 4. A failed upgrade, with a `directord` that exits at once | Rolled back to the release that was running, exit 1 with its message. Requests waited ~10 s, then were refused once systemd gave up, until the rollback ~20 s later. Before the start limit, they waited the whole 30 s and were reset at the rollback. |
| 5. `upgrade.sh` with `director-0.1.0-d1063a41fc` | Refused with its message before any snapshot or switch. No release folder or unpacking folder was left. |
| 6. A daemon that can't start (DIRECTOR_ADDR 127.0.0.1:7779) | Before the start limit: retried every 2 s for good, with the socket open, and every request timed out at 10 s. With it: after 5 starts the socket failed, and the next 25,539 connections were refused. `reset-failed` and a start brought it back. The daemon's message names both addresses. |
| 7. Windows | With no LISTEN_* variables it logged `socket="bound here"` and answered `/api/health`. The shutdown test passes here. |
| Step 5, rehearsed from `d1063a41fc` on its own units | **Upgrade:** `upgrade.sh` to `fdadde5658` under the old units, which bound the address itself (`bound here`). 122 requests were refused: the gap, one last time. **Unit switch,** as in step 5.3: 232 refused in about 0.2 s, once, then `passed by systemd`. **After:** a stream and 3 restarts with no failure. |

**The harness, changed from the plan's:**
- **A POST poller:** a signed-in POST `/api/sessions` that the daemon reads and rejects with
  422, creating nothing.
  - The first try used sign-in, and it failed with no restart at all: 1,853 broken pipes in 10 s.
  - Its rate limit answers 429 without reading the body, and hyper then drops the kept-open
    connection without `Connection: close`.
  - That predated this change. `0f527c7` fixed it, and the next deploy below carried it.
- **journald's rate limit lifted in the container:** at these request rates it dropped most of
  the daemon's lines, so the first run counted 7 of 20 restarts.
- **Restarts 7 s apart instead of 2,** to stay under the start limit.
- **Scripts:** scratchpad `restart-gap/`: `install-sa.sh`, `measure2.sh`, `check-*.sh`,
  `rehearse-*.sh`, and `poll.py` with its `post` mode.

**Open questions, as built:**
1. `SETTLE` stays at 100 ms: no request was cut in any run above.
2. The unit switch fits right after the deploy, as rehearsed.
3. Answered by the next deploy, not an extra restart: the last part of Progress.

**Step 5 on the box, 2026-11-18, each with your go-ahead:**
- **Push:** `d1063a4..c5fb653` to `origin/direct-providers`, a fast-forward.
- **Before:** quiet. No turns or streams, one machine linked (3, fedora), load 0.59, schema 49.
  `d1063a41fc` ran under the old units, the daemon itself listening on 127.0.0.1:7777.
- **Deploy:** `director-0.1.0-c5fb653a70` (21.9 MB) by `upgrade.sh`, at 17:55:32 UTC.
  - The old daemon stopped at .631, and the new one listened at .757 with `socket="bound here"`:
    a 126 ms gap, the last.
  - No request landed in it: the bridge refused none, and the public poll had no failure then.
- **Unit switch,** 17:55:42.260 to 43.025 UTC, by the scratchpad's
  `restart-gap/box-switch-units.sh`:
  - **It checked first** that the installed `directord.service` matched `d1063a41fc`'s byte for
    byte (no hand edit to lose), and that DIRECTOR_ADDR is the socket's address.
  - **Then:** `passed by systemd` at 43.045.
  - **The cost:** the bridge refused one connection at 42.864, Caddy's only error. That's the
    public poll's one 502.
- **After, the box:**
  - systemd (pid 1) and the daemon hold 127.0.0.1:7777, with a queue of 4096 (128 before). Both
    units are enabled and active, with `Requires=` and the start limit loaded.
  - 0 restarts and no warnings or errors. Machine 3 relinked 1.1 s after the deploy and 2.1 s after
    the switch.
  - Schema 49, with `quick_check` ok on the live database and on the snapshot
    `pre-upgrade-20261118T175532Z.db`, which has no broken foreign key. The backup timer is active.
- **After, the public side:**
  - The other sites answered 200, 307, 404, 200 and 307 at their roots, as before. The page and
    its 10 scripts and styles answered 200.
  - **The public poll** ran from TOWER, 4 loops of fresh connections for 150 s across both steps:
    1,171 answered 200, 1 got a 502 (the switch), and 8 got no answer within 5 s.
  - **The 8, unexplained:** two bursts, one request from each loop at once: requests started
    17:57:38.587 to 39.006 and 17:57:58.770 to 59.213. That's two minutes after the switch, 20 s
    apart. Each waited out curl's 5 s, while a request started 22 ms earlier was answered.
  - **Ruled out on the box:**
    - The daemon logged none of the 8, and answered every request it saw in under 0.5 ms. Its
      load line came on time at 17:57:43, with no 5xx and database waits at p99 0.25 ms.
    - The bridge refused nothing, and Caddy logged no error then.
    - The whole journal had nothing but SSH scans, and Docker had no events.
  - **Not seen again:** 2 minutes more of the same poll with no restart (17:59:43 to 18:01:43)
    had 1,022 of 1,022 answered.
  - **Likely** the path between TOWER and the box, not proven: that first poll didn't record
    curl's exit code or how far each request got. The poller now does (`poll-public.ps1`), so a
    repeat would name the stage.

**The next deploy, 2026-11-18, with your go-ahead:** `0f527c7`, where an answer given before its
request's body is read says `Connection: close` (the POST poller's follow-up above). It was pushed
with this record's first part, `c5fb653..0f527c7`.
- **Before:** quiet. No turns or streams, machine 3 linked, load 0.17, schema 49, and no warning
  in the last 10 minutes.
- **Deploy:** `director-0.1.0-0f527c75b6` (21.9 MB) by `upgrade.sh`, at 18:29:03 UTC. It was the
  first restart on the socket.
  - "shutting down" at .136, and the new daemon listening at .383 with `socket="passed by
    systemd"`: 247 ms, close to the container's 191-216.
  - The bridge and Caddy logged no error, and the daemon no warning. Machine 3 relinked 1.5 s
    later.
  - Schema 49, with `quick_check` ok on the live database and on the snapshot
    `pre-upgrade-20261118T182903Z.db`, which has no broken foreign key.
- **The fix, on the box:** straight to the daemon, a POST `/api/sessions` with a body and no login
  answers 401 with `connection: close`. `/api/health` answers without it.
- **The public poll** (open question 3): 4 loops of fresh connections from TOWER, 18:29:00 to
  18:31:30.
  - 1,215 of 1,219 answered 200, and none got another status.
  - Every request started across the restart was answered. Those that reached the daemon in its
    gap waited up to about 0.15 s: 0.55-0.59 s in all, against the usual 0.43.
  - **4 got no answer,** one per loop at once, started 18:29:38.349 to .621, 35 s after the
    restart. That's the shape of the 8 above, and now the stage is named. DNS answered, but no TCP
    connection was made within curl's 5 s, so they never reached Caddy, let alone the daemon.
  - **On the box:** since its container started, Caddy's network namespace counts 755 listen
    drops (`TcpExtListenDrops`) and 0 overflows; the host counts 4 drops. A single reading can't
    tie them to this burst.
- **The other sites** answered 200, 307, 404, 200 and 307 at their roots, as before. The page,
  its 10 scripts and styles, `/chats`, `/agents` and `/settings` answered 200.

**The stray timeouts, chased 2026-11-18 (19:30 to 20:09 UTC): TOWER's network, not the box.** The
12 above were bursts where TOWER couldn't open new connections, to anything, for seconds at a
time.
- **The run that caught one,** for 6 minutes from 19:30:49:
  - **From TOWER:**
    - the 4 fresh-connection loops to the box;
    - a fresh-connection loop to an unrelated host (gstatic's `generate_204`, about 2 a second);
    - one kept-open connection to the box at 4 requests a second.
  - **On the box, every 0.5 s and read-only:**
    - TOWER's entries in the conntrack table;
    - Caddy's TCP counters (its network namespace);
    - conntrack's own stats;
    - the packets the `ct state invalid` drop rules dropped.
- **The blackout,** 19:35:16 to about 19:35:31:
  - Each box loop failed 3 times running at the TCP connect, and the unrelated host failed at the
    same moments.
  - The kept-open connection answered all 4 requests every second throughout.
  - On the box, Caddy saw no new connection from TOWER for those seconds, and no TOWER entry sat
    unanswered. Nothing was dropped as invalid, and no listen queue overflowed.
  - So the SYNs never reached the box: new connections stalled on TOWER's side, to any host, while
    existing ones kept working.
  - Windows logged nothing in its System log then, nor at 17:57:38 or 18:29:38.
- **One single loss at 19:36:12** (1 of about 2,960 to the box), with the unrelated host fine.
  Too rare to place.
- **Not caught again:**
  - 8 minutes at a higher rate: 4,104 box requests, 1,015 to the unrelated host, 1,920 kept-open,
    and plain connects to TOWER's router and to the gateway behind it (TOWER is behind two NATs),
    all answered.
  - Then 20 minutes of plain connects twice a second to all four: 0 failures.
  - So the poll's own rate doesn't cause it, and which hop does (TOWER, its router, or the gateway
    and ISP behind it) stays open.
- **Nothing to fix in Director or on the box.**
  - Users elsewhere don't go through TOWER's network. The 2 restarts measured here, and the
    switch's 1 planned 502, are the deploys' real public cost.
  - A poll from TOWER needs the unrelated host alongside, so a blackout isn't counted against a
    deploy: scratchpad `timeouts/poll-timeouts.ps1`, `watch-connects.ps1`, `box-sample.py` and
    `analyze.ps1`.
