//! Owner-local control over agent sessions: capabilities, list, start, send and read.
//!
//! Control execution is typestates: raw input becomes an [`Intent`], identity and
//! target resolution produce a [`Resolved`], and only authorization can produce an
//! [`Authorized`]. Executors accept `&Authorized`, so they cannot be called with
//! input that skipped lineage, capability, destination, timeout or selection checks.

use serde_json::{json, Map, Value};

use crate::adapters::t3_cli;
use crate::capability::{ControlError, Op, Selection, Support};
use crate::error::{EverettError, Result};
use crate::run_state::{Event, RunState};
use crate::session::Session;

/// Upper bound for a `--wait` T3 turn or a headless start.
pub const MAX_WAIT: f64 = 1800.0;
const QUICK: f64 = 30.0;
const MAX_MESSAGES: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Threads, Capabilities, Start, Send, Wake, Read, Stop,
}

impl Action {
    pub const ALL: &[Action] = &[
        Self::Threads, Self::Capabilities, Self::Start, Self::Send, Self::Wake, Self::Read, Self::Stop,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Threads => "threads", Self::Capabilities => "capabilities", Self::Start => "start",
            Self::Send => "send", Self::Wake => "wake", Self::Read => "read", Self::Stop => "stop",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|action| action.as_str() == value)
    }

    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|action| action.as_str()).collect()
    }
}

/// Parsed control input. Fields remain raw until `resolve`.
pub struct Intent {
    pub(crate) action: Action,
    pub(crate) session: String,
    pub(crate) thread: String,
    pub(crate) text: String,
    pub(crate) harness: String,
    pub(crate) project: String,
    pub(crate) cwd: String,
    pub(crate) title: String,
    pub(crate) selection: Selection,
    pub(crate) selection_present: bool,
    pub(crate) worktree: String,
    pub(crate) branch: String,
    pub(crate) wait: bool,
    pub(crate) timeout: Option<f64>,
    pub(crate) messages: usize,
    pub(crate) since_hours: f64,
}

impl Intent {
    pub fn new(action: Action) -> Self {
        Self {
            action,
            session: String::new(), thread: String::new(), text: String::new(),
            harness: String::new(), project: String::new(), cwd: String::new(), title: String::new(),
            selection: Selection::default(), selection_present: false, worktree: String::new(), branch: String::new(),
            wait: false, timeout: None, messages: 10, since_hours: 168.0,
        }
    }

    /// Resolve the host caller and target. The lineage check is deliberately
    /// first: remote-derived text must not reach a launcher probe, validation
    /// oracle, inbox, hop record or spawn path.
    pub fn resolve(self, identity: &Map<String, Value>) -> Result<Resolved<'_>> {
        let caller = crate::inbox::Recipient::caller(identity);
        crate::send::require_local_prompt_for(caller)?;
        validate_static(&self)?;
        let session = if self.session.is_empty() {
            None
        } else {
            Some(resolve_session(&self.session, self.since_hours)?)
        };
        let thread = thread_for(&self.thread, session.as_ref()).unwrap_or_default();
        let harness = resolved_harness(&self, session.as_ref(), &thread);
        Ok(Resolved { intent: self, caller, session, harness, thread })
    }
}

pub struct Resolved<'a> {
    intent: Intent,
    caller: crate::inbox::Recipient<'a>,
    session: Option<Session>,
    harness: String,
    thread: String,
}

impl<'a> Resolved<'a> {
    pub fn authorize(self) -> Result<Authorized<'a>> {
        validate_operation(&self)?;
        Ok(Authorized(Inner { resolved: self }))
    }
}

struct Inner<'a> {
    resolved: Resolved<'a>,
}

/// Proof that control input passed lineage, capability, destination, timeout
/// and selection validation. The tuple field is private, so code outside this
/// module cannot forge it:
///
/// ```compile_fail
/// let _ = everett::control::Authorized(todo!());
/// ```
pub struct Authorized<'a>(Inner<'a>);

