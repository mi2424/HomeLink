@echo off
rem Double-click this file. It tests homelink.exe in this folder and opens a report.
echo Testing HomeLink, this takes about 30 seconds...
echo A HomeLink window may open and close. Please wait.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0diagnose.ps1"
echo.
echo Done. The report is in homelink-report.txt in this folder.
pause
