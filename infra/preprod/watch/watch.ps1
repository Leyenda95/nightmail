# NightMail preprod: watch the server PC and show a Windows notification when something needs attention.
# Run by the scheduled task "NightMail vigilancia" every 10 minutes and at logon (install-tasks.ps1), or by hand:
#
#   powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\watch.ps1 -DryRun
#
# It only READS: docker info / inspect / logs, the payer's GET /health (through `docker exec`, payer-health.cjs), the
# backup folder and the free disk space. It never starts, stops or restarts a container and never retries anything
# (whatever spends DUST or calls Blockfrost is only started by hand). It makes no network call.
#
# Files next to this script:
#   PAUSA        when it exists, no notification is shown (only a reminder that the watch is paused). Create it before
#                stopping the server on purpose, delete it after starting it again. Alerts still go to alerts.log.
#   state.json   what the last run saw (time, counters, when each alert was last shown).
#   alerts.log   every alert, one line each.
#   config.json  the backup folder (written by install-tasks.ps1).
param(
  # Print the alerts instead of showing notifications (state.json and alerts.log are still written).
  [switch]$DryRun,
  # Folder of PAUSA, state.json, alerts.log and config.json. Default: this script's folder.
  [string]$WatchDir = $PSScriptRoot
)

# ---- Thresholds ----
$DustWarning = 5000            # whole DUST: warning below this
$DustCritical = 1000           # whole DUST: critical below this (or no spendable DUST coin at all)
$PayerMaxQueue = 32            # NIGHTMAIL_PAYER_MAX_QUEUE (docker-compose.yml)
$QueueAlertAt = 16             # queue alert at half of the maximum
$RegistryLimit = 800           # addresses in the registry (capacity study)
$BackupMaxAgeHours = 26
$SystemDiskMinGB = 10          # C: (Docker Desktop keeps its disk there)
$BackupDiskMinGB = 5
$NotReadyAfterMinutes = 30     # payer running but not ready, or not answering, for longer than this
$RepeatHours = 6               # the same alert is shown again at most every 6 hours
$MaxToastsPerRun = 3

$Containers = [ordered]@{
  'payer'        = 'nightmail-preprod-payer'
  'server'       = 'nightmail-preprod-server'
  'proof-server' = 'nightmail-preprod-proof-server'
  'caddy'        = 'nightmail-preprod-caddy'
  'tor'          = 'nightmail-preprod-tor'
}
$Precheck = 'nightmail-preprod-precheck'
$ServiceNames = @{
  'payer'        = 'El pagador'
  'server'       = 'El servidor de correo'
  'proof-server' = 'El generador de pruebas'
  'caddy'        = 'El servicio HTTPS'
  'tor'          = 'El servicio .onion (Tor)'
}

. (Join-Path $PSScriptRoot 'common.ps1')
$Es = [Globalization.CultureInfo]::GetCultureInfo('es-ES')

function New-Alert([string]$Key, [string]$Text, [string]$Repeat = 'every6h', [switch]$Note) {
  [pscustomobject]@{ Key = $Key; Text = $Text; Repeat = $Repeat; Note = [bool]$Note }
}

function Format-Number($n) { return ([decimal]$n).ToString('N0', $Es) }

# Docker times have nanoseconds, which .NET does not parse: keep 7 digits. Returns UTC.
function ConvertFrom-DockerTime([string]$Text) {
  if (-not $Text) { return [DateTime]::MinValue }
  $t = $Text -replace '(\.\d{7})\d+', '$1'
  return [DateTime]::Parse($t, [Globalization.CultureInfo]::InvariantCulture,
    [Globalization.DateTimeStyles]::AdjustToUniversal -bor [Globalization.DateTimeStyles]::AssumeUniversal)
}

# Payer DUST amounts are decimal strings in base units (10^-15 DUST). Returns whole DUST.
function ConvertTo-WholeDust([string]$BaseUnits) {
  $big = [System.Numerics.BigInteger]::Parse($BaseUnits.Trim(), [Globalization.CultureInfo]::InvariantCulture)
  return [long][System.Numerics.BigInteger]::Divide($big, [System.Numerics.BigInteger]::Pow(10, 15))
}

