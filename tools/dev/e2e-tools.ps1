# Installs the tools for the desktop security tests (apps/desktop/e2e/security) in .data\e2e-tools, which is not
# committed and which robocopy /MIR leaves alone:
#   bin\tauri-driver.exe            tauri-driver, pinned version, built with cargo
#   edgedriver\msedgedriver.exe     Microsoft's WebView2 driver, the SAME version as the WebView2 installed here
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\e2e-tools.ps1
#
# Run it again after Windows updates WebView2: the driver must match it (e2e-security.ps1 says so when it does not).
# The driver is only kept if its Authenticode signature is valid and Microsoft's.
param([string]$ToolsDir = '')

$ErrorActionPreference = 'Stop'
$TauriDriverVersion = '2.2.0'
$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $ToolsDir) { $ToolsDir = Join-Path $Repo '.data\e2e-tools' }
New-Item -ItemType Directory -Force $ToolsDir | Out-Null

. (Join-Path $PSScriptRoot 'e2e-webview2.ps1')
$webview = Get-WebView2Version
if (-not $webview) { Write-Host 'ERROR: WebView2 is not installed.'; exit 1 }

# tauri-driver
$driver = Join-Path $ToolsDir 'bin\tauri-driver.exe'
# tauri-driver has no --version: the version installed is noted next to it.
$marker = Join-Path $ToolsDir 'bin\tauri-driver.version'
$have = if ((Test-Path $driver) -and (Test-Path $marker)) { (Get-Content $marker -Raw).Trim() } else { '' }
if ($have -ne $TauriDriverVersion) {
    Write-Host "Installing tauri-driver $TauriDriverVersion..."
    # cargo writes its progress to stderr; with $ErrorActionPreference = 'Stop' PowerShell would take it for an error.
    $ErrorActionPreference = 'Continue'
    & cargo install tauri-driver --version $TauriDriverVersion --locked --force --root $ToolsDir 2>&1 | Select-Object -Last 2 | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0) { Write-Host 'ERROR: cargo install tauri-driver failed.'; exit 1 }
    Set-Content -Path $marker -Value $TauriDriverVersion -Encoding ascii
} else {
    Write-Host "tauri-driver ${TauriDriverVersion}: already installed."
}

# msedgedriver, the version of the installed WebView2
$edgeDir = Join-Path $ToolsDir 'edgedriver'
$edge = Join-Path $edgeDir 'msedgedriver.exe'
$haveEdge = if (Test-Path $edge) { (Get-Item $edge).VersionInfo.ProductVersion } else { '' }
if ($haveEdge -ne $webview) {
    Write-Host "Downloading msedgedriver $webview (WebView2 $webview)..."
    $tmp = Join-Path $ToolsDir "edgedriver-$webview.tmp"
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    New-Item -ItemType Directory $tmp | Out-Null
    $zip = Join-Path $tmp 'edgedriver_win64.zip'
    Invoke-WebRequest -UseBasicParsing -Uri "https://msedgedriver.microsoft.com/$webview/edgedriver_win64.zip" -OutFile $zip
    Expand-Archive -Path $zip -DestinationPath (Join-Path $tmp 'x')
    $new = Join-Path $tmp 'x\msedgedriver.exe'
    $sig = Get-AuthenticodeSignature $new
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch '^CN=Microsoft Corporation,') {
        Remove-Item -Recurse -Force $tmp
        Write-Host "ERROR: msedgedriver's signature is not a valid Microsoft one ($($sig.Status)). Not installed."
        exit 1
    }
    if ((Get-Item $new).VersionInfo.ProductVersion -ne $webview) {
        Remove-Item -Recurse -Force $tmp
        Write-Host 'ERROR: the downloaded msedgedriver is not the requested version. Not installed.'
        exit 1
    }
    Remove-Item -Recurse -Force $edgeDir -ErrorAction SilentlyContinue
    Move-Item (Join-Path $tmp 'x') $edgeDir
    Remove-Item -Recurse -Force $tmp
} else {
    Write-Host "msedgedriver ${webview}: already installed."
}
Write-Host "Tools ready in $ToolsDir (WebView2 $webview)."
