# Machine downloads

Status: **approved 2026-11-17 with every pick** ("Approve with picks"), and **built the same
day**: steps 1–4 are `ba5b5de`, `382d027`, `be615c5` and `270e0f8`, and step 5 is the commit
that adds this line. The end-to-end check passed. Pushed and deployed 2026-11-17 with your
go-ahead (`4159b97`, live as `director-0.1.0-4159b97a44`; see "Deploy" under Progress). Parent:
`plans/polish-run.md`, open question 1 ("Serving downloads gets a plan of its own"). The two
build spikes below ran in scratch folders and changed nothing in the repo.

## Progress

- **Step 1 `ba5b5de`: the server.** Built as planned, with two changes from the interfaces:
  - `Machines::with_downloads(dir)`, a builder like `with_link_times`, instead of a third argument
    to `new`, which has thirteen callers.
  - The handler takes the target as `Result<Path<DownloadTarget>, PathRejection>`, so it checks
    the login or code first and only then turns an unknown name into a 404. That way a caller
    without a login can't learn which names exist.

  Other notes:
  - The startup line logs the offered files: `offered=[]` in a dev build.
  - `is_download` matches one path segment after the prefix, so the route stays the only public
    path under it.
  - The tests became three. Every request in a test without a public URL is this computer's, so
    sign-up plus more than nine downloads met the public limit (a 429). Each test now stays
    under it, and says so.
  - One existing test's expected machine list gained `"downloads": []`, the agreed field.
  - Revert checks: 8 mutants (`scratchpad/mutants-downloads.ps1`), all caught by the test meant
    for each, with both files restored byte for byte:
    - the route removed;
    - no code check;
    - a code that never downloads;
    - expiry ignored;
    - files offered without existing;
    - an inline, unnamed download;
    - not in `is_public`;
    - not in `is_limited`.
  - `pnpm check`'s parts all passed: fmt, clippy `-D warnings`, 701 `directord` tests, 91
    `director-machine` tests, then typecheck, the five web checks and the build. The web parts also
    ran on this commit alone, with step 2's files stashed.
- **Step 2 `382d027`: the web.** As planned. The For menu lists the builds in the links' order
  (the guess first). Checked in the browser on a QA daemon with fake builds:
  - Windows first;
  - each link answers 200 `application/octet-stream` with its attachment name and the file's
    bytes (fetched in the page, so nothing was saved to disk);
  - the Windows, Linux and "Already installed" blocks, as `check:downloads` pins them;
  - a daemon with no `downloads/` shows today's text and single line.
- **Step 3 `be615c5`: the static Linux build.**
  - The release from this commit (`director-0.1.0-be615c51e3`, 15.1 MB) holds
    `downloads/director-machine-linux-x86_64` (13.9 MB) and no top-level `director-machine`.
  - musl-tools 1.2.5-3.1~deb13u1. The musl build took 65 s from clean in the release volume.
  - The NEEDED check, run on the old glibc build, refuses it and lists its four libraries.
- **Step 4 `270e0f8`: the Windows build.**
  - Rust 1.98.1 was installed here with `--profile minimal`. rustup updated itself as it did so
    (1.29.1 → 1.29.3) and couldn't relink `cargo-miri.exe`, which keeps its older copy; cargo,
    rustc and rustup all work.
  - The script also checks that the image's `rustc -V` matches `$toolchain`, so a new image
    digest can't silently split the compilers.
  - It passes the flag through `--config`, not an environment variable, so nothing leaks into the
    shell that runs it.
  - The first Windows build took 4 min 08 s from clean.
  - The `VCRUNTIME140` check refuses this PC's old dynamic build (`target/release`) and passes the
    new one, which runs.