# What each cap shared by every client protects, by the name the server logs (apps/server/src/limits.ts).
$GlobalCapNames = @{
  'api-requests' = 'peticiones al correo'
  'api-auth-failures' = 'peticiones al correo con firma falsa o caducada'
  'new-address-waiters' = 'direcciones nuevas en espera'
  'deliver-attempts' = 'envíos de correo'
  'deliver-bytes' = 'tamaño de los envíos de correo'
  'deliver-unknown-boxes' = 'envíos a direcciones que no existen'
  'deliver-slots' = 'envíos de correo a la vez'
  'deliver-stamp-failures' = 'sellos de envío rechazados'
  'issuer-requests' = 'peticiones al emisor de bonos'
  'issuer-signups' = 'bonos'
  'issuer-free-signups' = 'bonos gratis'
  'issuer-paid-signups' = 'bonos de pago'
  'relayer-requests' = 'peticiones al servicio de direcciones'
  'relayer-accepted' = 'operaciones aceptadas'
  'relayer-attempts' = 'intentos de operación'
  'relayer-rejected' = 'operaciones rechazadas por la red'
  'relayer-mints' = 'peticiones de tokens de prueba'
  'pow-mail-seeds' = 'retos de trabajo resueltos en el correo'
  'pow-issuer-seeds' = 'retos de trabajo resueltos en el emisor de bonos'
  'pow-relayer-seeds' = 'retos de trabajo resueltos en el servicio de direcciones'
}

# The routes that can ask the apps for proof of work (apps/server/src/pow.ts), in plain words.
$PowGateNames = @{
  'deliver' = 'envíos de correo'
  'deliver-stamp' = 'envíos de correo con sello'
  'bono-free' = 'bonos gratis'
  'bono-paid' = 'bonos de pago'
  'relay' = 'operaciones'
  'relay-mint' = 'peticiones de tokens de prueba'
}

# What the payer and server logs say since the last run.
function Get-LogFindings([string]$PayerLog, [string]$ServerLog) {
  $count = { param($text, $pattern) ([regex]::Matches([string]$text, $pattern)).Count }
  $registry = $null
  foreach ($m in [regex]::Matches([string]$ServerLog, '(?m)registry sync: (?:block \d+, \d+ new address\(es\), (\d+) in total|chain head is block \d+ with (\d+) address\(es\))')) {
    $registry = [int]($m.Groups[1].Value + $m.Groups[2].Value)
  }
  # Proof of work raised: each route once, with the highest level it reached.
  $pow = [ordered]@{}
  foreach ($m in [regex]::Matches([string]$ServerLog, 'limits: proof of work raised, ([a-z-]+) \(level (\d+),')) {
    $level = [int]$m.Groups[2].Value
    if (-not $pow.Contains($m.Groups[1].Value) -or $pow[$m.Groups[1].Value] -lt $level) { $pow[$m.Groups[1].Value] = $level }
  }
  $caps = New-Object System.Collections.ArrayList
  foreach ($m in [regex]::Matches([string]$ServerLog, 'limits: global cap reached, ([a-z-]+)')) {
    if (-not $caps.Contains($m.Groups[1].Value)) { [void]$caps.Add($m.Groups[1].Value) }
  }
  return [pscustomobject]@{
    LostFee        = & $count $PayerLog 'WARN lost fee:'
    EarlyWrong     = & $count $PayerLog 'ANSWERED AS INCLUDED BUT'
    HourlyCap      = & $count $PayerLog 'hourly DUST cap reached'
    DailyCap       = & $count $PayerLog 'daily DUST cap reached'
    DailyHalf      = & $count $PayerLog 'half of the daily DUST cap spent'
    Fallible       = & $count $ServerLog 'relayer: refused, not-relayable \(fallible-transcript\)'
    Busy           = & $count $ServerLog 'relayer: refused, busy'
    SnapshotFailed = & $count $ServerLog 'storage: snapshot to .* failed'
    IndexerLies    = & $count $ServerLog 'registry: the indexer contradicts the index'
    Maintenance    = & $count $ServerLog 'registry: MAINTENANCE UPDATE of the contract'
    UnknownCircuit = & $count $ServerLog 'registry: THE CONTRACT IS NOT THE KNOWN ONE'
    GlobalCaps     = @($caps)
    PowRaised      = $pow
    Registry       = $registry
  }
}

