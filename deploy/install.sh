#!/usr/bin/env bash
# Prepares a Debian server for Director, once, as root, from an unpacked release:
#   bash deploy/install.sh director.example.com
# It installs sqlite3, curl and Caddy; makes the director user, the director-backup group and the
# folders; writes /etc/director/env (with DIRECTOR_PUBLIC_URL) and Caddy's site for the address,
# unless they exist already; enables the units; and reloads Caddy. It never writes keys and
# doesn't start the daemon: upgrade.sh installs the release and starts it. Running it again
# changes nothing that exists.
set -euo pipefail

domain=${1:?usage: install.sh <the address browsers use, such as director.example.com>}
if [[ ! $domain =~ ^[A-Za-z0-9.-]+$ ]]; then
  echo "install.sh: '$domain' isn't a host name; give the address alone, without https://" >&2
  exit 2
fi
here=$(cd -- "$(dirname -- "$0")" && pwd)

apt-get update -q
apt-get install -y -q sqlite3 curl
if ! command -v caddy > /dev/null; then
  if apt-cache show caddy > /dev/null 2>&1; then
    apt-get install -y -q caddy
  else
    # Caddy's own repository, as its install page gives it.
    apt-get install -y -q debian-keyring debian-archive-keyring apt-transport-https gnupg
    curl -1sLf https://dl.cloudsmith.io/public/caddy/stable/gpg.key |
      gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
    curl -1sLf https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt \
      > /etc/apt/sources.list.d/caddy-stable.list
    apt-get update -q
    apt-get install -y -q caddy
  fi
fi

getent group director-backup > /dev/null || groupadd --system director-backup
id director > /dev/null 2>&1 ||
  useradd --system --user-group --home-dir /var/lib/director --no-create-home \
    --shell /usr/sbin/nologin director
install -d -m 0755 /opt/director /opt/director/releases
# Snapshots: the director user writes them, the director-backup group reads them.
install -d -o director -g director-backup -m 2750 /var/backups/director
install -d -o root -g director -m 0750 /etc/director
if [[ ! -e /etc/director/env ]]; then
  sed "s|^DIRECTOR_PUBLIC_URL=.*|DIRECTOR_PUBLIC_URL=https://$domain|" "$here/env.example" \
    > /etc/director/env
  chown root:director /etc/director/env
  chmod 0640 /etc/director/env
  echo "install.sh: wrote /etc/director/env; put the deployment's keys in it, if any"
fi

site=/etc/caddy/Caddyfile
if ! grep -q "reverse_proxy 127.0.0.1:7777" "$site" 2> /dev/null; then
  if [[ -e $site ]]; then cp -- "$site" "$site.before-director"; fi
  sed "s|^director.example.com |$domain |" "$here/Caddyfile" > "$site"
  echo "install.sh: wrote $site for $domain (the one before is $site.before-director)"
fi

install -m 0644 "$here/directord.service" "$here/director-backup.service" \
  "$here/director-backup.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable directord.service director-backup.timer
systemctl reload-or-restart caddy
echo "install.sh: done. Next: upgrade.sh <release tarball> installs and starts the daemon."
