# NightMail preprod: update the server PC from a package folder in one run. Windows PowerShell 5.1.
#
# Copy the package folder (from the USB drive) anywhere, for example C:\paquete, and run in a normal PowerShell:
#
#   powershell -ExecutionPolicy Bypass -File C:\paquete\actualizar.ps1
#
# The folder this script is in is the source. It copies images.tar, docker-compose.yml, Caddyfile, README.md,
# COMMIT.txt, this script and the watch scripts into the server folder (default C:\nightmail-preprod), loads the
# images and starts proof-server, payer, caddy, tor and then server. At the end it checks the HTTPS name and the
# three .onion addresses through Tor, and prints the addresses. It never touches .env, C:\nightmail-secrets, the
# volumes (no `down -v`) or any container outside this compose project. Running it is the operator's explicit action
# to start the payer and the server: nothing here runs on its own.
param(
  [string]$Target = 'C:\nightmail-preprod',
  [int]$PayerTimeoutMin = 15,
  [int]$ServerTimeoutMin = 10,
  # A newly started tor needs a minute or two before its addresses are published.
  [int]$OnionTimeoutMin = 6,
  # Where `onion export` puts the onion keys (README step 5). Only read here, to remind when they are not there yet.
  [string]$OnionKeysFolder = 'C:\nightmail-secrets\onion-keys',
  [string]$MailboxUrl = 'https://correo.pruebas.nightmail-test.com/v1/time',
  [string]$ProofServerUrl = 'http://127.0.0.1:6300/version'
)
$ErrorActionPreference = 'Stop'

$Source = $PSScriptRoot
$Target = [IO.Path]::GetFullPath($Target).TrimEnd('\')
$SameFolder = [string]::Equals([IO.Path]::GetFullPath($Source).TrimEnd('\'), $Target, [StringComparison]::OrdinalIgnoreCase)
$PayerContainer = 'nightmail-preprod-payer'
$ServerContainer = 'nightmail-preprod-server'
$TorContainer = 'nightmail-preprod-tor'
$CaddyContainer = 'nightmail-preprod-caddy'
$WatchTask = 'NightMail vigilancia'

$results = New-Object System.Collections.ArrayList
function Add-Result([string]$Name, [bool]$Ok, [string]$Detail = '') {
  [void]$results.Add([pscustomobject]@{ Comprobacion = $Name; Resultado = $(if ($Ok) { 'OK' } else { 'FALLO' }); Detalle = $Detail })
}

function Write-Step([string]$Text) { Write-Host ''; Write-Host "== $Text" -ForegroundColor Cyan }

function Get-DockerExe {
  $cmd = Get-Command docker.exe -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $default = Join-Path $env:ProgramFiles 'Docker\Docker\resources\bin\docker.exe'
  if (Test-Path -LiteralPath $default) { return $default }
  return 'docker.exe'
}
$Docker = Get-DockerExe

# Runs docker and returns @{ Code; Out; Err } without PowerShell 5.1 turning stderr lines into errors.
function Invoke-DockerCapture([string[]]$Arguments, [int]$TimeoutSec = 120) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $Docker
  $psi.Arguments = (($Arguments | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } }) -join ' ')
  $psi.WorkingDirectory = $(if (Test-Path -LiteralPath $Target) { $Target } else { $Source })
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
  $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
  try { $p = [System.Diagnostics.Process]::Start($psi) } catch { return @{ Code = -2; Out = ''; Err = $_.Exception.Message } }
  $out = $p.StandardOutput.ReadToEndAsync()
  $err = $p.StandardError.ReadToEndAsync()
  if (-not $p.WaitForExit($TimeoutSec * 1000)) {
    try { $p.Kill() } catch { }
    return @{ Code = -1; Out = ''; Err = "docker no ha respondido en $TimeoutSec segundos" }
  }
  $p.WaitForExit()
  return @{ Code = $p.ExitCode; Out = $out.Result; Err = $err.Result }
}

# Runs docker with its output shown on screen and returns the exit code.
function Invoke-DockerVisible([string[]]$Arguments) {
  & $Docker @Arguments | Out-Host
  return $LASTEXITCODE
}

$CreatedPause = $false
$PauseFile = Join-Path $Target 'watch\PAUSA'

function Show-Summary {
  Write-Host ''
  Write-Host '== Resumen' -ForegroundColor Cyan
  $results | Format-Table -AutoSize -Wrap | Out-Host
}

