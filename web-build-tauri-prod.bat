@echo off
rem ai-data-agent Tauri desktop build PROD. Run from repo root.
rem Steps: UI vite build prod + release exes + stage sidecars + tauri build NSIS + copy to dist\tauri-prod.
rem Output: src-tauri\target\release\bundle\nsis\*.exe installer
rem         src-tauri\target\release\WarrenQ.exe portable, needs sidecars + dist beside it
rem Shell defaults are test; this script bakes prod via WQ_PROD_BUILD=1 at compile time.
rem Runtime GILDATA_* below are explicit too; WarrenQ-prod.bat repeats them as a safety net.
rem NOTE: keep this file ASCII-only + CRLF.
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
rem PROD gateways, forced even if system vars already set.
set GILDATA_BASE_URL=https://pure.warrenq.com/cloudtest
set GILDATA_FRONT_BASE_URL=https://ufe.gildata.com
set GILDATA_AI_BASE_URL=https://api.gildata.com/aidata-assistant-srv
set GILDATA_COMP_AGENT_BASE_URL=https://api.gildata.com/aidata-assistant-srv/comp-agent
rem AI gateway aidata-assistant-srv full series uses raw token (aligned with JY comp-agent); bearer only for generic gateway override.
set GILDATA_AI_AUTH_STYLE=raw
set GILDATA_LOGIN_ENV=production
set VITE_DIST=web\server\dist
set CODEX_EXE=codex-rs\target\release\codex-app-server.exe
set WEBSRV_EXE=web\server\target\release\codex-web-server.exe
set TAURI_DIR=src-tauri
set TAURI_BIN=%TAURI_DIR%\binaries
set TRIPLE=x86_64-pc-windows-msvc
set TAURI_PKG=dist\tauri-prod
set SIDECAR_APP=%TAURI_BIN%\codex-app-server-%TRIPLE%.exe
set SIDECAR_WEB=%TAURI_BIN%\codex-web-server-%TRIPLE%.exe

echo === ai-data-agent Tauri build prod ===
echo WEB_PORT=%WEB_PORT% UPSTREAM_WS=%UPSTREAM_WS%
echo GILDATA_BASE_URL=%GILDATA_BASE_URL%
echo GILDATA_FRONT_BASE_URL=%GILDATA_FRONT_BASE_URL%
echo GILDATA_AI_BASE_URL=%GILDATA_AI_BASE_URL%
echo GILDATA_COMP_AGENT_BASE_URL=%GILDATA_COMP_AGENT_BASE_URL%
echo GILDATA_AI_AUTH_STYLE=%GILDATA_AI_AUTH_STYLE%
echo TAURI_DIR=%TAURI_DIR% TAURI_PKG=%TAURI_PKG%
rem Unified IO request log default ON (runtime log/io-requests.log); set CODEX_IO_LOG=0 to disable.
if not defined CODEX_IO_LOG set CODEX_IO_LOG=1
echo CODEX_IO_LOG=%CODEX_IO_LOG%

echo [1/7] checking tools...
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
rem tauri-cli is required for "cargo tauri build"; install once with:
rem   cargo install tauri-cli --version "^2" --locked
cargo tauri --version >nul 2>&1
if errorlevel 1 (
  echo ERROR: tauri-cli not found. Run: cargo install tauri-cli --version "^2" --locked
  pause
  exit /b 1
)

echo [2/7] building web UI prod, no .env.test...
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
call pnpm --dir web/ui exec vite build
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

echo [3/7] building codex backend (release, may take a while)...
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

echo [4/7] building web-server (release)...
call cargo build --release --manifest-path web\server\Cargo.toml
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

echo [5/7] staging sidecars for tauri bundle (externalBin)...
if not exist "%TAURI_BIN%" mkdir "%TAURI_BIN%"
rem tauri externalBin looks for <name>-<target-triple>.exe next to the config.
rem Del first: an earlier manual mklink may have left a hardlink here, which makes
rem source and destination the SAME file and copy /y refuses to overwrite it.
if exist "%SIDECAR_APP%" del /f /q "%SIDECAR_APP%" >nul 2>&1
copy /y "%CODEX_EXE%" "%SIDECAR_APP%" >nul
if errorlevel 1 (
  echo ERROR: stage codex-app-server failed.
  pause
  exit /b 1
)
if exist "%SIDECAR_WEB%" del /f /q "%SIDECAR_WEB%" >nul 2>&1
copy /y "%WEBSRV_EXE%" "%SIDECAR_WEB%" >nul
if errorlevel 1 (
  echo ERROR: stage codex-web-server failed.
  pause
  exit /b 1
)
echo   sidecars staged.

rem Stage bundled portable PowerShell 7 into src-tauri\tools\powershell for tauri resources.
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\stage-bundled-pwsh.ps1
if errorlevel 1 (
  echo ERROR: stage bundled pwsh failed.
  pause
  exit /b 1
)
rem Stage bundled portable Python into src-tauri\tools\python for tauri resources.
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\stage-bundled-python.ps1
if errorlevel 1 (
  echo ERROR: stage bundled python failed.
  pause
  exit /b 1
)
echo [6/7] tauri build (NSIS installer, may take a while)...
rem Guard: src-tauri\nsis\installer.nsi is a vendored copy of the tauri-bundler template with one
rem local patch (marker WQ-F1-INPLACE-UPGRADE: upgrade in place, no "uninstall before installing").
rem Re-syncing the template from a newer tauri-cli can silently drop that patch, so fail loudly.
if not exist "%TAURI_DIR%\nsis\installer.nsi" (
  echo ERROR: missing %TAURI_DIR%\nsis\installer.nsi (custom NSIS template).
  pause
  exit /b 1
)
findstr /C:"WQ-F1-INPLACE-UPGRADE" "%TAURI_DIR%\nsis\installer.nsi" >nul
if errorlevel 1 (
  echo ERROR: custom NSIS template lost the WQ-F1-INPLACE-UPGRADE patch.
  echo        Re-apply it before bundling, otherwise upgrades uninstall the old version first.
  pause
  exit /b 1
)
rem Bake prod defaults into the shell (default test otherwise): compile-time switch.
set WQ_PROD_BUILD=1
echo WQ_PROD_BUILD=%WQ_PROD_BUILD% (prod defaults baked)
pushd "%TAURI_DIR%"
call cargo tauri build --bundles nsis --config tauri.office.conf.json
set TAURI_RC=%errorlevel%
popd
if not "%TAURI_RC%"=="0" (
  echo ERROR: tauri build failed.
  pause
  exit /b 1
)

