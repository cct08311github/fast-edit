#requires -Version 7
# No desktop, installers or actual child processes. Exercise the same reporting
# path as bench-ci against a process with deterministic wait results.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/bench-result.ps1"

function Expect-Rejection([scriptblock]$action, [string]$reason) {
    try {
        & $action | Out-Null
    } catch {
        if ($_.Exception.Message -notmatch $reason) { throw }
        return
    }
    throw "expected failure matching $reason"
}

$hosted = @{
    Windows = $true
    Process64 = $true
    Actions = 'true'
    RunnerOS = 'Windows'
    Isolated = '1'
    Runner = 'github-hosted'
    Environment = 'github-hosted'
}
Assert-BenchRunner @hosted
$optional = $hosted.Clone()
$optional.Environment = ''
Assert-BenchRunner @optional
foreach ($key in 'Windows', 'Process64', 'Actions', 'RunnerOS', 'Isolated', 'Runner', 'Environment') {
    $bad = $hosted.Clone()
    $bad[$key] = if ($key -in 'Windows', 'Process64') { $false } else { 'self-hosted' }
    Expect-Rejection { Assert-BenchRunner @bad } 'isolated Windows'
    if ($key -ne 'Environment') {
        $bad.Remove($key)
        Expect-Rejection { Assert-BenchRunner @bad } 'isolated Windows'
    }
}

# A monotonic test clock advances only when the fake process is waited on.
function New-WindowFixture([int]$ReadyAt = 0, [int]$ExitsAt = -1) {
    $fixture = [PSCustomObject]@{
        Clock = [PSCustomObject]@{ ElapsedMilliseconds = 0 }
        ReadyAt = $ReadyAt
        ExitsAt = $ExitsAt
        HasExited = $false
        ExitCode = 0
        AcceptsClose = $true
        Closing = $false
        Stuck = $false
        MainWindowHandle = [IntPtr]::Zero
        MainWindowTitle = 'loading'
        Waits = @()
    }
    $fixture | Add-Member ScriptMethod Refresh {
        if ($this.Clock.ElapsedMilliseconds -ge $this.ReadyAt) {
            $this.MainWindowHandle = [IntPtr]42
            $this.MainWindowTitle = 'sample.txt - FastEdit'
        }
    }
    $fixture | Add-Member ScriptMethod CloseMainWindow {
        $this.Closing = $this.AcceptsClose
        return $this.Closing
    }
    $fixture | Add-Member ScriptMethod WaitForExit {
        param([int]$ms)
        if ($ms -le 0) { throw 'invalid wait' }
        $this.Waits += $ms
        $this.Clock.ElapsedMilliseconds += $ms
        if (($this.Closing -and -not $this.Stuck) -or
            ($this.ExitsAt -ge 0 -and $this.Clock.ElapsedMilliseconds -ge $this.ExitsAt)) {
            $this.HasExited = $true
        }
        return $this.HasExited
    }
    return $fixture
}
$ready = { param($handle, $title) $handle -eq [IntPtr]42 -and $title -ceq 'sample.txt - FastEdit' }
foreach ($deadline in 4000, 6000) {
    foreach ($delay in 0, 300, $deadline) {
        $window = New-WindowFixture $delay
        $observed = Wait-BenchWindow $window 'fixture' $deadline $ready $window.Clock
        if ($observed -ne [IntPtr]42 -or $window.Clock.ElapsedMilliseconds -ne $delay) { throw 'unexpected readiness time' }
        Close-BenchWindow $window 'fixture' $observed
        if (-not $window.Closing -or -not $window.HasExited -or $window.Waits[-1] -ne 5000) { throw 'expected clean close' }
    }
    $window = New-WindowFixture ($deadline + 1)
    Expect-Rejection { Wait-BenchWindow $window 'fixture' $deadline $ready $window.Clock } 'did not open'
    if ($window.Clock.ElapsedMilliseconds -ne $deadline) { throw 'wrong window timeout' }
    $window = New-WindowFixture 500 100
    Expect-Rejection { Wait-BenchWindow $window 'fixture' $deadline $ready $window.Clock } 'exited before'
    if ($window.Clock.ElapsedMilliseconds -ne 100) { throw 'ignored early exit' }
}
$window = New-WindowFixture
Expect-Rejection { Wait-BenchWindow $window 'fixture' 125 { $false } $window.Clock } 'did not open'
if (($window.Waits -join ',') -ne '100,25') { throw 'did not respect the remaining window timeout' }
foreach ($failure in 'exited', 'wrong handle', 'refused', 'stuck', 'code') {
    $window = New-WindowFixture
    $window.Refresh()
    $expected = [IntPtr]42
    $reason = switch ($failure) {
        'exited' { $window.HasExited = $true; 'exited before' }
        'wrong handle' { $expected = [IntPtr]41; 'changed' }
        'refused' { $window.AcceptsClose = $false; 'close request' }
        'stuck' { $window.Stuck = $true; 'did not close' }
        'code' { $window.ExitCode = 8; 'exit code 8' }
    }
    Expect-Rejection { Close-BenchWindow $window 'fixture' $expected } $reason
}
$window = New-WindowFixture
$window.Stuck = $true
Expect-Rejection { Assert-BenchExit $window 'dialog' 10000 } 'did not close'
if (($window.Waits -join ',') -ne '10000') { throw 'wrong dialog timeout' }

