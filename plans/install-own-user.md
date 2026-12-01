# `install --own-user`: the machine program as its own user, set up by one command

Status: approved 2026-12-01, when the user asked for it after a review of the project ("Do the
install thing"). Linux in this plan; macOS and Windows are Phases 2 and 3.

## The problem

By default `director-machine` runs as its owner, so a chat's shell can read whatever they can:
`~/.ssh`, browser profiles, folders they didn't share, the machine's own config. The sentinel
(a model reviewing each command) is then the only thing between a prompt injection and those
files, and it says itself what it misses (ARCHITECTURE: The sentinel, What it doesn't see).

The fix exists: run the program as its own unprivileged user, so the OS keeps its shell to what
was shared. But it is a 300-line guide of commands to run by hand (docs/machine-isolation.md),
and few will. Isolation should be one command, so it can be the advice rather than the exception.

## Goal

On Linux, `sudo director-machine install --own-user` does what the guide does by hand:

1. a system user, `director-machine`, with its own home;
2. the program where only root writes, so neither a chat nor Update can replace it;
3. the config where root writes and that user only reads;
4. that user granted each shared folder, and nothing else of its owner's;
5. a system service that runs the program as that user, at boot, with nobody signed in.

`share` and `unshare`, run with sudo afterwards, keep the grants in step with the shares.
Running `install --own-user` again (with a newer program, say) brings everything up to date.

## Not the goal

- **macOS (Phase 2)** and **Windows (Phase 3).** macOS needs a hidden role account (`dscl`), a
  launch daemon and `chmod +a` grants; Windows a local account, `icacls` grants and a task that
  runs without a signed-in user. Neither can be tried on a test computer here, and an untried
  user-creating installer is worse than the guide. The guide keeps covering Windows.
- **Containers or namespaces.** The OS's users are the boundary every platform has; a sandbox is
  a plan of its own.
- **Signing the CLIs in for that user** (`claude auth login`, `codex login`) and its git
  identity. The installer prints the commands.

## Design

1. **Root.** `install --own-user` refuses without root ("run it with sudo").
2. **The config it takes**, the first that exists: `DIRECTOR_MACHINE_CONFIG`; the sudo user's own
   (`~/.config/director/machine.json` in their home from the password database, since sudo may
   set `HOME` to root's); root's own; the system config from an earlier run. None: join first.
3. **Two copies on one token** are refused: if the sudo user's own service is installed (their
   systemd user unit exists), it says to run `director-machine uninstall` as them first.
4. **The user:** `useradd --system --create-home --home-dir /var/lib/director-machine --shell
   /usr/sbin/nologin director-machine`, unless it exists.
5. **The program:** copied to `/usr/local/bin/director-machine`, `0755`, root's, through a temp
   file and a rename, so a running copy isn't changed under it.
6. **The config:** `/etc/director-machine/machine.json`. The folder `0750` and the file `0640`,
   root's, with the user's group, as the guide sets them. `save` already keeps an existing file's
   owner and mode. The owner's own copy is removed once the new one is written: one config holds
   the token. `config_path` then finds the system config when `DIRECTOR_MACHINE_CONFIG` is unset
   and the caller has none of their own, so `sudo director-machine share ...` and `status` reach
   it, and `status` without sudo says to use it.
7. **Grants**, for each share:
   - The share is walked, links not followed, and each file and folder gets
     `u:director-machine:rwX`; each folder also gets it as a default, with `u:<its owner>:rwX`,
     so new files either of them makes stay editable by both. In batches of `setfacl` arguments.
   - The walk denies what the file tools protect (`holds_secrets`: `.ssh`, `.aws`, keys, `.env`
     files...) with `u:director-machine:---`, which counts before "other", and doesn't go into
     it, so sharing a home folder doesn't hand over its secrets, even those every user may read.
     It warns that a shared home folder still reaches everything else in it.
   - Nothing above a share changes: the service is shown the share instead (Design 9).
   - A share of `/` is refused: granting the whole filesystem is a decision to make by hand.
   - The user's git trusts each share and the repositories under it (`safe.directory` in its own
     `~/.gitconfig`, when git is installed): its owner owns them, and git otherwise refuses them
     ("dubious ownership").
   - `setfacl` missing: it says which package has it (`acl`) before changing anything.
8. **Keeping grants in step.** When the config in use is the system config, `share` grants what it
   adds (and grants an already-shared folder again, for files moved in since), and `unshare`
   removes the user's entries from what it removes (`setfacl -R -x`), then grants the remaining
   shares again, in case one was inside another. Either then rewrites the unit, and reloads and
   restarts the service if it changed.
9. **The service:** `/etc/systemd/system/director-machine.service`, as the guide's, with
   `ProtectSystem=full`. What it sees (`view`): `ProtectHome=tmpfs` hides `/home`, `/root` and
   `/run/user`, and `TemporaryFileSystem=<folder>:ro` the top-most closed folder above a share
   elsewhere; `BindPaths="-<share>"` mounts each share in those back (`-`: a share deleted since
   doesn't stop the program starting; a `:` escaped, and refused in a hidden folder's name,
   which systemd can't escape). The user's own permissions keep it from writing elsewhere, so
   `strict` would add nothing but `ReadWritePaths=`. `systemctl daemon-reload`, `enable`, then
   `restart` (a re-run picks up the new program). The PATH is the one `install` runs with,
   under sudo usually its `secure_path`.
10. **The file tools** refuse to write the system unit, as they refuse the user unit now
    (`service_files`).
11. **`uninstall`, as root,** stops and removes the system service, and prints how to remove the
    rest (the user, its home, the config, the program, the grants), or go back to running as
    the owner.

## Options that lost

- **`setfacl -R` over each share:** one command, but it would grant `~/.ssh` along with a shared
  home folder, the default share.
- **Making `--own-user` the default for `install`:** it needs root, and a plain `install` must keep
  working without it. The docs and the Machines page lead with `--own-user` instead.
- **Keeping the owner's config as well:** two files with one token, and the owner's `share` would
  change the one nothing reads.
- **Passage through the folders above a share** (`u:director-machine:x` on each closed one, as
  the by-hand guide did): the first build. Tried in a container, the user then read any file
  in the owner's home that every user may read, by its path: another project's `0644` `.env`,
  a `0755` folder never shared. The home's own `0750` was all that kept those out. Hiding the
  home costs a restart on each share change, which ends the chats' shells on that machine.
- **Leaving secrets out of the grant without denying them:** also the first build. A `0644`
  `.env` stayed readable as "other".

## Progress

- [x] Phase 1, Linux: Design 1 to 11 (`own_user.rs`), with unit tests for the unit text, the walk
  (links and secrets left out, `.git/config` kept), the view, the batches and git's entries.
- [x] Phase 1 on Linux itself: clippy and the tests in `rust:1.98.1-trixie`, then
  `install --own-user`, `share`, `unshare` and `uninstall` under systemd 257 in a privileged
  container, checked from inside the running service's view (docs/machine-isolation.md, What
  was checked). That run found the two faults in Options that lost.
- [ ] On a real computer: at boot, with a server, and with Claude Code or Codex signed in as the
  user.
- [x] Docs: machine-isolation.md leads with the command; machines.md.
- [ ] Phase 2, macOS. Phase 3, Windows.
