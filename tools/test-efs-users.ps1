# Invoke with pwsh after the normal Windows tests on a disposable hosted VM.
# Never print native output, exception details, credentials or certificate data.
$ErrorActionPreference = 'Stop'
$WarningPreference = $VerbosePreference = $ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
if ($PSVersionTable.PSVersion.Major -lt 7 -or -not $IsWindows -or -not [Environment]::Is64BitProcess -or
    $env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_OS -cne 'Windows' -or
    $env:FASTEDIT_EFS_ISOLATED -cne '1' -or $env:FASTEDIT_EFS_RUNNER -cne 'github-hosted' -or
    ($env:RUNNER_ENVIRONMENT -and $env:RUNNER_ENVIRONMENT -cne 'github-hosted')) {
    [Console]::Error.WriteLine('EFS test requires the isolated Windows CI step.')
    exit 1
}

. "$PSScriptRoot/bench-result.ps1"

function Assert-LocalDirectory([string] $Path) {
    if ($Path -notmatch '^[A-Za-z]:\\') { throw 'drive' }
    for ($dir = [IO.DirectoryInfo]::new($Path); $null -ne $dir; $dir = $dir.Parent) {
        if (-not $dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'directory' }
    }
}

function New-PrivateProcess([string] $Program, [string] $Directory) {
    $info = [Diagnostics.ProcessStartInfo]::new($Program)
    $info.WorkingDirectory = $Directory
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $info.Environment.Clear()
    foreach ($key in 'SystemRoot', 'WINDIR', 'SystemDrive', 'ProgramData', 'ProgramFiles', 'ProgramFiles(x86)', 'ProgramW6432', 'ComSpec', 'PATHEXT', 'OS') {
        $value = [Environment]::GetEnvironmentVariable($key)
        if ($value) { $info.Environment[$key] = $value }
    }
    return $info
}

function New-SubjectProcess([string] $Program) {
    $info = New-PrivateProcess ([IO.Path]::Combine($system, $Program)) $system
    $info.UserName = $name
    $info.Domain = [Environment]::MachineName
    $info.Password = $password
    $info.LoadUserProfile = $true
    $info.Environment['Path'] = $system
    return $info
}

function Read-PrivateResult([Diagnostics.ProcessStartInfo] $Info, [int] $Limit) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $process = [Diagnostics.Process]::Start($Info)
    try {
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if ($Info.RedirectStandardInput) {
            # CreateProcessWithLogonW limits the command line to 1024 characters.
            # Send only our fixed program, never the sample or any variable data.
            $sent = $process.StandardInput.WriteLineAsync($probe + [Environment]::NewLine)
            Wait-TestStream $sent $clock $Limit
            $process.StandardInput.Close()
        }
        if (-not $process.WaitForExit((Get-TestTimeLeft $clock $Limit))) { throw 'timeout' }
        Wait-TestStream $stdout $clock $Limit
        Wait-TestStream $stderr $clock $Limit
        return [pscustomobject]@{ Code = $process.ExitCode; Text = $stdout.Result; Errors = $stderr.Result.Length }
    } finally {
        try {
            if (-not $process.HasExited) {
                $process.Kill($true)
                if (-not $process.WaitForExit(5000)) { throw 'cleanup timeout' }
            }
        } finally { $process.Dispose() }
    }
}

