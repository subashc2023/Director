# Phase E: managed deployment

Status: **approved 2026-11-15 with the four picks. Steps 1 to 6 are built and pushed (to
371f81f). Step 7, deploy day, moved to the netcup box: items 1-6 done 2026-11-15, item 7's
off-server copies 2026-11-16 (storing `secret.key` apart is yours), item 8's restore drill
and item 9's ceiling 2026-11-17 UTC (none at 64 turns, settled there for now); 10, the first
invite, done by 2026-12-02 (Progress, step 7).** Parent plan: `plans/v1-roadmap.md`, phase E.
Follows phase D (`plans/foreman.md`), which is built, pushed and deployed to TOWER's 7777.

## Progress

- **Step 1, stopping cleanly: done** (cda1a5d moves serving into `serve()`; the next commit is
  the fix).
  - **E1 was real.** The test, run against the old order, failed at the server's return: still
    serving 7 s after the signal. With the fix it passes (2.4 s in all, most of it signing up).
  - **Built as planned, with these differences:**
    - `shutdown_signal()` returns `io::Result<impl Future>` and is called before binding, so a
      failure to listen is a startup error rather than a panic later.
    - `Chat::shutdown` no longer takes the turns out of the map. It stops them in place and
      waits on the list's change signal until none is busy, so a start that was still storing
      its message when the shutdown began is waited for too. That start begins already stopped
      (`Turns::closing`), and stores "Stopped as the server shut down."
    - A chat's own event stream needed no change. It ends by itself once its turn's final
      `state` goes out, which happens now that turns stop first. Only the list's stream gained
      an end (`Chat::closed`).
    - A chat created at the very moment of a shutdown can be stored, then refused with the
      503. The next start repairs its turn as interrupted, as after a crash.
  - **Proof:**
    - 598 tests pass; fmt and clippy are clean on Windows and on Linux (`rust:1.98-trixie`,
      which also compiles the Unix signal code).
    - Each of 6 mutants fails at least one test: the list stream never ends; a send while
      shutting down is let through; a start reserved before the shutdown runs unstopped; only
      running turns are waited for; turns aren't stopped; the server waits for connections
      before the chat shuts down.