impl<'a> Authorized<'a> {
    pub(crate) fn action(&self) -> Action { self.0.resolved.intent.action }
    pub(crate) fn is_t3(&self) -> bool { self.0.resolved.harness == "t3" }
    pub(crate) fn session(&self) -> Option<&Session> { self.0.resolved.session.as_ref() }
    pub(crate) fn thread(&self) -> &str { &self.0.resolved.thread }
    pub(crate) fn caller(&self) -> crate::inbox::Recipient<'a> { self.0.resolved.caller }
    pub(crate) fn timeout(&self) -> Option<f64> { self.0.resolved.intent.timeout }
    pub(crate) fn wait(&self) -> bool { self.0.resolved.intent.wait }
    pub(crate) fn since_hours(&self) -> f64 { self.0.resolved.intent.since_hours }
    pub(crate) fn text(&self) -> &str { &self.0.resolved.intent.text }
}

fn typed(error: ControlError) -> EverettError {
    error.everett()
}

fn invalid(harness: &str, op: Op, message: impl Into<String>) -> EverettError {
    typed(ControlError::invalid_request(harness, op, message))
}

fn error_harness(intent: &Intent) -> &str {
    if intent.harness.is_empty() { "unknown" } else { &intent.harness }
}

fn validate_timeout(intent: &Intent, op: Op) -> Result<()> {
    if intent.timeout.is_some_and(|timeout| !timeout.is_finite() || timeout <= 0.0) {
        return Err(invalid(error_harness(intent), op, "timeout must be a finite number greater than zero"));
    }
    Ok(())
}

pub(crate) fn create_only_selection_error(harness: &str) -> EverettError {
    invalid(
        if harness.is_empty() { "unknown" } else { harness }, Op::Create,
        "provider/model/effort are create-only selection fields; omit them from non-start actions",
    )
}

fn validate_static(intent: &Intent) -> Result<()> {
    let selected = intent.selection_present
        || intent.selection.provider.is_some() || intent.selection.model.is_some() || intent.selection.effort.is_some();
    if intent.action != Action::Start && selected {
        return Err(create_only_selection_error(&intent.harness));
    }
    if intent.action == Action::Stop {
        return Err(typed(ControlError::unsupported_operation(
            error_harness(intent), Op::Cancel,
            "stop was removed because Everett cannot verify cancellation of sessions it does not own; use action=capabilities to inspect cancel support",
        )));
    }
    match intent.action {
        Action::Start => {
            validate_timeout(intent, Op::Create)?;
            if intent.text.trim().is_empty() {
                return Err(invalid(error_harness(intent), Op::Create, "text must not be empty"));
            }
            if crate::capability::t3_start_destination(&intent.harness, &intent.project) {
                if intent.project.is_empty() && intent.cwd.is_empty() {
                    return Err(invalid("t3", Op::Create, "T3 start needs project or cwd"));
                }
                if intent.project.is_empty() && !std::path::Path::new(&intent.cwd).is_dir() {
                    return Err(invalid("t3", Op::Create, "T3 start fallback cwd does not exist or is not a directory"));
                }
                crate::capability::validate_t3(&intent.selection).map_err(typed)?;
            } else if intent.harness.is_empty() {
                return Err(invalid("unknown", Op::Create, "start needs harness or a T3 project"));
            } else if !intent.cwd.is_empty() && !std::path::Path::new(&intent.cwd).is_dir() {
                return Err(invalid(&intent.harness, Op::Create, "headless start cwd does not exist"));
            } else {
                crate::capability::validate(&intent.harness, &intent.selection).map_err(typed)?;
            }
        }
        Action::Send => {
            validate_timeout(intent, Op::Steer)?;
            if intent.text.trim().is_empty() {
                return Err(invalid(error_harness(intent), Op::Steer, "text must not be empty"));
            }
        }
        Action::Wake => validate_timeout(intent, Op::Wake)?,
        _ => {}
    }
    Ok(())
}

fn resolved_harness(intent: &Intent, session: Option<&Session>, thread: &str) -> String {
    match intent.action {
        Action::Start => {
            if crate::capability::t3_start_destination(&intent.harness, &intent.project) {
                "t3".into()
            } else if intent.harness.is_empty() {
                "unknown".into()
            } else {
                intent.harness.clone()
            }
        }
        Action::Threads => "t3".into(),
        Action::Capabilities => intent.harness.clone(),
        Action::Send | Action::Wake | Action::Read | Action::Stop => {
            if !thread.is_empty() {
                "t3".into()
            } else if let Some(session) = session {
                session.harness.clone()
            } else {
                "unknown".into()
            }
        }
    }
}

fn support_allowed(harness: &str, op: Op, support: Support) -> Result<()> {
    match support {
        Support::Supported | Support::Partial(_) => Ok(()),
        Support::Unsupported(_) | Support::Impossible(_) => Err(typed(ControlError::unsupported_operation(
            harness, op, support.reason().unwrap_or("operation is not supported for this harness"),
        ))),
    }
}

