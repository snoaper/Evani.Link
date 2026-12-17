; Evani.Link per-user installer for Windows (BUILD-PLAN M12a). Unsigned until M12b.
;
; Built by link/installer/windows/build-installer.ps1 with NSIS 3 (zlib licence),
; the same NSIS Tauri's bundler uses. No administrator rights except the one
; firewall step, which asks Windows for one Yes.
;
; Switches:
;   /S            silent (no pages; used for updates)
;   /NOFIREWALL   skip the firewall step (tests on a shared PC; M12a check 1)
;   /FORCE        don't stop for another copy of Evani.Link (Evani.App's built-in one);
;                 for tests only. Without it, a copy running with these settings stops
;                 the setup, and Evani.App's presence asks first.
; Uninstaller switches:
;   /S            silent
;   /PURGE        also delete pairings and settings (the box on the uninstall page)
;   /NOFIREWALL   leave the firewall rule alone

Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!ifndef VERSION
  !error "Pass /DVERSION=x.y.z"
!endif
!ifndef STAGE
  !error "Pass /DSTAGE=<folder with the programs and licences>"
!endif
!ifndef OUTFILE
  !define OUTFILE "Evani.Link-${VERSION}-setup.exe"
!endif
; The frozen bundle identifier (installer/macos/bundle-id.txt, passed by
; build-installer.ps1). The tray window keeps its browser data in
; %LOCALAPPDATA%\<bundle id> (WebView2), removed with /PURGE.
!ifndef BUNDLE_ID
  !define BUNDLE_ID "app.evani.link"
!endif

!define APP "Evani.Link"
!define PUBLISHER "Evani"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Evani.Link"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
; Must match link-agent's autostart::RUN_VALUE_NAME.
!define RUN_VALUE "Evani.Link"
; Explorer's right-click "Paste from another PC" (shared keyboard and mouse,
; Premium). Must match link-agent's product::input::paste_menu. It starts hidden
; (LegacyDisable); the agent shows it while the feature is on and adds one entry
; per paired computer.
!define PF_VERB "EvaniLink.PasteFrom"
!define PF_BG "Software\Classes\EvaniLink.PasteFrom.Background"
!define PF_FOLDER "Software\Classes\EvaniLink.PasteFrom.Folder"

!macro PasteFromVerb ROOT SUB
  WriteRegStr HKCU "Software\Classes\${ROOT}\shell\${PF_VERB}" "MUIVerb" "Paste from another PC"
  WriteRegStr HKCU "Software\Classes\${ROOT}\shell\${PF_VERB}" "Icon" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "Software\Classes\${ROOT}\shell\${PF_VERB}" "ExtendedSubCommandsKey" "${SUB}"
  WriteRegStr HKCU "Software\Classes\${ROOT}\shell\${PF_VERB}" "LegacyDisable" ""
!macroend

Name "${APP}"
OutFile "${OUTFILE}"
; The install path never changes between versions, so the firewall rule (tied
; to the agent's path) keeps working after silent updates.
InstallDir "$LOCALAPPDATA\Programs\Evani.Link"
BrandingText "${APP} ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "FileDescription" "${APP} installer"
VIAddVersionKey "LegalCopyright" "Evani"

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"
!include "x64.nsh"

!define MUI_ICON "${STAGE}\icon.ico"
!define MUI_UNICON "${STAGE}\icon.ico"
!define MUI_ABORTWARNING

!define MUI_WELCOMEPAGE_TITLE "Install ${APP}"
!define MUI_WELCOMEPAGE_TEXT "${APP} links your own computers directly, so one can run jobs for another.$\r$\n$\r$\nIt installs for you only, in your own folder. At the end, Windows asks once for an administrator's Yes: that adds one firewall rule so your other computers can reach this one. If you say No, Evani.Link still works, and you can fix the firewall later from its window."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Open Evani.Link"
!define MUI_FINISHPAGE_RUN_FUNCTION OpenWindow
!insertmacro MUI_PAGE_FINISH

UninstPage custom un.OptionsPage un.OptionsLeave
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Var NoFirewall
Var Purge
Var PurgeBox
Var PowerShell

; The installer is a 32-bit program: use the 64-bit PowerShell on 64-bit Windows
; (sysnative), so close-running.ps1 sees the programs as they are.
!macro FindPowerShell
  StrCpy $PowerShell "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${If} ${RunningX64}
  ${AndIf} ${FileExists} "$WINDIR\sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $PowerShell "$WINDIR\sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}
!macroend

