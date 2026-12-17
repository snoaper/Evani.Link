# Closes Evani.Link's running programs from one install folder, so the installer
# can replace them with no "file in use" and no restart (BUILD-PLAN M12a,
# robustness 5). Only processes whose program file is inside -InstallDir are
# touched, each by its process ID.
#
#   1. Leaves the "updating" marker, so the agent and tray don't restart each other.
#   2. Closes the tray app (it has nothing to save).
#   3. Asks the agent to stop politely (it says goodbye to the other computers), but
#      only when the agent running is this install's own, never another copy of
#      Evani.Link such as the one built into Evani.App.
#   4. After 10 s, stops whatever is left by process ID.
#
# Exit code 0 when nothing of this install runs any more, 1 otherwise.
param([Parameter(Mandatory = $true)][string]$InstallDir)

$ErrorActionPreference = 'SilentlyContinue'
if (-not (Test-Path -LiteralPath $InstallDir)) { exit 0 }
$dir = (Get-Item -LiteralPath $InstallDir).FullName.TrimEnd('\') + '\'
Set-Content -LiteralPath (Join-Path $dir 'updating.lock') -Value (Get-Date -Format o)

# The process list comes from Windows (CIM), not Get-Process: the installer is a
# 32-bit program, and a 32-bit PowerShell can't read a 64-bit process's path
# through Get-Process, so it would find nothing and close nothing.
$filter = "Name='evani-link-tray.exe' OR Name='evani-link-agent.exe' OR Name='evani-link-updater.exe'"
function Get-Ours {
  Get-CimInstance -ClassName Win32_Process -Filter $filter -ErrorAction SilentlyContinue |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase) } |
    ForEach-Object { [pscustomobject]@{ Id = [int]$_.ProcessId; Name = $_.Name } }
}

Get-Ours | Where-Object { $_.Name -eq 'evani-link-tray.exe' } | ForEach-Object { Stop-Process -Id $_.Id -Force }

# `agent stop` stops whichever agent uses the settings folder, even one that isn't
# from this install (Evani.App's own Evani.Link uses the same folder). So only ask
# when an agent from this install folder really runs; never touch anyone else's.
$cli = Join-Path $dir 'evani-link.exe'
$ourAgentRuns = [bool](Get-Ours | Where-Object { $_.Name -eq 'evani-link-agent.exe' })
if ($ourAgentRuns -and (Test-Path -LiteralPath $cli)) { & $cli agent stop | Out-Null }

$end = (Get-Date).AddSeconds(10)
while ((Get-Ours) -and ((Get-Date) -lt $end)) { Start-Sleep -Milliseconds 250 }
Get-Ours | ForEach-Object { Stop-Process -Id $_.Id -Force }
Start-Sleep -Milliseconds 500
if (Get-Ours) { exit 1 }
exit 0
