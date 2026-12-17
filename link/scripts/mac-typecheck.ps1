# Mac type-check from Windows (BUILD-PLAN section 1): clippy with warnings as errors for
# Apple silicon and Intel Macs, for every crate except the Tauri app (its web view
# needs the macOS SDK to build). ring's C code is compiled with Visual Studio's clang
# against macOS libc headers from the free `ziglang` Python package, kept in the
# project's temp folder. No linking: that needs a Mac.
#
#   powershell -File link/scripts/mac-typecheck.ps1                 whole workspace
#   powershell -File link/scripts/mac-typecheck.ps1 -Package link-api,link-core   some crates
param([switch]$IncludeTray, [string[]]$Package)

$ErrorActionPreference = 'Stop'
$link = Split-Path -Parent $PSScriptRoot
$repo = Split-Path -Parent $link
$zigDir = Join-Path $repo '.evani/tmp/mac-check/zig'
$hdr = Join-Path $zigDir 'ziglang/lib/libc/include/any-darwin-any'

if (-not (Test-Path $hdr)) {
    Write-Host "Fetching macOS C headers (ziglang package) into $zigDir"
    New-Item -ItemType Directory -Force $zigDir | Out-Null
    python -m pip install --quiet --target $zigDir ziglang
    if (-not (Test-Path $hdr)) { throw "macOS headers not found after installing ziglang: $hdr" }
}

$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
$vs = $null
if (Test-Path $vswhere) { $vs = & $vswhere -latest -products * -property installationPath }
if (-not $vs) { $vs = 'C:/Program Files/Microsoft Visual Studio/18/Community' }
$llvm = Join-Path $vs 'VC/Tools/Llvm/x64/bin'
if (-not (Test-Path (Join-Path $llvm 'clang.exe'))) { throw "Visual Studio's clang not found in $llvm (install the 'C++ Clang tools' component)" }

$hdrFwd = $hdr -replace '\\', '/'
foreach ($t in @('aarch64_apple_darwin', 'x86_64_apple_darwin')) {
    Set-Item "env:CC_$t" (Join-Path $llvm 'clang.exe')
    Set-Item "env:AR_$t" (Join-Path $llvm 'llvm-ar.exe')
    Set-Item "env:CFLAGS_$t" "-isystem $hdrFwd"
}

$exclude = @()
if (-not $IncludeTray) { $exclude = @('--exclude', 'link-tray') }
$runLow = $env:EVANI_RUN_LOW
$sel = @('--workspace') + $exclude
if ($Package) { $sel = @(); foreach ($p in $Package) { $sel += @('-p', $p) } }
$cargoArgs = @('clippy') + $sel + @('--all-targets', '--target', 'aarch64-apple-darwin', '--target', 'x86_64-apple-darwin', '-j', '6', '--message-format', 'short', '--', '-D', 'warnings')

Push-Location $link
try {
    if ($runLow -and (Test-Path $runLow)) { & node $runLow cargo @cargoArgs } else { & cargo @cargoArgs }
    $code = $LASTEXITCODE
} finally { Pop-Location }
if ($code -ne 0) { Write-Host 'FAIL: Mac type-check'; exit $code }
Write-Host 'PASS: Mac type-check (aarch64-apple-darwin, x86_64-apple-darwin)'