function Stop-Update([string]$Message) {
  Add-Result 'Actualizacion' $false $Message
  Write-Host ''
  Write-Host "No se puede continuar. $Message" -ForegroundColor Red
  if ($CreatedPause) {
    Write-Host "La vigilancia sigue en pausa. Cuando el servidor vuelva a funcionar, borre el archivo de pausa con:" -ForegroundColor Yellow
    Write-Host "  Remove-Item '$PauseFile'"
  }
  Show-Summary
  exit 1
}

# 1. Checks that change nothing.
Write-Step 'Comprobaciones previas'
Write-Host "Paquete de origen: $Source"
Write-Host "Carpeta del servidor: $Target"
if (-not (Test-Path -LiteralPath (Join-Path $Target '.env'))) {
  Stop-Update "No existe $Target\.env. Este programa solo actualiza un servidor ya instalado (README.md, pasos 2 a 5)."
}
foreach ($f in 'images.tar', 'docker-compose.yml', 'Caddyfile', 'prepare-volumes.sh') {
  if (-not (Test-Path -LiteralPath (Join-Path $Source $f))) { Stop-Update "Falta el archivo $f en el paquete $Source." }
}
$info = Invoke-DockerCapture @('info', '--format', '{{.ServerVersion}}') 60
if ($info.Code -ne 0) { Stop-Update 'Docker no responde. Abra Docker Desktop, espere a que diga que está en marcha y vuelva a ejecutar este programa.' }
Add-Result 'Docker en marcha' $true "versión $($info.Out.Trim())"

$kit = Invoke-DockerCapture @('ps', '-a', '--filter', 'name=^nightmail-proof-server$', '--format', '{{.Names}}')
if ($kit.Code -ne 0) { Stop-Update "No se ha podido consultar la lista de contenedores. $($kit.Err.Trim())" }
if (($kit.Out -split "`r?`n") -contains 'nightmail-proof-server') {
  Stop-Update ("Existe un contenedor llamado nightmail-proof-server (el generador de pruebas de la aplicación). Ocupa el mismo puerto que el generador de pruebas del servidor. " +
    "Cierre la aplicación NightMail de este ordenador, bórrelo con  docker rm -f nightmail-proof-server  y vuelva a ejecutar este programa.")
}

function Get-CommitText([string]$Dir) {
  $file = Join-Path $Dir 'COMMIT.txt'
  if (Test-Path -LiteralPath $file) { return "$(Get-Content -LiteralPath $file -Raw)".Trim() }
  return '(sin COMMIT.txt)'
}
$newCommit = Get-CommitText $Source
$oldCommit = Get-CommitText $Target
Write-Host "Versión instalada ahora: $oldCommit"
Write-Host "Versión del paquete:     $newCommit"

# 2. Silence the watch while the server is stopped (only if it is installed).
$watchInstalled = (Test-Path -LiteralPath (Join-Path $Target 'watch')) -and
  ($null -ne (Get-ScheduledTask -TaskName $WatchTask -ErrorAction SilentlyContinue))
if ($watchInstalled -and -not (Test-Path -LiteralPath $PauseFile)) {
  New-Item -ItemType File -Path $PauseFile | Out-Null
  $CreatedPause = $true
  Write-Host 'La vigilancia queda en pausa durante la actualización.'
}

# 3. Stop the server.
Write-Step 'Parando el servidor (el pagador guarda su cartera, puede tardar hasta minuto y medio)'
Set-Location -LiteralPath $Target
if ((Invoke-DockerVisible @('compose', 'stop')) -ne 0) { Stop-Update 'No se ha podido parar el servidor con docker compose stop.' }
Add-Result 'Servidor parado' $true

# 4. Copy the package. .env and C:\nightmail-secrets are never touched.
Write-Step 'Copiando el paquete'
if ($SameFolder) {
  Write-Host 'El paquete ya está en la carpeta del servidor. No hay nada que copiar.'
} else {
  try {
    foreach ($f in 'images.tar', 'docker-compose.yml', 'Caddyfile', 'prepare-volumes.sh', 'README.md', 'COMMIT.txt', 'actualizar.ps1') {
      $from = Join-Path $Source $f
      if (Test-Path -LiteralPath $from) {
        Write-Host "  $f"
        Copy-Item -LiteralPath $from -Destination (Join-Path $Target $f) -Force
      }
    }
    $srcWatch = Join-Path $Source 'watch'
    if (Test-Path -LiteralPath $srcWatch) {
      $dstWatch = Join-Path $Target 'watch'
      New-Item -ItemType Directory -Force -Path $dstWatch | Out-Null
      Get-ChildItem -LiteralPath $srcWatch -File | Where-Object { $_.Extension -in '.ps1', '.cjs' } | ForEach-Object {
        Write-Host "  watch\$($_.Name)"
        Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $dstWatch $_.Name) -Force
      }
    }
  } catch {
    Stop-Update "Error al copiar los archivos. $($_.Exception.Message)"
  }
}
Get-ChildItem -LiteralPath $Target -File | Unblock-File
if (Test-Path -LiteralPath (Join-Path $Target 'watch')) { Get-ChildItem -LiteralPath (Join-Path $Target 'watch') -File | Unblock-File }
Add-Result 'Paquete copiado' $true "versión $newCommit"

