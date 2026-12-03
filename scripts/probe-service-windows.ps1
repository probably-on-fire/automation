<#
.SYNOPSIS
Runs one short `aired-bakeoff probe` as the SYSTEM account in Windows' service session (session 0,
where nobody is logged in), copies the result into the results folder, and removes everything it
made.

.DESCRIPTION
Run from an elevated (administrator) PowerShell:

    scripts\probe-service-windows.ps1 -Backend cpal -HostApi WASAPI -Device "Focusrite"

It creates a one-off scheduled task that runs as SYSTEM, starts it, waits for it, then deletes the
task and its temporary folder, also when something fails or you press Ctrl-C.

Exit code: 0 = the sound card opened; 1 = it did not open, or something failed.

NOT YET RUN by its author on Windows. Check it with `-Backend null -Device Null` first.

.PARAMETER Backend
cpal, portaudio or null (null = no sound card, for a self-test).

.PARAMETER Device
Part of the sound card's name, as `aired-bakeoff devices` shows it.

.PARAMETER HostApi
Sound system name, for example WASAPI (default: the backend's own choice).

.PARAMETER ResultsDir
Where the result goes (default: bakeoff-results\<computer name> in the repository).

.PARAMETER BinDir
Folder holding aired-bakeoff.exe, aired-output.exe and aired-testsource.exe (default: target\release in the repository). These programs are run as SYSTEM: use only a build you made yourself.

.PARAMETER Seconds
Length of the probe run (default 20). The script waits this + 60 seconds.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateSet('cpal', 'portaudio', 'null')][string]$Backend,
    [string]$HostApi = '',
    [Parameter(Mandatory = $true)][string]$Device,
    [string]$ResultsDir = '',
    [string]$BinDir = '',
    [ValidateRange(1, 3600)][double]$Seconds = 20
)

$ErrorActionPreference = 'Stop'