function Get-StopReason([string]$Service, $State) {
  switch ([int]$State.ExitCode) {
    69 { return 'Midnight no ha respondido en una hora' }
    78 { return 'hay un error de configuración (claves, permisos o red)' }
    1 { return 'ha tenido un error inesperado' }
    137 {
      if ($State.OOMKilled) { return 'se ha quedado sin memoria' }
      return 'Docker lo ha detenido a la fuerza'
    }
    default { return "se ha detenido con el código $($State.ExitCode)" }
  }
}

# One container. $State is `docker inspect` .State (or $null when the container does not exist).
function Get-ContainerAlerts([string]$Service, $State, [DateTime]$BootUtc) {
  $name = $ServiceNames[$Service]
  if ($null -eq $State) {
    return New-Alert "down-$Service" "$name no está creado en Docker. Arránquelo a mano como indica la guía."
  }
  switch ($State.Status) {
    'running' {
      if ($State.Health -and $State.Health.Status -eq 'unhealthy') {
        return New-Alert "unhealthy-$Service" "$name está en marcha pero no responde bien. Vea el motivo con: docker compose logs $Service"
      }
      return
    }
    { $_ -in 'exited', 'dead' } {
      # Stopped by the restart of the PC: the restart notice already says it.
      if ((ConvertFrom-DockerTime $State.FinishedAt) -lt $BootUtc) { return }
      if ([int]$State.ExitCode -in 0, 143) {
        return New-Alert "stopped-$Service-$($State.FinishedAt)" "$name se ha detenido de forma ordenada. Si no lo detuvo usted, arránquelo a mano cuando quiera." -Repeat 'once' -Note
      }
      $reason = Get-StopReason $Service $State
      return New-Alert "down-$Service" "$name se ha parado: $reason. Nada arranca solo. Vea el motivo con docker compose logs $Service y arránquelo a mano cuando quiera."
    }
    'created' {
      return New-Alert "down-$Service" "$name está creado pero no ha arrancado. Si acaba de arrancarlo, vea el motivo con: docker compose logs precheck"
    }
    default {
      return New-Alert "down-$Service" "$name está en un estado inesperado ($($State.Status)). Vea: docker compose ps -a"
    }
  }
}

function Get-PrecheckAlerts($State, [DateTime]$BootUtc) {
  if ($null -eq $State -or $State.Status -ne 'exited' -or [int]$State.ExitCode -eq 0) { return }
  if ((ConvertFrom-DockerTime $State.FinishedAt) -lt $BootUtc) { return }
  New-Alert "precheck-$($State.FinishedAt)" 'La comprobación previa ha encontrado un problema y el pagador no ha arrancado. Vea el motivo con: docker compose logs precheck' -Repeat 'once'
}

# The payer's /health. $Health is the parsed JSON or $null when the probe failed.
function Get-PayerAlerts($Health, [DateTime]$StartedUtc, [DateTime]$NowUtc) {
  $upMinutes = ($NowUtc - $StartedUtc).TotalMinutes
  if ($null -eq $Health) {
    if ($upMinutes -gt $NotReadyAfterMinutes) {
      New-Alert 'payer-probe' "El pagador está en marcha pero no contesta. Vea el motivo con: docker compose logs payer"
    }
    return
  }
  if ($Health.ready -ne $true) {
    # The payer is ready only when synced AND holding a DUST coin (payer.ts health()): 0 coins shows up here.
    if ($upMinutes -gt $NotReadyAfterMinutes -and $null -ne $Health.dustCoins -and [int]$Health.dustCoins -eq 0) {
      New-Alert 'dust-critical' "El pagador lleva más de $NotReadyAfterMinutes minutos en marcha, no está listo para pagar y no tiene DUST disponible. Si ya terminó su primera puesta al día, necesita DUST."
    } elseif ($upMinutes -gt $NotReadyAfterMinutes) {
      New-Alert 'payer-not-ready' "El pagador lleva más de $NotReadyAfterMinutes minutos en marcha y aún no está listo para pagar. La primera puesta al día puede tardar horas."
    }
    return
  }
  $dust = ConvertTo-WholeDust ([string]$Health.dustBalance)
  if ([int]$Health.dustCoins -eq 0) {
    New-Alert 'dust-critical' 'El pagador no tiene DUST disponible. No puede pagar envíos ni bonos hasta que lo tenga.'
  } elseif ($dust -lt $DustCritical) {
    New-Alert 'dust-critical' "Al pagador le queda muy poco DUST: $(Format-Number $dust). Pronto no podrá pagar envíos ni bonos."
  } elseif ($dust -lt $DustWarning) {
    New-Alert 'dust-low' "Al pagador le queda poco DUST: $(Format-Number $dust). El aviso salta por debajo de $(Format-Number $DustWarning)."
  }
}

