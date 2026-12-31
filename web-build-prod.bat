@echo off
rem Codex Web prod build (test env baked in). Run from repo root.
rem Steps: UI vite build --mode test + release exes + package dist\prod.
rem Output: dist\prod (ai-data-agent.exe single-window launcher, codex-app-server.exe, helpers, codex-web-server.exe, dist, prod-start.bat).
setlocal
cd /d "%~dp0"

if defined PORT (
  set WEB_PORT=%PORT%
) else (
  set WEB_PORT=21956
)
if defined CODEX_APP_SERVER_WS (
  set UPSTREAM_WS=%CODEX_APP_SERVER_WS%
) else (
  set UPSTREAM_WS=ws://127.0.0.1:18705
)
set VITE_DIST=web\server\dist
set PKG=dist\prod
set CODEX_EXE=codex-rs\target\release\codex-app-server.exe
set WEBSRV_EXE=web\server\target\release\codex-web-server.exe
set LAUNCHER_EXE=web\launcher\target\release\ai-data-agent.exe

echo === Codex Web prod build (test env) ===
echo WEB_PORT=%WEB_PORT% UPSTREAM_WS=%UPSTREAM_WS%
echo PKG=%PKG%

echo [1/6] checking tools...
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

echo [2/6] building web UI (vite build --mode test, bakes .env.test)...
if not exist "node_modules" (
  call pnpm install
  if errorlevel 1 (
    echo INSTALL FAILED, see output above.
    pause
    exit /b 1
  )
)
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
if not exist "%VITE_DIST%\index.html" (
  echo ERROR: missing dist index.html after build.
  pause
  exit /b 1
)
echo   dist ok.

node web\office\prepare.mjs
if errorlevel 1 exit /b 1

echo [3/6] building codex backend (release, may take a while)...
call cargo build --release --manifest-path codex-rs\Cargo.toml -p codex-app-server -p codex-windows-sandbox
if errorlevel 1 (
  echo ERROR: cargo build codex release failed.
  pause
  exit /b 1
)
if not exist "%CODEX_EXE%" (
  echo ERROR: backend binary still missing.
  pause
  exit /b 1
)
echo   backend ok.

echo [4/6] building web-server (release)...
call cargo build --release --manifest-path web/server/Cargo.toml
if errorlevel 1 (
  echo ERROR: cargo build web-server release failed.
  pause
  exit /b 1
)
if not exist "%WEBSRV_EXE%" (
  echo ERROR: web-server binary still missing.
  pause
  exit /b 1
)
echo   web-server ok.

echo [5/6] building single-window launcher (ai-data-agent.exe)...
call cargo build --release --manifest-path web/launcher/Cargo.toml
if errorlevel 1 (
  echo ERROR: cargo build launcher release failed.
  pause
  exit /b 1
)
if not exist "%LAUNCHER_EXE%" (
  echo ERROR: launcher binary still missing.
  pause
  exit /b 1
)
echo   launcher ok.

echo [6/6] packaging...
if exist "%PKG%" rmdir /s /q "%PKG%"
mkdir "%PKG%"
mkdir "%PKG%\dist"
copy /y "%CODEX_EXE%" "%PKG%\" >nul
if errorlevel 1 (
  echo ERROR: copy codex-app-server.exe failed.
  pause
  exit /b 1
)
if exist "codex-rs\target\release\codex-windows-sandbox-setup.exe" copy /y "codex-rs\target\release\codex-windows-sandbox-setup.exe" "%PKG%\" >nul
if exist "codex-rs\target\release\codex-command-runner.exe" copy /y "codex-rs\target\release\codex-command-runner.exe" "%PKG%\" >nul
if exist "codex-rs\target\release\codex-windows-managed-deny-probe.exe" copy /y "codex-rs\target\release\codex-windows-managed-deny-probe.exe" "%PKG%\" >nul
copy /y "%WEBSRV_EXE%" "%PKG%\" >nul
if errorlevel 1 (
  echo ERROR: copy web-server failed.
  pause
  exit /b 1
)
copy /y "%LAUNCHER_EXE%" "%PKG%\ai-data-agent.exe" >nul
if errorlevel 1 (
  echo ERROR: copy launcher failed.
  pause
  exit /b 1
)
xcopy /e /i /y "%VITE_DIST%" "%PKG%\dist" >nul
if errorlevel 1 (
  echo ERROR: copy dist failed.
  pause
  exit /b 1
)
copy /y prod-start.bat "%PKG%\prod-start.bat" >nul
copy /y prod-stop.bat "%PKG%\prod-stop.bat" >nul
if not exist "%PKG%\Office" mkdir "%PKG%\Office"
copy /y "web\office\index.html" "%PKG%\Office\index.html" >nul
if errorlevel 1 exit /b 1
copy /y "web\office\LICENSE.txt" "%PKG%\Office\LICENSE.txt" >nul
if errorlevel 1 exit /b 1
copy /y "web\office\THIRD-PARTY-NOTICES.txt" "%PKG%\Office\THIRD-PARTY-NOTICES.txt" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\assets" "%PKG%\Office\assets\" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\packages" "%PKG%\Office\packages\" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\host" "%PKG%\Office\host\" >nul
if errorlevel 1 exit /b 1
echo   package ok.
echo   run: %PKG%\ai-data-agent.exe (double-click: single window + auto browser)
echo done.
endlocal
