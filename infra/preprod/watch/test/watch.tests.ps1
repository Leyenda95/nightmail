# Plain tests of watch.ps1's reading logic (no Docker, no notification). Windows PowerShell 5.1:
#   powershell -ExecutionPolicy Bypass -File infra\preprod\watch\test\watch.tests.ps1
# Exit 0 when every check passes.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\watch.ps1')

$script:failed = 0
$script:passed = 0
function Check([string]$Name, [bool]$Ok) {
  if ($Ok) { $script:passed++ } else { $script:failed++; Write-Output "FAIL $Name" }
}
$now = [DateTime]::Parse('2026-12-10T12:00:00Z', $null, [Globalization.DateTimeStyles]::AdjustToUniversal)
$boot = $now.AddDays(-2)
$all = New-Object System.Collections.ArrayList   # every alert text produced, for the style check

function Keep($alerts) { foreach ($a in @($alerts)) { if ($a) { [void]$all.Add($a) } }; return ,@($alerts | Where-Object { $_ }) }

# ---- Logs (lines as the payer and the server print them) ----
$payerLog = @'
[payer] NIGHT 1000, DUST 48211.2 (12 spendable coin(s))
[payer] WARN lost fee: relay:FailFallible, 1234567 DUST units, tx 00ab (the node log has the reason)
[payer] WARN relay: hourly DUST cap reached, not paying
[payer] WARN half of the daily DUST cap spent (500 of 1000 DUST in 24 h)
[payer] WARN relay: daily DUST cap reached, not paying
[payer] WARN relay: ANSWERED AS INCLUDED BUT THE FINAL RESULT IS FailEntirely (tx 00cd): the client was told it succeeded
[payer] WARN lost fee: issue:FailFallible, 99 DUST units, tx 00ef (the node log has the reason)
'@
$serverLog = @'
2026-12-10T11:51:00Z [mail] registry sync: chain head is block 1200 with 640 address(es), 0 to sync
[mail] relayer: refused, not-relayable (fallible-transcript)
[mail] relayer: refused, busy (retry in 30 s)
[mail] relayer: refused, rate-limited (retry in 3600 s)
[mail] registry sync: block 1201, 3 new address(es), 643 in total (state of 81234 bytes)
[mail] relayer: refused, not-relayable (fallible-transcript)
[mail] registry sync: block 1202, 200 new address(es), 843 in total (state of 99999 bytes)
[mail] warn registry: the indexer contradicts the index: block 1203, 0 address(es) missing and 1 with other keys; the index keeps what it saw first
[mail] warn storage: snapshot to /app/.data/server/preprod/snapshots/x.sqlite failed (ENOSPC)
[mail] WARN limits: global cap reached, issuer-free-signups (30 per hour)
[mail] WARN limits: global cap reached, deliver-attempts (1200 per hour)
[mail] WARN limits: global cap reached, issuer-free-signups (30 per hour)
[mail] WARN limits: global cap reached, some-new-cap (5 per minute)
[mail] WARN limits: proof of work raised, deliver (level 1, effort 64)
[mail] WARN limits: proof of work raised, relay (level 1, effort 64)
[mail] WARN limits: proof of work raised, deliver (level 2, effort 256)
[mail] INFO limits: proof of work lowered, deliver (level 1, effort 64)
'@
$f = Get-LogFindings $payerLog $serverLog
Check 'lost fee lines' ($f.LostFee -eq 2)
Check 'early wrong lines' ($f.EarlyWrong -eq 1)
Check 'hourly cap lines' ($f.HourlyCap -eq 1)
Check 'daily cap lines' ($f.DailyCap -eq 1 -and $f.DailyHalf -eq 1)
Check 'fallible lines' ($f.Fallible -eq 2)
Check 'busy lines (not rate-limited)' ($f.Busy -eq 1)
Check 'snapshot failed' ($f.SnapshotFailed -eq 1)
Check 'indexer contradiction' ($f.IndexerLies -eq 1 -and (Get-LogFindings '' '').IndexerLies -eq 0)
Check 'no maintenance in ordinary logs' ($f.Maintenance -eq 0 -and $f.UnknownCircuit -eq 0)
$fm = Get-LogFindings '' @'
[mail] warn registry: MAINTENANCE UPDATE of the contract: block 1300; if the operator did not send it, the maintenance keys are compromised
[mail] warn registry: THE CONTRACT IS NOT THE KNOWN ONE: block 1300, unknown circuit(s) rekey; apps refuse to use it
[mail] warn registry: THE CONTRACT IS NOT THE KNOWN ONE: block 1301, unknown circuit(s) rekey; apps refuse to use it
'@
Check 'maintenance update and unknown circuits' ($fm.Maintenance -eq 1 -and $fm.UnknownCircuit -eq 2)
Check 'registry: last count wins' ($f.Registry -eq 843)
Check 'global caps: each name once, in order' ((@($f.GlobalCaps) -join ',') -eq 'issuer-free-signups,deliver-attempts,some-new-cap')
Check 'no global cap in empty logs' (@((Get-LogFindings '' '').GlobalCaps).Count -eq 0)
Check 'pow raised: each route once, highest level' ((@($f.PowRaised.Keys) -join ',') -eq 'deliver,relay' -and $f.PowRaised['deliver'] -eq 2)
Check 'no pow in empty logs' ((Get-LogFindings '' '').PowRaised.Count -eq 0)
$f2 = Get-LogFindings '' "[mail] registry sync: chain head is block 9 with 12 address(es), 3 to sync"
Check 'registry from startup line' ($f2.Registry -eq 12)
Check 'empty logs' ((Get-LogFindings '' '').LostFee -eq 0 -and $null -eq (Get-LogFindings '' '').Registry)