# Counters that only go up while the payer runs (they restart at 0 with it) merged with the log lines, which survive a
# restart. Returns @{ Alerts; LostFees; EarlyWrong } with the new baselines to store.
function Get-EventAlerts($Findings, $Health, $State, [string]$PayerStartedAt) {
  $alerts = @()
  $restarted = ($State.payerStartedAt -ne $PayerStartedAt)
  $lost = $null; $wrong = $null; $newLost = 0; $newWrong = 0; $queue = 0
  if ($Health -and $Health.ready -eq $true) {
    $lost = [int]$Health.lostFees.count
    $wrong = [int]$Health.earlyAnswersWrong
    $queue = [int]$Health.queueLength
    $baseLost = 0; $baseWrong = 0
    if (-not $restarted) { $baseLost = [int]$State.lostFees; $baseWrong = [int]$State.earlyWrong }
    $newLost = [Math]::Max(0, $lost - $baseLost)
    $newWrong = [Math]::Max(0, $wrong - $baseWrong)
  }
  $n = [Math]::Max($newLost, $Findings.LostFee)
  if ($n -gt 0) {
    $alerts += New-Alert 'lost-fee' "El pagador ha pagado $n operaciones que no se aplicaron (tarifa perdida). No debería ocurrir: guarde el registro con docker compose logs payer." -Repeat 'always'
  }
  $n = [Math]::Max($newWrong, $Findings.EarlyWrong)
  if ($n -gt 0) {
    $alerts += New-Alert 'early-wrong' "El pagador dio por hechos $n envíos que al final no se confirmaron. Guarde el registro con docker compose logs payer." -Repeat 'always'
  }
  if ($Findings.IndexerLies -gt 0) {
    $alerts += New-Alert 'indexer-lies' 'El indexador ha dado claves distintas para direcciones que ya tenía, o ha dejado de darlas. El servidor sigue usando las primeras. Guarde el registro con docker compose logs server y avise al equipo.' -Repeat 'always'
  }
  if ($Findings.UnknownCircuit -gt 0) {
    $alerts += New-Alert 'unknown-circuit' 'El contrato del registro tiene circuitos o claves que este servidor no conoce, o se ha cambiado sin aviso. Las apps se niegan a usarlo. Si usted no ha hecho ese cambio, alguien tiene las claves de mantenimiento: pare el servidor, guarde el registro con docker compose logs server y avise al equipo.' -Repeat 'always'
  } elseif ($Findings.Maintenance -gt 0) {
    $alerts += New-Alert 'maintenance' 'Se ha aplicado una actualización de mantenimiento al contrato del registro. Si la ha hecho usted, no hay nada que hacer. Si no, alguien tiene las claves de mantenimiento: guarde el registro con docker compose logs server y avise al equipo.' -Repeat 'always'
  }
  if ($Findings.Fallible -gt 0) {
    $alerts += New-Alert 'fallible' "El servidor ha rechazado $($Findings.Fallible) operaciones de un tipo que no debería llegar (fallible-transcript). Anote la hora para revisarlo." -Repeat 'always'
  }
  $parts = @()
  if ($queue -ge $QueueAlertAt) { $parts += "La cola del pagador tiene $queue operaciones esperando, el máximo es $PayerMaxQueue." }
  if ($Findings.Busy -gt 0) { $parts += "El servidor ha rechazado $($Findings.Busy) peticiones por estar ocupado y los usuarios han visto «inténtelo más tarde»." }
  if ($parts.Count -gt 0) { $alerts += New-Alert 'queue' ($parts -join ' ') }
  if ($Findings.HourlyCap -gt 0) {
    $alerts += New-Alert 'hourly-cap' 'El pagador ha llegado a su límite de gasto por hora y deja de pagar un rato. Puede ser mucho uso o un abuso.'
  }
  if ($Findings.DailyCap -gt 0) {
    $alerts += New-Alert 'daily-cap' 'El pagador ha llegado a su límite de gasto de 24 horas y no paga nada más hasta que baje. Puede ser mucho uso o un abuso.'
  } elseif ($Findings.DailyHalf -gt 0) {
    $alerts += New-Alert 'daily-half' 'El pagador ya ha gastado la mitad de su límite de 24 horas: el ritmo de gasto es alto. Puede ser mucho uso o un abuso.'
  }
  foreach ($name in @($Findings.GlobalCaps)) {
    $what = if ($GlobalCapNames.ContainsKey($name)) { $GlobalCapNames[$name] } else { $name }
    $alerts += New-Alert "global-cap-$name" "El servidor ha llegado a un tope compartido por todos los usuarios ($what) y durante un rato rechaza esas peticiones a todos. Puede ser mucho uso o un abuso."
  }
  foreach ($gate in @($Findings.PowRaised.Keys)) {
    $what = if ($PowGateNames.ContainsKey($gate)) { $PowGateNames[$gate] } else { $gate }
    $alerts += New-Alert "pow-$gate" "El servidor está muy cargado ($what) y pide a las apps un trabajo de cálculo antes de atenderlas (nivel $($Findings.PowRaised[$gate])). Los usuarios legítimos esperan unos segundos más. Baja solo, un nivel por hora tranquila. Puede ser mucho uso o un abuso."
  }
  if ($Findings.SnapshotFailed -gt 0) {
    $alerts += New-Alert 'snapshot-failed' 'El servidor no ha podido guardar su copia diaria de los buzones. Vea el motivo con: docker compose logs server'
  }
  return @{ Alerts = $alerts; LostFees = $lost; EarlyWrong = $wrong }
}

