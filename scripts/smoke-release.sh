#!/usr/bin/env bash
# Runs a release the way the server would, in a plain Debian 13 container, with the tarball and its
# sum at /out (read-only). The Release workflow runs it after release-linux.sh, so a release that
# can't start never becomes a draft.
set -euo pipefail
name=${1:?usage: smoke-release.sh director-<version>-<commit>}
tarball=$name-linux-x86_64.tar.gz

# The one package directord needs from the server: the CA certificates its HTTP clients load
# when it starts. The server has them from install.sh's curl (libcurl4t64 recommends them).
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates > /dev/null
(cd /out && sha256sum -c "$tarball.sha256")
dir=$(mktemp -d)
tar -xzf "/out/$tarball" -C "$dir"
release=$dir/$name

# The Linux machine program runs without Rust or a C library to hand, and names its own build as
# the server will list it.
machine=$release/downloads/director-machine-linux-x86_64
line=$("$machine" version)
echo "$line"
sum=$(sha256sum "$machine" | cut -d ' ' -f 1)
if [[ $line != "director-machine "*" linux-x86_64 $sum" ]]; then
  echo "expected linux-x86_64 and the file's sum, $sum" >&2
  exit 1
fi

# directord starts as directord.service runs it, but on another port with a data folder of its
# own, and answers /api/health within 30 s, as deploy/upgrade.sh waits for it.
addr=127.0.0.1:7788
DIRECTOR_ADDR=$addr DIRECTOR_DATA_DIR=$(mktemp -d) DIRECTOR_WEB_DIR=$release/web \
  "$release/directord" > "$dir/directord.log" 2>&1 &
pid=$!
# The image has no curl: a request by hand, each try limited to 2 s.
probe="exec 3<>/dev/tcp/${addr%:*}/${addr#*:}
printf 'GET /api/health HTTP/1.0\r\nHost: $addr\r\n\r\n' >&3
read -r status <&3
[[ \$status == 'HTTP/1.'?' 200 '* ]]"
result="didn't answer http://$addr/api/health within 30 s"
for _ in $(seq 60); do
  if timeout 2 bash -c "$probe" 2> /dev/null; then result=; break; fi
  kill -0 "$pid" 2> /dev/null || { result="stopped before answering"; break; }
  sleep 0.5
done
kill "$pid" 2> /dev/null || true
# (Its stderr hides the shell's note that it was terminated.)
{ wait "$pid" || true; } 2> /dev/null
if [[ -n $result ]]; then
  cat "$dir/directord.log" >&2
  echo "directord $result" >&2
  exit 1
fi
echo "directord answered http://$addr/api/health"
