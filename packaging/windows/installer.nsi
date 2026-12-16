; ShellAX per-user installer (no admin).
; Build:
;   makensis -DSRC=<dir with shellax.exe> -DOUT=<setup.exe> [-DEDITION=full|base] [-DEXT_STAGE_DIR=<ext_dir>] installer.nsi
Unicode true
SetCompressor /SOLID lzma
SetCompressorDictSize 64
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!define APP "ShellAX"
!define VER "1.6.8"
!ifndef EDITION
  !define EDITION "full"
!endif
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ShellAX"
!define APP_PATHS_KEY "Software\Microsoft\Windows\CurrentVersion\App Paths\shellax.exe"
!define CTX_BG_KEY "Software\Classes\Directory\Background\shell\ShellAX"
!define CTX_DIR_KEY "Software\Classes\Directory\shell\ShellAX"

Name "${APP} ${VER}"
OutFile "${OUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\${APP}"
InstallDirRegKey HKCU "Software\${APP}" "InstallDir"

!define MUI_ICON "shellax.ico"
!define MUI_UNICON "shellax.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\shellax.exe"
!define MUI_FINISHPAGE_RUN_PARAMETERS "--from-shortcut"
!define MUI_COMPONENTSPAGE_SMALLDESC

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

; Component presets (1-based for SectionIn; 0-based for SetCurInstType)
InstType "完整版 (Full)"
InstType "开发版 (Dev)"
InstType "运维版 (Ops)"
InstType "基础版 (Base)"
InstType "/CUSTOMSTRING=自定义 (Custom)"

VIProductVersion "1.6.8.0"
VIAddVersionKey /LANG=0 "ProductName" "${APP}"
VIAddVersionKey /LANG=0 "FileDescription" "${APP} Setup (${EDITION})"
VIAddVersionKey /LANG=0 "FileVersion" "${VER}"
VIAddVersionKey /LANG=0 "LegalCopyright" "ShellAX"

LangString DESC_SecCore ${LANG_SIMPCHINESE} "ShellAX 核心程序（SSH / SFTP / 端口转发 / 内置工具箱 / CLI），必需组件。"
LangString DESC_SecCore ${LANG_ENGLISH} "ShellAX core application (SSH / SFTP / Port Forwarding / Built-in Toolbox / CLI). Required."
LangString DESC_SecWinOps ${LANG_SIMPCHINESE} "Windows 运维套件（内嵌 RDP、WinRM/PSRP 远程管理、事件日志、计划任务与 IIS）。"
LangString DESC_SecWinOps ${LANG_ENGLISH} "Windows Server Ops Suite (embedded RDP, WinRM/PSRP management, Event Logs, Tasks, and IIS)."
LangString DESC_SecDocker ${LANG_SIMPCHINESE} "Docker 容器管理扩展（容器 / Compose / 镜像 / 卷 / 网络管理）。"
LangString DESC_SecDocker ${LANG_ENGLISH} "Docker Engine management extension (containers, Compose, images, volumes, networks)."
LangString DESC_SecToolbox ${LANG_SIMPCHINESE} "离线工具箱 WASM 扩展包（中文转换、世界时钟、图像/二维码、PDF 处理与渲染）。"
LangString DESC_SecToolbox ${LANG_ENGLISH} "Offline Toolbox WASM packs (Chinese language, World Time, Image/QR, PDF tools & rendering)."

Var PendingExts

Function .onInit
  StrCpy $PendingExts ""
  !if "${EDITION}" == "base"
    ; Base edition defaults to InstType index 3 ("基础版 (Base)") so interactive installs default
    ; to minimal core and silent /S auto-updates never trigger optional extension queues.
    SetCurInstType 3
  !endif
FunctionEnd

; Retry deleting a binary that may still be exiting during `/S` silent auto-update.
Function WaitDeleteFile
  Exch $0
  Push $1
  StrCpy $1 0
wait_loop:
  IfFileExists "$0" 0 wait_done
  ClearErrors
  Delete "$0"
  IfErrors 0 wait_done
  IntOp $1 $1 + 1
  IntCmp $1 60 wait_done
  Sleep 500
  Goto wait_loop
wait_done:
  Pop $1
  Pop $0
FunctionEnd