function Get-RegistryAlerts($Count) {
  if ($null -ne $Count -and [int]$Count -gt $RegistryLimit) {
    New-Alert 'registry' "El registro ya tiene $(Format-Number $Count) direcciones, más de $RegistryLimit. Conviene revisar la capacidad del servidor." -Repeat 'daily'
  }
}

# The newest daily folder and the last line of backup.log (written by backup.ps1).
function Get-BackupAlerts([string]$Folder, [DateTime]$NowUtc, [DateTime]$InstalledUtc) {
  if (-not $Folder) {
    return New-Alert 'backup-none' 'La copia de seguridad diaria no está configurada. Ejecute install-tasks.ps1 como indica la guía.'
  }
  $newest = $null
  if (Test-Path -LiteralPath $Folder) {
    $newest = Get-ChildItem -LiteralPath $Folder -Directory | Where-Object { $_.Name -match '^\d{4}-\d{2}-\d{2}$' } |
      Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
  }
  $last = ''
  $log = Join-Path $Folder 'backup.log'
  if (Test-Path -LiteralPath $log) { $last = [string](Get-Content -LiteralPath $log -Tail 1 -Encoding UTF8) }
  if ($last -match '^\S+ ERROR ') {
    return New-Alert 'backup-failed' "La última copia de seguridad ha fallado. El motivo está en backup.log, en $Folder."
  }
  if ($last -match '^\S+ STALE ') {
    return New-Alert 'backup-stale' 'La copia de seguridad se ha hecho, pero la copia de los buzones que deja el servidor tiene más de 26 horas. Compruebe que el servidor está en marcha.'
  }
  if ($null -eq $newest) {
    if (($NowUtc - $InstalledUtc).TotalHours -gt $BackupMaxAgeHours) {
      return New-Alert 'backup-old' "Todavía no hay ninguna copia de seguridad en $Folder."
    }
    return
  }
  $age = ($NowUtc - $newest.LastWriteTimeUtc).TotalHours
  if ($age -gt $BackupMaxAgeHours) {
    New-Alert 'backup-old' "La última copia de seguridad es de hace $([int]$age) horas. Debería hacerse cada noche."
  }
}

