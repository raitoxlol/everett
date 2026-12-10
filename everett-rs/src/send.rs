use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::adapters::{external, grok as grok_adapter, hermes};

use crate::error::{EverettError, Result};
use crate::proc::{ps_commands, run_capture, RunOutput};
use crate::session::{file_mtime, now, Session};
use crate::{cards, inbox, paths};
use crate::inbox::Recipient;
use crate::run_state::{Evidence, RunState};
use crate::execution::{child_env, ChildEnv, HeadlessCommand};
use crate::host::{caller_identity, caller_session_id};

pub struct SendResult {
    pub command: Vec<String>,
    pub reply: String,
}

/// Build the non-interactive resume command for a supported harness.
pub fn command_for(session: &Session, text: &str) -> Result<Vec<String>> {
    if session.id.is_empty() {
        return Err(EverettError::new(2, "The selected session has no session id."));
    }
    if text.trim().is_empty() {
        return Err(EverettError::new(2, "The request must not be empty."));
    }
    if external::is_external(&session.harness) {
        return Err(EverettError::new(
            2,
            "Registered external sessions are inbox-only; use --mode inbox. \
             No provider CLI resume or wake-up is available.",
        ));
    }
    if session.source == "t3code" {
        return Err(EverettError::new(
            2,
            "T3 Code owns this thread's resume point, so a CLI resume would fork it. \
             Use --mode ping to send an inbox nudge through the T3 CLI, or --mode inbox \
             to queue without waking the thread.",
        ));
    }
    match session.harness.as_str() {
        "claude" => Ok(vec!["claude".into(), "--resume".into(), session.id.clone(), "--print".into(), text.into()]),
        "codex" => Ok(vec!["codex".into(), "exec".into(), "--skip-git-repo-check".into(), "resume".into(), session.id.clone(), text.into()]),
        "omp" => Ok(vec!["omp".into(), "-r".into(), session.id.clone(), "-p".into(), text.into()]),
        "pi" => {
            if session.path.is_empty() {
                return Err(EverettError::new(2, "This Pi session has no session file to resume from."));
            }
            Ok(vec!["pi".into(), "--session".into(), session.path.clone(), "-p".into(), text.into()])
        }
        "hermes" => {
            // The plugin passes the calling profile. Refuse a resume that would drive
            // another profile unless the owner opted in; no profile set (outside Hermes)
            // keeps the historical behaviour.
            if let Some(message) = hermes::cross_profile_refusal(session) {
                return Err(EverettError::new(2, message));
            }
            if !session.source.is_empty() && !hermes::INTERACTIVE.contains(&session.source.as_str()) {
                return Err(EverettError::new(
                    2,
                    format!(
                        "Hermes {} sessions are list/route only: a CLI resume would not reach that \
                         chat. Talk to it on its own platform.",
                        session.source
                    ),
                ));
            }
            let profile = hermes_resume_profile(session);
            Ok(vec![
                "hermes".into(),
                "-p".into(),
                profile.into(),
                "chat".into(),
                "--resume".into(),
                session.id.clone(),
                "-Q".into(),
                "-q".into(),
                text.into(),
            ])
        }
        "grok" => Ok(vec!["grok".into(), "--resume".into(), session.id.clone(), "-p".into(), text.into()]),
        "muse" => Err(crate::capability::ControlError::unsupported_operation(
            "muse",
            crate::capability::Op::Resume,
            "muse exec --session-id only assigns a session id; muse resume is interactive and accepts no prompt",
        ).everett()),
        "devin" => Ok(vec!["devin".into(), "--resume".into(), session.id.clone(), "--print".into(), text.into()]),
        other => Err(EverettError::new(2, format!("Unsupported harness: {}", other))),
    }
}

pub const IDLE_QUIET: f64 = 60.0;
pub const IDLE_WAIT: f64 = 120.0;
pub const POLL: f64 = 5.0;

/// Busy = its id is in a live process, or its session file was written in the last IDLE_QUIET s.
pub fn is_busy(session: &Session, ps_out: &str, now: f64) -> bool {
    if !session.id.is_empty()
        && ps_out
            .lines()
            .any(|line| line.contains(&session.id) && crate::harness::binary_pattern().is_match(line))
    {
        return true;
    }
    let mtime = if session.harness == "hermes" || (session.harness == "devin" && session.path.ends_with(".db")) {
        session.last_active
    } else if session.harness == "grok" {
        let t = grok_adapter::activity(session.transcript_path());
        if t > 0.0 {
            t
        } else {
            session.last_active
        }
    } else {
        let t = file_mtime(session.transcript_path());
        if t > 0.0 {
            t
        } else {
            session.last_active
        }
    };
    now - mtime < IDLE_QUIET
}

pub fn wait_idle(session: &Session, wait: f64, poll: f64) -> bool {
    wait_idle_with(session, wait, poll, ps_commands, now, |d| {
        std::thread::sleep(std::time::Duration::from_secs_f64(d))
    })
}

pub fn wait_idle_with(
    session: &Session,
    wait: f64,
    poll: f64,
    ps: impl Fn() -> String,
    clock: impl Fn() -> f64,
    sleep: impl Fn(f64),
) -> bool {
    let deadline = clock() + wait;
    loop {
        if !is_busy(session, &ps(), clock()) {
            return true;
        }
        if clock() >= deadline {
            return false;
        }
        sleep(poll);
    }
}

fn missing_harness(harness: &str) -> EverettError {
    EverettError::new(5, format!("`{}` is not on PATH. Install its CLI, then run `everett doctor`.", harness))
}

pub(crate) fn validate_process_args<S: AsRef<str>>(harness: &str, args: &[S]) -> Result<()> {
    if args.iter().any(|arg| arg.as_ref().contains('\0')) {
        return Err(EverettError::new(5, format!("Could not start {}: nul byte found in provided data", harness)));
    }
    Ok(())
}

pub(crate) fn require_harness_launcher(harness: &str, cwd: &str, env: &ChildEnv) -> Result<()> {
    let input_cwd = if cwd.is_empty() { "." } else { cwd };
    let cwd = std::path::absolute(input_cwd)
        .map_err(|error| EverettError::new(2, format!("Cannot resolve working directory {input_cwd:?}: {error}")))?;
    let default_path = if cfg!(windows) { "" } else { "/bin:/usr/bin" };
    let path = env.get("PATH").cloned().unwrap_or_else(|| OsString::from(default_path));
    crate::proc::which_in_os(OsStr::new(harness), &path, &cwd, env.get("PATHEXT").map(OsString::as_os_str))
        .ok_or_else(|| missing_harness(harness))?;
    Ok(())
}

pub(crate) fn resume_command(
    session: &Session,
    text: &str,
    env: Option<&ChildEnv>,
) -> Result<Vec<String>> {
    let child;
    let env = match env {
        Some(env) => env,
        None => {
            child = child_env(&HashMap::new());
            &child
        }
    };
    let mut command = command_for(session, text)?;
    validate_process_args(&session.harness, &command)?;
    let invalid_cwd = || EverettError::new(2, "Resume requires the existing working directory recorded for this session.");
    let cwd = std::path::absolute(if session.cwd.is_empty() { "." } else { &session.cwd })
        .map_err(|_| invalid_cwd())?;
    command[0] = crate::proc::which_in(
        &command[0],
        env.get("PATH").and_then(|value| value.to_str()).unwrap_or(if cfg!(windows) { "" } else { "/bin:/usr/bin" }),
        &cwd,
        env.get("PATHEXT").and_then(|value| value.to_str()),
    ).ok_or_else(|| EverettError::new(5, format!(
        "`{}` is not on PATH in the session working directory. Install its CLI, then run `everett doctor`.", command[0]
    )))?;
    if !cwd.is_dir() {
        return Err(invalid_cwd());
    }
    verify_hermes_resume(session, env)?;
    Ok(command)
}

fn hermes_resume_profile(session: &Session) -> &str {
    if session.profile.is_empty() { "default" } else { &session.profile }
}

pub(crate) fn verify_hermes_resume(session: &Session, env: &ChildEnv) -> Result<()> {
    if session.harness != "hermes" {
        return Ok(());
    }
    selected_inbox_recipient(session)?;
    let database = hermes::resume_database(hermes_resume_profile(session), Path::new(&session.cwd), env);
    let profile = hermes::inbox_profile_at(&database, &session.id)
        .map_err(|error| EverettError::new(4, error.message))?;
    if let Some(profile) = profile {
        let current = profile.installation()?;
        if Some(current) == session.hermes_installation
            && Path::new(&session.path).canonicalize().is_ok_and(|path| path == profile.database())
        {
            return Ok(());
        }
    }
    Err(EverettError::new(4, format!(
        "Cannot verify the Hermes installation selected for {:?}. Select the current session again or use --mode inbox for generation-bound delivery.",
        session.id,
    )))
}

pub(crate) fn stderr_tail(stderr: &str, limit: usize) -> String {
    stderr.trim().chars().rev().take(limit).collect::<String>().chars().rev().collect()
}

fn require_idle(session: &Session, wait: f64) -> Result<()> {
    if wait_idle(session, wait, POLL) {
        return Ok(());
    }
    Err(EverettError::new(
        4,
        format!(
            "Target session stayed busy for {}s; nothing was sent. \
             Use `everett route` for a manual resume command.",
            crate::fmt::g(wait)
        ),
    ))
}

type Runner = dyn Fn(&[String], Option<&str>, &ChildEnv, f64) -> std::result::Result<RunOutput, String>;

