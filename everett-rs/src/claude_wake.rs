use std::fs::{self, File};
#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Instant;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use fs2::FileExt;

#[cfg(windows)]
mod windows;
use regex::Regex;
use serde_json::Value;

use crate::error::{EverettError, Result};
use crate::proc::{run_capture, which, RunOutput};
use crate::session::Session;

pub const MIN_VERSION: (u64, u64, u64) = (2, 1, 285);
pub const ATTACH_TIMEOUT: f64 = 30.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeOutcome {
    PromptSent { client_pid: u32, target_pid: u32 },
    PromptNotSent { detail: String },
    NotAttached { detail: String },
    Failed { detail: String },
    TimedOut { client_pid: u32, target_pid: u32 },
    Cancelled { client_pid: u32, target_pid: u32 },
}

pub trait WakeRunner {
    fn capture(
        &self,
        argv: &[String],
        cwd: &str,
        timeout: f64,
    ) -> std::result::Result<RunOutput, String>;
    fn attach(
        &self,
        argv: &[String],
        cwd: &str,
        timeout: f64,
        receipt: &str,
        target_pid: u32,
    ) -> std::result::Result<PtyOutput, PtyError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyOutput {
    pub client_pid: u32,
    pub code: i32,
    pub output: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

#[derive(Debug)]
pub enum PtyError {
    BeforeLaunch(String),
    AfterLaunch(String),
}

impl PtyError {
    fn before_launch(error: impl std::fmt::Display) -> Self {
        Self::BeforeLaunch(error.to_string())
    }

    fn after_launch(error: impl std::fmt::Display) -> Self {
        Self::AfterLaunch(error.to_string())
    }
}

#[cfg(all(test, unix))]
thread_local! {
    pub(crate) static FAIL_PTY_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(unix)]
static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn wake_signal_handler(_: libc::c_int) {
    CANCEL_REQUESTED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
struct ScopedSignals {
    old_int: libc::sigaction,
    old_term: libc::sigaction,
}

#[cfg(unix)]
impl ScopedSignals {
    fn install() -> std::io::Result<Self> {
        CANCEL_REQUESTED.store(false, Ordering::Relaxed);
        // SAFETY: zeroed sigaction values are initialized below before installation.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = wake_signal_handler as *const () as usize;
        action.sa_flags = 0;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        // SAFETY: sigaction writes the previous handlers to the initialized structs.
        let mut old_int: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut old_term: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut old_int) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut old_term) } != 0 {
            unsafe { libc::sigaction(libc::SIGINT, &old_int, std::ptr::null_mut()) };
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { old_int, old_term })
    }
}

#[cfg(unix)]
impl Drop for ScopedSignals {
    fn drop(&mut self) {
        // SAFETY: these are the exact handlers replaced by install().
        unsafe {
            libc::sigaction(libc::SIGINT, &self.old_int, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &self.old_term, std::ptr::null_mut());
        }
        CANCEL_REQUESTED.store(false, Ordering::Relaxed);
    }
}

pub struct PreparedWake {
    binary: String,
    session_id: String,
    cwd: String,
    target_pid: u32,
    _lock: File,
}

struct SystemWakeRunner;

struct BudgetWakeRunner {
    deadline: Instant,
}

impl BudgetWakeRunner {
    fn remaining(&self, limit: f64) -> std::result::Result<f64, String> {
        let remaining = self.deadline.saturating_duration_since(Instant::now()).as_secs_f64();
        if remaining <= 0.0 {
            Err("wake dispatch timeout expired".into())
        } else {
            Ok(remaining.min(limit))
        }
    }
}

impl WakeRunner for BudgetWakeRunner {
    fn capture(&self, argv: &[String], cwd: &str, timeout: f64) -> std::result::Result<RunOutput, String> {
        SystemWakeRunner.capture(argv, cwd, self.remaining(timeout)?)
    }

    fn attach(
        &self,
        argv: &[String],
        cwd: &str,
        timeout: f64,
        receipt: &str,
        target_pid: u32,
    ) -> std::result::Result<PtyOutput, PtyError> {
        let timeout = self.remaining(timeout).map_err(PtyError::BeforeLaunch)?;
        run_pty_until(argv, cwd, timeout, receipt, target_pid, Some(self.deadline))
    }
}

impl WakeRunner for SystemWakeRunner {
    fn capture(
        &self,
        argv: &[String],
        cwd: &str,
        timeout: f64,
    ) -> std::result::Result<RunOutput, String> {
        // Allowlisted env only: a woken harness must never inherit provider keys.
        let env = crate::execution::inherited_env();
        run_capture(argv, Some(cwd), &env, timeout).map_err(|e| e.to_string())
    }

    fn attach(
        &self,
        argv: &[String],
        cwd: &str,
        timeout: f64,
        receipt: &str,
        target_pid: u32,
    ) -> std::result::Result<PtyOutput, PtyError> {
        run_pty(argv, cwd, timeout, receipt, target_pid)
    }
}

