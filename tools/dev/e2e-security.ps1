# Runs the desktop security tests (apps/desktop/e2e/security) against the development build, in its real window.
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\e2e-security.ps1 [-Stack] [-Bin <exe>] [-ToolsDir <folder>]
#
# -Stack adds the reader test (e2e/security/reader.test.ts): a hostile HTML mail sent through the local stack's SMTP
# server (start it in WSL with tools/dev/up.sh) to a mailbox of a profile kept in .data\e2e-security\reader-profile,
# on the local network. The first run creates that mailbox (a free plan from the Issuer); later runs reuse it.
#
# Build first with build.ps1, and install the tools once with e2e-tools.ps1. Each run uses a new empty profile in a
# temporary folder, removed at the end: your profiles are never opened. Close the development window first only if
# you see a lock or port error. Also checks that no URL scheme (deep link) on this PC opens the app.
param(
    [switch]$Stack,
    [string]$WslRepo = '',
    [string]$Bin = '',
    [string]$ToolsDir = ''
)

$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $ToolsDir) { $ToolsDir = Join-Path $Repo '.data\e2e-tools' }
if (-not $Bin) { $Bin = Join-Path $Repo 'apps\desktop\src-tauri\target\debug\nightmail-desktop.exe' }
$driver = Join-Path $ToolsDir 'bin\tauri-driver.exe'
$edge = Join-Path $ToolsDir 'edgedriver\msedgedriver.exe'
if (-not (Test-Path $Bin)) { Write-Host "ERROR: $Bin does not exist. Build first with tools\dev\build.ps1."; exit 1 }
if (-not (Test-Path $driver) -or -not (Test-Path $edge)) { Write-Host 'ERROR: tools missing. Run tools\dev\e2e-tools.ps1 first.'; exit 1 }
. (Join-Path $PSScriptRoot 'e2e-webview2.ps1')
$webview = Get-WebView2Version
if ((Get-Item $edge).VersionInfo.ProductVersion -ne $webview) {
    Write-Host "ERROR: msedgedriver is not the version of WebView2 ($webview). Run tools\dev\e2e-tools.ps1 again."
    exit 1
}

$failed = 0

# Deep links: no URL scheme registered on this PC may start the app.
$schemes = foreach ($root in 'HKCU:\Software\Classes', 'HKLM:\Software\Classes') {
    Get-ChildItem $root -ErrorAction SilentlyContinue | Where-Object { $_.GetValue('URL Protocol') -ne $null } | ForEach-Object {
        $cmd = (Get-ItemProperty (Join-Path $_.PSPath 'shell\open\command') -ErrorAction SilentlyContinue).'(default)'
        if ($cmd -match 'nightmail') { $_.PSChildName }
    }
}
if ($schemes) {
    Write-Host "FAIL deep links: these URL schemes open the app: $($schemes -join ', ')"
    $failed = 1
} else {
    Write-Host 'OK   deep links: no URL scheme opens the app'
}

$logDir = Join-Path $Repo '.data\e2e-security'
New-Item -ItemType Directory -Force $logDir | Out-Null
$BinPath = (Resolve-Path $Bin).Path

