# Shared by watch.ps1, backup.ps1 and install-tasks.ps1 (dot-sourced). Windows PowerShell 5.1.

# Settings written by install-tasks.ps1 next to the scripts.
$ConfigFileName = 'config.json'

function Get-WatchConfig([string]$Dir) {
  $file = Join-Path $Dir $ConfigFileName
  if (-not (Test-Path -LiteralPath $file)) { return $null }
  return Get-Content -LiteralPath $file -Raw -Encoding UTF8 | ConvertFrom-Json
}

# File in the backup folder, written by backup.ps1 while the onion keys differ from the ones the .onion addresses had:
# it keeps those (the reference) so that every later day is an ERROR too, until the keys are back (README W8) or the
# new keys are accepted on purpose with aceptar-llaves-onion.ps1 (it rewrites this file with the current hashes).
$OnionKeysExpectedFile = 'onion-keys-expected.sha256'

# backup.ps1's check of the onion key hashes (the contents of onion\secret-keys.sha256, $null when absent). $Today: the
# hashes of today's copy. $Expected: the kept reference ($OnionKeysExpectedFile), if any. $Previous: those of the newest
# earlier copy. The reference is $Expected, else $Previous. Returns @{ Changed; Reference }: Changed when today's
# hashes differ from the reference, which is then what must be kept for the next days.
function Get-OnionKeyCheck([string]$Today, [string]$Expected, [string]$Previous) {
  $reference = if ($Expected) { $Expected } else { $Previous }
  $changed = [bool]($Today -and $reference -and $Today -ne $reference)
  return @{ Changed = $changed; Reference = $reference }
}

# The trimmed contents of a key hash file, or $null if it is empty (Get-Content -Raw gives $null for an empty file).
function Read-KeyHashes([string]$Path) {
  $raw = Get-Content -LiteralPath $Path -Raw
  if ($null -eq $raw -or $raw.Trim() -eq '') { return $null }
  return $raw.Trim()
}

# The .onion addresses a set of key hashes had: the newest daily copy in $Destination whose onion\secret-keys.sha256 is
# exactly $Hashes, with the hostname files of that copy. Returns a hashtable name -> address, or $null if no copy has
# them (copies are kept for 14 days, so an old reference may have lost its addresses: the caller shows fingerprints).
function Get-OnionAddressesOf([string]$Destination, [string]$Hashes) {
  if (-not $Hashes) { return $null }
  $days = Get-ChildItem -LiteralPath $Destination -Directory -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -match '^\d{4}-\d{2}-\d{2}$' } | Sort-Object Name -Descending
  foreach ($d in $days) {
    $file = Join-Path $d.FullName 'onion\secret-keys.sha256'
    if (-not (Test-Path -LiteralPath $file)) { continue }
    if ((Read-KeyHashes $file) -ne $Hashes) { continue }
    $found = @{}
    foreach ($dir in Get-ChildItem -LiteralPath (Join-Path $d.FullName 'onion') -Directory -ErrorAction SilentlyContinue) {
      $hostFile = Join-Path $dir.FullName 'hostname'
      if (Test-Path -LiteralPath $hostFile) { $found[$dir.Name] = (Get-Content -LiteralPath $hostFile -Raw).Trim() }
    }
    if ($found.Count -gt 0) { return $found }
  }
  return $null
}

# Hash lines (`<sha256>  <name>`) as a hashtable name -> first 16 characters of the hash, to show as fingerprints.
function Get-KeyFingerprints([string]$Hashes) {
  $out = @{}
  foreach ($line in ($Hashes -split "`r?`n")) {
    $parts = $line.Trim() -split '\s+', 2
    if ($parts.Count -eq 2 -and $parts[0].Length -ge 16) { $out[$parts[1]] = $parts[0].Substring(0, 16) }
  }
  return $out
}

