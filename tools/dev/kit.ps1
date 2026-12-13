# Builds the portable kit: a folder (and its zip) that runs NightMail on preprod on a Windows PC without Node or the
# repository. Only Docker Desktop (for the local proof server) and WebView2 are needed there.
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\kit.ps1 -KeyFile <file with NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID>
#              [-Exe <nightmail-desktop.exe already built>] [-TargetDir <cargo target folder>] [-OutDir <folder>]
#              [-NoZip]
#
# -TargetDir is passed to build.ps1 (a separate folder lets the kit build while the development window is open).
#
# Kit layout (the app finds the sidecar next to its executable, SidecarConfig::packaged in supervisor.rs):
#   NightMail.exe                 the app, built by build.ps1 -ForRelease (release build with the app's Blockfrost key)
#   node\node.exe                 official Node.js, pinned by SHA-256
#   sidecar\index.mjs             the sidecar and @nightmail/midnight bundled by rolldown (kit-sidecar.rolldown.mjs)
#   sidecar\node_modules\         the sidecar's production dependencies as installed from the lockfile, plus
#                                 @nightmail\contracts\managed (registry, token and stamp) without the operator-only keys
#   iniciar.ps1, Iniciar NightMail.cmd   the start script (Docker + WebView2 checks, local proof server, the app)
#   SHA256SUMS.txt                every file of the kit (sha256sum -c format)
#
# Requires what build.ps1 requires when -Exe is not given, and npm ci in this checkout with contracts\managed compiled
# (copied from WSL: the Compact compiler does not run on Windows). Downloads Node.js from nodejs.org only (cached in
# .data\kit\cache). The key file is only passed to build.ps1, never read here.
param(
    [string]$KeyFile = '',
    [string]$Exe = '',
    [string]$TargetDir = '',
    [string]$OutDir = '',
    [switch]$NoZip
)
$ErrorActionPreference = 'Stop'

# Node.js pinned: version and SHA-256 of node-v<version>-win-x64.zip from https://nodejs.org/dist/v<version>/SHASUMS256.txt
$NodeVersion = '24.22.1'
$NodeZipSha256 = 'd2046d28c2c3dcd211ac5145c0bf30e2047ef9dfb306693c8c6e2eccd8b95fa5'
# Fingerprint of the contracts the preprod image expects (infra/preprod/docker-compose.yml, NIGHTMAIL_EXPECTED_CONTRACT_KEYS).
$ExpectedContractKeys = 'aaf809d45ef42525133f21f26fb15c8ee76aa6b4ff4e4b8effa9fc64567b2912'
# Proving keys the app never uses: issueBono and setPrice are the operator's circuits. The app proves registerMailbox,
# createAlias and buyBono, and the faucet proves the token's mint, so those stay. Every .verifier stays.
$OperatorOnlyProvers = @('registry\keys\issueBono.prover', 'registry\keys\setPrice.prover')

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Version = (Get-Content -Raw (Join-Path $Repo 'apps\desktop\src-tauri\tauri.conf.json') | ConvertFrom-Json).version
$KitName = "NightMail-$Version-preprod"
if (-not $OutDir) { $OutDir = Join-Path $Repo '.data\kit' }
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$Kit = Join-Path $OutDir $KitName
$Cache = Join-Path $Repo '.data\kit\cache'

function Fail([string]$msg) { Write-Host "ERROR: $msg"; exit 1 }
function Step([string]$msg) { Write-Host "== $msg" }

# Fingerprint of a managed folder's verifier keys, as tools/dev/contract-keys.sh computes it: the files of
# managed/*/keys/*.verifier concatenated in C (ordinal) order of their paths, then SHA-256.
function Get-ContractKeys([string]$managed) {
    # Only the contracts deployed on chain: SendStamp (managed\stamp) never is.
    $files = @(Get-ChildItem -LiteralPath $managed -Directory | Where-Object { $_.Name -in @('registry', 'token') } | ForEach-Object {
        Get-ChildItem -LiteralPath (Join-Path $_.FullName 'keys') -Filter '*.verifier' -File -ErrorAction SilentlyContinue
    } | ForEach-Object { "$($_.Directory.Parent.Name)/keys/$($_.Name)" })
    if ($files.Count -eq 0) { return '' }
    [Array]::Sort($files, [StringComparer]::Ordinal)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    foreach ($f in $files) {
        $bytes = [System.IO.File]::ReadAllBytes((Join-Path $managed $f))
        $sha.TransformBlock($bytes, 0, $bytes.Length, $null, 0) | Out-Null
    }
    $sha.TransformFinalBlock([byte[]]@(), 0, 0) | Out-Null
    return ([BitConverter]::ToString($sha.Hash) -replace '-', '').ToLowerInvariant()
}

# Copies a folder with robocopy; $exclude are extra robocopy arguments (/XD, /XF).
function Copy-Tree([string]$from, [string]$to, [string[]]$exclude = @()) {
    & robocopy.exe $from $to /E /R:1 /W:1 /NFL /NDL /NJH /NJS /NP @exclude | Out-Null
    if ($LASTEXITCODE -ge 8) { Fail "copying $from to $to failed (robocopy $LASTEXITCODE)" }
}

