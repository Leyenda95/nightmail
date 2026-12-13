# NightMail preprod: daily copy of the mailboxes and address index (the server's own snapshot) and of the issuer and
# payer files. Run by the scheduled task "NightMail copia" (install-tasks.ps1), or by hand:
#
#   powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\backup.ps1
#
# It never stops, starts or changes a container: a throwaway container with no network reads the volumes read-only
# and writes the copy into the backup folder. No seed, operator key or wallet state is ever copied (they are backed
# up elsewhere, README "Watch and backups"). Neither are the onion service keys (exported once, README step 5): only
# the three .onion addresses and the SHA-256 of each key. Once tor has been deployed (its container exists, or an
# earlier backup has the onion folder), a missing onion volume or service is an ERROR, and so is a key whose hash
# differs from the previous backup's. The copy is kept, and so are the hashes it should have had (in
# onion-keys-expected.sha256 in the backup folder): every later day is an ERROR as well, until the keys are back (README
# W8) or that file is deleted (the new keys were wanted).
#
# Result: <backup folder>\<yyyy-MM-dd>\ with server\<registry>.sqlite.age, operator\issuer.sqlite.age (both from the
# snapshots), operator\payer-issues.json.age, operator\contracts.json, onion\<correo|emisor|direcciones>\hostname,
# onion\secret-keys.sha256 and SHA256SUMS. The .age files are encrypted to the backup key
# (config.json BackupRecipient, README "Backup key"): without that key nothing is written and the run is an ERROR.
# The newest $Keep folders are kept: 3, so a message deleted from a mailbox is gone from every copy within 4 days
# (one day in the server's own snapshot, three in these folders). Every run adds one
# line to <backup folder>\backup.log (OK, STALE or ERROR), which watch.ps1 reads.
param(
  # Backup folder. Default: the one chosen when install-tasks.ps1 ran (config.json next to this script).
  [string]$Destination,
  [int]$Keep = 3,
  # Public key the copy is encrypted to. Default: config.json (install-tasks.ps1 -BackupRecipient).
  [string]$Recipient,
  [string]$ServerVolume = 'nightmail-preprod-server',
  [string]$OperatorVolume = 'nightmail-preprod-operator',
  [string]$OnionVolume = 'nightmail-preprod-onion',
  [string]$TorContainer = 'nightmail-preprod-tor',
  [string]$Image = 'nightmail-backend:preprod'
)

# Where the server writes its daily snapshot, relative to the root of the server volume (/app/.data/server in the
# container): apps/server/src/mail-server.ts (snapshotFile) writes <data dir>/snapshots/<registry>.sqlite, and the
# preprod data dir is /app/.data/server/preprod.
$ServerSnapshotDir = 'preprod/snapshots'
# Operator folder of preprod, relative to the root of the operator volume (/app/.data/operator in the container), and
# the issuer's folder, relative to the root of the server volume (/app/.data/server/preprod/issuer in the container), where the server writes the issuer's daily snapshot (<issuer folder>/snapshots/issuer.sqlite).
$OperatorDir = 'preprod'
$IssuerDir = 'preprod/issuer'
# A snapshot older than this is reported as STALE (the server writes one at start and every 24 h).
$SnapshotMaxAgeHours = 26

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$config = Get-WatchConfig $PSScriptRoot
if (-not $Destination -and $config) { $Destination = $config.BackupFolder }
if (-not $Recipient -and $config -and $config.BackupRecipient) { $Recipient = $config.BackupRecipient }
if (-not $Destination) { throw 'No backup folder: run install-tasks.ps1 first, or pass -Destination.' }