# The logic of aceptar-llaves-onion.ps1. $Ask is the s/n question (a scriptblock returning the answer; Read-Host by
# default, injected in tests). Throws when the backup folder does not exist. Returns 'nothing' (no expected file),
# 'equal' (the newest copy already has the expected keys), 'declined' or 'accepted'; changes files only on 'accepted'.
function Invoke-AcceptOnionKeys([string]$Destination, [scriptblock]$Ask = { Read-Host '¿Aceptar las claves actuales como las buenas? (s/n)' }) {
  if (-not (Test-Path -LiteralPath $Destination -PathType Container)) {
    throw "La carpeta de copias $Destination no existe (¿error al escribirla, o el disco de copias desconectado?). No se ha cambiado nada."
  }
  $expectedFile = Join-Path $Destination $OnionKeysExpectedFile
  if (-not (Test-Path -LiteralPath $expectedFile)) {
    Write-Host 'No hay nada que aceptar: la copia diaria no tiene claves .onion distintas guardadas como esperadas.' -ForegroundColor Green
    return 'nothing'
  }
  $expected = Read-KeyHashes $expectedFile

  # The keys of now: those of the newest daily copy (not read live from the server).
  $latest = Get-ChildItem -LiteralPath $Destination -Directory | Where-Object { $_.Name -match '^\d{4}-\d{2}-\d{2}$' } |
    Sort-Object Name -Descending | Select-Object -First 1
  $current = $null
  if ($latest) {
    $keysFile = Join-Path $latest.FullName 'onion\secret-keys.sha256'
    if (Test-Path -LiteralPath $keysFile) { $current = Read-KeyHashes $keysFile }
  }
  if (-not $current) { throw "La copia más reciente de $Destination no tiene onion\secret-keys.sha256: no hay claves actuales que aceptar." }
  if ($expected -eq $current) {
    Write-Host 'Las claves de la última copia ya coinciden con las esperadas: la próxima copia retirará el aviso. No hay nada que aceptar.' -ForegroundColor Green
    return 'equal'
  }

  $oldAddresses = Get-OnionAddressesOf $Destination $expected
  $newAddresses = Get-OnionAddressesOf $Destination $current
  $oldPrints = Get-KeyFingerprints $expected
  $newPrints = Get-KeyFingerprints $current
  Write-Host ''
  Write-Host "Claves de la copia del $($latest.Name). Direcciones .onion, antes (esperadas) y las de esa copia:" -ForegroundColor Cyan
  foreach ($name in ($oldPrints.Keys + $newPrints.Keys | Sort-Object -Unique)) {
    $old = if ($oldAddresses -and $oldAddresses[$name]) { "http://$($oldAddresses[$name])" } elseif ($oldPrints[$name]) { "huella $($oldPrints[$name])" } else { '(no había)' }
    $new = if ($newAddresses -and $newAddresses[$name]) { "http://$($newAddresses[$name])" } elseif ($newPrints[$name]) { "huella $($newPrints[$name])" } else { '(no hay)' }
    $state = if ($oldPrints[$name] -eq $newPrints[$name]) { 'igual' } else { 'DISTINTA' }
    Write-Host ("{0,-12} {1}" -f $name, $state)
    Write-Host "  antes: $old"
    Write-Host "  ahora: $new"
  }
  Write-Host ''
  Write-Host 'ATENCIÓN: si usted NO ha cambiado las claves a propósito, NO las acepte. Las direcciones .onion habrían cambiado y la app dejaría de llegar al servidor. En ese caso responda n y restaure las claves del USB (README, W8: Restore the .onion addresses from the key export).' -ForegroundColor Yellow
  Write-Host 'Acepte solo si quería direcciones nuevas y la app ya tiene (o tendrá) una actualización con ellas.' -ForegroundColor Yellow
  Write-Host 'Si acaba de restaurar las claves hoy, ejecute primero backup.ps1 y después este script: lo que se compara es la última copia diaria.' -ForegroundColor Yellow
  Write-Host ''
  $answer = & $Ask
  if (([string]$answer).Trim().ToLowerInvariant() -ne 's') {
    Write-Host 'No se ha cambiado nada. La copia diaria seguirá dando ERROR hasta que restaure las claves (README, W8).'
    return 'declined'
  }

  Set-Content -LiteralPath $expectedFile -Value $current -Encoding ASCII
  "$(Get-Date -Format s) ACEPTADAS onion keys accepted on purpose by the operator (aceptar-llaves-onion.ps1): the keys of the copy of $($latest.Name) are now the expected ones" |
    Add-Content -LiteralPath (Join-Path $Destination 'backup.log') -Encoding UTF8
  Write-Host ''
  Write-Host 'Hecho: las claves de esa copia quedan aceptadas. La próxima copia diaria ya no dará ERROR por ellas.' -ForegroundColor Green
  Write-Host 'Falta una cosa: guarde las claves nuevas en el USB. Ejecute esta orden y copie después C:\nightmail-secrets\onion-keys al USB de claves (README, paso 5):' -ForegroundColor Yellow
  Write-Host '  docker run --rm --network none --user root -v nightmail-preprod-onion:/var/lib/tor:ro -v "C:\nightmail-secrets:/dst" --entrypoint onion nightmail-tor:preprod export /dst'
  return 'accepted'
}

