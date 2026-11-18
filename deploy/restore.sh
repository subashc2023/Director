#!/usr/bin/env bash
# Puts a snapshot back as Director's database: checks it, stops the daemon, moves the current
# database aside (never deletes it), copies the snapshot in, starts the daemon and waits for
# /api/health. Run as root: restore.sh /var/backups/director/director-<time>.db
#
# On a fresh server, put secret.key back first (/var/lib/director/secret.key, director's, 0600):
# without it the snapshot's saved provider keys show as unreadable and must be entered again.
set -euo pipefail

data=/var/lib/director
snapshot=${1:?usage: restore.sh <snapshot.db>}
if [[ ! -f $snapshot ]]; then
  echo "restore.sh: no file $snapshot" >&2
  exit 2
fi
check=$(sqlite3 -readonly "$snapshot" "PRAGMA integrity_check")
if [[ $check != ok ]]; then
  echo "restore.sh: $snapshot failed its integrity check: $check" >&2
  exit 1
fi

# The address the daemon listens on, as the environment file sets it.
addr=$(sed -n 's/^DIRECTOR_ADDR=//p' /etc/director/env | tail -n 1)
health="http://${addr:-127.0.0.1:7777}/api/health"
# With directord.socket installed, a connection starts the daemon, so the socket stops too, or a
# request could start it on a database half moved. Connections are refused until it's back.
units=(directord.service)
if [[ -e /etc/systemd/system/directord.socket ]]; then units=(directord.socket directord.service); fi

systemctl stop "${units[@]}"
aside="$data/replaced-$(date -u +%Y%m%dT%H%M%SZ)"
install -d -o director -g director -m 0700 "$aside"
for file in director.db director.db-wal director.db-shm; do
  if [[ -e $data/$file ]]; then mv -- "$data/$file" "$aside/"; fi
done
install -o director -g director -m 0600 "$snapshot" "$data/director.db"
# A daemon that couldn't start on the old database may have used up its start limit, which would
# refuse this start.
systemctl reset-failed "${units[@]}"
systemctl start "${units[@]}"
echo "restore.sh: the replaced database is in $aside"

until=$((SECONDS + 30))
while ((SECONDS < until)); do
  if curl -fsS --max-time 2 "$health" > /dev/null 2>&1; then
    echo "restore.sh: restored $snapshot; the daemon answers $health"
    exit 0
  fi
  sleep 1
done
echo "restore.sh: the daemon didn't answer $health within 30 s; see journalctl -u directord" >&2
exit 1