function Get-FilePart([string]$s) {
    # Same cleaning as the harness's file names: keep ASCII letters, digits, - and _; the rest become -.
    $p = [regex]::Replace($s, '[^A-Za-z0-9_-]', '-')
    if ($p.Length -eq 0) { $p = 'unknown' }
    return $p
}

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    ).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    [Console]::Error.WriteLine('This script must be run as administrator (right-click PowerShell, "Run as administrator"). A SYSTEM task can only be created from an elevated session.')
    exit 1
}
if ($Device -match '["\r\n]') {
    [Console]::Error.WriteLine('The device name must not contain a double quote or a line break.')
    exit 1
}
if ($HostApi -match '["\r\n]') {
    [Console]::Error.WriteLine('The host API name must not contain a double quote or a line break.')
    exit 1
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if ($BinDir -eq '') { $BinDir = Join-Path $repoRoot 'target\release' }
if ($ResultsDir -eq '') { $ResultsDir = Join-Path (Join-Path $repoRoot 'bakeoff-results') (Get-FilePart $env:COMPUTERNAME) }
$BinDir = [IO.Path]::GetFullPath($BinDir)
$ResultsDir = [IO.Path]::GetFullPath($ResultsDir)

foreach ($b in 'aired-bakeoff', 'aired-output', 'aired-testsource') {
    $exe = Join-Path $BinDir "$b.exe"
    if (-not (Test-Path -LiteralPath $exe)) {
        [Console]::Error.WriteLine("$exe not found. Build first (cargo build --release --workspace) or pass -BinDir.")
        exit 1
    }
}

$stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
$hostPart = if ($HostApi -eq '') { 'default' } else { Get-FilePart $HostApi }
$baseName = "probe-background-$(Get-FilePart $Backend)-$hostPart-$stamp"
$taskName = "AiredProbe-$PID-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
# Under ProgramData, not the user's Temp folder, so the SYSTEM account can read and write it.
$tmp = Join-Path $env:ProgramData "aired-probe-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
$out = Join-Path $tmp 'probe.json'
$log = Join-Path $tmp 'service.log'
$wrapper = Join-Path $tmp 'run.cmd'
$waitSeconds = [int][math]::Ceiling($Seconds) + 60

$taskRegistered = $false
$created = $false
$exitCode = 1
try {
    New-Item -ItemType Directory -Path $tmp | Out-Null
    $created = $true
    # Only SYSTEM and administrators may touch what SYSTEM is about to execute. Well-known SIDs
    # (S-1-5-18 = SYSTEM, S-1-5-32-544 = Administrators), so it works on any Windows language;
    # one call, so inheritance is never removed without the grants being made.
    & icacls.exe $tmp /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls could not lock down $tmp (exit code $LASTEXITCODE)" }

    # A tiny wrapper so the task gets AIRED_BIN_DIR and its output goes to a log. In a .cmd file a
    # literal percent sign must be doubled.
    $pct = { param($s) $s.Replace('%', '%%') }
    $probeArgs = "probe --backend $(& $pct $Backend)"
    if ($HostApi -ne '') { $probeArgs += " --host-api `"$(& $pct $HostApi)`"" }
    $probeArgs += " --device `"$(& $pct $Device)`" --out `"$(& $pct $out)`" --results-dir `"$(& $pct (Join-Path $tmp 'run'))`" --seconds $($Seconds.ToString([Globalization.CultureInfo]::InvariantCulture))"
    $lines = @(
        '@echo off',
        'chcp 65001 >nul',
        "set `"AIRED_BIN_DIR=$(& $pct $BinDir)`"",
        "cd /d `"$(& $pct $tmp)`"",
        "`"$(& $pct (Join-Path $BinDir 'aired-bakeoff.exe'))`" $probeArgs > `"$(& $pct $log)`" 2>&1",
        'exit /b %ERRORLEVEL%'
    )
    [IO.File]::WriteAllLines($wrapper, $lines, (New-Object Text.UTF8Encoding($false)))

    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\cmd.exe" -Argument "/d /c `"`"$wrapper`"`"" -WorkingDirectory $tmp
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit (New-TimeSpan -Seconds $waitSeconds) -StartWhenAvailable
    Write-Host "Registering one-off task $taskName (SYSTEM, session 0)..."
    Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings | Out-Null
    $taskRegistered = $true

    Write-Host "Running the probe (up to $waitSeconds s)..."
    $started = Get-Date
    Start-ScheduledTask -TaskName $taskName

    $done = $false
    while (((Get-Date) - $started).TotalSeconds -lt $waitSeconds) {
        Start-Sleep -Milliseconds 500
        $state = (Get-ScheduledTask -TaskName $taskName).State
        if ($state -ne 'Running') {
            # Not running: finished, or has not started yet. Give a start 10 seconds before believing it.
            if ((Test-Path -LiteralPath $out) -or (((Get-Date) - $started).TotalSeconds -gt 10)) { $done = $true; break }
        }
    }
    if (-not $done) { Write-Warning "Timed out after $waitSeconds s; stopping the task." }

    if ((Get-ScheduledTask -TaskName $taskName).State -eq 'Running') { Stop-ScheduledTask -TaskName $taskName }
    $info = Get-ScheduledTaskInfo -TaskName $taskName
    Write-Host "Task finished with result code $($info.LastTaskResult)."

    if (Test-Path -LiteralPath $log) {
        Write-Host '--- what the task printed ---'
        Get-Content -LiteralPath $log | ForEach-Object { Write-Host $_ }
        Write-Host '-----------------------------'
    }
    if (-not (Test-Path -LiteralPath $out) -or (Get-Item -LiteralPath $out).Length -eq 0) {
        [Console]::Error.WriteLine('The probe wrote no result file; nothing copied.')
        $exitCode = 1
    }
    else {
        New-Item -ItemType Directory -Path $ResultsDir -Force | Out-Null
        $dest = Join-Path $ResultsDir "$baseName.json"
        $n = 2
        while (Test-Path -LiteralPath $dest) { $dest = Join-Path $ResultsDir "$baseName-$n.json"; $n++ }
        Copy-Item -LiteralPath $out -Destination $dest
        Write-Host "Result copied to $dest"
        $result = Get-Content -LiteralPath $dest -Raw | ConvertFrom-Json
        if ($result.opened -eq $true) {
            Write-Host 'PASS: the sound card opened in the background context.'
            $exitCode = 0
        }
        else {
            Write-Warning 'The sound card did NOT open in the background context ("opened": false). The result was still saved.'
            $exitCode = 1
        }
    }
}
catch {
    Write-Host "probe-service-windows.ps1: $($_.Exception.Message)" -ForegroundColor Red
    $exitCode = 1
}
finally {
    if ($taskRegistered) {
        try {
            if ((Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue).State -eq 'Running') {
                Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
            }
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
        } catch { }
    }
    if ($created -and (Test-Path -LiteralPath $tmp)) {
        # The task may need a moment to release its files after being stopped.
        for ($i = 0; $i -lt 10; $i++) {
            try { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction Stop; break } catch { Start-Sleep -Milliseconds 500 }
        }
        if (Test-Path -LiteralPath $tmp) { Write-Warning "Could not delete $tmp; delete it by hand." }
    }
}
exit $exitCode