function Invoke-EditorTest([string] $Fixture) {
    $test = 'files::efs::tests::two_accounts_keep_access_after_save'
    $info = New-PrivateProcess $cargo $root
    foreach ($key in 'Path', 'USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'HOMEDRIVE', 'HOMEPATH', 'TEMP', 'TMP',
        'RUSTUP_HOME', 'CARGO_HOME', 'GITHUB_ACTIONS', 'GITHUB_WORKSPACE', 'RUNNER_OS', 'RUNNER_ENVIRONMENT',
        'FASTEDIT_EFS_ISOLATED', 'FASTEDIT_EFS_RUNNER') {
        $value = [Environment]::GetEnvironmentVariable($key)
        if ($value) { $info.Environment[$key] = $value }
    }
    $info.Environment['CARGO_NET_OFFLINE'] = 'true'
    $info.Environment['CARGO_TERM_COLOR'] = 'never'
    $options = @('test', '--locked', '--offline', '--release', '-p', 'fastedit', '--bin', 'fastedit', '--features', 'efs-ci')
    if ($Fixture) {
        $info.Environment['FASTEDIT_EFS_FIXTURE'] = $Fixture
        $options += @($test, '--', '--exact', '--test-threads=1')
    } else {
        $options += @('--no-run', '--message-format=json')
    }
    foreach ($option in $options) { $info.ArgumentList.Add($option) }

    $limit = if ($Fixture) { 90000 } else { 360000 }
    $result = Read-PrivateResult $info $limit
    if (-not $Fixture -and $result.Code -eq 0) {
        $built = foreach ($line in $result.Text.Split([char]10)) {
            if (-not $line.StartsWith('{')) { continue }
            $item = ConvertFrom-Json -InputObject $line -AsHashtable
            if ($item.reason -ceq 'compiler-artifact' -and $item.executable -and $item.profile.test -and
                $item.target.name -ceq 'fastedit' -and $item.target.kind -ccontains 'bin') { $item.executable }
        }
        if (@($built).Count -ne 1) { throw 'test program' }
        return $built
    }
    if ($result.Code -ne 0) {
        if (-not $Fixture) {
            # Compiler diagnostics can include file names and source text.
            foreach ($line in $result.Text.Split([char]10)) {
                if (-not $line.StartsWith('{')) { continue }
                $item = ConvertFrom-Json -InputObject $line -AsHashtable
                if ($item.reason -ne 'compiler-message' -or $item.message.level -ne 'error') { continue }
                if ($item.message.code -and $item.message.code.code -cmatch '^E[0-9]{4}$') {
                    $number = 0
                    foreach ($span in $item.message.spans) {
                        if ($span.is_primary) { $number = [int]$span.line_start; break }
                    }
                    [Console]::Error.WriteLine("Rust error $($item.message.code.code) at line $number")
                }
            }
        }
        throw 'cargo'
    }
    if ($Fixture -and ($result.Text -cnotmatch ('(?m)^test ' + [regex]::Escape($test) + ' \.\.\. ok\r?$') -or
        $result.Text -cnotmatch '(?m)^test result: ok\. 1 passed; 0 failed; 0 ignored;')) { throw 'not executed' }
}

# Each phase runs in a fresh logon to the temporary account. The probe
# receives only the allowlisted environment and a fixed command line.
$probe = @'
$ErrorActionPreference = 'Stop'
try {
    $step = 11
    if (-not [Console]::IsInputRedirected -or -not [Console]::IsOutputRedirected) { exit $step }
    $who = [Security.Principal.WindowsIdentity]::GetCurrent()
    if ($who.User.Value -cne $env:FASTEDIT_EFS_SUBJECT) { exit $step }
    foreach ($group in $who.Groups) {
        if ($group.Value -ceq 'S-1-5-32-544') { exit $step }
    }
    $sample = $env:FASTEDIT_EFS_SAMPLE
    $phase = $env:FASTEDIT_EFS_PHASE
    $step = 12
    $homeDir = [Environment]::GetFolderPath([System.Environment+SpecialFolder]::UserProfile)
    if (-not $homeDir -or $homeDir -ne $env:USERPROFILE) { exit $step }
    $step = 13
    $flags = [IO.File]::GetAttributes($sample)
    if (($flags -band [IO.FileAttributes]::ReparsePoint) -or -not ($flags -band [IO.FileAttributes]::Encrypted)) { exit $step }
    if ($phase -ceq 'setup') {
        $step = 14
        $seed = [IO.Path]::Combine($homeDir, 'witness.txt')
        $handle = [IO.File]::Open($seed, [IO.FileMode]::CreateNew)
        try { $handle.WriteByte(1) } finally { $handle.Dispose() }
        try {
            $step = 15
            [IO.File]::Encrypt($seed)
            if (-not ([IO.File]::GetAttributes($seed) -band [IO.FileAttributes]::Encrypted)) { exit $step }
            $step = 16
            $store = [Security.Cryptography.X509Certificates.X509Store]::new('My', 'CurrentUser')
            try {
                $store.Open('ReadOnly, OpenExistingOnly')
                $certs = @($store.Certificates.Find('FindByApplicationPolicy', '1.3.6.1.4.1.311.10.3.4', $false) |
                    Where-Object { $_.HasPrivateKey })
                if ($certs.Count -ne 1) { exit $step }
                $public = [Convert]::ToBase64String($certs[0].RawData)
            } finally { $store.Dispose() }
        } finally { [IO.File]::Delete($seed) }
        $step = 17
        # The DACL already permits reading. Only the EFS grant is missing.
        try { $null = [IO.File]::ReadAllBytes($sample); exit $step }
        catch {
            $errorCode = $_.Exception.GetBaseException().HResult -band 65535
            if ($errorCode -notin 5, 6001) { exit $step }
        }
        [Console]::Out.WriteLine($public)
    } elseif ($phase -cin 'before', 'after', 'second') {
        $step = 18
        $bytes = [IO.File]::ReadAllBytes($sample)
        if ([BitConverter]::ToString($bytes) -cne [BitConverter]::ToString([Text.Encoding]::ASCII.GetBytes($phase))) { exit $step }
        [Console]::Out.WriteLine('ok')
    } else { exit $step }
    exit 0
} catch { exit $step }
'@

