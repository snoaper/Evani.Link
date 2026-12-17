# Inside Windows Sandbox (sandbox-input-test.mjs writes the .wsb): runs Evani.Link's real-input tests.
# These move and press the Sandbox's own mouse and use its own clipboard and File Explorer; the PC the
# Sandbox runs on is never touched. C:\evani\in holds the test programs (read-only) and tests.json
# (which program runs which tests); results go to C:\evani\out, then the Sandbox shuts down.

$ErrorActionPreference = 'Continue'
$in = 'C:\evani\in'
$out = 'C:\evani\out'
$work = 'C:\evani\work'
New-Item -ItemType Directory -Force $work | Out-Null
Start-Transcript -Path (Join-Path $out 'transcript.txt') -Force | Out-Null
$env:EVANI_LINK_SANDBOX_TEST = '1'
$env:RUST_BACKTRACE = '1'
$results = New-Object System.Collections.ArrayList
try {
  # The desktop and File Explorer need a moment after sign-in.
  Start-Sleep -Seconds 12
  $plan = Get-Content -Raw (Join-Path $in 'tests.json') | ConvertFrom-Json
  foreach ($run in $plan.runs) {
    $exe = Join-Path $work $run.program
    Copy-Item -Force (Join-Path $in $run.program) $exe
    foreach ($test in $run.tests) {
      $log = Join-Path $out ("$($test -replace '[^A-Za-z0-9_]', '_').txt")
      $psi = New-Object System.Diagnostics.ProcessStartInfo
      $psi.FileName = $exe
      $psi.Arguments = "$test --exact --ignored --nocapture --test-threads=1"
      $psi.WorkingDirectory = $work
      $psi.UseShellExecute = $false
      $psi.CreateNoWindow = $true
      $psi.RedirectStandardOutput = $true
      $psi.RedirectStandardError = $true
      $p = [System.Diagnostics.Process]::Start($psi)
      $so = $p.StandardOutput.ReadToEndAsync()
      $se = $p.StandardError.ReadToEndAsync()
      $ended = $p.WaitForExit(240000)
      if (-not $ended) { try { $p.Kill() } catch {} }
      $text = $so.Result + "`n--- stderr ---`n" + $se.Result
      [IO.File]::WriteAllText($log, $text)
      $code = if ($ended) { $p.ExitCode } else { -1 }
      [void]$results.Add([pscustomobject]@{ test = $test; passed = ($ended -and $code -eq 0 -and $text -match 'test result: ok\. 1 passed'); exitCode = $code; timedOut = (-not $ended) })
      # Whatever a failed test left held is let go, and stray windows are closed, before the next one.
      Get-Process explorer -ErrorAction SilentlyContinue | Out-Null
      Start-Sleep -Seconds 2
    }
  }
} catch {
  [void]$results.Add([pscustomobject]@{ test = 'the test run itself'; passed = $false; exitCode = -2; error = "$_" })
}
$who = (whoami /groups | Select-String 'Mandatory Label').ToString().Trim()
$summary = [pscustomobject]@{
  windows = (Get-CimInstance Win32_OperatingSystem).Caption + ' ' + [Environment]::OSVersion.Version.ToString()
  user = $env:USERNAME
  integrity = $who
  results = $results
}
[IO.File]::WriteAllText((Join-Path $out 'results.json'), ($summary | ConvertTo-Json -Depth 5))
Stop-Transcript | Out-Null
[IO.File]::WriteAllText((Join-Path $out 'DONE.txt'), (Get-Date -Format o))
Start-Sleep -Seconds 2
Stop-Computer -Force
