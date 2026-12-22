@echo off
rem Lets other PCs on the network reach HomeLink on this PC.
rem Removes any firewall rule that blocks homelink.exe and opens HomeLink's two ports.
rem Needs administrator rights; asks for them if it does not have them.

net session >nul 2>&1
if errorlevel 1 (
    echo Asking for administrator rights...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
)

powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$ErrorActionPreference = 'Continue';" ^
  "$old = @(Get-NetFirewallApplicationFilter -Program '*homelink.exe' -ErrorAction SilentlyContinue | Get-NetFirewallRule);" ^
  "$old += @(Get-NetFirewallRule -DisplayName 'HomeLink*' -ErrorAction SilentlyContinue);" ^
  "Write-Host ('Old HomeLink rules removed: ' + $old.Count);" ^
  "$old | Remove-NetFirewallRule -ErrorAction SilentlyContinue;" ^
  "New-NetFirewallRule -DisplayName 'HomeLink connections' -Direction Inbound -Protocol TCP -LocalPort 47801 -Action Allow | Out-Null;" ^
  "New-NetFirewallRule -DisplayName 'HomeLink discovery' -Direction Inbound -Protocol UDP -LocalPort 47800 -Action Allow | Out-Null;" ^
  "if (Get-NetFirewallRule -DisplayName 'HomeLink connections' -ErrorAction SilentlyContinue) { Write-Host 'Done. HomeLink can now be reached from other PCs.' } else { Write-Host 'FAILED. Send a photo of this window.' }"

echo.
pause
