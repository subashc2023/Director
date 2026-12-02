# Hosting

The daemon serves plain HTTP on loopback only. To reach it from other computers, put a proxy that
terminates TLS in front of it on the same server, and give the daemon the address the proxy serves:

```bash
DIRECTOR_PUBLIC_URL=https://director.example.com
```

It must be `https://`, with nothing after the host and port. With it set:

- **Host and origin checks** accept that address as well as loopback. They are what stop other
  sites, and DNS rebinding, from using the API.
- **Login cookies** are `Secure`, so browsers send them over HTTPS only, and `__Host-`
  prefixed, so no other subdomain can set one. A server first deployed with the prefix (after
  2026-11-30) signs everyone out once.
- **Every response says `Strict-Transport-Security: max-age=31536000`**, so a browser that has
  reached the server once goes to it over HTTPS only, for a year. Not `includeSubDomains`: the
  names beside it are yours, not Director's.
- **"This computer" is off.** The server never offers its own disk, not even to the first account.
  Chats work on machines, which can include the server itself running `director-machine`.

**Make the owner account first.** The first account made becomes the owner and uses the deployment's
own keys. So create it before the proxy is running, for example over an SSH tunnel (`ssh -L
7777:127.0.0.1:7777 <server>`, then http://127.0.0.1:7777). After that, sign in at the public
address.

**Caddy** gets and renews the certificate itself. It passes the browser's `Host` header on, which
the daemon checks, streams replies as they arrive, and passes machines' links (WebSockets) on by
itself:

```
director.example.com {
	reverse_proxy 127.0.0.1:7777
}
```

**nginx** passes a WebSocket on only when told to, and passes the client's own
`X-Forwarded-For` on unless told otherwise, so set it in each location. Machines' links get a
location of their own:

```
location / {
	proxy_pass http://127.0.0.1:7777;
	proxy_set_header Host $host;
	proxy_set_header X-Forwarded-For $remote_addr;
}

location /api/machine/link {
	proxy_pass http://127.0.0.1:7777;
	proxy_set_header Host $host;
	proxy_set_header X-Forwarded-For $remote_addr;
	proxy_http_version 1.1;
	proxy_set_header Upgrade $http_upgrade;
	proxy_set_header Connection "upgrade";
}
```

**Tailscale** reaches the daemon from your own devices only, with no public exposure:

```bash
tailscale serve --bg http://127.0.0.1:7777
```

This serves it at `https://<machine>.<tailnet>.ts.net`, once HTTPS certificates are turned on for
the tailnet. Set `DIRECTOR_PUBLIC_URL` to that address.

The join command (Settings → Machines) and invite links use the address the page was opened at,
so make them from the public one.

On a phone, open the public address and use Add to Home Screen (or Install): Director then opens
in a window of its own, with its icon.

**Limits on public requests.** Sign-up, sign-in (both steps, and asking another device to
approve), an emailed sign-in link, reset links, invite links, machine joins and downloads of
`director-machine` share a limit of 10 a minute per client address (then a 429). Failed sign-ins
are limited per email too.
- **The client's address,** behind a proxy, is the last `X-Forwarded-For` entry, which Caddy and
  `tailscale serve` set to the client's, as the nginx lines above do. A proxy that passes the
  client's own header on instead lets each client say what its address is, so it can take a new
  limit with every request: the daemon can't tell the two apart.
- **Without `DIRECTOR_PUBLIC_URL`,** every request counts as this computer's.
- **With `DIRECTOR_SIGNUP=open`,** accounts are limited only by that, and emails aren't verified.

For an uptime check, `GET /api/health` needs no login. It answers 200 with the version once the
database answers a query, and 503 when it doesn't within 1 s.

The daemon logs a `request` line for each request, with its method, its route's pattern
(`/api/sessions/{id}`, never the path itself, which can hold ids and folder paths), its status and
how long it took; the web UI's files log as `web`. Once a minute it logs a `load` line:
- turns running and waiting for a slot, open event streams and linked machines;
- requests that minute by status class;
- calls to the database's writer that minute, with the p50 and p99 of their waits for it
  (`db_calls`, `db_wait_p50_ms`, `db_wait_p99_ms`);
- reads on its read connections that minute, with the same for theirs (`db_read_calls`,
  `db_read_wait_p50_ms`, `db_read_wait_p99_ms`).

Each wait is its bucket's upper bound in milliseconds. Which reads use which connection is in
[architecture/database.md](architecture/database.md).

To back up by hand, while the daemon runs:

```bash
sqlite3 data/director.db "VACUUM INTO 'director-backup.db'"
```

That's one consistent copy of the database. Then copy `data/files`, the files attached to chats:
each is stored once under its hash and never changes, so a copy taken after the snapshot holds every
file it names. Keep `secret.key` as well, stored apart from the copies (see "Where a key comes from"
in the [README](../README.md)).

**Sizing the disk.** The database grows with what accounts keep:
- Each account's chats are held to `DIRECTOR_CHAT_STORAGE_MB` (2 GB by default).
- Each org's wiki is held to `DIRECTOR_WIKI_STORAGE_MB` (128 MB).
- An account owns at most 5 orgs besides its personal one.

So by default one account can make the server keep about 2.8 GB, except the server owner, whose
own chats and personal org aren't limited. Files attached to chats count toward the chats' limit,
though they're kept beside the database rather than in it. The wiki's search index counts toward
no limit, and adds about a third of the wikis' live text (85 MB for 240 MB). Size the disk for the
accounts you let in, plus room for the backups: copies of the database, and one more copy of each
file. The counts, with that index, track the database's size within a few percent. Deleting chats makes
room for new ones at once, but the file only shrinks with `VACUUM`.

## On a Linux server

`deploy/` holds what runs Director as a service on a Debian server, with Caddy in front.

1. **Build a release** with the Release workflow: `gh workflow run release.yml`, or Actions →
   Release → Run workflow. It builds the tip of `main`; `-f commit=<sha>` builds an earlier commit
   of `main`.
   - It refuses a commit whose CI run on `main` hasn't passed.
   - It builds the web UI and `directord`, and `director-machine` for Linux, Windows and Apple
     silicon Macs. The Linux builds run in the official Rust image that `scripts/release-image`
     pins by digest, which must have the Rust that `rust-toolchain.toml` names.
   - `director-machine` for Linux is static (musl), so it runs on any x86_64 Linux. The Windows
     build links in the C runtime, so it runs without the Visual C++ redistributable. The Mac
     build (`scripts/build-machine-macos.sh`) uses only the system's libraries. All three go in
     the release's `downloads/` folder, which the server hands out (see
     [machines.md](machines.md)).
   - When nothing the machine program's build reads has changed since the last published release,
     and that release has all three builds, it reuses them, so a deploy marks machines Out of
     date only when their program changed. The release notes say which release they came from.
   - Before the draft, `scripts/smoke-release.sh` runs the release in a plain Debian 13 container:
     the Linux `director-machine version` must name its own sum, and `directord` must answer
     `/api/health` within 30 s.
   - Its result is a draft GitHub release named `director-<version>-<commit>`, with
     `director-<version>-<commit>-linux-x86_64.tar.gz` and a `.sha256` beside it. Download both:
     `gh release download <name> -p '*linux-x86_64.tar.gz*'`.
   - **Without Actions,** `scripts/release-linux.ps1` builds the same tarball on a Windows computer
     with Docker, into `target/release-linux/`. It needs the Rust that `rust-toolchain.toml`
     names (run `rustup toolchain install` in the repo once), and refuses a checkout with changes
     or untracked files, since the name says which commit it is. Its release has no Mac build,
     since only a Mac can make one, so the server offers Macs nothing until the next CI release.
