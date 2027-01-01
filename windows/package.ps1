# Package the release executable that was tested by smoke.ps1.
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
$base = "Midulive-$version-windows-x64.zip"
$dir = New-Item -ItemType Directory -Force -Path 'target/package'
$zip = Join-Path $dir.FullName $base
Compress-Archive -LiteralPath $exe.FullName, 'README.md', '..\LICENSE', '..\NOTICE.md', '..\TRADEMARKS.md', 'THIRD_PARTY_LICENSES.md' -DestinationPath $zip -Force
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$zip.sha256" -Value "$hash  $base" -Encoding ascii
Write-Output "$hash  $base"
