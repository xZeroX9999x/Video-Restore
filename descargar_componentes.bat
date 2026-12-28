@echo off
rem Descarga FFmpeg, Real-ESRGAN y RIFE en la carpeta bin\ (requiere internet).
setlocal DisableDelayedExpansion

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\setup_bins.ps1" -Download
set "CODE=%ERRORLEVEL%"
if "%CODE%"=="0" goto done

echo.
echo ERROR: no se pudieron descargar todos los componentes.
echo Revisa tu conexion a internet y vuelve a ejecutar este archivo.

:done
pause
exit /b %CODE%
