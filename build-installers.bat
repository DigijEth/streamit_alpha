@echo off
rem Double-click to build both StreamIt apps and their installers.
rem The installers are written to installer\Output\. Nothing is installed.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0build-installers.ps1"
echo.
if errorlevel 1 (echo The build FAILED. See the message above.) else (echo Build finished.)
pause
