# CI-only: this edits the user PATH of the account that runs it, then puts it back.
# Run it with Windows PowerShell, the engine the README uses for install.ps1.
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
$existed = $key.GetValueNames() -contains 'Path'
$original = Get-UserPath
$originalKind = if ($existed) { $key.GetValueKind('Path') } else { 'ExpandString' }
$refreshExisted = $key.GetValueNames() -contains 'EVERETT_PATH_REFRESH'
$refreshOriginal = [string] $key.GetValue('EVERETT_PATH_REFRESH', '', 'DoNotExpandEnvironmentNames')
$refreshOriginalKind = if ($refreshExisted) { $key.GetValueKind('EVERETT_PATH_REFRESH') } else { 'String' }
$key.SetValue('EVERETT_PATH_REFRESH', 'keep me', 'String')

try {
    # A %VARIABLE% entry must come through unexpanded.
    $before = $original.TrimEnd(';') + ';%USERPROFILE%\everett-ci-marker'
    $key.SetValue('Path', $before, 'ExpandString')
    $initialValueNames = @($key.GetValueNames())

    $plain = Invoke-Installer
    if ((Get-UserPath) -cne $before) { throw 'The installer changed PATH without -AddToPath' }
    $line = @($plain | Where-Object { $_ -like '  $env:PATH*' })
    if ($line.Count -ne 1) { throw "Expected one PATH command: $plain" }
    $processPath = $env:PATH
    try {
        Invoke-Expression $line[0]
        $found = (Get-Command everett.exe -CommandType Application | Select-Object -First 1).Source
        if ($found -ne $exe) { throw "The printed PATH command resolves $found" }
    } finally {
        $env:PATH = $processPath
    }

    $added = Invoke-Installer -AddToPath
    $once = Get-UserPath
    if ($once -cne "$before;$install") { throw "Unexpected user PATH: $once" }
    if ($key.GetValueKind('Path') -ne 'ExpandString') { throw 'The PATH value type changed' }
    $again = Invoke-Installer -AddToPath
    if ((Get-UserPath) -cne $once) { throw 'A second -AddToPath changed PATH' }
    if (!($again -match 'already on your user PATH')) { throw "Expected a no-change notice: $again" }

    # Run the printed rollback exactly as written.
    $start = [array]::IndexOf($added, 'To undo the PATH change later, run these lines in PowerShell:')
    if ($start -lt 0) { throw "No rollback instructions: $added" }
    $setup = [array]::IndexOf($added, '  everett doctor')
    if ($setup -lt 0 -or $start -lt $setup) { throw "Rollback instructions are not after setup: $added" }
    $undo = @()
    for ($i = $start + 1; $i -lt $added.Count -and $added[$i].StartsWith('  '); $i++) { $undo += $added[$i] }
    & ([scriptblock]::Create($undo -join "`n"))
    if ((Get-UserPath) -cne $before) { throw "The printed rollback left: $(Get-UserPath)" }
    if ([string] $key.GetValue('EVERETT_PATH_REFRESH', '', 'DoNotExpandEnvironmentNames') -cne 'keep me') { throw 'The installer changed a pre-existing user variable' }
    if (Compare-Object $initialValueNames @($key.GetValueNames())) { throw 'The installer left environment variables behind' }
} finally {
    if ($refreshExisted) { $key.SetValue('EVERETT_PATH_REFRESH', $refreshOriginal, $refreshOriginalKind) } else { $key.DeleteValue('EVERETT_PATH_REFRESH', $false) }
    if ($existed) { $key.SetValue('Path', $original, $originalKind) } else { $key.DeleteValue('Path', $false) }
    $key.Dispose()
    if (Test-Path -LiteralPath $install) { Remove-Item -LiteralPath $install -Recurse -Force }
}
Write-Output 'Windows installer PATH opt-in verified.'