# ---- DUST ----
Check 'dust 50,000' ((ConvertTo-WholeDust '50000123456789012345') -eq 50000)
Check 'dust below 1' ((ConvertTo-WholeDust '999999999999999') -eq 0)

# ---- Payer /health (JSON as the payer serves it) ----
$started = $now.AddHours(-2)
$h = '{"ready":true,"dustCoins":12,"dustBalance":"4321000000000000000","queueLength":3,"lostFees":{"count":0,"dust":"0","byCause":{}},"dustSpentLastHour":{"relay":"0","purchase":"0","mint":"0","issue":"0"},"dustCapPerHour":{"relay":"100000000000000000","purchase":"50000000000000000","mint":"10000000000000000","issue":"50000000000000000"},"issuesInFlight":0,"earlyAnswersWrong":0,"earlyAnswersUnconfirmed":0,"contract":null}' | ConvertFrom-Json
$a = Keep (Get-PayerAlerts $h $started $now)
Check 'dust low warning' ($a.Count -eq 1 -and $a[0].Key -eq 'dust-low' -and $a[0].Text -match '4\.321')
$h.dustBalance = '900000000000000000'
$a = Keep (Get-PayerAlerts $h $started $now)
Check 'dust critical' ($a.Count -eq 1 -and $a[0].Key -eq 'dust-critical')
$h.dustBalance = '60000000000000000000'; $h.dustCoins = 0
$a = Keep (Get-PayerAlerts $h $started $now)
Check 'no coins is critical' ($a.Count -eq 1 -and $a[0].Key -eq 'dust-critical')
$h.dustCoins = 5
Check 'dust fine' (@(Get-PayerAlerts $h $started $now).Count -eq 0)
$notReady = '{"ready":false}' | ConvertFrom-Json
Check 'not ready, just started' (@(Get-PayerAlerts $notReady $now.AddMinutes(-10) $now).Count -eq 0)
$a = Keep (Get-PayerAlerts $notReady $now.AddMinutes(-45) $now)
Check 'not ready after 30 min' ($a.Count -eq 1 -and $a[0].Key -eq 'payer-not-ready')
$noCoins = '{"ready":false,"dustCoins":0,"dustBalance":"0","queueLength":0}' | ConvertFrom-Json
$a = Keep (Get-PayerAlerts $noCoins $now.AddMinutes(-45) $now)
Check 'not ready with 0 coins after 30 min is critical' ($a.Count -eq 1 -and $a[0].Key -eq 'dust-critical')
Check 'not ready with 0 coins, just started' (@(Get-PayerAlerts $noCoins $now.AddMinutes(-10) $now).Count -eq 0)
$a = Keep (Get-PayerAlerts $null $now.AddMinutes(-45) $now)
Check 'probe failed' ($a.Count -eq 1 -and $a[0].Key -eq 'payer-probe')

