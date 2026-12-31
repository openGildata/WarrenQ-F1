@echo off
rem Tauri desktop dev with live backend (web-dev equivalent inside shell window).
rem Two cargo-run popups own the services (auto-rebuild, restart loops, logs);
rem the shell itself is a pure window (no sidecars, never kills popup services).
rem Run from repo root: web-dev-tauri.bat [dev|prod]
rem NOTE: keep this file ASCII-only + CRLF.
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
set DIST_DIR=web\server\dist
set LOG_DIR=log
if not exist "%LOG_DIR%" mkdir "%LOG_DIR%" >nul 2>&1
rem Clear log/ on every restart (contents only, keep the dir itself).
del /q "%LOG_DIR%\*" >nul 2>&1
for /d %%D in ("%LOG_DIR%\*") do rmdir /s /q "%%D" >nul 2>&1

echo === ai-data-agent Tauri dev (live backend) ===
rem Double-click defaults to test (vite --mode test, reads .env.test). Plain dev: web-dev-tauri.bat dev. Prod gateways only: web-dev-tauri.bat prod.
set GATEWAY_MODE=test
if /i "%1"=="prod" set GATEWAY_MODE=prod
if /i "%1"=="dev" (
  set CODEX_VITE_SCRIPT=dev
  echo MODE=dev
) else (
  set CODEX_VITE_SCRIPT=dev:test
  if /i "%GATEWAY_MODE%"=="prod" (
    echo MODE=prod-gateways ^(vite stays dev:test^)
  ) else (
    echo MODE=test ^(vite --mode test, .env.test^)
  )
)
echo WEB_PORT=%WEB_PORT% UI_PORT=%UI_PORT% UPSTREAM_WS=%UPSTREAM_WS% GATEWAY_MODE=%GATEWAY_MODE%
rem gildata upstream defaults to test env (keeps pre-set system vars).
rem Two gateways: GILDATA_AI_BASE_URL = model/JY gateway (apigwtest), GILDATA_BASE_URL = everything else.
rem Prod mode: force prod gateways even over preset system vars (vite choice above unchanged).
if /i "%GATEWAY_MODE%"=="prod" (
  set GILDATA_BASE_URL=https://pure.warrenq.com/cloudtest
  set GILDATA_FRONT_BASE_URL=https://ufe.gildata.com
  set GILDATA_AI_BASE_URL=https://api.gildata.com/aidata-assistant-srv
  set GILDATA_COMP_AGENT_BASE_URL=https://api.gildata.com/aidata-assistant-srv/comp-agent
  set GILDATA_AI_AUTH_STYLE=raw
  set GILDATA_LOGIN_ENV=production
)
if not defined GILDATA_BASE_URL set GILDATA_BASE_URL=https://warrenqf1test.gildata.com:8082/cloudtest
if not defined GILDATA_FRONT_BASE_URL set GILDATA_FRONT_BASE_URL=https://warrenqf1test.gildata.com:8082
if not defined GILDATA_AI_BASE_URL set GILDATA_AI_BASE_URL=http://apigwtest.gildata.com:30088/aidata-assistant-srv
if not defined GILDATA_COMP_AGENT_BASE_URL set GILDATA_COMP_AGENT_BASE_URL=http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent
if not defined GILDATA_AI_AUTH_STYLE set GILDATA_AI_AUTH_STYLE=raw
echo GILDATA_BASE_URL=%GILDATA_BASE_URL%
echo GILDATA_FRONT_BASE_URL=%GILDATA_FRONT_BASE_URL%
echo GILDATA_AI_BASE_URL=%GILDATA_AI_BASE_URL%
echo GILDATA_COMP_AGENT_BASE_URL=%GILDATA_COMP_AGENT_BASE_URL%
echo GILDATA_AI_AUTH_STYLE=%GILDATA_AI_AUTH_STYLE%
if defined GILDATA_LOGIN_ENV echo GILDATA_LOGIN_ENV=%GILDATA_LOGIN_ENV%
rem Default Rust log level (keeps pre-set RUST_LOG; override with set RUST_LOG=...).
if not defined RUST_LOG set RUST_LOG=info
echo RUST_LOG=%RUST_LOG%
rem Unified IO request log (log/io-requests.log), default ON; set CODEX_IO_LOG=0 to disable.
if not defined CODEX_IO_LOG set CODEX_IO_LOG=1
echo CODEX_IO_LOG=%CODEX_IO_LOG%

