; WarrenQ F1 NSIS installer hooks (Tauri v2 `bundle > windows > nsis > installerHooks`).
;
; Background:
; - Tauri's default installer.nsi already calls `CheckIfAppIsRunning` for the main
;   binary only (RestartManager file-lock check on `$INSTDIR\WarrenQ.exe`).
; - It does NOT cover background sidecars `codex-app-server.exe` / `codex-web-server.exe`,
;   nor a prod `ai-data-agent.exe` launcher holding :21956 / :18705.
;   Overwriting while they run means file-in-use errors or stale processes after upgrade.
;
; What these hooks do:
; - PREINSTALL / PREUNINSTALL: one bilingual OK/Cancel prompt when ANY of the four
;   images is running (foreground window or background service), then best-effort
;   `RmShutdown` the RestartManager session plus `taskkill /F` all four images.
;   Cancel aborts install/uninstall; silent mode auto-kills without prompting.
; - Detection is image-name based (`tasklist | find`), so portable copies running
;   from another folder (e.g. dist/tauri) are caught too, not just $INSTDIR paths.
;
; Notes:
; - `nsExec::Exec` 隐藏执行（NSIS 自带插件，无黑窗），退出码语义与 `ExecWait` 一致：
;   管道末尾 `find` 找到=0 / 未找到=1，经 `cmd /C` 透出后 `Pop $8` 取回。
;   检测仍经 `cmd /C`（`tasklist | find` 管道必须走 shell 解析）；关闭逐个单杀，
;   不再用 `&` 连接（`nsExec` 下分开调更稳，输出直接丢弃无需 `>NUL`）。
; - Labels use a ${__LINE__} suffix so this macro can expand in both install and
;   uninstall sections without duplicate-label errors (same trick as utils.nsh).
; - Keep this file UTF-8 (NSIS Unicode build). The MessageBox text is bilingual
;   (Chinese + English) on purpose: one file serves all installer languages.
; - Macro args are bare words (no quotes, no spaces):
;   !insertmacro AI_DATA_AGENT_CHECK_AND_KILL <cnWord> <enWord>

!macro AI_DATA_AGENT_CHECK_AND_KILL cnWord enWord
  !define UniqueID__AIKILL ${__LINE__}
  StrCpy $R9 0
  nsExec::Exec '"$SYSDIR\cmd.exe" /C tasklist /FI "IMAGENAME eq WarrenQ.exe" 2>NUL | find /I "WarrenQ.exe" >NUL'
  Pop $8
  ${If} $8 == 0
    StrCpy $R9 1
  ${EndIf}
  nsExec::Exec '"$SYSDIR\cmd.exe" /C tasklist /FI "IMAGENAME eq ai-data-agent-desktop.exe" 2>NUL | find /I "ai-data-agent-desktop.exe" >NUL'
  Pop $8
  ${If} $8 == 0
    StrCpy $R9 1
  ${EndIf}
  nsExec::Exec '"$SYSDIR\cmd.exe" /C tasklist /FI "IMAGENAME eq ai-data-agent.exe" 2>NUL | find /I "ai-data-agent.exe" >NUL'
  Pop $8
  ${If} $8 == 0
    StrCpy $R9 1
  ${EndIf}
  nsExec::Exec '"$SYSDIR\cmd.exe" /C tasklist /FI "IMAGENAME eq codex-app-server.exe" 2>NUL | find /I "codex-app-server.exe" >NUL'
  Pop $8
  ${If} $8 == 0
    StrCpy $R9 1
  ${EndIf}
  nsExec::Exec '"$SYSDIR\cmd.exe" /C tasklist /FI "IMAGENAME eq codex-web-server.exe" 2>NUL | find /I "codex-web-server.exe" >NUL'
  Pop $8
  ${If} $8 == 0
    StrCpy $R9 1
  ${EndIf}
  ${If} $R9 == 1
    IfSilent kill__AIKILL_${UniqueID__AIKILL} 0
    MessageBox MB_OKCANCEL "检测到 WarrenQ F1 正在运行(前台窗口或后台服务 codex-app-server / codex-web-server)，${cnWord}将关闭运行中的程序。$\n$\nDetected WarrenQ F1 is running (foreground window or background service). This ${enWord} will close it.$\n$\n点击确定关闭并继续，点击取消退出。Click OK to close and continue, Cancel to quit." IDOK kill__AIKILL_${UniqueID__AIKILL} IDCANCEL cancel__AIKILL_${UniqueID__AIKILL}
    kill__AIKILL_${UniqueID__AIKILL}:
      !insertmacro RestartManager_StartSession $R0
      ${If} $R0 != ""
        !insertmacro RestartManager_RegisterFile $R0 "$INSTDIR\WarrenQ.exe"
        !insertmacro RestartManager_RegisterFile $R0 "$INSTDIR\ai-data-agent-desktop.exe"
        !insertmacro RestartManager_RegisterFile $R0 "$INSTDIR\codex-app-server.exe"
        !insertmacro RestartManager_RegisterFile $R0 "$INSTDIR\codex-web-server.exe"
        System::Call 'RSTRTMGR::RmShutdown(p R0, i ${RmForceShutdown}, p 0) i .r0'
        !insertmacro RestartManager_EndSession $R0
      ${EndIf}
      nsExec::Exec '"$SYSDIR\cmd.exe" /C taskkill /F /IM WarrenQ.exe'
      Pop $8
      nsExec::Exec '"$SYSDIR\cmd.exe" /C taskkill /F /IM ai-data-agent-desktop.exe'
      Pop $8
      nsExec::Exec '"$SYSDIR\cmd.exe" /C taskkill /F /IM ai-data-agent.exe'
      Pop $8
      nsExec::Exec '"$SYSDIR\cmd.exe" /C taskkill /F /IM codex-app-server.exe'
      Pop $8
      nsExec::Exec '"$SYSDIR\cmd.exe" /C taskkill /F /IM codex-web-server.exe'
      Pop $8
      Sleep 1000
      Goto done__AIKILL_${UniqueID__AIKILL}
    cancel__AIKILL_${UniqueID__AIKILL}:
      Abort "用户取消: WarrenQ F1 正在运行。User cancelled: WarrenQ F1 is running."
    done__AIKILL_${UniqueID__AIKILL}:
  ${EndIf}
  !undef UniqueID__AIKILL
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro AI_DATA_AGENT_CHECK_AND_KILL 安装 install
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro AI_DATA_AGENT_CHECK_AND_KILL 卸载 uninstall
!macroend

; Office flattened from Addin\Office to Office beside the exe. Upgrades in update
; mode do not run the old uninstaller, so drop the legacy tree here; the bare
; RMDir on Addin only removes it when empty, keeping any other content intact.
!macro NSIS_HOOK_POSTINSTALL
  RMDir /r "$INSTDIR\Addin\Office"
  RMDir "$INSTDIR\Addin"
!macroend
