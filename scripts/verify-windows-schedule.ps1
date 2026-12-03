param([Parameter(Mandatory)][string] $Executable)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Executable).Path
$env:EVERETT_HOME = Join-Path $env:RUNNER_TEMP ("Everett task profile $([char]0x2019) " + [guid]::NewGuid())
New-Item -ItemType Directory -Path $env:EVERETT_HOME | Out-Null
$fact = 'The Windows scheduled task merged this fixture.'
$task = $null

try {
    & $exe learn $fact | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not queue a memory fact' }
    $preview = & $exe trunk schedule --llm none
    if ($LASTEXITCODE -ne 0 -or ($preview -join "`n") -notmatch 'register') {
        throw "Expected Windows schedule preview: $preview"
    }
    $installed = & $exe trunk schedule --llm none --apply
    if ($LASTEXITCODE -ne 0) { throw "Windows schedule install failed: $installed" }
    $task = ($installed | Where-Object { $_.StartsWith('wrote ') }).Substring(6)
    $before = (Get-ScheduledTaskInfo -TaskPath '\' -TaskName $task).LastRunTime
    Get-ScheduledTask -TaskPath '\' -TaskName $task | Start-ScheduledTask
    $core = Join-Path $env:EVERETT_HOME '.everett\core\core.md'
    $deadline = (Get-Date).AddSeconds(45)
    do {
        $info = Get-ScheduledTaskInfo -TaskPath '\' -TaskName $task
        $state = (Get-ScheduledTask -TaskPath '\' -TaskName $task).State
        $finished = $info.LastRunTime -gt $before -and $state -notin @('Running', 'Queued')
        if (!$finished) { Start-Sleep -Milliseconds 500 }
    } while (!$finished -and (Get-Date) -lt $deadline)
    $info = Get-ScheduledTaskInfo -TaskPath '\' -TaskName $task
    if (!$finished -or $info.LastTaskResult -ne 0 -or !(Test-Path -LiteralPath $core) -or
        !(Get-Content -LiteralPath $core -Raw).Contains($fact)) {
        $info | Out-Host
        $log = Join-Path $env:EVERETT_HOME '.everett\logs\merge.log'
        if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log | Out-Host }
        throw 'The scheduled Windows merge did not write the queued fact'
    }
} finally {
    if ($task) {
        $registered = Get-ScheduledTask -TaskPath '\' -TaskName $task -ErrorAction SilentlyContinue
        if ($registered -and $registered.State -in @('Running', 'Queued')) {
            $registered | Stop-ScheduledTask
        }
    }
    & $exe trunk schedule --remove --apply | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Could not remove the fixture task' }
    if ($task -and (Get-ScheduledTask -TaskPath '\' -TaskName $task -ErrorAction SilentlyContinue)) {
        throw 'The fixture task still exists after removal'
    }
    Remove-Item -LiteralPath $env:EVERETT_HOME -Recurse -Force
}
