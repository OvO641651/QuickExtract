@echo off
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0Start-Web-Release.ps1"
if errorlevel 1 pause
endlocal
