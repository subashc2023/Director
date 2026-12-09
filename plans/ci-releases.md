# Releases built in CI

Status: approved 2026-11-25 with every pick as written; done 2026-11-26. Steps 1 to 7 reached
`main` in pull requests 5, 6 and 7, and director-0.1.0-021b1c3950 is deployed and published.
Three checks wait for later (Progress): the first reuse of machine builds, a Mac's download from
the server, and a run of release-linux.ps1 on the Windows PC.

The repo cleanup tagged each deploy, and its pick 4 left building releases in CI to a plan of its
own. This is that plan. Today a release needs the Windows PC. This plan moves the build to GitHub
Actions, so any computer with `gh` can make one. It also adds the Mac build that only a macOS
runner can make.

## Goal

1. GitHub Actions builds a release from a commit of `main` whose CI passed. The tarball has the
   same name and layout that release-linux.ps1 gives now.
2. It waits as a draft GitHub release until the deploy is healthy. Publishing it makes the tag, so
   tags still mark only what the server ran.
3. A deploy marks a machine Out of date only when its program changed.
4. A Mac gets `director-machine` from the server, with Update, as Linux and Windows do.

Not the goal: deploying from CI, signing builds, or a version number per release.

## What's there now

### The build

scripts/release-linux.ps1 runs on the Windows PC:
- It refuses changed or untracked files, and names the release `director-<version>-<commit>`.
- It builds `director-machine.exe` with the C runtime linked in, and checks that it doesn't import
  VCRUNTIME140.dll.
- It runs `pnpm install --frozen-lockfile`, then the web build.
- It runs scripts/release-linux.sh in `rust:1.98-trixie`, pinned by digest. It first checks that
  the image's Rust is the one rust-toolchain.toml names. Named volumes keep the crates and the
  build between releases.
- At the end it prints the `gh release create` line to run once the deploy is healthy.

release-linux.sh does the rest:
- It builds `directord`, and `director-machine` for Linux, statically with musl.
- It refuses a Linux build that loads a shared library.
- It packs `directord`, `web/`, `deploy/` and `downloads/` (both machine builds), and writes the
  `.sha256`.

### Deploying

- You copy the tarball and its sum to the Debian server.
- deploy/upgrade.sh checks the sum, takes a snapshot, switches releases, and rolls back if the
  health check fails.
- 26 deploys are tagged, from 2026-11-17 to 2026-11-21: about five a day while work is busy.
- None has a GitHub release yet, since the repo cleanup came after the last one.
- `main` is now 7 machine and server fixes past it.

### Machines and their builds

- A machine reports its build in two parts (crates/director-machine/src/update.rs:38):
  - a target, `<OS>-<arch>`, which is `macos-aarch64` on an Apple silicon Mac;
  - its file's SHA-256.
- At startup, the server hashes each file in its release's `downloads/`. A machine whose SHA-256
  differs shows Out of date, with Update (crates/directord/src/machines/update.rs:54).
- `DownloadTarget` lists Linux and Windows x86_64 only (machines/update.rs:63).
  - A Mac builds from source and is updated by hand.
  - plans/machine-downloads.md left the Mac out because nothing here could build it (its open
    question 1).
- Today a build keeps its build folder between releases. Cargo relinks a program only when it
  changed, so an unchanged program keeps its bytes.
  - A cold build in CI may not. A Windows link can stamp the time it ran.
  - Between the 26 deploys, the machine program changed 11 times out of 25.

### CI

- ci.yml runs `pnpm check` on Ubuntu. The last three runs took 8 to 11 minutes.
- machine.yml runs the machine program's clippy and tests on macOS and Windows, in 7 to 11
  minutes.
- Actions are pinned by commit, and only `main` writes caches.
- macOS and Windows minutes count several times over on a private repo.

## Options and picks