/// Wait for the session to go idle (up to `wait` s), resume it, capture its reply.
pub fn send(
    session: &Session,
    text: &str,
    timeout: f64,
    wait: f64,
    env: Option<&ChildEnv>,
) -> Result<SendResult> {
    send_with(session, text, timeout, wait, env, &run_capture)
}

pub fn send_with(
    session: &Session,
    text: &str,
    timeout: f64,
    wait: f64,
    env: Option<&ChildEnv>,
    runner: &Runner,
) -> Result<SendResult> {
    send_with_for(session, text, timeout, wait, env, runner, Recipient::caller(&caller_identity()))
}

pub fn send_for(
    session: &Session,
    text: &str,
    timeout: f64,
    wait: f64,
    env: Option<&ChildEnv>,
    caller: Option<&str>,
) -> Result<SendResult> {
    send_for_recipient(session, text, timeout, wait, env, Recipient::caller_as(&caller_identity(), caller, None))
}

pub(crate) fn send_for_recipient(
    session: &Session,
    text: &str,
    timeout: f64,
    wait: f64,
    env: Option<&ChildEnv>,
    caller: Recipient<'_>,
) -> Result<SendResult> {
    send_with_for(
        session,
        text,
        timeout,
        wait,
        env,
        &run_capture,
        caller,
    )
}

fn resume_process_error(harness: &str, code: i32, stderr: &str) -> EverettError {
    let detail = stderr_tail(stderr, 2000);
    if !detail.is_empty() {
        let mut detail = detail;
        if harness == "codex"
            && (detail.to_lowercase().contains("interrupted system call")
                || detail.to_lowercase().contains("os error 4"))
        {
            detail.push_str(
                ". Delivery is unconfirmed; check the target session before retrying. For an open session with Everett hooks, use inbox delivery.",
            );
        }
        return EverettError::process_exit(6, format!("{} exited {}: {}", harness, code, detail), code);
    }
    EverettError::process_exit(6, format!("{} exited with status {}.", harness, code), code)
}

fn send_with_for(
    session: &Session,
    text: &str,
    timeout: f64,
    wait: f64,
    env: Option<&ChildEnv>,
    runner: &Runner,
    caller: Recipient<'_>,
) -> Result<SendResult> {
    require_local_prompt_for(caller)?;
    let mut child = env.cloned().unwrap_or_else(|| child_env(&HashMap::new()));
    let command = resume_command(session, text, Some(&child))?;
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(EverettError::new(2, "--timeout must be a finite number greater than zero."));
    }
    require_idle(session, wait)?;
    if let Some(home) = &session.codex_home {
        child.insert("CODEX_HOME".into(), home.as_os_str().to_owned());
    }
    // Hermes opens the database itself. Check again after waiting, as close to
    // launching it as possible.
    verify_hermes_resume(session, &child)?;
    let result = runner(&command, Some(&session.cwd), &child, timeout)
        .map_err(|e| EverettError::new(5, format!("Could not start {}: {}", session.harness, e)))?;
    if result.timed_out {
        return Err(EverettError::new(
            5,
            format!("{} did not reply within {}s.", session.harness, crate::fmt::g(timeout)),
        ));
    }
    if result.code != 0 {
        return Err(resume_process_error(&session.harness, result.code, &result.stderr));
    }
    Ok(SendResult {
        command: display_resume_command(session, command),
        reply: result.stdout.trim().to_string(),
    })
}

fn display_resume_command(session: &Session, mut command: Vec<String>) -> Vec<String> {
    if session.harness == "codex" {
        command[0] = session.harness.clone();
    }
    command
}

fn resume_preview(session: &Session, text: &str) -> Result<Option<Vec<String>>> {
    let command = resume_command(session, text, None)?;
    Ok(Some(display_resume_command(session, command)))
}

pub struct SpawnResult {
    pub command: Vec<String>,
    pub reply: String,
    pub session_id: String,
    pub harness: String,
    pub cwd: String,
}

/// Environment for forwarding, subject to the inbox hop policy.
pub fn hop_env() -> Result<ChildEnv> {
    hop_env_for(None)
}

pub fn hop_env_for(caller: Option<&str>) -> Result<ChildEnv> {
    hop_env_for_recipient(Recipient::caller_as(&caller_identity(), caller, None))
}

pub(crate) fn hop_env_for_recipient(caller: Recipient<'_>) -> Result<ChildEnv> {
    caller.require_sender()?;
    let hops = caller_hops_for_recipient(caller)?;
    if let Some(limit) = inbox::hop_limit().filter(|l| hops >= *l) {
        return Err(EverettError::new(
            7,
            format!(
                "Hop limit reached ({}/{}): this request was already forwarded {} times between \
                 sessions. Answer it here instead of forwarding again.",
                hops, limit, hops
            ),
        ));
    }
    let mut extra = HashMap::new();
    extra.insert("EVERETT_HOPS".into(), (hops + 1).to_string());
    Ok(child_env(&extra))
}