fn validate_operation(resolved: &Resolved<'_>) -> Result<()> {
    let intent = &resolved.intent;
    let harness = resolved.harness.as_str();
    let spec = crate::capability::spec(harness);
    match intent.action {
        Action::Start => {
            let support = spec.map(|spec| spec.ops.create).unwrap_or(Support::Impossible("unknown control harness"));
            support_allowed(harness, Op::Create, support)
        }
        Action::Send => {
            if harness != "t3" && resolved.session.is_none() {
                return Err(invalid(harness, Op::Steer, "send needs session or thread"));
            }
            let (op, support) = if harness == "t3" {
                (Op::Steer, spec.map(|spec| spec.ops.steer))
            } else {
                (Op::Resume, spec.map(|spec| spec.ops.resume))
            };
            support_allowed(harness, op, support.unwrap_or(Support::Impossible("Everett has no verified control capability for this harness")))
        }
        Action::Wake => {
            let support = crate::capability::control_wake_support(harness);
            if support.state() != "supported" {
                return Err(typed(ControlError::unsupported_operation(
                    harness, Op::Wake, support.reason().unwrap_or("wake is only a T3 thread nudge"),
                )));
            }
            Ok(())
        }
        Action::Read => {
            if resolved.thread.is_empty() && resolved.session.is_none() {
                return Err(invalid(harness, Op::Read, "read needs session or thread"));
            }
            let support = spec.map(|spec| spec.ops.read).unwrap_or(Support::Impossible("Everett has no verified control capability for this harness"));
            support_allowed(harness, Op::Read, support)
        }
        Action::Threads | Action::Capabilities => Ok(()),
        Action::Stop => unreachable!("stop is rejected before resolution"),
    }
}

fn t3_bin() -> Result<String> {
    t3_cli::binary().ok_or_else(|| {
        EverettError::new(4, "T3 Code CLI (t3) is unavailable. Set EVERETT_T3_BIN or install t3 on PATH or in ~/.t3/bin.")
    })
}

