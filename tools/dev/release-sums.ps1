# Writes SHA256SUMS.txt for the files published with a GitHub release (the exe and, if it is there, the kit zip), so
# whoever downloads them can check them (README, «Check a download»). Then sign it offline (release-sign.sh sign) and
# upload SHA256SUMS.txt and SHA256SUMS.txt.sig with the other files.
#
# Before that it writes THIRD-PARTY-LICENSES.txt there, the licenses of what is built into the exe (app-licenses.mjs):
# they have to be published with it. So run it from the checkout the exe was built from.
#
# Every .exe in the folder is first checked with check-release-exe.ps1: one that names the account or
# the folders of the computer that built it stops here, before anything is hashed.
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\release-sums.ps1 [-Dir <release folder>]
#
# -Dir defaults to ..\nightmail-release\v<version>-alpha next to this checkout (version from tauri.conf.json).
# Hashes every file directly in the folder except SHA256SUMS.txt, its signature and *.log, in sha256sum -c format
# (lowercase hash, two spaces, file name), sorted by name. Prints the result.
param(
    [string]$Dir = ''
)
$ErrorActionPreference = 'Stop'

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $Dir) {
    $Version = (Get-Content -Raw (Join-Path $Repo 'apps\desktop\src-tauri\tauri.conf.json') | ConvertFrom-Json).version
    $Dir = Join-Path (Split-Path $Repo -Parent) "nightmail-release\v$Version-alpha"
}
if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { Write-Host "ERROR: no folder $Dir"; exit 1 }
$Dir = (Resolve-Path -LiteralPath $Dir).Path

& node.exe (Join-Path $PSScriptRoot 'app-licenses.mjs') (Join-Path $Dir 'THIRD-PARTY-LICENSES.txt')
if ($LASTEXITCODE -ne 0) { Write-Host 'ERROR: the licenses of the app could not be written: not hashed.'; exit 1 }

$files = @(Get-ChildItem -LiteralPath $Dir -File |
    Where-Object { $_.Name -ne 'SHA256SUMS.txt' -and $_.Name -ne 'SHA256SUMS.txt.sig' -and $_.Extension -ne '.log' } |
    Sort-Object { $_.Name } -Culture ([Globalization.CultureInfo]::InvariantCulture))
if ($files.Count -eq 0) { Write-Host "ERROR: no files to hash in $Dir"; exit 1 }
foreach ($exe in @($files | Where-Object { $_.Extension -eq '.exe' })) {
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'check-release-exe.ps1') -Exe $exe.FullName
    if ($LASTEXITCODE -ne 0) { Write-Host 'ERROR: not hashed.'; exit 1 }
}

$sums = $files | ForEach-Object {
    "$((Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant())  $($_.Name)"
}
# Plain ASCII with LF endings: sha256sum -c reads it on Linux, and the README's PowerShell check too.
[System.IO.File]::WriteAllText((Join-Path $Dir 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))

Write-Host "$Dir\SHA256SUMS.txt:"
$sums | ForEach-Object { Write-Host "  $_" }
