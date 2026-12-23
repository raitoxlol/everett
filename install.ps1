[CmdletBinding(DefaultParameterSetName = 'Release')]
param(
    [Parameter(ParameterSetName = 'Release')]
    [ValidatePattern('^(latest|v[0-9]+\.[0-9]+\.[0-9]+(?:[-.][a-zA-Z0-9.]+)?)$')]
    [string] $Version = 'latest',

    [Parameter(Mandatory, ParameterSetName = 'Local')]
    [string] $Archive,

    [string] $InstallDir = (Join-Path $env:LOCALAPPDATA 'Everett\bin'),

    # Opt in to adding InstallDir to your user PATH. PATH is not changed without this.
    [switch] $AddToPath
)

$ErrorActionPreference = 'Stop'

# Appends a folder to the Path value of a registry key. Returns what it read and wrote, so the
# rollback depends on nothing written later; returns $null if the folder is already there.
function Add-PathEntry($Key, [string] $Folder) {
    # Read unexpanded and keep the value type, so %VARIABLE% entries survive.
    $current = [string] $Key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $present = $current -split ';' | Where-Object { Test-SamePathEntry $_ $Folder }
    if ($present) {
        return $null
    }
    $existed = $Key.GetValueNames() -contains 'Path'
    $kind = if ($existed) { $Key.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
    # Keep the existing value as written, including any trailing separators, so the rollback can restore it.
    $updated = if (!$current -or $current.EndsWith(';')) { $current + $Folder } else { "$current;$Folder" }
    $Key.SetValue('Path', $updated, $kind)
    return @{ Existed = $existed; Before = $current; Kind = [string] $kind; After = $updated }
}

# Windows can hold an executable open for a moment after it was written or run (antivirus scans,
# the image loader), so retry the swap while the file is in use. Any other failure stops at once.
# ReplaceFile leaves both files under their own names on these errors, and Action re-checks which
# file exists, so a retry never installs over a half-done swap.
function Invoke-WhileFileInUse([string] $Path, [scriptblock] $Action, [int] $TimeoutMilliseconds = 15000) {
    # 32 sharing violation, 33 lock violation, 1175 replaced file not removable, 1176 replacement not movable.
    $inUse = @(32, 33, 1175, 1176)
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        try {
            return & $Action
        } catch {
            $failure = $_.Exception
            while ($failure -is [System.Management.Automation.MethodInvocationException] -and $failure.InnerException) {
                $failure = $failure.InnerException
            }
            if ($failure -isnot [System.IO.IOException] -or $inUse -notcontains ($failure.HResult -band 0xFFFF)) {
                throw
            }
            if ($clock.ElapsedMilliseconds -ge $TimeoutMilliseconds) {
                throw "Could not install $Path`: it is still in use by another process after $([int]($TimeoutMilliseconds / 1000)) seconds. Close any program running it and run the installer again. ($($failure.Message.Trim()))"
            }
            Start-Sleep -Milliseconds 200
        }
    }
}

function Invoke-EnvironmentChangeNotification {
    $name = 'EVERETT_PATH_REFRESH_' + [guid]::NewGuid().ToString('N')
    [System.Environment]::SetEnvironmentVariable($name, [System.Management.Automation.Language.NullString]::Value, 'User')
}

