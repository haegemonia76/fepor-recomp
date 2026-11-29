@echo off
rem Double-click launcher for the automatic Windows check (windows-test.ps1 -Check, same folder).
rem Add -Controller to also test a plugged-in gamepad: windows-check.bat -Controller
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0windows-test.ps1" -Check %*
pause
