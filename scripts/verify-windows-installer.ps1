# CI-only: this edits the user PATH of the account that runs it, then puts it back.
# The README runs install.ps1 under Windows PowerShell; rust.yml also runs this under PowerShell 7.
param([Parameter(Mandatory)][string] $Archive)
$ErrorActionPreference = 'Stop'

$installer = Join-Path $PSScriptRoot '..\install.ps1'
$install = Join-Path $env:RUNNER_TEMP ("Everett PATH check's " + [guid]::NewGuid())
$exe = Join-Path $install 'everett.exe'

function Invoke-Installer([switch] $AddToPath) {
    & $installer -Archive $Archive -InstallDir $install -AddToPath:$AddToPath
}

$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
function Get-UserPath { [string] $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames') }
function Test-HasPath { $key.GetValueNames() -contains 'Path' }
function Set-UserPath($Value, $Kind) {
    if ($null -eq $Value) { $key.DeleteValue('Path', $false) } else { $key.SetValue('Path', $Value, $Kind) }
}

# Paste each printed line on its own, in one session, and stop on the first failing line.
function Invoke-PastedLines([string[]] $Lines) {
    foreach ($pasted in $Lines) {
        $global:Error.Clear()
        Invoke-Expression $pasted
        if (!$? -or $global:Error.Count) { throw "Pasted line failed: $pasted" }
    }
}

function Get-PrintedBlock($Output, [string] $Heading) {
    $start = [array]::IndexOf($Output, $Heading)
    if ($start -lt 0) { throw "Missing '$Heading' in: $Output" }
    $lines = @()
    for ($i = $start + 1; $i -lt $Output.Count -and $Output[$i].StartsWith('  '); $i++) { $lines += $Output[$i].Substring(2) }
    if (!$lines) { throw "No commands under '$Heading'" }
    return , $lines
}

# Opens $Path from another process without delete sharing, as an antivirus scan does, for $Milliseconds.
function Start-FileHold([string] $Path, [int] $Milliseconds) {
    $ready = Join-Path $env:RUNNER_TEMP ('everett-hold-' + [guid]::NewGuid())
    $script = "`$h = [System.IO.File]::Open(`$env:EVERETT_CI_HOLD, 'Open', 'Read', 'Read'); [System.IO.File]::WriteAllText(`$env:EVERETT_CI_HOLD_READY, ''); Start-Sleep -Milliseconds $Milliseconds; `$h.Dispose()"
    $env:EVERETT_CI_HOLD = $Path
    $env:EVERETT_CI_HOLD_READY = $ready
    try {
        $encoded = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($script))
        $holder = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded -PassThru -WindowStyle Hidden
    } finally {
        Remove-Item Env:EVERETT_CI_HOLD, Env:EVERETT_CI_HOLD_READY
    }
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path -LiteralPath $ready)) {
        if ($holder.HasExited -or $clock.ElapsedMilliseconds -gt 30000) { throw "Could not hold $Path open" }
        Start-Sleep -Milliseconds 50
    }
    Remove-Item -LiteralPath $ready
    return $holder
}

function Get-StagedFiles { @(Get-ChildItem -LiteralPath $install -Force -Filter '.everett-*.exe') }

$existed = Test-HasPath
$original = Get-UserPath
$originalKind = if ($existed) { $key.GetValueKind('Path') } else { 'ExpandString' }
$refreshExisted = $key.GetValueNames() -contains 'EVERETT_PATH_REFRESH'
$refreshOriginal = [string] $key.GetValue('EVERETT_PATH_REFRESH', '', 'DoNotExpandEnvironmentNames')
$refreshOriginalKind = if ($refreshExisted) { $key.GetValueKind('EVERETT_PATH_REFRESH') } else { 'String' }
$key.SetValue('EVERETT_PATH_REFRESH', 'keep me', 'String')

