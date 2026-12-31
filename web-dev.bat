@echo off
rem Codex Web full dev: guarantees a LIVE backend (no silent mock fallback).
setlocal
cd /d "%~dp0"

if defined PORT (
  set WEB_PORT=%PORT%
) else (
  set WEB_PORT=21956
)
set UI_PORT=5173
if defined VITE_PORT set UI_PORT=%VITE_PORT%
if defined CODEX_APP_SERVER_WS (
  set UPSTREAM_WS=%CODEX_APP_SERVER_WS%
) else (
  set UPSTREAM_WS=ws://127.0.0.1:18705
)
set CODEX_BIN=codex-rs\target\debug\codex.exe
set DIST_DIR=web\server\dist
set LOG_DIR=log
if not exist "%LOG_DIR%" mkdir "%LOG_DIR%" >nul 2>&1
rem Clear log/ on every restart (contents only, keep the dir itself).
del /q "%LOG_DIR%\*" >nul 2>&1
for /d %%D in ("%LOG_DIR%\*") do rmdir /s /q "%%D" >nul 2>&1

echo === Codex Web (full) ===
rem Double-click defaults to test (vite --mode test, reads .env.test, includes test login page). Plain dev: web-dev.bat dev.
if /i "%1"=="dev" (
  set CODEX_VITE_SCRIPT=dev
  echo MODE=dev
) else (
  set CODEX_VITE_SCRIPT=dev:test
  echo MODE=test ^(vite --mode test, .env.test^)
)
echo WEB_PORT=%WEB_PORT% UI_PORT=%UI_PORT% UPSTREAM_WS=%UPSTREAM_WS%
rem gildata upstream defaults to test env (keeps pre-set system vars; prod values: see web README).
rem Two gateways: GILDATA_AI_BASE_URL = model/JY gateway (apigwtest), GILDATA_BASE_URL = everything else.
if not defined GILDATA_BASE_URL set GILDATA_BASE_URL=https://warrenqf1test.gildata.com:8082/cloudtest
if not defined GILDATA_FRONT_BASE_URL set GILDATA_FRONT_BASE_URL=https://warrenqf1test.gildata.com:8082
if not defined GILDATA_AI_BASE_URL set GILDATA_AI_BASE_URL=http://apigwtest.gildata.com:30088/aidata-assistant-srv
if not defined GILDATA_COMP_AGENT_BASE_URL set GILDATA_COMP_AGENT_BASE_URL=http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent
if not defined GILDATA_AI_AUTH_STYLE set GILDATA_AI_AUTH_STYLE=raw
echo GILDATA_BASE_URL=%GILDATA_BASE_URL%
echo GILDATA_AI_BASE_URL=%GILDATA_AI_BASE_URL%
rem Default Rust log level (keeps pre-set RUST_LOG; override with set RUST_LOG=...).
if not defined RUST_LOG set RUST_LOG=info
echo RUST_LOG=%RUST_LOG%
rem Unified IO request log (log/io-requests.log), default ON; set CODEX_IO_LOG=0 to disable.
if not defined CODEX_IO_LOG set CODEX_IO_LOG=1
echo CODEX_IO_LOG=%CODEX_IO_LOG%

echo [restart] stopping previous instances (if any)...
rem Close previous popup windows by title, then free ports.
rem This makes re-running web-dev.bat restart cleanly instead of stacking windows.
for /f "tokens=2 delims=," %%P in ('tasklist /FI "WINDOWTITLE eq codex app-server*" /FO CSV /NH 2^>nul') do taskkill /F /PID %%~P >nul 2>&1
for /f "tokens=2 delims=," %%P in ('tasklist /FI "WINDOWTITLE eq codex-web-server*" /FO CSV /NH 2^>nul') do taskkill /F /PID %%~P >nul 2>&1
rem Free ports in case windows were closed manually but processes still hold them.
for %%T in (%UI_PORT% %WEB_PORT% 18705) do (
  for /f "tokens=5" %%P in ('netstat -ano ^| findstr ":%%T " ^| findstr LISTENING 2^>nul') do (
    echo   port %%T held by PID %%P, killing...
    taskkill /F /PID %%P >nul 2>&1
  )
)
timeout /t 1 /nobreak >nul

