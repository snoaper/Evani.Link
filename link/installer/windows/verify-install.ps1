# Checks a Windows install of Evani.Link (BUILD-PLAN M12a checks 1, 4 and 6).
#
#   powershell -File verify-install.ps1 [-NoFirewall] [-InstallDir <folder>] [-Uninstalled] [-Purged]
#
# Default: files present, Run entry, agent and tray running, licences, the
# firewall helper's dry runs, and (without -NoFirewall) the firewall rule.
# -Uninstalled: nothing of the program is left (no Run entry, no files, no
# uninstall entry); with -Purged also no settings folder. Prints one line per
# check; exit code 0 when every check passed.
param(
  [switch]$NoFirewall,
  [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Evani.Link'),
  [switch]$Uninstalled,
  [switch]$Purged,
  # The settings folder to check: $env:EVANI_LINK_CONFIG_DIR when set (test
  # installs on a PC whose own settings must stay untouched), else the per-user one.
  [string]$SettingsDir = ''
)
$ErrorActionPreference = 'SilentlyContinue'
$failed = 0
function Check([string]$what, [bool]$ok, [string]$detail = '') {
  if ($ok) { Write-Output "PASS  $what" } else { Write-Output "FAIL  $what $detail"; $script:failed++ }
}

$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$uninstKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Evani.Link'
$runValue = (Get-ItemProperty -Path $runKey -Name 'Evani.Link').'Evani.Link'
$agentExe = Join-Path $InstallDir 'evani-link-agent.exe'
$rule = 'Evani.Link agent (incoming)'
$settings = if ($SettingsDir) { $SettingsDir } elseif ($env:EVANI_LINK_CONFIG_DIR) { $env:EVANI_LINK_CONFIG_DIR } else { Join-Path $env:LOCALAPPDATA 'Evani.Link' }
Write-Output "Settings folder checked: $settings"

# Windows' process list (CIM) gives every program's path, also to a 32-bit PowerShell.
function Get-Ours([string]$name) {
  Get-CimInstance -ClassName Win32_Process -Filter "Name='$name.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase) }
}

if ($Uninstalled) {
  Check 'no Run entry' (-not $runValue)
  Check 'no program files' (-not (Test-Path -LiteralPath $InstallDir)) $InstallDir
  Check 'no uninstall entry' (-not (Test-Path $uninstKey))
  Check 'no Start menu shortcut' (-not (Test-Path (Join-Path ([Environment]::GetFolderPath('Programs')) 'Evani.Link.lnk')))
  Check 'no agent or tray running from the install folder' (-not (Get-Ours 'evani-link-agent') -and -not (Get-Ours 'evani-link-tray'))
  if ($Purged) {
    Check 'settings folder deleted' (-not (Test-Path -LiteralPath $settings)) $settings
    $bundleId = (Get-Content -Raw (Join-Path $PSScriptRoot '..\macos\bundle-id.txt') -ErrorAction SilentlyContinue)
    if ($bundleId) {
      $webData = Join-Path $env:LOCALAPPDATA $bundleId.Trim()
      Check "the window's data folder deleted" (-not (Test-Path -LiteralPath $webData)) $webData
    }
  } else {
    Check 'settings folder kept' (Test-Path -LiteralPath $settings) $settings
  }
  if ($failed) { exit 1 } else { exit 0 }
}

foreach ($f in 'evani-link-agent.exe', 'evani-link-tray.exe', 'evani-link.exe', 'evani-link-updater.exe', 'evani-link-firewall.exe', 'evani-link-camera-setup.exe', 'evani-link-microphone-setup.exe', 'evani-link-jobhost.exe', 'uninstall.exe') {
  Check "file $f" (Test-Path -LiteralPath (Join-Path $InstallDir $f))
}
Check 'Run entry starts the agent at sign-in' ($runValue -eq "`"$agentExe`" --autostart") "($runValue)"
Check 'uninstall entry under the user''s Apps' ((Get-ItemProperty -Path $uninstKey).DisplayName -eq 'Evani.Link')
Check 'Start menu shortcut' (Test-Path (Join-Path ([Environment]::GetFolderPath('Programs')) 'Evani.Link.lnk'))

$end = (Get-Date).AddSeconds(30)
while (-not ((Get-Ours 'evani-link-agent') -and (Get-Ours 'evani-link-tray')) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 500 }
Check 'the agent runs' ([bool](Get-Ours 'evani-link-agent'))
Check 'the tray app runs' ([bool](Get-Ours 'evani-link-tray'))
$status = & (Join-Path $InstallDir 'evani-link.exe') status 2>&1 | Out-String
Check 'the agent answers (evani-link status)' ($LASTEXITCODE -eq 0) $status.Trim()

$lic = Join-Path $InstallDir 'licences'
foreach ($f in 'iroh\LICENSE-MIT', 'iroh\LICENSE-APACHE', 'iroh\LICENSE-BSD3', 'CREDITS.md') {
  Check "licences\$f" (Test-Path -LiteralPath (Join-Path $lic $f))
}
Check 'BSD-3 notice text' ((Get-Content -Raw (Join-Path $lic 'iroh\LICENSE-BSD3')) -match 'Tailscale')
Check 'Iroh credit line' ((Get-Content -Raw (Join-Path $lic 'CREDITS.md')) -match 'Iroh \(n0-computer\), https://github.com/n0-computer/iroh, MIT OR Apache-2.0')

# The firewall helper's dry runs: exactly one rule to add and the same one to remove.
$helper = Join-Path $InstallDir 'evani-link-firewall.exe'
$add = & $helper add --agent $agentExe --dry-run | Out-String
$del = & $helper remove --agent $agentExe --dry-run | Out-String
Write-Output "Dry run (add):`n$add"
Write-Output "Dry run (remove):`n$del"
$addLines = ($add -split "`n" | Where-Object { $_ -match 'netsh advfirewall firewall add rule' }).Count
$prog = if ($agentExe.Contains(' ')) { "`"$agentExe`"" } else { $agentExe }
$want = "name=`"$rule`" dir=in action=allow protocol=UDP program=$prog profile=private,domain remoteip=any"
Check 'dry run adds exactly one rule, or nothing when it is there' (($addLines -eq 1 -and $add.Contains($want)) -or $add.Contains('Nothing to do')) $add.Trim()
Check 'dry run removes that rule by name and path' ($del.Contains("delete rule name=`"$rule`" dir=in program=$prog")) $del.Trim()

if (-not $NoFirewall) {
  $shown = netsh advfirewall firewall show rule name="$rule" verbose | Out-String
  Check 'firewall rule for the agent''s path' ($LASTEXITCODE -eq 0 -and $shown.ToLower().Contains($agentExe.ToLower())) $shown.Trim()
  $count = ([regex]::Matches($shown, 'Rule Name:')).Count
  Check 'exactly one such rule' ($count -eq 1) "($count)"
} else {
  Write-Output 'SKIP  firewall rule (-NoFirewall: this PC''s firewall is not changed)'
}
if ($failed) { Write-Output "$failed check(s) failed."; exit 1 }
Write-Output 'All checks passed.'
exit 0
