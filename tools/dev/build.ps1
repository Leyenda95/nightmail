# Builds the desktop app on Windows, no installer: a debug build for development, or with -ForRelease the exe that
# is published.
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\build.ps1 [-TargetDir <folder>] [-Jobs <n>]
#              [-KeyFile <file>] [-ForRelease]
#
# -ForRelease: a release build (Cargo profile `release`: optimised, no inspector, no symbols, no PDB, one codegen unit),
# `--locked`, the user's folders replaced in every embedded path (`--remap-path-prefix` for the profile folder,
# CARGO_HOME, the repository and the build folder), the linker's timestamp fixed (/Brepro) and SOURCE_DATE_EPOCH set to
# the last commit's date, so that building the same commit again gives the same exe. Afterwards check-release-exe.ps1
# refuses an exe that still names the account or its folders: C code built by build scripts (OpenSSL, SQLCipher)
# keeps its real paths, so build from neutral folders (e.g. C:\nm\nightmail, -TargetDir C:\nm\target and
# $env:CARGO_HOME = 'C:\nm\cargo'). Then release-sums.ps1, release-sign.sh and, once there is a certificate,
# release-authenticode.ps1.
#
# The app's Blockfrost key (preprod) is embedded at build time by build.rs, from NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID in
# -KeyFile (or NIGHTMAIL_BLOCKFROST_KEY_FILE), else in this checkout's .env. It is the app's own Blockfrost project,
# never the server's BLOCKFROST_PROJECT_ID. Pointing -KeyFile at the WSL checkout's .env
# (\\wsl.localhost\<distro>\home\<user>\nightmail\.env) keeps the key in that one file, never copied here. Without a
# key the build still works and preprod stays offline. -ForRelease refuses to build without a valid key. The key is
# never printed.
#
# Requires Rust (MSVC) 1.92 or later, Node.js 24.12.0 or later, Visual Studio Build Tools, WebView2, Strawberry Perl
# (the OpenSSL build for the encrypted database needs it), npm ci in this checkout, and
# vendor\base-styles (from tools/vendor-base-styles.sh, or copied from a Linux/WSL checkout).
# Always build with the app window closed: a running executable cannot be overwritten.
param(
    [string]$TargetDir = $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { '' }),
    [int]$Jobs = 6,
    [string]$PerlBin = 'C:\Strawberry\perl\bin',
    [string]$KeyFile = $(if ($env:NIGHTMAIL_BLOCKFROST_KEY_FILE) { $env:NIGHTMAIL_BLOCKFROST_KEY_FILE } else { '' }),
    [switch]$ForRelease
)

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
if (-not $TargetDir) { $TargetDir = Join-Path $Repo 'apps\desktop\src-tauri\target' }
if (-not (Test-Path (Join-Path $Repo 'vendor\base-styles'))) {
    Write-Host 'ERROR: vendor\base-styles is missing. Download it with tools/vendor-base-styles.sh or copy it from the Linux or WSL copy.'
    exit 1
}
# Blockfrost key file for build.rs (never read into the output here: only checked). Both variables get their
# previous values back before the script ends, in case it runs in the caller's session.
$PrevKeyFile = $env:NIGHTMAIL_BLOCKFROST_KEY_FILE
$PrevRequire = $env:NIGHTMAIL_REQUIRE_BLOCKFROST_KEY
function Restore-KeyEnv {
    if ($null -eq $PrevKeyFile) { Remove-Item Env:NIGHTMAIL_BLOCKFROST_KEY_FILE -ErrorAction SilentlyContinue } else { $env:NIGHTMAIL_BLOCKFROST_KEY_FILE = $PrevKeyFile }
    if ($null -eq $PrevRequire) { Remove-Item Env:NIGHTMAIL_REQUIRE_BLOCKFROST_KEY -ErrorAction SilentlyContinue } else { $env:NIGHTMAIL_REQUIRE_BLOCKFROST_KEY = $PrevRequire }
}
if ($KeyFile) {
    if (-not (Test-Path -LiteralPath $KeyFile -PathType Leaf)) {
        Write-Host "ERROR: the Blockfrost key file $KeyFile does not exist."
        exit 1
    }
    $env:NIGHTMAIL_BLOCKFROST_KEY_FILE = (Resolve-Path -LiteralPath $KeyFile).ProviderPath
} else {
    Remove-Item Env:NIGHTMAIL_BLOCKFROST_KEY_FILE -ErrorAction SilentlyContinue
}
if ($ForRelease) {
    $file = if ($KeyFile) { $env:NIGHTMAIL_BLOCKFROST_KEY_FILE } else { Join-Path $Repo '.env' }
    # As build.rs: the LAST NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID line counts, and it must hold a project id (letters
    # and digits, 16 to 64, optionally quoted, optionally followed by a comment). The lines stay in variables, never
    # printed.
    $assign = '^\s*(export\s+)?NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID\s*='
    $valid = $assign + '\s*(["''`]?)[A-Za-z0-9]{16,64}\2\s*(#.*)?$'
    $last = if (Test-Path -LiteralPath $file -PathType Leaf) {
        Select-String -LiteralPath $file -Pattern $assign -CaseSensitive | Select-Object -Last 1
    }
    $ok = ($null -ne $last) -and ($last.Line -cmatch $valid)
    $last = $null
    $Matches = $null
    if (-not $ok) {
        Write-Host "ERROR: the release exe needs the app's Blockfrost key: NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID in $file (or pass -KeyFile). Not built."
        Restore-KeyEnv
        exit 1
    }
    # build.rs fails too if it ends up without a key.
    $env:NIGHTMAIL_REQUIRE_BLOCKFROST_KEY = '1'
} else {
    Remove-Item Env:NIGHTMAIL_REQUIRE_BLOCKFROST_KEY -ErrorAction SilentlyContinue
}
if (Test-Path $PerlBin) { $env:PATH = "$PerlBin;$env:PATH" }
$env:CARGO_TARGET_DIR = $TargetDir
$env:CARGO_BUILD_JOBS = "$Jobs"

