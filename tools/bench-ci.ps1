#requires -Version 7
# Runs the built-in measurements on a build machine and shows the result in the log.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/bench-result.ps1"
$hosted = @{
    Windows = $IsWindows
    Process64 = [Environment]::Is64BitProcess
    Actions = $env:GITHUB_ACTIONS
    RunnerOS = $env:RUNNER_OS
    Isolated = $env:FASTEDIT_BENCH_ISOLATED
    Runner = $env:FASTEDIT_BENCH_RUNNER
    Environment = $env:RUNNER_ENVIRONMENT
}
Assert-BenchRunner @hosted
New-Item -ItemType Directory -Force out | Out-Null
$dir = (Resolve-Path out).Path
$exe = (Resolve-Path exe/fastedit.exe).Path
$bench = (Resolve-Path exe/fastedit-bench.exe).Path
choco install notepadplusplus --version=8.9.9.1 -y --no-progress | Select-Object -Last 3
# 3010: installed, and Windows asks for a restart.
if ($LASTEXITCODE -notin 0, 3010) { throw "Notepad++ install failed: $LASTEXITCODE" }
# An accepted 3010 must not become the exit code of this step.
$global:LASTEXITCODE = 0
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
# Keep the desktop, other programs and the taskbar out of public artifacts.
function Shot($name, [IntPtr]$handle, $process) {
    if ($process.HasExited -or -not [Win]::OwnedWindow($handle, $process.Id)) {
        throw "$name : capture target unavailable"
    }
    if ([Win]::GetForegroundWindow() -ne $handle) {
        [Win]::SetForegroundWindow($handle) | Out-Null
        Start-Sleep -Milliseconds 100
    }
    Assert-BenchWindow $name $handle ([Win]::GetForegroundWindow()) ([Win]::OwnedWindow($handle, $process.Id))
    $r = New-Object Win+Rect
    if (-not [Win]::GetClientRect($handle, [ref]$r) -or $r.Right -lt 2 -or $r.Bottom -lt 2) {
        throw "$name : no visible window to capture"
    }
    $b = [Drawing.Bitmap]::new($r.Right, $r.Bottom, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $small = $m = $null
    try {
        $g = [System.Drawing.Graphics]::FromImage($b)
        try {
            $dc = $g.GetHdc()
            try {
                # PW_CLIENTONLY | PW_RENDERFULLCONTENT. Never sample the desktop,
                # even when another topmost window overlaps our foreground window.
                if (-not [Win]::PrintWindow($handle, $dc, 3)) { throw "$name : window capture failed" }
            } finally { $g.ReleaseHdc($dc) }
        } finally { $g.Dispose() }
        Assert-BenchWindow $name $handle ([Win]::GetForegroundWindow()) (-not $process.HasExited -and [Win]::OwnedWindow($handle, $process.Id))
        Assert-BenchImage $name $b
        $b.Save("$dir/$name.png", [System.Drawing.Imaging.ImageFormat]::Png)
        # A small copy in the log, so the picture can be checked without a download.
        $small = New-Object System.Drawing.Bitmap $b, ([int]($b.Width * 0.8)), ([int]($b.Height * 0.8))
        $m = New-Object System.IO.MemoryStream
        $small.Save($m, [System.Drawing.Imaging.ImageFormat]::Jpeg)
        "picture $name " + [Convert]::ToBase64String($m.ToArray())
    } finally {
        if ($null -ne $m) { $m.Dispose() }
        if ($null -ne $small) { $small.Dispose() }
        $b.Dispose()
    }
}
function Opens($path, $what, $document = "$PWD/README.md") {
    $p = Start-Process $path "`"$document`"" -PassThru
    try {
        $main = Wait-BenchWindow $p $what 4000 {
            param($h, [string]$title)
            $title.StartsWith([IO.Path]::GetFileName($document), [StringComparison]::Ordinal) -and [Win]::OwnedWindow($h, $p.Id)
        }
        "$what : window title '$($p.MainWindowTitle)'"
        Shot $what $main $p
        Close-BenchWindow $p $what $main
    } finally {
        Finish-Process $p
    }
}
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Win {
    delegate bool Each(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint what);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out Point p);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(Point p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, IntPtr extra);
    public static bool OwnedWindow(IntPtr h, int process) {
        uint pid;
        return h != IntPtr.Zero && GetWindowThreadProcessId(h, out pid) != 0 &&
            pid == process && IsWindowVisible(h) && !IsIconic(h);
    }
    // The first visible window of this class that the process has, with this owner.
    public static IntPtr Find(int process, string name, IntPtr owner) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            var s = new StringBuilder(256);
            GetClassName(h, s, s.Capacity);
            if (pid == process && s.ToString() == name && IsWindowVisible(h) && GetWindow(h, 4) == owner) found = h;
            return found == IntPtr.Zero;
        }, IntPtr.Zero);
        return found;
    }
}
'@
Opens $exe 'window'
# A window with many tabs, for looking at: long names in traditional and simplified
# Chinese, the same name in different folders, and a read-only file.
# Each run needs fresh fixtures, including a new read-only demo file.
New-Item -ItemType Directory -Force .work | Out-Null
$fixtures = (New-Item -ItemType Directory -Path ".work/bench-$([guid]::NewGuid().ToString('N'))").FullName
$demo = New-Item -ItemType Directory -Path "$fixtures/tabs-demo"
$made = @(Get-DemoTabNames $demo.FullName)
foreach ($folder in 'alpha', 'beta', 'gamma') {
    New-Item -ItemType Directory -Force "$demo\$folder" | Out-Null
    foreach ($n in 'app.log', 'notes.txt', 'ＦＵＬＬ全形名稱.csv') { $made += "$demo\$folder\$n" }
}
$made += "$demo\short.sql"
foreach ($f in $made) { Set-Content -Encoding utf8 $f "line one`r`n第二行`r`n" }
Set-ItemProperty $made[-1] IsReadOnly $true
$p = Start-Process $exe (($made | ForEach-Object { "`"$_`"" }) -join ' ') -PassThru
try {
    $tabTitles = @($made | ForEach-Object { [IO.Path]::GetFileName($_) + ' - FastEdit' })
    $main = Wait-BenchWindow $p 'tabs' 6000 {
        param($h, [string]$title)
        $tabTitles -ccontains $title -and [Win]::OwnedWindow($h, $p.Id)
    }
    "tabs : $($made.Count) files, window title '$($p.MainWindowTitle)'"
    function Run($id) { [Win]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200 }
    # Two pinned tabs and five marked with a colour: the numbers are those of the command
    # table, 81 up choosing a tab by its place, 100 pinning and 101 up colouring.
    foreach ($i in 0, 1) { Run (81 + $i); Run 100 }
    foreach ($i in 1..5) { Run (82 + $i); Run (100 + $i) }
    # A tab held in the second row and taken along it, to show where it would go. The button
    # goes down only over the program's own window, comes up whatever happens, and the
    # pointer is put back where it was so that nothing measured later sees it.
    function Move-TabPointer([int]$x, [int]$y, [int]$wait = 0) {
        if (-not [Win]::SetCursorPos($x, $y)) { throw 'the pointer cannot be moved' }
        if ($wait) { Start-Sleep -Milliseconds $wait }
        $actual = New-Object Win+Point
        if (-not [Win]::GetCursorPos([ref]$actual) -or $actual.X -ne $x -or $actual.Y -ne $y) {
            throw 'the pointer is not at the requested position'
        }
        if ($p.HasExited -or $main -eq [IntPtr]::Zero -or [Win]::GetForegroundWindow() -ne $main -or
            [Win]::WindowFromPoint($actual) -ne $main) {
            throw 'the pointer is not over the active FastEdit window'
        }
    }
    function Stop-TabDrag {
        try {
            # Escape gives the drag up, so letting go moves nothing.
            [Win]::PostMessage($main, 0x100, [IntPtr]0x1B, [IntPtr]::Zero) | Out-Null
            Start-Sleep -Milliseconds 200
        } finally {
            [Win]::mouse_event(4, 0, 0, 0, [IntPtr]::Zero)
        }
    }
    $was = New-Object Win+Point
    $saved = $false
    $held = $false
    try {
        $saved = [Win]::GetCursorPos([ref]$was)
        if (-not $saved) { throw 'the original pointer position is unknown' }
        [Win]::SetForegroundWindow($main) | Out-Null
        $at = New-Object Win+Point
        if (-not [Win]::ClientToScreen($main, [ref]$at)) { throw 'the window has no place on the screen' }
        Move-TabPointer ($at.X + 40) ($at.Y + 42) 200
        [Win]::mouse_event(2, 0, 0, 0, [IntPtr]::Zero)
        $held = $true
        foreach ($x in 100, 250, 400) {
            Start-Sleep -Milliseconds 100
            Move-TabPointer ($at.X + $x) ($at.Y + 42)
        }
        Start-Sleep 1
    }
    catch {
        # Said out loud: a picture without the line must not pass for one with it.
        "::warning::tabs picture shows no drag: $($_.Exception.Message)"
    }
    finally {
        try {
            Shot 'tabs' $main $p
        } finally {
            try {
                if ($held) { Stop-TabDrag }
            } finally {
                if ($saved -and -not [Win]::SetCursorPos($was.X, $was.Y)) {
                    '::warning::could not restore the original pointer position'
                }
            }
        }
    }
    Close-BenchWindow $p 'tabs' $main
} finally {
    Finish-Process $p
}
# Broken libraries beside the program must not be picked up: if one were, it could not start.
$planted = (New-Item -ItemType Directory -Path "$fixtures/planted").FullName
Copy-Item $exe "$planted/fastedit.exe"
$names = 'version', 'dwrite', 'd2d1', 'psapi', 'imm32', 'comdlg32', 'uxtheme', 'dwmapi', 'textinputframework', 'cryptbase', 'propsys', 'profapi', 'd3d11', 'dxgi', 'd3d10warp', 'windowscodecs', 'vcruntime140', 'comctl32',
    'shell32', 'ole32', 'oleaut32', 'combase', 'advapi32', 'crypt32', 'shlwapi', 'shcore', 'sechost', 'rpcrt4', 'msctf', 'clbcatq', 'cfgmgr32', 'windows.storage',
    'feclient', 'ntmarta', 'mpr', 'netapi32', 'srvcli', 'netutils', 'edputil', 'bcrypt', 'bcryptprimitives', 'userenv', 'wintypes', 'textshaping', 'coremessaging', 'd3d10_1', 'd3d10_1core', 'apphelp', 'cscapi'
foreach ($n in $names) {
    Set-Content "$planted/$n.dll" 'not a library'
}
Opens "$planted/fastedit.exe" 'planted'

# Some libraries are only loaded when first needed, the file dialog's among them. The
# planted files are not libraries, and some components carry on when a library fails to
# load, so a dialog that appears proves little. What the program holds with the dialog
# open is therefore compared with a run from a folder that has nothing planted: a listed
# library that is loaded there but not beside the planted files was tried there and refused.
function Appears($p, $class, $owner) {
    $end = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $end -and -not $p.HasExited) {
        $h = [Win]::Find($p.Id, $class, $owner)
        if ($h -ne [IntPtr]::Zero) { return $h }
        Start-Sleep -Milliseconds 200
    }
    throw "planted dialog: no $class window (program exited: $($p.HasExited))"
}
# The modules of a process, once two looks in a row agree. Loading goes on for a while
# after the dialog shows; after the limit, the last look that worked has to do.
function Settled($p) {
    $end = (Get-Date).AddSeconds(30)
    $last = @()
    $failure = 'the list was empty'
    while ($true) {
        $p.Refresh()
        $now = @()
        try {
            # Called as a method: a property that throws would merely read as empty.
            $now = @($p.get_Modules() | ForEach-Object FileName | Sort-Object)
        } catch {
            # A list that changes while it is read can be read only in part. Not settled yet.
            if ($_.Exception.GetBaseException() -isnot [System.ComponentModel.Win32Exception]) { throw }
            $failure = $_.Exception.GetBaseException().Message
        }
        if ($now.Count -gt 0) {
            if (($now -join '|') -eq ($last -join '|')) { return $now }
            $last = $now
        }
        if ((Get-Date) -ge $end) {
            if ($last.Count -eq 0) { throw "planted dialog: the modules could not be listed: $failure" }
            return $last
        }
        Start-Sleep 1
    }
}
# One run of the program in $folder, up to the open file dialog: the modules it then holds,
# without the program itself. Only those are returned, so other output goes to the host.
function Dialog($folder, $picture) {
    $p = Start-Process "$folder\fastedit.exe" -PassThru
    try {
        $main = Appears $p 'FastEditMain' ([IntPtr]::Zero)
        # WM_COMMAND with OPEN = 2, from crates/app/src/commands.rs. Posted, not sent: the
        # dialog does not return until it is closed.
        [Win]::PostMessage($main, 0x111, [IntPtr]2, [IntPtr]::Zero) | Out-Null
        $dialog = Appears $p '#32770' $main
        Start-Sleep 3
        if ($picture) { Shot $picture $dialog $p | Out-Host }
        $modules = @(Settled $p)
        $own = $p.MainModule.FileName
        # WM_CLOSE, to the dialog and then to the program.
        [Win]::PostMessage($dialog, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
        Start-Sleep 1
        [Win]::PostMessage($main, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
        Assert-BenchExit $p 'planted dialog' 10000
        $modules | Where-Object { $_ -ne $own }
    } finally {
        Finish-Process $p
    }
}
$clean = (New-Item -ItemType Directory -Path "$fixtures/clean").FullName
Copy-Item $exe "$clean/fastedit.exe"
$system = "$env:SystemRoot\System32\", "$env:SystemRoot\WinSxS\"
# Two runs of each, taken in turn, since what else a dialog brings in can differ from run
# to run: a library counts as expected only if both clean runs had it, and as missing only
# if neither planted run did. The other checks apply to every planted run.
$expected = $null
$seen = @()
foreach ($run in 1, 2) {
    $cleanNames = @(Dialog $clean | ForEach-Object { Split-Path $_ -Leaf })
    if ($run -eq 1) { $expected = $cleanNames } else { $expected = @($expected | Where-Object { $_ -in $cleanNames }) }
    $modules = @(Dialog $planted $(if ($run -eq 1) { 'planted-dialog' }))
    foreach ($m in $modules) {
        if ($m.StartsWith("$planted\", 'OrdinalIgnoreCase')) { throw "planted dialog: loaded $m" }
        if ((Split-Path $m -Leaf) -replace '\.dll$' -in $names -and
            -not ($system | Where-Object { $m.StartsWith($_, 'OrdinalIgnoreCase') })) { throw "planted dialog: loaded $m" }
    }
    foreach ($n in 'comdlg32.dll', 'shell32.dll') {
        if (-not ($modules | Where-Object { (Split-Path $_ -Leaf) -eq $n })) { throw "planted dialog: $n was not loaded" }
    }
    $seen += @($modules | ForEach-Object { Split-Path $_ -Leaf })
    "planted dialog : run $run opened, $($modules.Count) modules, none from the planted folder"
}
$missing = @($expected | Where-Object { ($_ -replace '\.dll$') -in $names -and $_ -notin $seen } | Sort-Object -Unique)
if ($missing) { throw "planted dialog: loaded from a clean folder but not beside the planted files: $($missing -join ', ')" }
# Only the CPU model on this isolated runner. Never enumerate other processes.
$cpu = Get-CimInstance -ClassName Win32_Processor -Property Name | Select-Object -First 1 -ExpandProperty Name
if ([string]::IsNullOrWhiteSpace($cpu) -or $cpu.Trim() -cnotmatch '^[a-zA-Z0-9 .()_+@/-]{1,160}$') {
    throw 'Processor model unavailable or unexpected'
}
$env:FASTEDIT_BENCH_PROCESSOR = $cpu.Trim()
# bench.rs creates a new report named after its process. Never accept an old one.
$previous = @(Get-ChildItem -LiteralPath $dir -File -Force -Filter 'FastEdit-量測結果-*.txt' | ForEach-Object FullName)
$p = Start-Process $bench "--bench `"$dir`" 1" -PassThru
try {
    $result = Read-BenchResult $p $dir $previous
} finally {
    $p.Dispose()
}
$remaining = @(Get-ChildItem "$env:LOCALAPPDATA/FastEdit" -Recurse -File -ErrorAction SilentlyContinue)
"FastEdit local data files including preferences and session records: $($remaining.Count)"
$report = $result.Path
$t = $result.Text
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$t
$t | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY
# Notices can be read without downloading anything.
$i = 0
foreach ($part in ($t -split "(?m)^== ")) {
    $i++
    "::notice title=bench $i::" + ($part.Trim() -replace '%', '%25' -replace "`r?`n", '%0A')
}
if ($result.Failure) { throw $result.Failure }
# What this computer could not measure is said out loud: neither passed nor missed.
if ($t -cmatch '(?m)^未量測：([1-9]\d*) 項\r?\n((?:    .*\r?\n)+)') {
    "::warning::未量測 $($Matches[1]) 項：$((($Matches[2] -split "\r?\n") | ForEach-Object Trim | Where-Object { $_ }) -join '、')"
}
# Publish the report first, including any missed targets. The count is the final line.
if ($t -cnotmatch '(?m)^未達標或未完成的項目：0\r?\n\z' -or
    [regex]::Matches($t, '(?m)^未達標或未完成的項目：').Count -ne 1) {
    throw 'bench: targets were missed or the final count is missing or invalid'
}
Opens $bench 'after-bench' $report
