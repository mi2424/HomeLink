@echo off
rem Removes the HomeLink background service from this PC.
rem Windows will ask for administrator permission.
"%~dp0homelink.exe" --uninstall