try {
    # Without -AddToPath nothing is saved, and the printed line works for this window.
    $before = $original.TrimEnd(';') + ';%USERPROFILE%\everett-ci-marker'
    Set-UserPath $before 'ExpandString'
    $plain = Invoke-Installer
    if ((Get-UserPath) -cne $before) { throw 'The installer changed PATH without -AddToPath' }
    $line = @($plain | Where-Object { $_ -like '  $env:PATH*' })
    if ($line.Count -ne 1) { throw "Expected one PATH command: $plain" }
    $processPath = $env:PATH
    try {
        Invoke-PastedLines @($line[0].Substring(2))
        $found = (Get-Command everett.exe -CommandType Application | Select-Object -First 1).Source
        if ($found -ne $exe) { throw "The printed PATH command resolves $found" }
    } finally {
        $env:PATH = $processPath
    }

    # An upgrade waits out a short hold on the installed executable instead of failing.
    # The installer takes about a second and a half, so finishing well before the hold ends means it did not wait.
    $holder = Start-FileHold $exe 6000
    try {
        $null = Invoke-Installer
        if (!$holder.WaitForExit(1000)) { throw 'The upgrade finished while everett.exe was held open, so the hold did not block it' }
    } finally {
        if (!$holder.HasExited) { Stop-Process -Id $holder.Id -Force }
        $holder.WaitForExit()
    }
    if (Get-StagedFiles) { throw 'The upgrade left a staged executable behind' }
    Write-Output 'Upgrade waited for a short hold on everett.exe.'

    # A hold that outlasts the wait fails clearly and keeps the installed executable.
    $installed = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    [System.IO.File]::SetLastWriteTimeUtc($exe, [datetime]::new(2001, 1, 1, 0, 0, 0, [System.DateTimeKind]::Utc))
    $holder = Start-FileHold $exe 120000
    $failure = $null
    try {
        try { $null = Invoke-Installer } catch { $failure = $_ }
    } finally {
        if (!$holder.HasExited) { Stop-Process -Id $holder.Id -Force }
        $holder.WaitForExit()
    }
    if (!$failure) { throw 'The upgrade succeeded while everett.exe stayed in use' }
    if ("$failure" -notmatch 'still in use by another process') { throw "Unexpected upgrade failure: $failure" }
    if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $installed) { throw 'A failed upgrade changed everett.exe' }
    if ([System.IO.File]::GetLastWriteTimeUtc($exe).Year -ne 2001) { throw 'A failed upgrade replaced everett.exe' }
    if (Get-StagedFiles) { throw 'A failed upgrade left a staged executable behind' }
    Write-Output 'Upgrade reported an executable that stayed in use.'

    # Each start state must come back exactly: value, separators, %VARIABLE% text, type, or absence.
    $cases = @(
        @{ Name = 'variable entry'; Value = $before; Kind = 'ExpandString'; Expect = "$before;$install" },
        @{ Name = 'trailing separators'; Value = 'C:\everett-ci-a;;'; Kind = 'String'; Expect = "C:\everett-ci-a;;$install" },
        @{ Name = 'missing value'; Value = $null; Kind = $null; Expect = $install },
        # Edited after install: rollback removes only the install folder and keeps everything else as written.
        @{ Name = 'edited after install'; Value = 'C:\everett-ci-a;;'; Kind = 'String'; Expect = "C:\everett-ci-a;;$install"
           Edit = "C:\everett-ci-b;$install;C:\everett-ci-c"; Undone = 'C:\everett-ci-b;C:\everett-ci-c' },
        @{ Name = 'folder text inside another entry'; Value = 'C:\everett-ci-a;;'; Kind = 'String'; Expect = "C:\everett-ci-a;;$install"
           Edit = "C:\everett-ci-b$install"; Undone = "C:\everett-ci-b$install" },
        @{ Name = 'value type changed after install'; Value = 'C:\everett-ci-a'; Kind = 'String'; Expect = "C:\everett-ci-a;$install"
           Edit = "C:\everett-ci-a;$install"; EditKind = 'ExpandString'; Undone = 'C:\everett-ci-a' },
        @{ Name = 'already removed by hand'; Value = $null; Kind = $null; Expect = $install; Edit = $null; Undone = $null }
    )
    foreach ($case in $cases) {
        Set-UserPath $case.Value $case.Kind
        $initialValueNames = @($key.GetValueNames())
        $added = Invoke-Installer -AddToPath
        $once = Get-UserPath
        if ($once -cne $case.Expect) { throw "$($case.Name): unexpected user PATH: $once" }
        $kind = if ($case.Kind) { $case.Kind } else { 'ExpandString' }
        if ($key.GetValueKind('Path') -ne $kind) { throw "$($case.Name): the PATH value type changed" }
        $again = Invoke-Installer -AddToPath
        if ((Get-UserPath) -cne $once) { throw "$($case.Name): a second -AddToPath changed PATH" }
        if (!($again -match 'already on your user PATH')) { throw "$($case.Name): expected a no-change notice: $again" }

        $setup = [array]::IndexOf($added, '  everett setup doctor')
        $undoAt = [array]::IndexOf($added, 'To undo the PATH change later, run these lines in PowerShell:')
        if ($setup -lt 0 -or $undoAt -lt $setup) { throw "$($case.Name): rollback is not after setup: $added" }
        $expectValue = $case.Value
        $expectKind = $case.Kind
        if ($case.ContainsKey('Edit')) {
            $editKind = if ($case.EditKind) { $case.EditKind } else { $kind }
            Set-UserPath $case.Edit $editKind
            $expectValue = $case.Undone
            $expectKind = $editKind
        }
        Invoke-PastedLines (Get-PrintedBlock $added 'To undo the PATH change later, run these lines in PowerShell:')

        if ($null -eq $expectValue) {
            if (Test-HasPath) { throw "$($case.Name): rollback left a Path value: '$(Get-UserPath)'" }
        } else {
            if ((Get-UserPath) -cne $expectValue) { throw "$($case.Name): rollback left: $(Get-UserPath)" }
            if ($key.GetValueKind('Path') -ne $expectKind) { throw "$($case.Name): rollback changed the value type" }
        }
        if ([string] $key.GetValue('EVERETT_PATH_REFRESH', '', 'DoNotExpandEnvironmentNames') -cne 'keep me') { throw 'The installer changed a pre-existing user variable' }
        if (Compare-Object $initialValueNames @($key.GetValueNames())) { throw "$($case.Name): environment variables were left behind" }
        Write-Output "PATH case passed: $($case.Name)"
    }
} finally {
    if ($refreshExisted) { $key.SetValue('EVERETT_PATH_REFRESH', $refreshOriginal, $refreshOriginalKind) } else { $key.DeleteValue('EVERETT_PATH_REFRESH', $false) }
    if ($existed) { $key.SetValue('Path', $original, $originalKind) } else { $key.DeleteValue('Path', $false) }
    $key.Dispose()
    if (Test-Path -LiteralPath $install) { Remove-Item -LiteralPath $install -Recurse -Force }
}
Write-Output 'Windows installer PATH opt-in verified.'