1. **What starts a release.**
   - **You run the Release workflow** (my pick), with `gh workflow run release.yml` or from
     Actions → Release → Run workflow.
     - It builds the tip of `main`, or a commit of `main` you name. It refuses a commit whose CI
       run hasn't passed.
     - It makes a draft release with the tarball, its sum and generated notes. A draft has no tag
       yet.
     - Once the deploy is healthy, `gh release edit <name> --draft=false` publishes it and tags
       the commit.
     - A draft that's never deployed is deleted.
   - Pushing a tag starts the build. That's the usual way, but the tag would come before the
     deploy, so a tag would no longer mean the server ran it.
   - Every push to `main` builds one. A release is always ready, but most would never be
     deployed, and each costs minutes.
2. **Where the Windows program builds.**
   - **On a Windows runner** (my pick). It uses the same command and check as release-linux.ps1,
     moved into a script both use.
   - Cross-compiled on Linux (cargo-xwin). That saves the Windows minutes, but it uses a different
     linker and SDK from the build tested on Windows, and it downloads Microsoft's SDK under
     Microsoft's license.
3. **A Mac download.**
   - **Apple silicon, in this plan** (my pick), as its last steps.
     - `macos-aarch64` joins `DownloadTarget`. The server offers it, Settings → Machines shows the
       join command for a Mac, and Macs get Update.
     - It isn't signed. A file fetched with curl, as the join command does, runs. One downloaded in
       a browser needs right-click → Open first.
     - It costs a macOS job, but only in releases that change the machine program (pick 4).
   - Not now. Macs keep building from source, and get fixes like the terminal one only by
     rebuilding.
   - Intel Macs: later, if one ever joins.
