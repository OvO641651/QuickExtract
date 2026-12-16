@echo off
setlocal
if exist "%~dp0Start-Web.exe" (
    start "" "%~dp0Start-Web.exe"
) else if exist "%~dp0release\Web\Start-Web.exe" (
    start "" "%~dp0release\Web\Start-Web.exe"
) else (
    echo Missing Start-Web.exe. Run scripts\Build-Release.ps1 first.
    exit /b 1
)