; Before anything is touched: is there another copy of Evani.Link on this PC (the one
; built into Evani.App)? Two copies must never share one identity, and this setup
; must never stop a copy that isn't its own. check-other-copy.ps1 only reads.
;   10: a copy runs with these settings: stop, say why (silent: stop without a box).
;   11: Evani.App is installed: ask first, "No" is the default (silent: carry on, so
;       updates of an install that already exists still work).
!macro CheckOtherCopy
  InitPluginsDir
  !insertmacro FindPowerShell
  File "/oname=$PLUGINSDIR\check-other-copy.ps1" "${STAGE}\check-other-copy.ps1"
  nsExec::ExecToStack '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$PLUGINSDIR\check-other-copy.ps1" -InstallDir "$INSTDIR"'
  Pop $0
  Pop $1
  ${If} $0 == "10"
    ${IfNot} ${Silent}
      MessageBox MB_OK|MB_ICONSTOP "Evani.App already includes Evani.Link on this PC; you don't need this installer.$\r$\n$\r$\nA copy of Evani.Link is running right now with your settings. This setup would stop it and replace it with a different version, so it will not go on. Nothing was changed.$\r$\n$\r$\nUse this setup only on a PC without Evani.App."
    ${EndIf}
    SetErrorLevel 3
    Quit
  ${ElseIf} $0 == "11"
  ${AndIfNot} ${Silent}
    MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "Evani.App already includes Evani.Link on this PC; you don't need this installer.$\r$\n$\r$\nInstalling a second copy can leave two versions of Evani.Link on one PC. Use this setup only on a PC without Evani.App.$\r$\n$\r$\nInstall anyway?" IDYES +3
    SetErrorLevel 3
    Quit
  ${EndIf}
!macroend

Function .onInit
  StrCpy $NoFirewall "0"
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/NOFIREWALL" $R1
  ${IfNot} ${Errors}
    StrCpy $NoFirewall "1"
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/FORCE" $R1
  ${If} ${Errors}
    !insertmacro CheckOtherCopy
  ${EndIf}
  ClearErrors
FunctionEnd

; Closes the running agent, tray app and updater of this install (politely
; first, then by process ID after 10 s), so no file is in use and Windows never
; asks for a restart (robustness 5).
!macro CloseRunning
  InitPluginsDir
  !insertmacro FindPowerShell
  File "/oname=$PLUGINSDIR\close-running.ps1" "${STAGE}\close-running.ps1"
  nsExec::ExecToLog '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$PLUGINSDIR\close-running.ps1" -InstallDir "$INSTDIR"'
  Pop $0
  ${If} $0 != "0"
    DetailPrint "Some Evani.Link programs didn't close in time."
  ${EndIf}
!macroend

Section "Evani.Link" SecMain
  SectionIn RO
  !insertmacro CloseRunning
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File "${STAGE}\evani-link-agent.exe"
  File "${STAGE}\evani-link-tray.exe"
  File "${STAGE}\evani-link.exe"
  File "${STAGE}\evani-link-updater.exe"
  File "${STAGE}\evani-link-firewall.exe"
  File "${STAGE}\evani-link-camera-setup.exe"
  File "${STAGE}\evani-link-microphone-setup.exe"
  File "${STAGE}\evani-link-jobhost.exe"
  File "${STAGE}\icon.ico"
  File "${STAGE}\close-running.ps1"
  File "${STAGE}\check-other-copy.ps1"
  SetOutPath "$INSTDIR\licences"
  File /r "${STAGE}\licences\*.*"
  SetOutPath "$INSTDIR"

  ; Start at sign-in: the agent, which starts the tray app.
  WriteRegStr HKCU "${RUN_KEY}" "${RUN_VALUE}" '"$INSTDIR\evani-link-agent.exe" --autostart'

  CreateShortCut "$SMPROGRAMS\Evani.Link.lnk" "$INSTDIR\evani-link-tray.exe" "--show" "$INSTDIR\icon.ico" 0

  ; Right-click "Paste from another PC" on a folder, a folder's background and
  ; the Desktop, with its "Newest copy" entry (hidden until the feature is on).
  !insertmacro PasteFromVerb "Directory\Background" "EvaniLink.PasteFrom.Background"
  !insertmacro PasteFromVerb "DesktopBackground" "EvaniLink.PasteFrom.Background"
  !insertmacro PasteFromVerb "Directory" "EvaniLink.PasteFrom.Folder"
  WriteRegStr HKCU "${PF_BG}\shell\00newest" "MUIVerb" "Newest copy from any PC"
  WriteRegStr HKCU "${PF_BG}\shell\00newest\command" "" '"$INSTDIR\evani-link.exe" paste-from --newest --into "%V" --window'
  WriteRegStr HKCU "${PF_FOLDER}\shell\00newest" "MUIVerb" "Newest copy from any PC"
  WriteRegStr HKCU "${PF_FOLDER}\shell\00newest\command" "" '"$INSTDIR\evani-link.exe" paste-from --newest --into "%1" --window'

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"

  ; The one firewall rule (one Windows Yes). The helper adds it only if it is
  ; missing, and never a second one.
  ${If} $NoFirewall == "0"
    DetailPrint "Asking Windows to let your other computers reach Evani.Link (one administrator Yes)…"
    ExecShellWait "runas" "$INSTDIR\evani-link-firewall.exe" 'add --agent "$INSTDIR\evani-link-agent.exe"' SW_HIDE
  ${Else}
    DetailPrint "Firewall step skipped (/NOFIREWALL)."
  ${EndIf}

  ; Start the agent now (it starts the tray app).
  Delete "$INSTDIR\updating.lock"
  Exec '"$INSTDIR\evani-link-agent.exe" --autostart'
SectionEnd