# 5. Load the images.
Write-Step 'Cargando las imágenes (unos minutos)'
if ((Invoke-DockerVisible @('load', '-i', (Join-Path $Target 'images.tar'))) -ne 0) { Stop-Update 'docker load ha fallado.' }
Add-Result 'Imágenes cargadas' $true

# 6. Proof server, payer (after the precheck) and caddy.
Write-Step 'Arrancando el generador de pruebas, el pagador y caddy'
# The payer only starts once the precheck has finished well (depends_on: service_completed_successfully), so the exit
# code of `up` is the verdict. Its last log lines are shown for information only: filtering them by time would depend
# on the Docker VM clock, which can lag behind the host's (after sleep).
$upCode = Invoke-DockerVisible @('compose', 'up', '-d', 'proof-server', 'payer', 'caddy')
$pre = Invoke-DockerCapture @('compose', 'logs', '--no-color', '--tail', '20', 'precheck')
Write-Host 'Últimas líneas de la comprobación previa (precheck):'
Write-Host ($pre.Out + $pre.Err).Trim()
$precheckOk = $upCode -eq 0
Add-Result 'Comprobación previa (precheck)' $precheckOk
if (-not $precheckOk) { Stop-Update 'No se han podido arrancar el generador de pruebas, el pagador y caddy. Los mensajes de arriba dicen qué ocurre. Si ha fallado la comprobación previa, el pagador no se ha arrancado.' }

# 6b. tor, always recreated: it lives in caddy's network namespace, which changes when caddy is recreated. Its keys
# stay in their volume, so the addresses do not change. The server does not need it (it runs on its HTTPS name and
# takes the onion address once tor writes it), so a failure is reported and the update goes on.
Write-Step 'Arrancando tor (direcciones .onion)'
$torOk = (Invoke-DockerVisible @('compose', 'up', '-d', '--force-recreate', 'tor')) -eq 0
Add-Result 'tor arrancado' $torOk $(if ($torOk) { '' } else { "vea por qué con  docker compose logs --tail 50 tor  en $Target" })

# 6c. Caddy must not write request data (client address, path, headers) to its log, not even for a 502.
# The server is still stopped, so a request for a mailbox through Caddy gets a 502 now:
# exactly the case that used to be logged with the whole request. Then its log must hold no request at all. If it
# does (lines from before this Caddyfile, or a Caddyfile that logs again), the log is emptied by recreating caddy.
Write-Step 'Comprobando que caddy no guarda datos de las peticiones'
$probeUrl = ($MailboxUrl -replace '/v1/time$', '') + '/v1/box/' + ('0' * 64) + '/messages'
try { Invoke-WebRequest -UseBasicParsing -Uri $probeUrl -TimeoutSec 20 | Out-Null } catch { }
Start-Sleep -Seconds 2
$caddyLog = Invoke-DockerCapture @('logs', $CaddyContainer)
$caddyLeaks = "$($caddyLog.Out)$($caddyLog.Err)" -match '"(remote_ip|client_ip|remote_addr|uri)"|/v1/box/|handshake error from'
$caddyLogOk = ($caddyLog.Code -eq 0) -and -not $caddyLeaks
Add-Result 'Registro de caddy sin datos de las peticiones' $caddyLogOk $(if ($caddyLogOk) { '' } elseif ($caddyLog.Code -ne 0) { "no se ha podido leer con  docker logs $CaddyContainer" } else {
  "su registro guarda direcciones o rutas de peticiones. Vacíelo con  docker compose up -d --force-recreate caddy tor  en $Target  y vuelva a ejecutar este programa; si vuelve a fallar, el Caddyfile no es el de este paquete" })

