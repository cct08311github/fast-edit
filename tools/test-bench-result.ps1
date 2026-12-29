# No desktop, installers or actual child processes. Exercise the same reporting
# path as bench-ci against a process with deterministic wait results.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/bench-result.ps1"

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