- **Step 5: the end-to-end check, on the release from `270e0f8`.**
  1. **The release.** `director-0.1.0-270e0f81af` is 19.07 MB (the plan said about 19), with
     `downloads/director-machine-linux-x86_64` (13,934,752 bytes) and
     `downloads/director-machine-windows-x86_64.exe` (9,672,192 bytes).
  2. **Linux** (`scratchpad/e2e-downloads-linux.ps1`):
     - The release's `directord` ran in the release image and listed both downloads.
     - The page's curl line, run with a join code, fetched a file whose sha256 matches the
       release's.
     - `debian:bullseye-slim` (glibc 2.31) and `alpine:3` (musl) each joined with their own code
       and ran. Both showed online, and each listed its own `/tmp/w` (`hello-bullseye`,
       `hello-alpine`) through the link.
     - **Found:** `debian:bullseye-slim` has no CA certificates, and without any the program can't
       start its HTTP client ("starting the HTTP client: builder error"). The old glibc build
       fails the same way on `debian:trixie`, which has none either, so this isn't new. A real
       Debian install has `ca-certificates`. The image's archive no longer serves that package
       (404), so Alpine's bundle went in at Debian's path. The README now names the package.
  3. **TLS and DNS:** `join https://example.com …` got example.com's `405 Method Not Allowed`, on
     Alpine and on bullseye with the bundle.
  4. **Windows, through the page:**
     - The QA daemon had the release's own builds in `downloads/`.
     - The links fetched both at their exact sizes. Get join command showed the Windows lines,
       with Windows picked.
     - Run here in PowerShell (`scratchpad/e2e-win-join.ps1`, with `DIRECTOR_MACHINE_CONFIG` in
       scratch so this PC's own `machine.json` was untouched, as its unchanged 15 November time
       shows):
       - `curl.exe` fetched 9,672,192 bytes;
       - the join made machine 1, and `run` linked it;
       - Settings → Machines showed `e2e-windows` online, and its shared folder listed
         `hello-windows` through the link.
  5. **No downloads:** checked in step 2, on the same `directord` build.
- **Deploy, 2026-11-17 08:11 UTC, with your go-ahead:** `4159b97` to director.subash.us as
  `director-0.1.0-4159b97a44` (19.07 MB), by `release-linux.ps1` and `upgrade.sh`, as for `eb9edaa`.
  - **Before:** the box was quiet (no turns or streams, load 0.15, one machine linked). Neither
    `deploy/` nor the schema changed since `eb9edaa`. The box's units match the kit except the
    bridge socket's address, which `install.sh` set. The tarball holds both downloads at the
    sizes above.
  - **The run:** the sum checked on the box. `upgrade.sh` took `pre-upgrade-20261117T081108Z.db`,
    switched and passed its health check in 1.7 s. The old daemon stopped at 08:11:08.582 and the
    new one listened at 08.709; machine 3 relinked at 10.081. The script pruned the oldest release
    (`a0737b2450`) and the previous pre-upgrade snapshot.
  - **After:**
    - the startup line offers `director-machine-linux-x86_64` and
      `director-machine-windows-x86_64.exe` from the release's own `downloads/`;
    - schema 39 and `quick_check` ok, on both the snapshot and the live database;
    - 0 restarts and 0 warnings or errors;
    - from TOWER, all 81 tries of the public `/api/health` answered 200, one every 0.5 s across
      the restart;
    - without a login, GET and HEAD on both targets, and GET with a made-up code, answer 401 "sign
      in first, or send a live join code";
    - the live site serves this build's `shell-main-TO9bQ7X6.js`, which has "Already installed";
    - the other sites answered 200, 307 or 404 at their roots, as at the last deploy.
  - **Rollback:** point `current` back at `director-0.1.0-eb9edaaa01` and restart `directord`.
    No migration ran, so the snapshot isn't needed for it.

### Not verified

- SmartScreen and Smart App Control on a fresh Windows. This PC built the exe, and it ran here
  from a terminal.
- Ubuntu 22.04 and RHEL 9 by name. Bullseye's glibc 2.31 is older than either, and the build
  links no glibc anyway.
- The README's mDNS note is from musl's documented resolver, not a test.
- A signed-in download, or one with a live code, on the live site: it needs your sign-in, and a
  code is a row in the live database. The same code passed the end-to-end check above.

### Follow-ups found while building

- "starting the HTTP client: builder error" should say the computer has no CA certificates.
- README's Check section lists only some of the web checks: `check:visibility`, `check:picker`,
  `check:folders`, `check:api` and now `check:downloads` aren't named.
