# Copies the newest snapshot of a Director server's database to this computer and keeps the 30
# newest copies, with the files it names (attachments, by hash) in a files folder beside them,
# where restore.sh looks. Files are kept, all of them: one never changes under its name. Run it on
# a schedule, for example nightly and at logon, so a night the computer was off is caught up at
# its next start:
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
$saved = "/var/backups/director/files"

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

# The files it names, asked of the server's sqlite3 (none before files came, in schema 62). Only
# single quotes go in the command: Windows PowerShell mangles double ones passed to a program.
$listing = "tables=`$(sqlite3 -readonly '$newest' .tables) && case `$tables in *chat_files*) " +
    "sqlite3 -readonly '$newest' 'SELECT DISTINCT sha256 FROM chat_files' ;; esac"
$named = @(ssh -o BatchMode=yes $Server $listing)
if ($LASTEXITCODE -ne 0) { throw "couldn't read which files $name names: ssh exited $LASTEXITCODE" }
$files = Join-Path $Destination "files"
$incoming = Join-Path $files ".incoming"
# What a stopped run left there is fetched again.
if (Test-Path $incoming) { Remove-Item -Recurse -Force $incoming }
New-Item -ItemType Directory -Force $incoming | Out-Null
$missing = @(foreach ($sha in $named) {
    if ($sha -notmatch '^[0-9a-f]{64}$') { throw "the server named a file '$sha', which isn't a hash" }
    if (-not (Test-Path (Join-Path $files "$($sha.Substring(0, 2))\$sha"))) { $sha }
})
# Many to an scp, so a first pull of thousands doesn't open thousands of connections.
for ($at = 0; $at -lt $missing.Count; $at += 50) {
    $batch = $missing[$at..([Math]::Min($at + 50, $missing.Count) - 1)]
    # An array even for one: splatting a lone string would pass its characters.
    $sources = @($batch | ForEach-Object { "${Server}:$saved/$($_.Substring(0, 2))/$_" })
    scp -o BatchMode=yes -q @sources $incoming
    if ($LASTEXITCODE -ne 0) { throw "copying the files $name names failed: scp exited $LASTEXITCODE" }
    foreach ($sha in $batch) {
        $got = Join-Path $incoming $sha
        # A copy that isn't the file its name says is never kept.
        $hash = (Get-FileHash -Algorithm SHA256 $got).Hash.ToLowerInvariant()
        if ($hash -ne $sha) { throw "the copy of $sha has the hash $hash" }
        $folder = Join-Path $files $sha.Substring(0, 2)
        New-Item -ItemType Directory -Force $folder | Out-Null
        Move-Item $got (Join-Path $folder $sha)
    }
}
"copied $($missing.Count) of the $($named.Count) files $name names"
Remove-Item -Recurse -Force $incoming

Get-ChildItem $Destination -Filter "director-*.db" | Sort-Object Name -Descending |
    Select-Object -Skip $keep | Remove-Item
