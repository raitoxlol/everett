use std::path::{Path, PathBuf};
use std::process::Command;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::{parse_at, validate_llm, LABEL};
use crate::error::{EverettError, Result};
use crate::session::home;

const TASK_QUERY: &str = r#"
$ErrorActionPreference = 'Stop'
Import-Module "$PSHOME\Modules\ScheduledTasks\ScheduledTasks.psd1"
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$name = $env:EVERETT_TASK_NAME + '.' + $user
$task = Get-ScheduledTask | Where-Object { $_.TaskPath -eq '\' -and $_.TaskName -eq $name }
"#;

fn error(message: impl Into<String>) -> EverettError {
    EverettError::new(5, message)
}

fn task_name(profile: &Path) -> String {
    let hash = Sha256::digest(profile.to_string_lossy().to_lowercase().as_bytes());
    format!("{LABEL}.{}", hex::encode(&hash[..12]))
}

fn powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

fn powershell_value(text: &str) -> String {
    let encoded = encoded_command(text);
    format!("([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String('{encoded}')))")
}

fn invoke(profile: &Path, script: &str, env: &[(&str, &str)]) -> Result<String> {
    let mut command = Command::new(powershell());
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded_command(&format!("{TASK_QUERY}\n{script}")),
        ])
        .env_clear()
        .envs(crate::execution::inherited_os_env())
        .env("EVERETT_TASK_NAME", task_name(profile))
        .envs(env.iter().copied());
    let result = command
        .output()
        .map_err(|err| error(format!("could not start Task Scheduler: {err}")))?;
    if !result.status.success() {
        return Err(error(format!(
            "Task Scheduler failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

fn profile() -> Result<PathBuf> {
    std::path::absolute(home()).map_err(|err| error(format!("invalid Everett profile: {err}")))
}

fn scheduled_command(profile: &Path, executable: &Path, path: &str, llm: &str) -> String {
    let log = profile.join(".everett/logs/merge.log");
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $env:EVERETT_HOME = {}\n\
         $env:Path = {}\n\
         & {} trunk merge --llm {} *>> {}\n\
         exit $LASTEXITCODE",
        powershell_value(&profile.to_string_lossy()),
        powershell_value(path),
        powershell_value(&executable.to_string_lossy()),
        powershell_value(llm),
        powershell_value(&log.to_string_lossy()),
    )
}

fn encoded_command(script: &str) -> String {
    STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

pub(super) fn path() -> PathBuf {
    PathBuf::from(profile().map_or_else(|_| LABEL.into(), |profile| task_name(&profile)))
}

pub(super) fn preview(at: &str, llm: &str) -> Result<String> {
    let (hour, minute) = parse_at(at)?;
    validate_llm(llm)?;
    Ok(format!(
        "would register {} for the current Windows user daily at {hour:02}:{minute:02}\nwill run everett memory trunk merge --llm {llm}",
        task_name(&profile()?),
    ))
}

pub(super) fn install(at: &str, llm: &str) -> Result<Map<String, Value>> {
    let (hour, minute) = parse_at(at)?;
    validate_llm(llm)?;
    let profile = profile()?;
    let log_dir = profile.join(".everett/logs");
    crate::storage::private_dir(&log_dir)?;
    crate::storage::open_private_append(&log_dir.join("merge.log"))
        .map_err(|err| error(format!("could not secure the task log: {err}")))?;
    let (executable, _) = crate::install::launcher::current()
        .ok_or_else(|| error("could not resolve the Everett executable"))?;
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::env::split_paths(&dirs).filter(|dir| dir.is_absolute()))
            .map_err(|err| error(format!("could not save PATH for the scheduled task: {err}")))?;
    let payload = encoded_command(&scheduled_command(
        &profile,
        &executable,
        &path.to_string_lossy(),
        llm,
    ));
    let clock = format!("{hour:02}:{minute:02}");
    let powershell = powershell();
    let register = r#"
$action = New-ScheduledTaskAction -Execute $env:EVERETT_TASK_POWERSHELL -Argument ('-NoProfile -NonInteractive -EncodedCommand ' + $env:EVERETT_TASK_PAYLOAD)
$trigger = New-ScheduledTaskTrigger -Daily -At ([datetime]::ParseExact($env:EVERETT_TASK_CLOCK, 'HH:mm', [Globalization.CultureInfo]::InvariantCulture))
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskPath '\' -TaskName $name -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null
$name
"#;
    let task = invoke(
        &profile,
        register,
        &[
            ("EVERETT_TASK_POWERSHELL", &powershell.to_string_lossy()),
            ("EVERETT_TASK_PAYLOAD", &payload),
            ("EVERETT_TASK_CLOCK", &clock),
        ],
    )?;
    Ok(Map::from_iter([("path".into(), json!(task))]))
}

pub(super) fn remove() -> Result<Map<String, Value>> {
    let profile = profile()?;
    let removed = invoke(
        &profile,
        r#"
if ($task) {
    Unregister-ScheduledTask -TaskPath '\' -TaskName $name -Confirm:$false
    'removed'
}
"#,
        &[],
    )? == "removed";
    Ok(Map::from_iter([
        ("removed".into(), json!(removed)),
        ("path".into(), json!(task_name(&profile))),
    ]))
}

pub(super) fn status() -> (Option<bool>, String) {
    let check = || -> Result<String> {
        invoke(
            &profile()?,
            r#"
if (!$task) { 'missing' }
elseif ($task.State -eq 'Disabled') { 'disabled' }
else {
    $arguments = $task.Actions[0].Arguments
    if ($arguments -match '-EncodedCommand\s+(\S+)') {
        $outer = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))
        if ($outer -match "& \(\[Text\.Encoding\]::Unicode\.GetString\(\[Convert\]::FromBase64String\('([^']+)'\)\)\) trunk merge") {
            $executable = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))
            if (Test-Path -LiteralPath $executable -PathType Leaf) { 'enabled' }
            else { 'missing-executable' }
        }
        else { 'unknown-executable' }
    }
    else { 'unknown-executable' }
}
"#,
            &[],
        )
    };
    match check() {
        Ok(state) if state == "enabled" => (Some(true), "configured Windows scheduled task".into()),
        Ok(state) if state == "missing" => (
            None,
            "not scheduled (optional, Windows Task Scheduler; `everett memory trunk schedule --apply`)".into(),
        ),
        Ok(state) if state == "missing-executable" => (
            Some(false),
            "Windows scheduled task is configured, but its Everett executable is missing; run `everett memory trunk schedule --apply`".into(),
        ),
        Ok(state) if state == "unknown-executable" => (
            Some(false),
            "Windows scheduled task does not record a recognizable Everett executable; run `everett memory trunk schedule --apply`".into(),
        ),
        Ok(state) => (
            Some(false),
            format!("Windows scheduled task state: {state}; run `everett memory trunk schedule --apply`"),
        ),
        Err(err) => (Some(false), err.message),
    }
}
