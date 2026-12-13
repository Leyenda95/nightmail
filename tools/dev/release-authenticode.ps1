# Signs the published exe with a Windows code signing certificate (Authenticode), with a trusted timestamp, and checks
# the result. PENDING: it needs a certificate that has to be bought (OV, or EV for an immediate
# SmartScreen reputation) or an Azure Trusted Signing account. Until then the exe goes out unsigned for Windows, and
# the offline signature of SHA256SUMS.txt (release-sign.sh) is what proves where it comes from.
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\release-authenticode.ps1 -Exe <file> -Thumbprint <SHA-1 of the cert>
#   powershell -ExecutionPolicy Bypass -File tools\dev\release-authenticode.ps1 -Exe <file> -Pfx <file.pfx>
#
# Order for a release: build.ps1 -ForRelease, this script (it changes the exe), kit.ps1 -Exe <signed exe>,
# release-sums.ps1, release-sign.sh sign. Signing after hashing would break SHA256SUMS.txt.
#
# -Thumbprint uses a certificate in the user's store (a hardware token or EV key shows up there); -Pfx asks for the
# file's password (never pass it on the command line: it would stay in the history). Needs signtool.exe from the
# Windows SDK (found in the usual SDK folder or on PATH). The timestamp server is DigiCert's by default; any RFC 3161
# server works (-TimestampUrl).
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$Thumbprint = '',
    [string]$Pfx = '',
    [string]$TimestampUrl = 'http://timestamp.digicert.com'
)
$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "ERROR: no file $Exe"; exit 1 }
if ((-not $Thumbprint) -eq (-not $Pfx)) { Write-Host 'ERROR: pass exactly one of -Thumbprint or -Pfx.'; exit 1 }

$signtool = Get-Command signtool.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1
if (-not $signtool) {
    $signtool = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -ExpandProperty FullName -First 1
}
if (-not $signtool) { Write-Host 'ERROR: signtool.exe not found (install the Windows SDK signing tools).'; exit 1 }

# Never sign an exe that still names the builder (the signature would make it permanent).
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'check-release-exe.ps1') -Exe $Exe
if ($LASTEXITCODE -ne 0) { Write-Host 'ERROR: not signed.'; exit 1 }

$common = @('sign', '/fd', 'SHA256', '/tr', $TimestampUrl, '/td', 'SHA256', '/d', 'NightMail')
if ($Thumbprint) {
    & $signtool @common /sha1 $Thumbprint $Exe
} else {
    $secure = Read-Host -AsSecureString "Password of $Pfx"
    $plain = [Runtime.InteropServices.Marshal]::PtrToStringBSTR([Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure))
    try {
        & $signtool @common /f $Pfx /p $plain $Exe
    } finally {
        $plain = $null
    }
}
if ($LASTEXITCODE -ne 0) { Write-Host 'ERROR: signtool could not sign.'; exit 1 }

& $signtool verify /pa /v $Exe
if ($LASTEXITCODE -ne 0) { Write-Host 'ERROR: the signature does not verify.'; exit 1 }
Write-Host "Signed and verified: $Exe"