echo [0/5] checking tools...
where cargo >nul 2>&1
if errorlevel 1 (
  echo ERROR: cargo not found. Install Rust first.
  pause
  exit /b 1
)
where pnpm >nul 2>&1
if errorlevel 1 (
  echo ERROR: pnpm not found. Run: npm i -g pnpm
  pause
  exit /b 1
)

echo [1/5] deps...
if not exist "node_modules" (
  call pnpm install
  if errorlevel 1 (
    echo INSTALL FAILED, see output above.
    pause
    exit /b 1
  )
) else (
  echo   ok.
)

echo [2/5] ensuring sandbox helper for cargo-run backend...
rem app-server itself runs via cargo run below (auto-rebuilds on source change, no manual build).
rem Sandbox helpers must sit next to the cargo-built codex.exe or every sandboxed exec fails
rem with "helper=codex-windows-sandbox-setup.exe ... program not found".
if not exist "codex-rs\target\debug\codex-windows-sandbox-setup.exe" (
  echo   sandbox helper missing, building...
  call cargo build --manifest-path codex-rs\Cargo.toml -p codex-windows-sandbox --bins
  if errorlevel 1 (
    echo ERROR: sandbox helper build failed.
    pause
    exit /b 1
  )
)
echo   helper ok.

echo ensuring bundled pwsh for app-server (sandbox prefers it over the Store alias)...
if not exist "src-tauri\tools\powershell\pwsh.exe" (
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\stage-bundled-pwsh.ps1
  if errorlevel 1 (
    echo ERROR: stage bundled pwsh failed.
    pause
    exit /b 1
  )
)
if exist "src-tauri\tools\powershell\pwsh.exe" set "CODEX_POWERSHELL_PATH=%CD%\src-tauri\tools\powershell\pwsh.exe"
echo   bundled pwsh ok.

echo ensuring bundled python for app-server...
if not exist "src-tauri\tools\python\python.exe" (
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\stage-bundled-python.ps1
  if errorlevel 1 (
    echo ERROR: stage bundled python failed.
    pause
    exit /b 1
  )
)
rem No real system python on PATH (store stub does not count) means point JY_PYTHON at the bundled interpreter and prepend it; SYSTEM means only append for uv reachability.
powershell -NoProfile -Command "$c1 = Get-Command python -ErrorAction SilentlyContinue | Select-Object -First 1; $c2 = Get-Command python3 -ErrorAction SilentlyContinue | Select-Object -First 1; $srcs = @($c1.Source, $c2.Source) -ne $null; if ($srcs | Where-Object { $_ -notlike '*\Microsoft\WindowsApps\*' }) { 'SYSTEM' } else { 'BUNDLED' }" > "%TEMP%\wq-py-mode.txt"
set "WQ_PY_MODE="
for /f "usebackq delims=" %%I in ("%TEMP%\wq-py-mode.txt") do set "WQ_PY_MODE=%%I"
if exist "src-tauri\tools\python\python.exe" if "%WQ_PY_MODE%"=="BUNDLED" if not defined JY_PYTHON set "JY_PYTHON=%CD%\src-tauri\tools\python\python.exe"
if exist "src-tauri\tools\python\python.exe" if "%WQ_PY_MODE%"=="BUNDLED" set "PATH=%CD%\src-tauri\tools\python;%PATH%"
if exist "src-tauri\tools\python\python.exe" if "%WQ_PY_MODE%"=="SYSTEM" set "PATH=%PATH%;%CD%\src-tauri\tools\python"
echo   bundled python ok.

