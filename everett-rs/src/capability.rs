//! Control-plane capability matrix and fail-closed create-time selection validation.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::EverettError;
use Support::{Impossible, Partial, Supported, Unsupported};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Create, Resume, Steer, Cancel, Wake, Inbox, Read,
}

impl Op {
    pub const ALL: &[Op] = &[Self::Create, Self::Resume, Self::Steer, Self::Cancel, Self::Wake, Self::Inbox, Self::Read];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Supported,
    Partial(&'static str),
    Unsupported(&'static str),
    Impossible(&'static str),
}

impl Support {
    pub fn state(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Partial(_) => "partial",
            Self::Unsupported(_) => "unsupported",
            Self::Impossible(_) => "impossible",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Supported => None,
            Self::Partial(reason) | Self::Unsupported(reason) | Self::Impossible(reason) => {
                Some(reason)
            }
        }
    }

    fn json(self) -> Value {
        json!({"state": self.state(), "reason": self.reason()})
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Minimal, Low, Medium, High, Xhigh, Max, Ultra,
}

impl Effort {
    pub const ALL: &[Effort] = &[Self::Minimal, Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max, Self::Ultra];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal", Self::Low => "low", Self::Medium => "medium", Self::High => "high",
            Self::Xhigh => "xhigh", Self::Max => "max", Self::Ultra => "ultra",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|effort| effort.as_str() == value)
    }

    pub fn names(values: &[Effort]) -> Vec<String> {
        values.iter().map(|effort| effort.as_str().to_string()).collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ops {
    pub create: Support, pub resume: Support, pub steer: Support,
    pub cancel: Support, pub inbox: Support, pub read: Support,
}

impl Ops {
    fn get(self, op: Op, wake: Support) -> Support {
        match op {
            Op::Create => self.create, Op::Resume => self.resume, Op::Steer => self.steer,
            Op::Cancel => self.cancel, Op::Inbox => self.inbox, Op::Read => self.read,
            Op::Wake => wake,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HarnessSpec {
    pub harness: &'static str,
    pub ops: Ops,
    /// An Everett-owned hook or extension surfaces inbox messages without MCP polling.
    pub hooked: bool,
    pub verified: &'static str,
}

const NO_STEER: Support =
    Support::Impossible("no verified harness surface injects into a running headless turn");
const CONTROL_WAKE_ONLY_T3: Support = Support::Unsupported("everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume");
const NO_CANCEL: Support =
    Support::Impossible("no verified non-interactive cancel surface exists for sessions Everett does not own");
const OPS_NORMAL: Ops = Ops {
    create: Supported, resume: Supported, steer: NO_STEER,
    cancel: NO_CANCEL, inbox: Supported, read: Supported,
};

const fn ops_with(resume: Support, steer: Support, cancel: Support, inbox: Support, read: Support) -> Ops {
    Ops { create: Supported, resume, steer, cancel, inbox, read }
}

const fn harness_spec(harness: &'static str, ops: Ops, hooked: bool, verified: &'static str) -> HarnessSpec {
    HarnessSpec { harness, ops, hooked, verified }
}

const T3: HarnessSpec = harness_spec(
    "t3",
    Ops {
        create: Supported, resume: Supported,
        steer: Partial("thread send can start, queue, or steer a turn, but never interrupts or promises pickup"),
        cancel: Impossible("the t3 CLI exposes no interrupt or cancel command"),
        inbox: Partial("queue-only inbox pickup is manual inside the provider session"), read: Supported,
    },
    false,
    "t3 v0.1.12-nightly.20261124.5191: thread start/send/show help",
);
const CLAUDE: HarnessSpec = harness_spec(
    "claude",
    ops_with(Supported, NO_STEER, Unsupported("Claude has a background-stop surface, but Everett does not own or verify an interactive process it may stop"), Supported, Supported),
    true,
    "claude 2.1.336: --help",
);
const CODEX: HarnessSpec = harness_spec("codex", OPS_NORMAL, true, "codex-cli 0.174.0: exec --help");
const OMP: HarnessSpec = harness_spec(
    "omp",
    ops_with(Supported, Partial("the optional Everett OMP extension can steer pending inbox text after a tool result"), NO_CANCEL, Supported, Supported),
    true,
    "omp 19.4.3: --help",
);
const PI: HarnessSpec = harness_spec(
    "pi",
    ops_with(Supported, Unsupported("Everett's Pi integration has no verified steer surface"), NO_CANCEL, Partial("queues only; the installed Pi extension exposes MCP tools but no automatic inbox consumer"), Supported),
    false,
    "pi 1.8.0: --help",
);
const HERMES: HarnessSpec = harness_spec(
    "hermes",
    ops_with(Partial("only verified CLI sessions in the selected Hermes installation/profile resume"), Unsupported("Everett has no verified active-turn steer surface for Hermes"), NO_CANCEL, Supported, Supported),
    true,
    "Hermes Agent 0.23.3: chat --help",
);
const GROK: HarnessSpec = harness_spec("grok", OPS_NORMAL, true, "grok 1.0.100: --help plus local CLI validation text");
const DEVIN: HarnessSpec = harness_spec(
    "devin",
    ops_with(Supported, NO_STEER, NO_CANCEL, Partial("queues only; Devin hooks bind identity but do not automatically consume inbox messages"), Partial("ATIF JSON transcripts read; SQLite-backed sessions are not readable yet")),
    false,
    "devin 3000.16.16: --help",
);
const MUSE: HarnessSpec = harness_spec(
    "muse",
    ops_with(Impossible("muse exec --session-id only assigns a session id; muse resume is interactive and accepts no prompt"), NO_STEER, NO_CANCEL, Supported, Unsupported("Everett's Muse transcript adapter is not implemented")),
    true,
    "Muse Code 1.4.25: --help, exec --help, resume --help",
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeTransportKind {
    T3Binding, OmpWatcher, ClaudeNative, CodexQueue, PiWatcher, HermesPlugin, None,
}

pub fn session_is_t3_bound(session: &crate::session::Session) -> bool {
    session.source == "t3code"
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Create => "create", Op::Resume => "resume", Op::Steer => "steer", Op::Cancel => "cancel",
        Op::Wake => "wake", Op::Inbox => "inbox", Op::Read => "read",
    }
}

pub fn wake_transport_kind(harness: &str) -> WakeTransportKind {
    match harness {
        "t3" => WakeTransportKind::T3Binding,
        "omp" => WakeTransportKind::OmpWatcher,
        "claude" => WakeTransportKind::ClaudeNative,
        "codex" => WakeTransportKind::CodexQueue,
        "pi" => WakeTransportKind::PiWatcher,
        "hermes" => WakeTransportKind::HermesPlugin,
        _ => WakeTransportKind::None,
    }
}

pub fn control_wake_support(harness: &str) -> Support {
    if harness == "t3" { Support::Supported } else { CONTROL_WAKE_ONLY_T3 }
}

pub fn send_ping_wake_support(harness: &str) -> Support {
    match wake_transport_kind(harness) {
        WakeTransportKind::T3Binding => Support::Partial("everett_send mode=ping can nudge a verified local T3 binding; consumption is unconfirmed"),
        WakeTransportKind::ClaudeNative => Support::Partial("supported when the session is T3-bound; otherwise an open session wakes through its armed asyncRewake hook, or a native PTY wake for an exact verified attached background session; consumption is unconfirmed"),
        WakeTransportKind::CodexQueue => Support::Partial("supported when the session is T3-bound; otherwise an open TUI is nudged with `codex queue` on Codex 0.174 or later; consumption is unconfirmed"),
        WakeTransportKind::PiWatcher => Support::Partial("supported when the session is T3-bound; otherwise the armed Pi extension watcher starts a turn; consumption is unconfirmed"),
        WakeTransportKind::HermesPlugin => Support::Partial("supported when the session is T3-bound; otherwise the armed native Hermes plugin watcher starts a turn; consumption is unconfirmed"),
        WakeTransportKind::OmpWatcher => Support::Partial("supported when the session is T3-bound; otherwise a live Everett OMP watcher extension can accept a nudge; consumption is unconfirmed"),
        WakeTransportKind::None => Support::Partial("supported when the session is T3-bound; otherwise there is no harness-specific immediate wake surface"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlHarness {
    T3, Claude, Codex, Omp, Pi, Hermes, Grok, Devin, Muse,
}

impl ControlHarness {
    pub const ALL: &[ControlHarness] = &[
        Self::T3, Self::Claude, Self::Codex, Self::Omp, Self::Pi, Self::Hermes, Self::Grok, Self::Devin, Self::Muse,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::T3 => "t3", Self::Claude => "claude", Self::Codex => "codex", Self::Omp => "omp",
            Self::Pi => "pi", Self::Hermes => "hermes", Self::Grok => "grok", Self::Devin => "devin", Self::Muse => "muse",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|harness| harness.as_str() == value)
    }

    fn spec(self) -> &'static HarnessSpec {
        match self {
            Self::T3 => &T3, Self::Claude => &CLAUDE, Self::Codex => &CODEX, Self::Omp => &OMP,
            Self::Pi => &PI, Self::Hermes => &HERMES, Self::Grok => &GROK, Self::Devin => &DEVIN, Self::Muse => &MUSE,
        }
    }

    pub fn names() -> Vec<&'static str> {
        Self::ALL.iter().map(|harness| harness.as_str()).collect()
    }
}

pub fn control_harnesses() -> Vec<&'static str> {
    ControlHarness::names()
}

pub fn spec(harness: &str) -> Option<&'static HarnessSpec> {
    ControlHarness::parse(harness).map(ControlHarness::spec)
}

fn specs() -> impl Iterator<Item = &'static HarnessSpec> {
    ControlHarness::ALL.iter().map(|harness| harness.spec())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlCode {
    UnsupportedOperation, UnsupportedSelection, InvalidRequest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ControlCode,
    pub harness: String,
    pub op: Op,
    pub message: String,
    pub accepted: Vec<String>,
}

impl ControlError {
    pub fn new(code: ControlCode, harness: impl Into<String>, op: Op, message: impl Into<String>, accepted: Vec<String>) -> Self {
        Self { code, harness: harness.into(), op, message: message.into(), accepted }
    }

    pub fn unsupported_operation(harness: impl Into<String>, op: Op, message: impl Into<String>) -> Self {
        Self::new(ControlCode::UnsupportedOperation, harness, op, message, Vec::new())
    }

    pub fn invalid_request(harness: impl Into<String>, op: Op, message: impl Into<String>) -> Self {
        Self::new(ControlCode::InvalidRequest, harness, op, message, Vec::new())
    }

    fn exit_code(&self) -> i32 {
        match self.code {
            ControlCode::UnsupportedSelection | ControlCode::InvalidRequest => 2,
            ControlCode::UnsupportedOperation => 4,
        }
    }

    pub fn everett(&self) -> EverettError {
        EverettError::new(self.exit_code(), serde_json::to_string(self).unwrap_or_else(|_| self.message.clone()))
    }
}

impl From<ControlError> for EverettError {
    fn from(error: ControlError) -> Self {
        error.everett()
    }
}

pub fn unverifiable_selection_reason(harness: &str) -> String {
    let reason = format!("Everett cannot verify this selection before launch; {harness} may substitute or clamp it.");
    if harness == "t3" { format!("{reason} Use the attested T3 MCP gateway path instead.") } else { reason }
}

/// The one selection seam: every non-empty create-time selection fails closed today.
pub fn validate(harness: &str, selection: &Selection) -> std::result::Result<(), ControlError> {
    if spec(harness).is_none() {
        return Err(ControlError::new(
            ControlCode::InvalidRequest,
            harness,
            Op::Create,
            format!("unknown headless harness {harness:?}"),
            crate::harness::SPAWNABLE.iter().map(|h| (*h).to_string()).collect(),
        ));
    }
    if selection.provider.is_some() || selection.model.is_some() || selection.effort.is_some() {
        return Err(ControlError::new(
            ControlCode::UnsupportedSelection,
            harness,
            Op::Create,
            unverifiable_selection_reason(harness),
            Vec::new(),
        ));
    }
    Ok(())
}

pub fn t3_start_destination(harness: &str, project: &str) -> bool {
    harness == "t3" || (harness.is_empty() && !project.is_empty())
}

pub fn validate_t3(selection: &Selection) -> std::result::Result<(), ControlError> {
    validate("t3", selection)
}

fn selection_json(harness: &str) -> Value {
    json!({"state":"unsupported","reason":unverifiable_selection_reason(harness)})
}

fn row(spec: &HarnessSpec) -> Value {
    let mut ops = Map::new();
    for op in Op::ALL {
        let support = spec.ops.get(*op, control_wake_support(spec.harness));
        let mut cell = support.json();
        if let Some(object) = cell.as_object_mut() {
            object.insert("surface".into(), json!(match op {
                Op::Create => "everett_control action=start",
                Op::Resume | Op::Steer => "everett_control action=send / everett_send",
                Op::Cancel => "capability report only; no stop action exists",
                Op::Wake => "everett_control action=wake",
                Op::Inbox => "everett_send mode=inbox",
                Op::Read => "everett_control action=read",
            }));
            if *op == Op::Wake {
                object.insert("entry_points".into(), json!({
                    "everett_control action=wake": control_wake_support(spec.harness).json(),
                    "everett_send mode=ping": send_ping_wake_support(spec.harness).json(),
                }));
            }
        }
        ops.insert(op_name(*op).into(), cell);
    }
    json!({
        "harness": spec.harness,
        "ops": ops,
        "selection": {"provider":selection_json(spec.harness),"model":selection_json(spec.harness),"effort":selection_json(spec.harness)},
        "hooked": spec.hooked,
        "verified": spec.verified,
        "launcher": if spec.harness == "t3" { crate::adapters::t3_cli::launcher_status_in(&crate::adapters::t3code::data_home()) } else { Value::Null },
    })
}

pub fn capabilities_json(harness: Option<&str>) -> std::result::Result<Value, ControlError> {
    let rows = match harness {
        Some(name) if !name.is_empty() => {
            let Some(spec) = spec(name) else {
                return Err(ControlError::new(
                    ControlCode::InvalidRequest,
                    name,
                    Op::Read,
                    format!("unknown harness {name:?}"),
                    control_harnesses().into_iter().map(str::to_string).collect(),
                ));
            };
            vec![row(spec)]
        }
        _ => specs().map(row).collect(),
    };
    Ok(json!({"schema":1,"source":"everett capability spec","harnesses":rows}))
}

fn cell(support: Support) -> String {
    match support.reason() {
        Some(reason) => format!("{}<br>{reason}", support.state()),
        None => support.state().to_string(),
    }
}

fn md(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

pub fn markdown() -> String {
    let mut out = String::from(
        "# Everett control capability matrix\n\nGenerated from `everett-rs/src/capability.rs`; do not edit by hand.\n\nSelection applies only when starting a new session. Everett does not infer effective provider, model, or effort after dispatch.\n\n## Operations\n\n| Harness | Create | Resume | Steer | Cancel | Wake | Inbox | Read | Hooked |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for spec in specs() {
        let wake = format!("everett_control: {}<br>everett_send mode=ping: {}", cell(control_wake_support(spec.harness)), cell(send_ping_wake_support(spec.harness)));
        let cells = [spec.ops.create, spec.ops.resume, spec.ops.steer, spec.ops.cancel]
            .into_iter()
            .map(cell)
            .chain(std::iter::once(wake))
            .chain([spec.ops.inbox, spec.ops.read].into_iter().map(cell))
            .map(|text| md(&text))
            .collect::<Vec<_>>()
            .join(" | ");
        out.push_str(&format!("| {} | {} | {} |\n", spec.harness, cells, spec.hooked));
    }
    out.push_str("\nWake cells are scoped to `everett_control action=wake`. `everett_send mode=ping` is separate: T3 bindings, Claude Code sessions with an armed asyncRewake hook or a verified attached background session, open Codex TUIs through `codex queue`, and sessions with an armed Pi extension, Hermes plugin or OMP extension watcher can be nudged conditionally; consumption is not confirmed. Grok, Devin and Muse have no immediate wake surface.\n\nHeadless start and resume receipts report `completed` or `failed` only from the harness process exit. Their `reply` field carries whatever the harness printed or wrote to its ordinary captured output; Everett does not classify that output as a final answer, commentary, or metadata. A waited T3 `completed` status is run completion evidence only; its `reply` payload is likewise not final-answer evidence.\n\n## Selection\n\n| Harness | Provider | Model | Effort | Verified CLI |\n| --- | --- | --- | --- | --- |\n");
    for spec in specs() {
        let selection = format!("unsupported<br>{}", unverifiable_selection_reason(spec.harness));
        out.push_str(&format!("| {} | {} | {} | {} | {} |\n", spec.harness, md(&selection), md(&selection), md(&selection), md(spec.verified)));
    }
    out
}
