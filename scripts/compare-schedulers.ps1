<#
.SYNOPSIS
  Compares tasksched with the built-in Task Scheduler (taskschd.msc): time from launch to the task list, time from
  selecting a task to its first History events, and the longest time the window stops answering meanwhile.
.DESCRIPTION
  Run it as administrator, after `cargo build --release`.
  It turns task History on, creates two test tasks, runs the first for -FillSeconds seconds so it has a
  History to show, and deletes both at the end. The events stay in the History log.

  Both programs are driven and timed from outside in the same way. A window counts as frozen while it does not answer
  a message (WM_NULL), which is also how Windows decides that a program is "Not responding".
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\tasksched.exe'),
    [int]$Runs = 3,
    [int]$FillSeconds = 30,
    [int]$WatchSeconds = 60
)

$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class Win {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int max);
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr h, EnumProc f, IntPtr l);
    public static string ClassOf(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
    /// Visible windows inside `parent` whose class name contains `cls`.
    public static List<IntPtr> Inside(IntPtr parent, string cls) {
        var found = new List<IntPtr>();
        EnumChildWindows(parent, (h, l) => { if (IsWindowVisible(h) && ClassOf(h).Contains(cls)) found.Add(h); return true; }, IntPtr.Zero);
        return found;
    }
    /// LVM_GETITEMCOUNT
    public static int Rows(IntPtr list) { return (int)SendMessage(list, 0x1004, IntPtr.Zero, IntPtr.Zero); }
}
/// Sends WM_NULL to a window over and over and remembers the slowest answer.
public class FreezeProbe {
    [DllImport("user32.dll")]
    static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint ms, out IntPtr result);
    readonly IntPtr window; readonly Thread thread; volatile bool stop; long worst; long since;
    public FreezeProbe(IntPtr h) { window = h; thread = new Thread(Run); thread.IsBackground = true; thread.Start(); }
    void Run() {
        while (!stop) {
            long t = Stopwatch.GetTimestamp(); IntPtr r;
            Interlocked.Exchange(ref since, t);
            SendMessageTimeout(window, 0, IntPtr.Zero, IntPtr.Zero, 0, 120000, out r);
            long d = Stopwatch.GetTimestamp() - t;
            Interlocked.Exchange(ref since, 0);
            if (d > worst) worst = d;
            Thread.Sleep(5);
        }
    }
    public bool Waiting { get { long s = Interlocked.Read(ref since); return s != 0 && Stopwatch.GetTimestamp() - s > Stopwatch.Frequency / 4; } }
    public double Stop() { stop = true; thread.Join(); return worst * 1000.0 / Stopwatch.Frequency; }
}
'@

$TaskName = '!TaskschedBench'   # sorts first in both task lists
$Log = 'Microsoft-Windows-TaskScheduler/Operational'
$none = [IntPtr]::Zero

# Calls $Find every 25 ms until it returns something.
function Wait-For([string]$What, [scriptblock]$Find, [int]$Seconds = 60) {
    $w = [Diagnostics.Stopwatch]::StartNew()
    while ($w.Elapsed.TotalSeconds -lt $Seconds) {
        $found = & $Find
        if ($found) { return $found }
        Start-Sleep -Milliseconds 25
    }
    if ($p) { $p.Refresh(); Write-Host "    $($p.ProcessName) exited: $($p.HasExited), title '$($p.MainWindowTitle)', root tasks: $rootTasks" }
    if ($main) { Show-Windows $main }
    throw "Timed out waiting for $What"
}

function Show-Windows($main) {
    foreach ($h in [Win]::Inside($main, '')) {
        $c = [Win]::ClassOf($h)
        if ($c -match 'ListView|TabControl|TreeView') { Write-Host "    $c rows=$([Win]::Rows($h)) tabs=$([Win]::SendMessage($h, 0x1304, $none, $none))" }
    }
}