# Runs one test file with tauri-driver started on the profile folder $ProfileDir and the extra variables $Vars (they
# reach the app through tauri-driver and msedgedriver). Returns $true when it passed. Closes only what it started.
function Invoke-Phase([string]$ProfileDir, [string]$TestFile, [hashtable]$Vars) {
    $vars = @{ NIGHTMAIL_PROFILE_DIR = $ProfileDir; NIGHTMAIL_E2E_APP = $BinPath } + $Vars
    $saved = @{}
    foreach ($v in $vars.Keys) { $saved[$v] = [Environment]::GetEnvironmentVariable($v); [Environment]::SetEnvironmentVariable($v, $vars[$v]) }
    $started = Get-Date
    $proc = $null
    $ok = $false
    try {
        $proc = Start-Process -FilePath $driver -ArgumentList '--native-driver', $edge -RedirectStandardOutput (Join-Path $logDir 'driver.log') -RedirectStandardError (Join-Path $logDir 'driver.err.log') -WindowStyle Hidden -PassThru
        $ready = $false
        foreach ($i in 1..40) {
            try { Invoke-WebRequest -UseBasicParsing http://127.0.0.1:4444/status -TimeoutSec 1 | Out-Null; $ready = $true; break } catch { Start-Sleep -Milliseconds 250 }
        }
        if (-not $ready) { throw 'tauri-driver did not start (see .data\e2e-security\driver.err.log).' }
        Push-Location (Join-Path $Repo 'apps\desktop')
        try {
            # To the console: anything left in a function's output would become part of what it returns.
            & node --test --test-concurrency=1 $TestFile 2>&1 | Out-Host
            $ok = $LASTEXITCODE -eq 0
        } finally { Pop-Location }
    } finally {
        if ($proc) {
            # The msedgedriver this run started (a child of tauri-driver), then tauri-driver.
            Get-CimInstance Win32_Process -Filter "Name='msedgedriver.exe'" | Where-Object { $_.ParentProcessId -eq $proc.Id } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        }
        # An app window left behind by this phase (started after it began); the development window is older.
        Get-CimInstance Win32_Process -Filter "Name='nightmail-desktop.exe'" | Where-Object { $_.ExecutablePath -eq $BinPath } | ForEach-Object {
            $p = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
            if ($p -and $p.StartTime -gt $started) { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        }
        Start-Sleep -Milliseconds 500
        foreach ($v in $saved.Keys) { [Environment]::SetEnvironmentVariable($v, $saved[$v]) }
    }
    return [bool]$ok
}

# Without servers, on a new empty profile removed at the end.
$profile = Join-Path ([IO.Path]::GetTempPath()) ("nightmail-e2e-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $profile | Out-Null
try {
    if (-not (Invoke-Phase $profile 'e2e/security/security.test.ts' @{})) { $failed = 1 }
} finally {
    Remove-Item -Recurse -Force $profile -ErrorAction SilentlyContinue
}

if ($Stack) {
    # The local network, as window.ps1 opens it: the WSL checkout's run.env (receipt key) and devnet contracts.
    if (-not $WslRepo) {
        $info = (& wsl.exe -e sh -c 'echo $WSL_DISTRO_NAME:$HOME' | Out-String).Trim()
        if ($info -notmatch '^([^:]+):(/.*)$') { Write-Host 'ERROR: could not reach WSL (pass -WslRepo <path>).'; exit 1 }
        $WslRepo = "\\wsl.localhost\$($Matches[1])" + ("$($Matches[2])/nightmail" -replace '/', '\')
    }
    $keyLine = Get-Content (Join-Path $WslRepo '.data\dev\run.env') -ErrorAction SilentlyContinue | Where-Object { $_ -like 'NIGHTMAIL_ISSUER_RECEIPT_KEY=*' } | Select-Object -First 1
    $contracts = Join-Path $WslRepo '.data\operator\undeployed\contracts.json'
    if (-not $keyLine -or -not (Test-Path $contracts)) { Write-Host 'ERROR: the local stack is not running. Start it in WSL with tools/dev/up.sh.'; exit 1 }
    $readerProfile = Join-Path $logDir 'reader-profile'
    New-Item -ItemType Directory -Force $readerProfile | Out-Null
    $vars = @{
        NIGHTMAIL_ISSUER_RECEIPT_KEY = $keyLine.Substring('NIGHTMAIL_ISSUER_RECEIPT_KEY='.Length).Trim()
        NIGHTMAIL_NETWORK = 'undeployed'
        NIGHTMAIL_CONTRACTS_FILE = $contracts
        NIGHTMAIL_SIDECAR_DIR = Join-Path $Repo 'apps\midnight-sidecar'
        NIGHTMAIL_NODE = (Get-Command node.exe).Source
        NIGHTMAIL_E2E_SHOTS = $logDir
    }
    if (-not (Invoke-Phase $readerProfile 'e2e/security/reader.test.ts' $vars)) { $failed = 1 }
}

if ($failed) { Write-Host 'Security tests: FAILED'; exit 1 }
Write-Host 'Security tests: all passed'
