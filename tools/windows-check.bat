@echo off
rem Double-click launcher for the automatic Windows check (windows-test.ps1 -Check, same folder).
rem Add -Controller to also test a plugged-in gamepad: windows-check.bat -Controller
rem Start from the launcher's own folder: the work folder (fepor-test) is created there.
pushd "%~dp0"
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0windows-test.ps1" -Check %*
pause
