# Builds a Linux release of Director on this PC:
#   target/release-linux/director-<version>-<commit>-linux-x86_64.tar.gz, and its .sha256
# The web UI builds here with pnpm (its output is the same on every OS); directord and
# director-machine (static, into downloads/) build in Docker, in the official Rust image on Debian
# trixie, pinned by digest, with release-linux.sh packing them with the UI and deploy/.
# deploy/upgrade.sh installs it.
# It refuses a checkout with changes, since the name says which commit the release is.
$ErrorActionPreference = "Stop"
$image = "rust:1.98-trixie@sha256:a8a5f0a1e5fe7dfe1d352591e4a1c7dd2c08fd70475cae872cf3458ba0df0546"
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo

# Changed files anywhere, and new ones in deploy/, which goes in whole.
$changed = @(git status --porcelain --untracked-files=no) + @(git status --porcelain --untracked-files=all -- deploy)
$changed = $changed | Where-Object { $_ }
if ($changed) { throw "commit your changes first: a release is named for the commit it's built from`n$($changed -join "`n")" }
$commit = git rev-parse --short=10 HEAD
$metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq "directord").version
$name = "director-$version-$commit"

pnpm --filter @director/web build
if ($LASTEXITCODE -ne 0) { throw "the web build failed" }

$out = Join-Path $repo "target\release-linux"
New-Item -ItemType Directory -Force $out | Out-Null
# Named volumes keep the crates and the build between releases.
docker run --rm `
    -v "${repo}:/src:ro" `
    -v director-cargo-registry:/usr/local/cargo/registry `
    -v director-linux-target:/target `
    -v "${out}:/out" `
    -w /src $image bash scripts/release-linux.sh $name
if ($LASTEXITCODE -ne 0) { throw "the Linux build failed" }
Get-Item (Join-Path $out "$name-linux-x86_64.tar.gz*") | Select-Object Name, Length
