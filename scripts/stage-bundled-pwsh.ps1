# Stage the portable PowerShell 7 payload into src-tauri/tools/powershell.
#
# Why: on clean Windows machines pwsh resolves to the Microsoft Store app
# execution alias, which restricted-token sandboxes cannot activate; Codex then
# falls back to Windows PowerShell 5.1. Bundling a real, unpackaged pwsh.exe in
# the installer lets sandbox shell discovery pick it instead (see
# codex-rs/shell-command/src/shell_detect.rs: bundled_powershell_candidate).
#
# The payload is downloaded once at build time (not committed to git), pinned
# by version + SHA256, and extracted under src-tauri/tools/powershell/, which
# tauri.conf.json maps into the installer resources as tools/powershell/.
# Re-running is idempotent: an existing pwsh.exe short-circuits the download.
# Override the source with $env:WQ_PWSH_ZIP_URL (e.g. an internal mirror).
$ErrorActionPreference = 'Stop'

$Version = '7.5.13'
$ZipName = "PowerShell-$Version-win-x64.zip"
$Url = if ($env:WQ_PWSH_ZIP_URL) { $env:WQ_PWSH_ZIP_URL } else {
    "https://github.com/PowerShell/PowerShell/releases/download/v$Version/$ZipName"
}
$ExpectedSha256 = '120b8f0b04f3b3f6e8c351ddbe568bf596cdca15eeb2ecb7e724060051a36d65'
$ExpectedSize = 118431142

$RepoRoot = Split-Path -Parent $PSScriptRoot
$DestDir = Join-Path $RepoRoot 'src-tauri\tools\powershell'
$PwshExe = Join-Path $DestDir 'pwsh.exe'

if (Test-Path -LiteralPath $PwshExe) {
    Write-Host "bundled pwsh already staged: $PwshExe"
} else {
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    $ZipPath = Join-Path $RepoRoot "src-tauri\tools\$ZipName"
    if (-not (Test-Path -LiteralPath $ZipPath)) {
        Write-Host "downloading $Url ..."
        Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing
    }

    $size = (Get-Item -LiteralPath $ZipPath).Length
    if ($size -ne $ExpectedSize) {
        throw "unexpected zip size $size (expected $ExpectedSize): $ZipPath"
    }
    $actual = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $ExpectedSha256) {
        throw "sha256 mismatch for $ZipPath`n  actual:   $actual`n  expected: $ExpectedSha256"
    }
    Write-Host 'sha256 ok, extracting ...'
    Expand-Archive -LiteralPath $ZipPath -DestinationPath $DestDir -Force
    Remove-Item -LiteralPath $ZipPath -Force
}

if (-not (Test-Path -LiteralPath $PwshExe)) {
    throw "pwsh.exe missing after extraction: $PwshExe"
}
& $PwshExe --version
Write-Host "bundled pwsh staged: $PwshExe"

# Mirror next to the cargo-run app-server (codex-rs\target\debug\codex.exe) so the
# same-directory fallback in shell_detect works even when the server is started
# by hand (or restarted with r in the dev popup, which inherits no new env).
# Best-effort: only when target\debug already exists, only when pwsh is missing
# there; a cargo clean wipes it and the next staging run re-mirrors.
$DebugDir = Join-Path $RepoRoot 'codex-rs\target\debug'
$MirrorDir = Join-Path $DebugDir 'tools\powershell'
if ((Test-Path -LiteralPath $DebugDir) -and -not (Test-Path -LiteralPath (Join-Path $MirrorDir 'pwsh.exe'))) {
    Write-Host "mirroring bundled pwsh next to cargo-run app-server: $MirrorDir"
    New-Item -ItemType Directory -Force -Path $MirrorDir | Out-Null
    Copy-Item -Path (Join-Path $DestDir '*') -Destination $MirrorDir -Recurse -Force
}