2. **Copy both files to the server and unpack the tarball.**
3. **Run `sudo bash director-…/deploy/install.sh director.example.com`** once. It:
   - installs sqlite3, curl and Caddy;
   - makes the `director` user and the `director-backup` group;
   - writes `/etc/director/env` (root:director, 0640) with `DIRECTOR_PUBLIC_URL`, and Caddy's site;
   - enables the units, among them `directord.socket`: systemd holds the daemon's address and
     passes it to the daemon, so connections that arrive during a restart wait for it instead of
     being refused.

   It writes no keys: add them to `/etc/director/env`, or save them in Settings later.

   **When another proxy already owns ports 80 and 443** in a container (another stack's Caddy,
   say), give install.sh the address that proxy can reach, such as the host's end of a Docker
   network the proxy is on:

   ```bash
   sudo bash director-…/deploy/install.sh director.example.com --behind-proxy 172.19.0.1:7777
   ```

   - **Caddy is left alone.** The daemon still listens on loopback only.
     `director-bridge.socket` listens at the given address and passes each connection on to the
     daemon unchanged.
   - **The firewall is yours.** If the server has one, let the proxy's container through to that
     address. With ufw: `ufw allow in on <the network's bridge> to 172.19.0.1 port 7777 proto tcp`.
   - **So is the proxy's config.** install.sh writes the site block to
     `/etc/director/director.caddy`. Add it to that proxy, then validate and reload it.
4. **Run `sudo bash director-…/deploy/upgrade.sh director-…-linux-x86_64.tar.gz`.** It installs
   the release in `/opt/director/releases/`, points `/opt/director/current` at it and starts the
   daemon.
   - The data is in `/var/lib/director`: `director.db`, `secret.key`, and `files`, the files
     attached to chats.
   - Logs go to `journalctl -u directord`.
   - Make the owner account over an SSH tunnel first, as above.

