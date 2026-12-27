# Checks that a release executable gives away nothing about the computer or the account that built it:
# no user folder (\Users\..., /home/...), no Cargo or rustup path, not the name of the account running this.
# Used by build.ps1 -ForRelease right after building and by release-sums.ps1 before hashing; also by hand:
#
#   powershell -ExecutionPolicy Bypass -File tools\dev\check-release-exe.ps1 -Exe <file>
#
# Looks in the bytes as plain text (UTF-8/ASCII) and as UTF-16 (Windows strings), ignoring case. Exit 0 when clean,
# 1 when something was found (each finding is printed with its offset, never more than the matching words).
param(
    [Parameter(Mandatory = $true)][string]$Exe
)
$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { Write-Host "ERROR: no file $Exe"; exit 1 }
$bytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Exe).ProviderPath)

$needles = [System.Collections.Generic.List[string]]::new()
foreach ($n in @('\Users\', '/Users/', '/home/', 'C:\Users', '.cargo\registry', '.cargo/registry', '.rustup')) {
    $needles.Add($n)
}
# The account running this script, and its profile folder: the usual builder.
foreach ($n in @($env:USERNAME, $env:USERPROFILE, $env:HOME)) {
    if ($n -and $n.Length -ge 3 -and -not $needles.Contains($n)) { $needles.Add($n) }
}

# Latin-1 maps every byte to one character, so offsets stay byte offsets.
$latin1 = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
# The dictionary built into Brotli (RFC 7932, appendix A) runs common words together, "usuario" among them, which is
# also the name of many Spanish accounts. Only those two exact runs are blanked, keeping the offsets.
foreach ($run in @('mensajeusuariotrabajo', 'contactousuariosprograma')) {
    $latin1 = $latin1.Replace($run, '.' * $run.Length)
}
$utf16 = @(
    [System.Text.Encoding]::Unicode.GetString($bytes),
    [System.Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1)
)

$found = 0
foreach ($needle in $needles) {
    $hits = @()
    $at = $latin1.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase)
    if ($at -ge 0) { $hits += "text at byte $at" }
    for ($i = 0; $i -lt 2; $i++) {
        $at = $utf16[$i].IndexOf($needle, [StringComparison]::OrdinalIgnoreCase)
        if ($at -ge 0) { $hits += "UTF-16 at byte $(2 * $at + $i)" }
    }
    if ($hits.Count -gt 0) {
        $found++
        Write-Host "FOUND '$needle': $($hits -join ', ')"
    }
}
if ($found -gt 0) {
    Write-Host ("ERROR: $Exe carries paths or names of the computer that built it. Build from neutral folders, for example " +
        "the repository in C:\nm\nightmail, -TargetDir C:\nm\target and `$env:CARGO_HOME = 'C:\nm\cargo', and check that " +
        'the build was a release one (build.ps1 -ForRelease).')
    exit 1
}
Write-Host "$Exe carries no user folder, Cargo or rustup path, or account name."
exit 0
