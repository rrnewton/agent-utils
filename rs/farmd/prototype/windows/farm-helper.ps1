<#
farm-helper.ps1: Windows session helper for a farm box whose workers run in WSL2.

Runs in the logged-in user's session (not as a service: GetLastInputInfo only
sees its own session). Every second, and at once on any change, it sends one
line to the governor inside WSL2 over loopback TCP:

    state idle_ms=<ms since last input> game=<exe or -> button=<0|1> host=<name>

Game detection: a configured list of game executables, plus Windows' own
"full-screen Direct3D / presentation mode" signal (SHQueryUserNotificationState).
The tray icon "Farm" has an "I'm gaming" toggle as the manual backstop.

  -Install    add a Startup shortcut so it runs at logon
  -Uninstall  remove that shortcut
  -Once       print one state line and exit (for testing detection)

Nothing here needs administrator rights. Lowering the WSL VM's priority is a
later add-on and deliberately not done here.
#>
param(
  [string]$Governor = "127.0.0.1:47811",
  [string]$GamesFile = "$env:APPDATA\farm\games.txt",
  [switch]$Install,
  [switch]$Uninstall,
  [switch]$Once
)
$ErrorActionPreference = "Stop"
$shortcut = Join-Path ([Environment]::GetFolderPath("Startup")) "Farm helper.lnk"