echo [7/7] copying artifacts to %TAURI_PKG%...
if exist "%TAURI_PKG%" rmdir /s /q "%TAURI_PKG%"
mkdir "%TAURI_PKG%"
copy /y "%TAURI_DIR%\target\release\bundle\nsis\*.exe" "%TAURI_PKG%\" >nul
if errorlevel 1 (
  echo ERROR: copy installer to dist failed.
  pause
  exit /b 1
)
copy /y "%TAURI_DIR%\target\release\WarrenQ.exe" "%TAURI_PKG%\" >nul
if errorlevel 1 (
  echo ERROR: copy portable exe to dist failed.
  pause
  exit /b 1
)
rem Portable layout must run standalone: plain-name sidecars + dist\ beside the exe.
copy /y "%CODEX_EXE%" "%TAURI_PKG%\codex-app-server.exe" >nul
if errorlevel 1 (
  echo ERROR: copy portable app-server failed.
  pause
  exit /b 1
)
copy /y "%WEBSRV_EXE%" "%TAURI_PKG%\codex-web-server.exe" >nul
if errorlevel 1 (
  echo ERROR: copy portable web-server failed.
  pause
  exit /b 1
)
if exist "%TAURI_PKG%\dist" rmdir /s /q "%TAURI_PKG%\dist"
mkdir "%TAURI_PKG%\dist"
xcopy /E /I /Y "%VITE_DIST%" "%TAURI_PKG%\dist\" >nul
if errorlevel 1 (
  echo ERROR: copy portable dist failed.
  pause
  exit /b 1
)
if not exist "%TAURI_PKG%\dist\index.html" (
  echo ERROR: portable dist missing index.html after copy.
  pause
  exit /b 1
)
if not exist "%TAURI_PKG%\Office" mkdir "%TAURI_PKG%\Office"
copy /y "web\office\index.html" "%TAURI_PKG%\Office\index.html" >nul
if errorlevel 1 exit /b 1
copy /y "web\office\LICENSE.txt" "%TAURI_PKG%\Office\LICENSE.txt" >nul
if errorlevel 1 exit /b 1
copy /y "web\office\THIRD-PARTY-NOTICES.txt" "%TAURI_PKG%\Office\THIRD-PARTY-NOTICES.txt" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\assets" "%TAURI_PKG%\Office\assets\" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\packages" "%TAURI_PKG%\Office\packages\" >nul
if errorlevel 1 exit /b 1
xcopy /E /I /Y "web\office\host" "%TAURI_PKG%\Office\host\" >nul
if errorlevel 1 exit /b 1
rem Portable layout: bundled pwsh must sit beside the exe too under tools\powershell.
if exist "%TAURI_DIR%\tools\powershell" (
  xcopy /E /I /Y "%TAURI_DIR%\tools\powershell" "%TAURI_PKG%\tools\powershell\" >nul
  if errorlevel 1 (
    echo ERROR: copy portable bundled pwsh failed.
    pause
    exit /b 1
  )
)
rem Portable layout: bundled python must sit beside the exe too under tools\python.
if exist "%TAURI_DIR%\tools\python" (
  xcopy /E /I /Y "%TAURI_DIR%\tools\python" "%TAURI_PKG%\tools\python\" >nul
  if errorlevel 1 (
    echo ERROR: copy portable bundled python failed.
    pause
    exit /b 1
  )
)
echo   artifacts ok.
rem Shell defaults are test, prod binary has prod baked in; still ship explicit prod launcher as safety net.
echo @echo off > "%TAURI_PKG%\WarrenQ-prod.bat"
echo rem WarrenQ prod runtime launcher: sets prod gateways then starts WarrenQ.exe. >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo rem NOTE: keep this file ASCII-only + CRLF. >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo setlocal >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo cd /d "%%~dp0" >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_BASE_URL=https://pure.warrenq.com/cloudtest >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_FRONT_BASE_URL=https://ufe.gildata.com >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_AI_BASE_URL=https://api.gildata.com/aidata-assistant-srv >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_COMP_AGENT_BASE_URL=https://api.gildata.com/aidata-assistant-srv/comp-agent >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_AI_AUTH_STYLE=raw >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo set GILDATA_LOGIN_ENV=production >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo start "" "WarrenQ.exe" >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo endlocal >> "%TAURI_PKG%\WarrenQ-prod.bat"
echo   launcher ok: %TAURI_PKG%\WarrenQ-prod.bat

echo === done ===
echo installer: %TAURI_DIR%\target\release\bundle\nsis\
echo portable : %TAURI_DIR%\target\release\WarrenQ.exe
echo dist     : %TAURI_PKG%\
echo runtime  : double-click %TAURI_PKG%\WarrenQ-prod.bat, it sets prod gateways for you
echo note: the portable exe needs codex-app-server.exe + codex-web-server.exe + dist\ beside it.
endlocal