function Read-Probe([string] $Phase) {
    $start.Environment['FASTEDIT_EFS_PHASE'] = $Phase
    $result = Read-PrivateResult $start 45000
    if ($result.Code -ne 0 -or $result.Errors -ne 0 -or -not $result.Text) {
        [Console]::Error.WriteLine("EFS probe exit $($result.Code), stderr length $($result.Errors).")
        throw 'probe'
    }
    return $result.Text.Trim()
}

function Assert-Readers([string] $Expected) {
    $flags = [IO.File]::GetAttributes($sample)
    if (($flags -band [IO.FileAttributes]::ReparsePoint) -or -not ($flags -band [IO.FileAttributes]::Encrypted)) { throw 'flags' }
    $bytes = [IO.File]::ReadAllBytes($sample)
    if ([BitConverter]::ToString($bytes) -cne [BitConverter]::ToString([Text.Encoding]::ASCII.GetBytes($Expected))) { throw 'content' }
    if ((Read-Probe $Expected) -cne 'ok') { throw 'reader' }
}

$stage = 'preflight'
$passed = $false
$clean = $true
$madeDirectory = $madeFile = $madeProfile = $madeProgram = $false
$account = $sid = $password = $null
try {
    $self = [Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not [Security.Principal.WindowsPrincipal]::new($self).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'rights'
    }
    $root = [IO.Directory]::GetParent($PSScriptRoot).FullName
    if (-not $env:GITHUB_WORKSPACE -or [IO.Path]::GetFullPath($env:GITHUB_WORKSPACE) -ne $root -or
        (Get-Location).ProviderPath -ne $root -or $env:FASTEDIT_EFS_FIXTURE) { throw 'workspace' }
    $target = [IO.Path]::Combine($root, 'target')
    if ($target -notmatch '^[A-Za-z]:\\') { throw 'drive' }
    $disk = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($target))
    if ($disk.DriveType -ne [IO.DriveType]::Fixed -or $disk.DriveFormat -ne 'NTFS') { throw 'volume' }
    Assert-LocalDirectory $target

    # Use the runner's already provisioned EFS identity. Do not replace it
    # or remove any runner key as part of the second user's cleanup.
    $store = [Security.Cryptography.X509Certificates.X509Store]::new('My', 'CurrentUser')
    try {
        $store.Open('ReadOnly, OpenExistingOnly')
        $ready = $false
        foreach ($cert in $store.Certificates) {
            $usage = $cert.Extensions['2.5.29.37']
            if ($usage -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] -and
                $cert.HasPrivateKey -and $cert.NotBefore -le [DateTime]::Now -and $cert.NotAfter -gt [DateTime]::Now) {
                foreach ($purpose in $usage.EnhancedKeyUsages) {
                    if ($purpose.Value -ceq '1.3.6.1.4.1.311.10.3.4') { $ready = $true; break }
                }
            }
            if ($ready) { break }
        }
        if (-not $ready) { throw 'no runner EFS identity' }
    } finally { $store.Dispose() }

    $stage = 'prebuild'
    $cargo = (Get-Command cargo.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
    $testProgram = Invoke-EditorTest ''

    $stage = 'native setup'
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public static class EfsFixture {
    [DllImport("userenv.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    static extern bool DeleteProfileW(string sid, string path, string computer);

    public static bool DeleteOwnedProfile(string sid, string path) {
        return DeleteProfileW(sid, path, null);
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Blob { public uint Encoding, Length; public IntPtr Data; }
    [StructLayout(LayoutKind.Sequential)]
    struct Certificate { public uint Length; public IntPtr Sid, Blob; }
    [StructLayout(LayoutKind.Sequential)]
    struct Certificates { public uint Count; public IntPtr Users; }

    [DllImport("advapi32.dll", CharSet=CharSet.Unicode, ExactSpelling=true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    static extern uint AddUsersToEncryptedFile(string file, ref Certificates users);

    // Keep the certificate, SID and pointer array pinned only for this call.
    public static uint Grant(string path, byte[] sid, byte[] der) {
        var held = new List<GCHandle>(5);
        IntPtr Pin(object value) {
            var handle = GCHandle.Alloc(value, GCHandleType.Pinned);
            held.Add(handle);
            return handle.AddrOfPinnedObject();
        }
        try {
            var blob = new Blob { Encoding = 1, Length = (uint)der.Length, Data = Pin(der) };
            var cert = new Certificate {
                Length = (uint)Marshal.SizeOf<Certificate>(), Sid = Pin(sid), Blob = Pin(blob)
            };
            var list = new Certificates { Count = 1, Users = Pin(new[] { Pin(cert) }) };
            return AddUsersToEncryptedFile(path, ref list);
        } finally {
            foreach (var handle in held) handle.Free();
        }
    }
}
'@

    $stage = 'temporary account'
    $password = [Security.SecureString]::new()
    $sets = @('ABCDEFGHJKLMNPQRSTUVWXYZ', 'abcdefghijkmnopqrstuvwxyz', '23456789', '!#%+-=_?')
    $sets += @(($sets -join '')) * 36
    foreach ($set in $sets) {
        $index = [Security.Cryptography.RandomNumberGenerator]::GetInt32($set.Length)
        $password.AppendChar($set[$index])
    }
    $password.MakeReadOnly()
    $name = 'fe' + [Guid]::NewGuid().ToString('N').Substring(0, 16)
    $account = New-LocalUser -Name $name -Password $password -AccountExpires ([DateTime]::Now.AddMinutes(10))
    if (-not $account.SID -or $account.SID -eq $self.User -or $account.Name -cne $name) { throw 'identity' }
    $sid = $account.SID
    $users = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-545')
    if (-not (Get-LocalGroupMember -SID $users | Where-Object { $_.SID -eq $sid })) {
        Add-LocalGroupMember -SID $users -Member $account
    }

    # A first sign-in lets Windows create and load the account's own profile.
    # Only touch a previously absent profile registered to our new SID.
    $stage = 'first logon'
    $system = [Environment]::SystemDirectory
    $key = 'HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\' + $sid.Value
    if ([Microsoft.Win32.Registry]::GetValue($key, 'ProfileImagePath', $null)) { throw 'existing profile' }
    $first = New-SubjectProcess 'cmd.exe'
    foreach ($arg in '/d', '/q', '/c', 'exit', '0') { $first.ArgumentList.Add($arg) }
    try {
        $signIn = Read-PrivateResult $first 45000
    } finally {
        $profilePath = [Microsoft.Win32.Registry]::GetValue($key, 'ProfileImagePath', $null)
        $madeProfile = [bool]$profilePath
    }
    if ($signIn.Code -ne 0 -or $signIn.Errors -ne 0 -or -not $madeProfile) { throw 'logon' }
    Assert-LocalDirectory $profilePath
    if ([IO.Path]::GetFileName($profilePath) -ne $name) { throw 'profile' }

    $stage = 'fixture'
    $directory = [IO.Path]::Combine($target, ('efs-' + [Guid]::NewGuid().ToString('N')))
    $folder = New-Item -ItemType Directory -Path $directory
    $madeDirectory = $true
    Assert-LocalDirectory $directory
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($owner in $self.User, [Security.Principal.SecurityIdentifier]::new('S-1-5-18')) {
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $owner, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow'))
    }
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, 'ReadAndExecute', 'Allow'))
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, 'Read', 'ObjectInherit', 'InheritOnly', 'Allow'))
    [IO.FileSystemAclExtensions]::SetAccessControl($folder, $acl)
    $sample = [IO.Path]::Combine($directory, 'sample.txt')
    $file = [IO.File]::Open($sample, [IO.FileMode]::CreateNew)
    $madeFile = $true
    try {
        $bytes = [Text.Encoding]::ASCII.GetBytes('before')
        $file.Write($bytes, 0, $bytes.Length)
    } finally { $file.Dispose() }
    [IO.File]::Encrypt($sample)

    $stage = 'second identity'
    $start = New-SubjectProcess 'WindowsPowerShell\v1.0\powershell.exe'
    $start.RedirectStandardInput = $true
    $start.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
    $start.Environment['USERPROFILE'] = $profilePath
    $start.Environment['APPDATA'] = [IO.Path]::Combine($profilePath, 'AppData', 'Roaming')
    $start.Environment['LOCALAPPDATA'] = [IO.Path]::Combine($profilePath, 'AppData', 'Local')
    $start.Environment['TEMP'] = $start.Environment['TMP'] = [IO.Path]::Combine($profilePath, 'AppData', 'Local', 'Temp')
    $start.Environment['FASTEDIT_EFS_SUBJECT'] = $sid.Value
    $start.Environment['FASTEDIT_EFS_SAMPLE'] = $sample
    foreach ($arg in '-NoLogo', '-NoProfile', '-NonInteractive', '-Command', '-') { $start.ArgumentList.Add($arg) }
    $public = Read-Probe 'setup'
    if ($public.Length -gt 65536) { throw 'certificate' }
    $der = [Convert]::FromBase64String($public)
    $sidBytes = [byte[]]::new($sid.BinaryLength)
    $sid.GetBinaryForm($sidBytes, 0)
    $stage = 'EFS grant'
    try {
        $result = [EfsFixture]::Grant($sample, $sidBytes, $der)
        if ($result -ne 0) {
            [Console]::Error.WriteLine("EFS grant status $result.")
            throw 'grant'
        }
    } finally {
        [Array]::Clear($der, 0, $der.Length)
        $public = $null
    }
    $stage = 'read before'
    Assert-Readers 'before'
    $stage = 'editor save'
    Invoke-EditorTest $sample
    $stage = 'read after'
    Assert-Readers 'after'

    # The second user, who does not own the file, saves it too. That needs
    # the right to change it and to replace it in its folder.
    $stage = 'second user rights'
    $program = [IO.Path]::Combine($directory, 'editor-test.exe')
    # Set first, so that a copy that fails halfway is removed too.
    $madeProgram = $true
    [IO.File]::Copy($testProgram, $program)
    foreach ($item in @(@($program, 'ReadAndExecute'), @($sample, 'Modify'), @($directory, 'Modify'))) {
        $rule = [Security.AccessControl.FileSystemAccessRule]::new($sid, $item[1], 'Allow')
        $acl = Get-Acl -LiteralPath $item[0]
        $acl.AddAccessRule($rule)
        Set-Acl -LiteralPath $item[0] -AclObject $acl
    }
    if ((Get-Acl -LiteralPath $sample).GetOwner([Security.Principal.SecurityIdentifier]) -eq $sid) { throw 'owner' }

    $stage = 'second user save'
    $test = 'files::efs::tests::second_account_saves_after_consent'
    $second = New-SubjectProcess $program
    $second.Environment['USERPROFILE'] = $profilePath
    $second.Environment['APPDATA'] = [IO.Path]::Combine($profilePath, 'AppData', 'Roaming')
    $second.Environment['LOCALAPPDATA'] = [IO.Path]::Combine($profilePath, 'AppData', 'Local')
    $second.Environment['TEMP'] = $second.Environment['TMP'] = [IO.Path]::Combine($profilePath, 'AppData', 'Local', 'Temp')
    $second.Environment['FASTEDIT_EFS_ISOLATED'] = '1'
    $second.Environment['FASTEDIT_EFS_SECOND'] = $sample
    foreach ($arg in $test, '--exact', '--test-threads=1') { $second.ArgumentList.Add($arg) }
    $result = Read-PrivateResult $second 90000
    if ($result.Code -ne 0 -or $result.Text -cnotmatch ('(?m)^test ' + [regex]::Escape($test) + ' \.\.\. ok\r?$')) {
        throw 'second save'
    }
    if ((Get-Acl -LiteralPath $sample).GetOwner([Security.Principal.SecurityIdentifier]) -ne $sid) { throw 'owner' }
    $stage = 'read after second save'
    Assert-Readers 'second'
    $passed = $true
} catch {
    $number = $_.InvocationInfo.ScriptLineNumber
    $code = $_.Exception.GetBaseException().HResult -band 65535
    [Console]::Error.WriteLine("EFS test failed during $stage (line $number, code $code).")
} finally {
    if ($password) {
        try { $password.Dispose() } catch { $clean = $false }
    }
    if ($account -and -not $sid) { $clean = $false }
    if ($sid) {
        try { Disable-LocalUser -SID $sid } catch { $clean = $false }
    }
    if ($madeFile) {
        try {
            Assert-LocalDirectory $directory
            if ([IO.File]::GetAttributes($sample) -band [IO.FileAttributes]::ReparsePoint) { throw 'link' }
            [IO.File]::Delete($sample)
        } catch { $clean = $false }
    }
    if ($madeProgram) {
        try { Assert-LocalDirectory $directory; [IO.File]::Delete($program) } catch { $clean = $false }
    }
    if ($madeDirectory) {
        try { Assert-LocalDirectory $directory; [IO.Directory]::Delete($directory, $false) } catch { $clean = $false }
    }
    if ($madeProfile) {
        try {
            if ([IO.Path]::GetFileName($profilePath) -ne $name) { throw 'profile' }
            for ($retry = 0; $retry -lt 40; $retry++) {
                Assert-LocalDirectory $profilePath
                if ([Microsoft.Win32.Registry]::GetValue($key, 'ProfileImagePath', '') -ne $profilePath) { throw 'owner' }
                if ([EfsFixture]::DeleteOwnedProfile($sid.Value, $profilePath)) { break }
                Start-Sleep -Milliseconds 250
            }
            if ($retry -eq 40 -or [IO.Directory]::Exists($profilePath) -or
                [Microsoft.Win32.Registry]::GetValue($key, 'ProfileImagePath', $null)) { throw 'profile' }
        } catch { $clean = $false }
    }
    if ($sid) {
        try {
            Remove-LocalUser -SID $sid -Confirm:$false
            try {
                if (Get-LocalUser -SID $sid) { $clean = $false }
            } catch {
                if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { $clean = $false }
            }
        } catch { $clean = $false }
    }
}
if (-not $clean) { [Console]::Error.WriteLine('EFS fixture cleanup failed.'); exit 1 }
if (-not $passed) { exit 1 }
[Console]::WriteLine('EFS test passed. Both users read the encrypted file before and after each of them saved it. Cleanup succeeded.')
exit 0
