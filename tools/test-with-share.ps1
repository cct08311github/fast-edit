#requires -Version 7
# Runs the program's tests with a share of this machine and a drive letter mapped to it,
# so that one file reached both ways can be tried for real. Only the current account may
# use the share. Never disconnect a drive or remove a share belonging to another run.
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/bench-result.ps1"
& "$PSScriptRoot/test-bench-result.ps1"

function Invoke-FullSuite([string[]]$Command, [string[]]$Required) {
    # Command selects one executable. The same test name may be valid in
    # another suite, but each name in this executable must run exactly once.
    Write-Host "Checking $($Required[0]) and the rest of its suite"
    $listed = @(cargo @Command --list --color never)
    if ($LASTEXITCODE -ne 0) { throw 'cannot list tests' }
    $expected = @(Get-SuiteTests $Required $listed)
    cargo @Command --test-threads=1 --format pretty --color never | Tee-Object -Variable completed
    if ($LASTEXITCODE -ne 0) { throw "test run failed: $LASTEXITCODE" }
    Assert-BenchRun $expected $completed
}

$originalShare = $env:FASTEDIT_TEST_SHARE
$originalDrive = $env:FASTEDIT_TEST_DRIVE
$mappedPaths = @(Get-SmbMapping -ErrorAction Stop | ForEach-Object { $_.LocalPath })
$logical = @([Environment]::GetLogicalDrives()) + @(Get-PSDrive -PSProvider FileSystem -ErrorAction Stop |
    ForEach-Object { $_.Name + ':' })
$drive = Get-TestShareDrive $logical $mappedPaths
$share = "fastedit-test-$([Guid]::NewGuid().ToString('N'))"
$remote = "\\localhost\$share"
$shared = $false
$mapped = $false
$cleanupFailed = $false
$code = 1
New-Item -ItemType Directory -Path target -Force | Out-Null
$folder = (New-Item -ItemType Directory -Path "target/$share").FullName
try {
    New-SmbShare -Name $share -Path $folder -Temporary -FullAccess ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -ErrorAction Stop | Out-Null
    $shared = $true
    net use $drive $remote /persistent:no | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "net use failed: $LASTEXITCODE" }
    $mapped = $true
    $env:FASTEDIT_TEST_SHARE = $remote
    $env:FASTEDIT_TEST_DRIVE = "$drive\"
    # Do not silently omit a new Cargo test target when splitting the suites.
    $meta = cargo metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'cannot identify the editor test targets' }
    $app = @(($meta | ConvertFrom-Json).packages | Where-Object { $_.name -ceq 'fastedit' })
    if ($app.Count -ne 1) { throw 'expected a single editor package' }
    $targets = @($app[0].targets | Where-Object { $_.test } | ForEach-Object { $_.name } | Sort-Object)
    if (($targets -join ',') -cne 'fastedit,requests,session_race,window_transfer') {
        throw "review editor test targets: $($targets -join ', ')"
    }
    $base = @('test', '--locked', '--release', '-p', 'fastedit')
    Invoke-FullSuite ($base + @('--bin', 'fastedit', '--')) @(
        'files::tests::a_mapped_drive_and_its_share_are_one_file',
        'instance::network::tests::mapped_paths_use_the_same_server_as_unc',
        'instance::network::tests::system_drive_and_the_optional_ci_mapping',
        'instance::listener::tests::a_confirmed_drive_request_keeps_its_unc_path_for_later_reads',
        'instance::open::session_paths_need_direct_local_disks_or_explicit_servers'
    )
    $headless = 'reports_only_implemented_actions_and_no_window_is_needed'
    $transfer = 'an_independent_window_acknowledges_only_a_current_saved_file'
    Invoke-FullSuite ($base + @('--test', 'requests', '--')) @($headless)
    Invoke-FullSuite ($base + @('--test', 'window_transfer', '--')) @($transfer)
    $code = 0
    if ($code -eq 0) {
        # Run the measurement-only regressions in a separate build. No full
        # benchmark here: the measure jobs still use one shared executable.
        $benchTest = @('test', '--locked', '--release', '-p', 'fastedit', '--features', 'bench', '--bin', 'fastedit', '--')
        $listed = @(cargo @benchTest --list --color never)
        if ($LASTEXITCODE -ne 0) { throw 'cannot list the benchmark tests' }
        $required = @(Get-BenchSelection $listed)
        cargo @benchTest --exact @required --test-threads=1 --format pretty --color never | Tee-Object -Variable completed
        $code = $LASTEXITCODE
        if ($code -eq 0) { Assert-BenchRun $required $completed }
    }
    if ($code -eq 0) {
        # Real windows racing for the session, and requests answered over a state
        # folder of their own. A build of its own: the hook they need is never in
        # the program that is released.
        $hooks = $base + @('--features', 'test-hooks', '--target-dir', 'target/hook-tests')
        Invoke-FullSuite ($hooks + @('--test', 'session_race', '--')) @(
            'only_one_window_takes_the_session_and_it_waits_for_a_busy_one'
        )
        Invoke-FullSuite ($hooks + @('--test', 'requests', '--')) @(
            $headless, 'cold_status_is_independent_of_any_saved_session'
        )
        Invoke-FullSuite ($hooks + @('--test', 'window_transfer', '--')) @($transfer)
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
        $protocolArgs = @(
            '--locked', '--release', '--manifest-path', $manifest, '--target-dir', 'target/protocol-tests',
            '-p', 'fast-protocol'
        )
        # The library tests launch this example beside their deps directory.
        # A targeted cargo test --lib does not build it.
        cargo build @protocolArgs --example peer
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath 'target/protocol-tests/release/examples/peer.exe' -PathType Leaf)) {
            throw 'cannot build the shared protocol test peer'
        }
        Invoke-FullSuite (@('test') + $protocolArgs + @('--lib', '--')) @(
            'windows::tests::nobody_from_the_network_or_with_fewer_rights_gets_in',
            'windows::tests::a_raised_program_does_not_start_another_to_ask_it'
        )
    }
}
finally {
    # Try each cleanup independently and keep any original setup error or test exit code.
    $env:FASTEDIT_TEST_SHARE = $originalShare
    $env:FASTEDIT_TEST_DRIVE = $originalDrive
    if ($mapped) {
        try {
            $mapping = Get-SmbMapping -LocalPath $drive -ErrorAction Stop
            if (@($mapping).Count -ne 1 -or $mapping.RemotePath -ne $remote) {
                throw 'the drive no longer points to the test share'
            }
            Remove-SmbMapping -InputObject $mapping -Force -ErrorAction Stop
        } catch {
            $cleanupFailed = $true
            Write-Error "Drive cleanup failed: $_" -ErrorAction Continue
        }
    }
    if ($shared) {
        try {
            $current = Get-SmbShare -Name $share -ErrorAction Stop
            if (@($current).Count -ne 1 -or $current.Path -ne $folder) {
                throw 'the share no longer points to the test folder'
            }
            Remove-SmbShare -InputObject $current -Force -ErrorAction Stop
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
