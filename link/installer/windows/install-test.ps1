# The M12a "this PC" install test (BUILD-PLAN M12a checks 1, 2, 3, 6 and 7), run
# against a test settings folder so this PC's own Evani.Link settings are never
# read, moved or changed.
#
#   powershell -File install-test.ps1 -Setup <0.2.0 setup.exe> -SetupNewer <0.2.1 setup.exe>
#                                     [-Work <folder>] [-SecondAgent <evani-link-agent.exe>]
#
# Every program the installer starts inherits $env:EVANI_LINK_CONFIG_DIR, so the
# installed agent, tray and command-line tool all use <Work>\A. A second agent
# (from target\release, outside the install folder) uses <Work>\B and is paired
# with the installed one, so "pairings kept" is checked with a real pairing.
# Both agents bind 127.0.0.1 only and use no introductions server.
#
# Steps: install (/S /NOFIREWALL) and verify; pair; reinstall the same version
# over the running copies; upgrade to the newer build over them; uninstall
# keeping settings; reinstall; uninstall with /PURGE; clean up the second agent.
# Afterwards this PC is as before: no program files, no Run entry, no uninstall
# entry, no Evani.Link key-store entries beyond those there before, and the
# default settings folder's file list (names, sizes, times) unchanged.
#
# Prints PASS/FAIL lines; exit code 0 when every check passed.
param(
  [Parameter(Mandatory = $true)][string]$Setup,
  [Parameter(Mandatory = $true)][string]$SetupNewer,
  [string]$Work = '',
  [string]$SecondAgent = ''
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$link = (Resolve-Path (Join-Path $here '..\..')).Path
$repo = Split-Path -Parent $link
if (-not $Work) { $Work = Join-Path $repo '.evani\tmp\install-test' }
# A full path: the installed agent starts in the install folder, so a relative
# settings folder would point somewhere else for it than for this script.
if (-not [System.IO.Path]::IsPathRooted($Work)) { $Work = Join-Path (Get-Location).Path $Work }
$Work = [System.IO.Path]::GetFullPath($Work)
if (-not $SecondAgent) { $SecondAgent = Join-Path $link 'target\release\evani-link-agent.exe' }
$secondCli = Join-Path (Split-Path -Parent $SecondAgent) 'evani-link.exe'
$Setup = (Resolve-Path $Setup).Path
$SetupNewer = (Resolve-Path $SetupNewer).Path

$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\Evani.Link'
$uninstKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Evani.Link'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$realSettings = Join-Path $env:LOCALAPPDATA 'Evani.Link'
$verify = Join-Path $here 'verify-install.ps1'
$cli = Join-Path $InstallDir 'evani-link.exe'
# Explorer's right-click "Paste from another PC" (shared keyboard and mouse).
$pasteKeys = @(
  'HKCU:\Software\Classes\Directory\Background\shell\EvaniLink.PasteFrom',
  'HKCU:\Software\Classes\DesktopBackground\shell\EvaniLink.PasteFrom',
  'HKCU:\Software\Classes\Directory\shell\EvaniLink.PasteFrom',
  'HKCU:\Software\Classes\EvaniLink.PasteFrom.Background',
  'HKCU:\Software\Classes\EvaniLink.PasteFrom.Folder'
)
function Paste-Menu-Keys { @($pasteKeys | Where-Object { Test-Path $_ }) }

$failed = 0
function Check([string]$what, [bool]$ok, [string]$detail = '') {
  if ($ok) { Write-Output "PASS  $what" } else { Write-Output "FAIL  $what $detail"; $script:failed++ }
}
function Step([string]$what) { Write-Output ''; Write-Output "== $what" }

# Names, sizes and times only: the files' contents are never read.
function Snapshot-Folder([string]$dir) {
  if (-not (Test-Path -LiteralPath $dir)) { return '(no folder)' }
  (Get-ChildItem -Force -Recurse -LiteralPath $dir | Sort-Object FullName |
    ForEach-Object { "$($_.FullName)|$($_.Length)|$($_.LastWriteTimeUtc.Ticks)" }) -join "`n"
}
# Key-store entries of Evani.Link (names only; cmdkey never shows a secret).
function Get-KeyStoreNames {
  (cmdkey /list | Select-String -Pattern 'Evani\.Link' | ForEach-Object { $_.Line.Trim() }) | Sort-Object
}
function Get-Ours([string]$name) {
  Get-CimInstance -ClassName Win32_Process -Filter "Name='$name.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase) }
}
function Say([string]$text) { [Console]::Out.WriteLine($text) }
function Pids { @(@(Get-Ours 'evani-link-agent') + @(Get-Ours 'evani-link-tray') | Where-Object { $_ } | ForEach-Object { [int]$_.ProcessId }) }
# Start-Process -Wait would also wait for the agent the installer starts (it waits
# for every descendant), so wait for the installer's own process only.
function Start-AndWait([string]$exe, [string[]]$switches) {
  $p = Start-Process -FilePath $exe -ArgumentList $switches -PassThru -WindowStyle Hidden
  $null = $p.Handle  # keeps the exit code readable after the process ends
  $p.WaitForExit()
  return $p.ExitCode
}
function Run-Setup([string]$exe) { return (Start-AndWait $exe @('/S', '/NOFIREWALL')) }
function Run-Uninstall([string[]]$switches) {
  $u = Join-Path $InstallDir 'uninstall.exe'
  $code = Start-AndWait $u $switches
  # NSIS's uninstaller copies itself to a temporary folder and returns at once;
  # wait for the copy to finish (the install folder disappears).
  $end = (Get-Date).AddSeconds(90)
  while ((Test-Path -LiteralPath $InstallDir) -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 500 }
  return $code
}
function Verify([string[]]$extra) {
  $out = & powershell -NoProfile -ExecutionPolicy Bypass -File $verify -NoFirewall -SettingsDir $dirA @extra | Out-String
  $code = $LASTEXITCODE
  foreach ($l in ($out.Trim() -split "`r?`n")) { Say "      $l" }
  if ($code -ne 0) {
    # Keep the agent's own log for the cause (the purge at the end deletes it).
    $keep = Join-Path $Work ('logs-after-failure-' + (Get-Date -Format 'HHmmss'))
    if (Test-Path -LiteralPath (Join-Path $dirA 'logs')) { Copy-Item -Recurse -LiteralPath (Join-Path $dirA 'logs') $keep }
    $procs = Get-CimInstance -ClassName Win32_Process -Filter "Name LIKE 'evani-link%' OR Name='msedgewebview2.exe'" |
      ForEach-Object { "$($_.ProcessId) $($_.ParentProcessId) $($_.Name)" }
    Set-Content -LiteralPath "$keep-processes.txt" -Value $procs
    Say "      (agent log kept in $keep)"
  }
  return $code
}
function Peers-Of([string]$exe, [string]$dir) {
  $out = & $exe --config-dir $dir peers 2>&1 | Out-String
  return $out.Trim()
}
function Fingerprint-Of([string]$exe, [string]$dir) {
  $s = & $exe --config-dir $dir status 2>&1 | Out-String
  $m = [regex]::Match($s, '[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}(-[0-9A-Fa-f]{4})?')
  if ($m.Success) { return $m.Value } else { return '' }
}
function Pending-Renames-Mention-Us {
  $v = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager' -Name PendingFileRenameOperations -ErrorAction SilentlyContinue).PendingFileRenameOperations
  return [bool]($v | Where-Object { $_ -like '*Evani.Link*' })
}

# ---------------------------------------------------------------- before
Step 'Before: this PC'
if (Test-Path -LiteralPath $InstallDir) { throw "Evani.Link is already installed in $InstallDir; this test needs a PC without it." }
if (Test-Path $uninstKey) { throw 'An Evani.Link uninstall entry already exists; this test needs a PC without it.' }
if (Test-Path -LiteralPath $Work) { Remove-Item -Recurse -Force -LiteralPath $Work }
$dirA = Join-Path $Work 'A'
$dirB = Join-Path $Work 'B'
New-Item -ItemType Directory -Force -Path $dirA, $dirB | Out-Null
$realBefore = Snapshot-Folder $realSettings
$keysBefore = Get-KeyStoreNames
$runBefore = (Get-ItemProperty -Path $runKey -Name 'Evani.Link' -ErrorAction SilentlyContinue).'Evani.Link'
Write-Output "Own settings folder: $realSettings ($((($realBefore -split "`n") | Where-Object { $_ }).Count) entries; contents not read)"
Write-Output "Evani.Link key-store entries before: $(@($keysBefore).Count)"
Check 'no Run entry before' (-not $runBefore)
# From here on a program's message on its error output is a result to check, not
# a reason to stop the script (Windows PowerShell 5.1 turns `2>&1` lines into errors).
$ErrorActionPreference = 'Continue'

$env:EVANI_LINK_CONFIG_DIR = $dirA
$env:EVANI_LINK_TEST_BIND = '127.0.0.1:0'
$env:EVANI_LINK_INTRODUCTIONS = 'off'
$env:EVANI_LINK_DEVICE_NAME = 'Install test'

try {
  # -------------------------------------------------------------- check 1
  Step 'Check 1: install silently with /NOFIREWALL'
  $code = Run-Setup $Setup
  Check 'installer exit code 0' ($code -eq 0) "($code)"
  Check 'install verified' ((Verify @()) -eq 0)
  Check 'right-click "Paste from another PC" added (folder, background, Desktop, submenus)' ((Paste-Menu-Keys).Count -eq $pasteKeys.Count) "($((Paste-Menu-Keys) -join ', '))"
  $newest = (Get-ItemProperty -Path 'HKCU:\Software\Classes\EvaniLink.PasteFrom.Background\shell\00newest\command' -ErrorAction SilentlyContinue).'(default)'
  Check 'its "Newest copy" entry runs evani-link paste-from --newest' ([bool]$newest -and $newest.Contains('evani-link.exe" paste-from --newest --into "%V" --window')) "($newest)"
  $fpA = Fingerprint-Of $cli $dirA
  Check 'the installed agent has an identity' ([bool]$fpA) "($fpA)"

  Step 'Pair the installed agent with a second one'
  $logB = Join-Path $Work 'agent-B.log'
  $env:EVANI_LINK_DEVICE_NAME = 'Second test computer'
  $agentB = Start-Process -FilePath $SecondAgent -ArgumentList '--config-dir', "`"$dirB`"" -PassThru -WindowStyle Hidden `
    -RedirectStandardError $logB -RedirectStandardOutput (Join-Path $Work 'agent-B.out')
  $env:EVANI_LINK_DEVICE_NAME = 'Install test'
  $end = (Get-Date).AddSeconds(30)
  do { Start-Sleep -Milliseconds 500; & $secondCli --config-dir $dirB status *> $null } while ($LASTEXITCODE -ne 0 -and (Get-Date) -lt $end)
  Check 'second agent answers' ($LASTEXITCODE -eq 0)
  $pairOut = Join-Path $Work 'pair.out'
  $pairProc = Start-Process -FilePath $cli -ArgumentList '--config-dir', "`"$dirA`"", 'pair', '--yes' -PassThru -WindowStyle Hidden `
    -RedirectStandardOutput $pairOut -RedirectStandardError (Join-Path $Work 'pair.err')
  $null = $pairProc.Handle  # keeps the exit code readable after the process ends
  $code = ''; $ticket = ''
  $end = (Get-Date).AddSeconds(30)
  while ((-not $code -or -not $ticket) -and (Get-Date) -lt $end) {
    Start-Sleep -Milliseconds 300
    $t = Get-Content -Raw -LiteralPath $pairOut -ErrorAction SilentlyContinue
    if ($t) {
      $m = [regex]::Match($t, 'Code: (\S+)'); if ($m.Success) { $code = $m.Groups[1].Value }
      $m = [regex]::Match($t, 'Ticket \(only needed on another network\): (\S+)'); if ($m.Success) { $ticket = $m.Groups[1].Value }
    }
  }
  Check 'pairing code shown' ([bool]$code)
  $join = & $secondCli --config-dir $dirB join $code --ticket $ticket --yes 2>&1 | Out-String
  Check 'second agent joined' ($LASTEXITCODE -eq 0) $join.Trim()
  $pairProc.WaitForExit(30000) | Out-Null
  Check 'pair command ended with Paired' ($pairProc.ExitCode -eq 0) (Get-Content -Raw -LiteralPath $pairOut)
  $peersA = Peers-Of $cli $dirA
  Write-Output "      this computer: $fpA"
  Write-Output "      peers: $peersA"
  $fpB = Fingerprint-Of $secondCli $dirB
  Check 'the installed agent lists the second one' ($fpB -and $peersA.Contains($fpB)) "($fpB)"

  # ------------------------------------------------------------ T1 walk-through
  # The kit's steps 3, 4 and 7 between the two (T1 check 1), with 1 GB instead of 12.
  Step 'T1 walk-through on this PC: jobs both ways, a folder sent and checked, the record'
  $data = Join-Path $Work 'test data'
  & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $link 'dist\morning-test\make-test-folder.ps1') -GB 1 -Folder $data | Out-Null
  Check 'test folder made (kit step 4, 1 GB)' ((Get-ChildItem -LiteralPath $data -File | Measure-Object Length -Sum).Sum -eq 1GB)
  & $secondCli --config-dir $dirB open on | Out-Null
  $j =& $cli --config-dir $dirA send-job selftest.sleep --on 'Second test computer' --param secs=5 --wait 2>&1 | Out-String
  Check 'kit step 3: a 5 s test job runs on the other computer' ($LASTEXITCODE -eq 0) $j.Trim()
  $t1 = Get-Date
  $j = & $cli --config-dir $dirA send-job selftest.hash --on 'Second test computer' --input $data --wait 2>&1 | Out-String
  $secs = ((Get-Date) - $t1).TotalSeconds
  Check 'kit step 4: the folder is sent and checked' ($LASTEXITCODE -eq 0) $j.Trim()
  Write-Output ("      1 GB sent and hashed in {0:N1} s ({1:N0} MB/s over loopback)" -f $secs, (1024 / [math]::Max($secs, 0.001)))
  & $cli --config-dir $dirA open on | Out-Null
  $j = & $secondCli --config-dir $dirB send-job selftest.sleep --on 'Install test' --param secs=5 --wait 2>&1 | Out-String
  Check 'kit step 3, the other way' ($LASTEXITCODE -eq 0) $j.Trim()
  & $cli --config-dir $dirA open off | Out-Null
  & $secondCli --config-dir $dirB open off | Out-Null
  $rec = & $cli --config-dir $dirA stats connections 2>&1 | Out-String
  Check 'kit step 7: the connection record' ($LASTEXITCODE -eq 0) $rec.Trim()
  foreach ($l in ($rec.Trim() -split "`r?`n")) { Write-Output "      $l" }
  Remove-Item -Recurse -Force -LiteralPath $data

  # -------------------------------------------------------------- check 2 and 7
  Step 'Check 2: install the same version again over the running copies'
  $old = Pids
  $code = Run-Setup $Setup
  Check 'installer exit code 0' ($code -eq 0) "($code)"
  Check 'install verified' ((Verify @()) -eq 0)
  $new = Pids
  Check 'the old agent and tray are gone, new ones run' (-not ($old | Where-Object { $new -contains $_ })) "old $($old -join ',') new $($new -join ',')"
  Check 'same identity' ((Fingerprint-Of $cli $dirA) -eq $fpA)
  Check 'pairing kept' ((Peers-Of $cli $dirA).Contains($fpB))

  Step 'Checks 2 and 7: upgrade to the newer test build over the running copies'
  $runMid = (Get-ItemProperty -Path $runKey -Name 'Evani.Link').'Evani.Link'
  $old = Pids
  $code = Run-Setup $SetupNewer
  Check 'installer exit code 0' ($code -eq 0) "($code)"
  Check 'install verified' ((Verify @()) -eq 0)
  $new = Pids
  Check 'the old agent and tray are gone, new ones run' ($new.Count -ge 2 -and -not ($old | Where-Object { $new -contains $_ })) "old $($old -join ',') new $($new -join ',')"
  Check 'Run entry unchanged' (((Get-ItemProperty -Path $runKey -Name 'Evani.Link').'Evani.Link') -eq $runMid)
  Check 'no pending file rename (no restart needed)' (-not (Pending-Renames-Mention-Us))
  Check 'Apps list shows the newer version' (((Get-ItemProperty -Path $uninstKey).DisplayVersion) -eq ((Get-Item $SetupNewer).VersionInfo.ProductVersion))
  Check 'same identity' ((Fingerprint-Of $cli $dirA) -eq $fpA)
  Check 'pairing kept' ((Peers-Of $cli $dirA).Contains($fpB))
  $add = & (Join-Path $InstallDir 'evani-link-firewall.exe') add --agent (Join-Path $InstallDir 'evani-link-agent.exe') --dry-run | Out-String
  Check 'firewall dry run: one rule at most' (([regex]::Matches($add, 'add rule')).Count -le 1) $add.Trim()

  # -------------------------------------------------------------- check 3
  Step 'Check 3: uninstall, keeping pairings and settings'
  $keysWithA = Get-KeyStoreNames
  $code = Run-Uninstall @('/S', '/NOFIREWALL')
  Check 'uninstaller exit code 0' ($code -eq 0) "($code)"
  Check 'uninstall verified (settings kept)' ((Verify @('-Uninstalled')) -eq 0)
  Check 'key-store entries kept' ((@(Get-KeyStoreNames) -join '|') -eq (@($keysWithA) -join '|'))

  Step 'Install again: the pairing is still there'
  $code = Run-Setup $SetupNewer
  Check 'installer exit code 0' ($code -eq 0) "($code)"
  Check 'install verified' ((Verify @()) -eq 0)
  Check 'same identity' ((Fingerprint-Of $cli $dirA) -eq $fpA)
  Check 'pairing kept' ((Peers-Of $cli $dirA).Contains($fpB))

  Step 'Check 3: uninstall with "Also delete my pairings and settings" (/PURGE)'
  $code = Run-Uninstall @('/S', '/NOFIREWALL', '/PURGE')
  Check 'uninstaller exit code 0' ($code -eq 0) "($code)"
  Check 'uninstall verified (settings deleted)' ((Verify @('-Uninstalled', '-Purged')) -eq 0)
} finally {
  Step 'Clean up the second agent'
  if (Test-Path -LiteralPath $dirB) { & $secondCli --config-dir $dirB agent uninstall --purge 2>&1 | Out-String | Write-Output }
  if ($agentB -and -not $agentB.HasExited) { $agentB.WaitForExit(15000) | Out-Null; if (-not $agentB.HasExited) { Stop-Process -Id $agentB.Id -Force } }
  Remove-Item Env:EVANI_LINK_CONFIG_DIR, Env:EVANI_LINK_TEST_BIND, Env:EVANI_LINK_INTRODUCTIONS, Env:EVANI_LINK_DEVICE_NAME -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------- after
Step 'After: this PC is as before'
Check 'no program files' (-not (Test-Path -LiteralPath $InstallDir))
Check 'no uninstall entry' (-not (Test-Path $uninstKey))
Check 'no Run entry' (-not ((Get-ItemProperty -Path $runKey -Name 'Evani.Link' -ErrorAction SilentlyContinue).'Evani.Link'))
Check 'no right-click "Paste from another PC" left' ((Paste-Menu-Keys).Count -eq 0) "($((Paste-Menu-Keys) -join ', '))"
Check 'Evani.Link key-store entries as before' ((@(Get-KeyStoreNames) -join '|') -eq (@($keysBefore) -join '|')) "before $(@($keysBefore).Count), after $(@(Get-KeyStoreNames).Count)"
Check 'own settings folder untouched (names, sizes, times)' ((Snapshot-Folder $realSettings) -eq $realBefore)
Check 'no test agent left running' (-not (Get-Process -Name 'evani-link-agent', 'evani-link-tray' -ErrorAction SilentlyContinue |
      Where-Object { $_.Path -and ($_.Path.StartsWith($InstallDir, [StringComparison]::OrdinalIgnoreCase) -or $_.Path -eq $SecondAgent) }))
if ($failed) { Write-Output "$failed check(s) failed."; exit 1 }
Write-Output 'All install checks passed.'
exit 0
