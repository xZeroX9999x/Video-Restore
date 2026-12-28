; Instalador por usuario de Video-Restore (NSIS 3.10, MUI2).
; Lo compila scripts/empaquetar_windows.sh, que define:
;   VERSION, VERSION_NUM, STAGE (archivos preparados) y OUTPUT.
Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"

!define NOMBRE "Video-Restore"
!define CLAVE_APP "Software\Video-Restore"
!define CLAVE_DESINSTALAR "Software\Microsoft\Windows\CurrentVersion\Uninstall\Video-Restore"

Name "${NOMBRE}"
OutFile "${OUTPUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Video-Restore"
InstallDirRegKey HKCU "${CLAVE_APP}" "InstallDir"
ShowInstDetails show
ShowUninstDetails show

; makensis toma las rutas relativas desde la carpeta de este script.
!define MUI_ICON "icono.ico"
!define MUI_UNICON "icono.ico"
!define MUI_ABORTWARNING

!insertmacro MUI_PAGE_LICENSE "${STAGE}/LICENSE.txt"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Abrir ${NOMBRE}"
!define MUI_FINISHPAGE_RUN_FUNCTION AbrirPrograma
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "Spanish"

VIProductVersion "${VERSION_NUM}"
VIAddVersionKey /LANG=${LANG_SPANISH} "ProductName" "${NOMBRE}"
VIAddVersionKey /LANG=${LANG_SPANISH} "FileDescription" "Instalador de ${NOMBRE}"
VIAddVersionKey /LANG=${LANG_SPANISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_SPANISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_SPANISH} "LegalCopyright" "xZeroX9999x, licencia MIT"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "${NOMBRE} requiere Windows de 64 bits (x64)." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Function AbrirPrograma
  SetOutPath "$INSTDIR"
  Exec '"$INSTDIR\vidrestore-rs.exe"'
FunctionEnd

; Ejecuta setup_bins.ps1 para un solo componente.
; $R0 = valor de -Only, $R1 = archivo que debe quedar, $R2 = nombre visible.
Function DescargarComponente
  ; El instalador es de 32 bits: Sysnative da acceso al PowerShell de 64 bits.
  StrCpy $R3 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ${IfNot} ${FileExists} "$R3"
    StrCpy $R3 "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
  ${EndIf}

  DetailPrint "Descargando $R2. Puede tardar varios minutos..."
  nsExec::ExecToLog '"$R3" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\scripts\setup_bins.ps1" -Download -Only $R0'
  Pop $0
  ${If} $0 != 0
    ; El script devuelve 1 si falta FFmpeg aunque se pidiera otro componente:
    ; en ese caso solo se avisa si el archivo de este no ha quedado instalado.
    ${If} $R0 == "ffmpeg"
    ${OrIfNot} ${FileExists} "$R1"
      DetailPrint "No se pudo descargar $R2."
      MessageBox MB_OK|MB_ICONEXCLAMATION "No se pudo descargar $R2.$\r$\n$\r$\nLa instalación continuará. Puedes reintentarlo después ejecutando descargar_componentes.bat en:$\r$\n$INSTDIR" /SD IDOK
    ${EndIf}
  ${EndIf}
FunctionEnd

Section "Video-Restore" SecPrograma
  SectionIn RO

  SetOutPath "$INSTDIR\scripts"
  File "${STAGE}/scripts/setup_bins.ps1"

  ; Debe quedar el último: fija el directorio de trabajo de los accesos directos.
  SetOutPath "$INSTDIR"
  File "${STAGE}/vidrestore-rs.exe"
  File "${STAGE}/restaurar_nuclear.bat"
  File "${STAGE}/descargar_componentes.bat"
  File "${STAGE}/LEEME.txt"
  File "${STAGE}/LICENSE.txt"
  File "${STAGE}/LICENCIAS-TERCEROS.txt"
  WriteUninstaller "$INSTDIR\desinstalar.exe"

  CreateShortcut "$SMPROGRAMS\Video-Restore.lnk" "$INSTDIR\vidrestore-rs.exe"

  WriteRegStr HKCU "${CLAVE_APP}" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "DisplayName" "${NOMBRE}"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "Publisher" "xZeroX9999x"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "DisplayIcon" "$INSTDIR\vidrestore-rs.exe"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "UninstallString" '"$INSTDIR\desinstalar.exe"'
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "QuietUninstallString" '"$INSTDIR\desinstalar.exe" /S'
  WriteRegStr HKCU "${CLAVE_DESINSTALAR}" "URLInfoAbout" "https://github.com/xZeroX9999x/Video-Restore"
  WriteRegDWORD HKCU "${CLAVE_DESINSTALAR}" "NoModify" 1
  WriteRegDWORD HKCU "${CLAVE_DESINSTALAR}" "NoRepair" 1
