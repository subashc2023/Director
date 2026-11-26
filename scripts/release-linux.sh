#!/usr/bin/env bash
# Builds a release inside the Rust image (scripts/release-image), with the checkout at /src
# (read-only), the build at /target, the output at /out and the machine builds at /machines
# (read-only). release-linux.ps1 runs it on the Windows PC, and the Release workflow
# (.github/workflows/release.yml) in CI. It packs
#   <name>/{directord,web/,deploy/,downloads/}
# into /out/<name>-linux-x86_64.tar.gz, with its sum beside it. downloads/ holds the
# director-machine builds directord hands out (`DownloadTarget::file` in
# crates/directord/src/machines/update.rs names them).
set -euo pipefail
name=${1:?usage: release-linux.sh director-<version>-<commit>}

# One Rust for the whole release: the image's must be the one rust-toolchain.toml names. (From /,
# where no rust-toolchain.toml picks another.)
# (Without carriage returns: on the Windows PC, /src may be a checkout with CRLF.)
toolchain=$(tr -d '\r' < /src/rust-toolchain.toml | sed -n 's/^channel = "\(.*\)"$/\1/p')
[[ -n $toolchain ]] || { echo "rust-toolchain.toml names no channel" >&2; exit 1; }
rust=$(cd / && rustc -V)
if [[ $rust != "rustc $toolchain "* ]]; then
  echo "the image has $rust, and rust-toolchain.toml names $toolchain: pin an image with that version in scripts/release-image" >&2
  exit 1
fi

# /machines holds the machine builds, named as in downloads/: the Windows one always; the Mac one
# from the Release workflow (release-linux.ps1 has no Mac to build it on); and the Linux one only
# when the workflow reuses an earlier release's builds (the machine program is unchanged since
# it). Without it, the Linux one is built here.
linux=director-machine-linux-x86_64
[[ -f /machines/director-machine-windows-x86_64.exe ]] || { echo "no Windows build in /machines" >&2; exit 1; }
[[ -f /src/apps/web/build/client/index.html ]] || { echo "no web build in apps/web/build/client" >&2; exit 1; }
cargo build --release --locked -p directord --target-dir /target
if [[ -f /machines/$linux ]]; then
  machine=/machines/$linux
else
  # director-machine for Linux is static (musl), so it runs on any x86_64 Linux: built against
  # this image's glibc it would need 2.39 or later, which Debian 12, Ubuntu 22.04 and RHEL 9 don't
  # have. The image has neither the musl target nor the C compiler for it, which aws-lc-sys
  # (rustls's crypto) needs: both are fetched here, the target at the image's own version.
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends musl-tools > /dev/null
  dpkg-query -W musl-tools
  rustup target add x86_64-unknown-linux-musl
  cargo build --release --locked -p director-machine --target x86_64-unknown-linux-musl --target-dir /target
  machine=/target/x86_64-unknown-linux-musl/release/director-machine
fi
# A library it loads at run time would have to be on every computer it's handed to: refuse one.
# (objdump on its own line, so set -e stops here if it fails rather than the check passing.)
headers=$(objdump -p "$machine")
if grep NEEDED <<< "$headers" >&2; then
  echo "director-machine for Linux needs the shared libraries above; it must be static" >&2
  exit 1
fi

stage=$(mktemp -d)
release=$stage/$name
mkdir "$release" "$release/downloads"
cp /target/release/directord "$release/"
cp /machines/* "$release/downloads/"
cp "$machine" "$release/downloads/$linux"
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
