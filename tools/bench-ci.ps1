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
# Broken libraries beside the program must not be picked up: if one were, it could not start.
New-Item -ItemType Directory planted | Out-Null
Copy-Item $exe planted/fastedit.exe
foreach ($n in 'version', 'dwrite', 'd2d1', 'psapi', 'imm32', 'comdlg32', 'uxtheme', 'dwmapi', 'textinputframework', 'cryptbase', 'propsys', 'profapi', 'd3d11', 'dxgi', 'd3d10warp', 'windowscodecs', 'vcruntime140', 'comctl32') {
    Set-Content "planted/$n.dll" 'not a library'
}
Opens (Resolve-Path planted/fastedit.exe).Path 'planted'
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
