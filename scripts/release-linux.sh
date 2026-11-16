#!/usr/bin/env bash
# Run by release-linux.ps1 inside the Rust image, with the checkout at /src (read-only), the
# build at /target and the output at /out: builds the release and packs it as
#   <name>/{directord,director-machine,web/,deploy/}
# into /out/<name>-linux-x86_64.tar.gz, with its sum beside it.
set -euo pipefail
name=${1:?usage: release-linux.sh director-<version>-<commit>}

cargo build --release --locked -p directord -p director-machine --target-dir /target
[[ -f /src/apps/web/build/client/index.html ]] || { echo "no web build in apps/web/build/client" >&2; exit 1; }

stage=$(mktemp -d)
release=$stage/$name
mkdir "$release"
cp /target/release/directord /target/release/director-machine "$release/"
cp -r /src/apps/web/build/client "$release/web"
cp -r /src/deploy "$release/deploy"
# Scripts with Windows line endings fail on the server with a confusing error: refuse them here.
if grep -l $'\r' "$release"/deploy/*; then
  echo "the files above have CRLF line endings; .gitattributes keeps deploy/ in LF, so check it out again" >&2
  exit 1
fi
chmod 0755 "$release"/deploy/*.sh

tarball=$name-linux-x86_64.tar.gz
tar -czf "/out/$tarball" -C "$stage" --owner=0 --group=0 --numeric-owner "$name"
(cd /out && sha256sum "$tarball" > "$tarball.sha256")
echo "built /out/$tarball"