pub fn current_hops() -> i64 {
    std::env::var("EVERETT_HOPS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// EVERETT_HOPS plus the highest hop take() delivered to the calling live session,
/// so a live session can't forward forever just because its env hop count is 0.
pub fn caller_hops() -> Result<i64> {
    caller_hops_for(None)
}

pub fn caller_hops_for(caller: Option<&str>) -> Result<i64> {
    caller_hops_for_recipient(Recipient::caller_as(&caller_identity(), caller, None))
}

pub(crate) fn caller_hops_for_recipient(caller: Recipient<'_>) -> Result<i64> {
    let context = inbox::relay_context_for(caller)?;
    Ok(caller_hops_with_context(caller, context.as_ref()))
}

pub(crate) fn remote_hops(caller: Recipient<'_>, context: Option<&Map<String, Value>>) -> Result<i64> {
    let hops = caller_hops_with_context(caller, context).max(0);
    let cap = inbox::hop_limit().unwrap_or(inbox::WIRE_MAX_HOPS).min(inbox::WIRE_MAX_HOPS);
    if hops >= cap {
        return Err(EverettError::new(7, format!("cross-device hop limit reached (maximum {cap})")));
    }
    Ok(hops + 1)
}

fn caller_hops_with_context(caller: Recipient<'_>, context: Option<&Map<String, Value>>) -> i64 {
    current_hops().max(inbox::session_hops_for(caller)).max(
        context.and_then(|message| message.get("hops").and_then(Value::as_i64)).unwrap_or(0),
    )
}

/// Never promote remote agent data into a harness's owner prompt.
pub fn require_local_prompt(caller: Option<&str>) -> Result<()> {
    require_local_prompt_for(Recipient::caller_as(&caller_identity(), caller, None))
}

pub(crate) fn require_local_prompt_for(caller: Recipient<'_>) -> Result<()> {
    caller.require_sender()?;
    if inbox::relay_context_for(caller)?.is_some() {
        return Err(EverettError::new(2,
            "Remote-derived callers are inbox-only; resume/spawn would promote agent data to an owner prompt."));
    }
    Ok(())
}

pub fn guard_delivery(mode: &str, spawn: bool, caller: Option<&str>) -> Result<()> {
    guard_delivery_for(mode, spawn, Recipient::caller_as(&caller_identity(), caller, None))
}

pub(crate) fn guard_delivery_for(mode: &str, spawn: bool, caller: Recipient<'_>) -> Result<()> {
    if spawn || mode == "resume" {
        require_local_prompt_for(caller)?;
    }
    Ok(())
}

pub fn refuse_self(session: &Session, caller: Option<&str>) -> Result<()> {
    let caller = caller.map(|c| c.to_string()).unwrap_or_else(caller_session_id);
    if !caller.is_empty()
        && !session.id.is_empty()
        && (session.id == caller || session.id.starts_with(&caller) || caller.starts_with(&session.id))
    {
        return Err(EverettError::new(2, "Refusing to send to the calling session itself."));
    }
    Ok(())
}

/// Find the session a spawn just created: parse the harness output, else rescan its store.
fn new_session_id(harness: &str, cwd: &str, since: f64, output: &str) -> String {
    static RE1: OnceLock<Regex> = OnceLock::new();
    static RE2: OnceLock<Regex> = OnceLock::new();
    let re1 = RE1.get_or_init(|| Regex::new(r"session id:\s*([0-9a-fA-F-]{36})").unwrap());
    let re2 = RE2.get_or_init(|| Regex::new(r#""thread_id"\s*:\s*"([^"]+)""#).unwrap());
    if let Some(m) = re1.captures(output).or_else(|| re2.captures(output)) {
        return m[1].to_string();
    }
    let scan = crate::adapters::scan(harness, 1.0);
    let mut fresh: Vec<Session> = scan
        .into_iter()
        .filter(|s| {
            s.last_active >= since - 1.0
                && (cwd.is_empty()
                    || paths::realpath(Path::new(if s.cwd.is_empty() { "/" } else { &s.cwd }))
                        == paths::realpath(Path::new(cwd)))
        })
        .collect();
    fresh.sort_by(|a, b| b.last_active.partial_cmp(&a.last_active).unwrap_or(std::cmp::Ordering::Equal));
    fresh.first().map(|s| s.id.clone()).unwrap_or_default()
}

/// Start a NEW headless session in `cwd`, wait for its reply, return it with the new session id.
pub fn spawn(
    harness: &str,
    text: &str,
    cwd: &str,
    timeout: f64,
    env: Option<&ChildEnv>,
) -> Result<SpawnResult> {
    spawn_for(harness, text, cwd, timeout, env, None)
}

pub fn spawn_for(
    harness: &str,
    text: &str,
    cwd: &str,
    timeout: f64,
    env: Option<&ChildEnv>,
    caller: Option<&str>,
) -> Result<SpawnResult> {
    spawn_for_recipient(harness, text, cwd, timeout, env, Recipient::caller_as(&caller_identity(), caller, None))
}

fn spawn_process_error(harness: &str, code: i32, stderr: &str) -> EverettError {
    let detail = stderr_tail(stderr, 2000);
    if !detail.is_empty() {
        EverettError::process_exit(6, format!("{} exited {}: {}", harness, code, detail), code)
    } else {
        EverettError::process_exit(6, format!("{} exited {}.", harness, code), code)
    }
}

pub(crate) fn spawn_for_recipient(
    harness: &str,
    text: &str,
    cwd: &str,
    timeout: f64,
    env: Option<&ChildEnv>,
    caller: Recipient<'_>,
) -> Result<SpawnResult> {
    require_local_prompt_for(caller)?;
    if !Path::new(cwd).is_dir() {
        return Err(EverettError::new(2, format!("Directory does not exist: {}", cwd)));
    }
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(EverettError::new(2, "--timeout must be a finite number greater than zero."));
    }
    let mut session_id = if harness == "claude" || harness == "grok" {
        uuid::Uuid::new_v4().to_string()
    } else {
        String::new()
    };
    let prepared = HeadlessCommand::new(harness, text, &session_id)?;
    validate_process_args(harness, &prepared.argv)?;
    let child = env.cloned().unwrap_or_else(|| child_env(&HashMap::new()));
    require_harness_launcher(harness, cwd, &child)?;
    let command = prepared.argv.clone();
    let started = now();
    let result = run_capture(&command, Some(cwd), &child, timeout)
        .map_err(|e| EverettError::new(5, format!("Could not start {}: {}", harness, e)))?;
    if result.timed_out {
        return Err(EverettError::new(5, format!("{} did not reply within {}s.", harness, crate::fmt::g(timeout))));
    }
    if result.code != 0 {
        return Err(spawn_process_error(harness, result.code, &result.stderr));
    }
    let reply = prepared.output().map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty()).unwrap_or_else(|| result.stdout.trim().to_string());
    drop(prepared);
    if session_id.is_empty() {
        session_id = new_session_id(harness, cwd, started, &format!("{}{}", result.stdout, result.stderr));
    }
    if !session_id.is_empty() {
        crate::spawn_history::record(harness, &session_id, cwd, text);
    }
    Ok(SpawnResult {
        command,
        reply,
        session_id,
        harness: harness.to_string(),
        cwd: cwd.to_string(),
    })
}


pub const MODES: &[&str] = &["ping", "auto", "resume", "inbox"];
pub fn inbox_hooked(harness: &str) -> bool {
    crate::capability::spec(harness).map(|spec| spec.hooked).unwrap_or(false)
}

/// A harness process is attached to this session right now (its TUI is open or it is mid-run).
pub fn attached(session: &Session, ps_out: Option<&str>) -> bool {
    if inbox::live(&session.id).is_some() {
        return true;
    }
    let ps = ps_out.map(|p| p.to_string()).unwrap_or_else(ps_commands);
    !session.id.is_empty()
        && ps
            .lines()
            .any(|line| line.contains(&session.id) && crate::harness::binary_pattern().is_match(line))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PingTransport {
    InboxOnly,
    T3,
    OmpExtension,
    /// The Hermes plugin's live-wake watcher in the host process holding this session.
    HermesWake,
    /// An armed `asyncRewake` watcher hook in an interactive Claude Code session.
    ClaudeRewake,
    /// `codex queue` for a Codex thread open in a live TUI.
    CodexQueue,
    /// The Everett Pi extension's wake watcher, which starts a turn with `pi.sendMessage`.
    PiWake,
    Attached,
    Headless,
}

pub fn ping_transport(session: &Session, ps_out: Option<&str>) -> PingTransport {
    ping_transport_until(session, ps_out, None)
}

fn ping_transport_until(session: &Session, ps_out: Option<&str>, deadline: Option<Instant>) -> PingTransport {
    if external::is_external(&session.harness) {
        PingTransport::InboxOnly
    } else if crate::capability::session_is_t3_bound(session) {
        PingTransport::T3
    } else if session.harness == "hermes"
        && session.hermes_installation.is_some()
        && hermes::cross_profile_refusal(session).is_none()
        && inbox::wake_armed(&session.id, "hermes")
    {
        PingTransport::HermesWake
    } else if session.harness == "claude" && crate::rewake::armed(&session.id) {
        PingTransport::ClaudeRewake
    } else if session.harness == "pi" && crate::rewake::armed_for(&session.id, "pi") {
        PingTransport::PiWake
    } else if session.harness == "hermes"
        && (session.hermes_installation.is_none()
            || (!session.source.is_empty() && !hermes::INTERACTIVE.contains(&session.source.as_str())))
    {
        PingTransport::InboxOnly
    } else if crate::capability::wake_transport_kind(&session.harness) == crate::capability::WakeTransportKind::OmpWatcher
        && crate::omp_wake::available(session) {
        PingTransport::OmpExtension
    } else if session.harness == "codex"
        && !attached(session, ps_out)
        && crate::registry::session_process(session, ps_out)
        && crate::codex_queue::supported(deadline)
    {
        // A TUI started as plain `codex` carries no session ID in its argv and, until its hooks
        // are trusted, writes no live record; a busy-looking session would refuse a headless
        // resume, so queue the nudge for it instead.
        PingTransport::CodexQueue
    } else if attached(session, ps_out) {
        if session.harness == "hermes" {
            PingTransport::InboxOnly
        } else if session.harness == "codex" && crate::codex_queue::supported(deadline) {
            PingTransport::CodexQueue
        } else {
            PingTransport::Attached
        }
    } else {
        PingTransport::Headless
    }
}

impl PingTransport {
    pub fn name(self) -> &'static str {
        match self {
            Self::InboxOnly => "inbox",
            Self::T3 => "t3",
            Self::OmpExtension => "omp-extension",
            Self::HermesWake => "hermes-wake",
            Self::ClaudeRewake => "claude-rewake",
            Self::CodexQueue => "codex-queue",
            Self::PiWake => "pi-wake",
            Self::Attached => "claude-bg",
            Self::Headless => "resume",
        }
    }

    pub(crate) fn preview_command(self, session: &Session, text: &str) -> Result<Option<Vec<String>>> {
        match self {
            Self::Headless => resume_preview(session, text),
            Self::Attached => {
                crate::claude_wake::preflight(session)?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}

pub fn delivery_mode(session: &Session, mode: &str, ps_out: Option<&str>) -> Result<String> {
    delivery_mode_for(session, mode, ps_out, None)
}

pub fn delivery_mode_for(
    session: &Session,
    mode: &str,
    ps_out: Option<&str>,
    caller: Option<&str>,
) -> Result<String> {
    Ok(delivery_for(session, mode, ps_out, Recipient::caller_as(&caller_identity(), caller, None))?.mode().to_owned())
}

pub(crate) enum Delivery {
    Inbox,
    Ping {
        transport: PingTransport,
        binding: Option<inbox::t3_dispatch::Binding>,
    },
    Resume,
}

impl Delivery {
    pub(crate) fn mode(&self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Ping { .. } => "ping",
            Self::Resume => "resume",
        }
    }

    pub(crate) fn validate_inbox_target(&self, session: &Session) -> Result<()> {
        let uses_local_inbox = match self {
            Self::Inbox => !external::is_external(&session.harness)
                || external::device_target(&session.id).is_none(),
            Self::Ping { transport, .. } => matches!(
                transport, PingTransport::T3 | PingTransport::Attached | PingTransport::OmpExtension
                    | PingTransport::HermesWake | PingTransport::ClaudeRewake | PingTransport::CodexQueue | PingTransport::PiWake
            ),
            Self::Resume => false,
        };
        if uses_local_inbox {
            local_inbox_target(session)?;
        }
        Ok(())
    }

    pub(crate) fn preview_command(&self, session: &Session, text: &str) -> Result<Option<Vec<String>>> {
        match self {
            Self::Inbox => Ok(None),
            Self::Ping { transport, .. } => transport.preview_command(session, text),
            Self::Resume => resume_preview(session, text),
        }
    }
}

pub(crate) fn delivery_for(
    session: &Session, mode: &str, ps_out: Option<&str>, caller: Recipient<'_>,
) -> Result<Delivery> {
    delivery_for_until(session, mode, ps_out, caller, None)
}

pub(crate) fn delivery_for_until(
    session: &Session, mode: &str, ps_out: Option<&str>, caller: Recipient<'_>, deadline: Option<Instant>,
) -> Result<Delivery> {
    if !MODES.contains(&mode) {
        return Err(EverettError::new(2, format!("--mode must be one of {}.", MODES.join(", "))));
    }
    guard_delivery_for(mode, false, caller)?;
    let remote_derived = inbox::relay_context_for(caller)?.is_some();
    if session.harness == "hermes" {
        selected_inbox_recipient(session)?;
    }
    if mode == "inbox" {
        return Ok(Delivery::Inbox);
    }
    if mode == "resume" {
        if external::is_external(&session.harness) {
            return Err(EverettError::new(
                2,
                "Registered external sessions are inbox-only; use --mode inbox. \
                 No provider CLI resume or wake-up is available.",
            ));
        }
        return Ok(if remote_derived { Delivery::Inbox } else { Delivery::Resume });
    }
    if mode == "ping" {
        require_local_prompt_for(caller)?;
    }
    let transport = if remote_derived {
        PingTransport::InboxOnly
    } else {
        ping_transport_until(session, ps_out, deadline)
    };
    if transport == PingTransport::T3 {
        require_local_prompt_for(caller)?;
        let binding = crate::t3_wake::validate_binding(session)?;
        return Ok(Delivery::Ping { transport, binding: Some(binding) });
    }
    if mode == "ping" {
        if external::is_external(&session.harness) && external::device_target(&session.id).is_some() {
            return Err(EverettError::new(4, "No immediate remote ping transport. Nothing was queued. Use --mode inbox for remote delivery."));
        }
        if ping_falls_back(session, transport) {
            return Ok(Delivery::Inbox);
        }
        return Ok(Delivery::Ping { transport, binding: None });
    }
    if matches!(transport, PingTransport::OmpExtension | PingTransport::HermesWake | PingTransport::ClaudeRewake | PingTransport::CodexQueue | PingTransport::PiWake) && !remote_derived {
        return Ok(Delivery::Ping { transport, binding: None });
    }
    if remote_derived || transport != PingTransport::Headless {
        return Err(EverettError::new(
            4,
            format!(
                "Automatic delivery cannot ping or wake [{}] {}. Nothing was queued. \
                 Use --to {} --mode inbox (MCP to={:?}, mode=\"inbox\") to explicitly queue for hooks or polling. \
                 A local terminal user can use --wake for one exact verified Claude background session.",
                session.harness, session.id, session.id, session.id,
            ),
        ));
    }
    Ok(Delivery::Resume)
}

/// True when a ping has no live path to this session and should queue in its local inbox as the
/// fallback instead of refusing: no wake transport at all (registered external agents, Hermes
/// sessions without an armed watcher, other harnesses' open sessions), or an attached session
/// whose harness has no native nudge. The caller reports the fallback with
/// [`mark_ping_fallback`], so the receipt says the request was queued, not pinged.
fn ping_falls_back(session: &Session, transport: PingTransport) -> bool {
    match transport {
        PingTransport::InboxOnly => true,
        PingTransport::Attached => crate::capability::wake_transport_kind(&session.harness)
            != crate::capability::WakeTransportKind::ClaudeNative,
        // Muse cannot take a prompt through a headless resume.
        PingTransport::Headless => session.harness == "muse",
        _ => false,
    }
}

pub const PING_INBOX_FALLBACK_NOTE: &str = "Not pinged: no armed live wake for this Hermes session right now, so the request was queued in its inbox as the fallback. If its Hermes host is starting, the plugin wakes the session as soon as the host can start turns; otherwise the message surfaces on the session's next turn.";

/// Why a ping to `session` queued instead of pinging, and when the recipient will see it.
pub fn ping_fallback_note(session: &Session) -> String {
    if session.harness == "hermes" {
        return PING_INBOX_FALLBACK_NOTE.to_owned();
    }
    let pickup = match session.harness.as_str() {
        "claude" | "codex" | "muse" => "its Everett hooks surface it at the session's next prompt or tool call, or it reads `everett_inbox`",
        "grok" => "Grok CLI surfaces it at the session's next tool call (PostToolUse), or it reads `everett_inbox`",
        "omp" => "the OMP extension surfaces it at the next agent start or tool result, or it reads `everett_inbox`",
        h if external::is_external(h) => "the agent reads it through MCP `everett_inbox` when it next polls; an owner webhook rule, if configured, can start that run",
        _ => "the session reads it with `everett_inbox`",
    };
    format!(
        "Not pinged: Everett has no live ping path to this {} session right now, so the request was queued in its inbox as the fallback; {pickup}. Delivery is not confirmed until pickup.",
        session.harness,
    )
}

/// Mark an inbox result as the ping fallback: queued, not pinged, with the reason.
pub fn mark_ping_fallback(out: &mut Map<String, Value>, session: &Session) {
    out.insert("fallback".into(), json!("inbox"));
    out.insert("requested_mode".into(), json!("ping"));
    // An owner webhook that accepted the nudge is the external agent's real ping path.
    let webhook_accepted = out.get("webhook").and_then(|w| w.get("state")).and_then(Value::as_str) == Some("accepted");
    out.insert("transport".into(), json!(if webhook_accepted { "webhook" } else { "inbox" }));
    out.insert("pinged".into(), json!(webhook_accepted));
    let note = if webhook_accepted {
        "Pinged through the owner webhook: it returned HTTP 200, so a routine run was accepted. The request waits in the agent's inbox; consumption and reply are not confirmed.".to_owned()
    } else {
        ping_fallback_note(session)
    };
    out.insert("note".into(), json!(note));
}

pub fn ping_as(
    session: &Session,
    text: &str,
    timeout: f64,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<Map<String, Value>> {
    ping_with_binding(session, text, timeout, caller, caller_harness, None).map_err(|failure| failure.error)
}

pub(crate) struct PingFailure {
    pub error: EverettError,
    retained_message_id: Option<String>,
}

impl PingFailure {
    pub(crate) fn recovery_receipt(&self) -> Option<Map<String, Value>> {
        if let Some(code) = self.error.process_exit {
            let evidence = [Evidence::ProcessExited { code }];
            return Some(Map::from_iter([
                ("error".into(), json!(self.error.message)),
                ("state".into(), json!(RunState::fold_evidence(&evidence).unwrap())),
                ("exit_code".into(), json!(code)),
            ]));
        }
        let message_id = self.retained_message_id.as_deref()?;
        let evidence = [Evidence::Queued { message_id: message_id.into() }];
        Some(Map::from_iter([
            ("message_id".into(), json!(message_id)),
            ("state".into(), json!(RunState::fold_evidence(&evidence).unwrap())),
            ("dispatch_state".into(), json!("dispatch_unconfirmed")),
            ("error".into(), json!(self.error.message)),
        ]))
    }
}

impl From<EverettError> for PingFailure {
    fn from(error: EverettError) -> Self {
        Self { error, retained_message_id: None }
    }
}

pub(crate) fn validate_ping(text: &str, timeout: f64) -> Result<()> {
    if text.trim().is_empty() || text.len() > crate::peer::BODY_CAP || !timeout.is_finite() || timeout <= 0.0 {
        return Err(EverettError::new(2, "Ping requires non-empty text within 64 KiB and a positive finite timeout"));
    }
    Ok(())
}

pub(crate) struct PreparedPing {
    transport: PingTransport, attached: Option<crate::claude_wake::PreparedWake>,
}

/// Resolve the immediate target kind without queueing.
pub(crate) fn prepare_ping_target(
    session: &Session, caller: Recipient<'_>,
) -> Result<PingTransport> {
    match delivery_for(session, "ping", None, caller)? {
        Delivery::Ping { transport, .. } => Ok(transport),
        // The ping falls back to the inbox; ping_execute queues it and marks the receipt.
        Delivery::Inbox => Ok(PingTransport::InboxOnly),
        Delivery::Resume => Err(EverettError::new(4, "No immediate ping transport for this session. Nothing was queued. Use --mode inbox only for legacy hooks/polling.")),
    }
}

/// Validate ping input and resolve the attachable native target after caller policy has passed.
pub(crate) fn prepare_ping(session: &Session, text: &str, timeout: f64, transport: PingTransport, caller_harness: Option<&str>) -> Result<PreparedPing> {
    validate_ping(text, timeout)?;
    if transport == PingTransport::OmpExtension && caller_harness.is_some_and(external::is_external) {
        return Err(EverettError::new(2, "External callers are inbox-only."));
    }
    if matches!(transport, PingTransport::T3 | PingTransport::Attached | PingTransport::OmpExtension | PingTransport::ClaudeRewake | PingTransport::CodexQueue | PingTransport::PiWake) {
        local_inbox_target(session)?;
    }
    if transport == PingTransport::Headless {
        resume_command(session, text, None)?;
        require_idle(session, 0.0)?;
    }
    if transport == PingTransport::Attached {
        // An open Claude session that is not a verified background agent has no native nudge;
        // the ping queues in its inbox as the fallback.
        return Ok(match crate::claude_wake::prepare(session) {
            Ok(prepared) => PreparedPing { transport, attached: Some(prepared) },
            Err(_) => PreparedPing { transport: PingTransport::InboxOnly, attached: None },
        });
    }
    Ok(PreparedPing { transport, attached: None })
}

pub(crate) struct PingOutcome {
    pub(crate) receipt: Map<String, Value>, pub(crate) evidence: Vec<Evidence>,
}

fn inbox_evidence(out: &Map<String, Value>) -> Vec<Evidence> {
    let mut evidence = Vec::new();
    if let Some(message_id) = out.get("message_id").and_then(Value::as_str).filter(|id| !id.is_empty()) {
        evidence.push(Evidence::Queued { message_id: message_id.into() });
    }
    if out.get("delivered").and_then(Value::as_bool) == Some(true) {
        evidence.push(Evidence::InboxPickup);
    }
    evidence
}

pub(crate) fn ping_with_binding(
    session: &Session, text: &str, timeout: f64, caller: Option<&str>, caller_harness: Option<&str>,
    binding: Option<&inbox::t3_dispatch::Binding>,
) -> std::result::Result<Map<String, Value>, PingFailure> {
    ping_execute(session, text, timeout, caller, caller_harness, binding, None).map(|outcome| outcome.receipt)
}

pub(crate) fn ping_execute(
    session: &Session, text: &str, timeout: f64, caller: Option<&str>, caller_harness: Option<&str>,
    binding: Option<&inbox::t3_dispatch::Binding>, prepared_ping: Option<&PreparedPing>,
) -> std::result::Result<PingOutcome, PingFailure> {
    let identity = caller_identity();
    let caller_recipient = Recipient::caller_as(&identity, caller, caller_harness);
    require_local_prompt_for(caller_recipient)?;
    refuse_self(session, caller)?;
    validate_ping(text, timeout)?;
    let transport = prepared_ping.map(|prepared| prepared.transport).unwrap_or_else(|| ping_transport(session, None));
    if transport == PingTransport::T3 {
        let resolved;
        let binding = match binding {
            Some(binding) => binding,
            None => {
                resolved = crate::t3_wake::validate_binding(session)?;
                &resolved
            }
        };
        let mut out = send_inbox_with_options(session, text, caller, caller_harness, InboxOptions {
            wait: 0.0, poll: 1.0, key: None, t3_binding: Some(binding), local_only: false,
            dispatch_local_webhook: true, ping_wake: false,
        })?;
        let mid = out.get("message_id").and_then(Value::as_str).unwrap_or("").to_string();
        let mid = mid.as_str();
        let receipt = crate::t3_wake::wake_bound(binding, session, mid).map_err(|failure| {
            let (status, retry) = if caller.is_some() {
                (format!("everett_status(message_id={mid:?})"), format!("everett_retry(message_id={mid:?})"))
            } else {
                (format!("everett status {mid}"), format!("everett retry {mid}"))
            };
            let recovery = if failure.retryable {
                format!(" If it's still queued, use `{retry}` to nudge the same request.")
            } else {
                " Check the original T3 thread before any further dispatch.".to_owned()
            };
            let error = EverettError::new(4, format!(
                "Immediate T3 ping not confirmed: {}. Inbox message {mid} remains recorded and may have been read. Check `{status}`.{recovery} Do not blindly retry with a new send.",
                failure.error.message,
            ));
            PingFailure { error, retained_message_id: Some(mid.to_owned()) }
        })?;
        out.insert("wake".into(), json!({"state":"prompt_sent","transport":"t3","thread_id":binding.thread,"receipt":receipt}));
        out.insert("mode".into(), json!("ping"));
        out.insert("pinged".into(), json!(true));
        let picked_up = inbox::done_ids(&session.id).contains(mid);
        out.insert("delivered".into(), json!(picked_up));
        out.insert("queued".into(), json!(!picked_up));
        out.remove("pickup");
        out.remove("poll_session_id");
        out.remove("pickup_note");
        let confirmation = if picked_up { "Pickup is confirmed; reply is not confirmed." } else { "consumption and reply are not confirmed." };
        out.insert("note".into(), json!(format!("T3 accepted the inbox nudge for a new or queued turn. The durable inbox is retained; {confirmation}")));
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    let delivery = delivery_for(session, "ping", None, caller_recipient)?;
    if transport == PingTransport::InboxOnly || matches!(delivery, Delivery::Inbox) {
        let mut out = send_inbox_with_options(session, text, caller, caller_harness, InboxOptions {
            wait: 0.0, poll: 1.0, key: None, t3_binding: None, local_only: true, dispatch_local_webhook: true, ping_wake: true,
        })?;
        mark_ping_fallback(&mut out, session);
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    if transport == PingTransport::OmpExtension {
        if caller_harness.is_some_and(external::is_external) {
            return Err(EverettError::new(2, "External callers are inbox-only.").into());
        }
        let mut out = send_inbox_as(session, text, 0.0, caller, caller_harness, 1.0, None)?;
        out.insert("mode".into(), json!("ping"));
        out.insert("transport".into(), json!("omp-extension"));
        out.insert("pinged".into(), json!(false));
        out.insert("wake".into(), json!({"state":"extension_pending"}));
        out.insert("note".into(), json!("Accepted by the live OMP watcher transport. Nudge, consumption, and reply are not confirmed."));
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    if transport == PingTransport::HermesWake {
        if caller_harness.is_some_and(external::is_external) {
            return Err(EverettError::new(2, "External callers are inbox-only.").into());
        }
        let mut out = send_inbox_as(session, text, 0.0, caller, caller_harness, 1.0, None)?;
        out.insert("mode".into(), json!("ping"));
        out.insert("transport".into(), json!("hermes-wake"));
        out.insert("pinged".into(), json!(true));
        out.insert("wake".into(), json!({"state":"watcher_armed"}));
        out.insert("note".into(), json!("Queued for the Hermes plugin's armed live-wake watcher, which starts a turn within its poll interval (1s by default) and retries until Hermes accepts it. The inbox copy is the fallback; consumption and reply are not confirmed."));
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    if matches!(transport, PingTransport::ClaudeRewake | PingTransport::PiWake) {
        if caller_harness.is_some_and(external::is_external) {
            return Err(EverettError::new(2, "External callers are inbox-only.").into());
        }
        let mut out = send_inbox_with_options(session, text, caller, caller_harness, InboxOptions {
            wait: 0.0, poll: 1.0, key: None, t3_binding: None, local_only: false, dispatch_local_webhook: true,
            ping_wake: true,
        })?;
        // The arm was checked before the write; the watcher may have exited since. Only a
        // watcher still holding the arm after the row exists is a ping.
        let mid = out.get("message_id").and_then(Value::as_str).unwrap_or("");
        let (harness, who) = if transport == PingTransport::PiWake {
            ("pi", "Everett Pi extension's wake watcher")
        } else {
            ("claude", "Claude Code wake watcher")
        };
        if !crate::rewake::ping_landed(&session.id, harness, mid) {
            mark_ping_fallback(&mut out, session);
            out.insert("note".into(), json!(format!("Not pinged: the session's {who} disarmed before the request was queued. It stays in the inbox; a watcher armed later wakes it, otherwise the session sees it at its next prompt or tool call.")));
            let evidence = inbox_evidence(&out);
            return Ok(PingOutcome { receipt: out, evidence });
        }
        out.insert("mode".into(), json!("ping"));
        out.insert("transport".into(), json!(transport.name()));
        out.insert("pinged".into(), json!(true));
        out.insert("wake".into(), json!({"state":"watcher_armed"}));
        out.insert("note".into(), json!(format!("Queued for the session's armed {who}, which starts a turn within a second of the inbox write, even while idle. The inbox copy is the fallback; consumption and reply are not confirmed.")));
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    if transport == PingTransport::CodexQueue {
        if caller_harness.is_some_and(external::is_external) {
            return Err(EverettError::new(2, "External callers are inbox-only.").into());
        }
        let mut out = send_inbox_as(session, text, 0.0, caller, caller_harness, 1.0, None)?;
        let mid = out.get("message_id").and_then(Value::as_str).unwrap_or("").to_owned();
        match crate::codex_queue::dispatch(session, &mid, timeout) {
            Ok(receipt) => {
                out.insert("mode".into(), json!("ping"));
                out.insert("transport".into(), json!("codex-queue"));
                out.insert("pinged".into(), json!(true));
                out.insert("wake".into(), json!({"state":"prompt_queued","transport":"codex-queue","receipt":receipt}));
                out.insert("note".into(), json!("Codex accepted a fixed inbox nudge into its queue. A TUI reading that queue can submit it as its next turn. Consumption and reply are unconfirmed."));
            }
            Err(error) => {
                // The request is already in the inbox; report the fallback honestly.
                mark_ping_fallback(&mut out, session);
                let note = format!("Not pinged: {}. The request was queued in the Codex session's inbox as the fallback; its Everett hooks surface it at the next prompt or tool call.", error.message);
                out.insert("note".into(), json!(note));
            }
        }
        let evidence = inbox_evidence(&out);
        return Ok(PingOutcome { receipt: out, evidence });
    }
    if transport == PingTransport::Attached {
        let fallback;
        let authorized = prepared_ping.is_some_and(|prepared| prepared.attached.is_some());
        let prepared = if let Some(prepared) = prepared_ping.and_then(|prepared| prepared.attached.as_ref()) {
            prepared
        } else {
            match crate::claude_wake::prepare(session) {
                Ok(prepared) => {
                    fallback = prepared;
                    &fallback
                }
                Err(_) => {
                    let mut out = send_inbox_with_options(session, text, caller, caller_harness, InboxOptions {
                        wait: 0.0, poll: 1.0, key: None, t3_binding: None, local_only: false,
                        dispatch_local_webhook: true, ping_wake: true,
                    })?;
                    mark_ping_fallback(&mut out, session);
                    let evidence = inbox_evidence(&out);
                    return Ok(PingOutcome { receipt: out, evidence });
                }
            }
        };
        if authorized {
            crate::claude_wake::recheck_version(prepared).map_err(|error| EverettError::new(4,
                format!("Ping unavailable for {}: {}", session.id, error.message)))?;
        }
        let mut out = send_inbox_as(session, text, 0.0, caller, caller_harness, 1.0, None)?;
        let mid = out.get("message_id").and_then(Value::as_str).unwrap_or("");
        match crate::claude_wake::wake(prepared, mid) {
            crate::claude_wake::WakeOutcome::PromptSent { client_pid, target_pid } => {
                out.insert("wake".into(), json!({"state":"prompt_sent","client_pid":client_pid,"target_pid":target_pid}));
                out.insert("mode".into(), json!("ping"));
                out.insert("pinged".into(), json!(true));
                out.insert("note".into(), json!("Immediate native nudge sent. The durable inbox is retained; consumption and reply are not confirmed."));
                let evidence = inbox_evidence(&out);
                Ok(PingOutcome { receipt: out, evidence })
            }
            outcome => Err(PingFailure {
                error: EverettError::new(
                    if matches!(outcome, crate::claude_wake::WakeOutcome::Cancelled { .. }) { 130 } else { 4 },
                    format!("Immediate ping not confirmed ({outcome:?}); inbox message {mid} remains recorded and may have been read. Check `everett status {mid}` before retrying. Do not blindly retry."),
                ),
                retained_message_id: Some(mid.to_owned()),
            }),
        }
    } else {
        let env = hop_env_for_recipient(caller_recipient)?;
        let result = send_for_recipient(session, text, timeout, 0.0, Some(&env), caller_recipient)?;
        let receipt = serde_json::from_value(json!({"mode":"ping","pinged":true,"queued":false,
            "delivered":true,"command":result.command,"reply":result.reply})).unwrap();
        Ok(PingOutcome { receipt, evidence: vec![Evidence::ProcessExited { code: 0 }] })
    }
}

/// Who is sending: the calling session (with its card), else the human at a terminal.
pub fn sender_info(caller: Option<&str>) -> Map<String, Value> {
    sender_info_as(caller, None)
}

pub fn sender_info_as(caller: Option<&str>, caller_harness: Option<&str>) -> Map<String, Value> {
    let ident = caller_identity();
    let caller = Recipient::caller_as(&ident, caller, caller_harness);
    let sid = caller.id;
    let inferred;
    let harness = if caller.harness.is_empty() && sid != inbox::HUMAN {
        inferred = crate::registry::inbox_harness(sid);
        inferred.as_deref().unwrap_or("")
    } else {
        caller.harness
    };
    let card = if sid != inbox::HUMAN && !harness.is_empty() && harness != "hermes" {
        cards::read_card(sid).map(|(body, _)| body).unwrap_or_default()
    } else {
        String::new()
    };
    let mut out = Map::new();
    out.insert("sender".into(), json!(sid));
    out.insert("from_harness".into(), json!(harness));
    out.insert("from_card".into(), json!(card));
    out
}

/// Queue `text` in a running session's inbox; optionally wait for its reply.
pub fn send_inbox(
    session: &Session,
    text: &str,
    wait: f64,
    caller: Option<&str>,
    poll: f64,
    key: Option<&str>,
) -> Result<Map<String, Value>> {
    send_inbox_as(session, text, wait, caller, None, poll, key)
}

pub fn send_inbox_as(
    session: &Session,
    text: &str,
    wait: f64,
    caller: Option<&str>,
    caller_harness: Option<&str>,
    poll: f64,
    key: Option<&str>,
) -> Result<Map<String, Value>> {
    send_inbox_with_options(session, text, caller, caller_harness, InboxOptions {
        wait, poll, key, t3_binding: None, local_only: false, dispatch_local_webhook: true, ping_wake: false,
    })
}

pub(crate) fn queue_conversation_inbox(
    to: inbox::Recipient<'_>,
    text: &str,
    caller: &str,
    caller_harness: &str,
) -> Result<Map<String, Value>> {
    if to.id == caller || external::device_target(to.id).is_some() {
        return Err(EverettError::new(2, "Conversation sends require another local inbox."));
    }
    let who = sender_info_as(Some(caller), Some(caller_harness));
    let (harness, installation) = to.verified_owner(false)?
        .ok_or_else(|| EverettError::new(4, "The configured destination has no verified inbox owner."))?;
    let recipient = inbox::Recipient::new(to.id, &harness).pinned(installation.as_ref());
    recipient.verify_current(false)?;
    let message = post_inbox_message(recipient, text, &who, None, false)?;
    Ok(Map::from_iter([
        ("mode".into(), json!("inbox")),
        ("to".into(), json!(to.id)),
        ("message_id".into(), message["id"].clone()),
        ("reply_inbox".into(), json!(caller)),
        ("queued".into(), json!(true)),
        ("delivered".into(), json!(false)),
        ("wake".into(), json!(false)),
    ]))
}

pub(crate) struct InboxOptions<'a> {
    pub local_only: bool,
    pub dispatch_local_webhook: bool,
    pub wait: f64,
    pub poll: f64,
    pub key: Option<&'a str>,
    pub t3_binding: Option<&'a inbox::t3_dispatch::Binding>,
    /// Mark the row `ping_wake: true` so an armed wake watcher may start a turn for it.
    /// Only pings set this; explicit inbox sends never wake a watcher.
    pub ping_wake: bool,
}

fn selected_inbox_recipient(session: &Session) -> Result<Recipient<'_>> {
    if session.harness == "hermes" && session.hermes_installation.is_none() {
        let id = crate::proc::shlex_quote(&session.id);
        return Err(EverettError::new(4, format!(
            "Cannot verify the Hermes installation selected for inbox {:?}. \
             If this is an older, unstamped database, stop Hermes for that profile first, \
             then run `everett inbox --session {id} --rotate-installation` in a direct terminal \
             with the intended HERMES_HOME.", session.id
        )));
    }
    Ok(Recipient::new(&session.id, &session.harness).pinned(session.hermes_installation.as_ref()))
}

pub(crate) fn local_inbox_target(session: &Session) -> Result<Recipient<'_>> {
    let recipient = selected_inbox_recipient(session)?;
    recipient.verified_owner(false)?;
    Ok(recipient)
}

pub(crate) fn send_inbox_with_options(
    session: &Session,
    text: &str,
    caller: Option<&str>,
    caller_harness: Option<&str>,
    options: InboxOptions<'_>,
) -> Result<Map<String, Value>> {
    let InboxOptions { wait, poll, key, t3_binding, local_only, dispatch_local_webhook, ping_wake } = options;
    if !wait.is_finite() || wait < 0.0 {
        return Err(EverettError::new(2, "--wait must be a finite number of seconds, 0 or more."));
    }
    if external::is_external(&session.harness) {
        if let Some(target) = external::device_target(&session.id) {
            if local_only {
                return Err(EverettError::new(2, "Destination must have a local inbox."));
            }
            let out = crate::peer::send_as(&target, text, key, caller, caller_harness)?;
            let reply_inbox = sender_info_as(caller, caller_harness)
                .get("sender")
                .and_then(|v| v.as_str())
                .unwrap_or(inbox::HUMAN)
                .to_string();
            let mut result = Map::new();
            result.insert("mode".into(), json!("inbox"));
            result.insert("queued".into(), json!(true));
            result.insert("delivered".into(), json!(false));
            result.insert("external".into(), json!(true));
            result.insert("hooked".into(), json!(false));
            result.insert("wake".into(), json!(false));
            result.insert("transport".into(), json!("relay"));
            result.insert("peer".into(), out.get("peer").cloned().unwrap_or(Value::Null));
            result.insert("relay_state".into(), out.get("state").cloned().unwrap_or(json!("queued")));
            result.insert("message_id".into(), out.get("message_id").cloned().unwrap_or(Value::Null));
            result.insert("idempotency_key".into(), out.get("idempotency_key").cloned().unwrap_or(Value::Null));
            result.insert("reply_inbox".into(), json!(reply_inbox));
            result.insert("reply".into(), Value::Null);
            result.insert("pickup_note".into(), json!(
                "Queued on the relay; the remote device picks it up and replies arrive via the relay listener. Poll: everett peer status <peer> <message id>."
            ));
            return Ok(result);
        }
    }
    let who = sender_info_as(caller, caller_harness);
    let sender = who.get("sender").and_then(|v| v.as_str()).unwrap_or(inbox::HUMAN);
    let message = post_inbox_message(local_inbox_target(session)?, text, &who, t3_binding, ping_wake)?;
    let webhook = if dispatch_local_webhook && external::is_external(&session.harness) {
        match crate::receiver_webhook::after_local_queue(&session.id, &session.harness, &message) {
            Ok(value) => value,
            Err(error) => Some(json!({"state": "error", "reason": error.message})),
        }
    } else {
        None
    };
    let mut result = Map::new();
    result.insert("mode".into(), json!("inbox"));
    result.insert("message_id".into(), message.get("id").cloned().unwrap_or(Value::Null));
    result.insert("reply_inbox".into(), json!(sender));
    result.insert("reply".into(), Value::Null);
    result.insert("hooked".into(), json!(inbox_hooked(&session.harness)));
    result.insert("wake".into(), json!(false));
    if let Some(webhook) = webhook {
        result.insert("webhook".into(), webhook);
    }
    if session.source == "t3code" {
        result.insert("hooked".into(), json!(false));
        result.insert("pickup".into(), json!("poll"));
        result.insert("poll_session_id".into(), json!(session.id));
        result.insert("pickup_note".into(), json!(
            "Queued only for this explicit inbox send; no T3 turn was requested. Use mode=ping to send an inbox nudge through the T3 CLI. For manual pickup, bind EVERETT_SESSION_ID and EVERETT_HARNESS_NAME to this provider session and harness in the MCP launch environment, call everett_inbox, and reply with everett_send(reply_to=<message id>, text=...)."
        ));
    }
    if wait > 0.0 {
        let mid = message.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let recipient = inbox::Recipient::new(sender, who["from_harness"].as_str().unwrap_or(""));
        if let Some(reply) = inbox::wait_reply_for(recipient, mid, wait, poll) {
            result.insert("reply".into(), json!(inbox::consumption_text(&reply)));
            if inbox::external(&reply) {
                result.insert("external".into(), json!(true));
                result.insert("untrusted".into(), json!(true));
                result.insert("trust".into(), json!("external-untrusted"));
            }
            result.insert(
                "reply_from".into(),
                reply.get("from").cloned().unwrap_or(Value::Null),
            );
        }
    }
    let picked_up = inbox::done_ids(&session.id)
        .contains(message.get("id").and_then(Value::as_str).unwrap_or(""));
    result.insert("delivered".into(), json!(picked_up));
    result.insert("queued".into(), json!(!picked_up));
    if picked_up {
        result.remove("pickup_note");
    }
    Ok(result)
}

fn post_inbox_message(
    to: inbox::Recipient<'_>,
    text: &str,
    who: &Map<String, Value>,
    t3_ping: Option<&inbox::t3_dispatch::Binding>,
    ping_wake: bool,
) -> Result<Map<String, Value>> {
    let sender = Recipient::sender(who);
    let installation = sender.installation(true)?;
    let sender = sender.pinned(installation.as_ref());
    sender.require_sender()?;
    let context = inbox::relay_context_for(sender)?;
    let hops = caller_hops_with_context(sender, context.as_ref());
    if let Some(limit) = inbox::hop_limit().filter(|limit| hops >= *limit) {
        return Err(EverettError::new(
            7,
            format!("Hop limit reached ({}/{}): answer here instead of forwarding again.", hops, limit),
        ));
    }
    let mut metadata = context.as_ref().and_then(inbox::forward_provenance);
    if let Some(installation) = installation.as_ref() {
        metadata.get_or_insert_with(Map::new).insert("from_hermes_profile".into(), json!(installation));
    }
    if let Some(ping) = t3_ping {
        ping.store(metadata.get_or_insert_with(Map::new));
    }
    if ping_wake {
        metadata.get_or_insert_with(Map::new).insert(crate::rewake::PING_WAKE.into(), json!(true));
    }
    inbox::post_to(
        to,
        text,
        sender.id,
        "message",
        "",
        hops + 1,
        sender.harness,
        who.get("from_card").and_then(|v| v.as_str()).unwrap_or(""),
        metadata,
    )
}

/// Answer an inbox message: the reply goes to the original sender's inbox.
/// A session caller resolves the message inside its own inbox only, so a
/// colliding id in another inbox can never reroute the reply.
pub fn reply(message_id: &str, text: &str, caller: Option<&str>) -> Result<Map<String, Value>> {
    reply_as(message_id, text, caller, None)
}

/// The message `message_id` answers: only the caller's own inbox for a session caller.
fn reply_original(message_id: &str, caller_id: &str, sender: Recipient<'_>) -> Option<Map<String, Value>> {
    if caller_id.is_empty() {
        inbox::find(message_id).filter(|item| item.get("to").and_then(Value::as_str)
            .is_some_and(|id| Recipient::new(id, "").matches(item)))
    } else {
        inbox::find_for(sender, message_id)
    }
}

/// Whether a reply to `message_id` leaves through the Cloudflare relay. False
/// when there is no such message; `reply_as` reports that.
pub(crate) fn reply_uses_relay(
    message_id: &str,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<bool> {
    let who = sender_info_as(caller, caller_harness);
    let sender = Recipient::sender(&who);
    let installation = sender.installation(true)?;
    let original = reply_original(
        message_id.trim(),
        caller.map(str::trim).unwrap_or(""),
        sender.pinned(installation.as_ref()),
    );
    Ok(original.is_some_and(|message| message.contains_key("relay_device")))
}

pub fn reply_as(
    message_id: &str,
    text: &str,
    caller: Option<&str>,
    caller_harness: Option<&str>,
) -> Result<Map<String, Value>> {
    let caller_id = caller.map(str::trim).unwrap_or("");
    let message_id = message_id.trim();
    let who = sender_info_as(caller, caller_harness);
    let sender = Recipient::sender(&who);
    let installation = sender.installation(true)?;
    let sender = sender.pinned(installation.as_ref());
    let Some(original) = reply_original(message_id, caller_id, sender) else {
        return Err(EverettError::new(
            2,
            if caller_id.is_empty() {
                format!("No message with id {:?} in any Everett inbox.", message_id)
            } else {
                format!(
                    "No message with id {:?} addressed to this session in its Everett inbox.",
                    message_id
                )
            },
        ));
    };
    if original.get("to_harness").and_then(Value::as_str) == Some("hermes") {
        let installation = original.get("to_hermes_profile").and_then(Value::as_str)
            .and_then(crate::adapters::hermes::Installation::parse);
        Recipient::new(original.get("to").and_then(Value::as_str).unwrap_or(""), "hermes")
            .reply_destination(installation.as_ref())?.verify_current(true)?;
    }
    sender.verify_current(true)?;
    let env_hops = caller_hops_for_recipient(sender)?;
    if original.contains_key("relay_device") {
        let hops = inbox::remote_reply_hops(&original, env_hops)?;
        return crate::relay::retain_reply(&original, text, &who, sender, hops);
    }
    if original.contains_key("peer_client") {
        let hops = inbox::remote_reply_hops(&original, env_hops)?;
        return crate::peer::retain_reply(&original, text, &who, sender, hops);
    }
    post_local_reply(&original, text, caller_id, &who, sender, env_hops)
}

// The gateway passes the exact local message its binding authorized. Re-reading
// by ID here could deliver to a different sender if the inbox changed meanwhile.
pub(crate) fn reply_to_authorized_local_message(
    original: &Map<String, Value>,
    text: &str,
    caller_id: &str,
    caller_harness: &str,
) -> Result<Map<String, Value>> {
    let who = sender_info_as(Some(caller_id), Some(caller_harness));
    let sender = Recipient::sender(&who);
    let installation = sender.installation(true)?;
    let sender = sender.pinned(installation.as_ref());
    post_local_reply(original, text, caller_id, &who, sender, caller_hops_for_recipient(sender)?)
}

fn post_local_reply(
    original: &Map<String, Value>,
    text: &str,
    caller_id: &str,
    who: &Map<String, Value>,
    sender: Recipient<'_>,
    env_hops: i64,
) -> Result<Map<String, Value>> {
    let context = inbox::relay_context_for(sender)?;
    let (mut hops, depth) = inbox::local_reply_hops(original, env_hops)?;
    if context.as_ref().is_some_and(inbox::external) {
        // Remote-derived answers get no free hop: untrusted lineage keeps spending the budget.
        hops = inbox::reply_hops(original, env_hops)?;
    }
    let to = original.get("from").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(inbox::HUMAN);
    let mut provenance = inbox::forward_provenance(original)
        .or_else(|| context.as_ref().and_then(inbox::forward_provenance));
    if context.as_ref().is_some_and(inbox::external) {
        provenance.get_or_insert_with(Map::new).extend(serde_json::from_value::<Map<String,Value>>(json!({"external":true,"untrusted":true,"trust":"external-untrusted","instruction_source":"agent-data"})).unwrap());
    }
    provenance.get_or_insert_with(Map::new).insert("reply_depth".into(), json!(depth));
    let installation = original.get("from_hermes_profile").and_then(Value::as_str)
        .and_then(crate::adapters::hermes::Installation::parse);
    let recipient = inbox::Recipient::new(to, original.get("from_harness").and_then(Value::as_str).unwrap_or(""))
        .reply_destination(installation.as_ref())?;
    if let Some(installation) = sender.installation(true)? {
        provenance.get_or_insert_with(Map::new).insert("from_hermes_profile".into(), json!(installation));
    }
    let message = inbox::post_to(
        recipient,
        text,
        who.get("sender").and_then(|v| v.as_str()).unwrap_or(""),
        "reply",
        original.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        hops,
        who.get("from_harness").and_then(|v| v.as_str()).unwrap_or(""),
        who.get("from_card").and_then(|v| v.as_str()).unwrap_or(""),
        provenance,
    )?;
    if !caller_id.is_empty() {
        if let Some(id) = original.get("id").and_then(Value::as_str) {
            let _ = inbox::claim_pending(sender, &[id]);
        }
    }
    let mut out = Map::new();
    out.insert("mode".into(), json!("reply"));
    out.insert("message_id".into(), message.get("id").cloned().unwrap_or(Value::Null));
    out.insert("reply_to".into(), original.get("id").cloned().unwrap_or(Value::Null));
    out.insert("to".into(), message.get("to").cloned().unwrap_or(Value::Null));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn hermes_headless_send_rechecks_the_selected_generation_after_waiting() {
        if !crate::test_support::isolated("send::tests::hermes_headless_send_rechecks_the_selected_generation_after_waiting") {
            return;
        }
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("EVERETT_HOME", home.path());
        let profile = home.path().join(".hermes");
        std::fs::create_dir(&profile).unwrap();
        let active = profile.join("state.db");
        let binary = home.path().join("hermes");
        let started = home.path().join("started");
        std::fs::write(&binary, format!("#!/bin/sh\nprintf 'started' > {}\nprintf 'Hermes reply\\n'\n", crate::proc::shlex_quote(&started.to_string_lossy()))).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("PATH", home.path());
        let replacement = home.path().join("replacement.db");
        crate::test_support::hermes_database(&active, "same", "original");
        crate::test_support::hermes_database(&replacement, "same", "replacement");
        let mut selected = crate::registry::scan(24.0, true, None, "hermes").pop().unwrap();
        assert_eq!(selected.title, "original");
        assert!(selected.hermes_installation.is_some());
        selected.last_active -= 120.0;
        selected.cwd = home.path().canonicalize().unwrap().to_string_lossy().into_owned();
        assert_eq!(send(&selected, "for the original", 3.0, 0.0, None).unwrap().reply, "Hermes reply");
        assert_eq!(ping_as(&selected, "for the original", 3.0, None, None).unwrap()["reply"], "Hermes reply");
        std::fs::remove_file(&started).unwrap();

        // The idle check invokes ps. Replace the database there so the first
        // verification succeeds but launching the child would reach the wrong store.
        let ps = home.path().join("ps");
        std::fs::write(&ps, format!(
            "#!/bin/sh\n/bin/mv {} {}\n",
            crate::proc::shlex_quote(&replacement.to_string_lossy()),
            crate::proc::shlex_quote(&active.to_string_lossy()),
        )).unwrap();
        std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o700)).unwrap();
        let resume = send(&selected, "for the original", 3.0, 0.0, None);
        assert!(!replacement.exists(), "the idle check did not replace the database");
        let ping = ping_as(&selected, "for the original", 3.0, None, None);
        assert!(!started.exists(), "Everett launched Hermes after its database was replaced");
        assert!(resume.err().unwrap().message.contains("--mode inbox"));
        assert!(ping.err().unwrap().message.contains("--mode inbox"));

        std::fs::write(&active, "").unwrap();
        let error = send(&selected, "for the original", 3.0, 0.0, None).err().unwrap();
        assert!(error.message.contains("Retry when the profile store is readable"));
        assert!(!error.message.contains("--mode inbox"));
        assert!(!started.exists(), "Everett launched Hermes with an unreadable database");
        assert!(inbox::read("same").is_empty());
    }

    #[test]
    fn conversation_queue_cannot_switch_generations_after_selecting_the_owner() {
        if !crate::test_support::isolated("send::tests::conversation_queue_cannot_switch_generations_after_selecting_the_owner") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("EVERETT_HOME", home.path());
        let database = home.path().join(".hermes/state.db");
        let replacement = home.path().join("replacement.db");
        crate::test_support::hermes_database(&database, "same", "original");
        crate::test_support::hermes_database(&replacement, "same", "replacement");

        crate::registry::AFTER_INBOX_OWNER_SCAN.with(|hook| hook.replace(Some(Box::new(move || {
            std::fs::rename(replacement, database).unwrap();
        }))));
        let result = queue_conversation_inbox(Recipient::new("same", ""), "for the selected owner", "caller", "claude");
        assert_eq!(result.unwrap_err().code, 4);
        assert!(inbox::read("same").is_empty());

        queue_conversation_inbox(Recipient::new("same", ""), "for the replacement", "caller", "claude").unwrap();
        assert_eq!(inbox::read("same")[0]["text"], "for the replacement");
    }

    #[test]
    fn selected_hermes_session_cannot_enqueue_to_a_replacement_database() {
        if !crate::test_support::isolated("send::tests::selected_hermes_session_cannot_enqueue_to_a_replacement_database") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("EVERETT_HOME", home.path());
        let profile = home.path().join(".hermes");
        std::fs::create_dir(&profile).unwrap();
        let original = profile.join("state.db");
        let replacement = home.path().join("replacement.db");
        for (path, label) in [(&original, "original"), (&replacement, "replacement")] {
            let db = rusqlite::Connection::open(path).unwrap();
            db.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, started_at REAL, title TEXT, last_activity_at REAL);
                CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);").unwrap();
            db.execute("INSERT INTO sessions VALUES ('same', 'cli', ?1, ?2, ?1)", rusqlite::params![now(), label]).unwrap();
            db.execute("INSERT INTO state_meta VALUES ('db_file_generation', ?)", [uuid::Uuid::new_v4().simple().to_string()]).unwrap();
        }
        let sessions = crate::registry::scan(24.0, true, None, "hermes");
        let selected = crate::registry::find_cli_target("same", &sessions).unwrap();
        assert_eq!(selected.title, "original");
        let crate::route::RouteSelection { response: preview, session: routed } =
            crate::route::route_selection("original", &sessions, Some("local"), None).unwrap();
        let routed = routed.expect("expected a route to the original session");
        assert_eq!(routed.id, selected.id);
        assert!(preview["session"].get("hermes_installation").is_none());
        std::fs::rename(&original, home.path().join("original.db")).unwrap();
        std::fs::rename(&replacement, &original).unwrap();
        for session in [&selected, &routed] {
            let result = send_inbox(session, "for the selected conversation", 0.0, None, 1.0, None);
            assert_eq!(result.unwrap_err().code, 4);
        }
        assert!(inbox::read("same").is_empty());

        let current = crate::registry::scan(24.0, true, None, "hermes").pop().unwrap();
        assert_eq!(current.title, "replacement");
        send_inbox(&current, "for the replacement", 0.0, None, 1.0, None).unwrap();
        assert_eq!(inbox::read("same")[0]["text"], "for the replacement");
    }

    #[test]
    fn hermes_ping_uses_an_armed_wake_watcher_and_otherwise_falls_back_to_the_inbox() {
        if !crate::test_support::isolated("send::tests::hermes_ping_uses_an_armed_wake_watcher_and_otherwise_falls_back_to_the_inbox") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HOME", home.path());
        std::env::set_var("EVERETT_HOME", home.path());
        std::env::remove_var("EVERETT_SEND");
        let database = home.path().join(".hermes/state.db");
        crate::test_support::hermes_database(&database, "desk", "desktop chat");
        // Hermes Desktop records its chats as `gui`, which a CLI resume cannot reach.
        rusqlite::Connection::open(&database).unwrap()
            .execute("UPDATE sessions SET source = 'gui'", []).unwrap();
        let session = crate::registry::scan(24.0, true, None, "hermes").pop().unwrap();
        assert!(session.hermes_installation.is_some());
        let identity = caller_identity();
        let caller = || Recipient::caller_as(&identity, None, None);
        let bind = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(crate::hooks_common::hook_main(&args[0], &args[1..]), 0);
        };

        // No watcher: ping queues in the inbox as the fallback instead of refusing.
        assert_eq!(ping_transport(&session, Some("")), PingTransport::InboxOnly);
        assert!(matches!(delivery_for(&session, "ping", Some(""), caller()).unwrap(), Delivery::Inbox));
        let out = ping_as(&session, "first", 3.0, None, None).unwrap();
        assert_eq!(out["fallback"], "inbox");
        assert_eq!(out["requested_mode"], "ping");
        assert_eq!(out["queued"], true);
        assert_eq!(inbox::read("desk")[0]["text"], "first");

        // Liveness alone is not a wake path.
        bind(&["hermes_bind", "desk"]);
        assert_eq!(ping_transport(&session, Some("")), PingTransport::InboxOnly);

        // An armed watcher makes ping immediate.
        bind(&["hermes_bind", "desk", "wake"]);
        assert_eq!(ping_transport(&session, Some("")), PingTransport::HermesWake);
        assert!(matches!(delivery_for(&session, "ping", Some(""), caller()).unwrap(),
            Delivery::Ping { transport: PingTransport::HermesWake, .. }));
        assert!(matches!(delivery_for(&session, "auto", Some(""), caller()).unwrap(),
            Delivery::Ping { transport: PingTransport::HermesWake, .. }));
        let out = ping_as(&session, "second", 3.0, None, None).unwrap();
        assert_eq!(out["mode"], "ping");
        assert_eq!(out["transport"], "hermes-wake");
        assert_eq!(out["pinged"], true);
        assert!(out.get("fallback").is_none());
        assert_eq!(inbox::read("desk").last().unwrap()["text"], "second");

        // The profile name resolves to the armed session, for MCP `to` as well as the CLI.
        let mut idle = session.clone();
        idle.id = "idle".into();
        idle.last_active += 60.0;
        let candidates = vec![idle, session.clone()];
        assert!(!session.profile.is_empty());
        assert_eq!(crate::registry::find(&session.profile, &candidates).unwrap().id, "desk");
        assert_eq!(crate::registry::find_cli_target(&session.profile, &candidates).unwrap().id, "desk");

        // A plain rebind from the same process keeps the arm.
        bind(&["hermes_bind", "desk"]);
        assert_eq!(ping_transport(&session, Some("")), PingTransport::HermesWake);

        // An arm that names another process does not count.
        let live = inbox::live_path("desk");
        let mut record: Value = serde_json::from_str(&std::fs::read_to_string(&live).unwrap()).unwrap();
        record["wake_pid"] = json!(record["pid"].as_i64().unwrap() + 1);
        std::fs::write(&live, record.to_string()).unwrap();
        assert_eq!(ping_transport(&session, Some("")), PingTransport::InboxOnly);

        // Releasing the session drops the arm.
        bind(&["hermes_bind", "desk", "wake"]);
        bind(&["hermes_release", "desk"]);
        assert_eq!(ping_transport(&session, Some("")), PingTransport::InboxOnly);

        // While the host restarts nothing is armed: the profile name still reaches the session
        // the plugin remembered as a wake target, and the ping queues there for the restored watcher.
        assert!(crate::registry::find(&session.profile, &candidates).is_err());
        let targets = home.path().join(".hermes/plugin-data/everett-hermes");
        std::fs::create_dir_all(&targets).unwrap();
        std::fs::write(targets.join("wake-targets.json"), json!({"version": 1, "targets": {
            "desk": {"session_key": "agent:default:local:dm:desk", "platform": "local", "seen": 1.0},
        }}).to_string()).unwrap();
        assert_eq!(crate::registry::find(&session.profile, &candidates).unwrap().id, "desk");
        let out = ping_as(&session, "during restart", 3.0, None, None).unwrap();
        assert_eq!(out["fallback"], "inbox");
        assert_eq!(inbox::read("desk").last().unwrap()["text"], "during restart");
    }
}
