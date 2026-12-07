@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-windows-portable.ps1" %*
set "filemaster_exit=%errorlevel%"
echo.
pause
exit /b %filemaster_exit%