# The list inside $main (a WinForms one in taskschd.msc) with exactly $Count rows, or at least $AtLeast.
function Find-List($main, [string]$Class, [int]$Count, [int]$AtLeast = 0) {
    foreach ($h in [Win]::Inside($main, $Class)) {
        $n = [Win]::Rows($h)
        if (($Count -and $n -eq $Count) -or ($AtLeast -and $n -ge $AtLeast)) { return $h }
    }
}

# Watches the window until it has answered promptly for 5 seconds in a row; returns its longest freeze in ms.
function Wait-Quiet($probe) {
    $watch = [Diagnostics.Stopwatch]::StartNew(); $quiet = 0
    while ($watch.Elapsed.TotalSeconds -lt $WatchSeconds -and $quiet -lt 50) {
        Start-Sleep -Milliseconds 100
        if ($probe.Waiting) { $quiet = 0 } else { $quiet++ }
    }
    $probe.Stop()
}

# Both programs are driven with plain window messages: 0x100 / 0x24 is the Home key, which selects the first task.
function Measure-Tasksched {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process $Exe -PassThru
    try {
        $main = Wait-For 'tasksched' { $h = [Win]::FindWindowEx($none, $none, 'TaskSchedMain', [NullString]::Value); if ($h -ne $none) { $h } }
        $list = Wait-For 'the task list' { Find-List $main 'SysListView32' $rootTasks }
        $listMs = $sw.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds 3
        $probe = New-Object FreezeProbe $main
        # Until now the History list shows every task's events; the selected task has fewer.
        $history = [Win]::GetDlgItem($main, 102)
        $all = [Win]::Rows($history)
        $pick = [Diagnostics.Stopwatch]::StartNew()
        [Win]::PostMessage($list, 0x100, [IntPtr]0x24, $none) | Out-Null
        Wait-For 'the History' { $n = [Win]::Rows($history); $n -gt 0 -and $n -lt $all } | Out-Null
        $historyMs = $pick.Elapsed.TotalMilliseconds
        $freeze = Wait-Quiet $probe
        $shown = [Win]::Rows($history)
        Write-Host ('  tasksched: list {0:N0} ms, History {1:N0} ms, longest freeze {2:N0} ms, {3} of {4} events' -f $listMs, $historyMs, $freeze, $shown, $all)
        [pscustomobject]@{ List = $listMs; History = $historyMs; Freeze = $freeze }
    } finally {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }
}

function Measure-BuiltIn {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process mmc.exe -ArgumentList 'taskschd.msc' -PassThru
    try {
        $main = Wait-For 'taskschd.msc' { $h = [Win]::FindWindowEx($none, $none, 'MMCMainFrame', [NullString]::Value); if ($h -ne $none) { $h } }
        # It starts on an overview page, so open Task Scheduler Library (the root's first child) as soon as it exists.
        $tree = Wait-For 'the folder tree' { [Win]::Inside($main, 'SysTreeView32') | Select-Object -First 1 }
        $library = Wait-For 'Task Scheduler Library' {
            $top = [Win]::SendMessage($tree, 0x110A, $none, $none)                         # TVM_GETNEXTITEM, root
            if ($top -ne $none) {
                [Win]::SendMessage($tree, 0x1102, [IntPtr]2, $top) | Out-Null              # TVM_EXPAND
                $child = [Win]::SendMessage($tree, 0x110A, [IntPtr]4, $top)                # its first child
                if ($child -ne $none) { $child }
            }
        }
        $libraryMs = $sw.Elapsed.TotalMilliseconds
        foreach ($key in 0x24, 0x28) { [Win]::PostMessage($tree, 0x100, [IntPtr]$key, $none) | Out-Null }   # Home, Down
        $list = Wait-For 'the task list' { Find-List $main 'WindowsForms10.SysListView32' $rootTasks }
        $listMs = $sw.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds 3
        $probe = New-Object FreezeProbe $main
        $pick = [Diagnostics.Stopwatch]::StartNew()
        [Win]::PostMessage($list, 0x100, [IntPtr]0x24, $none) | Out-Null
        $tabs = Wait-For 'the task''s tabs' { [Win]::Inside($main, 'SysTabControl32') | Select-Object -First 1 }
        $last = [int][Win]::SendMessage($tabs, 0x1304, $none, $none) - 1                   # TCM_GETITEMCOUNT
        [Win]::SendMessage($tabs, 0x1330, [IntPtr]$last, $none) | Out-Null                 # TCM_SETCURFOCUS: History
        Wait-For 'the History' { Find-List $main 'WindowsForms10.SysListView32' 0 100 } | Out-Null
        $historyMs = $pick.Elapsed.TotalMilliseconds
        $freeze = Wait-Quiet $probe
        $shown = ([Win]::Inside($main, 'WindowsForms10.SysListView32') | ForEach-Object { [Win]::Rows($_) } | Measure-Object -Maximum).Maximum
        Write-Host ('  taskschd.msc: library {0:N0} ms, list {1:N0} ms, History {2:N0} ms, longest freeze {3:N0} ms, {4} events' -f $libraryMs, $listMs, $historyMs, $freeze, $shown)
        [pscustomobject]@{ List = $listMs; History = $historyMs; Freeze = $freeze }
    } finally {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }
}

