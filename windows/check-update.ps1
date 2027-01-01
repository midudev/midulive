# Update a copy of the release executable to the published version with its own
# button, as a user would. It only downloads from the releases of this project.
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class UpdateWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern IntPtr GetLastActivePopup(IntPtr hwnd);
}
'@
function Wait-Until([string]$what, [int]$seconds, [scriptblock]$check) {
    for ($i = 0; $i -lt $seconds * 5; $i++) {
        $found = & $check
        if ($found) { return $found }
        Start-Sleep -Milliseconds 200
    }
    # An empty handle is not false for PowerShell: the checks return numbers.
    throw "Timed out: $what"
}
$dir = Join-Path ([IO.Path]::GetTempPath()) "midulive-update-$PID"
New-Item -ItemType Directory $dir | Out-Null
$exe = Join-Path $dir 'Midulive.exe'
Copy-Item -LiteralPath "$PSScriptRoot\target\release\Midulive.exe" -Destination $exe
# The published version can be this same build. Windows ignores what follows a program.
[IO.File]::AppendAllText($exe, 'rehearsal')
$before = (Get-FileHash $exe).Hash
$running = { Get-Process Midulive -ErrorAction SilentlyContinue | Where-Object Path -eq $exe }
$env:MIDULIVE_UPDATE_FROM = '0.0.1-beta.1'
try {
    $app = Start-Process -FilePath $exe -PassThru
    $hwnd = Wait-Until 'window' 20 { $app.Refresh(); $app.MainWindowHandle.ToInt64() }
    $button = [UpdateWindow]::GetDlgItem($hwnd, 18)
    if ($button -eq 0) { throw 'Missing update button' }
    if ([UpdateWindow]::IsWindowVisible($button)) { throw 'The button shows before looking for a version' }
    Wait-Until 'update button' 60 { [UpdateWindow]::IsWindowVisible($button) } | Out-Null
    if (-not [UpdateWindow]::PostMessageW($button, 0xF5, 0, 0)) { throw 'Click failed' }
    $dialog = Wait-Until 'confirmation' 10 {
        $popup = [UpdateWindow]::GetLastActivePopup($hwnd).ToInt64()
        if ($popup -ne $hwnd) { $popup }
    }
    # WM_COMMAND with IDYES
    [UpdateWindow]::PostMessageW($dialog, 0x111, 6, 0) | Out-Null
    if (-not $app.WaitForExit(120000)) { throw 'The previous version did not close' }
    if ($app.ExitCode -ne 0) { throw "Exit code $($app.ExitCode)" }
    if ((Get-FileHash $exe).Hash -eq $before) { throw 'The executable is the same' }
    $next = Wait-Until 'new version' 20 { & $running }
    Wait-Until 'window of the new version' 20 { $next.Refresh(); $next.MainWindowHandle.ToInt64() } | Out-Null
    Write-Output "Updated to $((Get-Item $exe).VersionInfo.ProductVersion): $($next.MainWindowTitle)"
} finally {
    $env:MIDULIVE_UPDATE_FROM = $null
    & $running | Stop-Process -Force
    Start-Sleep -Seconds 1
    Get-Content "$env:LOCALAPPDATA\Midulive\midulive.log" -Tail 20 -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}
