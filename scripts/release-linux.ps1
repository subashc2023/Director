# Builds a Linux release of Director on this PC:
#   target/release-linux/director-<version>-<commit>-linux-x86_64.tar.gz, and its .sha256
# The Release workflow (.github/workflows/release.yml) builds the same release in CI; this is the
# fallback for when Actions can't.
# The web UI builds here with pnpm (its output is the same on every OS), as does director-machine
# for Windows (build-machine-windows.ps1); directord and director-machine for Linux (static) build
# in Docker, in the official Rust image pinned by digest in release-image, with release-linux.sh
# packing them with the UI, deploy/ and the Windows build (both director-machine builds into
# downloads/). deploy/upgrade.sh installs it.
# It refuses a checkout with changes or untracked files, since the name says which commit the
# release is.
$ErrorActionPreference = "Stop"
$image = (Get-Content (Join-Path $PSScriptRoot "release-image") -TotalCount 1).Trim()
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo

# Changed or untracked files anywhere: the web build and deploy/ would take in a new one.
$changed = @(git status --porcelain --untracked-files=all) | Where-Object { $_ }
if ($changed) { throw "commit your changes first: a release is named for the commit it's built from`n$($changed -join "`n")" }
$commit = git rev-parse --short=10 HEAD
$metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq "directord").version
$name = "director-$version-$commit"

docker version | Out-Null
if ($LASTEXITCODE -ne 0) { throw "docker didn't answer: is Docker running?" }
# The machine builds release-linux.sh packs: Windows only, so it builds the Linux one itself. The
# folder starts empty, since a Linux build left in it would be packed as is.
$machines = Join-Path $repo "target\release-machines"
if (Test-Path $machines) { Remove-Item -Recurse -Force $machines }
& (Join-Path $PSScriptRoot "build-machine-windows.ps1") -Out $machines

# The web build uses the lockfile's versions, not whatever node_modules holds.
pnpm install --frozen-lockfile
if ($LASTEXITCODE -ne 0) { throw "pnpm install failed: is pnpm-lock.yaml up to date?" }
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
    -v "${machines}:/machines:ro" `
    -w /src $image bash scripts/release-linux.sh $name
if ($LASTEXITCODE -ne 0) { throw "the Linux build failed" }
Get-Item (Join-Path $out "$name-linux-x86_64.tar.gz*") | Select-Object Name, Length
# Once it's deployed and healthy, a GitHub release records it: a tag on this commit, with the
# tarball and its sum.
$sha = git rev-parse HEAD
Write-Host "Once it's deployed and healthy, record it (the commit must be pushed first):"
Write-Host "  gh release create $name `"$out\$name-linux-x86_64.tar.gz`" `"$out\$name-linux-x86_64.tar.gz.sha256`" --target $sha --title $name --generate-notes"