Every later release goes in with step 4, which does the following:

1. It checks the sum.
2. It takes a `pre-upgrade` snapshot.
3. It switches to the new release.
4. If `/api/health` doesn't answer within 30 s, it rolls back: the snapshot goes back in, since a
   newer build may have migrated the database, and the previous release starts again. The
   database it replaces, with links to the files, is kept in `replaced-<time>` in the data folder.

**Then publish it.** Once the new release answers, publish its draft:
`gh release edit <name> --draft=false`. That makes the tag on its commit, so the repo's Releases
page is the list of what the server has run, with notes listing the pull requests since the last
one. Delete a draft that's never deployed (`gh release delete <name>`). A release from
release-linux.ps1 has no draft: run the `gh release create` line it printed, from the checkout it
built.

It keeps the last three releases. Stopping sends SIGTERM: turns stop, then the daemon exits.
Requests that arrive during the restart wait, about 0.2 s, and are answered by the new daemon.

**Schema versions.** The daemon refuses a database a newer build has migrated, and one from before
its schema's baseline (version 67, [architecture/database.md](architecture/database.md#the-schema)).
director-0.1.0-7ef1364a16, the last release from before the baseline, made the same schema at 67,
so a rollback to it works as before. A database below 67 needs one run of that release first.

**Stopping it by hand** takes both units: `systemctl stop directord.socket directord`. With the
socket still open, the next connection starts the daemon again.

**A daemon that fails to start** 5 times in 30 s is left stopped, and its socket closes, so
requests get a 502 rather than waiting. Once the cause is fixed:
`systemctl reset-failed directord.socket directord && systemctl start directord`.

**A release from before `directord.socket`** binds the address itself, so it can't start while
systemd holds it, and upgrade.sh refuses one. To run one, undo the socket units first:
`systemctl disable --now directord.socket`, put that release's `deploy/directord.service` in
`/etc/systemd/system/`, then `systemctl daemon-reload`, and point `/opt/director/current` at it
and `systemctl restart directord`.

**Backups.**
- A timer takes a snapshot every hour (`deploy/backup.sh`), while the daemon runs, into
  `/var/backups/director`.
- It keeps the last 48 snapshots, plus the first of each day for 14 days. Each one passes
  SQLite's integrity check before it's kept.
- Files attached to chats (`/var/lib/director/files`) are copied once each into
  `/var/backups/director/files`, before the first snapshot that names them is kept. A file is
  removed from there once no kept snapshot names it.
- The `director-backup` group may read them. Add the account another computer copies them with to
  that group, then schedule `deploy/pull-backup.ps1` there, nightly and at logon. It keeps 30
  copies, and every file they name, in a `files` folder beside them: it never removes a file.
- Copy `secret.key` off the server once, yourself, and keep it apart from the snapshots. It never
  changes, and a snapshot's saved keys, and the key notifications are sent with, open only with it.
- `sudo bash /opt/director/current/deploy/restore.sh <snapshot>` puts a snapshot back. It moves
  the current database aside rather than deleting it, with links to the current files. It copies
  back the files the snapshot names from the `files` folder beside the snapshot, and refuses,
  before stopping anything, when one is in neither place. Connections are refused while it runs.
  To restore a pulled copy on a new server, copy the snapshot and its `files` folder there side
  by side, and put `secret.key` in `/var/lib/director` (the `director` user's, 0600) before
  restoring.

**Mail,** for approving a sign-in by email and for passkey notices. Use a mail service that
sends from your domain (Postmark, Resend, Amazon SES, Fastmail, or Gmail with an app password),
and set up the SPF and DKIM records it asks for, or the emails land in spam. Then add to
`/etc/director/env`:

```bash
DIRECTOR_SMTP_URL=smtps://user:password@smtp.example.com:465
DIRECTOR_MAIL_FROM="Director <director@example.com>"
```

`smtps://` is TLS from the start (port 465); a service on port 587 takes
`smtp://…:587?tls=required`. Quote the From line, as above, for the shell below; systemd reads
it either way. Mail needs `DIRECTOR_PUBLIC_URL`, which its links point to. Restart the daemon,
then check it with one message:

```bash
sudo -u director bash -c 'set -a; . /etc/director/env; cd /; /opt/director/current/directord mail-test you@example.com'
```

**Notifications** need nothing set up: the server makes its push key on first start and keeps it
in the database. It must reach the push services (Apple's, Google's, Mozilla's, Microsoft's)
over https. Emailed notifications use the mail settings above.

**Lost passkeys.** As root, from a folder the `director` user can read (it looks for a `.env`
there):

```bash
cd / && sudo -u director env DIRECTOR_DATA_DIR=/var/lib/director /opt/director/current/directord passkeys-off you@example.com
```
