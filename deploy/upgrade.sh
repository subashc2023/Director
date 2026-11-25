#!/usr/bin/env bash
# Installs a release and switches to it, as root:
#   upgrade.sh director-<version>-<commit>-linux-x86_64.tar.gz
# with its .sha256 file beside it. It checks the sum, unpacks the release into
# /opt/director/releases/, takes a pre-upgrade snapshot, points /opt/director/current at the new
# release and restarts the daemon. If /api/health doesn't answer 200 within 30 s, it rolls back:
# the snapshot goes back in (the new build may have migrated the schema, which older builds
# refuse), and current points at the previous release again. The first install has nothing to
# snapshot or roll back to. The last three releases are kept. With directord.socket installed,
# requests during the restart wait for the new daemon, and a release that can't take the socket is
# refused before anything switches.
set -euo pipefail

releases=/opt/director/releases
current=/opt/director/current
data=/var/lib/director
keep_releases=3

die() {
  echo "upgrade.sh: $*" >&2
  exit 1
}

tarball=${1:?usage: upgrade.sh <director-...-linux-x86_64.tar.gz>}
[[ -f $tarball ]] || die "no file $tarball"
[[ -f $tarball.sha256 ]] || die "no $tarball.sha256 beside it"
(cd "$(dirname -- "$tarball")" && sha256sum --check --quiet -- "$(basename -- "$tarball").sha256") ||
  die "$tarball doesn't match its sum"
name=$(basename -- "$tarball" -linux-x86_64.tar.gz)
release=$releases/$name
[[ ! -e $release ]] || die "$release is installed already"

addr=$(sed -n 's/^DIRECTOR_ADDR=//p' /etc/director/env | tail -n 1)
health="http://${addr:-127.0.0.1:7777}/api/health"
# With directord.socket installed, systemd holds the daemon's address, and a connection starts the
# daemon. So stopping it for the rollback stops the socket too, or a request could start it on a
# database half moved.
socket=/etc/systemd/system/directord.socket
units=(directord.service)
if [[ -e $socket ]]; then units=(directord.socket directord.service); fi
healthy() {
  local until=$((SECONDS + 30))
  while ((SECONDS < until)); do
    if curl -fsS --max-time 2 "$health" > /dev/null 2>&1; then return 0; fi
    sleep 1
  done
  return 1
}

# Unpacked beside the others first, so a failed unpack leaves no half release under its name.
unpacking=$(mktemp -d "$releases/.unpacking.XXXXXX")
tar -xzf "$tarball" -C "$unpacking" --no-same-owner
[[ -x $unpacking/$name/directord ]] || die "the tarball has no $name/directord"
# A build from before socket activation binds the address itself, finds it taken by systemd and
# can't start. Its release has no deploy/directord.socket.
if [[ -e $socket && ! -e $unpacking/$name/deploy/directord.socket ]]; then
  rm -rf -- "$unpacking"
  die "$name can't take the socket systemd holds (it has no deploy/directord.socket); to run it, undo the socket units first (README, On a Linux server)"
fi
mv -- "$unpacking/$name" "$release"
rmdir -- "$unpacking"
# Its time becomes the install's (tar left the build's), which the pruning below goes by.
touch -- "$release"

# Empty on the first install: -e wants the link and its target to exist.
previous=$(readlink -e -- "$current" || true)
snapshot=
if [[ -n $previous ]]; then
  # From /, which the director user may enter: the caller's folder (often /root) it can't, and
  # its find would warn it can't go back there.
  snapshot=$(cd / && runuser -u director -g director-backup -- "$previous/deploy/backup.sh" pre-upgrade)
  echo "upgrade.sh: snapshot $snapshot"
fi

switch_to() {
  ln -sfn -- "$1" "$current.next"
  mv -T -- "$current.next" "$current"
}
switch_to "$release"
# A failed restart (one whose build can't even be run) is left to the health check, which then
# fails, so the rollback below runs instead of `set -e` stopping here on the new release.
systemctl restart directord || echo "upgrade.sh: restarting directord failed" >&2

if healthy; then
  systemctl start director-backup.timer
  # Older pre-upgrade snapshots go once an upgrade after them has succeeded.
  find /var/backups/director -maxdepth 1 -name 'pre-upgrade-*.db' ! -path "$snapshot" -delete
  # The newest releases by install time, the current one among them.
  mapfile -t old < <(find "$releases" -mindepth 1 -maxdepth 1 -type d ! -name '.*' -printf '%T@ %p\n' |
    sort -rn | tail -n +$((keep_releases + 1)) | cut -d' ' -f2-)
  for dir in "${old[@]}"; do
    [[ $dir == "$release" ]] || rm -rf -- "$dir"
  done
  echo "upgrade.sh: running $name; it answers $health"
  exit 0
fi

echo "upgrade.sh: $name didn't answer $health within 30 s" >&2
[[ -n $previous ]] || die "nothing to roll back to; see journalctl -u directord"
echo "upgrade.sh: rolling back to $(basename -- "$previous") with $snapshot" >&2
systemctl stop "${units[@]}"
aside="$data/replaced-$(date -u +%Y%m%dT%H%M%SZ)"
install -d -o director -g director -m 0700 "$aside"
for file in director.db director.db-wal director.db-shm; do
  if [[ -e $data/$file ]]; then mv -- "$data/$file" "$aside/"; fi
done
# The files too, as restore.sh does. Linked, not copied: no room is taken, and the startup sweep
# can't take the ones uploaded since the snapshot from the database set aside.
if [[ -d $data/files ]]; then cp -al -- "$data/files" "$aside/files"; fi
install -o director -g director -m 0600 "$snapshot" "$data/director.db"
switch_to "$previous"
# The failed build may have used up the daemon's start limit, which would refuse this start.
systemctl reset-failed "${units[@]}"
systemctl start "${units[@]}"
healthy || die "the previous release didn't answer either; see journalctl -u directord"
die "rolled back to $(basename -- "$previous"); $name stays in $releases, and the database it ran on is in $aside"
