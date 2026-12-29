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

$listed = @('bench::tests::one: test', 'bench::tests::two: test', 'boot::tests::start: test', 'window::tests::name: test')
$filters = @('bench::', 'boot::', 'window::tests::name')
$required = @(Get-BenchTests $filters $listed)
if ($required.Count -ne 4) { throw 'incomplete test manifest' }
Expect-Rejection { Get-BenchTests @() $listed } 'no benchmark filters'
Expect-Rejection { Get-BenchTests @('absent::') $listed } 'no test matches'
Expect-Rejection { Get-BenchTests @('window::tests::nam') $listed } 'no test matches'
Expect-Rejection { Get-BenchTests @('boot::') @('other::boot::start: test') } 'no test matches'
Expect-Rejection { Get-BenchTests $filters @() } 'no test matches'
$passed = @($required | ForEach-Object { "test $_ ... ok" })
Assert-BenchRun $required $passed
Expect-Rejection { Assert-BenchRun $required @() } 'did not pass'
Expect-Rejection { Assert-BenchRun @() $passed } 'no benchmark tests selected'
Expect-Rejection { Assert-BenchRun $required ($passed -replace 'one \.\.\. ok$', 'one ... ignored') } 'did not pass'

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
