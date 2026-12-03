[CmdletBinding(DefaultParameterSetName = 'Release')]
param(
    [Parameter(ParameterSetName = 'Release')]
    [ValidatePattern('^(latest|v[0-9]+\.[0-9]+\.[0-9]+(?:[-.][a-zA-Z0-9.]+)?)$')]
    [string] $Version = 'latest',

    [Parameter(Mandatory, ParameterSetName = 'Local')]
    [string] $Archive,

    [string] $InstallDir = (Join-Path $env:LOCALAPPDATA 'Everett\bin')
)

$ErrorActionPreference = 'Stop'
$package = 'everett-x86_64-pc-windows-msvc'
$archiveName = "$package.zip"
$installation = [System.IO.Path]::GetFullPath($InstallDir)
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
    if ([System.IO.File]::Exists($destination)) {
        [System.IO.File]::Replace($stage, $destination, [System.Management.Automation.Language.NullString]::Value)
    } else {
        [System.IO.File]::Move($stage, $destination)
    }
    Write-Output "Installed $destination"
} finally {
    if ($stage -and [System.IO.File]::Exists($stage)) {
        [System.IO.File]::Delete($stage)
    }
    if ([System.IO.Directory]::Exists($scratch)) {
        [System.IO.Directory]::Delete($scratch, $true)
    }
}