# The docker CLI of Docker Desktop, also when the PATH of a scheduled task does not have it.
function Get-DockerExe {
  $cmd = Get-Command docker.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $default = Join-Path $env:ProgramFiles 'Docker\Docker\resources\bin\docker.exe'
  if (Test-Path -LiteralPath $default) { return $default }
  return 'docker.exe'
}

# Runs a program and returns @{ Code; Out; Err; TimedOut }. Both outputs are read in full (UTF-8) and stdin can be fed
# a string, without PowerShell 5.1 turning stderr lines into errors. A program that does not finish within TimeoutSec
# is killed (Code -1, TimedOut). Arguments are joined as given: quote them yourself when they hold spaces.
function Invoke-Native {
  param([string]$Exe, [string[]]$Arguments, [string]$StdIn = $null, [int]$TimeoutSec = 60)
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $Exe
  $psi.Arguments = ($Arguments -join ' ')
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.RedirectStandardInput = ($null -ne $StdIn)
  $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
  $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
  try {
    $p = [System.Diagnostics.Process]::Start($psi)
  } catch {
    return @{ Code = -2; Out = ''; Err = $_.Exception.Message; TimedOut = $false }
  }
  $outTask = $p.StandardOutput.ReadToEndAsync()
  $errTask = $p.StandardError.ReadToEndAsync()
  if ($null -ne $StdIn) {
    $bytes = (New-Object System.Text.UTF8Encoding($false)).GetBytes($StdIn)
    $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $p.StandardInput.Close()
  }
  if (-not $p.WaitForExit($TimeoutSec * 1000)) {
    try { $p.Kill() } catch { }
    return @{ Code = -1; Out = ''; Err = "timeout after $TimeoutSec s"; TimedOut = $true }
  }
  $p.WaitForExit()
  return @{ Code = $p.ExitCode; Out = $outTask.Result; Err = $errTask.Result; TimedOut = $false }
}

# A notification on this PC's screen. Reminder notifications stay until clicked.
function Show-Toast([string]$Title, [string]$Text, [switch]$Reminder) {
  [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
  [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
  $e = [System.Security.SecurityElement]
  $scenario = ''
  $actions = ''
  if ($Reminder) {
    $scenario = " scenario='reminder'"
    $actions = "<actions><action content='Entendido' arguments='ok'/></actions>"
  }
  $xml = New-Object Windows.Data.Xml.Dom.XmlDocument
  $xml.LoadXml("<toast$scenario><visual><binding template='ToastGeneric'><text>$($e::Escape($Title))</text><text>$($e::Escape($Text))</text></binding></visual>$actions</toast>")
  $app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
  [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
}
