#!/usr/bin/env bash
# Prepares a Debian server for Director, once, as root, from an unpacked release:
#   bash deploy/install.sh director.example.com
#   bash deploy/install.sh director.example.com --behind-proxy 172.19.0.1:7777
# It installs sqlite3 and curl; makes the director user, the director-backup group and the folders;
# writes /etc/director/env (with DIRECTOR_PUBLIC_URL) unless it exists; and enables the units,
# the daemon's listening socket among them. It never writes keys and doesn't start the daemon:
# upgrade.sh installs the release and starts it.
# Running it again changes nothing that exists.
#
# Without --behind-proxy it also installs Caddy, writes Caddy's site for the address unless it's
# there, and reloads Caddy. With it, another proxy owns ports 80 and 443, in a container (another
# stack's Caddy, say), so Caddy is left alone. The daemon still listens on loopback, which a
# container can't reach: director-bridge.socket listens at the given address and passes each
# connection on. The site block for that proxy goes to /etc/director/director.caddy, for you to add.
set -euo pipefail

usage="usage: install.sh <the address browsers use, such as director.example.com> [--behind-proxy <the IPv4 address and port another proxy reaches the daemon at>]"
domain=${1:?$usage}
if [[ ! $domain =~ ^[A-Za-z0-9.-]+$ ]]; then
  echo "install.sh: '$domain' isn't a host name; give the address alone, without https://" >&2
  exit 2
fi
behind=
if (($# > 1)); then
  if [[ $2 != --behind-proxy || $# != 3 ]]; then
    echo "$usage" >&2
    exit 2
  fi
  behind=$3
  if [[ ! $behind =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}:[0-9]{1,5}$ ]]; then
    echo "install.sh: '$behind' isn't an IPv4 address and port, such as 172.19.0.1:7777" >&2
    exit 2
  fi
fi
here=$(cd -- "$(dirname -- "$0")" && pwd)

apt-get update -q
apt-get install -y -q sqlite3 curl
if [[ -z $behind ]] && ! command -v caddy > /dev/null; then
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

install -m 0644 "$here/directord.socket" "$here/directord.service" \
  "$here/director-backup.service" "$here/director-backup.timer" /etc/systemd/system/
if [[ -z $behind ]]; then
  site=/etc/caddy/Caddyfile
  if ! grep -q "reverse_proxy 127.0.0.1:7777" "$site" 2> /dev/null; then
    if [[ -e $site ]]; then cp -- "$site" "$site.before-director"; fi
    sed "s|^director.example.com |$domain |" "$here/Caddyfile" > "$site"
    echo "install.sh: wrote $site for $domain (the one before is $site.before-director)"
  fi
else
  sed "s|^ListenStream=.*|ListenStream=$behind|" "$here/director-bridge.socket" \
    > /etc/systemd/system/director-bridge.socket
  install -m 0644 "$here/director-bridge.service" /etc/systemd/system/
  sed -e "s|^director.example.com |$domain |" -e "s|reverse_proxy 127.0.0.1:7777|reverse_proxy $behind|" \
    "$here/Caddyfile" > /etc/director/director.caddy
fi
systemctl daemon-reload
# Enabled, not started: upgrade.sh's first start starts the socket with the daemon.
systemctl enable directord.socket directord.service director-backup.timer
if [[ -z $behind ]]; then
  systemctl reload-or-restart caddy
  echo "install.sh: done. Next: upgrade.sh <release tarball> installs and starts the daemon."
else
  # Listening before the daemon runs is harmless: the proxy gets refused connections until then.
  systemctl enable --now director-bridge.socket
  echo "install.sh: done. The proxy in front reaches the daemon at $behind. Next:"
  echo "  - if the server has a firewall, let that proxy's container through to $behind;"
  echo "  - add the site in /etc/director/director.caddy to that proxy, then validate and reload it;"
  echo "  - upgrade.sh <release tarball> installs and starts the daemon."
fi
