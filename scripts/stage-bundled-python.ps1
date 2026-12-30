# Stage the bundled portable Python payload into src-tauri/tools/python.
#
# Why: on clean Windows machines there is no python on PATH at all (only the
# Microsoft Store stub), so JY-Compute returns PYTHON_NOT_FOUND, exec `python`
# commands fail, and the bundled office skills cannot run. Shipping the
# official embeddable CPython with the office-skill dependencies preinstalled
# gives every clean machine a working interpreter without touching the system
# environment. Discovery lives in the desktop shell / launcher (JY_PYTHON +
# PATH) and in coderun.rs probe_python (same-directory fallback).
#
# The payload is downloaded once at build time (not committed to git), pinned
# by version + SHA256, and extracted under src-tauri/tools/python/, which
# tauri.conf.json maps into the installer resources as tools/python/.
# Re-running is idempotent: an existing python.exe with the deps importable
# short-circuits the download/install steps.
# Overrides: $env:WQ_PYPI_INDEX_URL (internal PyPI mirror),
#            $env:WQ_PYTHON_ZIP_URL / $env:WQ_UV_ZIP_URL (internal mirrors).
$ErrorActionPreference = 'Stop'
# Native-command stderr (pip warnings, import tracebacks in probes) must not
# abort the script; every native call below checks $LASTEXITCODE explicitly.
# PS 7.4+ honors this switch; on Windows PowerShell 5.1 it is a no-op.
$PSNativeCommandUseErrorActionPreference = $false

$PythonVersion = '3.12.10'
$PythonZipName = "python-$PythonVersion-embed-amd64.zip"
$PythonUrl = if ($env:WQ_PYTHON_ZIP_URL) { $env:WQ_PYTHON_ZIP_URL } else {
    "https://www.python.org/ftp/python/$PythonVersion/$PythonZipName"
}
$PythonExpectedSha256 = '4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3'
$PythonExpectedSize = 11133606

$UvVersion = '0.12.10'
$UvZipName = "uv-$UvVersion-x86_64-pc-windows-msvc.zip"
$UvUrl = if ($env:WQ_UV_ZIP_URL) { $env:WQ_UV_ZIP_URL } else {
    "https://github.com/astral-sh/uv/releases/download/$UvVersion/uv-x86_64-pc-windows-msvc.zip"
}
$UvExpectedSha256 = 'f65744f94072152b1f86ba2aace4d01f1124d9a8ecb235805039e3718c36cac2'
$UvExpectedSize = 16989876

# Office-skill dependency tier (see the skills' Dependencies sections).
# Deliberately NO pandas/numpy (size) and NO markitdown (use bundled uvx on
# demand instead); add a tier by extending this list.
$PinnedDeps = @(
    'openpyxl==3.1.5',
    'python-docx==1.1.2',
    'python-pptx==1.0.2',
    'Pillow==10.4.0',
    'lxml==5.3.0',
    'defusedxml==0.7.1'
)

function Ensure-Zip {
    param([string]$Url, [string]$Path, [long]$ExpectedSize, [string]$ExpectedSha256)
    if (-not (Test-Path -LiteralPath $Path)) {
        Write-Host "downloading $Url ..."
        Invoke-WebRequest -Uri $Url -OutFile $Path -UseBasicParsing
    }
    $size = (Get-Item -LiteralPath $Path).Length
    if ($size -ne $ExpectedSize) {
        throw "unexpected zip size $size (expected $ExpectedSize): $Path"
    }
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $ExpectedSha256) {
        throw "sha256 mismatch for $Path`n  actual:   $actual`n  expected: $ExpectedSha256"
    }
    Write-Host "verified: $Path"
}

$RepoRoot = Split-Path -Parent $PSScriptRoot
$ToolsRoot = Join-Path $RepoRoot 'src-tauri\tools'
$DestDir = Join-Path $ToolsRoot 'python'
$PythonExe = Join-Path $DestDir 'python.exe'
$UvExe = Join-Path $DestDir 'uv.exe'

New-Item -ItemType Directory -Force -Path $DestDir | Out-Null

if (Test-Path -LiteralPath $PythonExe) {
    Write-Host "bundled python already staged: $DestDir"
} else {
    $PythonZip = Join-Path $ToolsRoot $PythonZipName
    Ensure-Zip -Url $PythonUrl -Path $PythonZip -ExpectedSize $PythonExpectedSize -ExpectedSha256 $PythonExpectedSha256
    Write-Host 'extracting embeddable python ...'
    Expand-Archive -LiteralPath $PythonZip -DestinationPath $DestDir -Force
    Remove-Item -LiteralPath $PythonZip -Force
}