- `release-linux.ps1`'s check of the image's Rust version passes when Docker isn't running:
  `docker run` prints nothing, and `$null -notlike "rustc 1.98.1 *"` is false. Found at deploy,
  when Docker Desktop was stopped; the Linux build then failed on Docker, so no release came out
  wrong, but the Windows build ran first for nothing. Fixed 2026-11-17: the script now stops on
  `docker run`'s exit code ("docker couldn't run the Rust image: is Docker running?"). Checked on
  the script's own lines: they passed with Docker stopped before the fix and threw after it, and
  with a stand-in `docker` they passed on 1.98.1 and threw on another version. Not yet run with
  the real Docker: Docker Desktop crashed starting, on stale sockets in `%LOCALAPPDATA%\Docker\run`.

## Goal

Someone with an account on a hosted Director can add their own Windows or Linux computer from
Settings → Machines alone. They download `director-machine` from the server, or copy one block
that downloads it and joins, then run it. The program is the server's own build, so it matches
the server's version, and it starts on that computer with nothing else installed.

Done when the end-to-end check below passes in two places:
- on this PC (Windows), through the page;
- on Debian 11 and Alpine (Linux, in containers).

Each run ends with the machine online and a folder listed through it.

## What holds today (measured 2026-11-17)

- Every release tarball has `director-machine` for Linux x86_64. The box doesn't use it.
- **That build needs glibc 2.39.**
  - `objdump -T` on the `eb9edaaa01` build lists `GLIBC_2.38` and `GLIBC_2.39`.
  - On `debian:bullseye-slim` (2.31) and `debian:bookworm-slim` (2.36) it exits with
    "version `GLIBC_2.3x' not found".
  - It runs on Debian 13, Ubuntu 24.04 and Fedora 40 or later. It doesn't run on Debian 12,
    Ubuntu 22.04 or RHEL 9.
  - Served as it is, it would fail for many Linux users.
- **The Windows build needs `VCRUNTIME140.dll`,** the Visual C++ runtime. A fresh Windows doesn't
  have it, and this PC's `target/release/director-machine.exe` names it. Windows builds come only
  from source.
- macOS builds come only from source. Nothing here can build one (open question 1).
- The page says "Get `director-machine` from whoever runs this server", and its join command
  assumes the program is on the PATH.
- On a server with a public URL, a join code needs a passkey on the account. A code works once,
  for 10 minutes.

### The spikes (scratch only)

- **Static Linux build.** The setup:
  - the release image (`rust:1.98-trixie` at its pinned digest, rustc 1.98.1);
  - `musl-tools` 1.2.5-3.1~deb13u1 from apt;
  - `rustup target add x86_64-unknown-linux-musl`.

  `cargo build --release --locked -p director-machine --target x86_64-unknown-linux-musl` took
  59 s from clean. The result:
  - 13.9 MB; `file` says "static-pie linked", and `objdump -p` lists no NEEDED entries.
  - It printed its usage on `debian:bullseye-slim` (glibc 2.31) and `alpine:3` (musl).
  - Its one C dependency, `aws-lc-sys` 0.47 (rustls's crypto), built for musl with no changes.
- **Windows without the runtime DLL.** Built with
  `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS=-C target-feature=+crt-static` and
  `--target x86_64-pc-windows-msvc`, 96 s from clean.
  - 9.7 MB. The exe no longer names `VCRUNTIME140`, and it runs here.
  - It still uses the Universal C Runtime, which is part of Windows 10 and 11.

## Options and picks

### 1. The Linux build

- **Pick: static (musl),** built in the release image as above. It becomes the only Linux
  `director-machine` in the release and runs on any x86_64 Linux.
  - musl's slower memory allocator doesn't matter for what this program does: file tools, a
    shell, forwarding model calls.
- *Else:* build in an older Debian image.
  - Bookworm (glibc 2.36) still misses Ubuntu 22.04.
  - Bullseye (2.31) misses RHEL 8, and I haven't checked that a `1.98-bullseye` image exists.
- *Else:* serve the 2.39 build as it is, and say it needs "Debian 13, Ubuntu 24.04 or newer".

### 2. The Windows build

- **Pick: `release-linux.ps1` builds it on this PC,** before the Docker step. Releases already
  run here. The build uses:
  - the static C runtime;
  - `--locked`;
  - the image's toolchain, 1.98.1, through `cargo +1.98.1` (this PC's default is 1.98.0).
- *Else:* cross-build `x86_64-pc-windows-gnu` in the container with MinGW. That's a different
  toolchain and ABI from the Windows build tested today.
