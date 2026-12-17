# Evani.Link freeze stress test (docs/FREEZE-2026-11.md).
#
# Starts a hidden test copy of the tray (its own settings and WebView2 folders, no
# agent), then fills ONE core with below-normal busy loops (like the builds and AI
# models of 16 Nov 2026) with the tray and all its WebView2 processes held to that
# same core, and slows its page process the way Windows/WebView2 did in the trace
# (idle priority, efficiency mode on). Measures, every 100 ms:
#   - the tray's window thread: a WM_NULL sent to its window (SendMessageTimeout);
#   - its pages: the tray's own watchdog pings (EVANI_LINK_WATCH_MS=100).
# Runs twice: "before" (EVANI_LINK_QOS=off: the old behaviour) and "after".
# Uses one core (about 6% of a 16-core PC) for -Seconds per run; no real input,
# nothing visible; stops only the processes it started, by PID.
#
#   powershell -ExecutionPolicy Bypass -File link\scripts\freeze-stress.ps1 -Tray <evani-link-tray.exe> -Out <folder>
param(
  [Parameter(Mandatory = $true)][string]$Tray,
  [Parameter(Mandatory = $true)][string]$Out,
  [int]$Seconds = 15,
  [string[]]$Modes = @('before', 'after')
)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Out | Out-Null

Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Diagnostics;
using System.Runtime.InteropServices; using System.Text; using System.Threading;
public static class Freeze {
  [StructLayout(LayoutKind.Sequential)] public struct PPT { public uint Version; public uint ControlMask; public uint StateMask; }
  [DllImport("kernel32.dll", SetLastError=true)] static extern IntPtr OpenProcess(uint a, bool i, int pid);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll")] static extern uint GetPriorityClass(IntPtr h);
  [DllImport("kernel32.dll")] static extern bool SetPriorityClass(IntPtr h, uint c);
  [DllImport("kernel32.dll")] static extern bool SetProcessAffinityMask(IntPtr h, UIntPtr m);
  [DllImport("kernel32.dll", SetLastError=true)] static extern bool GetProcessInformation(IntPtr h, int cls, ref PPT info, int size);
  [DllImport("kernel32.dll", SetLastError=true)] static extern bool SetProcessInformation(IntPtr h, int cls, ref PPT info, int size);
  [DllImport("kernel32.dll")] static extern IntPtr GetCurrentThread();
  [DllImport("kernel32.dll")] static extern UIntPtr SetThreadAffinityMask(IntPtr h, UIntPtr m);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeoutW(IntPtr h, uint m, UIntPtr w, IntPtr l, uint flags, uint timeout, out UIntPtr r);
  delegate bool EnumProc(IntPtr h, IntPtr l);