pub fn validate_target(session: &Session) -> Result<()> {
    if session.harness != "claude" {
        return Err(reject(
            "--wake is supported only for local Claude Code sessions.",
        ));
    }
    if session.source == "t3code" || session.source == "external" {
        return Err(reject(
            "Claude background --wake is unavailable for T3 Code or registered external sessions. Use --mode ping for T3 Code, or --mode inbox for external sessions.",
        ));
    }
    if crate::adapters::external::is_external(&session.harness) {
        return Err(reject("Registered external sessions are inbox-only."));
    }
    let parsed = uuid::Uuid::parse_str(&session.id)
        .map_err(|_| reject("--wake requires a full Claude session UUID."))?;
    if parsed.hyphenated().to_string() != session.id {
        return Err(reject(
            "--wake requires the canonical full Claude session UUID.",
        ));
    }
    let cwd = Path::new(&session.cwd);
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(reject("Claude wake requires the existing trusted project directory recorded for this session."));
    }
    Ok(())
}

pub fn prepare(session: &Session) -> Result<PreparedWake> {
    prepare_with(session, &SystemWakeRunner)
}

pub(crate) fn prepare_until(session: &Session, deadline: Instant) -> Result<PreparedWake> {
    prepare_with(session, &BudgetWakeRunner { deadline })
}

pub(crate) fn preflight(session: &Session) -> Result<()> {
    validate_target(session)?;
    verify_background_agent(session, &SystemWakeRunner).map(|_| ())
}

pub(crate) fn preflight_version(session: &Session) -> Result<()> {
    validate_target(session)?;
    versioned_binary(session, &SystemWakeRunner)?;
    Ok(())
}

pub fn prepare_with(session: &Session, runner: &dyn WakeRunner) -> Result<PreparedWake> {
    validate_target(session)?;
    let (binary, cwd, _) = verify_background_agent(session, runner)?;
    let lock = wake_lock(&session.id)?;
    let target_pid = verify_background_agent_with(session, runner, &binary, &cwd)?;
    Ok(PreparedWake {
        binary,
        session_id: session.id.clone(),
        cwd,
        target_pid,
        _lock: lock,
    })
}

fn versioned_binary(session: &Session, runner: &dyn WakeRunner) -> Result<(String, String)> {
    let path = std::env::var("PATH").unwrap_or_default();
    #[cfg(unix)]
    let binary = which("claude", &path).ok_or_else(|| reject("Claude Code is not on PATH."))?;
    #[cfg(windows)]
    let binary = which("claude.exe", &path)
        .ok_or_else(|| reject("Native claude.exe is not on PATH. Windows terminal wake requires the installed executable."))?;
    let expected_cwd = fs::canonicalize(&session.cwd)
        .map_err(|e| reject(format!("cannot resolve trusted Claude cwd: {e}")))?;
    let cwd = expected_cwd.to_string_lossy().into_owned();

    check_version(runner, &binary, &cwd)?;
    Ok((binary, cwd))
}

fn check_version(runner: &dyn WakeRunner, binary: &str, cwd: &str) -> Result<()> {
    let version = checked_capture(runner, &[binary.into(), "--version".into()], cwd)?;
    let version_text = version.stdout.trim();
    if version.code != 0 || !version_at_least(version_text, MIN_VERSION) {
        return Err(reject(format!(
            "Claude Code must be version 2.1.285 or newer; found {:?}.",
            version_text
        )));
    }
    Ok(())
}

pub(crate) fn recheck_version(prepared: &PreparedWake) -> Result<()> {
    check_version(&SystemWakeRunner, &prepared.binary, &prepared.cwd)
}

fn verify_background_agent(session: &Session, runner: &dyn WakeRunner) -> Result<(String, String, u32)> {
    let (binary, cwd) = versioned_binary(session, runner)?;
    let target_pid = verify_background_agent_with(session, runner, &binary, &cwd)?;
    Ok((binary, cwd, target_pid))
}

fn verify_background_agent_with(session: &Session, runner: &dyn WakeRunner, binary: &str, cwd: &str) -> Result<u32> {
    let expected_cwd = fs::canonicalize(&session.cwd)
        .map_err(|e| reject(format!("cannot resolve trusted Claude cwd: {e}")))?;
    let agents = checked_capture(
        runner,
        &[binary.to_owned(), "agents".into(), "--json".into()],
        cwd,
    )?;
    if agents.code != 0 {
        return Err(reject(
            "`claude agents --json` failed; background session state is unknown.",
        ));
    }
    let target_pid = matching_background_pid(&agents.stdout, &session.id, &expected_cwd)?;
    if !pid_alive(target_pid) {
        return Err(reject(
            "Claude reported a background session PID that is not alive.",
        ));
    }
    Ok(target_pid)
}