- **Step 2, health checks the database: done.** As planned. A failed query is a 503 too ("the
  database failed a query"), logged. The test holds the connection from another call: 200, then
  503 after the 1 s deadline, then 200 once it's released. Two mutants each fail it: the check
  skips the database (the old behavior), and the deadline is gone. The README's Hosting section
  says what to point an uptime check at. 599 tests pass.
- **Step 3, request logs and the `load` line: done.**
  - **Built as planned, with these differences:**
    - The line is in a module of its own, `load.rs`. It holds `Requests`, the counts by status
      class that the request middleware adds to, and the task `main` spawns.
    - It counts 1xx too, since a machine's link is a 101. A percentile's bucket bound shows as
      milliseconds, `-` for a minute without calls, and `>1000` over a second.
    - `Waits::percentile` takes a whole per cent, so the rank (`ceil(calls × per cent / 100)`)
      is exact integer arithmetic.
    - The request line replaces `TraceLayer`, which only logged at `debug`. tower-http's
      `trace` feature goes with it, and `Cargo.lock` loses one line: tower-http's own
      dependency on `tracing`.
    - Open streams are counted by a guard that both kinds of event stream hold.
  - **Proof:** 605 tests pass; fmt and clippy are clean.
    - A request to `/api/sessions/7?x=secret` logs `/api/sessions/{id}` and its 404, and the
      log holds neither `sessions/7` nor `secret`. An unknown API path logs
      `/api (no such route)`, and a UI path `web`.
    - The percentile is tested on the bucket arithmetic: empty, one call, all over a second, and
      the 99th exactly on a bucket edge. The load line is checked whole on an idle server, then
      again to see that its counts start over.
    - The stopping test also checks two streams counted while open and none after. A slot test
      checks one of six turns counted as waiting.
    - Each of 7 mutants fails at least one test: the raw path logged instead of the pattern; the
      percentile's rank one too far; a call's wait not counted; taking the waits not starting
      them again; a request not counted; an open stream not counted; a turn waiting for a slot
      not counted.
  - **Found later by the kit's container run (9833446):** the log carried terminal color codes
    into files and journald, so a grep for a route or for `load` missed. Colors now go to a
    terminal only.
- **Steps 4 and 5, the release and the deploy kit: done** (a1950e8 the kit, then the release
  script). The kit went in first, since the release packs it.
  - **Built as planned, with these differences:**
    - **Snapshots go to `/var/backups/director`,** owned by `director`, mode 2750. A
      `director-backup` group may read them, so `pull-backup.ps1`'s account never reaches
      `/var/lib/director`, where `secret.key` is. `backup.sh` sets its own umask (0027), since
      `upgrade.sh` runs it too.
    - **`install.sh` takes the address** (`install.sh director.example.com`) and writes it into
      both the environment file and Caddy's site, so neither needs editing by hand.
    - **`env.example` leaves the optional lines commented out.** A key that is set but empty
      stops startup, and an empty `DIRECTOR_MODEL` would be no model at all.
    - **`.gitattributes` keeps `deploy/` and `scripts/*.sh` in LF.** `core.autocrlf` is on, so a
      checkout would otherwise give bash CRLF. `release-linux.sh` refuses a CRLF file in
      `deploy/` all the same.
    - **`release-linux.ps1` refuses tracked changes, and new files in `deploy/`.** The release
      takes `deploy/` from the working tree, so either would put something uncommitted in a
      release named for a commit.
    - **Debian trixie ships Caddy (2.6.2),** so `install.sh` uses it. Caddy's own repository is
      the fallback, untested.
  - **Proof: the kit run in a fresh `debian:trixie` container** (scratchpad `kit/test.sh`, with a
    `systemctl` stand-in that runs the daemon as the unit does: same user, environment and
    folder, stopped with SIGTERM). Every check passed:
    - `install.sh` installs Caddy, the user, the group, the folders and the files with the
      right owners and modes. A second run changes nothing.
    - `systemd-analyze verify` finds nothing in the three units. The exposure scores
      (`security --offline`) are 1.7 for `directord.service` and 2.2 for the backup service,
      both "OK".
    - The first `upgrade.sh` installs the release, and it answers `/api/health`.
    - The log is plain text. A request logs `route="/api/sessions/{id}" status=404`, and never
      its path.
    - `backup.sh` takes a snapshot while the daemon runs. It passes `integrity_check`, with
      group `director-backup` and mode 640.
    - **SIGTERM with a chat list stream open: exit 0 in 4 ms,** with "shutting down" and
      "directord stopped" logged.
    - `restore.sh` puts the snapshot back over a later change, keeping the replaced database. It
      also restores into a fresh data folder (with `secret.key` put back first), and the daemon
      starts on it with the same accounts and orgs.
    - `upgrade.sh` with a build that exits at once rolls back: the pre-upgrade snapshot goes
      back in, `current` points at the previous release again, and it answers with the same
      data.
    - `upgrade.sh` refuses a tarball whose sum doesn't match, before unpacking anything.
  - **Not verified here:** systemd itself running the units, the hardening's effect on the
    daemon, Caddy's certificate, and the timer firing. A container can't run systemd, so these
    first run on the VM (step 7). The same goes for `pull-backup.ps1`, which needs the server.
- **Step 6, the ceiling on this PC: done, and none was reached at 256 turns.**
  - **The setup** (scratchpad `run-load-e7.ps1`, `load-test-e7.mjs`, `fake-ollama-long.mjs`,
    `add-load-teams-n.mjs`), per level:
    - a release build on a fresh QA data folder, with `DIRECTOR_MAX_TURNS` at the level and a
      quarter as many teams;
    - the fake model streaming 40 tokens a second per call for 75 s, so a `load` line falls
      inside the busy minute;
    - an events stream open on every chat;
    - `GET /api/auth` sampled every 20 ms for 65 s;
    - the daemon's memory and CPU sampled each second.

    This PC has 16 logical cores.

  | turns | read p50 / p99 / max | failed | streams cut | replies | `load` line: DB calls, wait p50 / p99 | peak memory | CPU, all cores |
  |---|---|---|---|---|---|---|---|
  | 16 | 0.89 / 2.79 / 15.75 ms | 0 | 0 | 16 | 5,690, ≤0.1 / ≤2.5 ms | 44 MB | 0.2% |
  | 64 | 0.90 / 4.17 / 7.94 ms | 0 | 0 | 64 | 11,538, ≤0.5 / ≤10 ms | 61 MB | 0.7% |
  | 256 | 1.37 / 10.17 / 15.99 ms | 0 | 0 | 256 | 34,744, ≤2.5 / ≤50 ms | 111 MB | 2% |

  - **By the plan's measure, the read sample's p99 against 20 ms, there's no ceiling up to 256.**
    At every level all the turns ran at once, no stream was cut, every chat got its reply and no
    request failed. At rest the p99 was 1.5 to 1.9 ms.
  - **The `load` line shows where the pressure starts.** At 256 turns the p99 of the waits for
    the one database connection is in the 20 to 50 ms bucket, at 580 calls a second. Most of
    those calls are the events streams reading their chat each second. So if real use ever nears
    that many turns, read connections come first, well before options B or C. One VM holds far
    more turns than this deployment will run for now.
  - **Not measured:**
    - the VM's 2 vCPU and its disk (step 7 repeats this there);
    - turns heavy in tool calls or compactions, which write more;
    - a proxy in front;
    - levels above 256.
- **Step 7, deploy day: moved to the netcup box; the changes that needs wait for your
  approval.** On 2026-11-15 you pointed deploy day at the netcup box instead of a new VM
  (question 1's second option). The release to deploy is still
  `director-0.1.0-8b0fd045dd-linux-x86_64.tar.gz`, or a newer one built the same way.
  - **What the box is today** (read over SSH, nothing changed):
    - `app` on the tailnet (100.120.30.40): Debian 13, 8 vCPU, 16 GB (13 GB free), 443 GB of
      disk free, load 0.3. Its SSH host key matches the one in `C:\dev\VPS\netcup.txt`.
    - Three production stacks run in Docker (starterdough, its demo and pandecta), plus
      `gg-relay` on 7800. **starterdough's Caddy container owns ports 80 and 443** for all of
      them.
    - That Caddy also reads `/opt/starterdough/infra/caddy/conf.d/*.caddy`: files on disk that
      git ignores, so starterdough's CI deploys leave them alone. pandecta is behind it that way.
      Its own Caddy joins the `starterdough-proxy` network, 172.19.0.0/16, whose host end is
      172.19.0.1 on `br-ec99b08e6df6`.
    - ufw denies incoming by default. 22, 80, 443 and 7800 are open, as is everything on
      `tailscale0`.
    - There's no Caddy on the host itself.
    - The other stacks' `.env` files are 0600 `deploy`, `/var/lib/docker` is root's, and pandecta
      lives under `/home`. So, with the unit as it is, the `director` user can read none of them.
    - `director.subash.us` has no DNS record yet. No Cloudflare CLI is set up on TOWER: there's
      only `cloudflared`, not logged in, and no API token in the environment.
  - **So the kit as built can't run there.**
    - `install.sh` installs and enables Debian's Caddy, writes `/etc/caddy/Caddyfile` and reloads
      it. If that Caddy started ahead of Docker after a reboot, it would take 80 and 443 from all
      three stacks.
    - The daemon listens on loopback, and a container can't reach the host's loopback.
  - **The change: the daemon runs behind the front Caddy.** Approved 2026-11-15. The plan first
    had the daemon listen on 172.19.0.1 itself, but `main.rs` refuses any address that isn't
    loopback. So a socket listens there instead, and the daemon and its rule stay as they are.
    - `install.sh <name> --behind-proxy <address>` leaves Caddy alone and installs
      `director-bridge.socket` with that address. It also installs `director-bridge.service`,
      which runs `systemd-socket-proxyd` (part of systemd) to pass each connection on to
      127.0.0.1:7777 byte for byte. Without the flag, it does what it does now.
      - `FreeBind=yes` lets the socket bind the bridge's address before Docker has made it, so
        boot order doesn't matter.
      - `--connections-max=8192`, because the default of 256 would cap open event streams and
        machine links.
      - The service has the same hardening as `directord.service`, with `DynamicUser`.
    - The site block for the other proxy is `deploy/Caddyfile`, with the socket's address as the
      upstream. install.sh writes it to `/etc/director/director.caddy`. It imports none of the
      front's snippets:
      - Director's requests stay out of the other project's access log. The daemon logs its own,
        by route pattern.
      - Caddy's default `X-Forwarded-For` is already the single address `Address::forwarded`
        reads, and the bridge passes it on unchanged.
    - The README's Hosting section gets a paragraph on it.
    - It's checked in the `debian:trixie` container, as in step 5 (`kit/test-behind.sh` in the
      scratchpad):
      - bad arguments are refused before anything changes;
      - no Caddy is installed, and the daemon stays on loopback;
      - the socket and the site block hold the address, and a second run changes nothing;
      - `systemd-analyze verify` passes on both units;
      - through the bridge, run as the units run it, the public name gets 200 and the bridge's own
        address as Host gets 403;
      - the signed-in chat list stream comes through;
      - every system call the proxy makes is in `@system-service`.
      - Step 5's own test passes unchanged on the new kit.
    - Rejected:
      - **Letting the daemon listen on a private address.** That relaxes a rule the Host check's
        reasoning rests on (`http.rs`, `require_known_host`), for no gain over the socket.
      - **Listening on 0.0.0.0, with ufw keeping it off the internet.** One firewall mistake would
        put the daemon's plain HTTP on the internet.
      - **Running directord in Docker on that network.** That means a new image and a second way to
        run it, both left out of this phase.
      - **A new VM (the earlier pick).** It costs money, and it stays possible later.
  - **Deploy day on the box, in order.** Each item needs your approval at the time.
    1. **The name** (yours to add): an A record `director.subash.us` → 152.53.19.145, DNS-only,
       in Cloudflare's dashboard.
       - Or make a token that can only edit DNS on `subash.us`, and I add the record with one API
         call.
       - A record only, like the box's other names, because the front Caddy doesn't listen on
         IPv6.

       **Done 2026-11-15** with a token you made: Cloudflare's API, the token verified as
       active, and no `director` record existed before. The record is
       `A director.subash.us → 152.53.19.145`, DNS only, TTL auto (id `204fcfef…`), with a comment
       saying what it's for. It matches the box's other six names, all DNS-only A records. It
       resolves at `ajay.ns.cloudflare.com`, 1.1.1.1 and 8.8.8.8. The token file I used is
       deleted.
    2. **Tailscale:** already on (`app`). Nothing to do.
    3. **Install, not yet public:** I copy the release
       (`director-0.1.0-893dcdbb66`, which has the bridge) and its sum to `/root/` over
       Tailscale. As root, you run:
       - `bash director-…/deploy/install.sh director.subash.us --behind-proxy 172.19.0.1:7777`;
       - `ufw allow in on br-ec99b08e6df6 to 172.19.0.1 port 7777 proto tcp`, the one rule that
         lets the front's container reach the bridge;
       - `bash director-…/deploy/upgrade.sh director-…-linux-x86_64.tar.gz`, which starts it.

       We read `journalctl -u directord` and `systemctl status`. The front Caddy doesn't know the
       name yet, so nothing is public.

       **Done 2026-11-15, with your go-ahead.** I ran the commands over Tailscale after the copy
       (sum `OK` on the box).
       - `install.sh` installed `sqlite3`. As a side effect, apt also upgraded the host's `curl`,
         `libcurl4t64`, `libcurl3t64-gnutls` and `libsqlite3-0` to Debian 13's current point
         releases.
       - `ufw --dry-run` showed one new rule and nothing else changed; it's rule 7.
       - `upgrade.sh` answered on loopback.
       - Checked:
         - `directord` is active with 0 restarts, about 3.5 MB of memory;
         - the socket listens on 172.19.0.1:7777, and its service started at the first connection,
           under the unit's full sandbox;
         - from inside `starterdough-caddy-1`, Host `director.subash.us` gets 200 and the bridge's
           own address gets 403;
         - 0 accounts; no Caddy on the host.
       - Until then, the bridge is reachable from every container on `starterdough-proxy`, not only
         the front's. Item 4's restore replaces the whole database, though, so nothing made before
         it survives.
    4. **Moving TOWER's data** (question 2), before going public: a fresh server makes whoever
       signs up first its owner, so it must not face the internet empty.
       - stop TOWER's 7777;
       - copy `data/director.db` with its `-wal`, and `secret.key`, to the box;
       - put `secret.key` in place;
       - run `restore.sh` with the database;
       - check the counts of accounts, chats and ledger rows against TOWER's.

       TOWER's `data/` stays as it is, as the fallback.

       **Done 2026-11-15, with your go-ahead.**
       - TOWER's daemon and `director-machine` were already stopped, and nothing listened on 7777.
       - I copied `director.db` and its 1.36 MB WAL file aside, and checked the copies against the
         originals by hash.
       - The copies, plus `secret.key`, went to a root-only folder on the box. The hashes matched;
         for the key I printed only match or mismatch.
       - On the box, `VACUUM INTO` folded the WAL into one 254 KB snapshot, which passes the
         integrity check.
       - The box's own fresh `secret.key` was moved aside to `secret.key.fresh-<time>`, and
         TOWER's went in as `director`'s, mode 0600. `restore.sh` then put the snapshot in place;
         the empty database is in `replaced-<time>/`.
       - Counted the same way at each of the three points (TOWER's copy, the snapshot, the live
         database), the results are identical:
         - schema 32;
         - 1 account, 1 org, 1 team, 1 project, 1 machine, 2 logins;
         - 5 chats and 52 chat entries, which are the rows the ledger reads;
         - integrity `ok`.
       - The journal shows a clean stop and start, no migration, no warnings or errors, and 0
         restarts. From the front's container, the name gets 200.
       - The transfer folder on the box and the scratch copies are deleted. TOWER's `data/` is
         unchanged, with the same hashes and times.
       - **Found:**
         - **No saved provider keys.** `provider_keys` has 0 rows: TOWER's daemon took its keys
           from its environment, and the box's `/etc/director/env` has none. Models won't run on
           the box until keys go into that file, or into Settings → Providers once it's public.
         - **All 5 chats are on "This computer"** (`machine_id` NULL), which the box doesn't offer.
           They work again once they're moved to TOWER as a machine (item 6).
         - **The restored database still lists TOWER as machine 1,** with the old token's hash.
    5. **Going public,** once the DNS record resolves: `/etc/director/director.caddy` into
       `conf.d/director.caddy`, owned by `deploy` like the others. Then `caddy validate` in the
       front's container, and `caddy reload` only if validation passes, as that folder's README
       says. We check `https://director.subash.us/api/health` and sign in there.

       **Done 2026-11-15, with your go-ahead.**
       - Baseline first: the other sites answered `subash.us` 200, `app` 307, `api` `/healthz` 200,
         `docs` 200 and `pandecta` 307, and the front's current config validated.
       - `director.caddy` went in as `deploy`'s, mode 0644, beside `demo.caddy` and
         `pandecta.caddy`.
       - `caddy validate` passed ("Valid configuration"), then `caddy reload` (exit 0) at
         02:10:05Z.
       - Caddy got the certificate over HTTP-01 within the minute: `CN=director.subash.us`, from
         Let's Encrypt, valid until 2027-02-14. No error lines since the reload.
       - From TOWER:
         - `https://director.subash.us/api/health` answers `{"version":"0.1.0"}`;
         - `/` answers 200 with the daemon's own Content-Security-Policy;
         - the other sites give the same codes as before.
       - The daemon logs the requests through the bridge, with 0 warnings or errors and 0
         restarts.
    6. **TOWER joins as a machine:** a join code from the new server's Settings → Machines, then
       `director-machine join` on TOWER.

       **Done 2026-11-15, by you.**
       - TOWER joined as machine 2, sharing `C:\Users\meeet` and `C:\`.
       - It runs `director-machine run` in a Terminal tab.
       - The old machine 1 is removed: `machines` holds only TOWER.
       - The 5 chats are still on "This computer" (`machine_id` NULL), waiting to be moved to
         TOWER.
       - Since 2026-11-16 the box runs machine trust (3b16de0), and TOWER runs its
         `director-machine`. `plans/machine-trust.md`, "Deployed", has the record.
    7. **Backups:**
       - the timer's first snapshots (`ls /var/backups/director`);
       - an account for TOWER's nightly pull in `director-backup`, since TOWER logs in as root
         today;
       - `pull-backup.ps1` scheduled on TOWER, and its first copy;
       - `secret.key` copied off once, stored apart.

       **Done 2026-11-16, with your go-ahead, except storing `secret.key` apart, which is yours.**
       - The timer runs: hourly snapshots in `/var/backups/director`, 640
         `director:director-backup`.
       - **The pull account** is `director-pull` (uid 1001), in `director-backup`, its password
         locked. Its one key is TOWER's `~\.ssh\director_pull_ed25519`, with no passphrase so a task
         can use it, listed as `from="100.93.241.15",restrict`. So it works only from TOWER's
         tailnet address, with no terminal and no forwarding; if that address changes, the
         `from=` must too.
       - **Checked from TOWER:**
         - it reads the snapshots;
         - `/var/lib/director` and `secret.key` are "Permission denied";
         - a forward through it is "administratively prohibited", where root's gets through;
         - the same key over the public address is refused.
       - **On TOWER:** `~\.ssh\config` names it `Host director-pull`. The task "Director backup
         pull" runs `pull-backup.ps1 -Server director-pull -Destination D:\Backups\Director`
         with pwsh 7, logging to `D:\Backups\Director\pull-backup.log`.
         - It runs daily at 04:15 and at logon, starting late if a run was missed, and only while
           you're logged on.
         - D: is its own disk, outside OneDrive.
       - **The first copy,** `director-20261117T010006Z.db`:
         - its SHA-256 is the server's, its integrity check `ok`, its schema 39;
         - its counts are the live database's (1 user, 7 chats, 64 entries).
         - A run through Task Scheduler gave result 0 and logged "already have". A failing run
           logs its reason and exits 1 (checked with a bad alias).
       - **`secret.key`:** TOWER's `C:\dev\Director\data\secret.key` is the server's (hashes
         compared, only the match printed), since it moved from there on 2026-11-15. It sits beside
         TOWER's old database and the `backup-before-*` copies, so it isn't apart yet: keep a copy
         of your own somewhere else, such as a password manager.
       - **Found on the way, and fixed the same night with your go-ahead:** the box's
         `sshd_config` (edited 2026-09-11) ended with `PasswordAuthentication yes` and
         `PermitRootLogin yes`.
         - Port 22 is open to everyone, with no fail2ban, and took 7,095 failed password attempts
           in 24 hours.
         - Every login in the journal since that edit had used a key (`deploy` 681, `root` 224).
         - The two lines are now `PasswordAuthentication no` and `PermitRootLogin
           prohibit-password`, checked with `sshd -t`, then `systemctl reload ssh`, with a
           10-minute automatic revert armed until new logins were proven. The old file is
           `/root/sshd_config.before-keys-only-20261117T013058Z`.
         - New key sessions work: `root` over the tailnet and over the public address (CI's
           path), and `director-pull`. Without a key, both addresses now offer `publickey` only,
           where before they offered `publickey,password`.
    8. **A timed restore drill** (`restore.sh` with an hour-old snapshot).

       **Done 2026-11-17 at 02:01 UTC, with your go-ahead.**
       - **Before:**
         - The box was quiet: no turns or streams, and a load under 1.
         - `director.db` hadn't changed since the 19:42 UTC upgrade. The six hourly snapshots
           from 20:00 to 01:00 UTC had one SHA-256.
         - So the hour-old `director-20261117T010006Z.db` held what was live. Both had integrity
           `ok`, schema 39, and the same row counts in all 24 tables, each read from a copy.
         - The drill ran after the 02:00 snapshot had finished, so the two didn't overlap.
       - **The run:** `time restore.sh` took 1.19 s and exited 0. From the journal:
         - shutdown began at 02:01:44.431, and the daemon had stopped 14 ms later;
         - the new one was listening at 44.603, so there was no daemon for 0.17 s;
         - its first health answer was at 44.801;
         - machine 3 relinked by itself at 45.77.
       - **Seen from TOWER:** every try of the public `/api/health` through Caddy answered 200,
         about one every 0.75 s across the drill. The 0.17 s gap fell between two tries, so what a
         request inside it gets (likely a 502) wasn't seen.
       - **After:**
         - The restored database matches the replaced one and the live one from before the drill:
           integrity, schema, and the counts in all 24 tables.
         - The daemon has logged 0 warnings or errors since.
         - The replaced database is in `/var/lib/director/replaced-20261117T020144Z`. It's one
           file, since the clean stop folded its WAL in.
       - **Not timed:** recovering onto a fresh VM (install, `secret.key`, DNS). That's still the
         15-minute estimate under "Restoring".
    9. **The ceiling on the box,** at a quiet hour:
       - a QA daemon on 127.0.0.1:7787 with the fake model, reached from TOWER through an SSH
         tunnel.
       - It shares the 8 vCPU with production, so it stops at the first level that pushes the
         box's load past 4, before 256 if need be.
       - The read sample then includes the network trip, so the `load` line's database wait is the
         number that counts.

       **Run 2026-11-17, 02:25 to 02:33 UTC, with your go-ahead. 16 and 64 turns measured; 256
       ran, but my harness failed it, so it didn't measure the box.**
       - **The setup** (scratchpad `ceiling/`):
         - **The QA daemon:** for each level, a transient unit, `director-qa-<turns>`. It ran
           production's release under a throwaway user (`DynamicUser`), with production's
           hardening. It was capped at 4 CPUs, 2 GB and 15 minutes, and ran in proxy mode, so it
           offered no folders. Each level got fresh data, with turns/4 teams.
         - **The tunnel:** one SSH connection from TOWER. `-L 7787` carried step 6's unchanged
           client; `-R 11536` reached the fake model on TOWER.
         - **The box-side sample** (`qa-sample.py`, during the busy minute):
           - reads without the 148 ms trip, so they compare with step 6's 20 ms rule (the plan
             had only the tunnel's reads);
           - the box's load each second, with the unit stopped if it passed 4.
         - **Cleanup:** the units, their data folders and the scripts are gone, and TOWER's tunnel
           and fake model are stopped.

       | turns | box reads p50 / p99 / max | failed: box, TOWER | streams cut | replies | `load` line: DB calls, wait p99 | box load, max | QA CPU, all cores | QA peak memory |
       |---|---|---|---|---|---|---|---|---|
       | 16 | 2.35 / 4.57 / 9.16 ms | 0 of 2,877, 0 of 367 | 0 | 16 | 6,984, ≤5 ms | 0.77 | 1.7% | 37 MB |
       | 64 | 2.41 / 5.53 / 14.42 ms | 0 of 2,865, 0 of 336 | 0 | 64 | 10,184, ≤20 ms | 1.42 | 2.9% | 74 MB |
       | 256 | 2.51 / 5.25 / 27.42 ms | 0 of 2,850, 1 of 359 | 126 | 0 | 5,490, ≤1 ms, with 2 streams open | 1.99 | 3.5% | 66 MB |

       - **No ceiling at 16 or 64.**
         - Reads on the box stayed far under 20 ms at p99.
         - Every turn ran at once, every chat got its reply, and no stream was cut.
         - Against TOWER's step 6 at the same levels (2.79 and 4.17 ms at p99; database waits
           ≤2.5 and ≤10 ms), the box's reads are about 1.5 times slower at p99, and its database
           wait one bucket higher. Its p50 is 2.4 ms against 0.9, partly because the box's sampler
           opens a connection for each read, where step 6's client reused one.
         - Production's `load` lines over the run showed 0 turns, 0 5xx and an idle database.
       - **256 didn't measure the box.** Two faults in my harness, both on TOWER's side:
         - **Calls longer than the limit.** The fake model's calls ran 132 s: 65 + 15 + 52, the
           last to cover making 256 sessions over the trip. The daemon gives a model call 120 s,
           so 186 calls failed from 02:31:50 on, 120 s after their sessions were made. No chat
           could reply.
         - **A tunnel too small.** The one SSH connection didn't carry the load.
           - 126 of the 256 event streams never reached the daemon (`fetch failed` on TOWER). The
             daemon logged 130 `/events` requests.
           - 32 model calls failed as timeouts within the first minute, before any 120 s mark,
             probably at the 10 s connect limit.
           - **Found from this: a connect timeout was reported as the call's whole limit,** and
             never retried. Fixed in `a64eb64` ("couldn't connect within 10 seconds", retried like
             a refused connection) and deployed 2026-11-17 03:38 UTC with your go-ahead as
             `director-0.1.0-a64eb64f61`. `upgrade.sh` took `pre-upgrade-20261117T033824Z.db`
             (schema 39 before and after; no migration), and the kit's units were unchanged
             (the bridge socket differs only in the address `install.sh` set). After: 0 restarts,
             no warnings or errors, machine 3 relinked within a second, and the other sites gave
             their usual codes. Rollback: point `current` back at `director-0.1.0-a0737b2450`.
           - The likely cap is Windows OpenSSH's: its listen backlog of 128, perhaps its socket
             table too. That isn't verified.
         - **What it does show:** with 256 turns started and about 250 running, the box's load
           peaked at 1.99, the QA daemon used 3.5% of the CPUs and 66 MB, and reads on the box
           held 5.25 ms at p99.
       - **Not measured:** 256 turns on the box. A re-run needs calls under 120 s, and the client
         and fake model on the box, so no tunnel sits in the busy path.
       - **Settled at 64 for now,** your call on 2026-11-17. Real use is a few people, and 64
         turns at once left the box at a load of 1.42. The 256 re-run waits until use grows
         toward it; it needs a new harness (Python, since the box has no node).
    10. **The first invite: done.** A second account joined on 2026-12-02, and no invite is
        left waiting (checked on the server 2026-12-09).
  - **Risks this adds** to the ones below:
    - **Reloads touch every site.** Reloading the front Caddy re-reads the config for every site
      on the box. It drops their streaming connections (WebSockets and event streams, pandecta's
      included), which then reconnect. `caddy validate` runs first, so a bad file never loads.
      pandecta's setup reloads the same way.
    - **starterdough's deploys restart its Caddy** on every push to its `main`. Each time,
      Director's event streams and machine links drop and reconnect, and the site is unreachable
      for those seconds.
    - **The address belongs to Docker.** If `starterdough-proxy` is ever recreated, its bridge
      changes name, and maybe subnet. The ufw rule then no longer matches, or the socket listens
      on an address nothing routes to. Either way the site answers 502 until the rule and the socket's address
      are updated: install.sh again with the new address, then `systemctl stop
      director-bridge.service director-bridge.socket` and `systemctl start
      director-bridge.socket`, since a running socket keeps its old address. `/api/health`
      through the public name shows it.
    - **Problems on the box hit Director too.** A full disk, a kernel update or a reboot now
      takes Director down with everything else. Director's load also competes with production,
      which item 9 measures.
  - **Rollback:**
    - `systemctl disable --now directord director-bridge.socket director-bridge.service`;
    - delete `director.caddy` and reload the front Caddy;
    - `ufw delete` the rule;
    - delete the DNS record.

    TOWER's data stays on TOWER until item 4.

## Goal

Director runs as a managed service: one VM behind Caddy, reached at a public `https://` address,
that you and the people you invite use from any browser. TOWER and your other computers join it as
machines. It is:

- **Recoverable.** Snapshots are taken while it runs, copied off the VM, and a restore has been
  done for real, not just written down.
- **Observable.** It answers a health check that covers the database. It logs each request, and
  logs a line of load numbers once a minute.
- **Upgradable in one command.** The script takes a snapshot first, and rolls back when the new
  build doesn't come up healthy.
- **Measured.** We know how many turns at once one VM holds. That number decides whether the
  roadmap's options B or C (Cloudflare) are ever needed.

## What holds today

- **Hosting behind a proxy is built.**
  - `DIRECTOR_PUBLIC_URL` sets the host and origin checks, Secure cookies, and turns the server's
    own disk off.
  - Machines link over WebSockets, which Caddy passes on by itself.
  - Per-address limits are in place, and static files are precompressed.
  - It all runs on TOWER through `tailscale serve`, and the machine link went through it today.
- **Crashes are repaired at startup** (`main.rs:129-142`): turns a dead process left are reported
  as interrupted.
- **Load is low.**
  - In phase B's load test, 16 streaming turns at once kept the p99 of a database read at about
    3 ms, against a 20 ms bar.
  - The daemon used 16 to 30 MB of memory.
  - Your real database is 258 KB, plus a 1.4 MB WAL file.

## What doesn't hold

| # | Gap | Evidence |
|---|---|---|
| E1 | **Stopping the daemon hangs while any tab shows the chat list.** Found by reading the code; not reproduced yet. | `axum::serve(...).with_graceful_shutdown` (`main.rs:226`) waits for every open response to end. `GET /api/sessions/events` (`chat.rs:4034`) never ends: its loop (`chat.rs:2590`) waits on a sender that lives as long as the chat it holds. Running turns are stopped only after serving returns (`main.rs:235`). So a chat's own event stream also waits for a turn nobody stops. |
| E2 | **SIGTERM isn't handled.** systemd and Docker stop a service with it. | Only `ctrl_c()` is awaited (`main.rs:228`). On Linux, SIGTERM kills the process outright, so every stop or upgrade looks like a crash. Startup repair covers it, but the calls in flight are just cut. |
| E3 | **`/health` doesn't touch the database.** | `http.rs:166` returns the version only. An uptime check can't see a stuck database. |
| E4 | **No request logs at `info`, and no load numbers.** | `TraceLayer::new_for_http()` (`http.rs:156`) logs at `debug`. The one number that decides whether the read pool is needed (waits for the database connection) was measured once, from outside, by phase B's script. |
| E5 | **Backups mean stopping the daemon.** | README, "To back up, stop the daemon, then copy…". Nothing is scheduled, nothing goes off the machine, and no restore has been tried. |
| E6 | **No way to build for Linux, install or upgrade.** | No release build, service unit, Caddyfile or scripts. The README shows a two-line Caddyfile. |
| E7 | **The ceiling is unknown.** | Phase B stopped at the default cap of 16 turns. |

## Assumptions and open questions (my pick first)

1. **Where it runs.** On 2026-11-15 you moved it to the netcup box, the second option below.
   Since then, that box's front Caddy has gained drop-in files that git ignores, so the site
   block no longer goes through another repo. Progress, step 7, says what changes.
   - *Pick: a new small VM.* Debian 13 with 2 vCPU and 4 GB, at Hetzner or netcup, for about €4
     to €6 a month. Caddy and the daemon run on the VM itself, not in Docker, as the roadmap's
     "one VM behind Caddy" says. Creating the VM, spending the money and adding the DNS record
     are yours to approve.
   - *Else, the netcup box beside the old Director.* It costs nothing. But the old stack's Caddy
     runs in Docker, holds ports 80 and 443, and is deployed from `director-kit` by CI on every
     push to `main`. So the new site block, plus a way for that container to reach a daemon that
     only listens on loopback, would land in production through the old product's repo.
   - *Else, replace the old Director on the netcup box.* Its ports become free, but the site and
     docs on `subash.us` move or go dark.
   - *Else, stay on TOWER* behind `tailscale serve`. That's tailnet-only, so it isn't a managed
     service for anyone you invite.
   - **The domain:** a subdomain of `subash.us` that you name. It must be a DNS-only record:
     Cloudflare's proxy fights Caddy's certificate requests, as it did on the netcup box.
2. **Your data.**
   - *Pick: move TOWER's database to the VM,* with one snapshot and `secret.key`, during a short
     stop. Chats, accounts, saved keys and the ledger carry over. TOWER then joins the new server
     as a machine, and its 7777 goes back to being a development daemon on a fresh data folder.
   - *Else, start the VM empty* and keep TOWER's data where it is.
3. **Off-VM copies.**
   - *Pick: TOWER pulls the newest snapshot nightly over Tailscale.* A scheduled task keeps 30
     copies. It costs nothing and needs no new account. A night when TOWER is off is caught up
     at its next start.
   - *Else, restic to an S3-compatible bucket.* It's encrypted and deduplicated, and needs an
     account (R2 or B2).
   - *Else, the provider's daily disk snapshots.* They're whole-disk, cost about 20% more, and
     need no scripts.
   - **Either way, `secret.key` goes off the VM once, by you, kept apart from the snapshots.** It
     never changes, and a snapshot plus the key opens every saved provider key. The README's
     "back the two up together" becomes "keep both, store them apart".
4. **Load numbers.**
   - *Pick: one `load` line a minute in the log,* readable with `journalctl -u directord | grep
     load`. It has:
     - turns running and waiting;
     - event streams open;
     - machines linked;
     - requests by status class;
     - the p50 and p99 of database waits.

     There's no new port, nothing to secure and no scraper to run.
   - *Else, Prometheus text on a second loopback-only port* (`DIRECTOR_METRICS_ADDR`, off by
     default), for when a scraper exists. Adding that now would be a port with no caller.
   - *Else, request logs only.*

Sign-up stays `closed` (invites only), as it is by default.

## Options for shipping the build

1. **Pick: build a release on this PC in Docker.** `scripts/release-linux.ps1` runs `cargo build
   --release` in the official `rust:1.98-trixie` image, pinned by digest. It packs a tarball:
   - `directord` and `director-machine`;
   - the web build (`pnpm` on Windows; the output is the same on every OS);
   - `deploy/`;
   - a SHA-256 sum.

   You copy it to the VM, where `upgrade.sh` installs it. Docker Desktop is already installed.
   Building for Linux from Windows directly would need a Linux C toolchain for aws-lc-sys.
2. **Build on the VM.** That puts Rust and Node on a production box and loads its CPU during each
   deploy.
3. **GitHub Actions.** That's a CI change, which needs your approval, and it uses the private
   repo's minutes. It's a later step, once deploys are routine.

## How it works

### Stopping cleanly (E1, E2)

- **The signal.** `shutdown_signal()` resolves on Ctrl+C, or on SIGTERM on Unix.
- **What happens on it, in this order:**
  1. The chat refuses new turns with a 503.
  2. Running turns stop as Stop does (`StopReason::Shutdown`), with up to `SHUTDOWN_GRACE` (5 s)
     to finish.
  3. Every event stream ends: a chat's after its last `state`, and the chat list's at once.
  4. Machines' links close.
  5. Only then does axum wait for connections, which now end.
- **Browsers** reconnect their event streams by themselves. While the daemon is down they get
  errors, then catch up once it's back.
- **The systemd unit** stops it with SIGTERM and allows 15 s before forcing it.

### Health (E3)

- `GET /api/health` runs `SELECT 1` through the database connection with a 1 s deadline.
- **On success:** 200 with `{version}`, as today.
- **Otherwise:** 503 with the usual error body, "the database didn't answer within 1 s".
- It stays public, like today. It tells an outsider nothing more than whether the server is up.

### Logs (E4)

- **One `info` line per request:** method, route pattern (`/api/sessions/{id}`, never the id or
  the query), status, and milliseconds to the response headers.
  - UI files log as `web`.
  - Streams and links log when they open.
  - Tokens never appear in paths today: invite and reset tokens travel in the URL fragment or a
    POST body. Logging the pattern keeps folder paths and ids out of the log too.
- **The `load` line** (question 4) is written once a minute by a task that ends with the server.
- **Database waits** are the time from `Db::call` to taking the connection. They're counted in a
  fixed-bucket histogram: 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 20, 50, 100, 250 and 1,000 ms, plus
  over 1,000 ms. The percentiles are read from the buckets and reset each minute.
- **Where logs go:** journald, which also rotates them. No log files.

### Backups (E5)

- **Taking snapshots.** `deploy/backup.sh` runs as the `director` user, from a systemd timer every
  hour.
  - It runs `sqlite3 director.db ".timeout 10000" "VACUUM INTO '<tmp>'"`. That's one read
    transaction: a consistent copy, compacted, taken while the daemon writes, since WAL readers
    don't block the writer.
  - It runs `PRAGMA integrity_check` on the copy, which must answer `ok`, then fsyncs it and
    renames it to `backups/director-<UTC time>.db`.
- **What's kept:**
  - the last 48 hourly snapshots, plus the first of each day for 14 days;
  - snapshots named `pre-upgrade-*` until a later upgrade succeeds.

  That's at most 62 snapshots: about 6 GB if the database ever reaches 100 MB, and under 100 MB
  in total at today's size.
- **Restoring.** `deploy/restore.sh <snapshot>`:
  1. stops the daemon;
  2. moves the current `director.db` and its `-wal` and `-shm` files aside (it never deletes
     them);
  3. copies the snapshot in;
  4. starts the daemon;
  5. waits up to 30 s for `/api/health` to answer 200.
- **What a loss costs.** At most an hour of data on the VM, or a day if the VM's disk is lost.
  Recovering takes a fresh VM, `install.sh`, `restore.sh` and the DNS record: about 15 minutes,
  an estimate. Step 7's item 8 timed the restore itself on the box: 1.2 s, with the daemon down
  for 0.17 s.

### Install and upgrade (E6)

`deploy/` holds:

- **`directord.service`:**
  - `User=director`, `StateDirectory=director` (`/var/lib/director`, mode 0700), and
    `EnvironmentFile=/etc/director/env` (mode 0640, root:director), which holds the keys.
  - `WorkingDirectory=/var/lib/director`, which has no `.env` in it.
  - Hardening: `NoNewPrivileges`, `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`,
    `PrivateDevices`, `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`,
    `SystemCallFilter=@system-service`.
  - Limits and restarts: `LimitNOFILE=65536` (each link and stream is a socket),
    `Restart=on-failure`, `TimeoutStopSec=15`.
  - With a public URL the server's own disk is off, so the hardening takes away nothing the
    daemon uses.
- **`director-backup.service` and `director-backup.timer`.**
- **`Caddyfile`:** the README's two lines plus the address.
- **`env.example`:** every variable from the README's table, with no values.
- **`install.sh`,** idempotent and run once as root: it makes the user and folders, installs
  Caddy (Debian's package, or Caddy's documented apt repository if trixie's is missing), and
  enables the units. It never writes keys.
- **`upgrade.sh <tarball>`:**
  1. Checks the SHA-256 sum.
  2. Unpacks the tarball to `/opt/director/releases/<version>-<commit>/`.
  3. Takes a `pre-upgrade` snapshot.
  4. Points `/opt/director/current` at the new release and restarts.
  5. Waits for `/api/health` to answer 200 for up to 30 s. If it doesn't, it stops the daemon,
     restores the `pre-upgrade` snapshot (the new build may have migrated the schema, which old
     builds refuse), points `current` back and starts again.
  6. Keeps the last three releases.
- **`pull-backup.ps1`:** TOWER's nightly copy (question 3).
- **The README's Hosting section** points to `deploy/` and replaces "stop, then copy" with the
  snapshot and restore steps.

**One constraint on how this gets run:** in this environment I can copy files to a server over
`scp` but can't run commands that change it. So on deploy day you run the scripts as root
(`sudo bash install.sh`, and so on), and I read the results.

## Interfaces

```rust
// main.rs
/// Resolves on Ctrl+C, or on SIGTERM on Unix (what systemd and Docker send to stop a service).
async fn shutdown_signal();

// chat.rs
impl Chat {
    /// Refuses new turns (503), stops every running turn as `stop` does and waits up to
    /// `SHUTDOWN_GRACE` in total, then ends every event stream: a chat's after its last `state`,
    /// the list's at once. Runs before the server waits for its connections, which it lets end.
    pub async fn shutdown(&self);
}

// db.rs
impl Db {
    /// How long calls waited for the connection since the last `take_waits`, and resets the count.
    pub fn take_waits(&self) -> Waits;
}
/// Counts per fixed bucket; `percentile(0.99)` is the upper bound of the bucket it falls in.
pub struct Waits { /* [u64; 13] */ }
```

- **HTTP:**
  - `GET /api/health` gains a 503: its `Health` body and TS binding are unchanged.
  - No new routes. No schema change and no migration.
- **Config:** none. The unit's environment file holds the variables the README already lists.
- **Files:** `deploy/*` and `scripts/release-linux.ps1`, all new.

## Tests

- **Stopping (E1, E2):** an in-crate test that serves the real router on a TCP listener, with the
  fake model. It holds a running turn, its chat's event stream and the chat list's stream open,
  then triggers shutdown. The server must return within `SHUTDOWN_GRACE` plus 2 s; the turn is
  stored as stopped by shutdown, and a send during shutdown gets 503.
  - This test is written first and must fail (time out) on today's code. That reproduces E1
    before it's fixed. If it doesn't fail, E1 is wrong, and I'll say so and drop that half of the
    step.
  - SIGTERM itself is checked in step 5's container run, since a unit test can't signal its own
    process safely.
- **Health:**
  - 200 with the version;
  - 503 while another call holds the connection past the 1 s deadline (a test that takes about
    1 s);
  - 200 again once the connection is released.
- **Logs:**
  - A request to `/api/sessions/7?x=secret` logs `route=/api/sessions/{id}` and its status, and
    neither `7` nor `secret`. This is checked by capturing the log in the test.
  - The `load` line's percentiles are tested on the bucket arithmetic: empty, one call, all in
    the top bucket, and the 99th exactly on a bucket edge.
- **Mutation checks,** as in the earlier phases: each of these must fail a test:
  - the stream end removed;
  - the 503 during shutdown removed;
  - the health deadline removed;
  - the raw path logged instead of the pattern;
  - an off-by-one in the percentile arithmetic.
- **The kit, in a `debian:trixie` container (free):**
  - Build the tarball and install it there.
  - `systemd-analyze verify` passes on the three units, and `systemd-analyze security
    directord.service` shows its exposure score. A container can't run systemd itself, so the
    units first run for real on the VM.
  - Start `directord` by hand as `director`, with the unit's environment: `/api/health` answers
    200.
  - `kill -TERM` makes it exit 0 within 7 s, with its shutdown logged.
  - `backup.sh` makes a snapshot that passes `integrity_check`. `restore.sh` puts it into a fresh
    data folder, and the daemon starts on it with the same number of accounts and chats.
  - `upgrade.sh` on a deliberately broken build (one that exits at once) rolls back to the
    previous one.
- **The ceiling (free, on this PC):**
  - A release build with phase B's harness (`run-load.ps1`, `load-test.mjs` and
    `add-load-teams.mjs` in the scratchpad), at 16, 64 and 256 turns at once. That's 4 per team,
    so up to 64 teams written into the QA database.
  - Recorded at each level: the p50 and p99 of the read sample, the `load` line's database wait
    p99, memory, CPU, and any errors.
  - The ceiling is the first level whose p99 passes 20 ms, or the first error. Step 7 repeats it
    on the VM.

## Steps

Each step leaves `pnpm check` green. Steps 1 to 3 change behavior, 4 and 5 add tooling and
documentation, 6 measures, and 7 is deploy day.

1. **Stopping cleanly.** The test first, failing on today's code; then the fix (E1, E2). Committed
   as one behavior change, with the test.
2. **Health checks the database** (E3).
3. **Request logs and the `load` line,** with the database-wait histogram (E4).
4. **The Linux release build:** `scripts/release-linux.ps1`. Checked by building the tarball,
   starting `directord` from it in a `debian:trixie` container, and asking `/api/health`.
5. **The deploy kit and the README** (E5, E6). Checked by the container run above.
6. **The ceiling on this PC** (E7), with its numbers recorded here.
7. **Deploy day.** Every item needs your approval at the time:
   - the VM, the DNS record and Tailscale on the VM;
   - `install.sh`, `env` and the first start;
   - moving TOWER's data (question 2);
   - TOWER joining as a machine;
   - the timer's first snapshots, and the first nightly pull;
   - a restore drill on the VM, timed;
   - the ceiling again on the VM (a QA daemon on 127.0.0.1:7787, with the fake model and the load
     script on TOWER over Tailscale);
   - the first invite.

## Risks, rollback, observable changes

- **One VM is a single point of failure.** Hourly snapshots, a nightly copy off the VM and a
  restore that has been timed bound the loss at an hour, or a day. There's no failover.
- **Upgrades are one-way on the schema.** `upgrade.sh` snapshots first and restores on a failed
  start. If a bad build starts healthy but misbehaves, rolling back means `restore.sh` with the
  `pre-upgrade` snapshot, which loses what was written since.
- **`secret.key`** is the one secret that makes snapshots sensitive. It's kept apart, and the
  install never copies it into `backups/`.
- **Certificates.** Caddy needs port 80 open and a DNS-only record. A proxied record fails the
  certificate request, as it did on the netcup box.
- **Money.** The VM, if you pick it, costs about €4 to €6 a month. Nothing else here costs money.
- **What changes for users:**
  - stopping no longer hangs, and SIGTERM stops the daemon cleanly;
  - a send during shutdown gets 503;
  - `/api/health` can answer 503;
  - one `info` log line per request, plus a `load` line a minute;
  - new `deploy/` and `scripts/` files;
  - the README's Hosting and backup text;
  - no schema, route or binding changes.
- **Rollback:** steps 1 to 5 are each one `git revert`. Undoing step 7 means stopping the VM,
  and TOWER's data stays on TOWER until you approve moving it.

## Not in this phase

- CI builds and deploys.
- A Docker image.
- More than one VM, failover, Litestream.
- A Prometheus endpoint, unless you pick it (question 4).
- Uptime alerts from outside: they need an account somewhere, so they're for you to choose.
  `/api/health` is ready for them.
- `directord` as a Windows service (`director-machine install` already covers machines).
- The polish run, which comes after this phase.
