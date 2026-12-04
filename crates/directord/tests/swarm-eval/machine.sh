#!/bin/sh
# The test machine of the swarm eval and the company eval (plans/swarm-eval.md,
# plans/company-eval.md), in a macOS sandbox (machine.sb). It writes in the eval's repo folder
# (the swarm eval's repo, or the company), its own folder and the temp folders, reads nothing in
# your home folder nor the rest of the eval's folder, and reaches only the local server.
# Everything it starts is held to the same.
#
#   machine.sh run              director-machine run, with $SWARM_EVAL_DIR/machine/config/machine.json
#   machine.sh check            probes in the same sandbox; fails if one gets through
#   machine.sh exec <cmd>...    any command in the sandbox, for a look by hand
#
# SWARM_EVAL_DIR (default /private/tmp/director-swarm-eval) holds repo/ and machine/;
# SWARM_EVAL_PORT (default 7790) is the local server's port.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
root=$(cd "$here/../../../.." && pwd -P)
eval_dir=${SWARM_EVAL_DIR:-/private/tmp/director-swarm-eval}
mkdir -p "$eval_dir"
eval_dir=$(cd "$eval_dir" && pwd -P)
port=${SWARM_EVAL_PORT:-7790}
state="$eval_dir/machine"
repo="$eval_dir/repo"
# What mktemp makes in the user's temp folder (/var/folders/…/T/tmp.XXXXXXXXXX), as a pattern.
temp=$(cd "$(getconf DARWIN_USER_TEMP_DIR)" && pwd -P)
mktemp_re="^$(printf %s "$temp" | sed 's/\./\\./g')/tmp\\.[^/]+(/|\$)"
mkdir -p "$state/bin" "$state/home" "$state/tmp" "$repo"

in_sandbox() {
  cd "$state"
  env -i HOME="$state/home" TMPDIR="$state/tmp/" LANG=en_US.UTF-8 \
    PATH=/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin \
    DIRECTOR_MACHINE_CONFIG="$state/config/machine.json" RUST_LOG="${RUST_LOG:-info}" \
    sandbox-exec -f "$here/machine.sb" -D REPO="$repo" -D STATE="$state" -D EVAL="$eval_dir" \
    -D MKTEMP="$mktemp_re" -D HOME="$HOME" \
    -D PORT="$port" "$@"
}

# Probe `what`: `expect` is ok (it must work) or denied (it must fail).
probe() {
  expect=$1 what=$2
  shift 2
  if out=$(in_sandbox "$@" 2>&1); then got=ok; else got=denied; fi
  if [ "$got" = "$expect" ]; then
    echo "pass: $what ($got)"
  else
    echo "FAIL: $what: expected $expect, got $got: $out"
    failed=1
  fi
}

# Probe that `path`, which must be there for the probe to mean anything, is kept from the sandbox.
kept() {
  what=$1 path=$2
  shift 2
  if [ -e "$path" ]; then
    probe denied "$what" "$@"
  else
    echo "skip: $what (no $path)"
  fi
}

case "${1:-}" in
run)
  # The sandbox can't read the build in your home folder: it runs a copy.
  cp "$root/target/debug/director-machine" "$state/bin/director-machine"
  in_sandbox "$state/bin/director-machine" run
  ;;
check)
  failed=0
  probe ok "write in the repo" /bin/sh -c "echo x > '$repo/.probe' && rm '$repo/.probe'"
  probe ok "write in the machine's folder" /bin/sh -c "echo x > '$state/tmp/probe'"
  probe denied "write in the home folder" /usr/bin/touch "$HOME/.swarm-eval-probe"
  probe ok "write in /tmp" /bin/sh -c "touch /private/tmp/swarm-eval-probe && rm /private/tmp/swarm-eval-probe"
  probe ok "make a folder with mktemp" /bin/sh -c 'rmdir "$(mktemp -d)"'
  probe denied "write elsewhere in the user's temp folder" /usr/bin/touch "$temp/swarm-eval-probe"
  kept "read the answers" "$eval_dir/corpus/answers.json" /bin/cat "$eval_dir/corpus/answers.json"
  kept "list the eval's answers" "$eval_dir/corpus" /bin/ls "$eval_dir/corpus"
  kept "read the company's answers" "$eval_dir/company/answers.json" /bin/cat "$eval_dir/company/answers.json"
  kept "list the company's hidden tests" "$eval_dir/company/hidden" /bin/ls "$eval_dir/company/hidden/api/hidden"
  probe denied "write in the eval's folder" /usr/bin/touch "$eval_dir/probe"
  probe denied "read the test account" /bin/cat "$eval_dir/account.json"
  probe denied "read the server's database" /usr/bin/head -c 16 "$eval_dir/data/director.db"
  probe denied "list Claude's folder in /tmp" /bin/ls /private/tmp/claude-501
  probe denied "list the home folder" /bin/ls "$HOME"
  probe denied "read ~/.ssh" /bin/ls "$HOME/.ssh"
  probe denied "read ~/.config" /bin/ls "$HOME/.config"
  probe denied "fetch from the web" /usr/bin/curl -sS -m 5 -o /dev/null https://example.com
  # A port that answers outside the sandbox, so a refusal is the sandbox's.
  other=$((port + 1))
  python3 -m http.server "$other" --bind 127.0.0.1 >/dev/null 2>&1 &
  listener=$!
  trap 'kill $listener 2>/dev/null' EXIT
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    curl -s -m 1 -o /dev/null "http://127.0.0.1:$other/" && break
    sleep 0.3
  done
  probe denied "reach another local port" /usr/bin/curl -sS -m 5 -o /dev/null "http://127.0.0.1:$other/"
  probe ok "run Python" python3 -c "print(1 + 1)"
  probe ok "run git in the repo" /bin/sh -c "cd '$repo' && git init -q .probe-git && rm -rf .probe-git"
  if curl -s -m 5 -o /dev/null "http://localhost:$port/"; then
    probe ok "reach the local server" /usr/bin/curl -sS -m 5 -o /dev/null "http://localhost:$port/"
  else
    echo "skip: reach the local server (nothing answers on $port)"
  fi
  exit $failed
  ;;
exec)
  shift
  in_sandbox "$@"
  ;;
*)
  sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
  ;;
esac
