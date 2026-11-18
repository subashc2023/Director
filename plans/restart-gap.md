# Upgrades without a public 502

Status: **proposed 2026-11-18, waiting for approval.** Nothing is built, and nothing on the box
has changed.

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
  - If it can't start at all, systemd's start limit should fail the socket, so requests are
    refused again. End-to-end check 6 confirms it.
- **Stopping only the service doesn't keep it stopped:** under the socket, `systemctl stop
  directord` alone lets the next request start it again, and systemd warns about it. The scripts
  stop both, and the README says so.
- **Going back to a build from before this change** needs the units undone first: disable and
  stop `directord.socket`, put the old `directord.service` back, `daemon-reload`, then switch
  `current` and restart. This build without the socket units binds as before, so undoing just
  the units is enough to leave socket activation.
- **Observable changes:**
  - a new unit `directord.socket`, and `Requires=` on `directord.service`;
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
- **Not run:** anything with the change itself. Every "after" number is the stand-in's, not
  `directord`'s.
