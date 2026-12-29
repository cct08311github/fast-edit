# Match a module prefix or an exact test, never an accidental substring.
function Get-BenchTests([string[]]$Filters, [string[]]$Listed) {
    if (-not $Filters.Count) { throw 'no benchmark filters' }
    $names = @(foreach ($line in $Listed) {
        if ($line -cmatch '^(\S+): test$') { $Matches[1] }
    })
    foreach ($filter in $Filters) {
        $selected = @($names | Where-Object {
            if ($filter.EndsWith('::')) { $_.StartsWith($filter, [StringComparison]::Ordinal) }
            else { $_ -ceq $filter }
        })
        if (-not $selected.Count) { throw "no test matches $filter" }
        $selected
    }
}

function Assert-BenchRun([string[]]$Expected, [string[]]$Lines) {
    $passed = @(foreach ($line in $Lines) {
        if ($line -cmatch '^test (\S+) \.\.\. ok$') { $Matches[1] }
    })
    if (-not $Expected.Count) { throw 'no benchmark tests selected' }
    foreach ($name in $Expected) {
        if ($passed -cnotcontains $name) { throw "benchmark test did not pass: $name" }
    }
}

function Get-DemoTabNames([string]$Folder) {
    foreach ($i in 1..10) {
        "$Folder\$('{0:D2}' -f $i)-自造的很長繁體中文檔名用來看頁籤列如何省略中間部分-第${i}版.txt"
        "$Folder\$('{0:D2}' -f $i)-自造的很长简体中文文件名用来看页签栏如何省略中间部分-第${i}版.log"
    }
}

function Assert-BenchWindow([string]$Name, [IntPtr]$Handle, [IntPtr]$Foreground, [bool]$Owned) {
    if (-not $Owned -or $Handle -eq [IntPtr]::Zero -or $Handle -ne $Foreground) {
        throw "$Name : cannot capture the intended foreground window"
    }
}

function Assert-BenchImage([string]$Name, $Bitmap) {
    # A successful PrintWindow call can still leave a GPU surface blank.
    $first = $Bitmap.GetPixel(0, 0)
    $dx = [Math]::Max(1, [int]($Bitmap.Width / 100))
    $dy = [Math]::Max(1, [int]($Bitmap.Height / 100))
    for ($y = 0; $y -lt $Bitmap.Height; $y += $dy) {
        for ($x = 0; $x -lt $Bitmap.Width; $x += $dx) {
            if ($Bitmap.GetPixel($x, $y) -ne $first) { return }
        }
    }
    throw "$Name : blank window capture"
}

# Wait before reading a report or inspecting state left by the process.
# Return a report even on failure so it can be printed before failing CI.
function Read-BenchResult($Process, [string]$Directory, [string[]]$Previous) {
    $failure = $null
    if (-not $Process.WaitForExit(900000)) {
        $failure = 'bench: process timed out after 900 seconds'
        if (-not $Process.HasExited) {
            try { $Process.Kill($true) } catch {
                if (-not $Process.HasExited) { throw "$failure, cleanup failed: $_" }
            }
        }
        if (-not $Process.WaitForExit(5000)) { throw "$failure, did not exit after termination" }
    } elseif ($Process.ExitCode -ne 0) {
        $failure = "bench: process failed with exit code $($Process.ExitCode)"
    }
    $path = Join-Path $Directory "FastEdit-量測結果-$($Process.Id).txt"
    try {
        if ($path -in $Previous) { throw 'bench: the report already existed before this run' }
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw 'bench: report is missing' }
        $text = Get-Content -LiteralPath $path -Raw -Encoding UTF8 -ErrorAction Stop
    } catch {
        if ($failure) { throw "$failure. $_" }
        throw
    }
    return [PSCustomObject]@{ Path = $path; Text = $text; Failure = $failure }
}

# Also release a screenshot process when capture or window inspection throws.
function Finish-Process($p) {
    try {
        if (-not $p.HasExited) {
            try { $p.Kill() } catch { if (-not $p.HasExited) { throw } }
            if (-not $p.WaitForExit(5000)) { throw 'test process did not exit after termination' }
        }
    } finally {
        $p.Dispose()
    }
}
