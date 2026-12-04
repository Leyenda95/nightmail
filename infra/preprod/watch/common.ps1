# Shared by watch.ps1, backup.ps1 and install-tasks.ps1 (dot-sourced). Windows PowerShell 5.1.

# Settings written by install-tasks.ps1 next to the scripts.
$ConfigFileName = 'config.json'

function Get-WatchConfig([string]$Dir) {
  $file = Join-Path $Dir $ConfigFileName
  if (-not (Test-Path -LiteralPath $file)) { return $null }
  return Get-Content -LiteralPath $file -Raw -Encoding UTF8 | ConvertFrom-Json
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
