# Runs the built-in measurements on a build machine and shows the result in the log.
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force out | Out-Null
$dir = (Resolve-Path out).Path
$exe = (Resolve-Path exe/fastedit.exe).Path
$bench = (Resolve-Path exe/fastedit-bench.exe).Path
choco install notepadplusplus -y --no-progress | Select-Object -Last 3
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Shot($name) {
    $s = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $b = New-Object System.Drawing.Bitmap $s.Width, $s.Height
    [System.Drawing.Graphics]::FromImage($b).CopyFromScreen(0, 0, 0, 0, $b.Size)
    $b.Save("$dir/$name.png")
    # A small copy in the log, so the picture can be checked without a download.
    $small = New-Object System.Drawing.Bitmap $b, ([int]($s.Width * 0.8)), ([int]($s.Height * 0.8))
    $m = New-Object System.IO.MemoryStream
    $small.Save($m, [System.Drawing.Imaging.ImageFormat]::Jpeg)
    "picture $name " + [Convert]::ToBase64String($m.ToArray())
}
function Opens($path, $what) {
    $p = Start-Process $path "`"$PWD/README.md`"" -PassThru
    Start-Sleep 4
    $p.Refresh()
    $ok = -not $p.HasExited -and $p.MainWindowTitle -like 'README.md*'
    "$what : window title '$($p.MainWindowTitle)'"
    Shot $what
    if (-not $p.HasExited) { $p.CloseMainWindow() | Out-Null; $p.WaitForExit(5000) | Out-Null }
    if (-not $p.HasExited) { $p.Kill() }
    if (-not $ok) { throw "$what : did not open" }
}
Opens $exe 'window'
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
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint what);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref Point p);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out Point p);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(Point p);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, IntPtr extra);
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
# A window with many tabs, for looking at: long names in traditional and simplified
# Chinese, the same name in different folders, and a read-only file.
$demo = New-Item -ItemType Directory -Force tabs-demo
$made = @()
foreach ($i in 1..10) {
    $made += "$demo\$('{0:D2}' -f $i)-自造的很長繁體中文檔名用來看頁籤列如何省略中間部分-第$i版.txt"
    $made += "$demo\$('{0:D2}' -f $i)-自造的很长简体中文文件名用来看页签栏如何省略中间部分-第$i版.log"
}
foreach ($folder in 'alpha', 'beta', 'gamma') {
    New-Item -ItemType Directory -Force "$demo\$folder" | Out-Null
    foreach ($n in 'app.log', 'notes.txt', 'ＦＵＬＬ全形名稱.csv') { $made += "$demo\$folder\$n" }
}
$made += "$demo\short.sql"
foreach ($f in $made) { Set-Content -Encoding utf8 $f "line one`r`n第二行`r`n" }
Set-ItemProperty $made[-1] IsReadOnly $true
$p = Start-Process $exe (($made | ForEach-Object { "`"$_`"" }) -join ' ') -PassThru
Start-Sleep 6
$p.Refresh()
$title = $p.MainWindowTitle
"tabs : $($made.Count) files, window title '$title'"
$main = $p.MainWindowHandle
function Run($id) { [Win]::PostMessage($main, 0x111, [IntPtr]$id, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 200 }
# Two pinned tabs and five marked with a colour: the numbers are those of the command
# table, 81 up choosing a tab by its place, 100 pinning and 101 up colouring.
foreach ($i in 0, 1) { Run (81 + $i); Run 100 }
foreach ($i in 1..5) { Run (82 + $i); Run (100 + $i) }
# A tab held in the second row and taken along it, to show where it would go. The button
# goes down only over the program's own window, comes up whatever happens, and the
# pointer is put back where it was so that nothing measured later sees it.
$was = New-Object Win+Point
[Win]::GetCursorPos([ref]$was) | Out-Null
$held = $false
try {
    [Win]::SetForegroundWindow($main) | Out-Null
    $at = New-Object Win+Point
    if (-not [Win]::ClientToScreen($main, [ref]$at)) { throw 'the window has no place on the screen' }
    [Win]::SetCursorPos($at.X + 40, $at.Y + 42) | Out-Null
    Start-Sleep -Milliseconds 200
    $under = New-Object Win+Point
    $under.X = $at.X + 40
    $under.Y = $at.Y + 42
    if ([Win]::WindowFromPoint($under) -ne $main) { throw 'another window is where the button would go down' }
    [Win]::mouse_event(2, 0, 0, 0, [IntPtr]::Zero)
    $held = $true
    foreach ($x in 100, 250, 400) {
        Start-Sleep -Milliseconds 100
        if (-not [Win]::SetCursorPos($at.X + $x, $at.Y + 42)) { throw 'the pointer cannot be moved' }
    }
    Start-Sleep 1
}
catch {
    # Said out loud: a picture without the line must not pass for one with it.
    "::warning::tabs picture shows no drag: $($_.Exception.Message)"
}
finally {
    Shot 'tabs'
    if ($held) {
        # Escape gives the drag up, so letting go moves nothing.
        [Win]::PostMessage($main, 0x100, [IntPtr]0x1B, [IntPtr]::Zero) | Out-Null
        Start-Sleep -Milliseconds 200
        [Win]::mouse_event(4, 0, 0, 0, [IntPtr]::Zero)
    }
    [Win]::SetCursorPos($was.X, $was.Y) | Out-Null
}
if (-not $p.HasExited) { $p.CloseMainWindow() | Out-Null; $p.WaitForExit(5000) | Out-Null }
$closed = $p.HasExited
if (-not $closed) { $p.Kill() }
if (-not $title.EndsWith(' - FastEdit')) { throw 'tabs : did not open' }
if (-not $closed) { throw 'tabs : did not close' }
# Broken libraries beside the program must not be picked up: if one were, it could not start.
New-Item -ItemType Directory planted | Out-Null
Copy-Item $exe planted/fastedit.exe
$names = 'version', 'dwrite', 'd2d1', 'psapi', 'imm32', 'comdlg32', 'uxtheme', 'dwmapi', 'textinputframework', 'cryptbase', 'propsys', 'profapi', 'd3d11', 'dxgi', 'd3d10warp', 'windowscodecs', 'vcruntime140', 'comctl32',
    'shell32', 'ole32', 'oleaut32', 'combase', 'advapi32', 'shlwapi', 'shcore', 'sechost', 'rpcrt4', 'msctf', 'clbcatq', 'cfgmgr32', 'windows.storage'
foreach ($n in $names) {
    Set-Content "planted/$n.dll" 'not a library'
}
Opens (Resolve-Path planted/fastedit.exe).Path 'planted'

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
        if ($picture) { Shot $picture | Out-Host }
        $modules = @(Settled $p)
        $own = $p.MainModule.FileName
        # WM_CLOSE, to the dialog and then to the program.
        [Win]::PostMessage($dialog, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
        Start-Sleep 1
        [Win]::PostMessage($main, 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
        if (-not $p.WaitForExit(10000)) { throw 'planted dialog: the program did not close' }
        $modules | Where-Object { $_ -ne $own }
    } finally {
        if (-not $p.HasExited) { $p.Kill() }
    }
}
$planted = (Resolve-Path planted).Path
New-Item -ItemType Directory clean | Out-Null
Copy-Item $exe clean/fastedit.exe
$clean = (Resolve-Path clean).Path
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
$p = Start-Process $bench "--bench `"$dir`" 1" -PassThru
$done = $p.WaitForExit(900000)
Shot 'after-bench'
if (-not $done) { $p.Kill() }
Get-ChildItem "$env:LOCALAPPDATA/FastEdit" -Recurse -ErrorAction SilentlyContinue | ForEach-Object { "left behind: $($_.FullName)" }
$t = Get-Content -Raw -Encoding UTF8 (Get-Item "$dir/FastEdit-*.txt").FullName
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$t
$t | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY
# Notices can be read without downloading anything.
$i = 0
foreach ($part in ($t -split "(?m)^== ")) {
    $i++
    "::notice title=bench $i::" + ($part.Trim() -replace '%', '%25' -replace "`r?`n", '%0A')
}
if (-not $done) { exit 1 }