# 0. Checks before doing anything.
$Managed = Join-Path $Repo 'contracts\managed'
$sourceKeys = Get-ContractKeys $Managed
if ($sourceKeys -ne $ExpectedContractKeys) {
    Fail "contracts\managed has the fingerprint '$sourceKeys', not the preprod one $ExpectedContractKeys. Copy the compiled contracts from WSL (contracts/managed)."
}
$rolldown = Join-Path $Repo 'node_modules\.bin\rolldown.cmd'
if (-not (Test-Path -LiteralPath $rolldown)) { Fail 'node_modules\.bin\rolldown.cmd is missing: run npm ci in this checkout.' }
if (Get-Process -Name 'NightMail' -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Kit\*" }) {
    Fail "the app of the kit in $Kit is open: close it first."
}

# 1. The app.
if ($Exe) {
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Fail "$Exe does not exist." }
    $Exe = (Resolve-Path -LiteralPath $Exe).Path
} else {
    if (-not $KeyFile) { Fail 'pass -KeyFile (the file with NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID) or -Exe.' }
    Step 'Building the app (build.ps1 -ForRelease)'
    if (-not $TargetDir) {
        $TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $Repo 'apps\desktop\src-tauri\target' }
    }
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'build.ps1') -ForRelease -KeyFile $KeyFile -TargetDir $TargetDir
    if ($LASTEXITCODE -ne 0) { Fail 'build.ps1 failed.' }
    $Exe = Join-Path $TargetDir 'release\nightmail-desktop.exe'
}

# 2. Node.js, verified against the pinned SHA-256 (also when it comes from the cache).
New-Item -ItemType Directory -Force $Cache | Out-Null
$nodeZipName = "node-v$NodeVersion-win-x64.zip"
$nodeZip = Join-Path $Cache $nodeZipName
if (-not (Test-Path -LiteralPath $nodeZip)) {
    Step "Downloading $nodeZipName from nodejs.org"
    $partial = "$nodeZip.part"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -Uri "https://nodejs.org/dist/v$NodeVersion/$nodeZipName" -OutFile $partial -UseBasicParsing
    Move-Item -Force $partial $nodeZip
}
$nodeHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $nodeZip).Hash.ToLowerInvariant()
if ($nodeHash -ne $NodeZipSha256) {
    Remove-Item -Force -LiteralPath $nodeZip
    Fail "$nodeZipName has SHA-256 $nodeHash, not the pinned $NodeZipSha256 (deleted from the cache)."
}

# 3. A clean kit folder.
Step "Kit folder $Kit"
if (Test-Path -LiteralPath $Kit) { Remove-Item -Recurse -Force -LiteralPath $Kit }
$Sidecar = Join-Path $Kit 'sidecar'
New-Item -ItemType Directory -Force (Join-Path $Kit 'node'), $Sidecar | Out-Null
Copy-Item -LiteralPath $Exe -Destination (Join-Path $Kit 'NightMail.exe')

Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($nodeZip)
try {
    foreach ($name in @('node.exe', 'LICENSE')) {
        $entry = $zip.Entries | Where-Object { $_.FullName -eq "node-v$NodeVersion-win-x64/$name" } | Select-Object -First 1
        if (-not $entry) { Fail "$name not found in $nodeZipName." }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Kit "node\$name"), $true)
    }
} finally {
    $zip.Dispose()
}

