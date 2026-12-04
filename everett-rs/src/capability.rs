//! The control-plane capability matrix and selection validation.
//!
//! Operation surfaces were verified against the CLIs installed on 2026-12-04:
//! claude 2.1.336, codex-cli 0.174.0, omp 19.4.3, pi 1.8.0,
//! Hermes Agent 0.23.3, grok 1.0.100, devin 3000.16.16, Muse Code 1.4.25,
//! and t3 v0.1.12-nightly.20261124.5191. No harness currently gives Everett a
//! trustworthy pre-launch source for effective provider, model, or effort.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::EverettError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Create,
    Resume,
    Steer,
    Cancel,
    Wake,
    Inbox,
    Read,
}

impl Op {
    pub const ALL: &[Op] = &[
        Self::Create,
        Self::Resume,
        Self::Steer,
        Self::Cancel,
        Self::Wake,
        Self::Inbox,
        Self::Read,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Resume => "resume",
            Self::Steer => "steer",
            Self::Cancel => "cancel",
            Self::Wake => "wake",
            Self::Inbox => "inbox",
            Self::Read => "read",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    Supported,
    Partial(&'static str),
    /// The harness could technically offer this, but Everett does not have a verified implementation.
    Unsupported(&'static str),
    /// No harness surface exists for the operation in the form Everett would need.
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
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
}

impl Effort {
    pub const ALL: &[Effort] = &[
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
        Self::Ultra,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|effort| effort.as_str() == value)
    }

    pub fn names(values: &[Effort]) -> Vec<String> {
        values
            .iter()
            .map(|effort| effort.as_str().to_string())
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

impl Selection {
    pub fn requested_json(&self) -> Value {
        let mut out = Map::new();
        if let Some(provider) = &self.provider {
            out.insert("provider".into(), json!(provider));
        }
        if let Some(model) = &self.model {
            out.insert("model".into(), json!(model));
        }
        if let Some(effort) = self.effort {
            out.insert("effort".into(), json!(effort.as_str()));
        }
        Value::Object(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortArgs {
    Flag(&'static str),
    CodexConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffortCapability {
    Unsupported(&'static str),
    Impossible(&'static str),
    Args {
        kind: EffortArgs,
        accepted: &'static [Effort],
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Ops {
    pub create: Support,
    pub resume: Support,
    pub steer: Support,
    pub cancel: Support,
    pub wake: Support,
    pub inbox: Support,
    pub read: Support,
}

impl Ops {
    fn get(self, op: Op) -> Support {
        match op {
            Op::Create => self.create,
            Op::Resume => self.resume,
            Op::Steer => self.steer,
            Op::Cancel => self.cancel,
            Op::Wake => self.wake,
            Op::Inbox => self.inbox,
            Op::Read => self.read,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HarnessSpec {
    pub harness: &'static str,
    pub model_flag: Option<&'static str>,
    pub provider_flag: Option<&'static str>,
    pub effort: EffortCapability,
    pub ops: Ops,
    /// An Everett-owned hook or extension surfaces inbox messages or notices without relying only on MCP polling.
    pub hooked: bool,
    pub verified: &'static str,
}

const NO_HEADLESS_STEER: Support =
    Support::Impossible("no verified harness surface injects into a running headless turn");
const CONTROL_WAKE_ONLY_T3: Support = Support::Unsupported("everett_control wake is only a T3 thread nudge; use everett_send mode=inbox to queue or send to resume");
const NO_CANCEL: Support = Support::Impossible(
    "no verified non-interactive cancel surface exists for sessions Everett does not own",
);

const OPS_NORMAL: Ops = Ops {
    create: Support::Supported,
    resume: Support::Supported,
    steer: NO_HEADLESS_STEER,
    cancel: NO_CANCEL,
    wake: CONTROL_WAKE_ONLY_T3,
    inbox: Support::Supported,
    read: Support::Supported,
};

const fn ops_with(
    resume: Support,
    steer: Support,
    cancel: Support,
    inbox: Support,
    read: Support,
) -> Ops {
    Ops {
        create: Support::Supported,
        resume,
        steer,
        cancel,
        wake: CONTROL_WAKE_ONLY_T3,
        inbox,
        read,
    }
}

const T3: HarnessSpec = HarnessSpec {
    harness: "t3",
    model_flag: Some("--model"),
    provider_flag: Some("--provider"),
    effort: EffortCapability::Unsupported("Everett cannot verify this selection before launch; t3 may substitute or clamp it. Use the attested T3 MCP gateway path instead."),
    ops: Ops {
        create: Support::Supported,
        resume: Support::Supported,
        steer: Support::Partial("thread send can start, queue, or steer a turn, but never interrupts or promises pickup"),
        cancel: Support::Impossible("the t3 CLI exposes no interrupt or cancel command"),
        wake: Support::Supported,
        inbox: Support::Partial("queue-only inbox pickup is manual inside the provider session"),
        read: Support::Supported,
    },
    hooked: false,
    verified: "t3 v0.1.12-nightly.20261124.5191: thread start/send/show help",
};

const CLAUDE: HarnessSpec = HarnessSpec {
    harness: "claude",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("Everett cannot verify this selection before launch; claude may substitute or clamp it."),
    ops: ops_with(
        Support::Supported,
        NO_HEADLESS_STEER,
        Support::Unsupported("Claude has a background-stop surface, but Everett does not own or verify an interactive process it may stop"),
        Support::Supported,
        Support::Supported,
    ),
    hooked: true,
    verified: "claude 2.1.336: --help",
};

const CODEX: HarnessSpec = HarnessSpec {
    harness: "codex",
    model_flag: Some("-m"),
    provider_flag: None,
    effort: EffortCapability::Unsupported(
        "Everett cannot verify this selection before launch; codex may substitute or clamp it.",
    ),
    ops: OPS_NORMAL,
    hooked: true,
    verified: "codex-cli 0.174.0: exec --help",
};

const OMP: HarnessSpec = HarnessSpec {
    harness: "omp",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported(
        "Everett cannot verify this selection before launch; omp may substitute or clamp it.",
    ),
    ops: ops_with(
        Support::Supported,
        Support::Partial(
            "the optional Everett OMP extension can steer pending inbox text after a tool result",
        ),
        NO_CANCEL,
        Support::Supported,
        Support::Supported,
    ),
    hooked: true,
    verified: "omp 19.4.3: --help",
};

const PI: HarnessSpec = HarnessSpec {
    harness: "pi",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("Everett cannot verify this selection before launch; pi may substitute or clamp it."),
    ops: ops_with(
        Support::Supported,
        Support::Unsupported("Everett's Pi integration has no verified steer surface"),
        NO_CANCEL,
        Support::Partial("queues only; the installed Pi extension exposes MCP tools but no automatic inbox consumer"),
        Support::Supported,
    ),
    hooked: false,
    verified: "pi 1.8.0: --help",
};

const HERMES: HarnessSpec = HarnessSpec {
    harness: "hermes",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported(
        "Everett cannot verify this selection before launch; hermes may substitute or clamp it.",
    ),
    ops: ops_with(
        Support::Partial(
            "only verified CLI sessions in the selected Hermes installation/profile resume",
        ),
        Support::Unsupported("Everett has no verified active-turn steer surface for Hermes"),
        NO_CANCEL,
        Support::Supported,
        Support::Supported,
    ),
    hooked: true,
    verified: "Hermes Agent 0.23.3: chat --help",
};

const GROK: HarnessSpec = HarnessSpec {
    harness: "grok",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported(
        "Everett cannot verify this selection before launch; grok may substitute or clamp it.",
    ),
    ops: OPS_NORMAL,
    hooked: true,
    verified: "grok 1.0.100: --help plus local CLI validation text",
};

const DEVIN: HarnessSpec = HarnessSpec {
    harness: "devin",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("Everett cannot verify this selection before launch; devin may substitute or clamp it."),
    ops: ops_with(
        Support::Supported,
        NO_HEADLESS_STEER,
        NO_CANCEL,
        Support::Partial("queues only; Devin hooks bind identity but do not automatically consume inbox messages"),
        Support::Partial("ATIF JSON transcripts read; SQLite-backed sessions are not readable yet"),
    ),
    hooked: false,
    verified: "devin 3000.16.16: --help",
};

const MUSE: HarnessSpec = HarnessSpec {
    harness: "muse",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("Everett cannot verify this selection before launch; muse may substitute or clamp it."),
    ops: ops_with(
        Support::Impossible("muse exec --session-id only assigns a session id; muse resume is interactive and accepts no prompt"),
        NO_HEADLESS_STEER,
        NO_CANCEL,
        Support::Supported,
        Support::Unsupported("Everett's Muse transcript adapter is not implemented"),
    ),
    hooked: true,
    verified: "Muse Code 1.4.25: --help, exec --help, resume --help",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeTransportKind {
    T3Binding,
    OmpWatcher,
    ClaudeNative,
    None,
}

/// The only harness-specific immediate wake transport a harness can ever use.
/// Whether it is available for a particular session is dynamic and remains a dispatch decision.
pub fn session_is_t3_bound(session: &crate::session::Session) -> bool {
    session.source == "t3code"
}

pub fn wake_transport_kind(harness: &str) -> WakeTransportKind {
    match harness {
        "t3" => WakeTransportKind::T3Binding,
        "omp" => WakeTransportKind::OmpWatcher,
        "claude" => WakeTransportKind::ClaudeNative,
        _ => WakeTransportKind::None,
    }
}

/// `everett_control action=wake` is only a T3 thread nudge. Session-specific
/// wake-like behavior through `everett_send` is reported separately in the matrix.
pub fn control_wake_support(harness: &str) -> Support {
    if harness == "t3" {
        Support::Supported
    } else {
        CONTROL_WAKE_ONLY_T3
    }
}

/// Best-case static support for the wake/nudge portion of `everett_send mode=ping`.
/// Live dispatch still depends on the exact session, binding, attachment, and watcher state.
pub fn send_ping_wake_support(harness: &str) -> Support {
    match wake_transport_kind(harness) {
        WakeTransportKind::T3Binding => Support::Partial(
            "everett_send mode=ping can nudge a verified local T3 binding; consumption is unconfirmed",
        ),
        WakeTransportKind::ClaudeNative => Support::Partial(
            "supported when the session is T3-bound; otherwise native PTY wake is available only for an exact verified attached Claude background session; consumption is unconfirmed",
        ),
        WakeTransportKind::OmpWatcher => Support::Partial(
            "supported when the session is T3-bound; otherwise a live Everett OMP watcher extension can accept a nudge; consumption is unconfirmed",
        ),
        WakeTransportKind::None => Support::Partial(
            "supported when the session is T3-bound; otherwise there is no harness-specific immediate wake surface",
        ),
    }
}

const SPECS: &[HarnessSpec] = &[CLAUDE, CODEX, OMP, PI, HERMES, GROK, DEVIN, MUSE];

pub fn spec(harness: &str) -> Option<&'static HarnessSpec> {
    if harness == "t3" {
        return Some(&T3);
    }
    SPECS.iter().find(|spec| spec.harness == harness)
}

pub fn control_harnesses() -> Vec<&'static str> {
    std::iter::once("t3")
        .chain(crate::harness::SPAWNABLE.iter().copied())
        .collect()
}

fn specs() -> impl Iterator<Item = &'static HarnessSpec> {
    std::iter::once(&T3).chain(SPECS.iter())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlCode {
    UnsupportedOperation,
    UnsupportedSelection,
    InvalidRequest,
    Offline,
    PermissionDenied,
    Transient,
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
    pub fn new(
        code: ControlCode,
        harness: impl Into<String>,
        op: Op,
        message: impl Into<String>,
        accepted: Vec<String>,
    ) -> Self {
        Self {
            code,
            harness: harness.into(),
            op,
            message: message.into(),
            accepted,
        }
    }

    pub fn unsupported_operation(
        harness: impl Into<String>,
        op: Op,
        message: impl Into<String>,
    ) -> Self {
        Self::new(
            ControlCode::UnsupportedOperation,
            harness,
            op,
            message,
            Vec::new(),
        )
    }

    pub fn invalid_request(harness: impl Into<String>, op: Op, message: impl Into<String>) -> Self {
        Self::new(
            ControlCode::InvalidRequest,
            harness,
            op,
            message,
            Vec::new(),
        )
    }

    fn exit_code(&self) -> i32 {
        match self.code {
            ControlCode::UnsupportedSelection
            | ControlCode::InvalidRequest
            | ControlCode::PermissionDenied => 2,
            ControlCode::UnsupportedOperation | ControlCode::Offline => 4,
            ControlCode::Transient => 5,
        }
    }

    pub fn everett(&self) -> EverettError {
        EverettError::new(
            self.exit_code(),
            serde_json::to_string(self).unwrap_or_else(|_| self.message.clone()),
        )
    }
}

impl From<ControlError> for EverettError {
    fn from(error: ControlError) -> Self {
        error.everett()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedSelection {
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub argv: Vec<String>,
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn validate_token(kind: &str, value: &str, harness: &str) -> std::result::Result<(), ControlError> {
    if valid_token(value) {
        return Ok(());
    }
    Err(ControlError::invalid_request(
        harness,
        Op::Create,
        format!("{kind} must be 1-128 ASCII graphic characters and must not start with '-'"),
    ))
}

pub fn unverifiable_selection_reason(harness: &str) -> String {
    let reason = format!(
        "Everett cannot verify this selection before launch; {harness} may substitute or clamp it."
    );
    if harness == "t3" {
        format!("{reason} Use the attested T3 MCP gateway path instead.")
    } else {
        reason
    }
}

fn model_validation(harness: &str) -> (&'static str, String) {
    ("unsupported", unverifiable_selection_reason(harness))
}

/// Validate a create-time selection before a command path, process, session or
/// receipt exists. Every currently selectable field fails closed because no
/// harness gives Everett a trustworthy pre-launch verification source; the
/// typed plumbing remains the single place a future verified source can enable one.
pub fn validate(
    harness: &str,
    selection: &Selection,
) -> std::result::Result<ValidatedSelection, ControlError> {
    let Some(spec) = SPECS.iter().find(|spec| spec.harness == harness) else {
        return Err(ControlError::new(
            ControlCode::InvalidRequest,
            harness,
            Op::Create,
            format!("unknown headless harness {harness:?}"),
            crate::harness::SPAWNABLE
                .iter()
                .map(|h| (*h).to_string())
                .collect(),
        ));
    };
    if let Some(provider) = &selection.provider {
        validate_token("provider", provider, harness)?;
        return Err(ControlError::new(
            ControlCode::UnsupportedSelection,
            harness,
            Op::Create,
            unverifiable_selection_reason(harness),
            Vec::new(),
        ));
    }
    let mut argv = Vec::new();
    let model = if let Some(model) = &selection.model {
        validate_token("model", model, harness)?;
        let (source, reason) = model_validation(harness);
        if source == "unsupported" {
            return Err(ControlError::new(
                ControlCode::UnsupportedSelection,
                harness,
                Op::Create,
                reason,
                Vec::new(),
            ));
        }
        let flag = spec
            .model_flag
            .expect("a supported model source names its flag");
        argv.extend([flag.to_string(), model.clone()]);
        Some(model.clone())
    } else {
        None
    };
    let effort = if let Some(effort) = selection.effort {
        match spec.effort {
            EffortCapability::Args { kind, accepted } if accepted.contains(&effort) => {
                match kind {
                    EffortArgs::Flag(flag) => {
                        argv.extend([flag.to_string(), effort.as_str().to_string()])
                    }
                    EffortArgs::CodexConfig => argv.extend([
                        "-c".to_string(),
                        format!("model_reasoning_effort={}", effort.as_str()),
                    ]),
                }
                Some(effort)
            }
            EffortCapability::Args { accepted, .. } => {
                return Err(ControlError::new(
                    ControlCode::UnsupportedSelection,
                    harness,
                    Op::Create,
                    format!(
                        "effort {:?} is not supported for {harness}; accepted values: {}",
                        effort.as_str(),
                        Effort::names(accepted).join(", ")
                    ),
                    Effort::names(accepted),
                ));
            }
            EffortCapability::Unsupported(reason) | EffortCapability::Impossible(reason) => {
                return Err(ControlError::new(
                    ControlCode::UnsupportedSelection,
                    harness,
                    Op::Create,
                    reason,
                    Vec::new(),
                ));
            }
        }
    } else {
        None
    };
    Ok(ValidatedSelection {
        model,
        effort,
        argv,
    })
}

pub fn t3_start_destination(harness: &str, project: &str) -> bool {
    harness == "t3" || (harness.is_empty() && !project.is_empty())
}

/// Validate the selectable part of a T3 start. Local T3 selection currently
/// fails closed because Everett cannot verify what the runtime will substitute.
pub fn validate_t3(selection: &Selection) -> std::result::Result<(), ControlError> {
    if selection.provider.is_some() || selection.model.is_some() || selection.effort.is_some() {
        return Err(ControlError::new(
            ControlCode::UnsupportedSelection,
            "t3",
            Op::Create,
            unverifiable_selection_reason("t3"),
            Vec::new(),
        ));
    }
    Ok(())
}

fn effort_json(spec: &HarnessSpec) -> Value {
    match spec.effort {
        EffortCapability::Args { kind, accepted } => json!({
            "state": "supported",
            "reason": Value::Null,
            "argument": match kind { EffortArgs::Flag(flag) => json!(flag), EffortArgs::CodexConfig => json!("-c model_reasoning_effort=<value>") },
            "accepted": Effort::names(accepted),
            "applies_to": ["create"],
        }),
        EffortCapability::Unsupported(reason) => {
            json!({"state":"unsupported","reason":reason,"accepted":[],"applies_to":[]})
        }
        EffortCapability::Impossible(reason) => {
            json!({"state":"impossible","reason":reason,"accepted":[],"applies_to":[]})
        }
    }
}

fn provider_json(spec: &HarnessSpec) -> Value {
    json!({
        "state":"unsupported",
        "reason":unverifiable_selection_reason(spec.harness),
        "argument":spec.provider_flag,
        "applies_to":[],
    })
}

fn model_json(spec: &HarnessSpec) -> Value {
    if let Some(flag) = spec.model_flag {
        let (source, reason) = model_validation(spec.harness);
        json!({
            "state": if source == "unsupported" { "unsupported" } else { "supported" },
            "reason": if source == "unsupported" { json!(reason) } else { Value::Null },
            "argument": flag,
            "applies_to": if source == "unsupported" { json!([]) } else { json!(["create"]) },
            "validation": {"source": source, "detail": reason},
        })
    } else {
        json!({"state":"impossible","reason":"no model selection flag","applies_to":[],"validation":{"source":"unsupported","detail":"no model selection flag"}})
    }
}

fn selection_md(value: &Value) -> String {
    let state = value["state"].as_str().unwrap_or("unknown");
    let reason = value["reason"].as_str().unwrap_or("");
    let mut text = if reason.is_empty() {
        state.to_string()
    } else {
        format!("{state}<br>{reason}")
    };
    if state == "supported" {
        if let Some(argument) = value["argument"].as_str() {
            text.push_str(&format!("<br>`{argument}`"));
        }
        if let Some(source) = value["validation"]["source"].as_str() {
            text.push_str(&format!("<br>validation: {source}"));
        }
    }
    text
}

fn row(spec: &HarnessSpec) -> Value {
    let mut ops = Map::new();
    for op in Op::ALL {
        let support = if *op == Op::Wake {
            control_wake_support(spec.harness)
        } else {
            spec.ops.get(*op)
        };
        let mut cell = support.json();
        if let Some(object) = cell.as_object_mut() {
            object.insert(
                "surface".into(),
                json!(match op {
                    Op::Create => "everett_control action=start",
                    Op::Resume | Op::Steer => "everett_control action=send / everett_send",
                    Op::Cancel => "capability report only; no stop action exists",
                    Op::Wake => "everett_control action=wake",
                    Op::Inbox => "everett_send mode=inbox",
                    Op::Read => "everett_control action=read",
                }),
            );
            if *op == Op::Wake {
                object.insert(
                    "entry_points".into(),
                    json!({
                        "everett_control action=wake": control_wake_support(spec.harness).json(),
                        "everett_send mode=ping": send_ping_wake_support(spec.harness).json(),
                    }),
                );
            }
        }
        ops.insert(op.as_str().into(), cell);
    }
    json!({
        "harness": spec.harness,
        "ops": Value::Object(ops),
        "selection": {
            "provider": provider_json(spec),
            "model": model_json(spec),
            "effort": effort_json(spec),
        },
        "hooked": spec.hooked,
        "verified": spec.verified,
        "launcher": if spec.harness == "t3" {
            crate::adapters::t3_cli::launcher_status_in(&crate::adapters::t3code::data_home())
        } else {
            Value::Null
        },
    })
}

pub fn capabilities_json(harness: Option<&str>) -> std::result::Result<Value, ControlError> {
    let rows: Vec<Value> = match harness {
        Some(name) if !name.is_empty() => {
            let Some(spec) = spec(name) else {
                return Err(ControlError::new(
                    ControlCode::InvalidRequest,
                    name,
                    Op::Read,
                    format!("unknown harness {name:?}"),
                    control_harnesses()
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                ));
            };
            vec![row(spec)]
        }
        _ => specs().map(row).collect(),
    };
    Ok(json!({"schema": 1, "source": "everett capability spec", "harnesses": rows}))
}

fn cell(support: Support) -> String {
    let state = support.state();
    match support.reason() {
        Some(reason) => format!("{state}<br>{reason}"),
        None => state.to_string(),
    }
}

fn md_escape(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

pub fn markdown() -> String {
    let mut out = String::from(
        "# Everett control capability matrix\n\nGenerated from `everett-rs/src/capability.rs`; do not edit by hand.\n\n\
         Selection applies only when starting a new session. Everett does not infer effective provider, model, or effort after dispatch.\n\n\
         ## Operations\n\n| Harness | Create | Resume | Steer | Cancel | Wake | Inbox | Read | Hooked |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for spec in specs() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            spec.harness,
            md_escape(&cell(spec.ops.create)),
            md_escape(&cell(spec.ops.resume)),
            md_escape(&cell(spec.ops.steer)),
            md_escape(&cell(spec.ops.cancel)),
            md_escape(&format!(
                "everett_control: {}<br>everett_send mode=ping: {}",
                cell(control_wake_support(spec.harness)),
                cell(send_ping_wake_support(spec.harness))
            )),
            md_escape(&cell(spec.ops.inbox)),
            md_escape(&cell(spec.ops.read)),
            spec.hooked,
        ));
    }
    out.push_str("\nWake cells are scoped to `everett_control action=wake`. `everett_send mode=ping` is separate: T3 bindings, exact verified attached Claude background sessions, and live OMP watcher extensions can be nudged conditionally; consumption is not confirmed. Other harnesses have no immediate wake surface.\n");
    out.push_str("\n## Selection\n\n| Harness | Provider | Model | Effort | Verified CLI |\n| --- | --- | --- | --- | --- |\n");
    for spec in specs() {
        let provider = selection_md(&provider_json(spec));
        let model = selection_md(&model_json(spec));
        let effort = selection_md(&effort_json(spec));
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            spec.harness,
            md_escape(&provider),
            md_escape(&model),
            md_escape(&effort),
            md_escape(spec.verified),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(model: Option<&str>, effort: Option<Effort>) -> Selection {
        Selection {
            provider: None,
            model: model.map(str::to_string),
            effort,
        }
    }

    #[test]
    fn validation_keeps_typed_plumbing_while_selection_fails_closed() {
        let unselected = validate("claude", &selection(None, None)).unwrap();
        assert!(unselected.argv.is_empty());
        for (harness, selection) in [
            ("claude", selection(None, Some(Effort::High))),
            ("grok", selection(None, Some(Effort::Low))),
            ("codex", selection(Some("gpt-6.2-sol"), Some(Effort::Xhigh))),
        ] {
            let error = validate(harness, &selection).unwrap_err();
            assert_eq!(error.code, ControlCode::UnsupportedSelection);
            assert_eq!(error.message, unverifiable_selection_reason(harness));
        }
    }

    #[test]
    fn validation_rejects_bad_selection_before_execution() {
        let provider = validate(
            "claude",
            &Selection {
                provider: Some("anthropic".into()),
                ..selection(None, None)
            },
        )
        .unwrap_err();
        assert_eq!(provider.code, ControlCode::UnsupportedSelection);
        let devin = validate("devin", &selection(None, Some(Effort::High))).unwrap_err();
        assert_eq!(devin.code, ControlCode::UnsupportedSelection);
        let outside = validate("claude", &selection(None, Some(Effort::Minimal))).unwrap_err();
        assert_eq!(outside.code, ControlCode::UnsupportedSelection);
        assert!(outside.accepted.is_empty());
        let dashed = validate("claude", &selection(Some("--print"), None)).unwrap_err();
        assert_eq!(dashed.code, ControlCode::InvalidRequest);
    }

    #[test]
    fn matrix_covers_control_harnesses_and_muse_is_hooked() {
        let matrix = capabilities_json(None).unwrap();
        let rows = matrix["harnesses"].as_array().unwrap();
        assert_eq!(rows.len(), control_harnesses().len());
        assert!(rows
            .iter()
            .any(|row| row["harness"] == "muse" && row["hooked"] == true));
        assert!(markdown().contains("| muse |"));
    }
}
