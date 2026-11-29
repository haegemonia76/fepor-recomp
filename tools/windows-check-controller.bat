@echo off
rem Double-click launcher: automatic check plus the gamepad / Steam Controller test. Plug the controller in first.
rem Start from the launcher's own folder: the work folder (fepor-test) is created there.
pushd "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0windows-test.ps1" -Check -Controller %*
pause