4. **The same program, the same bytes.**
   - **Reuse the last release's machine builds when the program hasn't changed** (my pick).
     - The workflow compares the commit with the last published release's commit, over:
       - `crates/director-machine/`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` and
         `.cargo/`;
       - the build scripts and the image pin.
     - If none of those changed, it takes `downloads/` from that release's tarball and skips the
       Windows and Mac jobs. The release notes say which release the builds came from.
     - An unchanged program then keeps its bytes whether or not builds are reproducible. That
       would have skipped the Windows build for 14 of the last 25 deploys.
   - Build every time, and make the builds reproducible. That means `/Brepro` for the Windows link
     and a check that two runs give the same sums. It's simpler, but it costs every job on every
     release, and any drift shows up as every machine going Out of date.
   - Cache the build folder, as the local build does. It's faster, but a cache expires after a
     week unused. After that, every machine goes Out of date after a deploy, with nothing saying
     why.
5. **Getting a release to the server.**
   - **You download it and copy it, as now** (my pick). On a computer signed in to `gh`, run
     `gh release download <name> -p '*linux-x86_64.tar.gz*'`, then copy both files. No GitHub
     token sits on the server, and no server key sits in GitHub.
   - The server fetches it. upgrade.sh takes a release name and downloads it with a read-only
     GitHub token kept on the server. It's one step fewer, but the server holds a GitHub token.
   - CI deploys over SSH. It's hands-free, but a key that can become root on the server would
     live in GitHub's secrets, and a deploy is meant to wait for you.
6. **The local build.**
   - **Kept as the fallback** (my pick), for when Actions is down or out of minutes. It uses the
     same image pin and Windows build script as CI, so the two can't drift.
   - Deleted. There'd be one way to build, and none when Actions is unavailable.

## Steps

Each step is a commit of about 200 lines or less. They go on branch `ci-releases` and reach `main`
in a pull request. Running the workflow, and deploying, wait for your OK.

1. **One source for what both builds share.**
   - The image's digest moves to `scripts/release-image`, which release-linux.ps1 and the
     workflow both read.
   - release-linux.sh checks its own Rust against `/src/rust-toolchain.toml`, so the check works
     wherever it runs.
   - The Windows build and its VCRUNTIME140 check move to `scripts/build-machine-windows.ps1`.
   - The workflow run in step 3 runs all of these. release-linux.ps1 still needs one run on the
     Windows PC to show the fallback works (yours, whenever you next use it).
2. **The Release workflow,** `.github/workflows/release.yml`, with four jobs:
   - **gate** (Ubuntu):
     - It checks that the commit is on `main` and that its CI run passed.
     - It names the release, and refuses a name that already has one.
     - It decides whether the machine builds can be reused (pick 4).
   - **windows**: runs `build-machine-windows.ps1` and keeps the program as the run's artifact.
     It's skipped when the builds are reused.
   - **linux** (Ubuntu, after the others):
     - It does the web build from the lockfile.
     - It runs release-linux.sh in the pinned image, with the cargo registry and the build folder
       cached.
     - It makes the draft with `gh release create --draft`.
     - Only this job can write to the repo (`contents: write`), and only to make the release.
   - release-linux.sh takes every machine build from a mounted folder, as it takes the Windows
     one now. It builds the Linux one itself only when the builds aren't reused.
   - Actions are pinned by commit, with a time limit on each job, as in ci.yml.
3. **The first CI release.** With your OK, run it on the tip of `main`.
   - Its tarball's file list matches the layout above.
   - Its Linux `director-machine` runs `version` in a plain Debian container, and its
     `directord` answers `/api/health` there on another port with its own data folder.
   - It builds everything, since the machine program changed after the last deploy.
4. **The docs.** docs/hosting.md's "On a Linux server" changes to:
   - build with the workflow;
   - download the release with `gh`;
   - publish the draft once the deploy is healthy;
   - release-linux.ps1 as the fallback.

   The repo cleanup's Next plans entry points here.
5. **Deploy it.** With your OK; the server steps are yours.
   - Download, copy, run upgrade.sh, then publish the draft. This carries the 7 fixes on `main`
     since 2026-11-21.
6. **The Mac target** (pick 3).
   - `macos-aarch64` goes into `DownloadTarget`, with its file and download name, plus a test that
     the server offers it.
   - Then the bindings, and the join command for a Mac in machine-downloads.ts and
     machine-settings.tsx.
   - A server whose release has no Mac file offers none, as now, so this step can land on its own.
   - It doesn't change the machine program, so a release of it reuses the last one's machine
     builds. With your OK, that run is pick 4's first check.
7. **The Mac build.**
   - The workflow gets a macos job, and release-linux.sh packs its program in `downloads/`.
   - docs/machines.md says where a Mac gets it.
   - The next release that changes the machine program carries it. Downloaded on this Mac,
     `director-machine version` reports `macos-aarch64` and the sum the server lists.

## Considered, and left alone

- **Signing builds** (Authenticode for Windows, notarizing for the Mac). It needs a paid
  certificate and someone to keep the key. The repo cleanup's pick 6 says plainly what a machine
  trusts instead.
- **Build provenance** (GitHub's artifact attestations). For a private repo it needs GitHub
  Enterprise Cloud.
- **A version number per release.** The repo cleanup left it alone: the name carries the commit.
- **Linux on ARM.** It needs a cross C compiler; see plans/machine-downloads.md, open question 2.

## Risks, rollback and what you'll see

- **Minutes.**
  - A release is a gate job and the Linux job.
  - With a changed machine program, it adds the Windows job (and the Mac job after step 7).
  - The first runs measure how long each takes. GitHub's billing page shows what they use.
  - At five releases on a busy day, the Windows and Mac jobs are what count most. Pick 4 skips
    them about half the time.
- **A reused build from a missed path.** If a file outside pick 4's list changed the machine
  program, a release would ship the older program. The list covers every input the build reads
  today. A new build input means adding it there.
- **Drafts.** Anyone who can see the repo can see them; today that's only you.
- **The workflow's token** can write releases from the Linux job only. A run dispatched on a
  branch is refused at the gate.
- **Rollback.** Delete release.yml, and release-linux.ps1 works as before. Without the Mac file in
  `downloads/`, the Mac target offers nothing.
- **What you'll see:**
  - A Release workflow under Actions, and a draft release a few minutes after you start it.
  - Deploys no longer need the Windows PC.
  - Settings → Machines shows a join command for a Mac, and Macs get Update.

## Open questions (my pick first)

1. What starts a release: you run the workflow on `main`.
2. Where the Windows program builds: on a Windows runner.
3. A Mac download: Apple silicon, in this plan.
4. The same bytes: reuse the last release's machine builds when the program hasn't changed.
5. Getting it to the server: you download it and copy it.
6. The local build: kept as the fallback.
7. To build `main` as the fallback, the Windows PC's clone first needs the repo cleanup's rename
   commands. That one is yours, whatever you pick.

## Progress

- 2026-11-25: drafted from release-linux.ps1 and release-linux.sh, the two workflows,
  docs/hosting.md, docs/machines.md, and the machine-downloads and repo-cleanup plans. Approved
  the same day with every pick as written.
- 2026-11-25: steps 1, 2 and 4 on branch `ci-releases`, with these changes from the steps above:
  - **Step 1 took step 2's /machines.** release-linux.sh takes every machine build from
    `/machines` and builds the Linux one only when none is given, in the same commit as the
    shared scripts, since release-linux.ps1 changes its mount with it.
  - **Five jobs, not four.** The draft is made by a job of its own, the only one with
    `contents: write`. It runs nothing from the checkout or the build, so no build script or
    package install runs with a token that can write releases.
  - **A pull request that changes the build runs the workflow,** without the main and CI checks
    and without a draft. `workflow_dispatch` only runs a workflow that's on `main`, so this is how
    the workflow runs before it's merged, and how later changes to the build get checked.
  - **The docs came before the first CI release,** for the same reason: step 3 needs the workflow
    on `main`.
  - **rust-toolchain.toml's comment is unchanged.** It still names release-linux.ps1, which is
    still true through release-linux.sh, and changing the file starts the macOS and Windows
    checks.
  - Checked here, without Docker: release-linux.sh against stub tools (refusing a missing Windows
    build and the wrong Rust; building the Linux program, or packing a reused one with no musl
    install). The gate's script in a clone with a stub `gh` (main's tip; refusing a branch run, a
    commit off `main`, failed CI and a released name; reusing deploy 24's builds for deploy 25;
    a pull request). Unpacking a reused release, and refusing one whose sum is wrong. Reuse over
    the 25 deploy intervals: 14 reused, 11 built, as planned.
  - A review found two bugs, both fixed: the draft job would be skipped whenever the builds were
    reused (a skipped job upstream makes the implied `success()` false), and release-linux.sh
    read no Rust version from a CRLF checkout on the Windows PC.
- 2026-11-25: the pull request's Release run passed: Windows in 9 min, Linux in 13 min with no
  cache (a pull request never saves one), and a tarball laid out as above. Step 3's checks then
  became a step of the workflow, since this Mac has no Docker to run them on:
  `scripts/smoke-release.sh` runs each release in a plain Debian 13 container, pinned by digest,
  before it's uploaded. The Linux `director-machine version` must name its own sum, and
  `directord` must answer `/api/health` within 30 s. Checked here with stub programs: a pass, a
  wrong sum, a crash, a 500 and a damaged tarball. Its first real run found that directord
  doesn't start without the system's CA certificates (its HTTP clients load them), so the
  container installs `ca-certificates`, which the server has from install.sh's curl.
- 2026-11-25: the Release run after that fix passed: the tarball's sum matched, the Linux
  `director-machine version` named its own sum, and `directord` answered within a second.
- 2026-11-25: step 6 on branch `mac-target`, on top of `ci-releases`, since this plan is only
  there.
  - `macos-aarch64` is what `director-machine` calls itself on an Apple silicon Mac (OS and
    architecture, as Rust names them), so an update compares it as it does the others. Its file is
    `director-machine-macos-aarch64` and it downloads as `director-machine`: step 7 packs it under
    that name.
  - The page guesses it for any Mac browser, since they all say "Intel Mac OS X" and every new Mac
    since 2023 is Apple silicon. The label says Apple silicon, so an Intel Mac's owner sees it
    isn't theirs. Its join command is Linux's.
  - docs/machines.md's paragraph for the operator lists the file. Where a Mac gets it waits for
    step 7.
  - Checked here: the tests, then a server on another port with this Mac's debug build in
    `downloads/`. It listed `macos-aarch64`, the page put it first for this browser, and the
    command's download line fetched it with the join code. `./director-machine version` named
    `macos-aarch64` and the file's sum. curl left no quarantine mark and the linker signs the
    build (ad hoc), so it ran without Gatekeeper stepping in. A browser's download is
    quarantined, which step 7's docs should cover.
- 2026-11-25: steps 3 and 5. Pull requests 5 and 6 were merged (e9cc72c, 2331e1f), and the first
  CI release, `director-0.1.0-2331e1f6b6`, built 2331e1f in 18 min: Windows in 9 min and Linux in
  9 min, both without a cache, and the smoke test passed. No GitHub release existed, so it built
  every machine program. Its sum and layout checked out on this Mac. It was published as the
  latest release, which made the tag, but the deploy hadn't run: it went in on 2026-11-26, from
  this Mac over SSH, since the Windows PC was away. One fault: the Linux cache didn't save.
  The build container runs as root, tar couldn't read some of the crates it unpacked, and the
  save only warned. The Windows cache saved.
- 2026-11-25: step 7 on branch `mac-build`:
  - **The Linux cache:** the runner takes the container's files back before the save. A pull
    request never saves, so the next release on `main` shows it.
  - **The Mac build:** `scripts/build-machine-macos.sh`, run by a `macos-latest` job and skipped
    with the Windows one when the builds are reused. It refuses a library outside the system's,
    a linker signature that doesn't verify, and a build that needs a macOS other than 11 (which
    it pins), and checks that `version` names `macos-aarch64` and the file's sum. On this Mac:
    47 s, Security, CoreFoundation, libiconv and libSystem only, signed ad hoc.
  - **A change to pick 4:** builds are reused only from a release that has the Mac build. One
    from release-linux.ps1 has none, and reusing its builds would leave Macs without one until
    the machine program changed. The gate reads the last release's tarball for it. Checked with a
    stub `gh`: the published release (no Mac build, so build), the same with one (reuse), a Mac
    file outside `downloads/` (build), and a release that can't be downloaded (the gate stops).
  - **Docs:** docs/machines.md says what a Mac does with the build, including a browser's
    quarantine mark; docs/hosting.md says the release has it and when it doesn't.
  - A review found no bugs. Its one risk, that a runner image could raise the macOS floor
    unnoticed, is why the script pins and checks it.
  - **Left:** once a release with it is deployed, a Mac downloads it from the server, and
    `director-machine version` names `macos-aarch64` and the sum the server lists.
- 2026-11-26: pull request 7 was merged (021b1c3), and its release, `director-0.1.0-021b1c3950`,
  took 16 min: Windows in 3 min, the Mac in 2, and Linux in 13 without a cache. It built
  every machine program, since the last release had no Mac build. The Linux cache saved this time
  (440 MiB). The tarball's Mac build ran here: it needs macOS 11, its signature verified, and
  `version` named `macos-aarch64` and the file's sum. Deployed from this Mac over SSH and
  published as the latest release; the server's copy has the same sum. Left for later:
  - **A Mac's download from the server.** It needs a sign-in or a join code: yours, when you next
    add a Mac.
  - **The first reuse of machine builds** (pick 4): the next release whose machine program hasn't
    changed.
  - **release-linux.ps1 on the Windows PC** (step 1), once its clone has the rename commands.
- 2026-12-09: the first reuse of machine builds happened at the next release,
  `director-0.1.0-175d6ce348`, whose notes say its machine builds are 021b1c3950's, and most
  releases since have reused them. A Mac's download and release-linux.ps1 still wait.
