# Asks one question before the installer touches anything: is there another copy of
# Evani.Link on this PC, such as the one built into Evani.App? Two copies must never
# share one identity (one settings folder), and the installer must never stop or
# replace a copy that isn't its own.
#
#   powershell -File check-other-copy.ps1 -InstallDir <install folder> [-SettingsDir <folder>]
#                [-EvaniAppProgramDir <folder>] [-EvaniAppDataDir <folder>]
#
# Exit code (the installer reads it; the sentence on the first output line is for logs):
#   10  another copy's agent is running right now with this settings folder
#       (its program file is not inside -InstallDir)
#   11  Evani.App is installed here (its program folder, or its built-in Evani.Link
#       program, exists), but no other copy is running
#   0   neither
#
# Only reads: the heartbeat file the running agent writes, and whether two program
# files exist. It never stops, starts or changes anything.
param(
  [Parameter(Mandatory = $true)][string]$InstallDir,
  [string]$SettingsDir = '',
  [string]$EvaniAppProgramDir = '',
  [string]$EvaniAppDataDir = ''
)
$ErrorActionPreference = 'SilentlyContinue'

# The same rule the agent uses (link-agent paths.rs): --config-dir is not known here,
# but the installer passes its own environment, so $env:EVANI_LINK_CONFIG_DIR counts.
if (-not $SettingsDir) { $SettingsDir = $env:EVANI_LINK_CONFIG_DIR }
if (-not $SettingsDir) { $SettingsDir = Join-Path $env:LOCALAPPDATA 'Evani.Link' }
if (-not $EvaniAppProgramDir) { $EvaniAppProgramDir = Join-Path $env:LOCALAPPDATA 'Evani.App' }
if (-not $EvaniAppDataDir) { $EvaniAppDataDir = Join-Path $env:APPDATA 'Evani.App' }

$ours = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\') + '\'

# 1. A running agent that isn't this install's own. The agent rewrites its heartbeat
#    every 5 s; a beat within 30 s from a living process means it runs.
$hbFile = Join-Path $SettingsDir 'run\agent-heartbeat.json'
if (Test-Path -LiteralPath $hbFile) {
  $hb = Get-Content -LiteralPath $hbFile -Raw | ConvertFrom-Json
  if ($hb -and $hb.exe -and $hb.pid) {
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $fresh = ($now - [int64]$hb.last_beat_unix) -le 30
    $alive = [bool](Get-Process -Id ([int]$hb.pid))
    $isOurs = ([string]$hb.exe).StartsWith($ours, [StringComparison]::OrdinalIgnoreCase)
    if ($fresh -and $alive -and -not $isOurs) {
      Write-Output "Another copy of Evani.Link (version $($hb.version)) is running from $($hb.exe)."
      exit 10
    }
  }
}

# 2. Evani.App is here: its program, or its built-in Evani.Link program.
$builtIn = Join-Path $EvaniAppDataDir 'evani-link\bin\evani-link-agent.exe'
if ((Test-Path -LiteralPath (Join-Path $EvaniAppProgramDir 'evani-shell.exe')) -or (Test-Path -LiteralPath $builtIn)) {
  Write-Output 'Evani.App is installed on this PC, and it already includes Evani.Link.'
  exit 11
}

exit 0
