; Enterprise installer hooks (tauri.enterprise.json -> bundle.windows.nsis.installerHooks).
;
; ant-queen's certificate is issued by the company's own CA, which a fresh computer does not trust, so
; sign-in fails with "could not reach ant-queen". This puts "SRT AI Platform Root CA" into the signed-in
; person's own Trusted Root store (no administrator rights needed), which is the store the app reads.
;
; Windows asks the person to confirm adding a root certificate; that is Windows' own prompt and cannot
; be skipped without administrator rights. It is only asked when the certificate is not already trusted,
; so updates do not ask again.
;
; The certificate is public (certs\srt-ai-platform-root-ca.cer, shipped as a resource). Uninstalling leaves
; it in place: other company tools on the same computer may rely on it.

!define ANT_ROOT_CA_SHA1 "E8F2DE1802873DE02BF54DE899AC58626DF7188A"

!macro NSIS_HOOK_POSTINSTALL
  ; certutil -store exits non-zero when no certificate with that hash is there.
  nsExec::ExecToStack '"$SYSDIR\certutil.exe" -user -store Root ${ANT_ROOT_CA_SHA1}'
  Pop $0
  Pop $1
  ${If} $0 != 0
    DetailPrint "Trusting the company root certificate (SRT AI Platform Root CA)"
    nsExec::ExecToLog '"$SYSDIR\certutil.exe" -user -addstore -f Root "$INSTDIR\certs\srt-ai-platform-root-ca.cer"'
    Pop $0
    ${If} $0 != 0
      ; Not fatal: the app still installs, and its sign-in error says what to do.
      DetailPrint "The company root certificate was not added (certutil exit $0)"
    ${EndIf}
  ${EndIf}
!macroend
