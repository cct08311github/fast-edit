#requires -Version 7
# This job installs an editor, drives a desktop and publishes its synthetic output.
function Assert-BenchRunner(
    [bool]$Windows, [bool]$Process64, [string]$Actions, [string]$RunnerOS,
    [string]$Isolated, [string]$Runner, [string]$Environment
) {
    if (-not $Windows -or -not $Process64 -or $Actions -cne 'true' -or $RunnerOS -cne 'Windows' -or
        $Isolated -cne '1' -or $Runner -cne 'github-hosted' -or ($Environment -and $Environment -cne 'github-hosted')) {
        throw 'Bench requires the isolated Windows CI step on a GitHub-hosted runner.'
    }
}

function Wait-BenchWindow($Process, [string]$Name, [int]$TimeoutMs, [scriptblock]$Ready,
                          $Clock = [Diagnostics.Stopwatch]::StartNew()) {
    while ($true) {
        $Process.Refresh()
        if ($Process.HasExited) { throw "$Name : exited before opening (exit code $($Process.ExitCode))" }
        $handle = $Process.MainWindowHandle
        if ($handle -ne [IntPtr]::Zero -and (& $Ready $handle $Process.MainWindowTitle) -and
            $Clock.ElapsedMilliseconds -le $TimeoutMs) {
            return $handle
        }
        $left = $TimeoutMs - $Clock.ElapsedMilliseconds
        if ($left -le 0) { throw "$Name : did not open within $TimeoutMs ms" }
        if ($Process.WaitForExit([Math]::Min(100, [int]$left))) {
            throw "$Name : exited before opening (exit code $($Process.ExitCode))"
        }
    }
}

function Assert-BenchExit($Process, [string]$Name, [int]$TimeoutMs) {
    if (-not $Process.WaitForExit($TimeoutMs)) { throw "$Name : did not close within $TimeoutMs ms" }
    if ($Process.ExitCode -ne 0) { throw "$Name : exit code $($Process.ExitCode)" }
}

function Close-BenchWindow($Process, [string]$Name, [IntPtr]$Handle) {
    $Process.Refresh()
    if ($Process.HasExited) { throw "$Name : exited before close request (exit code $($Process.ExitCode))" }
    if ($Handle -eq [IntPtr]::Zero -or $Process.MainWindowHandle -ne $Handle) { throw "$Name : window changed" }
    if (-not $Process.CloseMainWindow()) { throw "$Name : close request failed" }
    Assert-BenchExit $Process $Name 5000
}

function Get-TestTimeLeft($Clock, [int]$Limit) {
    $left = $Limit - $Clock.ElapsedMilliseconds
    if ($left -le 0) { throw 'timeout' }
    return [int]$left
}

function Wait-TestStream([Threading.Tasks.Task]$Task, $Clock, [int]$Limit) {
    if (-not $Task.Wait((Get-TestTimeLeft $Clock $Limit)) -or $Clock.ElapsedMilliseconds -ge $Limit) {
        throw 'timeout'
    }
}

function Get-TestShareDrive([string[]]$Logical, [string[]]$Mapped) {
    # Remembered mappings can be offline. Do not probe or reconnect them.
    $occupied = @($Logical + $Mapped | Where-Object { $_ } | ForEach-Object { $_.TrimEnd('\') })
    foreach ($candidate in 'Z:', 'Y:', 'X:', 'W:', 'V:') {
        if ($occupied -notcontains $candidate) { return $candidate }
    }
    throw 'no free drive letter'
}

function Get-SuiteTests([string[]]$Required, [string[]]$Listed) {
    if (-not $Required.Count) { throw 'no required tests' }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($line in $Listed) {
        if ($line -cmatch '^(\S+): test$') {
            if (-not $seen.Add($Matches[1])) { throw "duplicate test: $($Matches[1])" }
            $Matches[1]
        }
    }
    $mustRun = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($name in $Required) {
        if (-not $mustRun.Add($name)) { throw "duplicate required test: $name" }
        if (-not $seen.Contains($name)) { throw "missing test: $name" }
    }
}

# Match a module prefix or an exact test, never an accidental substring.
function Get-BenchTests([string[]]$Filters, [string[]]$Listed) {
    if (-not $Filters.Count) { throw 'no benchmark filters' }
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $names = @(foreach ($line in $Listed) {
        if ($line -cmatch '^(\S+): test$') { $Matches[1] }
    })
    foreach ($filter in $Filters) {
        $selected = @($names | Where-Object {
            if ($filter.EndsWith('::')) { $_.StartsWith($filter, [StringComparison]::Ordinal) }
            else { $_ -ceq $filter }
        })
        if (-not $selected.Count) { throw "no test matches $filter" }
        foreach ($name in $selected) {
            if (-not $seen.Add($name)) { throw "duplicate test: $name" }
            $name
        }
    }
}

function Get-BenchSelection([string[]]$Listed) {
    $filters = @(
        'bench::', 'boot::', 'modules::', 'instance::launch::race::bench::',
        'gfx::tests::failing_to_create_the_card_target_records_the_error_before_fallback',
        'window::tests::a_benchmark_picker_does_not_nest_inside_a_dialog',
        'window::tests::missing_window_message_arguments_are_ignored'
    )
    Get-BenchTests $filters $Listed
}

function Assert-BenchRun([string[]]$Expected, [string[]]$Lines) {
    if (-not $Expected.Count) { throw 'no benchmark tests selected' }
    $pending = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($name in $Expected) {
        if (-not $pending.Add($name)) { throw "duplicate expected test: $name" }
    }
    foreach ($line in $Lines) {
        if ($line -cmatch '^test (\S+)(?: - should panic)? \.\.\. (.*)$') {
            $name = $Matches[1]
            if ($Matches[2] -cne 'ok') { throw "test did not pass: $name" }
            if (-not $pending.Remove($name)) { throw "unexpected or duplicate test result: $name" }
        }
    }
    if ($pending.Count) { throw "test did not pass: $($pending -join ', ')" }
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