$listed = @('bench::tests::one: test', 'bench::tests::two: test', 'boot::tests::start: test', 'window::tests::name: test')
$filters = @('bench::', 'boot::', 'window::tests::name')
$required = @(Get-BenchTests $filters $listed)
if ($required.Count -ne 4) { throw 'incomplete test manifest' }
Expect-Rejection { Get-BenchTests @() $listed } 'no benchmark filters'
Expect-Rejection { Get-BenchTests @('absent::') $listed } 'no test matches'
Expect-Rejection { Get-BenchTests @('window::tests::nam') $listed } 'no test matches'
Expect-Rejection { Get-BenchTests @('boot::') @('other::boot::start: test') } 'no test matches'
Expect-Rejection { Get-BenchTests $filters @() } 'no test matches'
Expect-Rejection { Get-BenchTests @('bench::', 'bench::tests::one') $listed } 'duplicate test'
Expect-Rejection { Get-BenchTests $filters ($listed + $listed[0]) } 'duplicate test'
# Cargo's substring filters used to run the nested bench module by accident.
# It is required, but similarly named tests outside the chosen modules are not.
$nested = 'instance::launch::race::bench::measurements_neither_own_nor_contact_the_editor'
$chosen = @(
    'bench::tests::one', 'boot::tests::start', 'modules::tests::version', $nested,
    'gfx::tests::failing_to_create_the_card_target_records_the_error_before_fallback',
    'window::tests::a_benchmark_picker_does_not_nest_inside_a_dialog',
    'window::tests::missing_window_message_arguments_are_ignored'
)
$manifest = @(($chosen + 'other::bench::one' + ($chosen[-1] + '_extra')) | ForEach-Object { "$($_): test" })
$selected = @(Get-BenchSelection $manifest)
if ($selected.Count -ne $chosen.Count -or @($chosen | Where-Object { $selected -cnotcontains $_ }).Count) {
    throw 'wrong benchmark selection'
}
Expect-Rejection { Get-BenchSelection ($manifest -cne "$($nested): test") } 'no test matches'
$done = @($selected | ForEach-Object { "test $_ ... ok" })
Assert-BenchRun $selected $done
Expect-Rejection { Assert-BenchRun $selected ($done -cne "test $nested ... ok") } 'did not pass'
Expect-Rejection { Assert-BenchRun $selected ($done + 'test other::bench::one ... ok') } 'unexpected or duplicate'
$passed = @($required | ForEach-Object { "test $_ ... ok" })
Assert-BenchRun $required $passed
Expect-Rejection { Assert-BenchRun $required @() } 'did not pass'
Expect-Rejection { Assert-BenchRun @() $passed } 'no benchmark tests selected'
Expect-Rejection { Assert-BenchRun $required ($passed -replace 'one \.\.\. ok$', 'one ... ignored') } 'did not pass'
Expect-Rejection { Assert-BenchRun $required ($passed + $passed[0]) } 'unexpected or duplicate'
Expect-Rejection { Assert-BenchRun $required ($passed + 'test unlisted ... ok') } 'unexpected or duplicate'

