# Exercise the release executable on a clean Windows desktop, without opening
# devices, connecting to external services or entering credentials.
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class StudioWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr w, IntPtr l);
}
'@
$app = Start-Process -FilePath "$PSScriptRoot\target\release\Midulive.exe" -PassThru
try {
    for ($i = 0; $i -lt 100; $i++) {
        $app.Refresh()
        if ($app.HasExited) { throw "Early exit ($($app.ExitCode))" }
        if ($app.MainWindowHandle -ne 0) { break }
        Start-Sleep -Milliseconds 100
    }
    if ($app.MainWindowTitle -notmatch 'Midulive.*Windows BETA') {
        throw "Unexpected window title '$($app.MainWindowTitle)'"
    }
    if (-not $app.Responding) { throw 'Studio is not responding' }
    $hwnd = $app.MainWindowHandle
    foreach ($id in 10, 11, 12, 31, 32, 35, 36, 37, 38, 50, 60) {
        $child = [StudioWindow]::GetDlgItem($hwnd, $id)
        if ($child -eq 0) { throw "Missing control $id" }
        if (($id -in 10,11) -eq [StudioWindow]::IsWindowEnabled($child)) {
            throw "Unexpected initial state for control $id"
        }
    }
    Write-Output "Window opened: $($app.MainWindowTitle)"
    # Exercise the actual child HWND and DXGI swap chain on an ephemeral
    # desktop only. No stream and no recording of the desktop.
    if ($env:RUNNER_ENVIRONMENT -eq 'github-hosted') {
        $preview = [StudioWindow]::GetDlgItem($hwnd, 12)
        $record = [StudioWindow]::GetDlgItem($hwnd, 11)
        $stream = [StudioWindow]::GetDlgItem($hwnd, 10)
        foreach ($expected in $true, $false) {
            if (-not [StudioWindow]::PostMessageW($preview, 0xF5, 0, 0)) { throw 'Preview click failed' }
            for ($n = 0; $n -lt 150; $n++) {
                if ($app.HasExited) { throw 'Unexpected exit during preview' }
                if ([StudioWindow]::IsWindowEnabled($record) -eq $expected -and
                    [StudioWindow]::IsWindowEnabled($stream) -eq $expected -and
                    [StudioWindow]::IsWindowEnabled($preview)) { break }
                Start-Sleep -Milliseconds 100
            }
            if ($n -eq 150) { throw "Preview did not reach expected state ($expected)" }
            Write-Output "Preview ready: $expected"
        }
    }
    if (-not $app.CloseMainWindow() -or -not $app.WaitForExit(10000)) {
        throw 'Studio did not close normally'
    }
    if ($app.ExitCode -ne 0) { throw "Exit code $($app.ExitCode)" }
} finally {
    if (-not $app.HasExited) { $app.Kill() }
}

# Run the shipping executable's diagnostic on the hosted runner. Actual FPS
# depends on hardware. Check that the encoder yielded frames and the MP4 closed.
if ($env:RUNNER_ENVIRONMENT -eq 'github-hosted') {
    $test = Start-Process -FilePath "$PSScriptRoot\target\release\Midulive.exe" -ArgumentList '--selftest' -PassThru
    if (-not $test.WaitForExit(60000)) {
        $test.Kill()
        throw 'Diagnostic timed out'
    }
    if ($test.ExitCode -ne 0) { throw "Diagnostic exited with code $($test.ExitCode)" }
    $videos = [Environment]::GetFolderPath('MyVideos')
    if (-not $videos) { $videos = $HOME }
    $folder = Join-Path $videos 'Midulive\Diagnostics'
    $report = Get-ChildItem -LiteralPath $folder -Filter '*.txt' | Sort-Object LastWriteTime | Select-Object -Last 1
    $log = Get-Content -LiteralPath $report.FullName -Raw
    Write-Output $log
    if ($log -notmatch 'Encoded: [1-9][0-9]*/600' -or $log -notmatch 'Recording packets dropped: 0') {
        throw 'Diagnostic recording failed'
    }
    Copy-Item -LiteralPath $report.FullName -Destination "$PSScriptRoot\diagnostic.txt"
    Copy-Item -LiteralPath ([IO.Path]::ChangeExtension($report.FullName, 'mp4')) -Destination "$PSScriptRoot\diagnostic.mp4"
}
