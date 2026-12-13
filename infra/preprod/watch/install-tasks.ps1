# NightMail preprod: set up the watch and the daily backup on the server PC. Run it once in a normal PowerShell
# (not as administrator), from the folder the scripts are in:
#
#   powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\install-tasks.ps1 -BackupFolder D:\nightmail-backups -BackupRecipient age1...
#
# -BackupRecipient is the public key the backups are encrypted to (README, "Backup key"). Its
# secret key never comes to this PC. Without it the daily backup writes nothing and reports an ERROR. Running the
# script again without it keeps the one already set.
#
# It creates the backup folder (readable only by this Windows user), writes config.json next to the scripts and
# registers two scheduled tasks for this user, which only run while the user is signed in (as Docker Desktop):
#   "NightMail vigilancia"  watch.ps1 every 10 minutes and 3 minutes after signing in
#   "NightMail copia"       backup.ps1 every day at 04:00 (or as soon as possible if the PC was off at that time)
# Running it again replaces both tasks and the backup folder setting. It never starts or stops a container.
#
# Remove both tasks:  Unregister-ScheduledTask -TaskName 'NightMail vigilancia', 'NightMail copia' -Confirm:$false
param(
  [Parameter(Mandatory = $true, HelpMessage = 'Folder for the daily backups, for example D:\nightmail-backups')]
  [string]$BackupFolder,
  [string]$BackupRecipient
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not [IO.Path]::IsPathRooted($BackupFolder) -or -not ([IO.Path]::GetPathRoot($BackupFolder) -match '^[A-Za-z]:\\$')) {
  throw "Give a full folder path with its drive letter, for example D:\nightmail-backups (got: $BackupFolder)"
}
$BackupFolder = $BackupFolder.TrimEnd('\')
$drive = [IO.Path]::GetPathRoot($BackupFolder)
if (-not (Test-Path -LiteralPath $drive)) { throw "The drive $drive does not exist on this PC." }
if ($drive.TrimEnd('\') -eq $env:SystemDrive) {
  Write-Warning "The backups will be on $drive, the same disk as Windows and Docker. A second disk is safer if this PC has one."
}

New-Item -ItemType Directory -Force -Path $BackupFolder | Out-Null
icacls $BackupFolder /inheritance:r /grant:r "${env:USERNAME}:(OI)(CI)F" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "icacls failed on $BackupFolder" }

if (-not $BackupRecipient) {
  $old = Get-WatchConfig $PSScriptRoot
  if ($old -and $old.BackupRecipient) { $BackupRecipient = $old.BackupRecipient }
}
if ($BackupRecipient -and $BackupRecipient -notmatch '^age1[02-9ac-hj-np-z]{58}$') {
  throw "The backup key must be an age public key, age1 and 58 more letters and digits (got: $BackupRecipient)"
}
if (-not $BackupRecipient) { Write-Warning 'No backup key (-BackupRecipient): the daily backup will report ERROR and write nothing until one is set.' }
$config = [ordered]@{ BackupFolder = $BackupFolder; BackupRecipient = $BackupRecipient; InstalledAt = (Get-Date).ToUniversalTime().ToString('o') }
$config | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $PSScriptRoot $ConfigFileName) -Encoding UTF8

$user = "$env:USERDOMAIN\$env:USERNAME"
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited

# conhost --headless: no window flashes every 10 minutes.
function New-ScriptAction([string]$Script) {
  $file = Join-Path $PSScriptRoot $Script
  New-ScheduledTaskAction -Execute 'conhost.exe' -WorkingDirectory $PSScriptRoot `
    -Argument "--headless powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$file`""
}

$every10 = New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 10)
$atLogon = New-ScheduledTaskTrigger -AtLogOn -User $user
$atLogon.Delay = 'PT3M'
$watchSettings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -AllowStartIfOnBatteries `
  -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 5)
Register-ScheduledTask -TaskName 'NightMail vigilancia' -Description 'Avisos del servidor NightMail de preprod (solo lee, no arranca nada).' `
  -Action (New-ScriptAction 'watch.ps1') -Trigger $every10, $atLogon -Principal $principal -Settings $watchSettings -Force | Out-Null

$daily = New-ScheduledTaskTrigger -Daily -At '04:00'
$backupSettings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -AllowStartIfOnBatteries `
  -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 1)
Register-ScheduledTask -TaskName 'NightMail copia' -Description 'Copia diaria de los buzones de NightMail de preprod (sin claves).' `
  -Action (New-ScriptAction 'backup.ps1') -Trigger $daily -Principal $principal -Settings $backupSettings -Force | Out-Null

Get-ScheduledTask -TaskName 'NightMail vigilancia', 'NightMail copia' | Format-Table TaskName, State -AutoSize
Show-Toast 'NightMail' "La vigilancia y la copia diaria están instaladas. Las copias se guardarán en $BackupFolder."
Write-Output "Done. Backups go to $BackupFolder. A test notification should be on the screen now."