# Release: reproducible and without the builder's folders (see the header). Every variable set here gets its previous
# value back at the end, as the key variables do.
$BuildProfile = if ($ForRelease) { 'release' } else { 'debug' }
$ReproVars = @('CARGO_ENCODED_RUSTFLAGS', 'SOURCE_DATE_EPOCH')
$PrevRepro = @{}
foreach ($name in $ReproVars) { $PrevRepro[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
function Restore-ReproEnv {
    foreach ($name in $ReproVars) { [Environment]::SetEnvironmentVariable($name, $PrevRepro[$name], 'Process') }
}
if ($ForRelease) {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    # rustc applies the LAST prefix that matches: broadest first.
    $remaps = @()
    foreach ($pair in @(@($env:USERPROFILE, 'C:\user'), @($cargoHome, 'C:\cargo'), @($Repo, 'C:\nightmail'), @($TargetDir, 'C:\target'))) {
        if (-not $pair[0]) { continue }
        $resolved = Resolve-Path -LiteralPath $pair[0] -ErrorAction SilentlyContinue
        $from = if ($resolved) { $resolved.ProviderPath } else { $pair[0] }
        $remaps += "--remap-path-prefix=$from=$($pair[1])"
    }
    $remaps += '-Clink-arg=/Brepro'
    # Cargo's encoded form: arguments separated by 0x1F, so folders with spaces stay whole.
    $env:CARGO_ENCODED_RUSTFLAGS = $remaps -join [char]0x1F
    Push-Location $Repo
    $epoch = (& git log -1 --format=%ct 2>$null | Out-String).Trim()
    Pop-Location
    if ($epoch -match '^\d+$') { $env:SOURCE_DATE_EPOCH = $epoch } else { Remove-Item Env:SOURCE_DATE_EPOCH -ErrorAction SilentlyContinue }
}

$State = Join-Path $Repo '.data\dev'
New-Item -ItemType Directory -Force $State | Out-Null
$log = Join-Path $State 'build.log'
Set-Location (Join-Path $Repo 'apps\desktop')
$t = Get-Date
if ($ForRelease) {
    cmd /c "npx tauri build --no-bundle -- --locked > `"$log`" 2>&1"
} else {
    cmd /c "npx tauri build --debug --no-bundle > `"$log`" 2>&1"
}
$code = $LASTEXITCODE
Restore-KeyEnv
Restore-ReproEnv
$ExePath = Join-Path $TargetDir "$BuildProfile\nightmail-desktop.exe"
Write-Host "Exit $code in $([int]((Get-Date) - $t).TotalSeconds) s. Executable: $ExePath"
Write-Host "Full log: $log"
Get-Content $log -Tail 5
# Whether the key went in, from the size of the file build.rs writes for the core (never its content): the last lines
# of the log may not show build.rs's warning, and a cached build does not repeat it. With several build folders, the
# one whose build script ran last is this build's.
if ($code -eq 0) {
    # Older Cargo: build\nightmail-desktop-<hash>\out; newer Cargo: build\nightmail-desktop\<hash>\out.
    $buildRoot = Join-Path $TargetDir "$BuildProfile\build"
    $keyDirs = @(Get-ChildItem -LiteralPath $buildRoot -Directory -Filter 'nightmail-desktop-*' -ErrorAction SilentlyContinue)
    $keyDirs += @(Get-ChildItem -LiteralPath (Join-Path $buildRoot 'nightmail-desktop') -Directory -ErrorAction SilentlyContinue)
    $embedded = $keyDirs |
        ForEach-Object { Join-Path $_.FullName 'out\blockfrost-key' } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
        ForEach-Object { Get-Item -LiteralPath $_ } |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 |
        ForEach-Object { $_.Length -gt 0 }
    if ($null -eq $embedded) {
        Write-Host 'Blockfrost key: unknown (the build output was not found).'
    } elseif ($embedded) {
        Write-Host 'Blockfrost key: embedded.'
    } else {
        Write-Host 'Blockfrost key: NOT embedded, preprod stays offline. Add NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID to .env or pass -KeyFile.'
    }
    if ($ForRelease) {
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'check-release-exe.ps1') -Exe $ExePath
        if ($LASTEXITCODE -ne 0) { $code = 1 }
    }
}
exit $code