# ---- Counters + logs ----
$state = @{ lostFees = 1; earlyWrong = 0; payerStartedAt = 'T1' }
$h.lostFees.count = 3; $h.earlyAnswersWrong = 0; $h.queueLength = 16
$none = Get-LogFindings '' ''
$e = Get-EventAlerts $none $h $state 'T1'
$keys = @($e.Alerts | ForEach-Object Key)
Keep $e.Alerts | Out-Null
Check 'lost fee increase 1 -> 3' (($e.Alerts | Where-Object Key -eq 'lost-fee').Text -match ' 2 ')
Check 'queue at 16' ($keys -contains 'queue')
Check 'new baseline stored' ($e.LostFees -eq 3)
$h.lostFees.count = 1; $h.queueLength = 15
$e = Get-EventAlerts $none $h @{ lostFees = 3; earlyWrong = 0; payerStartedAt = 'T1' } 'T2'
Check 'payer restarted: count from 0' (($e.Alerts | Where-Object Key -eq 'lost-fee').Text -match ' 1 ')
Check 'queue 15: no alert' (-not (@($e.Alerts | ForEach-Object Key) -contains 'queue'))
$h.lostFees.count = 2
$e = Get-EventAlerts $none $h @{ lostFees = 3; earlyWrong = 0; payerStartedAt = 'T1' } 'T1'
Check 'counter lower, same start: no alert' (-not (@($e.Alerts | ForEach-Object Key) -contains 'lost-fee'))
$em = Get-EventAlerts $fm $null @{ lostFees = 0; earlyWrong = 0; payerStartedAt = $null } $null
Keep $em.Alerts | Out-Null
$mkeys = @($em.Alerts | ForEach-Object Key)
Check 'unknown circuits: one alert, the stronger one' (($mkeys -contains 'unknown-circuit') -and -not ($mkeys -contains 'maintenance'))
$fo = Get-LogFindings '' '[mail] warn registry: MAINTENANCE UPDATE of the contract: block 1300; if the operator did not send it, the maintenance keys are compromised'
$eo = Get-EventAlerts $fo $null @{ lostFees = 0; earlyWrong = 0; payerStartedAt = $null } $null
Keep $eo.Alerts | Out-Null
Check 'a maintenance update alone is reported as such' (@($eo.Alerts | ForEach-Object Key) -contains 'maintenance')
$e = Get-EventAlerts $f $null @{ lostFees = 0; earlyWrong = 0; payerStartedAt = $null } $null
Keep $e.Alerts | Out-Null
$keys = @($e.Alerts | ForEach-Object Key)
Check 'logs alone: lost fee, early wrong, fallible, busy, cap, snapshot' (
  ($keys -contains 'lost-fee') -and ($keys -contains 'early-wrong') -and ($keys -contains 'fallible') -and
  ($keys -contains 'queue') -and ($keys -contains 'hourly-cap') -and ($keys -contains 'snapshot-failed'))