- *Else:* `cargo-xwin` in the container. It's a new tool, and it downloads Microsoft's SDK under
  Microsoft's license.

### 3. Who can download

- **Pick: a signed-in account, or a live join code.**
  - The browser link works with the login cookie.
  - A computer without a browser (a server over SSH) runs the curl line the page shows. It sends
    the code as `Authorization: Bearer <code>`, and the download doesn't use the code up.
  - The join needs that code anyway. On a public server the code takes a passkey, and it works
    for 10 minutes. So the program goes only to someone who could add a machine.
  - Downloads count toward the public limit of 10 a minute per address. That also caps what one
    address can pull, at about 140 MB a minute.
- *Else:* sign-in only. A computer without a browser gets the file copied over (`scp`).
- *Else:* public, with no login. curl works without a code. But anyone could then get the program
  (built from a private repo) and learn the server's version, and only the limit caps the
  traffic.

### 4. Where the server finds the files

- **Pick: a `downloads/` folder beside the running `directord`,** found through
  `std::env::current_exe()`. On Linux that path is the release folder itself,
  `/opt/director/releases/<name>/`.
  - No unit or env change, so `upgrade.sh` deploys it as it is.
  - What the server offers always matches the running daemon's release.
  - A dev build has no such folder, so it offers nothing and the page reads as today.
- *Else:* a `DIRECTOR_DOWNLOADS_DIR` variable, set in `directord.service`. That's explicit, like
  `DIRECTOR_WEB_DIR`. But the unit would change, and `upgrade.sh` never installs units, so the
  shared box would need one more step by hand.
- *Not Caddy's `file_server`.* The Caddy in front is starterdough's. It runs in a container that
  can't see `/opt/director`, and it can't check a login.

### 5. The page

- **Pick, when the server offers downloads.** Under Add a machine:
  - a link for each build ("Windows", "Linux"), with the one matching the browser first;
  - after Get join command, a **For** menu to pick what the command block shows: each build, or
    "Already installed". It starts at the browser's OS.
  - The block is two lines with one Copy. For Windows (PowerShell or cmd; `curl.exe` has come
    with Windows 10 since 1803):

    ```
    curl.exe -fLo director-machine.exe -H "Authorization: Bearer <code>" <origin>/api/machines/download/windows-x86_64
    .\director-machine.exe join <origin> <code>
    ```

    For Linux:

    ```
    curl -fLo director-machine -H "Authorization: Bearer <code>" <origin>/api/machines/download/linux-x86_64 && chmod +x director-machine
    ./director-machine join <origin> <code>
    ```

  - "Already installed" shows today's single line, `director-machine join <origin> <code>`.
  - macOS isn't offered. A Mac picks "Already installed".
- **Pick, when it offers none** (a dev build, or an older release): the section stays as today.
- *Else:* links only, with no command lines. A server reached over SSH then needs `scp`.

## Interfaces

In `crates/directord/src/machines.rs`, where the join codes' table already is:

```rust
/// A `director-machine` build this server offers: a file in the `downloads/` folder beside the
/// running `directord`, found once at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub enum DownloadTarget {
    /// `downloads/director-machine-linux-x86_64`, downloaded as `director-machine`.
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    /// `downloads/director-machine-windows-x86_64.exe`, downloaded as `director-machine.exe`.
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
}

pub struct MachineList {
    pub this_computer: bool,
    pub machines: Vec<Machine>,
    /// The builds this server offers, Linux then Windows; empty when it has none.
    pub downloads: Vec<DownloadTarget>,
}

impl Machines {
    /// `downloads`: the folder to offer builds from, or `None` to offer none. main.rs passes the
    /// `downloads` folder beside `current_exe()`.
    pub fn new(db: Db, this_computer: Option<Arc<Path>>, downloads: Option<&Path>) -> Self;
}
```

The route, `GET /api/machines/download/{target}` (HEAD too):
- **Who may call it:** a signed-in account, or, with no login, `Authorization: Bearer <join code>`
  for a code that's neither used nor expired. The code stays usable.
- **200:** the file, streamed by `tower_http`'s `ServeFile` (as the web UI's files already are).
  Headers:
  - `Content-Type: application/octet-stream`;
  - `Content-Disposition: attachment; filename="director-machine.exe"` (or `director-machine`);
  - `Cache-Control: no-store`, like every API answer.
