@echo off
setlocal
cd /d "%~dp0"
py -3 -m PyInstaller --noconfirm --clean --windowed --name QuickExtract quickextract.py
if errorlevel 1 exit /b 1
echo.
echo Build complete: dist\QuickExtract\QuickExtract.exe
