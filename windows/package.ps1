# Package the release executable that was tested by smoke.ps1.
param([switch]$TestBuild)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$version = (Get-Content Cargo.toml | Select-String '^version = "([^"]+)"$' | Select-Object -First 1).Matches[0].Groups[1].Value
if ($version -notmatch '^\d+\.\d+\.\d+-beta\.\d+$') { throw 'Expected a beta version' }
$exe = Get-Item -LiteralPath 'target/release/Midulive.exe'
if ($exe.VersionInfo.ProductVersion -ne $version) { throw 'Unexpected executable version' }
if (-not $exe.VersionInfo.IsPreRelease) { throw 'Missing Windows prerelease flag' }
$bytes = [IO.File]::ReadAllBytes($exe.FullName)
$pe = [BitConverter]::ToInt32($bytes, 60)
if ([BitConverter]::ToUInt16($bytes, $pe + 4) -ne 0x8664 -or [BitConverter]::ToUInt16($bytes, $pe + 92) -ne 2) {
    throw 'Expected a Windows x64 GUI executable'
}
if ([Text.Encoding]::ASCII.GetString($bytes) -match 'VCRUNTIME[0-9_]+\.dll') {
    throw 'Build from windows/ with the static runtime enabled'
}
$files = @($exe.FullName, 'README.md', '..\LICENSE', '..\NOTICE.md', '..\TRADEMARKS.md', 'THIRD_PARTY_LICENSES.md')
if ($TestBuild) {
    if ($env:GITHUB_SHA -notmatch '^[0-9a-f]{40}$') { throw 'Expected the tested commit' }
    $version += "-test-$($env:GITHUB_SHA.Substring(0, 8))"
    $source = "https://github.com/$env:GITHUB_REPOSITORY/tree/$env:GITHUB_SHA"
    Set-Content -LiteralPath 'target/SOURCE.txt' -Value $source -Encoding ascii
    $files += 'target/SOURCE.txt'
}
$base = "Midulive-$version-windows-x64.zip"
$dir = New-Item -ItemType Directory -Force -Path 'target/package'
$zip = Join-Path $dir.FullName $base
Compress-Archive -LiteralPath $files -DestinationPath $zip -Force
if ($TestBuild) {
    Expand-Archive -LiteralPath $zip -DestinationPath 'target/verify' -Force
    if ((Get-FileHash 'target/verify/Midulive.exe').Hash -ne (Get-FileHash $exe.FullName).Hash) {
        throw 'Packaged executable differs from the tested build'
    }
    if ((Get-Content 'target/verify/SOURCE.txt' -Raw).Trim() -ne $source) { throw 'Missing source commit' }
}
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$zip.sha256" -Value "$hash  $base" -Encoding ascii
Write-Output "$hash  $base"