if ($Install) {
  $ws = New-Object -ComObject WScript.Shell
  $lnk = $ws.CreateShortcut($shortcut)
  $lnk.TargetPath = "powershell.exe"
  $lnk.Arguments = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$PSCommandPath`""
  $lnk.Save()
  Write-Output "installed $shortcut"
  exit 0
}
if ($Uninstall) {
  Remove-Item -Force -ErrorAction SilentlyContinue $shortcut
  Write-Output "removed $shortcut"
  exit 0
}

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class FarmWin {
  [StructLayout(LayoutKind.Sequential)] struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }
  [DllImport("user32.dll")] static extern bool GetLastInputInfo(ref LASTINPUTINFO p);
  [DllImport("shell32.dll")] static extern int SHQueryUserNotificationState(out int state);
  public static uint IdleMs() {
    var li = new LASTINPUTINFO(); li.cbSize = (uint)Marshal.SizeOf(li);
    if (!GetLastInputInfo(ref li)) return 0;
    return unchecked((uint)Environment.TickCount - li.dwTime);
  }
  // 3 = QUNS_RUNNING_D3D_FULL_SCREEN, 4 = QUNS_PRESENTATION_MODE
  public static int Notification() { int s; return SHQueryUserNotificationState(out s) == 0 ? s : 0; }
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  public static uint ForegroundPid() { uint pid; GetWindowThreadProcessId(GetForegroundWindow(), out pid); return pid; }
}
"@

if (-not (Test-Path $GamesFile)) {
  New-Item -ItemType Directory -Force (Split-Path $GamesFile) | Out-Null
  @(
    "# One game executable name per line (without .exe). Lines starting with # are ignored.",
    "steam_game_placeholder"
  ) | Set-Content $GamesFile
}

function Get-Games {
  Get-Content $GamesFile | Where-Object { $_ -and -not $_.StartsWith("#") } | ForEach-Object { $_.Trim().ToLower() -replace '\.exe$','' }
}

$script:button = $false
# Forensics for review (no ground truth exists for false positives): the top
# CPU processes by CPU time used over the last 10 s, and the top GPU users
# every 30 s from the GPU Engine performance counters. Spaces become '_'.
# Demand and forensics are sampled on a background runspace every second, so the
# slow Get-Counter call never stalls the tray timer. Programs of the WSL VM
# itself (vmwp, vmmem*, vmcompute) are excluded: that is the farm. dwm is
# excluded from GPU memory because its counter reports nonsense (27 GB on a
# 16 GB card, measured December 7, 2026). Keys sent to the governor:
#   gpu=<% GPU engine use by non-VM programs>  gpumb=<their dedicated GPU MB>
#   cpu=<% of all CPUs used by non-VM programs> freemb=<Windows available MB>
$script:sync = [hashtable]::Synchronized(@{ names = $null; pidName = $null; gpu = ""; gpumb = ""; cpu = ""; freemb = ""; topcpu = "-"; topgpu = "-" })
$sampler = [PowerShell]::Create()
$null = $sampler.AddScript({
  param($sync)
  $vm = @('vmwp','vmmem','vmmemwsl','vmcompute','idle')
  $ncpu = [Environment]::ProcessorCount
  try { $mem = New-Object System.Diagnostics.PerformanceCounter("Memory", "Available MBytes") } catch { $mem = $null; $sync.err = "$_" }
  $prevCpu = $null; $prevEng = $null; $pidName = @{}
  $procCat = New-Object System.Diagnostics.PerformanceCounterCategory("Process")
  $engCat = New-Object System.Diagnostics.PerformanceCounterCategory("GPU Engine")
  $memCat = New-Object System.Diagnostics.PerformanceCounterCategory("GPU Process Memory")
  while ($true) {
    try {
      # ONE read of the Process counter category (about 37 ms) gives every
      # process's CPU and id as one kernel snapshot; no per-process calls.
      $pc = $procCat.ReadCategory()
      $cpuNow = $pc['% Processor Time']; $ids = $pc['ID Process']
      $pidName = @{}; $nameSet = @{}
      foreach ($k in $ids.Keys) { $n = $k -replace '#\d+$', ''; if ($n -eq '_total' -or $n -eq 'idle') { continue }; $pidName[[string][int]$ids[$k].RawValue] = $n; $nameSet[$n.ToLower()] = 1 }
      $sync.pidName = $pidName; $sync.names = $nameSet
      if ($prevCpu) {
        $rows = foreach ($k in $cpuNow.Keys) { $o = $prevCpu[$k]; if ($o) {
          [pscustomobject]@{ n = ($k -replace '#\d+$', ''); c = [System.Diagnostics.CounterSample]::Calculate($o.Sample, $cpuNow[$k].Sample) / 100 } } }
        $total = ($rows | Where-Object n -eq '_Total' | Measure-Object c -Sum).Sum
        $excl = ($rows | Where-Object { $vm -contains $_.n.ToLower() } | Measure-Object c -Sum).Sum
        $sync.cpu = "{0:F0}" -f [Math]::Max(0, 100 * ($total - $excl) / $ncpu)
        $sync.topcpu = (($rows | Where-Object { $_.n -ne '_Total' -and $_.n -ne 'Idle' } | Sort-Object c -Descending | Select-Object -First 5 | ForEach-Object { "{0}:{1:N1}" -f $_.n, $_.c }) -join ",") -replace ' ', '_'
      }
      $prevCpu = $cpuNow
      $sync.freemb = if ($mem) { "{0:F0}" -f $mem.NextValue() } else { "{0:F0}" -f ((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB) }
      # ReadCategory takes about 3 ms; Get-Counter took 5.5 s (measured).
      $eng = $engCat.ReadCategory()['Utilization Percentage']
      $gm = $memCat.ReadCategory()['Dedicated Usage']
      $names = $pidName
      $util = @{}; $gmem = 0.0
      if ($prevEng) {
        foreach ($k in $eng.Keys) {
          if ($k -notmatch 'pid_(\d+)') { continue }
          $old = $prevEng[$k]; if (-not $old) { continue }
          $n = [string]$names[$Matches[1]]; if (-not $n) { $n = "pid$($Matches[1])" }
          if ($vm -contains $n.ToLower()) { continue }
          $v = [System.Diagnostics.CounterSample]::Calculate($old.Sample, $eng[$k].Sample)
          if ($v -gt 0) { $util[$n] = $util[$n] + $v }
        }
      }
      $prevEng = $eng
      foreach ($k in $gm.Keys) {
        if ($k -notmatch 'pid_(\d+)') { continue }
        $n = [string]$names[$Matches[1]]
        if ($n -and ($vm -contains $n.ToLower() -or $n -eq 'dwm')) { continue }
        $gmem += $gm[$k].RawValue
      }
      $u = ($util.Values | Measure-Object -Sum).Sum
      $sync.gpu = "{0:F0}" -f [Math]::Min(100, [double]$u)
      $sync.gpumb = "{0:F0}" -f ($gmem / 1MB)
      $t = ($util.GetEnumerator() | Where-Object Value -gt 1 | Sort-Object Value -Descending | Select-Object -First 3 | ForEach-Object { "{0}:{1:N0}%" -f $_.Key, $_.Value }) -join ","
      $sync.topgpu = if ($t) { $t -replace ' ', '_' } else { "-" }
    } catch { $sync.topgpu = "unavailable"; $sync.err = "$_" }
    Start-Sleep -Milliseconds 1000
  }
}).AddArgument($script:sync)
$null = $sampler.BeginInvoke()
function Get-State {
  $sync = $script:sync
  $games = Get-Games
  $game = "-"
  $names = $sync.names
  if ($names) { foreach ($g in $games) { if ($names.ContainsKey($g)) { $game = "$g.exe"; break } } }
  if ($game -eq "-") {
    $n = [FarmWin]::Notification()
    if ($n -eq 3) { $game = "fullscreen-d3d" }
  }
  $b = if ($script:button) { 1 } else { 0 }
  $fg = "-"
  if ($sync.pidName) { $n = $sync.pidName[[string][FarmWin]::ForegroundPid()]; if ($n) { $fg = $n } }
  "state idle_ms=$([FarmWin]::IdleMs()) game=$game button=$b host=$env:COMPUTERNAME fg=$fg topcpu=$($sync.topcpu) topgpu=$($sync.topgpu) gpu=$($sync.gpu) gpumb=$($sync.gpumb) cpu=$($sync.cpu) freemb=$($sync.freemb)"
}

if ($Once) { for ($i = 0; $i -lt 80 -and -not $script:sync.cpu; $i++) { Start-Sleep -Milliseconds 250 }; Get-State; if ($script:sync.err) { "sampler error: $($script:sync.err)" }; [Environment]::Exit(0) }

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$tray = New-Object System.Windows.Forms.NotifyIcon
$tray.Icon = [System.Drawing.SystemIcons]::Application
$tray.Text = "Farm"
$tray.Visible = $true
$menu = New-Object System.Windows.Forms.ContextMenuStrip
$gamingItem = $menu.Items.Add("I'm gaming")
$gamingItem.CheckOnClick = $true
$gamingItem.add_Click({ $script:button = $gamingItem.Checked; $script:force = $true })
$stateItem = $menu.Items.Add("Farm: (no state yet)")
$stateItem.Enabled = $false
$notMeItem = $menu.Items.Add("Not me: the farm is wrongly throttled")
$notMeItem.add_Click({ Send-Line "label false-positive tray:not-me"; $tray.ShowBalloonTip(3000, "Farm", "Thanks: this stretch is labelled a false positive for review.", "Info") })
$quitItem = $menu.Items.Add("Quit farm helper")
$quitItem.add_Click({ $tray.Visible = $false; [System.Windows.Forms.Application]::Exit() })
$tray.ContextMenuStrip = $menu

$host_, $port = $Governor.Split(":")
$script:client = $null; $script:writer = $null; $script:last = ""; $script:lastSent = [DateTime]::MinValue; $script:force = $false

function Send-Line($line) {
  try {
    if (-not $script:client -or -not $script:client.Connected) {
      $script:client = New-Object System.Net.Sockets.TcpClient
      $script:client.Connect($host_, [int]$port)
      $script:client.ReceiveTimeout = 500
      $script:writer = New-Object System.IO.StreamWriter($script:client.GetStream())
      $script:reader = New-Object System.IO.StreamReader($script:client.GetStream())
      $script:writer.AutoFlush = $true
    }
    $script:writer.WriteLine($line)
    # The governor answers each line with what it decided; show it in the tray.
    $ack = $script:reader.ReadLine()
    if ($ack -match '^ack level=(\S+) cause=(.*)$') {
      $lvl = $Matches[1]; $why = $Matches[2] -replace '_', ' '
      $txt = if ($lvl -eq 'idle') { "Farm: running (nobody detected)" } else { "Farm throttled: $lvl ($why)" }
      $tray.Text = $txt.Substring(0, [Math]::Min(63, $txt.Length))
      $stateItem.Text = $txt
      $notMeItem.Enabled = ($lvl -ne 'idle')
    } elseif ($ack) { $stateItem.Text = "Farm: $ack" }
  } catch {
    $script:client = $null
    $tray.Text = "Farm: governor not reachable"
  }
}

# 250 ms tick: send on any change of game/button immediately, otherwise once a second.
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 250
$timer.add_Tick({
  $s = Get-State
  # Only game/button changes send at once; changing numbers ride the 1 s send.
  $key = ($s -replace 'idle_ms=\d+ ', '' -replace ' (fg|topcpu|topgpu|gpu|gpumb|cpu|freemb)=\S*', '')
  $now = Get-Date
  if ($script:force -or $key -ne $script:last -or ($now - $script:lastSent).TotalMilliseconds -ge 1000) {
    Send-Line $s
    $script:last = $key; $script:lastSent = $now; $script:force = $false
  }
})
$timer.Start()
[System.Windows.Forms.Application]::Run()
$tray.Dispose()
