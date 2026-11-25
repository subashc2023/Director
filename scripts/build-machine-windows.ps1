# Builds director-machine for Windows as a release hands it out, into
#   <Out>\director-machine-windows-x86_64.exe
# release-linux.ps1 runs it on the Windows PC, and the Release workflow
# (.github/workflows/release.yml) on a Windows runner: one build, wherever it runs.
param([Parameter(Mandatory = $true)][string]$Out)
$ErrorActionPreference = "Stop"
$Out = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out)
$repo = Split-Path $PSScriptRoot -Parent
Push-Location $repo
try {
    # The Rust that rust-toolchain.toml names, as the Linux build checks for its image.
    $toolchain = (Select-String -Path rust-toolchain.toml -Pattern '^channel = "(.+)"$').Matches[0].Groups[1].Value
    if (-not $toolchain) { throw "rust-toolchain.toml names no channel" }
    cargo "+$toolchain" -V | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "this needs Rust ${toolchain}: rustup toolchain install $toolchain --profile minimal" }
    # The C runtime is linked in (+crt-static): the default build imports VCRUNTIME140.dll, which a
    # fresh Windows doesn't have. The flag rebuilds every crate, so it gets a target folder of its
    # own.
    cargo "+$toolchain" build --release --locked -p director-machine --target x86_64-pc-windows-msvc `
        --target-dir target\release-windows `
        --config "target.x86_64-pc-windows-msvc.rustflags=['-C', 'target-feature=+crt-static']"
    if ($LASTEXITCODE -ne 0) { throw "the Windows build of director-machine failed" }
    $exe = Join-Path $repo "target\release-windows\x86_64-pc-windows-msvc\release\director-machine.exe"
    # The DLLs an exe imports are named in it in plain ASCII.
    $text = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($exe))
    if ($text.IndexOf("VCRUNTIME140.dll", [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
        throw "director-machine.exe imports VCRUNTIME140.dll; it must link the C runtime in"
    }
    New-Item -ItemType Directory -Force $Out | Out-Null
    Copy-Item $exe (Join-Path $Out "director-machine-windows-x86_64.exe")
}
finally {
    Pop-Location
}
