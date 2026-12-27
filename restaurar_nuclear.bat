@echo off
rem Arrastra uno o varios videos sobre este archivo para restaurarlos.
setlocal DisableDelayedExpansion

set "EXE=%~dp0vidrestore-rs.exe"
if exist "%EXE%" goto found
set "EXE=%~dp0target\release\vidrestore-rs.exe"
if exist "%EXE%" goto found

echo No se encontro vidrestore-rs.exe.
echo Colocalo junto a este archivo o compilalo con: cargo build --release
pause
exit /b 1

:found
rem Al arrastrar, el directorio actual puede ser otro: se anade bin\ al PATH.
set "PATH=%~dp0bin;%~dp0bin\realesrgan-ncnn-vulkan;%~dp0bin\rife-ncnn-vulkan;%PATH%"
if "%~1"=="" goto usage
set /a TOTAL=0
set /a FAILED=0

:next
if "%~1"=="" goto summary
set /a TOTAL+=1
echo.
echo Restaurando: "%~nx1"
"%EXE%" "%~f1" --preset nuclear
if "%ERRORLEVEL%"=="0" goto advance
set /a FAILED+=1
echo FALLO: "%~nx1"

:advance
shift
goto next

:summary
echo.
if not "%FAILED%"=="0" goto failures
echo Terminado. Videos restaurados: %TOTAL%
pause
exit /b 0

:failures
echo Terminado con errores. Fallaron %FAILED% de %TOTAL%.
pause
exit /b 1

:usage
echo Uso: arrastra uno o varios videos sobre restaurar_nuclear.bat
echo Se restauran con el preset nuclear; los originales no se modifican.
pause
exit /b 1