Check 'payer down: no baseline change' ($null -eq $e.LostFees)
$capKeys = @($e.Alerts | Where-Object { $_.Key -like 'global-cap-*' } | ForEach-Object Key)
Check 'one global cap alert per cap name' (($capKeys -join ',') -eq 'global-cap-issuer-free-signups,global-cap-deliver-attempts,global-cap-some-new-cap')
$cap = $e.Alerts | Where-Object Key -eq 'global-cap-issuer-free-signups'
Check 'global cap alert names what, in plain words' ($cap -and $cap.Text -match '\(bonos gratis\)' -and $cap.Repeat -eq 'every6h')
$powKeys = @($e.Alerts | Where-Object { $_.Key -like 'pow-*' } | ForEach-Object Key)
Check 'one pow alert per route' (($powKeys -join ',') -eq 'pow-deliver,pow-relay')
$powAlert = $e.Alerts | Where-Object Key -eq 'pow-deliver'
Check 'pow alert says what and the level' ($powAlert.Text -match '\(envíos de correo\)' -and $powAlert.Text -match 'nivel 2' -and $powAlert.Repeat -eq 'every6h')
Check 'no pow alert without the log line' (-not (@((Get-EventAlerts $none $null @{ lostFees = 0; earlyWrong = 0; payerStartedAt = $null } $null).Alerts | ForEach-Object Key) -like 'pow-*'))
Check 'unknown cap name shown as is' (($e.Alerts | Where-Object Key -eq 'global-cap-some-new-cap').Text -match '\(some-new-cap\)')
Check 'no global cap alert without the log line' (-not (@((Get-EventAlerts $none $null @{ lostFees = 0; earlyWrong = 0; payerStartedAt = $null } $null).Alerts | ForEach-Object Key) -like 'global-cap*'))
Check 'fallible count in text' (($e.Alerts | Where-Object Key -eq 'fallible').Text -match ' 2 ')

# ---- Registry ----
Check 'registry 800: no alert' (@(Get-RegistryAlerts 800).Count -eq 0)
$a = Keep (Get-RegistryAlerts 843)
Check 'registry 843: daily alert' ($a.Count -eq 1 -and $a[0].Repeat -eq 'daily')

