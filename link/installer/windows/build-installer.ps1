# Builds the unsigned Windows installer (BUILD-PLAN M12a) from a release build.
#
#   powershell -File link\installer\windows\build-installer.ps1 [-Version 0.2.1] [-Out <setup.exe>] [-NoBuild]
#
# Release build with the "preview" feature (D8 default: the Premium check is the
# labelled preview stub; without it a release build refuses preview proofs, M5).
# "release-hints" stays off for the T1 test kit, which uses n0's public servers for
# introductions only (D14). NSIS 3 comes from Tauri's tools folder or the
# NSIS_HOME environment variable; nothing is downloaded.
param(
  [string]$Version = '0.7.12',
  [string]$Out = '',
  [switch]$NoBuild,
  # Parallel compile jobs (the shared PC: 2 when it is busy).
  [int]$Jobs = 6
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$link = (Resolve-Path (Join-Path $here '..\..')).Path
$repo = Split-Path -Parent $link

if (-not $Version) {
  $m = Select-String -Path (Join-Path $link 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
  $Version = $m.Matches[0].Groups[1].Value
}
if (-not $Out) { $Out = Join-Path $link "dist\Evani.Link-$Version-setup.exe" }
# makensis works in the script's own folder, so give it a full path.
if (-not [System.IO.Path]::IsPathRooted($Out)) { $Out = Join-Path (Get-Location).Path $Out }
$Out = [System.IO.Path]::GetFullPath($Out)

if (-not $NoBuild) {
  # Stamp the build date at the moment of this build (link-api/build.rs reads it), so the
  # About tab and `evani-link status` always show when this installer's programs were made.
  $env:EVANI_BUILD_DATE = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm') + ' UTC'
  Push-Location $link
  try {
    $cargoArgs = @('build', '--locked', '--release', '-j', "$Jobs",
      '-p', 'link-audio', '-p', 'link-agent', '-p', 'link-cli', '-p', 'link-tray', '-p', 'link-updater', '-p', 'link-jobs', '-p', 'link-vcam',
      '--features', 'link-agent/preview')
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
  } finally { Pop-Location }
}

# CARGO_TARGET_DIR when set (give each worktree its own: a shared one can link another
# worktree's crates), else link\target.
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $link 'target' }
$bin = Join-Path $target 'release'
$stage = Join-Path $link ('dist\stage\' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path (Join-Path $stage 'licences') | Out-Null
foreach ($exe in 'evani-link-agent', 'evani-link-tray', 'evani-link', 'evani-link-updater', 'evani-link-firewall', 'evani-link-camera-setup', 'evani-link-microphone-setup', 'evani-link-jobhost') {
  Copy-Item (Join-Path $bin "$exe.exe") $stage
}
Copy-Item (Join-Path $link 'crates\link-tray\icons\icon.ico') $stage
Copy-Item (Join-Path $here 'close-running.ps1') $stage
Copy-Item (Join-Path $here 'check-other-copy.ps1') $stage
Copy-Item (Join-Path $repo 'LICENSE') (Join-Path $stage 'licences')
Copy-Item (Join-Path $link 'CREDITS.md') (Join-Path $stage 'licences')
Copy-Item -Recurse (Join-Path $link 'third-party\*') (Join-Path $stage 'licences')
# The generated third-party notices (docs/NOTICES.md): the overview and one list per program,
# next to the programs (INSTDIR\licences). Regenerate first: node link\scripts\make-notices.mjs
Copy-Item (Join-Path $link 'THIRD-PARTY-NOTICES.md') (Join-Path $stage 'licences')
$noticeDir = Join-Path $stage 'licences\notices'
New-Item -ItemType Directory -Force -Path $noticeDir | Out-Null
foreach ($n in 'agent', 'cli', 'firewall', 'camera-setup', 'tray', 'jobhost', 'updater') {
  $src = Join-Path $link "notices\$n.txt"
  if (-not (Test-Path $src)) { throw "Missing $($src) - run node link\scripts\make-notices.mjs" }
  Copy-Item $src $noticeDir
}
Copy-Item (Join-Path $link 'notices\non-crate-components.md') $noticeDir

$nsisHome = if ($env:NSIS_HOME) { $env:NSIS_HOME } else { Join-Path $env:LOCALAPPDATA 'tauri\NSIS' }
$makensis = Join-Path $nsisHome 'Bin\makensis.exe'
if (-not (Test-Path $makensis)) { throw "NSIS 3 not found at $makensis (set NSIS_HOME)." }
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Out) | Out-Null
$bundleId = (Get-Content -Raw (Join-Path $link 'installer\macos\bundle-id.txt')).Trim()
& $makensis -V2 "/DVERSION=$Version" "/DSTAGE=$stage" "/DOUTFILE=$Out" "/DBUNDLE_ID=$bundleId" (Join-Path $here 'evani-link.nsi')
if ($LASTEXITCODE -ne 0) { throw "makensis failed ($LASTEXITCODE)" }
$hash = (Get-FileHash -Algorithm SHA256 $Out).Hash.ToLower()
Write-Output "Built $Out ($([math]::Round((Get-Item $Out).Length / 1MB, 1)) MB), SHA-256 $hash"
