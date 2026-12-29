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
