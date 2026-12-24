# Runs the built-in measurements on a build machine and shows the result in the log.
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force out | Out-Null
$dir = (Resolve-Path out).Path
$exe = (Resolve-Path target/release/fastedit.exe).Path
choco install notepadplusplus -y --no-progress | Select-Object -Last 3
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Shot($name) {
    $s = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $b = New-Object System.Drawing.Bitmap $s.Width, $s.Height
    [System.Drawing.Graphics]::FromImage($b).CopyFromScreen(0, 0, 0, 0, $b.Size)
    $b.Save("$dir/$name.png")
}
$p = Start-Process $exe 'README.md' -PassThru
Start-Sleep 4
Shot 'window'
$p.CloseMainWindow() | Out-Null
$p.WaitForExit(5000) | Out-Null
$p = Start-Process $exe "--bench `"$dir`" 1" -PassThru
$done = $p.WaitForExit(900000)
Shot 'after-bench'
if (-not $done) { $p.Kill() }
Get-ChildItem "$env:LOCALAPPDATA/FastEdit" -Recurse -ErrorAction SilentlyContinue | ForEach-Object { "left behind: $($_.FullName)" }
$t = Get-Content -Raw -Encoding UTF8 "$dir/FastEdit-量測結果.txt"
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