  public static string Speed(int pid) {
    IntPtr h = OpenProcess(0x1000, false, pid);
    if (h == IntPtr.Zero) return "gone";
    uint pc = GetPriorityClass(h);
    PPT t = new PPT(); t.Version = 1;
    bool ok = GetProcessInformation(h, 4, ref t, Marshal.SizeOf(typeof(PPT)));
    CloseHandle(h);
    string cls = pc == 0x40 ? "idle" : pc == 0x4000 ? "below-normal" : pc == 0x20 ? "normal" : pc == 0x8000 ? "above-normal" : pc == 0x80 ? "high" : "0x" + pc.ToString("x");
    string eco = !ok ? "?" : (t.StateMask & 1) != 0 ? "eco ON" : (t.ControlMask & 1) != 0 ? "eco off" : "eco auto";
    return cls + "/" + eco;
  }
  // The trace's state: idle priority class, efficiency mode on.
  public static bool Throttle(int pid) {
    IntPtr h = OpenProcess(0x1000 | 0x0200, false, pid);
    if (h == IntPtr.Zero) return false;
    PPT t = new PPT(); t.Version = 1; t.ControlMask = 1; t.StateMask = 1;
    bool a = SetPriorityClass(h, 0x40);
    bool b = SetProcessInformation(h, 4, ref t, Marshal.SizeOf(typeof(PPT)));
    CloseHandle(h);
    return a && b;
  }
  public static bool SetClass(int pid, uint cls) {
    IntPtr h = OpenProcess(0x1000 | 0x0200, false, pid);
    if (h == IntPtr.Zero) return false;
    bool ok = SetPriorityClass(h, cls);
    CloseHandle(h);
    return ok;
  }
  public static bool Pin(int pid, ulong mask) {
    IntPtr h = OpenProcess(0x1000 | 0x0200, false, pid);
    if (h == IntPtr.Zero) return false;
    bool ok = SetProcessAffinityMask(h, new UIntPtr(mask));
    CloseHandle(h);
    return ok;
  }
  public static IntPtr WindowOf(int pid) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == (uint)pid) { found = h; return false; } return true; }, IntPtr.Zero);
    return found;
  }
  // Milliseconds for the window's thread to answer WM_NULL (-1: no answer in 10 s).
  public static double Ping(IntPtr hwnd) {
    var sw = Stopwatch.StartNew(); UIntPtr r;
    IntPtr ok = SendMessageTimeoutW(hwnd, 0, UIntPtr.Zero, IntPtr.Zero, 0, 10000, out r);
    return ok == IntPtr.Zero ? -1 : sw.Elapsed.TotalMilliseconds;
  }
  static volatile bool stop;
  static List<Thread> burners = new List<Thread>();
  public static void Burn(int n, ulong mask) {
    stop = false;
    for (int i = 0; i < n; i++) {
      var t = new Thread(() => { Thread.BeginThreadAffinity(); SetThreadAffinityMask(GetCurrentThread(), new UIntPtr(mask)); ulong x = 1; while (!stop) { x = x * 6364136223846793005UL + 1; } });
      t.IsBackground = true; t.Priority = ThreadPriority.Normal; t.Start(); burners.Add(t);
    }
  }
  public static void StopBurning() { stop = true; foreach (var t in burners) t.Join(); burners.Clear(); }
}
'@