# Windows compares paths ignoring case but nothing else, so compare ordinally (PowerShell's -eq also
# ignores characters such as soft hyphens). A trailing backslash does not make a different folder.
function Test-SamePathEntry([string] $Entry, [string] $Folder) {
    $want = $Folder.TrimEnd('\')
    foreach ($candidate in @($Entry, [System.Environment]::ExpandEnvironmentVariables($Entry))) {
        if ([string]::Equals($candidate.TrimEnd('\'), $want, [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
    }
    return $false
}

# Lines that undo one -AddToPath. While PATH still holds exactly the text and value type the
# installer wrote, they put back the earlier value (or remove a value the installer created). After any other edit they only
# remove entries naming the install folder and leave the rest as written. Each line works when
# pasted on its own, in order, in one PowerShell window.
function Get-PathRollback([string] $Folder, $Change) {
    $Existed = [bool] $Change.Existed; $Before = [string] $Change.Before; $Kind = [string] $Change.Kind; $After = [string] $Change.After
    $q = { param($s) "'" + [System.Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($s) + "'" }
    $restore = if ($Existed) { "`$key.SetValue('Path', $(& $q $Before), '$Kind')" } else { "`$key.DeleteValue('Path')" }
    $folderTrimmed = & $q $Folder.TrimEnd('\')
    @(
        "`$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', `$true)",
        "`$path = `$key.GetValue('Path', `$null, 'DoNotExpandEnvironmentNames')",
        "if (`$null -ne `$path -and [string]::Equals(`$path, $(& $q $After), [System.StringComparison]::Ordinal) -and [string] `$key.GetValueKind('Path') -eq '$Kind') { $restore } elseif (`$null -ne `$path) { `$key.SetValue('Path', ((([string] `$path) -split ';' | Where-Object { -not [string]::Equals(`$_.TrimEnd('\'), $folderTrimmed, [System.StringComparison]::OrdinalIgnoreCase) }) -join ';'), `$key.GetValueKind('Path')) }",
        "`$refresh = 'EVERETT_PATH_REFRESH_' + [guid]::NewGuid().ToString('N')",
        "[System.Environment]::SetEnvironmentVariable(`$refresh, [System.Management.Automation.Language.NullString]::Value, 'User')"
    )
}

$package = 'everett-x86_64-pc-windows-msvc'
$archiveName = "$package.zip"
$installation = [System.IO.Path]::GetFullPath($InstallDir)
if ($AddToPath) {
    if ([System.Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
        throw '-AddToPath is only supported on Windows.'
    }
    if ($installation.Contains(';')) {
        throw "-AddToPath cannot add a folder with ';' in its name: $installation"
    }
}
$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ('everett-install-' + [guid]::NewGuid())
$stage = $null

try {
    [void][System.IO.Directory]::CreateDirectory($scratch)
    if ($PSCmdlet.ParameterSetName -eq 'Local') {
        $source = (Resolve-Path -LiteralPath $Archive).Path
        $checksum = "$source.sha256"
    } else {
        $release = 'https://github.com/raitoxlol/everett/releases'
        $base = if ($Version -eq 'latest') { "$release/latest/download" } else { "$release/download/$Version" }
        $source = Join-Path $scratch $archiveName
        $checksum = "$source.sha256"
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$archiveName" -OutFile $source
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$archiveName.sha256" -OutFile $checksum
    }

    $checksumLine = (Get-Content -LiteralPath $checksum -Raw).Trim()
    $match = [regex]::Match($checksumLine, '^([a-fA-F0-9]{64})\s+everett-x86_64-pc-windows-msvc\.zip$')
    if (!$match.Success -or (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ne $match.Groups[1].Value) {
        throw 'Everett archive SHA-256 verification failed.'
    }

    [void][System.IO.Directory]::CreateDirectory($installation)
    $destination = Join-Path $installation 'everett.exe'
    $stage = Join-Path $installation ('.everett-' + [guid]::NewGuid() + '.exe')
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($source)
    try {
        $entries = @($zip.Entries | Where-Object { $_.FullName -ceq "$package/everett.exe" })
        if ($entries.Count -ne 1) {
            throw 'Everett archive must contain one expected executable.'
        }
        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $stage)
    } finally {
        $zip.Dispose()
    }

    $reported = @(& $stage --version)
    if ($LASTEXITCODE -ne 0 -or $reported.Count -eq 0 -or $reported[0] -notmatch '^everett [0-9]+\.[0-9]+\.[0-9]+') {
        throw 'The extracted Everett executable failed its version check.'
    }
    if ($PSCmdlet.ParameterSetName -eq 'Release' -and $Version -ne 'latest' -and
        $reported[0] -cne "everett $($Version.Substring(1))") {
        throw "The extracted executable does not match $Version."
    }
    Invoke-WhileFileInUse $destination {
        if ([System.IO.File]::Exists($destination)) {
            [System.IO.File]::Replace($stage, $destination, [System.Management.Automation.Language.NullString]::Value)
        } else {
            [System.IO.File]::Move($stage, $destination)
        }
    }
    Write-Output "Installed $destination"

    $literal = [System.Management.Automation.Language.CodeGeneration]::EscapeSingleQuotedStringContent($installation)
    $found = Get-Command everett.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $added = $false
    if ($AddToPath) {
        $environment = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $change = Add-PathEntry $environment $installation
            $added = $null -ne $change
        } finally {
            $environment.Dispose()
        }
        Write-Output ''
        if ($added) {
            # Tell Windows to reload the environment without touching a fixed user variable.
            Invoke-EnvironmentChangeNotification
            Write-Output "Added $installation to the end of your user PATH; it does not move ahead of other everett.exe copies."
        } else {
            Write-Output "$installation is already on your user PATH. PATH was not changed."
        }
    }

    # Unless a plain `everett` already runs this copy, first put its folder ahead on PATH.
    Write-Output ''
    if (!$found -or $found.Source -ne $destination) {
        if ($found) {
            if ($AddToPath) {
                Write-Output "$($found.Source) comes first in this window and may also win in new terminals. For this PowerShell window:"
            } else {
                Write-Output "$($found.Source) comes first on your PATH. Put this install ahead of it in this PowerShell window:"
            }
        } else {
            Write-Output "$installation is not on your PATH in this window. Run this in PowerShell:"
        }
        Write-Output "  `$env:PATH = '$literal$([System.IO.Path]::PathSeparator)' + `$env:PATH"
        if (!$AddToPath) {
            if ($found) {
                Write-Output 'For new terminals, remove or reorder that copy; -AddToPath only appends and cannot put this install ahead.'
            } else {
                Write-Output 'To keep it for new terminals, rerun the installer with -AddToPath.'
            }
        }
    }
    # Pinned releases can predate the grouped commands.
    $setup = 'onboard'
    $doctor = 'doctor'
    if ((& $destination --help) -match 'everett setup ') {
        $setup = 'setup'
        $doctor = 'setup doctor'
    }
    Write-Output 'Back up settings and connect detected agents:'
    Write-Output "  everett $setup --yes --no-backfill"
    Write-Output 'Check the setup:'
    Write-Output "  everett $doctor"
    Write-Output "To review changes first, run ``everett $setup`` without flags."
    if ($added) {
        Write-Output ''
        Write-Output 'To undo the PATH change later, run these lines in PowerShell:'
        foreach ($line in Get-PathRollback $installation $change) { Write-Output "  $line" }
    }
} finally {
    if ($stage -and [System.IO.File]::Exists($stage)) {
        [System.IO.File]::Delete($stage)
    }
    if ([System.IO.Directory]::Exists($scratch)) {
        [System.IO.Directory]::Delete($scratch, $true)
    }
}
