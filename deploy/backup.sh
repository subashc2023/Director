#!/usr/bin/env bash
# A snapshot of director.db, taken while the daemon runs, then the old ones pruned. Run as the
# director user: hourly by director-backup.timer, and by upgrade.sh as `backup.sh pre-upgrade`.
# Prints the new snapshot's path.
#
# Snapshots go to /var/backups/director, which the director-backup group may read, so a copy can
# be pulled off the server (pull-backup.ps1) without reaching the daemon's own folder, where
# secret.key is. A snapshot's saved provider keys open only with that key: keep the two apart.
#
# The files attached to chats are kept by hash (<data>/files/<2 hex>/<sha256>), and one never
# changes under its name, so each is copied once into $snapshots/files, before the first snapshot
# that names it gets its name, and removed once no kept snapshot names it.
set -euo pipefail
# Snapshots are the director-backup group's to read, and no one else's, whoever runs this.
umask 0027

data=/var/lib/director
snapshots=/var/backups/director
saved=$snapshots/files
# The newest hourly snapshots kept, and the days whose first snapshot is kept besides.
keep_hourly=48
keep_days=14

kind=${1:-hourly}
case $kind in
  hourly) prefix=director ;;
  pre-upgrade) prefix=pre-upgrade ;;
  *) echo "backup.sh: the kind is hourly or pre-upgrade, not '$kind'" >&2; exit 2 ;;
esac
if [[ ! -f $data/director.db ]]; then
  echo "backup.sh: there is no $data/director.db to back up" >&2
  exit 1
fi
# One run at a time (the timer's and upgrade.sh's can meet): a run's pruning would remove the
# files another has copied for a snapshot it hasn't named yet. restore.sh takes it too.
exec 9>> "$snapshots/.lock"
flock 9

# The hashes of the files snapshot $1 names, one a line; none from before files (schema 62). A
# snapshot that can't be read fails the caller, never reads as naming none.
hashes() {
  local tables
  tables=$(sqlite3 -readonly "$1" "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'chat_files'") || return
  if [[ $tables == 1 ]]; then sqlite3 -readonly "$1" "SELECT DISTINCT sha256 FROM chat_files"; fi
}

name="$prefix-$(date -u +%Y%m%dT%H%M%SZ).db"
partial="$snapshots/.$name.partial"
rm -f -- "$partial"
# One read transaction: a consistent, compacted copy, taken while the daemon writes (in WAL mode
# readers never block the writer). The timeout covers a checkpoint holding the lock.
sqlite3 "$data/director.db" ".timeout 10000" "VACUUM INTO '$partial'"
check=$(sqlite3 "$partial" "PRAGMA integrity_check")
if [[ $check != ok ]]; then
  rm -f -- "$partial"
  echo "backup.sh: the copy failed its integrity check: $check" >&2
  exit 1
fi
# Its files, each on disk under its name before the snapshot gets its own. A file is written
# before the row naming it, so one that's missing means the data folder lost it.
named=$(hashes "$partial")
for sha in $named; do
  target=$saved/${sha:0:2}/$sha
  [[ -f $target ]] && continue
  source=$data/files/${sha:0:2}/$sha
  if [[ ! -f $source ]]; then
    rm -f -- "$partial"
    echo "backup.sh: the snapshot names $source, which isn't there" >&2
    exit 1
  fi
  mkdir -p -- "${target%/*}"
  cp -- "$source" "$target.partial"
  sync -- "$target.partial"
  mv -- "$target.partial" "$target"
  sync -- "${target%/*}"
done
# On disk before it gets its name, and the name on disk before the old ones go.
sync -- "$partial"
mv -- "$partial" "$snapshots/$name"
sync -- "$snapshots"
echo "$snapshots/$name"

# Hourly snapshots: the newest $keep_hourly, and the first of each of the last $keep_days days
# (UTC). Names sort by time, so newest first is reverse order. pre-upgrade-* are upgrade.sh's.
mapfile -t hourly < <(find "$snapshots" -maxdepth 1 -name 'director-*.db' -printf '%f\n' | sort -r)
declare -A first_of_day
for file in "${hourly[@]}"; do
  # director-YYYYMMDD...: the last one seen for a day is its oldest.
  first_of_day[${file:9:8}]=$file
done
oldest_day=$(date -u -d "$keep_days days ago" +%Y%m%d)
for i in "${!hourly[@]}"; do
  file=${hourly[$i]}
  day=${file:9:8}
  if ((i < keep_hourly)); then continue; fi
  if [[ ${first_of_day[$day]} == "$file" && $day > $oldest_day ]]; then continue; fi
  rm -f -- "$snapshots/$file"
done

# Files no kept snapshot names any more, and copies a stopped run left. The set is built here,
# not in a subshell, so a snapshot that can't be read stops this before anything is removed.
declare -A kept=()
for snapshot in "$snapshots"/director-*.db "$snapshots"/pre-upgrade-*.db; do
  [[ -f $snapshot ]] || continue
  named=$(hashes "$snapshot")
  for sha in $named; do kept[$sha]=1; done
done
for path in "$saved"/??/*; do
  [[ -f $path ]] || continue
  if [[ -z ${kept[${path##*/}]+named} ]]; then rm -f -- "$path"; fi
done
