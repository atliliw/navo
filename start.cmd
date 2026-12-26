@echo off
setlocal
cd /d "%~dp0"
if not exist "workspace" mkdir "workspace"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\launch.ps1"
if errorlevel 1 pause
endlocal
