# Copies the newest snapshot of a Director server's database to this computer and keeps the 30
# newest copies. Run it on a schedule, for example nightly and at logon, so a night the computer
# was off is caught up at its next start:
#   pull-backup.ps1 -Server you@director-vm -Destination D:\Backups\Director
# It uses OpenSSH (built into Windows) with a key, never a password prompt. The SSH user must be in
# the server's director-backup group. secret.key is never copied: keep your own copy of it, apart
# from these, since a snapshot's saved provider keys open only with it.
param(
    [Parameter(Mandatory)] [string]$Server,
    [Parameter(Mandatory)] [string]$Destination
)
$ErrorActionPreference = "Stop"
$keep = 30

$newest = ssh -o BatchMode=yes $Server "find /var/backups/director -maxdepth 1 -name 'director-*.db' | sort | tail -n 1"
if ($LASTEXITCODE -ne 0) { throw "couldn't list the snapshots on ${Server}: ssh exited $LASTEXITCODE" }
if (-not $newest) { throw "$Server has no snapshot in /var/backups/director yet" }
$name = Split-Path $newest -Leaf
New-Item -ItemType Directory -Force $Destination | Out-Null
$copy = Join-Path $Destination $name
if (Test-Path $copy) {
    "already have $name"
} else {
    # Named only once whole, so an interrupted copy never passes for a snapshot.
    scp -o BatchMode=yes -q "${Server}:$newest" "$copy.partial"
    if ($LASTEXITCODE -ne 0) { throw "copying $newest failed: scp exited $LASTEXITCODE" }
    Move-Item "$copy.partial" $copy
    "copied $name"
}
Get-ChildItem $Destination -Filter "director-*.db" | Sort-Object Name -Descending |
    Select-Object -Skip $keep | Remove-Item