# 7. Wait for the payer to be healthy.
Write-Step "Esperando a que el pagador esté listo (como mucho $PayerTimeoutMin minutos)"
$deadline = (Get-Date).AddMinutes($PayerTimeoutMin)
$payerState = ''
while ($true) {
  $st = Invoke-DockerCapture @('inspect', '-f', '{{.State.Status}} {{if .State.Health}}{{.State.Health.Status}}{{end}}', $PayerContainer)
  $payerState = $st.Out.Trim()
  if ($payerState -eq 'running healthy') { break }
  if ($st.Code -ne 0 -or -not $payerState.StartsWith('running')) { break }
  $left = [int][Math]::Max(0, ($deadline - (Get-Date)).TotalSeconds)
  if ($left -le 0) { break }
  $done = [int](100 * (1 - $left / ($PayerTimeoutMin * 60)))
  Write-Progress -Activity 'Esperando al pagador' -Status "Estado: $payerState. Quedan $([int]($left / 60)) min $($left % 60) s como mucho." -PercentComplete $done -SecondsRemaining $left
  Start-Sleep -Seconds 10
}
Write-Progress -Activity 'Esperando al pagador' -Completed
$payerOk = $payerState -eq 'running healthy'
Add-Result 'Pagador listo' $payerOk $payerState
if (-not $payerOk) {
  if ($payerState.StartsWith('running')) {
    Stop-Update ("El pagador sigue poniéndose al día con preprod. Puede tardar más. Compruébelo con  docker compose ps payer  y, cuando diga healthy, " +
      "arranque el servidor con  docker compose up -d server  en $Target.")
  }
  Stop-Update "El pagador se ha parado. Vea por qué con  docker compose logs --tail 50 payer  en $Target."
}

# 8. Start the server and wait for its first database copy.
Write-Step 'Arrancando el servidor de correo'
if ((Invoke-DockerVisible @('compose', 'up', '-d', 'server')) -ne 0) { Stop-Update 'No se ha podido arrancar el servidor con docker compose up -d server.' }
$since = (Invoke-DockerCapture @('inspect', '-f', '{{.State.StartedAt}}', $ServerContainer)).Out.Trim()
if (-not $since) { Stop-Update "No se ha podido leer la hora de arranque del servidor. Vea su estado con  docker compose ps server  en $Target." }
$deadline = (Get-Date).AddMinutes($ServerTimeoutMin)
$snapshotOk = $false
$serverState = ''
while ($true) {
  $logs = Invoke-DockerCapture @('logs', '--since', $since, $ServerContainer)
  if (($logs.Out + $logs.Err) -match 'storage: snapshot written') { $snapshotOk = $true; break }
  $serverState = (Invoke-DockerCapture @('inspect', '-f', '{{.State.Status}}', $ServerContainer)).Out.Trim()
  if ($serverState -ne 'running') { break }
  $left = [int][Math]::Max(0, ($deadline - (Get-Date)).TotalSeconds)
  if ($left -le 0) { break }
  $done = [int](100 * (1 - $left / ($ServerTimeoutMin * 60)))
  Write-Progress -Activity 'Esperando al servidor de correo' -Status "Quedan $([int]($left / 60)) min $($left % 60) s como mucho." -PercentComplete $done -SecondsRemaining $left
  Start-Sleep -Seconds 5
}
Write-Progress -Activity 'Esperando al servidor de correo' -Completed
Add-Result 'Servidor de correo arrancado (copia de las bases de datos)' $snapshotOk $(if ($snapshotOk) { '' } else { "estado: $serverState" })
if (-not $snapshotOk) {
  Stop-Update "El servidor de correo no ha terminado de arrancar. Vea por qué con  docker compose logs --tail 50 server  en $Target."
}

# 9. Checks from outside the containers.
Write-Step 'Comprobando las direcciones'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
function Test-Url([string]$Name, [string]$Url, [string]$Expect) {
  try {
    $r = Invoke-WebRequest -UseBasicParsing -Uri $Url -TimeoutSec 20
    $body = "$($r.Content)".Trim()
    $ok = ($r.StatusCode -eq 200) -and ($body -match $Expect)
    Add-Result $Name $ok "$Url responde $body"
  } catch {
    Add-Result $Name $false "$Url no responde. $($_.Exception.Message)"
  }
}
Test-Url 'Buzones por HTTPS' $MailboxUrl '^\{"time":\d+[,}]'
Test-Url 'Generador de pruebas (proof server)' $ProofServerUrl '\S'