# ---- Containers (docker inspect .State) ----
function St([string]$Json) { $Json | ConvertFrom-Json }
$fin = $now.AddMinutes(-20).ToString('yyyy-MM-ddTHH:mm:ss.123456789Z')
$a = Keep (Get-ContainerAlerts 'server' (St "{`"Status`":`"exited`",`"ExitCode`":69,`"OOMKilled`":false,`"FinishedAt`":`"$fin`"}") $boot)
Check 'server exit 69' ($a.Count -eq 1 -and $a[0].Text -match 'Midnight no ha respondido en una hora' -and $a[0].Key -eq 'down-server')
$a = Keep (Get-ContainerAlerts 'payer' (St "{`"Status`":`"exited`",`"ExitCode`":78,`"OOMKilled`":false,`"FinishedAt`":`"$fin`"}") $boot)
Check 'payer exit 78' ($a[0].Text -match 'configuración')
$a = Keep (Get-ContainerAlerts 'payer' (St "{`"Status`":`"exited`",`"ExitCode`":1,`"OOMKilled`":false,`"FinishedAt`":`"$fin`"}") $boot)
Check 'payer exit 1' ($a[0].Text -match 'error inesperado')
$a = Keep (Get-ContainerAlerts 'payer' (St "{`"Status`":`"exited`",`"ExitCode`":137,`"OOMKilled`":true,`"FinishedAt`":`"$fin`"}") $boot)
Check 'payer out of memory' ($a[0].Text -match 'sin memoria')
$a = Keep (Get-ContainerAlerts 'caddy' (St "{`"Status`":`"exited`",`"ExitCode`":0,`"OOMKilled`":false,`"FinishedAt`":`"$fin`"}") $boot)
Check 'exit 0: one quiet note' ($a[0].Note -and $a[0].Repeat -eq 'once')
$old = $boot.AddMinutes(-5).ToString('yyyy-MM-ddTHH:mm:ss.1Z')
Check 'stopped before the restart: nothing' (@(Get-ContainerAlerts 'payer' (St "{`"Status`":`"exited`",`"ExitCode`":255,`"FinishedAt`":`"$old`"}") $boot).Count -eq 0)
$a = Keep (Get-ContainerAlerts 'payer' (St '{"Status":"running","Health":{"Status":"unhealthy"}}') $boot)
Check 'unhealthy' ($a[0].Key -eq 'unhealthy-payer')
Check 'running starting: nothing' (@(Get-ContainerAlerts 'payer' (St '{"Status":"running","Health":{"Status":"starting"}}') $boot).Count -eq 0)
Check 'running without healthcheck: nothing' (@(Get-ContainerAlerts 'caddy' (St '{"Status":"running"}') $boot).Count -eq 0)
$a = Keep (Get-ContainerAlerts 'proof-server' $null $boot)
Check 'missing container' ($a[0].Key -eq 'down-proof-server')
$a = Keep (Get-ContainerAlerts 'payer' (St '{"Status":"created","ExitCode":0}') $boot)
Check 'created, not started' ($a[0].Text -match 'precheck')
$a = Keep (Get-PrecheckAlerts (St "{`"Status`":`"exited`",`"ExitCode`":1,`"FinishedAt`":`"$fin`"}") $boot)
Check 'precheck failed' ($a.Count -eq 1)
Check 'precheck ok' (@(Get-PrecheckAlerts (St "{`"Status`":`"exited`",`"ExitCode`":0,`"FinishedAt`":`"$fin`"}") $boot).Count -eq 0)

# ---- Repeat rules ----
$shown = @{}
$list = @((New-Alert 'dust-low' 'x'), (New-Alert 'fallible' 'y' -Repeat 'always'), (New-Alert 'stop-1' 'z' -Repeat 'once'))
Check 'first run shows all' (@(Select-AlertsToShow $list $shown $now).Count -eq 3)
Check '10 min later: only always' (@(Select-AlertsToShow $list $shown $now.AddMinutes(10)).Count -eq 1)
Check '6 h later: 6h one again' (@(Select-AlertsToShow $list $shown $now.AddHours(6)).Count -eq 2)
$d = @(New-Alert 'registry' 'r' -Repeat 'daily')
$shown = @{}
Select-AlertsToShow $d $shown $now | Out-Null
Check 'daily not after 6 h' (@(Select-AlertsToShow $d $shown $now.AddHours(6)).Count -eq 0)
Check 'daily after 24 h' (@(Select-AlertsToShow $d $shown $now.AddHours(24)).Count -eq 1)

# ---- Backups ----
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("nm-watch-test-" + [guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
try {
  $a = Keep (Get-BackupAlerts $null $now $now)
  Check 'backup not configured' ($a[0].Key -eq 'backup-none')
  Check 'no backup yet, just installed' (@(Get-BackupAlerts $tmp $now $now.AddHours(-2)).Count -eq 0)
  $a = Keep (Get-BackupAlerts $tmp $now $now.AddHours(-30))
  Check 'no backup after 26 h' ($a[0].Key -eq 'backup-old')
  $dir = New-Item -ItemType Directory (Join-Path $tmp '2026-12-10')
  $dir.LastWriteTimeUtc = $now.AddHours(-8)
  Check 'fresh backup' (@(Get-BackupAlerts $tmp $now $now.AddDays(-5)).Count -eq 0)
  $dir.LastWriteTimeUtc = $now.AddHours(-30)
  $a = Keep (Get-BackupAlerts $tmp $now $now.AddDays(-5))
  Check 'backup 30 h old' ($a[0].Key -eq 'backup-old' -and $a[0].Text -match '30 horas')
  '2026-12-10T04:00:03 ERROR docker exit 1: no server snapshot' | Set-Content (Join-Path $tmp 'backup.log')
  $a = Keep (Get-BackupAlerts $tmp $now $now.AddDays(-5))
  Check 'backup failed' ($a[0].Key -eq 'backup-failed')
  '2026-12-10T04:00:03 STALE 2026-12-10 files=4 snapshot-age=40h' | Set-Content (Join-Path $tmp 'backup.log')
  Check 'backup stale' ((Get-BackupAlerts $tmp $now $now.AddDays(-5)).Key -eq 'backup-stale')
} finally {
  Remove-Item -Recurse -Force $tmp
}

# ---- backup.ps1: the onion key check stays an ERROR while the keys differ, not only the first day ----
$k = Get-OnionKeyCheck 'aaa  correo' $null $null
Check 'onion keys: first copy, nothing to compare' (-not $k.Changed)
$k = Get-OnionKeyCheck 'aaa  correo' $null 'aaa  correo'
Check 'onion keys: same as yesterday' (-not $k.Changed)
$k = Get-OnionKeyCheck 'bbb  correo' $null 'aaa  correo'
Check 'onion keys: changed today, yesterday is the reference' ($k.Changed -and $k.Reference -eq 'aaa  correo')
# The next day: yesterday's copy has the new keys, but the kept reference still has the old ones.
$k = Get-OnionKeyCheck 'bbb  correo' 'aaa  correo' 'bbb  correo'
Check 'onion keys: still an error the next day' ($k.Changed -and $k.Reference -eq 'aaa  correo')
$k = Get-OnionKeyCheck 'aaa  correo' 'aaa  correo' 'bbb  correo'
Check 'onion keys: restored (W8), no error' (-not $k.Changed)
$k = Get-OnionKeyCheck $null 'aaa  correo' 'aaa  correo'
Check 'onion keys: no onion folder today is not this check' (-not $k.Changed)

# An empty or blank hash file reads as no hashes, without an error.
$hashTmp = Join-Path ([IO.Path]::GetTempPath()) ("nm-keys-" + [Guid]::NewGuid())
try {
  New-Item -ItemType File -Path $hashTmp | Out-Null
  Check 'onion keys: empty file is no hashes' ($null -eq (Read-KeyHashes $hashTmp))
  Set-Content -LiteralPath $hashTmp -Value "  " -Encoding ASCII
  Check 'onion keys: blank file is no hashes' ($null -eq (Read-KeyHashes $hashTmp))
  Set-Content -LiteralPath $hashTmp -Value "aaa  correo" -Encoding ASCII
  Check 'onion keys: file read and trimmed' ((Read-KeyHashes $hashTmp) -eq 'aaa  correo')
} finally {
  Remove-Item -LiteralPath $hashTmp -Force -ErrorAction SilentlyContinue
}

# ---- aceptar-llaves-onion.ps1: addresses and fingerprints it shows ----
$bk = Join-Path ([IO.Path]::GetTempPath()) ("nm-bk-" + [Guid]::NewGuid())
try {
  foreach ($case in @(@('2026-12-08', 'aaa1111111111111111  correo', 'old.onion'), @('2026-12-09', 'bbb2222222222222222  correo', 'new.onion'))) {
    $dir = Join-Path $bk "$($case[0])\onion\correo"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Set-Content -LiteralPath (Join-Path $dir 'hostname') -Value $case[2] -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $bk "$($case[0])\onion\secret-keys.sha256") -Value $case[1] -Encoding ASCII
  }
  Check 'accept: old addresses found by their hashes' ((Get-OnionAddressesOf $bk 'aaa1111111111111111  correo')['correo'] -eq 'old.onion')
  Check 'accept: new addresses found by their hashes' ((Get-OnionAddressesOf $bk 'bbb2222222222222222  correo')['correo'] -eq 'new.onion')
  Check 'accept: no copy has those hashes' ($null -eq (Get-OnionAddressesOf $bk 'ccc  correo'))
  Check 'accept: fingerprint is the first 16 characters' ((Get-KeyFingerprints 'aaa1111111111111111  correo')['correo'] -eq 'aaa1111111111111')

  # Invoke-AcceptOnionKeys (the script's logic): the s/n answer is injected.
  $expFile = Join-Path $bk $OnionKeysExpectedFile
  $logFile = Join-Path $bk 'backup.log'
  Set-Content -LiteralPath $expFile -Value 'aaa1111111111111111  correo' -Encoding ASCII
  $r = Invoke-AcceptOnionKeys $bk { 'n' } 6>$null
  Check 'accept: n changes nothing' ($r -eq 'declined' -and (Read-KeyHashes $expFile) -eq 'aaa1111111111111111  correo' -and -not (Test-Path -LiteralPath $logFile))
  $r = Invoke-AcceptOnionKeys $bk { '' } 6>$null
  Check 'accept: an empty answer is no' ($r -eq 'declined' -and (Read-KeyHashes $expFile) -eq 'aaa1111111111111111  correo')
  $r = Invoke-AcceptOnionKeys $bk { 's' } 6>$null
  Check 'accept: s rewrites the expected file' ($r -eq 'accepted' -and (Read-KeyHashes $expFile) -eq 'bbb2222222222222222  correo')
  Check 'accept: s logs ACEPTADAS' ((Test-Path -LiteralPath $logFile) -and ((Get-Content -LiteralPath $logFile -Raw) -match ' ACEPTADAS '))
  $k = Get-OnionKeyCheck (Read-KeyHashes (Join-Path $bk '2026-12-09\onion\secret-keys.sha256')) (Read-KeyHashes $expFile) 'aaa1111111111111111  correo'
  Check 'accept: after accepting, the next backup check is not changed' (-not $k.Changed)
  $before = Get-Content -LiteralPath $expFile -Raw
  $r = Invoke-AcceptOnionKeys $bk { throw 'must not ask' } 6>$null
  Check 'accept: already equal exits without changes' ($r -eq 'equal' -and (Get-Content -LiteralPath $expFile -Raw) -eq $before)
  Remove-Item -LiteralPath $expFile
  $r = Invoke-AcceptOnionKeys $bk { throw 'must not ask' } 6>$null
  Check 'accept: no expected file, nothing to accept' ($r -eq 'nothing')
  $threw = $false
  try { Invoke-AcceptOnionKeys (Join-Path $bk 'no-existe') { 's' } 6>$null | Out-Null } catch { $threw = $_.Exception.Message -match 'no existe' }
  Check 'accept: a missing backup folder throws a clear error' $threw
} finally {
  Remove-Item -Recurse -Force $bk -ErrorAction SilentlyContinue
}

# ---- Text style: formal Spanish, never ';', '//' or the long dash ----
$texts = @($all | ForEach-Object Text) + @(
  (New-Alert 'x' 'La vigilancia de NightMail está en pausa porque existe el archivo PAUSA. Bórrelo cuando vuelva a arrancar el servidor.').Text)
$watchSource = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\watch.ps1') -Raw -Encoding UTF8
foreach ($m in [regex]::Matches($watchSource, "New-Alert\s+\S+\s+(['`"])(.*?)\1")) { $texts += $m.Groups[2].Value }
$commonSource = Get-Content -LiteralPath (Join-Path $PSScriptRoot '..\common.ps1') -Raw -Encoding UTF8
foreach ($m in [regex]::Matches($commonSource, "Write-Host\s+'([^']*)'")) { $texts += $m.Groups[1].Value }
$bad = @($texts | Where-Object { $_ -match ';|//|—' })
Check "alert texts without ; // or long dash ($($bad -join ' | '))" ($bad.Count -eq 0)
Check 'alert texts found' ($texts.Count -gt 30)

Write-Output "$script:passed passed, $script:failed failed"
if ($script:failed -gt 0) { exit 1 }