; Queue an extension id for Base first-run download inside ShellAX (never runs under /S).
Function AppendPendingExt
  Exch $0
  IfSilent skip_append
  ${If} $PendingExts == ""
    StrCpy $PendingExts '"$0"'
  ${Else}
    StrCpy $PendingExts '$PendingExts,"$0"'
  ${EndIf}
skip_append:
  Pop $0
FunctionEnd

; Persist queued extensions to %LOCALAPPDATA%\shellax\pending-extensions.json (never runs under /S).
Function WritePendingExtensions
  IfSilent skip_write
  ${If} $PendingExts == ""
    Goto skip_write
  ${EndIf}
  CreateDirectory "$LOCALAPPDATA\shellax"
  ClearErrors
  FileOpen $0 "$LOCALAPPDATA\shellax\pending-extensions.json" w
  IfErrors skip_write
  FileWrite $0 "[$PendingExts]"
  FileClose $0
skip_write:
FunctionEnd

!macro EmbedFullPack PACK_ID
  !ifdef EXT_STAGE_DIR
    !if /FileExists "${EXT_STAGE_DIR}\${PACK_ID}\*"
      SetOutPath "$INSTDIR\extensions\${PACK_ID}"
      File /nonfatal /r "${EXT_STAGE_DIR}\${PACK_ID}\*"
    !endif
  !endif
!macroend

; 应用内更新以 `/S /RESTART` 静默运行：先等旧进程退出（运行中的 shellax.exe 删不掉），
; 所有选中组件安装完成后在末尾隐藏节重新启动应用。手动安装不带 /RESTART，行为不变。
Section "ShellAX 核心程序 (Core)" SecCore
  SectionIn 1 2 3 4 RO
  SetShellVarContext current

  Push "$INSTDIR\shellax.exe"
  Call WaitDeleteFile
  Push "$INSTDIR\shellax-cli.exe"
  Call WaitDeleteFile

  SetOutPath "$INSTDIR"
  File "${SRC}\shellax.exe"
  File "${SRC}\shellax-cli.exe"
  File "${SRC}\THIRD_PARTY_NOTICES.md"
  File /nonfatal "${SRC}\edition.json"
  File /nonfatal "${SRC}\WINDOWS_TEST.md"

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateDirectory "$SMPROGRAMS\${APP}"
  CreateShortcut "$SMPROGRAMS\${APP}\${APP}.lnk" "$INSTDIR\shellax.exe" "--from-shortcut" "$INSTDIR\shellax.exe" 0
  CreateShortcut "$SMPROGRAMS\${APP}\Uninstall ${APP}.lnk" "$INSTDIR\Uninstall.exe"
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\shellax.exe" "--from-shortcut" "$INSTDIR\shellax.exe" 0

  WriteRegStr HKCU "Software\${APP}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\${APP}" "Edition" "${EDITION}"
  WriteRegStr HKCU "${UNKEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNKEY}" "DisplayVersion" "${VER}"
  WriteRegStr HKCU "${UNKEY}" "Publisher" "${APP}"
  WriteRegStr HKCU "${UNKEY}" "DisplayIcon" "$INSTDIR\shellax.exe"
  WriteRegStr HKCU "${UNKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNKEY}" "NoRepair" 1

  ; Per-user App Paths & Explorer context menu (works without admin; respect Settings opt-out on upgrades)
  StrCpy $0 0
  ClearErrors
  ReadRegDWORD $0 HKCU "Software\${APP}" "OptOutPath"
  ${If} ${Errors}
    StrCpy $0 0
  ${EndIf}
  ${If} $0 != 1
    WriteRegStr HKCU "${APP_PATHS_KEY}" "" "$INSTDIR\shellax.exe"
    WriteRegStr HKCU "${APP_PATHS_KEY}" "Path" "$INSTDIR"
    ; Safely append $INSTDIR to HKCU\Environment\Path without NSIS string-length truncation
    ExecWait '"$INSTDIR\shellax.exe" --register-path'
  ${EndIf}

  StrCpy $0 0
  ClearErrors
  ReadRegDWORD $0 HKCU "Software\${APP}" "OptOutCtxMenu"
  ${If} ${Errors}
    StrCpy $0 0
  ${EndIf}
  ${If} $0 != 1
    WriteRegStr HKCU "${CTX_BG_KEY}" "" "Open in ShellAX"
    WriteRegStr HKCU "${CTX_BG_KEY}" "Icon" "$INSTDIR\shellax.exe,0"
    WriteRegStr HKCU "${CTX_BG_KEY}\command" "" '"$INSTDIR\shellax.exe" --cwd "%V"'
    WriteRegStr HKCU "${CTX_DIR_KEY}" "" "Open in ShellAX"
    WriteRegStr HKCU "${CTX_DIR_KEY}" "Icon" "$INSTDIR\shellax.exe,0"
    WriteRegStr HKCU "${CTX_DIR_KEY}\command" "" '"$INSTDIR\shellax.exe" --cwd "%V"'
  ${EndIf}