fn wake_lock(session_id: &str) -> Result<File> {
    let home = std::env::var_os("HOME").filter(|path| !path.is_empty());
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|path| !path.is_empty()));
    let home = home.map(std::path::PathBuf::from)
        .ok_or_else(|| reject("Claude HOME is unavailable; cannot lock this session safely."))?;
    wake_lock_at(&home, session_id)
}

#[cfg(unix)]
fn wake_lock_at(home: &Path, session_id: &str) -> Result<File> {
    let lock_dir = home.join(".everett").join("wake-locks");
    fs::create_dir_all(&lock_dir).map_err(|e| reject(format!("cannot prepare wake lock: {e}")))?;
    fs::set_permissions(&lock_dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| reject(format!("cannot secure Claude wake lock directory: {e}")))?;
    let lock_path = lock_dir.join(format!("{session_id}.lock"));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| reject(format!("cannot prepare wake lock: {e}")))?;
    lock.try_lock_exclusive()
        .map_err(|_| reject("a wake is already in progress for this Claude session."))?;
    Ok(lock)
}

#[cfg(windows)]
fn wake_lock_at(home: &Path, session_id: &str) -> Result<File> {
    let dir = home.join(".everett").join("wake-locks");
    crate::storage::private_dir(&dir)?;
    let file = crate::storage::open_private_lock(&dir.join(format!("{session_id}.lock")))
        .map_err(|error| reject(format!("cannot prepare wake lock: {error}")))?;
    fs2::FileExt::try_lock_exclusive(&file)
        .map_err(|_| reject("a wake is already in progress for this Claude session."))?;
    Ok(file)
}

pub fn wake(prepared: &PreparedWake, message_id: &str) -> WakeOutcome {
    wake_with(prepared, message_id, &SystemWakeRunner)
}

pub(crate) fn wake_until(prepared: &PreparedWake, message_id: &str, deadline: Instant) -> WakeOutcome {
    wake_with(prepared, message_id, &BudgetWakeRunner { deadline })
}

pub fn wake_with(
    prepared: &PreparedWake,
    message_id: &str,
    runner: &dyn WakeRunner,
) -> WakeOutcome {
    match recheck_with(prepared, message_id, runner) {
        Ok(checked) => attach_with(checked, runner),
        Err(error) => WakeOutcome::NotAttached { detail: error.message },
    }
}

pub(crate) struct CheckedWake<'a> {
    prepared: &'a PreparedWake,
    argv: Vec<String>,
}

pub(crate) fn recheck<'a>(prepared: &'a PreparedWake, message_id: &str) -> Result<CheckedWake<'a>> {
    recheck_with(prepared, message_id, &SystemWakeRunner)
}

fn recheck_with<'a>(
    prepared: &'a PreparedWake,
    message_id: &str,
    runner: &dyn WakeRunner,
) -> Result<CheckedWake<'a>> {
    if !valid_message_id(message_id) {
        return Err(reject("the queued Everett message has an invalid ID."));
    }
    let nudge = fixed_nudge(&prepared.session_id, message_id)?;
    let agents = match runner.capture(
        &[prepared.binary.clone(), "agents".into(), "--json".into()],
        &prepared.cwd,
        5.0,
    ) {
        Ok(output) if output.code == 0 => output.stdout,
        _ => {
            return Err(reject("could not recheck Claude background session state before attach."));
        }
    };
    let expected_cwd = fs::canonicalize(&prepared.cwd)
        .map_err(|error| reject(format!("trusted Claude cwd disappeared: {error}")))?;
    if matching_background_pid(&agents, &prepared.session_id, &expected_cwd)? != prepared.target_pid {
        return Err(reject("Claude background session PID changed after preflight."));
    }
    if !pid_alive(prepared.target_pid) {
        return Err(reject("Claude background session PID is no longer alive."));
    }
    Ok(CheckedWake {
        prepared,
        argv: vec![prepared.binary.clone(), "--resume".into(), prepared.session_id.clone(), nudge],
    })
}

impl CheckedWake<'_> {
    pub(crate) fn attach(self) -> WakeOutcome {
        attach_with(self, &SystemWakeRunner)
    }
}