echo [3/5] building web UI dist if missing...
if not exist "%DIST_DIR%\index.html" (
  echo   dist missing, running pnpm --dir web/ui build...
  call pnpm --dir web/ui build
  if errorlevel 1 (
    echo ERROR: web UI build failed.
    pause
    exit /b 1
  )
)
echo   dist ok.
rem Office assets come from the pinned release zip; a cached zip keeps this fast and offline-friendly.
node web\office\prepare.mjs
if errorlevel 1 (
  echo   WARN: Office prepare failed; Office preview may be unavailable. Continuing dev startup...
)

echo [4/5] starting upstream app-server via cargo run... (console + log\app-server.log)
rem Remote-control (ChatGPT device loop) is not needed for API-key runs; disable it to avoid 1s retry log spam.
set CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED=1
rem NOTE: keep this file ASCII-only. Merging stderr into the pipe shows red ErrorRecords, so stringify records first. Log stays complete, console stays clean.
rem Each popup runs a restart loop: Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit.
rem cargo run auto-rebuilds codex-cli on source change, so Rust edits take effect on next r-restart with no manual build.
start "codex app-server :18705" powershell -NoExit -NoProfile -ExecutionPolicy Bypass -Command "while($true){ Write-Host '=== app-server (:18705) cargo-run | Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit ==='; cargo run --manifest-path '%CD%\codex-rs\Cargo.toml' -p codex-cli -- app-server --listen %UPSTREAM_WS% -c forced_login_method=api 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '%CD%\log\app-server.log'; Write-Host '--- stopped. input r + Enter to restart, q + Enter to quit ---'; $c=Read-Host 'r=restart / q=quit'; if($c -ne 'r'){ break } }"
echo   waiting 3s for upstream...
timeout /t 3 /nobreak >nul

echo [5/5] starting web/server (single service, --dev auto-spawns vite [%CODEX_VITE_SCRIPT%])... (console + log\web-server.log, vite log: log\vite.log)
start "codex-web-server :%WEB_PORT%" powershell -NoExit -NoProfile -ExecutionPolicy Bypass -Command "while($true){ Write-Host '=== web/server (:%WEB_PORT%) | Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit ==='; cargo run --manifest-path web/server/Cargo.toml -- --port %WEB_PORT% --app-server-ws %UPSTREAM_WS% --dev 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '%CD%\log\web-server.log'; Write-Host '--- stopped. input r + Enter to restart, q + Enter to quit ---'; $c=Read-Host 'r=restart / q=quit'; if($c -ne 'r'){ break } }"
echo   waiting for web/server /healthz...
timeout /t 8 /nobreak >nul
curl -sf http://127.0.0.1:%WEB_PORT%/healthz >nul 2>&1
if errorlevel 1 (
  echo WARN: web/server /healthz not ready yet, check the popup window. Continuing...
) else (
  echo   web/server ok ^(vite auto-spawned behind :%WEB_PORT%^).
)

echo waiting for vite :%UI_PORT% (native HMR)...
for /L %%I in (1,1,30) do (
  curl -sf http://127.0.0.1:%UI_PORT%/ >nul 2>&1
  if not errorlevel 1 (
    echo   vite ok on try %%I.
    goto :vite_done
  )
  timeout /t 2 /nobreak >nul
)
:vite_done
echo opening browser (frontend direct :%UI_PORT%, HMR native)...
start "" "http://127.0.0.1:%UI_PORT%/"
echo done. UI: http://127.0.0.1:%UI_PORT%/  GATEWAY: http://127.0.0.1:%WEB_PORT%/  UPSTREAM: %UPSTREAM_WS%
echo Live check: UI header should show green dot, NOT mock banner.
echo To stop: run web-dev-stop.bat or close the popup windows.
echo To restart one service: focus its popup, press Ctrl+C, then input r + Enter (q + Enter quits that popup).
endlocal
