# Builds a Linux release of Director on this PC:
#   target/release-linux/director-<version>-<commit>-linux-x86_64.tar.gz, and its .sha256
# The web UI builds here with pnpm (its output is the same on every OS), as does director-machine
# for Windows; directord and director-machine for Linux (static) build in Docker, in the official
# Rust image on Debian trixie, pinned by digest, with release-linux.sh packing them with the UI,
# deploy/ and the Windows build (both director-machine builds into downloads/).
# deploy/upgrade.sh installs it.
# It refuses a checkout with changes or untracked files, since the name says which commit the
# release is.
$ErrorActionPreference = "Stop"
$image = "rust:1.98-trixie@sha256:a8a5f0a1e5fe7dfe1d352591e4a1c7dd2c08fd70475cae872cf3458ba0df0546"
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo
# The repo's Rust version (rust-toolchain.toml), which the image and the Windows build must both
# have: one compiler for the whole release.
$toolchain = (Select-String -Path rust-toolchain.toml -Pattern '^channel = "(.+)"$').Matches[0].Groups[1].Value
if (-not $toolchain) { throw "rust-toolchain.toml names no channel" }

# Changed or untracked files anywhere: the web build and deploy/ would take in a new one.
$changed = @(git status --porcelain --untracked-files=all) | Where-Object { $_ }
if ($changed) { throw "commit your changes first: a release is named for the commit it's built from`n$($changed -join "`n")" }
$commit = git rev-parse --short=10 HEAD
$metadata = cargo metadata --no-deps --format-version 1 | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq "directord").version
$name = "director-$version-$commit"

$imageRust = docker run --rm $image rustc -V
if ($LASTEXITCODE -ne 0) { throw "docker couldn't run the Rust image: is Docker running?" }
if ($imageRust -notlike "rustc $toolchain *") { throw "the image has ${imageRust}, and rust-toolchain.toml names ${toolchain}: pin an image with that version" }
cargo "+$toolchain" -V | Out-Null
if ($LASTEXITCODE -ne 0) { throw "this needs Rust ${toolchain}: rustup toolchain install $toolchain --profile minimal" }
# director-machine for Windows, with the C runtime linked in (+crt-static): the default build
# imports VCRUNTIME140.dll, which a fresh Windows doesn't have. The flag rebuilds every crate, so
# it gets a target folder of its own.
cargo "+$toolchain" build --release --locked -p director-machine --target x86_64-pc-windows-msvc `
    --target-dir target\release-windows `
    --config "target.x86_64-pc-windows-msvc.rustflags=['-C', 'target-feature=+crt-static']"
if ($LASTEXITCODE -ne 0) { throw "the Windows build of director-machine failed" }
$windows = Join-Path $repo "target\release-windows\x86_64-pc-windows-msvc\release"
# The DLLs an exe imports are named in it in plain ASCII.
$exe = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes("$windows\director-machine.exe"))
if ($exe.IndexOf("VCRUNTIME140.dll", [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
    throw "director-machine.exe imports VCRUNTIME140.dll; it must link the C runtime in"
}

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
    -v "${windows}:/windows:ro" `
    -w /src $image bash scripts/release-linux.sh $name
if ($LASTEXITCODE -ne 0) { throw "the Linux build failed" }
Get-Item (Join-Path $out "$name-linux-x86_64.tar.gz*") | Select-Object Name, Length
# Once it's deployed and healthy, a GitHub release records it: a tag on this commit, with the
# tarball and its sum.
$sha = git rev-parse HEAD
Write-Host "Once it's deployed and healthy, record it (the commit must be pushed first):"
Write-Host "  gh release create $name `"$out\$name-linux-x86_64.tar.gz`" `"$out\$name-linux-x86_64.tar.gz.sha256`" --target $sha --title $name --generate-notes"