SectionEnd

Section "Descargar FFmpeg (unos 119 MB)" SecFfmpeg
  AddSize 200000
  StrCpy $R0 "ffmpeg"
  StrCpy $R1 "$INSTDIR\bin\ffmpeg.exe"
  StrCpy $R2 "FFmpeg"
  Call DescargarComponente
SectionEnd

Section "Descargar Real-ESRGAN (unos 45 MB)" SecRealesrgan
  AddSize 55000
  StrCpy $R0 "realesrgan"
  StrCpy $R1 "$INSTDIR\bin\realesrgan-ncnn-vulkan\realesrgan-ncnn-vulkan.exe"
  StrCpy $R2 "Real-ESRGAN"
  Call DescargarComponente
SectionEnd

Section /o "Descargar RIFE (unos 432 MB)" SecRife
  AddSize 40000
  StrCpy $R0 "rife"
  StrCpy $R1 "$INSTDIR\bin\rife-ncnn-vulkan\rife-ncnn-vulkan.exe"
  StrCpy $R2 "RIFE"
  Call DescargarComponente
SectionEnd

Section "Acceso directo en el escritorio" SecEscritorio
  SetOutPath "$INSTDIR"
  CreateShortcut "$DESKTOP\Video-Restore.lnk" "$INSTDIR\vidrestore-rs.exe"
SectionEnd

; Sección oculta: calcula EstimatedSize (KB) sin contar archivos ajenos de $INSTDIR.
Section "-Tamaño"
  StrCpy $1 0
  ${If} ${FileExists} "$INSTDIR\bin\*.*"
    ${GetSize} "$INSTDIR\bin" "/S=0K" $1 $2 $3
  ${EndIf}
  SectionGetSize ${SecPrograma} $0
  IntOp $0 $0 + $1
  WriteRegDWORD HKCU "${CLAVE_DESINSTALAR}" "EstimatedSize" $0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecPrograma} "El programa y su acceso en el menú Inicio."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecFfmpeg} "Necesario: Video-Restore no funciona sin FFmpeg. Se descarga de internet."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecRealesrgan} "Opcional: escalado con IA. Sin él se escala con Lanczos."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecRife} "Opcional: interpolación de fotogramas con IA. Sin él se conservan los FPS. Descarga grande."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecEscritorio} "Crea un acceso directo en el escritorio."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Solo se borra lo instalado o descargado: la carpeta puede tener cosas del usuario.
Section "Uninstall"
  ClearErrors
  Delete "$INSTDIR\vidrestore-rs.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONEXCLAMATION "No se pudo borrar vidrestore-rs.exe. Cierra ${NOMBRE} y vuelve a desinstalar." /SD IDOK
    Abort
  ${EndIf}

  Delete "$INSTDIR\restaurar_nuclear.bat"
  Delete "$INSTDIR\descargar_componentes.bat"
  Delete "$INSTDIR\LEEME.txt"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\LICENCIAS-TERCEROS.txt"
  Delete "$INSTDIR\scripts\setup_bins.ps1"
  Delete "$INSTDIR\bin\ffmpeg.exe"
  Delete "$INSTDIR\bin\ffprobe.exe"
  RMDir /r "$INSTDIR\bin\realesrgan-ncnn-vulkan"
  RMDir /r "$INSTDIR\bin\rife-ncnn-vulkan"
  Delete "$INSTDIR\desinstalar.exe"

  ; Sin /r: solo se eliminan si han quedado vacías.
  RMDir "$INSTDIR\bin"
  RMDir "$INSTDIR\scripts"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\Video-Restore.lnk"
  Delete "$DESKTOP\Video-Restore.lnk"
  DeleteRegKey HKCU "${CLAVE_DESINSTALAR}"
  DeleteRegKey HKCU "${CLAVE_APP}"
SectionEnd
