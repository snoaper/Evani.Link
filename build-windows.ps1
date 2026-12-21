# Build, test and package the portable Windows edition without starting a
# personal agent, changing the firewall, or registering a camera component.
[CmdletBinding()]
param([string]$Destination, [switch]$LongMediaTest)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run this script on Windows x64 with MSVC and the Windows SDK.' }
$root = $PSScriptRoot
$link = Join-Path $root 'link'
if (!$Destination) {
    $Destination = Join-Path $root ('dist\Evani-Link-0.7.14-Windows-x64-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
}
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
if ((Test-Path -LiteralPath $Destination) -or (Test-Path -LiteralPath "$Destination.zip")) {
    throw 'Choose a new output folder.'
}
function Invoke-LinkCargo {
    & cargo @args
    if ($LASTEXITCODE -ne 0) { throw "Cargo failed ($LASTEXITCODE)." }
}
$oldBridge = $env:EVANI_BRIDGE_TEST_EXE
$oldLong = $env:EVANI_LINK_LONG_MEDIA_TEST
$oldDate = $env:EVANI_BUILD_DATE
Push-Location $link
try {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $link 'target' }
    $bin = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath((Join-Path $target 'release'))
    $env:EVANI_BUILD_DATE = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm') + ' UTC'
    $env:EVANI_BRIDGE_TEST_EXE = Join-Path $bin 'evani-link-codex.exe'
    if ($LongMediaTest) { $env:EVANI_LINK_LONG_MEDIA_TEST = '1' }
    $build = @('build','--locked','--release','-p','link-agent','-p','link-codex','-p','link-cli',
        '-p','link-tray','-p','link-audio','-p','link-updater','-p','link-jobs','-p','link-vcam','--features','link-agent/preview')
    Invoke-LinkCargo @build
    Invoke-LinkCargo test --locked --release -p link-updater
    Invoke-LinkCargo test --locked --release -p link-api --lib --test m4
    Invoke-LinkCargo test --locked --release -p link-audio -p link-input --lib --test loopback
    Invoke-LinkCargo test --locked --release -p link-vcam -p link-tray --lib --bins
    Invoke-LinkCargo test --locked --release -p link-codex --bin evani-link-codex
    # Keep feature names and the test runner separator literal in Windows PowerShell.
    $desktop = @('test','--locked','--release','-p','link-agent','--features',
        'link-agent/preview,link-agent/isolated-desktop-test','--test','product_loopback',
        'codex_desktop','--','--ignored','--nocapture')
    Invoke-LinkCargo @desktop
    # Cargo test can overwrite the executables. Restore only shipping features.
    Invoke-LinkCargo @build
    $setup = Join-Path $bin 'evani-link-camera-setup.exe'
    $state = & $setup check | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or !$state.state) { throw 'The read-only camera component check failed.' }
    Write-Output "Windows camera component on this machine is $($state.state)."
    if (Get-Command node -ErrorAction SilentlyContinue) {
        & node --test scripts/home.test.mjs scripts/mac-setup.test.mjs scripts/screens.test.mjs
        if ($LASTEXITCODE -ne 0) { throw 'The sharing interface tests failed.' }
    }
} finally {
    $env:EVANI_BUILD_DATE = $oldDate
    $env:EVANI_BRIDGE_TEST_EXE = $oldBridge
    $env:EVANI_LINK_LONG_MEDIA_TEST = $oldLong
    Pop-Location
}
& (Join-Path $root 'package-windows.ps1') -Destination $Destination -Bin $bin
# ZipFile includes the hidden .agents directory on Windows.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = "$Destination.zip"
[System.IO.Compression.ZipFile]::CreateFromDirectory($Destination, $zip)
$archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
try {
    $files = $archive.Entries | ForEach-Object { $_.FullName.Replace('\','/') }
    foreach ($required in @('.agents/plugins/marketplace.json','plugins/evani-link/bin/evani-link-camera-setup.exe','plugins/evani-link/bin/evani-link-microphone-setup.exe','Launch Evani Link.cmd')) {
        if ($files -notcontains $required) { throw "The ZIP is missing $required." }
    }
} finally { $archive.Dispose() }
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $([IO.Path]::GetFileName($zip))" | Set-Content -LiteralPath "$zip.sha256" -Encoding ASCII
Write-Output "Verified $zip"
