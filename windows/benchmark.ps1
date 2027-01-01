# Paired runs on the same host. Both executables must support --selftest.
param(
    [Parameter(Mandatory)][string]$Baseline,
    [string]$Candidate = "$PSScriptRoot\target\release\Midulive.exe",
    [ValidateRange(1,10)][int]$Pairs = 5
)
$ErrorActionPreference = 'Stop'
$videos = [Environment]::GetFolderPath('MyVideos')
if (-not $videos) { $videos = $HOME }
$folder = Join-Path $videos 'Midulive\Diagnostics'
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Timing {
    [DllImport("kernel32.dll")] static extern bool GetProcessTimes(IntPtr process, out long start, out long end, out long kernel, out long user);
    public static double CpuMs(IntPtr handle) {
        long start, end, kernel, user;
        if (!GetProcessTimes(handle, out start, out end, out kernel, out user)) throw new InvalidOperationException("GetProcessTimes failed");
        return (user + kernel) / 10000.0;
    }
}
'@
function Measure-MiduliveRun([string]$Label, [string]$Exe) {
    $old = @(Get-ChildItem -LiteralPath $folder -Filter '*.txt' -ErrorAction SilentlyContinue).FullName
    $app = Start-Process -FilePath $Exe -ArgumentList '--selftest','--software' -PassThru
    try {
        $handle = $app.Handle
        $peak = 0
        $watch = [Diagnostics.Stopwatch]::StartNew()
        while (-not $app.WaitForExit(50)) {
            if ($watch.Elapsed.TotalSeconds -gt 60) { throw 'Diagnostic timed out' }
            $app.Refresh()
            if (-not $app.HasExited) { $peak = [Math]::Max([long]$peak, [long]$app.PeakWorkingSet64) }
        }
        $cpu = [Timing]::CpuMs($handle)
        if ($app.ExitCode -ne 0) { throw "Exit code $($app.ExitCode)" }
        $reports = @(Get-ChildItem -LiteralPath $folder -Filter '*.txt' | Where-Object { $_.FullName -notin $old })
        if ($reports.Count -ne 1) { throw 'Expected one new diagnostic' }
        $log = Get-Content -LiteralPath $reports[0].FullName -Raw
        if ($log -notmatch 'Encoded: (\d+)/600' -or $log -notmatch 'Recording packets dropped: 0') { throw 'Missing frames or recording loss' }
        $frames = [int]([regex]::Match($log, 'Encoded: (\d+)/600')).Groups[1].Value
        $submitted = [int]([regex]::Match($log, 'Submitted: (\d+)/600')).Groups[1].Value
        if ($frames -le 0 -or $submitted -ne $frames) { throw 'Not every submitted frame was encoded' }
        if ($Label -eq 'candidate') {
            foreach ($line in ($log -split "`r?`n" | Where-Object { $_ -match '^(MMCSS|Frame work|Schedule delay|Skipped:|Overdue frames)' })) {
                Write-Host $line
            }
        }
        [PSCustomObject]@{
            mode = $Label
            frames = $frames
            cpu_ms_frame = [Math]::Round($cpu/$frames,3)
            peak_MiB = [Math]::Round($peak/1MB,2)
            elapsed_ms = $watch.ElapsedMilliseconds
        }
    } finally {
        if (-not $app.HasExited) { $app.Kill() }
        $app.Dispose()
    }
}
$rows = foreach ($i in 0..($Pairs-1)) {
    if ($i % 2 -eq 0) { Measure-MiduliveRun 'base' $Baseline }
    Measure-MiduliveRun 'candidate' $Candidate
    if ($i % 2 -eq 1) { Measure-MiduliveRun 'base' $Baseline }
}
$rows | Format-Table
$rows | ConvertTo-Json | Set-Content -Encoding utf8 -LiteralPath "$PSScriptRoot\target\paired.json"
