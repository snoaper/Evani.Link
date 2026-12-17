param([string]$Wsb, [string]$Done, [int]$Minutes = 8)
# Starts Windows Sandbox for a test with no visible window: it is started hidden, and any window its
# own processes open on this PC is hidden at once. Waits until the test inside writes $Done (or
# $Minutes pass), then stops only the Sandbox processes it saw start, by their ids. Nothing else on
# this PC is touched: the test's mouse, keyboard, desktop and clipboard are the Sandbox's own.
Add-Type @'
using System; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class EvaniLinkHide {
  delegate bool Cb(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(Cb cb, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int c);
  public static int Run(HashSet<uint> pids) {
    int n = 0;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (pids.Contains(p) && IsWindowVisible(h)) { ShowWindow(h, 0); n++; } return true; }, IntPtr.Zero);
    return n;
  }
}
'@ -ReferencedAssemblies System.Core
if (@(Get-Process WindowsSandbox* -ErrorAction SilentlyContinue).Count) {
  Write-Output 'A Sandbox is already running: not starting one.'
  exit 3
}
$si = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{ ShowWindow = [uint16]0 }
$r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = "WindowsSandbox.exe `"$Wsb`""; ProcessStartupInformation = $si }
Write-Output "started: return $($r.ReturnValue) pid $($r.ProcessId)"
$deadline = (Get-Date).AddMinutes($Minutes)
$hidden = 0
$seen = @{}
$ever = $false
$finished = $false
while ((Get-Date) -lt $deadline) {
  $set = New-Object 'System.Collections.Generic.HashSet[uint32]'
  foreach ($p in Get-Process WindowsSandbox* -ErrorAction SilentlyContinue) {
    [void]$set.Add([uint32]$p.Id)
    if (-not $seen[$p.Id]) { $seen[$p.Id] = $p.ProcessName; Write-Output "$(Get-Date -Format HH:mm:ss) saw $($p.ProcessName) $($p.Id)" }
  }
  if ($set.Count) { $ever = $true; $n = [EvaniLinkHide]::Run($set); if ($n) { $hidden += $n } }
  if (Test-Path -LiteralPath $Done) { Write-Output "$(Get-Date -Format HH:mm:ss) test finished"; $finished = $true; break }
  if ($ever -and -not $set.Count) { Write-Output "$(Get-Date -Format HH:mm:ss) Sandbox gone"; break }
  Start-Sleep -Milliseconds 120
}
# The Sandbox shuts itself down when its test is done; give it a moment, still hiding its windows.
$until = (Get-Date).AddSeconds(25)
while ((Get-Date) -lt $until) {
  $set = New-Object 'System.Collections.Generic.HashSet[uint32]'
  foreach ($p in Get-Process WindowsSandbox* -ErrorAction SilentlyContinue) { [void]$set.Add([uint32]$p.Id) }
  if (-not $set.Count) { break }
  [void][EvaniLinkHide]::Run($set)
  Start-Sleep -Milliseconds 150
}
foreach ($p in @(Get-Process WindowsSandbox* -ErrorAction SilentlyContinue | Where-Object { $seen[$_.Id] })) {
  Write-Output "stopping $($p.ProcessName) $($p.Id)"
  Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
}
Write-Output "windows hidden in all: $hidden"
if (-not $finished) { exit 2 }