- **404** "no such download": any target this server doesn't offer, unknown names included. The
  target only picks from a fixed list, so no part of it ever reaches a path.
- **401** "sign in first, or send a live join code".
- In `http.rs`, both `is_public` and `is_limited` list the route, for GET and HEAD.

Web:
- `apps/web/app/machine-downloads.ts`, pure functions:
  - `guessTarget(userAgent, offered): DownloadTarget | null`;
  - `joinLines(target: DownloadTarget | null, origin, code): string`.
- `check:downloads` (`scripts/check-machine-downloads.mjs`, like `check:picker`) checks:
  - the lines for each choice, and their quoting;
  - the browser guesses: Windows, Linux, Android (not Linux), macOS, an iPhone.

The release:
- The tarball becomes `<name>/{directord, web/, deploy/, downloads/}`. `downloads/` holds
  `director-machine-linux-x86_64` (static) and `director-machine-windows-x86_64.exe`.
- The top-level glibc `director-machine` goes. Nothing in `deploy/` or the docs uses it.
- Two checks that fail if static linking is ever dropped:
  - `release-linux.ps1` refuses a Windows exe that names `VCRUNTIME140.dll`;
  - `release-linux.sh` refuses a Linux build with any NEEDED entry.

## Tests and the end-to-end check

Daemon tests go in `http.rs`, beside the join tests. Each uses a temp `downloads/` folder holding
both files.
1. Signed in: each target answers 200 with the file's bytes, the content type and the download
   name.
2. A target that isn't offered (its file missing from the folder), an unknown name and `..%2F`
   all answer 404.
3. Neither a login nor a code: 401. A wrong, expired or used code: 401.
4. A live code: 200. Then a join with the same code still works, and after that the code gets
   401.
5. `GET /api/machines` lists `downloads` as offered, in order. A daemon with no folder lists `[]`.
6. The route counts toward the public limit: it joins the list in the existing limit test.

Each fails with its piece reverted:
- without the route, tests 1 and 4 fail;
- without the code check, test 3 lets anyone in, or test 4 gets 401;
- without the limit entry, test 6 fails.

Web: `check:downloads`, as above. `pnpm check` stays green.

**End-to-end.** Free. It runs after `release-linux.ps1` builds a release from the branch.
1. **The release.** `downloads/` holds both files, and the release scripts' two link checks
   passed.
2. **Linux, on older distros.**
   - Container A (`rust:1.98-trixie`, which has curl) runs the release's `directord` on
     127.0.0.1:7787 with a fresh data directory.
   - A script signs up, makes a join code, and downloads `linux-x86_64` with curl and the code.
   - Containers B, `debian:bullseye-slim` (glibc 2.31) and `alpine:3`, share A's network
     (`--network container:A`), so 127.0.0.1 is the same computer for both.
   - Each B runs the downloaded file: `join http://127.0.0.1:7787 <code> --share /tmp/w
     --no-lock`, then `run`.
   - A sees each machine online and lists `/tmp/w` through it.
3. **TLS on the static build.** In Alpine, `director-machine join https://example.com
   <a code-shaped string>` should fail with example.com's HTTP answer, not a certificate or DNS
   error. That's one request to example.com; everything else stays on this PC.
4. **Windows, through the page.**
   - A QA `directord.exe` built from the same commit runs from a scratch folder with the
     release's `downloads/` beside it, on 127.0.0.1:7787, with a fresh data directory.
   - In the browser pane, sign up and open Settings → Machines. The links show, Windows first.
     The Windows link downloads the file, and its size matches.
   - Get join command shows the Windows lines. Run here in PowerShell, they download the program
     and join, sharing a scratch folder with `--no-lock`. Then `run` brings the machine online on
     the page (screenshot).
   - "Already installed" shows today's single line.
5. **No downloads.** The same `directord.exe`, started from `target/release` with no folder
   beside it, shows today's text.

No paid calls.

## Steps

Each step is one commit, and each leaves `pnpm check` green.

1. **Server.**
   - `DownloadTarget`, and the folder found at startup. It's logged as "offering machine
     downloads: linux-x86_64, windows-x86_64", or as offering none.
   - The route, its entries in `is_public` and `is_limited`, and `MachineList.downloads` with its
     binding.
   - Tests 1–6. README: the route, under Machines.