echo [restart] stopping previous instances (if any)...
taskkill /F /IM WarrenQ.exe >nul 2>&1
rem Close previous popup windows by title, then free ports.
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

echo [0/6] checking tools...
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
cargo tauri --version >nul 2>&1
if errorlevel 1 (
  echo ERROR: tauri-cli not found. Run: cargo install tauri-cli --version "^2" --locked
  pause
  exit /b 1
)
echo   ok.

echo [1/6] deps...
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

echo [2/6] ensuring sandbox helper for cargo-run backend...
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

echo [2b/6] ensuring tauri sidecar files for build-script check...
set TAURI_BIN=src-tauri\binaries
set TRIPLE=x86_64-pc-windows-msvc
set SIDECAR_APP=%TAURI_BIN%\codex-app-server-%TRIPLE%.exe
set SIDECAR_WEB=%TAURI_BIN%\codex-web-server-%TRIPLE%.exe
if not exist "%TAURI_BIN%" mkdir "%TAURI_BIN%" >nul 2>&1
rem Prefer real release binaries when present; dev never runs them, build-script only checks existence.
if exist "codex-rs\target\release\codex-app-server.exe" (
  if not exist "%SIDECAR_APP%" copy /y "codex-rs\target\release\codex-app-server.exe" "%SIDECAR_APP%" >nul
)
if exist "web\server\target\release\codex-web-server.exe" (
  if not exist "%SIDECAR_WEB%" copy /y "web\server\target\release\codex-web-server.exe" "%SIDECAR_WEB%" >nul
)
rem Fallback to 0-byte placeholders so tauri_build try_build can pass without release build.
if not exist "%SIDECAR_APP%" copy /y NUL "%SIDECAR_APP%" >nul
if not exist "%SIDECAR_WEB%" copy /y NUL "%SIDECAR_WEB%" >nul
echo   sidecars ok.

echo [3/6] building web UI dist if missing (shell gates navigate on it)...
if not exist "%DIST_DIR%\index.html" (
  echo   dist missing, running tsc + vite build --mode test...
  call pnpm --dir web/ui exec tsc --noEmit
  if errorlevel 1 (
    echo ERROR: tsc failed.
    pause
    exit /b 1
  )
  call pnpm --dir web/ui exec vite build --mode test
  if errorlevel 1 (
    echo ERROR: web UI build failed.
    pause
    exit /b 1
  )
)
if not exist "%DIST_DIR%\index.html" (
  echo ERROR: dist index.html still missing after build.
  pause
  exit /b 1
)
echo   dist ok.
rem Office assets come from the pinned release zip; a cached zip keeps this fast and offline-friendly.
node web\office\prepare.mjs
if errorlevel 1 (
  echo   WARN: Office prepare failed; Office preview may be unavailable. Continuing dev startup...
)

echo [4/6] starting upstream app-server via cargo run... (console + log\app-server.log)
rem Remote-control (ChatGPT device loop) is not needed for API-key runs; disable it to avoid 1s retry log spam.
set CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED=1
rem NOTE: keep this file ASCII-only. Merging stderr into the pipe shows red ErrorRecords, so stringify records first. Log stays complete, console stays clean.
rem Each popup runs a restart loop: Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit.
rem cargo run auto-rebuilds codex-cli on source change, so Rust edits take effect on next r-restart with no manual build.
start "codex app-server :18705" powershell -NoExit -NoProfile -ExecutionPolicy Bypass -Command "while($true){ Write-Host '=== app-server (:18705) cargo-run | Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit ==='; cargo run --manifest-path '%CD%\\codex-rs\\Cargo.toml' -p codex-cli -- app-server --listen %UPSTREAM_WS% -c forced_login_method=api 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '%CD%\\log\\app-server.log'; Write-Host '--- stopped. input r + Enter to restart, q + Enter to quit ---'; $c=Read-Host 'r=restart / q=quit'; if($c -ne 'r'){ break } }"
echo   waiting 3s for upstream...
timeout /t 3 /nobreak >nul