if (-not (Test-Path -LiteralPath $UvExe)) {
    $UvZip = Join-Path $ToolsRoot $UvZipName
    Ensure-Zip -Url $UvUrl -Path $UvZip -ExpectedSize $UvExpectedSize -ExpectedSha256 $UvExpectedSha256
    $UvTmp = Join-Path $ToolsRoot 'uv-extract-tmp'
    if (Test-Path -LiteralPath $UvTmp) { Remove-Item -LiteralPath $UvTmp -Recurse -Force }
    Expand-Archive -LiteralPath $UvZip -DestinationPath $UvTmp -Force
    foreach ($name in @('uv.exe', 'uvx.exe', 'uvw.exe')) {
        $src = Join-Path $UvTmp $name
        if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination $DestDir -Force }
    }
    Remove-Item -LiteralPath $UvTmp -Recurse -Force
    Remove-Item -LiteralPath $UvZip -Force
}

# Enable site-packages in the embeddable distribution: uncomment `import site`
# and add Lib\site-packages to the isolated path file.
$Pth = Join-Path $DestDir 'python312._pth'
if (Test-Path -LiteralPath $Pth) {
    $lines = @(Get-Content -LiteralPath $Pth)
    $lines = $lines | ForEach-Object { $_ -replace '^#\s*import site$', 'import site' }
    if ($lines -notcontains 'Lib\site-packages') { $lines += 'Lib\site-packages' }
    Set-Content -LiteralPath $Pth -Value $lines -Encoding Ascii
}

& $PythonExe --version
if ($LASTEXITCODE -ne 0) { throw "bundled python.exe does not run: $PythonExe" }

function Test-PythonCode {
    param([string]$Code)
    $oldPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    & $PythonExe -c $Code 2>$null
    $exitCode = $LASTEXITCODE
    $ErrorActionPreference = $oldPreference
    return $exitCode -eq 0
}
$DepsSmoke = "import openpyxl, docx, pptx, PIL, lxml, defusedxml; print('deps ok')"

# Install the pinned dependency tier only when the import smoke fails, so
# re-runs on a complete staging stay offline and fast.
if (-not (Test-PythonCode $DepsSmoke)) {
    Write-Host 'installing pinned office dependencies (first staging only) ...'
    if (-not (Test-PythonCode "import pip")) {
        $GetPip = Join-Path $ToolsRoot 'get-pip.py'
        $GetPipUrl = 'https://bootstrap.pypa.io/get-pip.py'
        Write-Host "downloading $GetPipUrl ..."
        Invoke-WebRequest -Uri $GetPipUrl -OutFile $GetPip -UseBasicParsing
        $pipIndexArgs = @()
        if ($env:WQ_PYPI_INDEX_URL) { $pipIndexArgs = @('--index-url', $env:WQ_PYPI_INDEX_URL) }
        & $PythonExe $GetPip --no-warn-script-location @pipIndexArgs
        if ($LASTEXITCODE -ne 0) { throw 'get-pip bootstrap failed' }
    }
    $indexArgs = @()
    if ($env:WQ_PYPI_INDEX_URL) { $indexArgs = @('--index-url', $env:WQ_PYPI_INDEX_URL) }
    & $PythonExe -m pip install --no-warn-script-location @indexArgs @PinnedDeps
    if ($LASTEXITCODE -ne 0) { throw 'pip install of pinned dependencies failed' }
}

if (-not (Test-PythonCode $DepsSmoke)) { throw 'dependency import smoke failed after install' }
& $UvExe --version
if ($LASTEXITCODE -ne 0) { throw "bundled uv.exe does not run: $UvExe" }
Write-Host "bundled python staged: $DestDir"

# Mirror next to the cargo-run app-server (codex-rs\target\debug\codex.exe) so the
# same-directory fallback in coderun::probe_python works in dev even without
# the shell env injection. Best-effort: only when target\debug already exists
# and the mirror is missing; cargo clean wipes it and the next run re-mirrors.
$DebugDir = Join-Path $RepoRoot 'codex-rs\target\debug'
$MirrorDir = Join-Path $DebugDir 'tools\python'
if ((Test-Path -LiteralPath $DebugDir) -and -not (Test-Path -LiteralPath (Join-Path $MirrorDir 'python.exe'))) {
    Write-Host "mirroring bundled python next to cargo-run app-server: $MirrorDir"
    New-Item -ItemType Directory -Force -Path $MirrorDir | Out-Null
    Copy-Item -Path (Join-Path $DestDir '*') -Destination $MirrorDir -Recurse -Force
}
