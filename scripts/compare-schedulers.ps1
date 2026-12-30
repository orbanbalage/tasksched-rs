<#
.SYNOPSIS
  Compares tasksched with the built-in Task Scheduler (taskschd.msc): time from launch to the task list, and the
  longest time the window stops answering while a task's History is opened.
.DESCRIPTION
  Run it as administrator in Windows PowerShell 5.1 (it uses UI Automation), after `cargo build --release`.
  It turns task History on, creates the task \TaskschedBench, runs it for -FillSeconds seconds so it has a History to
  show, and deletes it at the end. The events stay in the History log.

  Both programs are driven and timed from outside in the same way. A window counts as frozen while it does not answer
  a message (WM_NULL), which is also how Windows decides that a program is "Not responding".
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\tasksched.exe'),
    [int]$Runs = 3,
    [int]$FillSeconds = 45,
    [int]$WatchSeconds = 60,
    [switch]$DumpUi
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
public static class Win {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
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
$A = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$Type = [System.Windows.Automation.ControlType]
$Select = [System.Windows.Automation.SelectionItemPattern]::Pattern

function Where-Is($property, $value) { New-Object System.Windows.Automation.PropertyCondition($property, $value) }
function Both($a, $b) { New-Object System.Windows.Automation.AndCondition($a, $b) }

function Wait-Element($parent, $condition, [int]$Seconds = 60, $In = $Scope::Descendants) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
        $found = $parent.FindFirst($In, $condition)
        if ($found) { return $found }
        Start-Sleep -Milliseconds 25
    }
    return $null
}

$isTask = Both (Where-Is $A::NameProperty $TaskName) (New-Object System.Windows.Automation.OrCondition(
        (Where-Is $A::ControlTypeProperty $Type::ListItem), (Where-Is $A::ControlTypeProperty $Type::DataItem)))

function Show-Tree($element, [int]$Depth = 0, [int]$Max = 9) {
    if ($Depth -gt $Max) { return }
    $c = $element.Current
    Write-Host ('{0}{1} "{2}" [{3}] {4}' -f ('  ' * $Depth), $c.ControlType.ProgrammaticName, $c.Name, $c.ClassName, $c.AutomationId)
    $n = 0
    foreach ($k in $element.FindAll($Scope::Children, [System.Windows.Automation.Condition]::TrueCondition)) {
        if (++$n -gt 12) { break }
        Show-Tree $k ($Depth + 1) $Max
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

function Measure-Tasksched {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process $Exe -PassThru
    try {
        $none = [IntPtr]::Zero; $rows = 0
        while ($rows -lt 1) {
            if ($sw.Elapsed.TotalSeconds -gt 60) { throw 'tasksched shows no task list' }
            $main = [Win]::FindWindowEx($none, $none, 'TaskSchedMain', [NullString]::Value)
            if ($main -ne $none) { $list = [Win]::GetDlgItem($main, 101); $rows = [Win]::Rows($list) }
            if ($rows -lt 1) { Start-Sleep -Milliseconds 25 }
        }
        $listMs = $sw.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds 3
        $probe = New-Object FreezeProbe $main
        [Win]::PostMessage($list, 0x100, [IntPtr]0x24, $none) | Out-Null   # the Home key selects the first task
        $freeze = Wait-Quiet $probe
        $events = [Win]::Rows([Win]::GetDlgItem($main, 102))
        Write-Host ('  tasksched: list {0:N0} ms, longest freeze {1:N0} ms, {2} events shown' -f $listMs, $freeze, $events)
        [pscustomobject]@{ List = $listMs; Freeze = $freeze; Events = $events }
    } finally {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }
}

function Measure-BuiltIn {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process mmc.exe -ArgumentList 'taskschd.msc' -PassThru
    try {
        $window = Wait-Element $A::RootElement (Where-Is $A::ProcessIdProperty $p.Id) 60 $Scope::Children
        if (-not $window) { throw 'taskschd.msc shows no window' }
        # It starts on an overview page, so ask for the library as soon as the tree has it.
        $library = Wait-Element $window (Both (Where-Is $A::NameProperty 'Task Scheduler Library') (Where-Is $A::ControlTypeProperty $Type::TreeItem))
        if (-not $library) { Show-Tree $window; throw 'taskschd.msc shows no Task Scheduler Library' }
        $libraryMs = $sw.Elapsed.TotalMilliseconds
        $library.GetCurrentPattern($Select).Select()
        $row = Wait-Element $window $isTask
        if (-not $row) { Show-Tree $window; throw 'taskschd.msc shows no task list' }
        $listMs = $sw.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds 3
        if ($DumpUi) { Show-Tree $window }
        $probe = New-Object FreezeProbe ([IntPtr]$window.Current.NativeWindowHandle)
        $row.GetCurrentPattern($Select).Select()
        $tab = Wait-Element $window (Both (Where-Is $A::ControlTypeProperty $Type::TabItem) (New-Object System.Windows.Automation.OrCondition(
                    (Where-Is $A::NameProperty 'History'), (Where-Is $A::NameProperty 'History (disabled)'))))
        if (-not $tab) { Show-Tree $window; throw 'taskschd.msc shows no History tab' }
        $tab.GetCurrentPattern($Select).Select()
        $freeze = Wait-Quiet $probe
        if ($DumpUi) { Show-Tree $window }
        Write-Host ('  taskschd.msc: library {0:N0} ms, list {1:N0} ms, longest freeze {2:N0} ms' -f $libraryMs, $listMs, $freeze)
        [pscustomobject]@{ List = $listMs; Freeze = $freeze }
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
try {
    $fill = [Diagnostics.Stopwatch]::StartNew(); $n = 0
    while ($fill.Elapsed.TotalSeconds -lt $FillSeconds) {
        $task.Run($null) | Out-Null; $n++
        if ($n % 20 -eq 0) { Start-Sleep -Milliseconds 100 }
    }
    Start-Sleep -Seconds 5
    $events = (Get-WinEvent -ListLog $Log).RecordCount
    Write-Host "Ran $TaskName $n times. The History log has $events events."

    $ours = @(); $stock = @()
    for ($i = 1; $i -le $Runs; $i++) {
        $stock += Measure-BuiltIn
        $ours += Measure-Tasksched
        $script:DumpUi = $false
    }
} finally {
    $root.DeleteTask($TaskName, 0)
}

"Median of $Runs runs, History log with $events events:"
foreach ($r in @(@('tasksched', $ours), @('taskschd.msc', $stock))) {
    '  {0,-13} launch to task list {1,6:N0} ms ({2}); longest freeze opening History {3,6:N0} ms ({4})' -f $r[0],
        (Median $r[1].List), (($r[1].List | ForEach-Object { '{0:N0}' -f $_ }) -join ', '),
        (Median $r[1].Freeze), (($r[1].Freeze | ForEach-Object { '{0:N0}' -f $_ }) -join ', ')
}
