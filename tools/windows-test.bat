@echo off
rem Double-click launcher for windows-test.ps1 (same folder). Extra arguments are passed on.
rem Start from the launcher's own folder: the work folder (fepor-test) is created there.
pushd "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0windows-test.ps1" %*
pause
