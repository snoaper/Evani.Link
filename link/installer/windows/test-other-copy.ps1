# Checks check-other-copy.ps1 against made-up settings folders and heartbeat files:
# nothing on this PC is read, started or stopped. Prints PASS/FAIL lines; exit code 0
# when every check passed.
#
#   powershell -File test-other-copy.ps1 [-Work <folder>]
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent (Resolve-Path (Join-Path $here '..\..')).Path
if (-not $Work) { $Work = Join-Path $repo '.evani\tmp\other-copy-test' }
$Work = [System.IO.Path]::GetFullPath($Work)
if (Test-Path -LiteralPath $Work) { Remove-Item -Recurse -Force -LiteralPath $Work }
New-Item -ItemType Directory -Force -Path $Work | Out-Null
$script = Join-Path $here 'check-other-copy.ps1'
$fail = 0

function Check([string]$name, [bool]$ok) {
  if ($ok) { Write-Output "PASS  $name" } else { Write-Output "FAIL  $name"; $script:fail++ }
}

function Run([string]$settings, [string]$install, [string]$appProg, [string]$appData) {
  $out = & powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $script `
    -InstallDir $install -SettingsDir $settings -EvaniAppProgramDir $appProg -EvaniAppDataDir $appData
  [pscustomobject]@{ Code = $LASTEXITCODE; Text = ($out -join ' ') }
}

function Heartbeat([string]$settings, [string]$exe, [int]$processId, [int64]$ageSeconds) {
  $run = Join-Path $settings 'run'
  New-Item -ItemType Directory -Force -Path $run | Out-Null
  $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
  $json = [ordered]@{
    pid = $processId; version = '0.4.1'; started_unix = $now - 100; last_beat_unix = $now - $ageSeconds
    exe = $exe; settings_dir = $settings
  } | ConvertTo-Json
  Set-Content -LiteralPath (Join-Path $run 'agent-heartbeat.json') -Value $json -Encoding UTF8
}

$install = Join-Path $Work 'Programs\Evani.Link'
$appProg = Join-Path $Work 'AppProgram'      # stands for %LOCALAPPDATA%\Evani.App
$appData = Join-Path $Work 'AppData'         # stands for %APPDATA%\Evani.App
$alive = $PID                                 # this PowerShell: a living process
$other = Join-Path $Work 'Roaming\Evani.App\evani-link\bin\evani-link-agent.exe'

# 1. Nothing at all.
$s = Join-Path $Work 's1'
$r = Run $s $install $appProg $appData
Check 'nothing present -> 0' ($r.Code -eq 0)

# 2. Another copy's fresh heartbeat, living process, program outside the install folder.
$s = Join-Path $Work 's2'
Heartbeat $s $other $alive 3
$r = Run $s $install $appProg $appData
Check 'another copy running -> 10' ($r.Code -eq 10)
Check 'the sentence names version and program' (($r.Text -match '0\.4\.1') -and ($r.Text -match 'evani-link-agent\.exe'))

# 3. The running agent is this install's own (an update of the stand-alone copy).
$s = Join-Path $Work 's3'
Heartbeat $s (Join-Path $install 'evani-link-agent.exe') $alive 3
$r = Run $s $install $appProg $appData
Check 'own copy running (update) -> 0' ($r.Code -eq 0)
$r = Run $s ($install.ToUpper()) $appProg $appData
Check 'own copy, path in another case -> 0' ($r.Code -eq 0)

# 4. A stale beat, or a process that is gone, is not "running".
$s = Join-Path $Work 's4'
Heartbeat $s $other $alive 120
$r = Run $s $install $appProg $appData
Check 'stale heartbeat -> 0' ($r.Code -eq 0)
$s = Join-Path $Work 's4b'
Heartbeat $s $other 999999 3
$r = Run $s $install $appProg $appData
Check 'process gone -> 0' ($r.Code -eq 0)

# 5. Damaged heartbeat file is ignored.
$s = Join-Path $Work 's5'
New-Item -ItemType Directory -Force -Path (Join-Path $s 'run') | Out-Null
Set-Content -LiteralPath (Join-Path $s 'run\agent-heartbeat.json') -Value '{ not json'
$r = Run $s $install $appProg $appData
Check 'damaged heartbeat -> 0' ($r.Code -eq 0)

# 6. Evani.App installed, nothing running.
New-Item -ItemType Directory -Force -Path $appProg | Out-Null
Set-Content -LiteralPath (Join-Path $appProg 'evani-shell.exe') -Value 'x'
$r = Run (Join-Path $Work 's6') $install $appProg $appData
Check 'Evani.App present, nothing running -> 11' ($r.Code -eq 11)
Remove-Item -Force (Join-Path $appProg 'evani-shell.exe')
$bin = Join-Path $appData 'evani-link\bin'
New-Item -ItemType Directory -Force -Path $bin | Out-Null
Set-Content -LiteralPath (Join-Path $bin 'evani-link-agent.exe') -Value 'x'
$r = Run (Join-Path $Work 's6b') $install $appProg $appData
Check 'built-in Evani.Link program present -> 11' ($r.Code -eq 11)

# 7. Both: a running other copy wins (10).
$s = Join-Path $Work 's7'
Heartbeat $s $other $alive 3
$r = Run $s $install $appProg $appData
Check 'running copy and Evani.App present -> 10' ($r.Code -eq 10)

Remove-Item -Recurse -Force -LiteralPath $Work
if ($fail -eq 0) { Write-Output 'All checks passed.'; exit 0 }
Write-Output "$fail check(s) failed."
exit 1
