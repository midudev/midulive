# Exercise the release executable on a clean Windows desktop, without opening
# devices, connecting to external services or entering credentials.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class StudioWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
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
    # Only the clean hosted runner, never a developer's saved destinations.
    if ($env:RUNNER_ENVIRONMENT -eq 'github-hosted') {
        $rect = [StudioWindow+Rect]::new()
        if (-not [StudioWindow]::GetWindowRect($hwnd, [ref]$rect)) { throw 'No window bounds' }
        $bitmap = [System.Drawing.Bitmap]::new(($rect.Right - $rect.Left), ($rect.Bottom - $rect.Top))
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        $dc = $graphics.GetHdc()
        try { $printed = [StudioWindow]::PrintWindow($hwnd, $dc, 2) }
        finally { $graphics.ReleaseHdc($dc); $graphics.Dispose() }
        if ($printed) { $bitmap.Save("$PSScriptRoot\studio.png", [System.Drawing.Imaging.ImageFormat]::Png) }
        $bitmap.Dispose()
    }
    Write-Output "Window opened: $($app.MainWindowTitle)"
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
    $folder = Join-Path ([Environment]::GetFolderPath('MyVideos')) 'Midulive\Diagnostics'
    $report = Get-ChildItem -LiteralPath $folder -Filter '*.txt' | Sort-Object LastWriteTime | Select-Object -Last 1
    $log = Get-Content -LiteralPath $report.FullName -Raw
    Write-Output $log
    if ($log -notmatch 'Encoded: [1-9][0-9]*/600' -or $log -notmatch 'Recording packets dropped: 0') {
        throw 'Diagnostic recording failed'
    }
}