/// Run `t3 <args> --json` and parse its stdout. T3 writes diagnostics to stderr.
fn t3_json(args: &[&str], timeout: f64, dispatch: Option<(t3_cli::Dispatch<'_>, bool)>) -> Result<Value> {
    let captured = t3_cli::capture(&t3_bin()?, args, timeout)
        .map_err(|e| EverettError::new(4, format!("t3 failed to start: {e}")))?;
    let out = captured.output;
    let uncertain = if dispatch.is_some() { format!(" {}", t3_cli::UNCONFIRMED) } else { String::new() };
    if out.timed_out {
        let command = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
        return Err(EverettError::new(4, format!("t3 {command} timed out after {timeout}s.{uncertain}")));
    }
    let stdout = out.stdout.trim();
    if out.code != 0 && out.code != 2 {
        let detail = if stdout.is_empty() { out.stderr.trim() } else { stdout };
        let detail: String = detail.chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect();
        return Err(EverettError::new(4, format!("t3 {} exited {}: {detail}.{uncertain}", args.first().unwrap_or(&""), out.code)));
    }
    let mut value = captured.receipt.ok_or_else(|| EverettError::new(4,
        format!("t3 returned no valid JSON receipt (exit {}). Check that the selected CLI supports thread commands. Dispatch is unconfirmed; do not blindly retry.", out.code)))?;
    if let Some((dispatch, wait)) = dispatch {
        t3_cli::validate_dispatch(&value, dispatch, wait, out.code)
            .map_err(|message| EverettError::new(4, message))?;
    }
    if out.code == 2 {
        if let Some(map) = value.as_object_mut() {
            map.insert("waiting_for_answer".into(), json!(true));
        }
    }
    Ok(value)
}

pub(crate) fn clamp_timeout(timeout: Option<f64>, wait: bool) -> Result<f64> {
    let t = timeout.unwrap_or(if wait { 600.0 } else { QUICK });
    if !t.is_finite() || t <= 0.0 {
        return Err(EverettError::new(2, "timeout must be a finite number greater than zero."));
    }
    Ok(t.min(MAX_WAIT))
}

/// An Everett session id or prefix, resolved over the requested look-back window.
pub fn resolve_session(target: &str, since_hours: f64) -> Result<Session> {
    let sessions = crate::registry::scan(since_hours, true, None, "");
    crate::registry::find(target, &sessions)
}

/// The T3 thread for a control target: an explicit thread id, or a session T3 drives.
fn thread_for(thread: &str, session: Option<&Session>) -> Option<String> {
    if !thread.is_empty() {
        return Some(thread.to_string());
    }
    session.and_then(crate::adapters::t3code::thread_id)
}

fn step(state: RunState, event: Event) -> RunState {
    state.advance(event).expect("receipt evidence is emitted in lifecycle order")
}

fn t3_run_state(receipt: &Value) -> RunState {
    let mut state = step(RunState::Queued, Event::DispatchConfirmed);
    let status = receipt.get("status").and_then(Value::as_str);
    if let Some(status) = status {
        state = step(state, Event::Accepted);
        state = match status {
            "preparing" | "queued" | "starting" => state,
            "running" => step(state, Event::Started),
            "waiting" => step(step(state, Event::Started), Event::ApprovalRequested),
            "completed" => {
                let state = step(step(state, Event::Started), Event::Completed);
                if receipt.get("reply").and_then(Value::as_str).is_some_and(|reply| !reply.is_empty()) {
                    step(state, Event::Replied)
                } else {
                    state
                }
            }
            "failed" | "rolled_back" => step(state, Event::Failed),
            "cancelled" | "interrupted" => step(state, Event::Cancelled),
            _ => state,
        };
    }
    state
}

pub fn threads(auth: &Authorized<'_>) -> Result<Value> {
    let project = &auth.0.resolved.intent.project;
    let mut args = vec!["thread", "list", "--json"];
    if !project.is_empty() {
        args.extend(["--project", project]);
    }
    t3_json(&args, QUICK, None)
}

pub fn capabilities(auth: &Authorized<'_>) -> Result<Value> {
    let harness = &auth.0.resolved.intent.harness;
    crate::capability::capabilities_json(if harness.is_empty() { None } else { Some(harness) })
        .map_err(|error| error.everett())
}

pub fn start(auth: &Authorized<'_>) -> Result<Value> {
    let intent = &auth.0.resolved.intent;
    let caller = auth.caller();
    let env = crate::send::hop_env_for_recipient(caller)?;
    if auth.is_t3() {
        let project = if intent.project.is_empty() { &intent.cwd } else { &intent.project };
        let mut args: Vec<&str> = vec!["thread", "start", "--json"];
        for (flag, value) in [("--title", intent.title.as_str()), ("--worktree", intent.worktree.as_str()), ("--branch", intent.branch.as_str())] {
            if !value.is_empty() {
                args.extend([flag, value]);
            }
        }
        if intent.wait {
            args.push("--wait");
        }
        args.extend([project, intent.text.as_str()]);
        let result = t3_json(&args, clamp_timeout(intent.timeout, intent.wait)?, Some((t3_cli::Dispatch::Start, intent.wait)))?;
        let state = t3_run_state(&result);
        return Ok(json!({"via": "t3", "started": true, "waited": intent.wait, "state": state, "result": result}));
    }
    let cwd = if intent.cwd.is_empty() { "." } else { &intent.cwd };
    let timeout = clamp_timeout(intent.timeout, true)?;
    let r = crate::send::spawn_for_recipient(&intent.harness, &intent.text, cwd, timeout, Some(&env), caller)?;
    let state = RunState::synchronous(!r.reply.trim().is_empty());
    Ok(json!({"via": "headless", "started": true, "waited": true, "harness": r.harness,
              "session_id": r.session_id, "cwd": r.cwd, "reply": r.reply, "state": state}))
}

/// The hop count a delivery from `caller` carries; errors at the hop limit.
fn next_hops(caller: crate::inbox::Recipient<'_>) -> Result<i64> {
    let env = crate::send::hop_env_for_recipient(caller)?;
    Ok(env.get("EVERETT_HOPS").and_then(|h| h.to_str()?.parse().ok()).unwrap_or(1))
}

fn send_t3_authorized(auth: &Authorized<'_>, text: &str) -> Result<Value> {
    let intent = &auth.0.resolved.intent;
    let caller = auth.caller();
    let hops = next_hops(caller)?;
    let thread = auth.thread();
    if thread.is_empty() {
        return Err(EverettError::new(4, "No T3 thread resolves to this target."));
    }
    let timeout = clamp_timeout(intent.timeout, intent.wait)?;
    // Preflight the launcher before recording any hop state for a dispatch that may never happen.
    let _launcher = t3_bin()?;
    // T3 agents don't inherit our env; carry the hop count in their live record,
    // as inbox delivery does, so their own forwards keep counting. Record it
    // before dispatch: with wait=true the receiver runs while t3 is still open.
    for (key, (id, _)) in crate::adapters::t3code::threads(&crate::adapters::t3code::db_path()) {
        if id == thread {
            crate::inbox::record_hops_for(crate::inbox::Recipient::new(&key.1, &key.0), hops);
        }
    }
    let mut args = vec!["thread", "send", "--json"];
    if intent.wait {
        args.push("--wait");
    }
    args.extend([thread, text]);
    let result = t3_json(&args, timeout, Some((t3_cli::Dispatch::Send(thread), intent.wait)))?;
    let state = t3_run_state(&result);
    Ok(json!({"via": "t3", "thread": thread, "sent": true, "waited": intent.wait, "state": state, "result": result}))
}

/// Send text into a validated T3 thread target. Non-T3 control sends are
/// deliberately executed through `everett_send`, which owns ping/resume delivery.
pub fn send(auth: &Authorized<'_>) -> Result<Value> {
    if !auth.is_t3() {
        return Err(EverettError::new(2, "non-T3 control sends must use the everett_send delivery path"));
    }
    let text = auth.0.resolved.intent.text.clone();
    send_t3_authorized(auth, &text)
}

pub fn wake(auth: &Authorized<'_>) -> Result<Value> {
    let text = &auth.0.resolved.intent.text;
    let default_text;
    let text = if text.trim().is_empty() {
        default_text = "Check your Everett inbox with everett_inbox and act on pending messages.".to_string();
        &default_text
    } else {
        text
    };
    send_t3_authorized(auth, text)
}

/// Compatibility wrapper for existing in-crate and test callers. It still runs
/// the same typestate pipeline; execution itself only accepts `Authorized`.
pub fn send_t3(thread: &str, session: Option<&Session>, text: &str, wait: bool, timeout: Option<f64>,
               caller: Option<&str>) -> Result<Value> {
    let mut identity = crate::host::caller_identity();
    if let Some(id) = caller {
        let detected = identity.get("session_id").and_then(Value::as_str).unwrap_or("");
        let harness = if detected == id {
            identity.get("harness").and_then(Value::as_str).unwrap_or("").to_string()
        } else {
            String::new()
        };
        identity.insert("session_id".into(), json!(id));
        identity.insert("harness".into(), json!(harness));
    }
    let mut intent = Intent::new(Action::Send);
    intent.thread = thread.to_string();
    intent.session = session.map(|session| session.id.clone()).unwrap_or_default();
    intent.text = text.to_string();
    intent.wait = wait;
    intent.timeout = timeout;
    let authorized = intent.resolve(&identity)?.authorize()?;
    send(&authorized)
}

pub fn read(auth: &Authorized<'_>) -> Result<Value> {
    let messages = auth.0.resolved.intent.messages.clamp(1, MAX_MESSAGES);
    if !auth.thread().is_empty() {
        let thread = auth.thread();
        let n = messages.to_string();
        let result = t3_json(&["thread", "show", "--json", "--messages", &n, thread], QUICK, None)?;
        return Ok(json!({"via": "t3", "thread": thread, "result": result}));
    }
    let session = auth.session().ok_or_else(|| EverettError::new(2, "read needs session or thread."))?;
    let tail = crate::adapters::transcript::read(session, messages)?;
    Ok(json!({
        "via": "transcript",
        "session_id": session.id,
        "harness": session.harness,
        "title": session.title,
        "cwd": session.cwd,
        "running": session.running,
        "state": session.state,
        "messages": tail,
    }))
}

pub fn as_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => {
            let mut m = Map::new();
            m.insert("result".into(), other);
            m
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_are_bounded() {
        assert_eq!(clamp_timeout(None, false).unwrap(), QUICK);
        assert_eq!(clamp_timeout(Some(1e9), true).unwrap(), MAX_WAIT);
        assert!(clamp_timeout(Some(f64::NAN), true).is_err());
    }

    #[test]
    fn action_schema_names_stay_in_wire_order() {
        assert_eq!(Action::names(), vec!["threads", "capabilities", "start", "send", "wake", "read", "stop"]);
    }
}