SectionEnd

Section "Windows 运维套件 (WinRM / RDP)" SecWinOps
  SectionIn 1 3
  !if "${EDITION}" == "full"
    !ifdef EXT_STAGE_DIR
      !if /FileExists "${EXT_STAGE_DIR}\win-ops\*"
        Push "$INSTDIR\extensions\win-ops\shellax-ext-winops.exe"
        Call WaitDeleteFile
        SetOutPath "$INSTDIR\extensions\win-ops"
        File /nonfatal /r "${EXT_STAGE_DIR}\win-ops\*"
      !endif
    !endif
  !else
    IfSilent winops_silent
      Push "win-ops"
      Call AppendPendingExt
    winops_silent:
  !endif
SectionEnd

Section "Docker 容器管理" SecDocker
  SectionIn 1 2
  !if "${EDITION}" == "full"
    !ifdef EXT_STAGE_DIR
      !if /FileExists "${EXT_STAGE_DIR}\docker\*"
        Push "$INSTDIR\extensions\docker\shellax-ext-docker.exe"
        Call WaitDeleteFile
        SetOutPath "$INSTDIR\extensions\docker"
        File /nonfatal /r "${EXT_STAGE_DIR}\docker\*"
      !endif
    !endif
  !else
    IfSilent docker_silent
      Push "docker"
      Call AppendPendingExt
    docker_silent:
  !endif
SectionEnd

Section "离线工具箱扩展 (中文/时区/图像/PDF)" SecToolbox
  SectionIn 1
  !if "${EDITION}" == "full"
    !insertmacro EmbedFullPack "lang-zh"
    !insertmacro EmbedFullPack "worldtime"
    !insertmacro EmbedFullPack "image"
    !insertmacro EmbedFullPack "pdf"
    !insertmacro EmbedFullPack "pdf-render"
  !else
    IfSilent toolbox_silent
      Push "lang-zh"
      Call AppendPendingExt
      Push "worldtime"
      Call AppendPendingExt
      Push "image"
      Call AppendPendingExt
      Push "pdf"
      Call AppendPendingExt
      Push "pdf-render"
      Call AppendPendingExt
    toolbox_silent:
  !endif
SectionEnd

Section "-PostInstall"
  SetShellVarContext current
  !if "${EDITION}" == "base"
    IfSilent post_silent
      Call WritePendingExtensions
    post_silent:
  !endif
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/RESTART" $2
  IfErrors +2 0
    Exec '"$INSTDIR\shellax.exe" --from-shortcut'
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} $(DESC_SecCore)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecWinOps} $(DESC_SecWinOps)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDocker} $(DESC_SecDocker)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecToolbox} $(DESC_SecToolbox)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  SetShellVarContext current
  IfFileExists "$INSTDIR\shellax.exe" 0 +2
    ExecWait '"$INSTDIR\shellax.exe" --unregister-path'
  Delete "$INSTDIR\shellax.exe"
  Delete "$INSTDIR\shellax-cli.exe"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  Delete "$INSTDIR\edition.json"
  Delete "$INSTDIR\WINDOWS_TEST.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir /r "$INSTDIR\extensions"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}\${APP}.lnk"
  Delete "$SMPROGRAMS\${APP}\Uninstall ${APP}.lnk"
  RMDir "$SMPROGRAMS\${APP}"
  Delete "$DESKTOP\${APP}.lnk"
  DeleteRegKey HKCU "${UNKEY}"
  DeleteRegKey HKCU "Software\${APP}"
  DeleteRegKey HKCU "${APP_PATHS_KEY}"
  DeleteRegKey HKCU "${CTX_BG_KEY}"
  DeleteRegKey HKCU "${CTX_DIR_KEY}"
  ; user config (%APPDATA%\ShellAX) and data (%LOCALAPPDATA%\shellax, including user-installed extensions) are kept on purpose
SectionEnd
