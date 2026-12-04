@echo off
rem Double-click launcher of the portable kit (copied as "Iniciar NightMail.cmd"): runs iniciar.ps1 next to it.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0iniciar.ps1"