fn attach_with(checked: CheckedWake<'_>, runner: &dyn WakeRunner) -> WakeOutcome {
    let CheckedWake { prepared, argv } = checked;
    if !pid_alive(prepared.target_pid) {
        return WakeOutcome::NotAttached {
            detail: "Claude background session PID is no longer alive.".into(),
        };
    }
    let short = &prepared.session_id[..8];
    let receipt = format!("Sent your prompt to the background session ({short})");
    match runner.attach(
        &argv,
        &prepared.cwd,
        ATTACH_TIMEOUT,
        &receipt,
        prepared.target_pid,
    ) {
        Ok(result) if result.cancelled => WakeOutcome::Cancelled {
            client_pid: result.client_pid,
            target_pid: prepared.target_pid,
        },
        Ok(result) if result.timed_out => WakeOutcome::TimedOut {
            client_pid: result.client_pid,
            target_pid: prepared.target_pid,
        },
        Ok(result)
            if result.output.contains(&receipt) && result.client_pid != prepared.target_pid =>
        {
            WakeOutcome::PromptSent {
                client_pid: result.client_pid,
                target_pid: prepared.target_pid,
            }
        }
        Ok(result)
            if result.client_pid != prepared.target_pid
                && prompt_delivery_denied(&result.output, short) =>
        {
            WakeOutcome::PromptNotSent {
                detail: "Claude reported that the prompt was not sent.".into(),
            }
        }
        Ok(result) => {
            let detail = if result.client_pid == prepared.target_pid {
                "Claude attach resolved to the background session PID; refusing to terminate that process."
            } else {
                "Claude did not emit the expected background-session receipt."
            };
            WakeOutcome::Failed {
                detail: detail.into(),
            }
        }
        Err(PtyError::BeforeLaunch(error)) => WakeOutcome::NotAttached {
            detail: format!("could not start the Claude connector: {error}"),
        },
        Err(PtyError::AfterLaunch(error)) => WakeOutcome::Failed {
            detail: format!("could not confirm the Claude prompt through the PTY: {error}"),
        },
    }
}

fn prompt_delivery_denied(output: &str, short: &str) -> bool {
    static TERMINAL_ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[ -/]*[0-~])")
            .unwrap()
    });
    let text = TERMINAL_ESCAPE.replace_all(output, " ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let header = format!(" is running in the background ({short}). ");
    text.split_once(&header)
        .is_some_and(|(_, status)| status.starts_with("Your prompt was not sent to it: "))
}

fn checked_capture(runner: &dyn WakeRunner, argv: &[String], cwd: &str) -> Result<RunOutput> {
    runner
        .capture(argv, cwd, 5.0)
        .map_err(|e| reject(format!("could not run Claude preflight: {e}")))
}

fn matching_background_pid(output: &str, session_id: &str, cwd: &Path) -> Result<u32> {
    let value: Value = serde_json::from_str(output)
        .map_err(|_| reject("`claude agents --json` returned invalid JSON."))?;
    let rows = value
        .as_array()
        .or_else(|| value.get("agents").and_then(Value::as_array))
        .ok_or_else(|| reject("`claude agents --json` did not return an agents array."))?;
    let matches: Vec<&Value> = rows
        .iter()
        .filter(|row| row.get("sessionId").and_then(Value::as_str) == Some(session_id))
        .collect();
    if matches.len() != 1 {
        return Err(reject(
            "Claude must report exactly one matching background session.",
        ));
    }
    let row = matches[0];
    if row.get("kind").and_then(Value::as_str) != Some("background") {
        return Err(reject(
            "The matching Claude session is not confirmed as a background session.",
        ));
    }
    // Claude's observed idle-open row is state=done, status=busy. State is the
    // work predicate; status=busy alone is not evidence of active generation.
    if row.get("state").and_then(Value::as_str) != Some("done")
        || !matches!(
            row.get("status").and_then(Value::as_str),
            Some("busy" | "idle")
        )
        || row
            .get("waitingFor")
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return Err(reject(
            "The Claude background session is active or waiting for user input.",
        ));
    }
    let pid = row
        .get("pid")
        .and_then(Value::as_u64)
        .filter(|pid| *pid > 0 && *pid <= u32::MAX as u64)
        .ok_or_else(|| reject("Claude did not report a valid background session PID."))?
        as u32;
    let reported_cwd = row
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or_else(|| reject("Claude did not report the background session cwd."))?;
    let reported_cwd = fs::canonicalize(reported_cwd)
        .map_err(|_| reject("Claude's reported background session cwd is unavailable."))?;
    if reported_cwd != cwd {
        return Err(reject(
            "Claude's background session cwd does not match the trusted Everett session cwd.",
        ));
    }
    Ok(pid)
}

fn version_at_least(output: &str, min: (u64, u64, u64)) -> bool {
    let Some(start) = output.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let version: String = output[start..]
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    if !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    let parts = version.split('.').collect::<Vec<_>>();
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return false;
    }
    let (Ok(major), Ok(minor), Ok(patch)) = (
        parts[0].parse::<u64>(),
        parts[1].parse::<u64>(),
        parts[2].parse::<u64>(),
    ) else {
        return false;
    };
    (major, minor, patch) >= min
}

fn valid_message_id(id: &str) -> bool {
    (id.len() >= 2 && id.starts_with('m') && id[1..].chars().all(|c| c.is_ascii_alphanumeric()))
        || (id.len() == 70
            && id.starts_with("relay-")
            && id[6..]
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
}

fn fixed_nudge(session_id: &str, message_id: &str) -> Result<String> {
    let (pickup, reply) = crate::nudge::nudge_commands(session_id, message_id, "claude")?;
    Ok(format!(
        "Use this Everett command: {pickup}. Read message {message_id}, do its request, then reply with {reply}. Reply through Everett so the result is linked to that message. Do not ask for permission changes or start a new session."
    ))
}

fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // A zombie retains its PID but cannot receive a prompt.
        crate::proc::process_identity(pid).is_some()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        crate::proc::pid_alive(pid)
    }
}