function Get-DiskAlerts([string]$BackupFolder) {
  $checks = @(@{ Drive = $env:SystemDrive; Min = $SystemDiskMinGB })
  if ($BackupFolder) {
    $root = [IO.Path]::GetPathRoot($BackupFolder).TrimEnd('\')
    if ($root -and $root -ne $env:SystemDrive) { $checks += @{ Drive = $root; Min = $BackupDiskMinGB } }
  }
  foreach ($c in $checks) {
    $disk = Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='$($c.Drive)'" -ErrorAction SilentlyContinue
    if ($disk -and ($disk.FreeSpace / 1GB) -lt $c.Min) {
      New-Alert "disk-$($c.Drive)" "Queda poco espacio en el disco $($c.Drive) ($([Math]::Round($disk.FreeSpace / 1GB, 1).ToString($Es)) GB libres)."
    }
  }
}

# Which alerts to show now: 'always' every run, 'once' the first time, 'every6h' and 'daily' when not shown for that
# long. Marks the ones returned as shown in $Shown (key -> ISO time).
function Select-AlertsToShow($Alerts, [hashtable]$Shown, [DateTime]$NowUtc) {
  $slack = 5  # minutes: a run every 10 min must not miss the 6 h mark by a few seconds
  foreach ($a in $Alerts) {
    $last = $null
    if ($Shown.ContainsKey($a.Key)) { $last = [DateTime]::Parse($Shown[$a.Key], $null, [Globalization.DateTimeStyles]::RoundtripKind) }
    $show = switch ($a.Repeat) {
      'always' { $true }
      'once' { $null -eq $last }
      'daily' { $null -eq $last -or ($NowUtc - $last).TotalMinutes -ge (24 * 60 - $slack) }
      default { $null -eq $last -or ($NowUtc - $last).TotalMinutes -ge ($RepeatHours * 60 - $slack) }
    }
    if ($show) {
      $Shown[$a.Key] = $NowUtc.ToString('o')
      $a
    }
  }
}

function Read-State([string]$File) {
  $s = @{ lastRun = $null; lastBoot = $null; registry = $null; lostFees = 0; earlyWrong = 0; payerStartedAt = $null; shown = @{} }
  if (Test-Path -LiteralPath $File) {
    try {
      $j = Get-Content -LiteralPath $File -Raw -Encoding UTF8 | ConvertFrom-Json
      foreach ($p in $j.PSObject.Properties) { if ($p.Name -ne 'shown') { $s[$p.Name] = $p.Value } }
      if ($j.shown) { foreach ($p in $j.shown.PSObject.Properties) { $s.shown[$p.Name] = [string]$p.Value } }
    } catch { }
  }
  return $s
}

function Invoke-Docker([string[]]$Arguments, [string]$StdIn = $null, [int]$TimeoutSec = 30) {
  Invoke-Native -Exe $script:DockerExe -Arguments $Arguments -StdIn $StdIn -TimeoutSec $TimeoutSec
}

function Get-ContainerState([string]$Container) {
  $r = Invoke-Docker @('inspect', '--format', '"{{json .State}}"', $Container)
  if ($r.Code -ne 0) { return $null }
  return $r.Out | ConvertFrom-Json
}

# Dot-sourced (tests): only the functions above.
if ($MyInvocation.InvocationName -eq '.') { return }

# ======================================================================================================================
$ErrorActionPreference = 'Stop'
$script:DockerExe = Get-DockerExe
$nowUtc = (Get-Date).ToUniversalTime()
$stateFile = Join-Path $WatchDir 'state.json'
$alertLog = Join-Path $WatchDir 'alerts.log'
$paused = Test-Path -LiteralPath (Join-Path $WatchDir 'PAUSA')
$config = Get-WatchConfig $WatchDir
$state = Read-State $stateFile
$alerts = @()

$bootUtc = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime()
$bootKey = $bootUtc.ToString('yyyy-MM-ddTHH:mm')
$rebooted = ($state.lastBoot -and $state.lastBoot -ne $bootKey)
if ($rebooted) {
  $alerts += New-Alert "reboot-$bootKey" 'El ordenador se ha reiniciado y nada de NightMail arranca solo. Abra Docker Desktop y arranque a mano el pagador y después el servidor, como cada día.' -Repeat 'once'
}
$since = if ($state.lastRun) { [string]$state.lastRun } else { $nowUtc.AddMinutes(-10).ToString('yyyy-MM-ddTHH:mm:ssZ') }

$info = Invoke-Docker @('info', '--format', '"{{.ServerVersion}}"')
if ($info.Code -ne 0) {
  if (-not $rebooted) {
    $alerts += New-Alert 'docker-down' 'Docker Desktop no está en marcha. NightMail no funciona hasta que lo abra y arranque a mano el pagador y el servidor.'
  }
} else {
  $states = @{}
  foreach ($svc in $Containers.Keys) {
    $states[$svc] = Get-ContainerState $Containers[$svc]
    $alerts += @(Get-ContainerAlerts $svc $states[$svc] $bootUtc)
  }
  $alerts += @(Get-PrecheckAlerts (Get-ContainerState $Precheck) $bootUtc)

  $health = $null
  $payer = $states['payer']
  $payerStartedAt = $null
  if ($payer -and $payer.Status -eq 'running') {
    $payerStartedAt = [string]$payer.StartedAt
    $probe = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'payer-health.cjs') -Raw -Encoding UTF8
    $r = Invoke-Docker @('exec', '-i', $Containers['payer'], 'node', '-') -StdIn $probe -TimeoutSec 20
    if ($r.Code -eq 0) { try { $health = $r.Out | ConvertFrom-Json } catch { $health = $null } }
    $alerts += @(Get-PayerAlerts $health (ConvertFrom-DockerTime $payer.StartedAt) $nowUtc)
  }

  $logs = @{}
  foreach ($svc in 'payer', 'server') {
    $logs[$svc] = ''
    if ($states[$svc]) {
      $r = Invoke-Docker @('logs', '--since', $since, $Containers[$svc]) -TimeoutSec 60
      if ($r.Code -eq 0) { $logs[$svc] = $r.Out + "`n" + $r.Err }
    }
  }
  $findings = Get-LogFindings $logs['payer'] $logs['server']
  $events = Get-EventAlerts $findings $health $state $payerStartedAt
  $alerts += @($events.Alerts)
  if ($null -ne $events.LostFees) {
    $state.lostFees = $events.LostFees
    $state.earlyWrong = $events.EarlyWrong
    $state.payerStartedAt = $payerStartedAt
  }
  if ($null -ne $findings.Registry) { $state.registry = $findings.Registry }
  $alerts += @(Get-RegistryAlerts $state.registry)
}