$log = Join-Path $Destination 'backup.log'
function Write-BackupLog([string]$Status, [string]$Text) {
  "$(Get-Date -Format s) $Status $Text" | Add-Content -LiteralPath $log -Encoding UTF8
}

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
$day = Get-Date -Format 'yyyy-MM-dd'
$final = Join-Path $Destination $day
$partial = "$final.partial"
try {
  if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial -Recurse -Force }
  New-Item -ItemType Directory -Path $partial | Out-Null

  $docker = Get-DockerExe
  # Right after boot (a catch-up run of the task) the Docker engine may not be ready yet: wait for it, 30 tries 10 s apart (about 5 min or more).
  $dockerReady = $false
  $info = $null
  for ($try = 0; $try -lt 30; $try++) {
    $info = Invoke-Native -Exe $docker -Arguments @('info') -TimeoutSec 30
    if ($info.Code -eq 0) { $dockerReady = $true; break }
    if ($try -lt 29) { Start-Sleep -Seconds 10 }
  }
  if (-not $dockerReady) {
    $why = ($info.Err.Trim() -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -Last 3) -join ' | '
    throw "Docker is not ready after 30 tries (~5 min or more): docker info exit $($info.Code): $why"
  }
  # `docker run -v name:...` would create a missing volume empty: check they exist first.
  foreach ($volume in $ServerVolume, $OperatorVolume) {
    $v = Invoke-Native -Exe $docker -Arguments @('volume', 'inspect', $volume) -TimeoutSec 60
    if ($v.Code -ne 0) {
      $why = ($v.Err.Trim() -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -Last 3) -join ' | '
      throw "volume ${volume}: docker volume inspect exit $($v.Code): $why"
    }
  }
  # The newest earlier daily copy: its onion key hashes are what today's must match.
  $previous = Get-ChildItem -LiteralPath $Destination -Directory | Where-Object { $_.Name -match '^\d{4}-\d{2}-\d{2}$' -and $_.Name -lt $day } |
    Sort-Object Name -Descending | Select-Object -First 1
  $previousKeys = $null
  if ($previous) {
    $file = Join-Path $previous.FullName 'onion\secret-keys.sha256'
    if (Test-Path -LiteralPath $file) { $previousKeys = Read-KeyHashes $file }
  }
  # The hashes the keys should have, kept since a day they differed ($OnionKeysExpectedFile, common.ps1).
  $expectedFile = Join-Path $Destination $OnionKeysExpectedFile
  $expectedKeys = $null
  if (Test-Path -LiteralPath $expectedFile) { $expectedKeys = Read-KeyHashes $expectedFile }
  # The onion volume exists once tor has started. Before tor is deployed (an update that added it, not started yet)
  # its absence is only noted; afterwards it is an error.
  $onionMount = @()
  $onionRoot = '-'
  $o = Invoke-Native -Exe $docker -Arguments @('volume', 'inspect', $OnionVolume) -TimeoutSec 60
  if ($o.Code -eq 0) {
    $onionMount = @('-v', "${OnionVolume}:/onion:ro"); $onionRoot = '/onion'
  } else {
    $t = Invoke-Native -Exe $docker -Arguments @('container', 'inspect', $TorContainer) -TimeoutSec 60
    if ($t.Code -eq 0 -or $null -ne $previousKeys -or $null -ne $expectedKeys) {
      throw "the onion volume $OnionVolume is missing although tor has been deployed: the .onion keys may be lost (README W8)"
    }
  }
  if (-not $Recipient) { throw 'no backup key: set it with install-tasks.ps1 -BackupRecipient age1... (README, "Backup key")' }
  # --network none: the container reaches nothing. :ro: it cannot change the volumes. --rm: it leaves nothing behind.
  # This folder is mounted read-only at /watch for backup-copy.cjs and age.cjs.
  $arguments = @('run', '--rm', '--network', 'none', '--user', 'root', '-e', "NIGHTMAIL_BACKUP_RECIPIENT=$Recipient",
    '-v', "${ServerVolume}:/server:ro", '-v', "${OperatorVolume}:/operator:ro") + $onionMount + @('-v', "`"${partial}:/dst`"",
    '-v', "`"${PSScriptRoot}:/watch:ro`"", '--entrypoint', 'node', $Image, '--no-warnings', '/watch/backup-copy.cjs',
    '/server', $ServerSnapshotDir, "/operator/$OperatorDir", "/server/$IssuerDir", '/dst', $onionRoot)
  $r = Invoke-Native -Exe $docker -Arguments $arguments -TimeoutSec 1800
  if ($r.Code -ne 0) {
    $why = ($r.Err.Trim() -split "`n" | Where-Object { $_ -match '\S' } | Select-Object -Last 3) -join ' | '
    throw "docker exit $($r.Code): $why"
  }
  $result = ($r.Out.Trim() -split "`n" | Select-Object -Last 1) | ConvertFrom-Json

  if (Test-Path -LiteralPath $final) { Remove-Item -LiteralPath $final -Recurse -Force }
  Rename-Item -LiteralPath $partial -NewName $day

  # Retention: the newest $Keep daily folders (a run of failed days never deletes the last good copies).
  Get-ChildItem -LiteralPath $Destination -Directory | Where-Object { $_.Name -match '^\d{4}-\d{2}-\d{2}$' } |
    Sort-Object Name -Descending | Select-Object -Skip $Keep | Remove-Item -Recurse -Force

  $oldest = $result.snapshots | ForEach-Object { [DateTime]::Parse($_.writtenAt).ToUniversalTime() } |
    Sort-Object | Select-Object -First 1
  $ageHours = [int]((Get-Date).ToUniversalTime() - $oldest).TotalHours
  $text = "$day files=$($result.files.Count) snapshot-age=${ageHours}h"
  if ($result.notes.Count -gt 0) { $text += " notes=$($result.notes -join '; ')" }
  # Onion keys that differ from the ones the .onion addresses had: lost and recreated by tor, or restored from another
  # export. The copy stays, and the hashes they should have are kept, so that the day is an ERROR (and the watch
  # alerts) for as long as it lasts, not only once. Once they match again, the kept hashes go.
  $keysFile = Join-Path $final 'onion\secret-keys.sha256'
  $todayKeys = $null
  if (Test-Path -LiteralPath $keysFile) { $todayKeys = Read-KeyHashes $keysFile }
  $check = Get-OnionKeyCheck $todayKeys $expectedKeys $previousKeys
  if ($check.Changed) {
    if ($null -eq $expectedKeys) { Set-Content -LiteralPath $expectedFile -Value $check.Reference -Encoding ASCII }
    $since = if ($null -ne $expectedKeys) { "the ones kept in $OnionKeysExpectedFile" } else { "the backup of $($previous.Name)" }
    $message = "${text}: the onion keys differ from $since. If they were not restored on purpose (README W8), the .onion addresses changed and the app no longer reaches them. This repeats every day until the keys are back. If the new keys are wanted, accept them on purpose with watch\aceptar-llaves-onion.ps1 (README W8)."
    Write-BackupLog 'ERROR' $message
    [Console]::Error.WriteLine("Backup done with an error: $message")
    exit 1
  }
  if ($null -ne $expectedKeys -and $null -ne $todayKeys) { Remove-Item -LiteralPath $expectedFile -Force }
  if ($ageHours -gt $SnapshotMaxAgeHours) { Write-BackupLog 'STALE' $text } else { Write-BackupLog 'OK' $text }
  Write-Output "Backup done: $final ($text)"
} catch {
  $message = $_.Exception.Message -replace '\s+', ' '
  Write-BackupLog 'ERROR' $message
  if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial -Recurse -Force -ErrorAction SilentlyContinue }
  [Console]::Error.WriteLine("Backup failed: $message")
  exit 1
}