function Median($xs) { $s = @($xs | Sort-Object); $s[[int][math]::Floor(($s.Count - 1) / 2)] }

wevtutil sl $Log /e:true
if ($LASTEXITCODE) { throw 'Could not turn on task History. Run this as administrator.' }
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$root = $service.GetFolder('\')
$def = $service.NewTask(0)
$def.Settings.MultipleInstances = 0   # run in parallel
$action = $def.Actions.Create(0)
$action.Path = 'cmd.exe'; $action.Arguments = '/c exit 0'
$task = $root.RegisterTaskDefinition($TaskName, $def, 6, $null, $null, 3)
$other = $root.RegisterTaskDefinition("$TaskName 2", $def, 6, $null, $null, 3)
try {
    1..5 | ForEach-Object { $other.Run($null) | Out-Null }
    $fill = [Diagnostics.Stopwatch]::StartNew(); $n = 0
    while ($fill.Elapsed.TotalSeconds -lt $FillSeconds) {
        $task.Run($null) | Out-Null; $n++
        if ($n % 20 -eq 0) { Start-Sleep -Milliseconds 100 }
    }
    # On a slow PC the runs queue up. Wait until they are done and the log has stopped growing.
    $events = -1; $settle = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        Start-Sleep -Seconds 5
        $now = (Get-WinEvent -ListLog $Log).RecordCount
        if ($now -eq $events) { break }
        if ($settle.Elapsed.TotalMinutes -gt 5) { throw 'The History log keeps growing' }
        $events = $now
    }
    Write-Host "Ran $TaskName $n times. The History log has $events events."

    $rootTasks = $root.GetTasks(1).Count
    $ours = @(); $stock = @()
    for ($i = 1; $i -le $Runs; $i++) {
        # Now and then mmc.exe exits when it gets input while starting; such a run has no times, so repeat it.
        for ($try = 1; ; $try++) {
            try { $stock += Measure-BuiltIn; break }
            catch { if ($try -eq 3) { throw }; Write-Host "  taskschd.msc: $_. Trying again." }
        }
        $ours += Measure-Tasksched
    }
} finally {
    $root.DeleteTask($TaskName, 0)
    $root.DeleteTask("$TaskName 2", 0)
}

"Median of $Runs runs, History log with about $events events:"
foreach ($r in @(@('tasksched', $ours), @('taskschd.msc', $stock))) {
    '  {0}' -f $r[0]
    foreach ($m in @(@('List', 'launch to task list'), @('History', 'selecting a task to its History'), @('Freeze', 'longest freeze meanwhile'))) {
        $values = @($r[1] | ForEach-Object { $_.($m[0]) })
        '    {0,-32} {1,6:N0} ms ({2})' -f $m[1], (Median $values), (($values | ForEach-Object { '{0:N0}' -f $_ }) -join ', ')
    }
}
