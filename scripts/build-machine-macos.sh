#!/usr/bin/env bash
# Builds director-machine for an Apple silicon Mac as a release hands it out, into
#   <out>/director-machine-macos-aarch64
# The Release workflow (.github/workflows/release.yml) runs it on a macOS runner. It runs the same
# on any Apple silicon Mac with rustup, which picks the Rust that rust-toolchain.toml names.
set -euo pipefail
out=${1:?usage: build-machine-macos.sh <out folder>}
cd "$(dirname "$0")/.."
[[ $(uname -sm) == "Darwin arm64" ]] || { echo "this builds on an Apple silicon Mac, not $(uname -sm)" >&2; exit 1; }

# The oldest macOS it runs on, for Rust and the C it compiles (aws-lc-sys) alike: docs/machines.md
# names it. Rust's own default, pinned so a runner image's setting can't change it.
export MACOSX_DEPLOYMENT_TARGET=11.0
cargo build --release --locked -p director-machine --target aarch64-apple-darwin --target-dir target/release-macos
exe=target/release-macos/aarch64-apple-darwin/release/director-machine
loads=$(otool -l "$exe")
minos=$(awk '$1 == "minos" { print $2; exit }' <<< "$loads")
[[ $minos == "$MACOSX_DEPLOYMENT_TARGET" ]] || { echo "it needs macOS $minos, not $MACOSX_DEPLOYMENT_TARGET" >&2; exit 1; }

# Every Mac has the system's libraries and frameworks. Anything else, such as Homebrew's, would
# have to be on each Mac it's handed to: refuse it. (otool on its own line, so set -e stops here
# if it fails rather than the check passing.)
libs=$(otool -L "$exe")
if tail -n +2 <<< "$libs" | grep -v -E '^[[:space:]]+(/usr/lib/|/System/Library/)' >&2; then
  echo "director-machine for macOS needs the libraries above; it may only use the system's" >&2
  exit 1
fi
# The linker signs it ad hoc, without which Apple silicon won't run it. It's signed by no
# developer: see docs/machines.md for what a Mac does with a downloaded copy.
codesign --verify "$exe"
# It runs, and names its own build as the server will list it.
line=$("$exe" version)
echo "$line"
sum=$(shasum -a 256 "$exe" | cut -d ' ' -f 1)
if [[ $line != "director-machine "*" macos-aarch64 $sum" ]]; then
  echo "expected macos-aarch64 and the file's sum, $sum" >&2
  exit 1
fi

mkdir -p "$out"
cp "$exe" "$out/director-machine-macos-aarch64"