$installedUtc = $nowUtc
if ($config -and $config.InstalledAt) { $installedUtc = [DateTime]::Parse($config.InstalledAt, $null, [Globalization.DateTimeStyles]::RoundtripKind).ToUniversalTime() }
$backupFolder = $null
if ($config) { $backupFolder = $config.BackupFolder }
$alerts += @(Get-BackupAlerts $backupFolder $nowUtc $installedUtc)
$alerts += @(Get-DiskAlerts $backupFolder)
$alerts = @($alerts | Where-Object { $null -ne $_ })

# Log every alert, then show the due ones (none while paused, only the pause reminder).
$stamp = (Get-Date).ToString('yyyy-MM-dd HH:mm')
$mark = if ($paused) { ' [en pausa]' } else { '' }
foreach ($a in $alerts) { "$stamp$mark $($a.Text)" | Add-Content -LiteralPath $alertLog -Encoding UTF8 }
if ($paused) {
  $toShow = @(Select-AlertsToShow @(New-Alert 'paused' 'La vigilancia de NightMail está en pausa porque existe el archivo PAUSA. Bórrelo cuando vuelva a arrancar el servidor.' -Repeat 'daily' -Note) $state.shown $nowUtc)
} else {
  $toShow = @(Select-AlertsToShow $alerts $state.shown $nowUtc)
}
if ($toShow.Count -gt $MaxToastsPerRun) {
  $rest = $toShow.Count - ($MaxToastsPerRun - 1)
  $toShow = @($toShow[0..($MaxToastsPerRun - 2)]) + @(New-Alert 'more' "Hay $rest avisos más. Están todos en alerts.log, en la carpeta de vigilancia.")
}
foreach ($a in $toShow) {
  $title = if ($a.Note) { 'NightMail' } else { 'NightMail: aviso' }
  if ($DryRun) { Write-Output "[$title] $($a.Text)" } else { Show-Toast $title $a.Text -Reminder:(-not $a.Note) }
}
if ($DryRun -and $toShow.Count -eq 0) { Write-Output "Sin avisos nuevos ($($alerts.Count) en total esta vez)." }

# Forget alerts not shown for 8 days, then save.
foreach ($k in @($state.shown.Keys)) {
  $t = [DateTime]::Parse($state.shown[$k], $null, [Globalization.DateTimeStyles]::RoundtripKind)
  if (($nowUtc - $t).TotalDays -gt 8) { $state.shown.Remove($k) }
}
$state.lastRun = $nowUtc.ToString('yyyy-MM-ddTHH:mm:ssZ')
$state.lastBoot = $bootKey
$state | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $stateFile -Encoding UTF8