2. **Web.** `machine-downloads.ts`, `check:downloads`, and the Add a machine section. Checked in
   the browser on a QA daemon with fake files in `downloads/`.
3. **Release, Linux.** `release-linux.sh`:
   - builds `director-machine` static in the container, with musl-tools from apt and the musl
     target from rustup;
   - packs it into `downloads/`;
   - refuses NEEDED entries;
   - stops building the glibc one.

   README: what the release holds.
4. **Release, Windows.** `release-linux.ps1`:
   - builds the exe with `cargo +1.98.1` and the static runtime, in its own
     `target/release-windows`;
   - refuses `VCRUNTIME140`;
   - mounts the exe for the packing.

   README: the PC that builds releases now needs Rust 1.98.1, installed once with
   `rustup toolchain install 1.98.1 --profile minimal`.
5. **The end-to-end check.** Then the README's Machines section gets:
   - where to get the program, and what it runs on;
   - that the exe is unsigned;
   - the trust note from Risks.

   The results go under Progress here.

Deploying needs its own go-ahead, as always. It's `upgrade.sh` alone, since no unit changes and
there's no migration.

## Risks, rollback and what you'll see

- **The server now hands out the program.**
  - A machine whose program came from the server trusts the server for that program.
  - The lock promises that "a compromised server can't open it". That then holds only for
    machines whose program came from elsewhere: built from source, or the operator's own copy.
  - The README's lock section will say so.
  - The fix is signing the builds with a key kept off the server. That's a follow-up.
- **The exe isn't signed.**
  - A browser download carries Windows' download mark, so starting it from Explorer brings up
    SmartScreen ("More info → Run anyway").
  - Smart App Control, where it's on (fresh Windows 11 installs), may block it outright.
  - Antivirus false positives on unsigned Rust programs happen.
  - The end-to-end check runs only on this PC, where none of that is likely to show. Signing
    costs money, so that follow-up is yours to decide.
- **The static Linux build resolves names itself.** musl reads `/etc/resolv.conf` directly, with
  no glibc NSS modules. So mDNS `.local` names don't resolve, and a home folder that only an
  LDAP lookup knows is found only through `$HOME`. Ordinary DNS and Tailscale names work.
  End-to-end step 3 checks ordinary DNS.
- **Releases get longer and bigger.**
  - **Time:** about 1.5 min more for the first Windows build, and about 1 min for the first musl
    one. Later builds are incremental. apt and rustup run in the container on every release: two
    downloads, under a minute.
  - **Size:** the tarball goes from 15.1 MB to about 19 MB. The exe adds 3.9 MB compressed, and
    the static Linux build is about the size of the one it replaces.
  - **On the box:** each kept release grows by about 9 MB, so the 3 releases add about 27 MB.
  - **Where releases build:** still this PC, which now also needs Rust 1.98.1.
- **Downloads share the public limit with sign-ins,** per address: 10 a minute. Someone who
  downloads a few times and then signs in from the same address can hit a 429. A download is 10
  to 14 MB.
- **Rollback:** point `current` at the previous release and restart. There's no migration and no
  unit change, and the page falls back to today's text.
- **What you'll see:**
  - Settings → Machines links the downloads and shows the download-and-join lines.
  - The tarball's `director-machine` moves into `downloads/` and becomes static.
  - `GET /api/machines` gains `downloads`.
  - The startup log gains one line.

## Open questions (my pick first)

1. **macOS?** Nothing here can build it.
   - *Pick:* not in this plan. A Mac builds from source and uses "Already installed".
   - *Else:* a GitHub Actions macOS job. That's a CI change, and minutes are billed on a private
     repo. An unsigned build should run when downloaded with curl; a browser download needs
     right-click → Open.
   - *Else:* if you have a Mac, you build there and the release takes the file.
2. **Linux on ARM (Raspberry Pi, ARM servers)?** *Pick:* later. It needs a cross C compiler for
   `aws-lc-sys` in the container.
3. **Sign the Windows exe?** *Pick:* not for now; a certificate costs money.

## Not in this plan

- Telling a machine its program is older than the server's (the link's hello would need a
  version), and updating itself.
- `director-machine install` on Windows (the README's "not yet").
- Stripping symbols to shrink the files. That's `strip = "symbols"` in the release profile, which
  changes `directord` too.
