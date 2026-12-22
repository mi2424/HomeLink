# Collects what is needed to find out why HomeLink does not start on a PC.
# Run it through diagnose.bat, which sits next to homelink.exe.
# It only reads system information and starts homelink.exe; it changes nothing
# outside its own folder. The result is saved to homelink-report.txt.

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $here
$exe = Join-Path $here 'homelink.exe'
$report = Join-Path $here 'homelink-report.txt'
$lines = New-Object System.Collections.Generic.List[string]
function Add($text) { $lines.Add([string]$text) }
function Section($title) { Add ''; Add "=== $title ===" }
function Try-Add($label, [scriptblock]$block) {
    try { Add ("{0}: {1}" -f $label, (& $block)) } catch { Add ("{0}: (could not read: {1})" -f $label, $_.Exception.Message) }
}

Add 'HomeLink diagnostic report'
Add (Get-Date -Format 'yyyy-MM-dd HH:mm:ss')

Section 'System'
Try-Add 'Windows' { $o = Get-CimInstance Win32_OperatingSystem; "$($o.Caption) build $($o.BuildNumber), $($o.OSArchitecture)" }
Try-Add 'Processor' { (Get-CimInstance Win32_Processor | Select-Object -First 1).Name }
Try-Add 'Memory (GB)' { [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1) }
Try-Add 'Model' { $c = Get-CimInstance Win32_ComputerSystem; "$($c.Manufacturer) $($c.Model)" }
try {
    foreach ($g in Get-CimInstance Win32_VideoController) {
        Add ("Graphics: {0} | driver {1} ({2}) | status {3} | {4}x{5}" -f $g.Name, $g.DriverVersion, $g.DriverDate, $g.Status, $g.CurrentHorizontalResolution, $g.CurrentVerticalResolution)
    }
} catch { Add "Graphics: (could not read: $($_.Exception.Message))" }

Section 'The exe'
if (-not (Test-Path $exe)) {
    Add 'homelink.exe is NOT in this folder. Put diagnose.bat, diagnose.ps1 and homelink.exe in the same folder.'
} else {
    $item = Get-Item $exe
    Add ("Size: {0} bytes, modified {1}" -f $item.Length, $item.LastWriteTime)
    Try-Add 'SHA256' { (Get-FileHash $exe -Algorithm SHA256).Hash }
    Try-Add 'Marked as downloaded from the internet' { [bool](Get-Item $exe -Stream Zone.Identifier -ErrorAction SilentlyContinue) }
}

Section 'Antivirus'
try {
    # Only the last two days, so unrelated older detections stay out of the report.
    $hits = Get-MpThreatDetection -ErrorAction Stop |
        Where-Object { $_.InitialDetectionTime -gt (Get-Date).AddDays(-2) } |
        Sort-Object InitialDetectionTime -Descending | Select-Object -First 5
    if (-not $hits) { Add 'Windows Defender: nothing blocked in the last two days' }
    foreach ($h in $hits) { Add ("Defender detection {0}: {1}" -f $h.InitialDetectionTime, ($h.Resources -join '; ')) }
} catch { Add "Windows Defender: (could not read: $($_.Exception.Message))" }
try {
    foreach ($a in Get-CimInstance -Namespace root/SecurityCenter2 -ClassName AntiVirusProduct -ErrorAction Stop) { Add "Installed antivirus: $($a.displayName)" }
} catch { Add 'Installed antivirus: (could not read)' }

# Starts the exe, waits, and reports whether it is still running or how it ended.
function Run-Test($title, $dataDir, $extraArgs, $seconds, $keepOpen) {
    Section $title
    $dir = Join-Path $here $dataDir
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    $err = Join-Path $here "$dataDir-stderr.txt"
    $out = Join-Path $here "$dataDir-stdout.txt"
    $argList = @('--data-dir', "`"$dir`"") + $extraArgs
    try {
        $p = Start-Process -FilePath $exe -ArgumentList $argList -PassThru -RedirectStandardError $err -RedirectStandardOutput $out
        # Reading the handle now is what lets PowerShell report the exit code later.
        $null = $p.Handle
    } catch {
        Add "Could not start: $($_.Exception.Message)"
        return
    }
    Start-Sleep -Seconds $seconds
    $p.Refresh()
    if ($p.HasExited) {
        Add ("Ended by itself with exit code {0} (0x{0:X8})" -f $p.ExitCode)
    } else {
        Add "Still running after $seconds seconds. Window title: '$($p.MainWindowTitle)'"
    }
    $others = @(Get-Process homelink -ErrorAction SilentlyContinue)
    Add ("homelink processes running now: {0}" -f $others.Count)
    foreach ($o in $others) { Add ("  pid {0}, window title '{1}'" -f $o.Id, $o.MainWindowTitle) }
    if (-not $keepOpen) { $others | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } }

    # The app writes the same lines to its log and to stderr; show stderr only if there is no log.
    $log = Join-Path $dir 'homelink.log'
    $shown = @($log, $out)
    if (-not (Test-Path $log)) { $shown = @($log, $err, $out) }
    foreach ($file in $shown) {
        if ((Test-Path $file) -and (Get-Item $file).Length -gt 0) {
            Add "--- $(Split-Path -Leaf $file)"
            Get-Content $file -TotalCount 60 | ForEach-Object {
                # Long adapter lists are cut so the report stays readable.
                if ($_.Length -gt 600) { Add ($_.Substring(0, 600) + ' ...') } else { Add $_ }
            }
        } else {
            Add "--- $(Split-Path -Leaf $file): empty or missing"
        }
    }
    Remove-Item $err, $out -ErrorAction SilentlyContinue
}

if (Test-Path $exe) {
    Run-Test 'Test 1: without a window' 'diag-headless' @('--headless') 5 $false
    Run-Test 'Test 2: window, wgpu renderer' 'diag-wgpu' @('--renderer', 'wgpu') 8 $false
    Run-Test 'Test 3: screen video (capture, encode, decode)' 'diag-video' @('--video-selftest') 12 $false
    Run-Test 'Test 4: window, default renderer' 'diag-auto' @() 10 $false
}

Section 'Background service'
try {
    $svc = Get-Service -Name HomeLink -ErrorAction Stop
    Add "Service: $($svc.Status), start type $($svc.StartType)"
    foreach ($p in @(Get-CimInstance Win32_Process -Filter "Name='homelink.exe'")) {
        Add ("  process {0}, session {1}: {2}" -f $p.ProcessId, $p.SessionId, $p.CommandLine)
    }
} catch { Add 'Service: not installed' }
foreach ($name in 'service.log', 'homelink.log') {
    $file = Join-Path $env:ProgramData "HomeLink\logs\$name"
    if (Test-Path $file) {
        Add "--- $name (last 40 lines)"
        Get-Content $file -Tail 40 | ForEach-Object { if ($_.Length -gt 400) { Add ($_.Substring(0, 400) + ' ...') } else { Add $_ } }
    }
}

Section 'Recent Windows error log entries for homelink'
try {
    $events = Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Level = 2; StartTime = (Get-Date).AddMinutes(-15) } -ErrorAction Stop |
        Where-Object { $_.Message -match 'homelink' } | Select-Object -First 3
    if (-not $events) { Add 'none' }
    foreach ($e in $events) { Add ("{0} {1}: {2}" -f $e.TimeCreated, $e.ProviderName, (($e.Message -split "`n" | Select-Object -First 8) -join ' | ')) }
} catch { Add "none ($($_.Exception.Message))" }

$lines | Set-Content -Path $report -Encoding UTF8
if (-not $env:HOMELINK_DIAG_QUIET) { Start-Process notepad.exe $report }