# The complete suites run without filters. One sentinel per executable must
# be present, and even tests added since then must run exactly once.
$sentinels = @('first', 'second')
$suite = @('first: test', '1 test, 0 benchmarks', '', 'second: test', 'another: test', '2 tests, 0 benchmarks')
$all = @(Get-SuiteTests $sentinels $suite)
if (($all -join ',') -cne 'first,second,another') { throw 'wrong full suite' }
Expect-Rejection { Get-SuiteTests $sentinels @() } 'missing test'
Expect-Rejection { Get-SuiteTests $sentinels ($suite -replace '^first:', 'First:') } 'missing test'
Expect-Rejection { Get-SuiteTests $sentinels ($suite + 'first: test') } 'duplicate test'
Expect-Rejection { Get-SuiteTests @() $suite } 'no required tests'
$complete = @($all | ForEach-Object { "test $_ ... ok" })
Assert-BenchRun $all $complete
Assert-BenchRun $all ($complete -replace '^test second ', 'test second - should panic ')
# Same spelling in two independent executables is normal.
foreach ($exe in @('one', 'two')) {
    $names = @(Get-SuiteTests @('shared') @('shared: test', ($exe + ': test')))
    Assert-BenchRun $names @('test shared ... ok', "test $exe ... ok")
}
Expect-Rejection { Assert-BenchRun $all ($complete + 'test unlisted ... ignored') } 'did not pass'
Expect-Rejection { Assert-BenchRun $all ($complete + 'test unlisted ... FAILED') } 'did not pass'
Expect-Rejection { Assert-BenchRun @('one', 'one') @('test one ... ok', 'test one ... ok') } 'duplicate'
Expect-Rejection { Get-SuiteTests @('first', 'first') $suite } 'duplicate'
Expect-Rejection { Assert-BenchRun $all $complete[0..1] } 'did not pass'
Expect-Rejection { Assert-BenchRun $all ($complete -replace 'second \.\.\. ok$', 'second ... ignored') } 'did not pass'

