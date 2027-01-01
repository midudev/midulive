# Exercise the release executable on a clean Windows desktop, without opening
# devices, connecting to external services or entering credentials.
$ErrorActionPreference = 'Stop'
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
    Write-Output "Window opened: $($app.MainWindowTitle)"
    if (-not $app.CloseMainWindow() -or -not $app.WaitForExit(10000)) {
        throw 'Studio did not close normally'
    }
    if ($app.ExitCode -ne 0) { throw "Exit code $($app.ExitCode)" }
} finally {
    if (-not $app.HasExited) { $app.Kill() }
}