Function OpenWindow
  Exec '"$INSTDIR\evani-link-tray.exe" --show'
FunctionEnd

; ------------------------------------------------------------------ uninstall

Function un.onInit
  StrCpy $NoFirewall "0"
  StrCpy $Purge "0"
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "/NOFIREWALL" $R1
  ${IfNot} ${Errors}
    StrCpy $NoFirewall "1"
  ${EndIf}
  ClearErrors
  ${GetOptions} $R0 "/PURGE" $R1
  ${IfNot} ${Errors}
    StrCpy $Purge "1"
  ${EndIf}
FunctionEnd

Function un.OptionsPage
  !insertmacro MUI_HEADER_TEXT "Uninstall Evani.Link" "Your pairings and settings are kept unless you tick the box."
  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateLabel} 0 0 100% 36u "Evani.Link will be removed from this computer. Your other computers keep working with each other.$\r$\n$\r$\nKeep the box clear to keep your pairings, so a later install links up again by itself."
  Pop $0
  ${NSD_CreateCheckbox} 0 48u 100% 12u "Also delete my pairings and settings"
  Pop $PurgeBox
  nsDialogs::Show
FunctionEnd

Function un.OptionsLeave
  ${NSD_GetState} $PurgeBox $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $Purge "1"
  ${EndIf}
FunctionEnd

Section "Uninstall"
  ; Stop the tray and agent; remove the start-up entry (and with /PURGE the
  ; data folders and the key-store entry) through the program's own command.
  InitPluginsDir
  !insertmacro FindPowerShell
  ${If} ${FileExists} "$INSTDIR\close-running.ps1"
    nsExec::ExecToLog '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$INSTDIR\close-running.ps1" -InstallDir "$INSTDIR"'
    Pop $0
  ${EndIf}
  ; Never delete the settings while another copy of Evani.Link (Evani.App's own)
  ; runs with them: they are its identity and pairings too.
  ${If} $Purge == "1"
  ${AndIf} ${FileExists} "$INSTDIR\check-other-copy.ps1"
    nsExec::ExecToLog '"$PowerShell" -NoProfile -NonInteractive -ExecutionPolicy Bypass -WindowStyle Hidden -File "$INSTDIR\check-other-copy.ps1" -InstallDir "$INSTDIR"'
    Pop $0
    ${If} $0 == "10"
      StrCpy $Purge "0"
      DetailPrint "Evani.App's own Evani.Link uses these settings, so your pairings and settings were kept."
    ${EndIf}
  ${EndIf}
  ${If} $Purge == "1"
    nsExec::ExecToLog '"$INSTDIR\evani-link.exe" agent uninstall --purge'
    Pop $0
    ; The window's own data (remembered choices, browser cache).
    RMDir /r "$LOCALAPPDATA\${BUNDLE_ID}"
    Push $0
  ${Else}
    nsExec::ExecToLog '"$INSTDIR\evani-link.exe" agent uninstall'
  ${EndIf}
  Pop $0
  DeleteRegValue HKCU "${RUN_KEY}" "${RUN_VALUE}"

  ; The firewall rule, by name and path (one Windows Yes).
  ${If} $NoFirewall == "0"
    ExecShellWait "runas" "$INSTDIR\evani-link-firewall.exe" 'remove --agent "$INSTDIR\evani-link-agent.exe"' SW_HIDE
    nsExec::ExecToStack 'netsh advfirewall firewall show rule name="Evani.Link agent (incoming)"'
    Pop $0
    Pop $1
    ${If} $0 == "0"
    ${AndIfNot} ${Silent}
      MessageBox MB_OK|MB_ICONINFORMATION "The firewall rule $\"Evani.Link agent (incoming)$\" is still there. It's harmless now that Evani.Link is gone. To remove it, open Windows Defender Firewall, Advanced settings, Inbound Rules."
    ${EndIf}
  ${EndIf}

  Delete "$SMPROGRAMS\Evani.Link.lnk"
  ; The right-click "Paste from another PC" menu and every entry in it.
  DeleteRegKey HKCU "Software\Classes\Directory\Background\shell\${PF_VERB}"
  DeleteRegKey HKCU "Software\Classes\DesktopBackground\shell\${PF_VERB}"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\${PF_VERB}"
  DeleteRegKey HKCU "${PF_BG}"
  DeleteRegKey HKCU "${PF_FOLDER}"
  Delete "$INSTDIR\evani-link-agent.exe"
  Delete "$INSTDIR\evani-link-tray.exe"
  Delete "$INSTDIR\evani-link.exe"
  Delete "$INSTDIR\evani-link-updater.exe"
  Delete "$INSTDIR\evani-link-firewall.exe"
  Delete "$INSTDIR\evani-link-camera-setup.exe"
  Delete "$INSTDIR\evani-link-microphone-setup.exe"
  Delete "$INSTDIR\evani-link-jobhost.exe"
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\close-running.ps1"
  Delete "$INSTDIR\check-other-copy.ps1"
  Delete "$INSTDIR\updating.lock"
  RMDir /r "$INSTDIR\licences"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINST_KEY}"
SectionEnd