$letter = Get-TestShareDrive @('C:\', 'Y:\') @('z:', 'x:', $null)
if ($letter -cne 'W:') { throw 'selected an occupied or disconnected drive' }
Expect-Rejection { Get-TestShareDrive @('Y:\', 'V:\') @('Z:', 'X:', 'W:') } 'no free drive'
if ((Get-TestShareDrive @('C:\') @()) -cne 'Z:') { throw 'unexpected spare drive' }

$timer = [PSCustomObject]@{ ElapsedMilliseconds = 91L }
if ((Get-TestTimeLeft $timer 100) -ne 9) { throw 'unexpected remaining time' }
Wait-TestStream ([Threading.Tasks.Task]::CompletedTask) $timer 100
$timer.ElapsedMilliseconds = 99L
$blocked = [Threading.Tasks.TaskCompletionSource[bool]]::new()
Expect-Rejection { Wait-TestStream $blocked.Task $timer 100 } 'timeout'
$timer.ElapsedMilliseconds = 100L
Expect-Rejection { Wait-TestStream ([Threading.Tasks.Task]::CompletedTask) $timer 100 } 'timeout'
$timer.ElapsedMilliseconds = 101L
Expect-Rejection { Get-TestTimeLeft $timer 100 } 'timeout'

$demo = @(Get-DemoTabNames 'fixture')
if ($demo.Count -ne 20 -or ($demo | Select-Object -Unique).Count -ne 20) { throw 'expected 20 demo names' }
foreach ($n in 1..10) {
    if (-not $demo[2 * $n - 2].EndsWith("第$($n)版.txt") -or -not $demo[2 * $n - 1].EndsWith("第$($n)版.log")) {
        throw 'the demo tab lost its version'
    }
}

# Fake handles, synthetic pixels. No desktop, real window or capture calls.
Assert-BenchWindow 'fixture' 1 1 $true
Expect-Rejection { Assert-BenchWindow 'fixture' 0 0 $true } 'capture'
Expect-Rejection { Assert-BenchWindow 'fixture' 1 2 $true } 'capture'
Expect-Rejection { Assert-BenchWindow 'fixture' 1 1 $false } 'capture'
$image = [PSCustomObject]@{ Width = 4; Height = 4; Different = $false }
$image | Add-Member ScriptMethod GetPixel {
    param($x, $y)
    return [int]($this.Different -and $x -eq 2 -and $y -eq 1)
}
Expect-Rejection { Assert-BenchImage 'fixture' $image } 'blank'
$image.Different = $true
Assert-BenchImage 'fixture' $image

function Test-Process([int]$code, [bool]$timeout = $false, [bool]$stuck = $false) {
    $p = [PSCustomObject]@{
        Id = 42; ExitCode = $code; HasExited = (-not $timeout)
        Killed = $false; Stuck = $stuck; Waits = @(); Disposed = $false
    }
    $p | Add-Member ScriptMethod WaitForExit {
        param([int]$ms)
        $this.Waits += $ms
        return $this.HasExited
    }
    $p | Add-Member ScriptMethod Kill {
        param([bool]$tree)
        $this.Killed = $tree
        $this.HasExited = -not $this.Stuck
    }
    $p | Add-Member ScriptMethod Dispose { $this.Disposed = $true }
    return $p
}

function Expect-Error($process, $pattern, $previous = @()) {
    try {
        Read-BenchResult $process $dir $previous | Out-Null
    } catch {
        if ($_.Exception.Message -notmatch $pattern) { throw }
        return
    }
    throw "expected failure matching $pattern"
}

$work = Join-Path $PSScriptRoot '../.work'
New-Item -ItemType Directory -Force -Path $work | Out-Null
$dir = (New-Item -ItemType Directory -Path (Join-Path $work ([guid]::NewGuid().ToString('N')))).FullName
$report = Join-Path $dir 'FastEdit-量測結果-42.txt'
try {
    $open = Test-Process 0 $true
    Finish-Process $open
    if (-not $open.Disposed -or -not $open.HasExited -or ($open.Waits -join ',') -ne '5000') {
        throw 'the screenshot process was not cleaned up'
    }
    $stuck = Test-Process 0 $true $true
    try {
        Finish-Process $stuck
        throw 'the screenshot process was still running'
    } catch {
        if ($_.Exception.Message -notmatch 'did not exit after termination' -or -not $stuck.Disposed) { throw }
    }
    Expect-Error (Test-Process 7) 'exit code 7'
    Expect-Error (Test-Process 0) 'report is missing'
    $slow = Test-Process 0 $true
    Expect-Error $slow 'timed out'
    if (-not $slow.Killed -or ($slow.Waits -join ',') -ne '900000,5000') { throw 'missing bounded cleanup' }
    Expect-Error (Test-Process 0 $true $true) 'did not exit'
    New-Item -ItemType File -Path $report -Value 'result' | Out-Null
    Expect-Error (Test-Process 0) 'already existed' @($report)
    $failed = Read-BenchResult (Test-Process 4) $dir @()
    if ($failed.Failure -notmatch 'exit code 4' -or $failed.Text -cne 'result') { throw 'lost failure or report' }
    $ok = Read-BenchResult (Test-Process 0) $dir @()
    if ($ok.Failure -or $ok.Text -cne 'result' -or $ok.Path -ne $report) { throw 'unexpected result' }
} finally {
    if (Test-Path -LiteralPath $report) { Remove-Item -LiteralPath $report }
    [IO.Directory]::Delete($dir, $false)
}
'bench: process and report checks passed'