echo [5/6] starting web/server (single service, --dev auto-spawns vite [%CODEX_VITE_SCRIPT%])... (console + log\web-server.log, vite log: log\vite.log)
start "codex-web-server :%WEB_PORT%" powershell -NoExit -NoProfile -ExecutionPolicy Bypass -Command "while($true){ Write-Host '=== web/server (:%WEB_PORT%) | Ctrl+C to stop, then input r + Enter to restart, q + Enter to quit ==='; cargo run --manifest-path web/server/Cargo.toml -- --port %WEB_PORT% --app-server-ws %UPSTREAM_WS% --dev 2>&1 | ForEach-Object { $_.ToString() } | Tee-Object -FilePath '%CD%\\log\\web-server.log'; Write-Host '--- stopped. input r + Enter to restart, q + Enter to quit ---'; $c=Read-Host 'r=restart / q=quit'; if($c -ne 'r'){ break } }"
echo   waiting for web/server /healthz (poll every 2s, up to ~60s)...
set HEALTHZ_OK=0
for /L %%I in (1,1,30) do (
  curl -sf http://127.0.0.1:%WEB_PORT%/healthz >nul 2>&1
  if not errorlevel 1 (
    set HEALTHZ_OK=1
    echo   web/server ok on try %%I ^(vite auto-spawned behind :%WEB_PORT%^).
    goto :healthz_done
  )
  echo   try %%I/30 not ready yet, retry in 2s ^(see popup + log\web-server.log^)...
  timeout /t 2 /nobreak >nul
)
:healthz_done
if not "%HEALTHZ_OK%"=="1" (
  echo WARN: web/server not ready after ~60s, check the popup window. Continuing to [6/6] anyway...
)

echo [6/6 precheck] old shell / port status...
tasklist /FI "IMAGENAME eq WarrenQ.exe" 2>nul | findstr /i "WarrenQ.exe" >nul 2>&1
if not errorlevel 1 (
  echo WARN: old WarrenQ.exe still running ^(single-instance will focus it and exit 0^). Close it first or it looks like no window.
)
tasklist /FI "IMAGENAME eq ai-data-agent-desktop.exe" 2>nul | findstr /i "ai-data-agent-desktop.exe" >nul 2>&1
if not errorlevel 1 (
  echo WARN: old ai-data-agent-desktop.exe still running ^(single-instance will focus it and exit 0^). Close it first or it looks like no window.
)
for /f "tokens=5" %%P in ('netstat -ano ^| findstr ":%WEB_PORT% " ^| findstr LISTENING 2^>nul') do (
  echo   port %WEB_PORT% LISTENING by PID %%P ^(expected: popup web-server; if stale, rerun to clean^).
)
for /f "tokens=5" %%P in ('netstat -ano ^| findstr ":%UI_PORT% " ^| findstr LISTENING 2^>nul') do (
  echo   port %UI_PORT% LISTENING by PID %%P ^(popup web-server auto-spawned vite; shell loads this^).
)
echo [6/6] starting Tauri shell (foreground pure window, Ctrl+C to stop)...
rem Shell must NOT manage services here: NO_SIDECAR skips spawn, NO_KILL never touches popups.
set AI_DATA_AGENT_NO_SIDECAR=1
set AI_DATA_AGENT_NO_KILL=1
rem Shell loads the Vite dev server directly (:UI_PORT) so HMR works natively: the Rust
rem gateway (:%WEB_PORT%) does not echo the "vite-hmr" subprotocol, so proxied HMR never
rem completes its handshake. PORT is what the shell reads for its front-page URL.
set PORT=%UI_PORT%
set WEB_PORT=%WEB_PORT%
set CODEX_APP_SERVER_WS=%UPSTREAM_WS%
echo   placeholder first, auto navigates to http://127.0.0.1:%UI_PORT%/ after healthz.
echo   NOTE: window controls ^(min/max/close^) require http://127.0.0.1:%UI_PORT%/* in
echo         src-tauri/capabilities/default.json; until then close via Alt+F4 or Ctrl+C here.
echo   close the window to stop the shell ^(popups keep running; stop them like web-dev^).
echo   browser mirror ^(F12 faster^): http://127.0.0.1:%UI_PORT%/
echo   gateway mirror ^(single entry, proxied frontend^): http://127.0.0.1:%WEB_PORT%/
pushd "src-tauri"
echo [shell] start: %DATE% %TIME% (backend logs: log\app-server.log log\web-server.log)
cargo tauri dev
set TAURI_RC=%errorlevel%
popd
echo [shell] cargo tauri dev exited with code %TAURI_RC%. See popups + log\app-server.log log\web-server.log.
if not "%TAURI_RC%"=="0" (
  echo ERROR: Tauri shell exited early. Check popup windows + log\app-server.log log\web-server.log.
) else (
  echo Shell exited normally ^(code 0^). If no window ever appeared, check single-instance WARN above.
)
echo done. backend logs: log\app-server.log log\web-server.log log\vite.log
pause
exit /b %TAURI_RC%
