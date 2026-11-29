@echo off
rem Double-click launcher: automatic check plus the gamepad / Steam Controller test. Plug the controller in first.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0windows-test.ps1" -Check -Controller %*
pause