fn reject(message: impl Into<String>) -> EverettError {
    EverettError::new(2, message)
}

fn run_pty(
    argv: &[String],
    cwd: &str,
    timeout: f64,
    receipt: &str,
    target_pid: u32,
) -> std::result::Result<PtyOutput, PtyError> {
    run_pty_until(argv, cwd, timeout, receipt, target_pid, None)
}

#[cfg(unix)]
fn run_pty_until(
    argv: &[String],
    cwd: &str,
    timeout: f64,
    receipt: &str,
    target_pid: u32,
    proof_deadline: Option<Instant>,
) -> std::result::Result<PtyOutput, PtyError> {
    if argv.is_empty() || !timeout.is_finite() || timeout <= 0.0 {
        return Err(PtyError::before_launch("invalid PTY command or timeout"));
    }
    #[cfg(test)]
    if FAIL_PTY_ALLOCATION.replace(false) {
        return Err(PtyError::before_launch("injected openpty failure"));
    }
    let mut master_fd = -1;
    let mut slave_fd = -1;
    let mut size = libc::winsize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty writes two valid file descriptors to these pointers.
    if unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(size),
        )
    } != 0
    {
        return Err(PtyError::before_launch(std::io::Error::last_os_error()));
    }
    // SAFETY: each descriptor was returned by openpty and is owned exactly once here.
    let mut master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    let stdin = slave.try_clone().map_err(PtyError::before_launch)?;
    let stdout = slave.try_clone().map_err(PtyError::before_launch)?;
    let stderr = slave;
    // SAFETY: set nonblocking on the owned PTY master so output drains cannot hang.
    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(PtyError::before_launch(std::io::Error::last_os_error()));
    }
    let _signals = ScopedSignals::install()
        .map_err(|e| PtyError::before_launch(format!("cannot install scoped cancel handlers: {e}")))?;
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(cwd)
        // Allowlisted env only: a woken harness must never inherit provider keys.
        .env_clear()
        .envs(crate::execution::inherited_env())
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    // Provide a controlling terminal as well as tty-backed stdio.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child: Child = command.spawn().map_err(PtyError::before_launch)?;
    let client_pid = child.id();
    if client_pid == target_pid {
        return Err(PtyError::after_launch("connector PID matched target daemon PID"));
    }
    let mut child = ChildGuard(Some(child));
    let mut output = String::new();
    let attach_deadline = Instant::now() + Duration::from_secs_f64(timeout.min(300.0));
    let deadline = proof_deadline.map_or(attach_deadline, |deadline| deadline.min(attach_deadline));
    let mut buffer = [0u8; 4096];
    loop {
        match child.0.as_mut().expect("live connector").try_wait() {
            Ok(Some(status)) => {
                drain_master(&mut master, &mut output, &mut buffer);
                child.0.take();
                return Ok(PtyOutput {
                    client_pid,
                    code: status.code().unwrap_or(-1),
                    output,
                    timed_out: false,
                    cancelled: false,
                });
            }
            Ok(None) => {}
            Err(error) => return Err(PtyError::after_launch(error)),
        }
        if CANCEL_REQUESTED.load(Ordering::Relaxed) {
            terminate_connector(&mut child);
            return Ok(PtyOutput {
                client_pid,
                code: -1,
                output,
                timed_out: false,
                cancelled: true,
            });
        }
        if Instant::now() >= deadline {
            terminate_connector(&mut child);
            return Ok(PtyOutput {
                client_pid,
                code: -1,
                output,
                timed_out: true,
                cancelled: false,
            });
        }
        let mut poll_fd = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll receives one initialized descriptor record.
        let ready = unsafe { libc::poll(&mut poll_fd, 1, 100) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(PtyError::after_launch(error));
        }
        if ready == 0 {
            continue;
        }
        match master.read(&mut buffer) {
            Ok(0) => {}
            Ok(count) => {
                if output.len() < 131_072 {
                    let remaining = 131_072 - output.len();
                    output.push_str(&String::from_utf8_lossy(&buffer[..count.min(remaining)]));
                }
                if output.contains(receipt) {
                    // Match the documented interactive detach first, with a
                    // bounded direct-client fallback if Claude ignores Ctrl-Z.
                    let _ = std::io::Write::write_all(&mut master, b"\x1a");
                    let detach_deadline = Instant::now() + Duration::from_secs(2);
                    let grace = proof_deadline.map_or(detach_deadline, |deadline| detach_deadline.min(deadline));
                    let mut status = None;
                    while Instant::now() < grace {
                        if CANCEL_REQUESTED.load(Ordering::Relaxed) {
                            terminate_connector(&mut child);
                            return Ok(PtyOutput {
                                client_pid,
                                code: -1,
                                output,
                                timed_out: false,
                                cancelled: true,
                            });
                        }
                        if let Ok(Some(done)) = child.0.as_mut().expect("live connector").try_wait()
                        {
                            status = Some(done);
                            break;
                        }
                        let _ = drain_master(&mut master, &mut output, &mut buffer);
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let code = if let Some(status) = status {
                        status.code().unwrap_or(-1)
                    } else {
                        terminate_connector(&mut child);
                        0
                    };
                    child.0.take();
                    return Ok(PtyOutput {
                        client_pid,
                        code,
                        output,
                        timed_out: false,
                        cancelled: false,
                    });
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(PtyError::after_launch(error)),
        }
    }
}

#[cfg(windows)]
fn run_pty_until(
    argv: &[String],
    cwd: &str,
    timeout: f64,
    receipt: &str,
    target_pid: u32,
    proof_deadline: Option<Instant>,
) -> std::result::Result<PtyOutput, PtyError> {
    windows::run(argv, cwd, timeout, receipt, target_pid, proof_deadline)
}

#[cfg(unix)]
struct ChildGuard(Option<Child>);

#[cfg(unix)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill(); // Direct connector PID only; never its process group.
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn terminate_connector(child: &mut ChildGuard) {
    if let Some(process) = child.0.as_mut() {
        let _ = process.kill();
        let _ = process.wait();
    }
    child.0.take();
}

#[cfg(unix)]
fn drain_master(master: &mut File, output: &mut String, buffer: &mut [u8]) -> bool {
    loop {
        match master.read(buffer) {
            Ok(0) => return true,
            Ok(count) => {
                if output.len() < 131_072 {
                    let remaining = 131_072 - output.len();
                    output.push_str(&String::from_utf8_lossy(&buffer[..count.min(remaining)]));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_ENV: Mutex<()> = Mutex::new(());

    fn row(sid: &str, pid: u32, cwd: &str, state: &str, status: &str, kind: &str) -> String {
        serde_json::json!([{"sessionId":sid,"pid":pid,"cwd":cwd,"state":state,"status":status,"kind":kind}]).to_string()
    }

    #[test]
    fn observed_background_idle_row_accepts_busy_status() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            matching_background_pid(
                &row(
                    "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea",
                    std::process::id(),
                    cwd.to_str().unwrap(),
                    "done",
                    "busy",
                    "background"
                ),
                "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea",
                &cwd
            )
            .unwrap(),
            std::process::id()
        );
    }

    #[test]
    fn discovery_rejects_active_waiting_wrong_kind_duplicate_and_cwd() {
        let cwd = std::env::current_dir().unwrap();
        let sid = "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea";
        for output in [
            row(sid, 19, cwd.to_str().unwrap(), "running", "busy", "background"),
            row(sid, 19, cwd.to_str().unwrap(), "done", "busy", "interactive"),
            row(sid, 19, "/tmp", "done", "busy", "background"),
            serde_json::json!([{"sessionId":sid,"pid":19,"cwd":cwd,"state":"done","status":"busy","kind":"background","waitingFor":"question"}]).to_string(),
            format!("[{},{}]", row(sid, 19, cwd.to_str().unwrap(), "done", "busy", "background").trim_matches(['[',']']), row(sid, 20, cwd.to_str().unwrap(), "done", "busy", "background").trim_matches(['[',']'])),
        ] {
            assert!(matching_background_pid(&output, sid, &cwd).is_err(), "accepted {output}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn round19_exited_claude_pid_is_dead_before_it_is_reaped() {
        let mut child = Command::new("/bin/true").spawn().unwrap();
        let pid = child.id();
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
        // SAFETY: waitid writes to the provided siginfo_t. WNOWAIT leaves the exited child unreaped.
        let result = unsafe {
            libc::waitid(libc::P_PID, pid, info.as_mut_ptr(), libc::WEXITED | libc::WNOWAIT)
        };
        let alive = pid_alive(pid);
        child.wait().unwrap();
        assert_eq!(result, 0);
        assert!(!alive);
    }

    #[test]
    fn version_gate_and_message_id_gate_are_strict() {
        assert!(version_at_least("2.1.285 (Claude Code)", MIN_VERSION));
        assert!(version_at_least("Claude Code 2.2.0", MIN_VERSION));
        assert!(!version_at_least("2.1.284", MIN_VERSION));
        assert!(!version_at_least("2.1.285-beta.1", MIN_VERSION));
        assert!(!version_at_least("2.1..285", MIN_VERSION));
        assert!(!version_at_least("2.1", MIN_VERSION));
        assert!(!version_at_least("unknown", MIN_VERSION));
        assert!(valid_message_id("m0123456789"));
        assert!(!valid_message_id("/commands"));
    }

    #[test]
    fn target_gate_rejects_non_claude_t3_and_non_uuid_targets() {
        let cwd = std::env::current_dir().unwrap();
        let mut s = session(&cwd);
        s.id = "prefix".into();
        assert!(validate_target(&s).is_err());
        s.id = "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea".into();
        s.source = "t3code".into();
        assert!(validate_target(&s).is_err());
        s.source.clear();
        s.harness = "codex".into();
        assert!(validate_target(&s).is_err());
    }

    struct FakeRunner {
        agents: String,
        attached: PtyOutput,
        seen: Mutex<Vec<Vec<String>>>,
    }
    impl WakeRunner for FakeRunner {
        fn capture(
            &self,
            argv: &[String],
            _: &str,
            _: f64,
        ) -> std::result::Result<RunOutput, String> {
            self.seen.lock().unwrap().push(argv.to_vec());
            if argv.last().is_some_and(|arg| arg == "--version") {
                Ok(RunOutput {
                    code: 0,
                    stdout: "2.1.285 (Claude Code)".into(),
                    stderr: String::new(),
                    timed_out: false,
                })
            } else {
                Ok(RunOutput {
                    code: 0,
                    stdout: self.agents.clone(),
                    stderr: String::new(),
                    timed_out: false,
                })
            }
        }
        fn attach(
            &self,
            argv: &[String],
            _: &str,
            _: f64,
            _: &str,
            _: u32,
        ) -> std::result::Result<PtyOutput, PtyError> {
            self.seen.lock().unwrap().push(argv.to_vec());
            Ok(self.attached.clone())
        }
    }

    fn session(cwd: &Path) -> Session {
        Session::new(
            "claude",
            "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea",
            cwd.to_str().unwrap(),
            "/tmp/transcript.jsonl",
            "",
            0.0,
        )
    }

    #[test]
    fn attach_uses_only_fixed_nudge_and_exact_native_argv() {
        let _env = TEST_ENV.lock().unwrap();
        let cwd = std::env::current_dir().unwrap();
        let session = session(&cwd);
        let fake = FakeRunner {
            agents: row(
                &session.id,
                std::process::id(),
                cwd.to_str().unwrap(),
                "done",
                "busy",
                "background",
            ),
            attached: PtyOutput {
                client_pid: std::process::id() + 1,
                code: 0,
                output: format!(
                    "Sent your prompt to the background session ({}); opening it…",
                    &session.id[..8]
                ),
                timed_out: false,
                cancelled: false,
            },
            seen: Mutex::new(Vec::new()),
        };
        let prepared = PreparedWake {
            binary: "/usr/bin/claude".into(),
            session_id: session.id.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            target_pid: std::process::id(),
            _lock: OpenOptions::new().read(true).open("/dev/null").unwrap(),
        };
        assert_eq!(
            wake_with(&prepared, "m0123456789", &fake),
            WakeOutcome::PromptSent {
                client_pid: std::process::id() + 1,
                target_pid: std::process::id()
            }
        );
        let seen = fake.seen.lock().unwrap();
        let attach = seen.last().unwrap();
        assert_eq!(
            attach,
            &vec![
                "/usr/bin/claude",
                "--resume",
                &session.id,
                &fixed_nudge(&session.id, "m0123456789").unwrap()
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
        );
        assert!(!attach.iter().any(|arg| [
            "--bg",
            "--print",
            "--fork-session",
            "--dangerously-skip-permissions"
        ]
        .contains(&arg.as_str())));
    }

    #[test]
    fn explicit_delivery_denial_and_timeout_are_distinct() {
        let cwd = std::env::current_dir().unwrap();
        let id = "9b72c2f9-7c1e-4367-96bf-3851c6b5eeca";
        let prepared = PreparedWake {
            binary: "/usr/bin/claude".into(),
            session_id: id.into(),
            cwd: cwd.to_string_lossy().into_owned(),
            target_pid: std::process::id(),
            _lock: OpenOptions::new().read(true).open("/dev/null").unwrap(),
        };
        let target_pid = std::process::id();
        let base = row(
            id,
            target_pid,
            cwd.to_str().unwrap(),
            "done",
            "busy",
            "background",
        );
        let failed = FakeRunner {
            agents: base.clone(),
            attached: PtyOutput {
                client_pid: target_pid + 1,
                code: 1,
                output: concat!(
                    "\x1b7\x1b[r\x1b8\x1b[?25hThat\x1b[6Gsession\x1b[14Gis\x1b[17Grunning",
                    "\x1b[25Gin\x1b[28Gthe\x1b[32Gbackground\x1b[43G(9b72c2f9).",
                    "\x1b[55GYour\x1b[60Gprompt\x1b[67Gwas\r\r\n",
                    "not\x1b[5Gsent\x1b[10Gto\x1b[13Git:\x1b[17Ga\x1b[19Gprompt\x1b[26Gstarting",
                    "\x1b[35Gwith\x1b[40G/\x1b[42Gwould\x1b[48Grun\x1b[52Gas\x1b[55Ga",
                    "\x1b[57Gcommand\x1b[65Gthere.\r\r\n",
                )
                .into(),
                timed_out: false,
                cancelled: false,
            },
            seen: Mutex::new(Vec::new()),
        };
        assert!(matches!(
            wake_with(&prepared, "m0123456789", &failed),
            WakeOutcome::PromptNotSent { .. }
        ));
        let timeout = FakeRunner {
            agents: base,
            attached: PtyOutput {
                client_pid: target_pid + 1,
                code: -1,
                output: String::new(),
                timed_out: true,
                cancelled: false,
            },
            seen: Mutex::new(Vec::new()),
        };
        assert_eq!(
            wake_with(&prepared, "m0123456789", &timeout),
            WakeOutcome::TimedOut {
                client_pid: target_pid + 1,
                target_pid
            }
        );
    }

    #[test]
    fn pty_timeout_kills_only_connector_pid_and_is_bounded() {
        let argv = vec!["/bin/sh".into(), "-c".into(), "exec sleep 2".into()];
        let started = Instant::now();
        let target_pid = std::process::id();
        let out = run_pty(&argv, "/", 0.2, "never emitted", target_pid).unwrap();
        assert!(out.timed_out);
        assert_ne!(out.client_pid, target_pid);
        assert!(pid_alive(target_pid));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn pty_detach_grace_helper() {
        if std::env::var_os("EVERETT_TEST_PTY_GRACE_CHILD").is_none() { return; }
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let release = dir.path().join("release");
        let ready_thread = ready.clone();
        let release_thread = release.clone();
        let controller = std::thread::spawn(move || {
            let started = Instant::now();
            while !ready_thread.exists() {
                assert!(started.elapsed() < Duration::from_secs(2));
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(500));
            fs::write(release_thread, "go").unwrap();
        });
        let script = format!("stty -isig; touch '{}'; while [ ! -f '{}' ]; do sleep 0.01; done; printf 'receipt'; exec sleep 30", ready.display(), release.display());
        let started = Instant::now();
        let out = run_pty(&["/bin/sh".into(), "-c".into(), script], "/", 1.0, "receipt", std::process::id()).unwrap();
        controller.join().unwrap();
        assert!(out.output.contains("receipt") && !out.timed_out, "{out:?}");
        assert!(started.elapsed() >= Duration::from_millis(2400), "receipt must retain full two second detach grace");
    }

    #[test]
    fn ordinary_receipt_near_attach_limit_keeps_full_detach_grace() {
        let mut env: std::collections::HashMap<String, String> = std::env::vars().collect();
        env.insert("EVERETT_TEST_PTY_GRACE_CHILD".into(), "1".into());
        let out = run_capture(&[std::env::current_exe().unwrap().to_string_lossy().into_owned(),
            "--exact".into(), "claude_wake::tests::pty_detach_grace_helper".into(), "--nocapture".into()], None, &env, 8.0).unwrap();
        assert!(!out.timed_out && out.code == 0, "{out:?}");
    }

    #[test]
    fn pty_cancel_helper() {
        if std::env::var_os("EVERETT_TEST_PTY_CANCEL_CHILD").is_none() {
            return;
        }
        let pid = std::process::id();
        let signal = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            // SAFETY: target the isolated helper process, never the test runner.
            unsafe { libc::kill(pid as i32, libc::SIGINT) };
        });
        let out = run_pty(
            &["/bin/sh".into(), "-c".into(), "exec sleep 10".into()],
            "/",
            10.0,
            "never emitted",
            pid,
        )
        .unwrap();
        signal.join().unwrap();
        assert!(out.cancelled);
        assert!(pid_alive(pid));
    }

    #[test]
    fn pty_cancellation_cleans_connector_in_isolated_process() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "claude_wake::tests::pty_cancel_helper",
                "--nocapture",
            ])
            .env("EVERETT_TEST_PTY_CANCEL_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn nudge_uses_explicit_binary_and_only_generated_message_id() {
        let nudge = fixed_nudge("1f57ab77-c669-4bb6-9ac8-f9a9073de8ea", "m0123456789").unwrap();
        assert!(nudge.contains(" inbox --session 1f57ab77-c669-4bb6-9ac8-f9a9073de8ea --message m0123456789"));
        assert!(nudge.contains(" reply m0123456789"));
        assert!(nudge.contains("EVERETT_SESSION_ID=1f57ab77-c669-4bb6-9ac8-f9a9073de8ea EVERETT_HARNESS_NAME=claude "));
        assert!(!nudge.contains("raw request"));
        let relay_id = format!("relay-{}", "a".repeat(64));
        assert!(valid_message_id(&relay_id));
        assert!(fixed_nudge("1f57ab77-c669-4bb6-9ac8-f9a9073de8ea", &relay_id).unwrap().contains(&relay_id));
        assert!(!valid_message_id("relay-ABC"));
    }

    #[test]
    fn real_claude_home_lock_is_shared_across_everett_profiles() {
        let home = tempfile::tempdir().unwrap();
        let first = wake_lock_at(home.path(), "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea").unwrap();
        assert!(wake_lock_at(home.path(), "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea").is_err());
        drop(first);
    }
}