function Get-Tree([int]$TrayPid, [string]$Cfg) {
  # The tray and every WebView2 process using its own folder.
  $list = @([pscustomobject]@{ Pid = $TrayPid; Type = 'tray' })
  foreach ($p in Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'") {
    $cl = [string]$p.CommandLine
    if ($cl.IndexOf($Cfg, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
      $type = if ($cl -match '--type=([\w-]+)') { $Matches[1] } else { 'browser' }
      $list += [pscustomobject]@{ Pid = [int]$p.ProcessId; Type = $type }
    }
  }
  $list
}

function Stats([double[]]$v) {
  if (-not $v -or $v.Count -eq 0) { return 'no samples' }
  $s = $v | Sort-Object
  $p = { param($q) $s[[int][math]::Round(($s.Count - 1) * $q)] }
  '{0} samples, median {1:N1} ms, 99th {2:N1} ms, worst {3:N1} ms' -f $s.Count, (& $p 0.5), (& $p 0.99), $s[-1]
}

# This script's own busy loops run below normal, like the trace's jobs (priority 6).
[void][Freeze]::SetClass($PID, 0x4000)
$cores = [Environment]::ProcessorCount
$core = $cores - 1
$mask = [uint64]1 -shl $core
$summary = @()

foreach ($mode in $Modes) {
  # A fresh folder each run (a closing WebView2 can hold an old one for a while).
  $cfg = Join-Path $Out ("cfg-$mode-" + (Get-Date -Format 'HHmmss'))
  New-Item -ItemType Directory -Force $cfg | Out-Null
  $samples = Join-Path $Out "$mode-samples.txt"
  if (Test-Path $samples) { Remove-Item $samples }
  $env:EVANI_LINK_WATCH_MS = '100'
  $env:EVANI_LINK_WATCH_FILE = $samples
  if ($mode -eq 'before') { $env:EVANI_LINK_QOS = 'off' } else { Remove-Item Env:EVANI_LINK_QOS -ErrorAction SilentlyContinue }
  $startMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  # Hidden, and sharing no handles with this script (Start-Process).
  $proc = Start-Process -FilePath $Tray -ArgumentList '--config-dir', "`"$cfg`"", '--no-agent-restart' -WindowStyle Hidden -PassThru
  # The agent starts the tray at normal priority.
  [void][Freeze]::SetClass($proc.Id, 0x20)
  "[$mode] tray pid $($proc.Id)"
  $deadline = (Get-Date).AddSeconds(40)
  do { Start-Sleep -Milliseconds 500; $tree = Get-Tree $proc.Id $cfg } while (-not ($tree | Where-Object Type -eq 'renderer') -and (Get-Date) -lt $deadline)
  Start-Sleep -Seconds 5
  $tree = Get-Tree $proc.Id $cfg
  $rest = ($tree | ForEach-Object { "$($_.Type) $([Freeze]::Speed($_.Pid))" }) -join '; '
  "[$mode] at rest, window hidden: $rest"
  $hwnd = [Freeze]::WindowOf($proc.Id)
  foreach ($t in $tree) { [void][Freeze]::Pin($t.Pid, $mask) }
  $renderers = @($tree | Where-Object Type -eq 'renderer')
  [Freeze]::Burn(2, $mask)
  $t0 = Get-Date
  $t0ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  foreach ($r in $renderers) { [void][Freeze]::Throttle($r.Pid) }
  $ui = New-Object System.Collections.Generic.List[double]
  $states = @()
  $restoredAt = $null
  while (((Get-Date) - $t0).TotalSeconds -lt $Seconds) {
    $ms = [Freeze]::Ping($hwnd)
    $ui.Add($(if ($ms -lt 0) { 10000 } else { $ms }))
    $el = ((Get-Date) - $t0).TotalMilliseconds
    $st = ($renderers | ForEach-Object { [Freeze]::Speed($_.Pid) }) -join ','
    if (-not $restoredAt -and $st -notmatch 'idle|eco ON') { $restoredAt = [int]$el }
    if ($states.Count -eq 0 -or $states[-1].State -ne $st) { $states += [pscustomobject]@{ At = [int]$el; State = $st } }
    Start-Sleep -Milliseconds 100
  }
  [Freeze]::StopBurning()
  $t1ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
  Start-Sleep -Seconds 2
  # Stop what this run started, by PID.
  Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Seconds 2
  foreach ($t in (Get-Tree 0 $cfg | Where-Object Type -ne 'tray')) { Stop-Process -Id $t.Pid -Force -ErrorAction SilentlyContinue }
  $page = @(); $mainThread = @(); $firstAnswer = $null
  if (Test-Path $samples) {
    foreach ($line in Get-Content $samples) {
      $f = $line -split ' '
      if ($f.Count -ne 3) { continue }
      $at = [int64]$f[0]
      if (-not $firstAnswer -and $f[1] -eq 'main-thread') { $firstAnswer = $at - $startMs }
      if ($at -lt $t0ms -or $at -gt $t1ms + 1000) { continue }
      if ($f[1] -eq 'page-main') { $page += [double]$f[2] }
      if ($f[1] -eq 'main-thread') { $mainThread += [double]$f[2] }
    }
  }
  $pageNote = Stats $page
  if ($page.Count -lt [int]($Seconds * 10 / 3)) { $pageNote += " (expected about $($Seconds * 10); the missing ones never came back in time)" }
  $row = [pscustomobject]@{
    Mode = $mode
    AtRest = $rest
    WindowThreadFirstAnsweredAfterStartMs = $firstAnswer
    WindowThread = Stats $ui.ToArray()
    PagePing = $pageNote
    TrayMainThreadPing = Stats $mainThread
    PageProcessOverTime = ($states | ForEach-Object { "$($_.At) ms: $($_.State)" }) -join ' | '
    RestoredAfterMs = $restoredAt
  }
  $summary += $row
  $row | Format-List | Out-String -Width 400
}
$summary | ConvertTo-Json -Depth 3 | Out-File -Encoding utf8 (Join-Path $Out 'summary.json')
"core $core of $cores used; summary in $(Join-Path $Out 'summary.json')"
