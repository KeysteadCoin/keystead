; Keystead's NSIS hooks (tauri.conf.json bundle.windows.nsis.installerHooks).
;
; Uninstall: remove the Windows Firewall rule the wallet's "Allow Keystead
; through Windows Firewall" button adds (owner, 2026-12-09), if there is one.
; Only on a real uninstall: an update runs the old uninstaller too
; ($UpdateMode = 1), and the rule stays then. Deleting a firewall rule needs
; administrator rights, so Windows asks once, and only when the rule exists.

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    nsExec::ExecToStack 'netsh advfirewall firewall show rule name="Keystead wallet (P2P)"'
    Pop $0
    Pop $1
    ${If} $0 = 0
      ExecShellWait "runas" "netsh" 'advfirewall firewall delete rule name="Keystead wallet (P2P)"' SW_HIDE
    ${EndIf}
  ${EndIf}
!macroend

; Install: a "Keystead (testnet)" Start menu shortcut beside Keystead's own,
; starting the same program with --testnet (owner, 2026-12-20: 1.0.0 starts
; on mainnet; testnet by explicit choice, in its own data folder).
!macro NSIS_HOOK_POSTINSTALL
  CreateShortcut "$SMPROGRAMS\Keystead (testnet).lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "--testnet" "$INSTDIR\${MAINBINARYNAME}.exe" 0
!macroend

; Uninstall: that shortcut goes too, on a real uninstall only (an update
; runs the old uninstaller first, and the new installer makes it again).
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    Delete "$SMPROGRAMS\Keystead (testnet).lnk"
  ${EndIf}
!macroend