# 4. The sidecar bundle.
Step 'Bundling the sidecar (rolldown)'
$env:NIGHTMAIL_KIT_SIDECAR_OUT = Join-Path $Sidecar 'index.mjs'
Push-Location $Repo
try {
    & cmd.exe /c "`"$rolldown`" -c tools\dev\kit-sidecar.rolldown.mjs" | Out-Null
    $code = $LASTEXITCODE
} finally {
    Pop-Location
    Remove-Item Env:NIGHTMAIL_KIT_SIDECAR_OUT -ErrorAction SilentlyContinue
}
if ($code -ne 0 -or -not (Test-Path -LiteralPath (Join-Path $Sidecar 'index.mjs'))) { Fail "rolldown failed ($code)." }

# 5. The sidecar's production dependencies, as npm installed them from the lockfile. Each package is copied without
# its own node_modules (nested packages are listed on their own), types or source maps. Our workspace packages are
# not copied: @nightmail/midnight is in the bundle and the contracts come next.
Step 'Copying the sidecar dependencies (npm ls --omit=dev)'
# The lockfile itself leaves out a few packages that only the light-client path of @substrate/connect would load
# (smoldot, @polkadot-api/substrate-client): npm ls reports them as missing, in the repository too, and the sidecar
# never loads them. Only "missing" reports of those two packages are shown and accepted; any other problem (another
# missing package, a package that does not match the lockfile) stops the kit.
$npmErr = Join-Path $env:TEMP "nightmail-kit-npm-ls-$PID.txt"
Push-Location $Repo
try {
    $listed = @(& cmd.exe /c "npm ls --omit=dev --all --parseable -w apps/midnight-sidecar 2>`"$npmErr`"")
    $code = $LASTEXITCODE
} finally {
    Pop-Location
}
$problems = @(Get-Content -LiteralPath $npmErr -ErrorAction SilentlyContinue | Where-Object { $_ -match '^npm error ' -and $_ -notmatch '^npm error (code ELSPROBLEMS|A complete log|\s*C:\\)' })
Remove-Item -Force -LiteralPath $npmErr -ErrorAction SilentlyContinue
$notMissing = @($problems | Where-Object { $_ -notmatch '^npm error missing: (smoldot|@polkadot-api/substrate-client)@' })
if ($code -ne 0 -and ($notMissing.Count -gt 0 -or $problems.Count -eq 0)) {
    $notMissing | ForEach-Object { Write-Host $_ }
    Fail "npm ls reports a problem in node_modules (exit $code): run npm ci and try again."
}
$problems | ForEach-Object { Write-Host "Accepted (also missing in the repository): $($_ -replace '^npm error missing: ', '')" }
$roots = @((Join-Path $Repo 'node_modules'), (Join-Path $Repo 'apps\midnight-sidecar\node_modules')) | ForEach-Object { "$_\" }
$copied = 0
foreach ($p in ($listed | Sort-Object -Unique)) {
    $root = $roots | Where-Object { $p.StartsWith($_, [StringComparison]::OrdinalIgnoreCase) } | Select-Object -First 1
    if (-not $root) { continue }  # the workspace itself
    $rel = $p.Substring($root.Length)
    if ($rel -like '@nightmail\*') { continue }
    Copy-Tree $p (Join-Path $Sidecar "node_modules\$rel") @('/XD', 'node_modules', '/XF', '*.map', '*.d.ts', '*.d.mts', '*.d.cts')
    $copied++
}
if ($copied -lt 20) { Fail "only $copied packages found by npm ls: is node_modules installed?" }

# 6. The compiled contracts the app uses, without the operator's proving keys; same fingerprint as preprod.
Step 'Copying the compiled contracts'
$contracts = Join-Path $Sidecar 'node_modules\@nightmail\contracts'
New-Item -ItemType Directory -Force $contracts | Out-Null
Copy-Item -LiteralPath (Join-Path $Repo 'contracts\package.json') -Destination $contracts
foreach ($c in @('registry', 'token', 'stamp')) {
    Copy-Tree (Join-Path $Managed $c) (Join-Path $contracts "managed\$c")
}
foreach ($k in $OperatorOnlyProvers) { Remove-Item -Force -LiteralPath (Join-Path $contracts "managed\$k") }
$kitKeys = Get-ContractKeys (Join-Path $contracts 'managed')
if ($kitKeys -ne $ExpectedContractKeys) { Fail "the kit's contracts have the fingerprint '$kitKeys', not $ExpectedContractKeys." }
Write-Host "Contract keys fingerprint: $kitKeys"

# 7. The start script (UTF-8 with BOM, so Windows PowerShell reads its accents) and its double-click launcher (CRLF).
$utf8Bom = New-Object System.Text.UTF8Encoding($true)
$start = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'kit\iniciar.ps1'), [System.Text.Encoding]::UTF8) -replace "`r?`n", "`r`n"
[System.IO.File]::WriteAllText((Join-Path $Kit 'iniciar.ps1'), $start, $utf8Bom)
$cmd = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'kit\iniciar.cmd')) -replace "`r?`n", "`r`n"
[System.IO.File]::WriteAllText((Join-Path $Kit 'Iniciar NightMail.cmd'), $cmd, (New-Object System.Text.UTF8Encoding($false)))

# 8. SHA256SUMS.txt of every file (paths with /, as sha256sum -c reads them).
Step 'Writing SHA256SUMS.txt'
$sums = Get-ChildItem -LiteralPath $Kit -Recurse -File | ForEach-Object {
    $rel = $_.FullName.Substring($Kit.Length + 1) -replace '\\', '/'
    "$((Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant())  $rel"
} | Sort-Object
[System.IO.File]::WriteAllLines((Join-Path $Kit 'SHA256SUMS.txt'), [string[]]$sums)

$files = @(Get-ChildItem -LiteralPath $Kit -Recurse -File)
$mb = [math]::Round(($files | Measure-Object Length -Sum).Sum / 1MB)
Write-Host "Kit: $Kit ($($files.Count) files, $mb MB)"

# 9. The zip, with the kit folder inside.
if (-not $NoZip) {
    Step 'Zipping'
    $zipPath = Join-Path $OutDir "$KitName.zip"
    if (Test-Path -LiteralPath $zipPath) { Remove-Item -Force -LiteralPath $zipPath }
    [System.IO.Compression.ZipFile]::CreateFromDirectory($Kit, $zipPath, [System.IO.Compression.CompressionLevel]::Optimal, $true)
    $zipHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash.ToLowerInvariant()
    Write-Host "Zip: $zipPath ($([math]::Round((Get-Item -LiteralPath $zipPath).Length / 1MB)) MB), SHA-256 $zipHash"
}