# The three .onion addresses through Tor, from inside the tor container (`onion check`: exit 0 when all three answer).
# Retried until $OnionTimeoutMin: a newly started tor publishes its addresses after a minute or two.
Write-Step "Comprobando las direcciones .onion por Tor (como mucho $OnionTimeoutMin minutos)"
$deadline = (Get-Date).AddMinutes($(if ($torOk) { $OnionTimeoutMin } else { 0 }))
while ($true) {
  $onion = Invoke-DockerCapture @('exec', $TorContainer, 'onion', 'check') 400
  if ($onion.Code -eq 0 -or (Get-Date) -gt $deadline) { break }
  Write-Host 'Todavía no responden todas. Nuevo intento en 20 segundos.'
  Start-Sleep -Seconds 20
}
Write-Host ($onion.Out + $onion.Err).Trim()
Add-Result 'Direcciones .onion por Tor' ($onion.Code -eq 0) $(if ($onion.Code -eq 0) { 'las tres responden' } else { "vea arriba, o más tarde con  docker exec $TorContainer onion" })

# 10. Watch back on.
if ($CreatedPause) {
  Remove-Item -LiteralPath $PauseFile -ErrorAction SilentlyContinue
  Write-Host 'La vigilancia vuelve a estar activa.'
}
if (-not $watchInstalled) {
  Write-Host ''
  Write-Host 'La vigilancia y la copia diaria todavía no están instaladas. Para instalarlas, cambie D: por la letra del disco donde quiera las copias y ejecute:' -ForegroundColor Yellow
  Write-Host "  powershell -ExecutionPolicy Bypass -File `"$Target\watch\install-tasks.ps1`" -BackupFolder D:\nightmail-backups"
}

Show-Summary
$names = Invoke-DockerCapture @('exec', $TorContainer, 'onion', 'names')
if ($names.Code -eq 0) {
  Write-Host 'Direcciones .onion del servidor (se leen de nuevo en cualquier momento con  docker exec nightmail-preprod-tor onion):' -ForegroundColor Cyan
  Write-Host $names.Out.Trim()
  Write-Host ''
}
# The onion keys must be exported once (and again whenever they change): compare each secret key in the volume with
# the export in the secrets folder. Only a reminder, never a failure: the export is done by hand.
$keyHashes = Invoke-DockerCapture @('exec', $TorContainer, 'onion', 'keyhashes')
if ($keyHashes.Code -eq 0 -and $keyHashes.Out.Trim()) {
  $exported = $true
  foreach ($line in ($keyHashes.Out.Trim() -split "`r?`n")) {
    $hash, $service = $line -split '\s+', 2
    $file = Join-Path $OnionKeysFolder "$service\hs_ed25519_secret_key"
    $ok = $false
    try { $ok = (Test-Path -LiteralPath $file) -and ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -eq $hash.ToUpperInvariant()) } catch { }
    if (-not $ok) { $exported = $false }
  }
  if (-not $exported) {
    Write-Host "Las claves de las direcciones .onion no están copiadas en $OnionKeysFolder. Cópielas con esta orden y después guarde esa carpeta en el USB de claves (README, paso 5):" -ForegroundColor Yellow
    Write-Host '  docker run --rm --network none --user root -v nightmail-preprod-onion:/var/lib/tor:ro -v "C:\nightmail-secrets:/dst" --entrypoint onion nightmail-tor:preprod export /dst'
    Write-Host ''
  }
}
# Onion keys that differ from the ones the addresses had: the backup keeps them in onion-keys-expected.sha256. Only a
# hint; accepting new keys is up to the operator and is never done here (watch\aceptar-llaves-onion.ps1).
try {
  $watchConfig = Join-Path $Target 'watch\config.json'
  if (Test-Path -LiteralPath $watchConfig) {
    $backupFolder = (Get-Content -LiteralPath $watchConfig -Raw -Encoding UTF8 | ConvertFrom-Json).BackupFolder
    if ($backupFolder -and (Test-Path -LiteralPath (Join-Path $backupFolder 'onion-keys-expected.sha256'))) {
      Write-Host 'Las claves .onion del servidor son distintas de las que tenían las direcciones (la copia diaria da ERROR por eso). Si NO fue a propósito, no las acepte: restaure las claves del USB (README, W8). Si fue a propósito, acéptelas con:' -ForegroundColor Yellow
      Write-Host "  powershell -ExecutionPolicy Bypass -File `"$Target\watch\aceptar-llaves-onion.ps1`""
      Write-Host ''
    }
  }
} catch { }
if ($results | Where-Object { $_.Resultado -ne 'OK' }) {
  Write-Host 'La actualización ha terminado con algún fallo. Revise las líneas marcadas FALLO.' -ForegroundColor Red
  exit 1
}
Write-Host "Actualización terminada. Versión instalada: $newCommit" -ForegroundColor Green
exit 0
