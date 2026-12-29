#requires -Version 7
# Runs the program's tests with a share of this machine and a drive letter mapped to it,
# so that one file reached both ways can be tried for real. Only the current account may
# use the share. Never disconnect a drive or remove a share belonging to another run.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/bench-result.ps1"
& "$PSScriptRoot/test-bench-result.ps1"

function Invoke-FullSuite([string[]]$Command, [string[]]$Required) {
    $listed = @(cargo @Command --list --color never)
    if ($LASTEXITCODE -ne 0) { throw 'cannot list tests' }
    $expected = @(Get-SuiteTests $Required $listed)
    cargo @Command --test-threads=1 --format pretty --color never | Tee-Object -Variable completed
    if ($LASTEXITCODE -ne 0) { throw "test run failed: $LASTEXITCODE" }
    Assert-BenchRun $expected $completed
}

$letter = 'Z', 'Y', 'X', 'W', 'V' | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw 'no free drive letter' }
$drive = "${letter}:"
$share = "fastedit-test-$([Guid]::NewGuid().ToString('N'))"
$remote = "\\localhost\$share"
$shared = $false
$mapped = $false
$cleanupFailed = $false
$code = 1
New-Item -ItemType Directory -Path target -Force | Out-Null
$folder = (New-Item -ItemType Directory -Path "target/$share").FullName
try {
    New-SmbShare -Name $share -Path $folder -Temporary -FullAccess ([Security.Principal.WindowsIdentity]::GetCurrent().Name) | Out-Null
    $shared = $true
    net use $drive $remote /persistent:no | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "net use failed: $LASTEXITCODE" }
    $mapped = $true
    $env:FASTEDIT_TEST_SHARE = $remote
    $env:FASTEDIT_TEST_DRIVE = "$drive\"
    cargo test --locked --release -p fastedit -- --test-threads=1
    $code = $LASTEXITCODE
    if ($code -eq 0) {
        # Run the measurement-only regressions in a separate build. No full
        # benchmark here: the measure jobs still use one shared executable.
        $filters = @(
            'bench::', 'boot::', 'modules::', 'gfx::tests::failing_to_create_the_card_target_records_the_error_before_fallback',
            'window::tests::a_benchmark_picker_does_not_nest_inside_a_dialog', 'window::tests::missing_window_message_arguments_are_ignored'
        )
        $benchTest = @('test', '--locked', '--release', '-p', 'fastedit', '--features', 'bench', '--bin', 'fastedit', '--')
        $listed = @(cargo @benchTest --list --color never)
        if ($LASTEXITCODE -ne 0) { throw 'cannot list the benchmark tests' }
        $required = @(Get-BenchTests $filters $listed)
        cargo @benchTest @filters --test-threads=1 --format pretty --color never | Tee-Object -Variable completed
        $code = $LASTEXITCODE
        if ($code -eq 0) { Assert-BenchRun $required $completed }
    }
    if ($code -eq 0) {
        # Real windows racing for the session, and requests answered over a state
        # folder of their own. A build of its own: the hook they need is never in
        # the program that is released.
        Invoke-FullSuite @(
            'test', '--locked', '--release', '-p', 'fastedit', '--features', 'test-hooks', '--target-dir', 'target/hook-tests',
            '--test', 'session_race', '--test', 'requests', '--test', 'window_transfer', '--'
        ) @(
            'cold_status_is_independent_of_any_saved_session',
            'only_one_window_takes_the_session_and_it_waits_for_a_busy_one',
            'an_independent_window_acknowledges_only_a_current_saved_file'
        )
    }
    if ($code -eq 0) {
        # Run the pipe's own tests at exactly the shared revision Cargo
        # selected, including low-integrity and remote caller refusal.
        $metadata = cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc
        if ($LASTEXITCODE -ne 0) { throw 'cannot identify the shared protocol' }
        $protocol = @(($metadata | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'fast-protocol' })
        if ($protocol.Count -ne 1 -or $protocol[0].source -cnotmatch '^git\+https://github\.com/cct08311github/fast-common\?rev=([0-9a-f]{40})#\1$') {
            throw 'expected the pinned shared protocol'
        }
        $manifest = $protocol[0].manifest_path
        Invoke-FullSuite @(
            'test', '--locked', '--release', '--manifest-path', $manifest, '--target-dir', 'target/protocol-tests',
            '-p', 'fast-protocol', '--lib', '--'
        ) @('windows::tests::nobody_from_the_network_or_with_fewer_rights_gets_in')
    }
}
finally {
    # Try each cleanup independently and keep any original setup error or test exit code.
    if ($mapped) {
        try {
            $mapping = Get-SmbMapping -LocalPath $drive
            if (@($mapping).Count -ne 1 -or $mapping.RemotePath -ne $remote) {
                throw 'the drive no longer points to the test share'
            }
            Remove-SmbMapping -InputObject $mapping -Force
        } catch {
            $cleanupFailed = $true
            Write-Error "Drive cleanup failed: $_" -ErrorAction Continue
        }
    }
    if ($shared) {
        try {
            $current = Get-SmbShare -Name $share
            if (@($current).Count -ne 1 -or $current.Path -ne $folder) {
                throw 'the share no longer points to the test folder'
            }
            Remove-SmbShare -InputObject $current -Force
            $shared = $false
        } catch {
            $cleanupFailed = $true
            Write-Error "Share cleanup failed, keeping the test folder: $_" -ErrorAction Continue
        }
    }
    if (-not $shared) {
        try {
            # Never remove unexpected files left in the folder.
            [IO.Directory]::Delete($folder, $false)
        } catch {
            $cleanupFailed = $true
            Write-Error "Folder cleanup failed: $_" -ErrorAction Continue
        }
    }
}
if ($cleanupFailed -and $code -eq 0) { exit 1 }
exit $code
