# Runs the program's tests with a share of this machine and a drive letter mapped to it,
# so that one file reached both ways can be tried for real. Only the current account may
# use the share, and both are removed whatever the tests do.
$ErrorActionPreference = 'Stop'
$share = 'fastedit-test'
$folder = (New-Item -ItemType Directory -Force target/test-share).FullName
$letter = 'Z', 'Y', 'X', 'W', 'V' | Where-Object { -not (Test-Path "${_}:\") } | Select-Object -First 1
if (-not $letter) { throw 'no free drive letter' }
$code = 1
try {
    New-SmbShare -Name $share -Path $folder -FullAccess ([Security.Principal.WindowsIdentity]::GetCurrent().Name) | Out-Null
    net use "${letter}:" "\\localhost\$share" /persistent:no | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "net use failed: $LASTEXITCODE" }
    $env:FASTEDIT_TEST_SHARE = "\\localhost\$share"
    $env:FASTEDIT_TEST_DRIVE = "${letter}:\"
    cargo test --locked --release -p fastedit -- --test-threads=1
    $code = $LASTEXITCODE
}
finally {
    # A failure to remove must not hide how the tests went.
    $ErrorActionPreference = 'Continue'
    net use "${letter}:" /delete /y | Out-Null
    Remove-SmbShare -Name $share -Force -ErrorAction SilentlyContinue
}
exit $code
