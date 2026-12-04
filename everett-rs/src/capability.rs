//! The control-plane capability matrix and selection validation.
//!
//! Flags and value sets were verified against the CLIs installed on 2026-12-04:
//! claude 2.1.336, codex-cli 0.174.0, omp 19.4.3, pi 1.8.0,
//! Hermes Agent 0.23.3, grok 1.0.100, devin 3000.16.16, Muse Code 1.4.25,
//! and t3 v0.1.12-nightly.20261124.5191. `codex exec --help` documents
//! `-m` and `-c model_reasoning_effort=<v>`; its values are the union of the
//! bundled `codex debug models --bundled` catalog because levels remain
//! model-dependent. Grok's help documents the flag but not values; its local
//! CLI diagnostic names none, minimal, low, medium, high, xhigh and max.
//! Everett's public effort enum intentionally omits CLI-only off/none states.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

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

const CODEX_EFFORTS: &[Effort] = &[
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
    Effort::Ultra,
];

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
    effort: EffortCapability::Unsupported("t3 exposes --option id=value, but option ids and accepted values depend on the selected provider instance and model; Everett has no deterministic safe mapping"),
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
    effort: EffortCapability::Unsupported("the CLI clamps or substitutes effort by model, and Everett has no per-model catalog to validate the exact effective level"),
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
    effort: EffortCapability::Args {
        kind: EffortArgs::CodexConfig,
        accepted: CODEX_EFFORTS,
    },
    ops: OPS_NORMAL,
    hooked: true,
    verified: "codex-cli 0.174.0: exec --help and bundled model catalog",
};

const OMP: HarnessSpec = HarnessSpec {
    harness: "omp",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("the CLI clamps or substitutes effort by model, and Everett has no per-model catalog to validate the exact effective level"),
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
    effort: EffortCapability::Unsupported("pi clamps --thinking to the selected model's levels, so Everett cannot validate the exact effective effort before launch"),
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
    effort: EffortCapability::Unsupported("the CLI clamps or substitutes effort by model, and Everett has no per-model catalog to validate the exact effective level"),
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
    effort: EffortCapability::Unsupported("the CLI clamps or substitutes effort by model, and Everett has no per-model catalog to validate the exact effective level"),
    ops: OPS_NORMAL,
    hooked: true,
    verified: "grok 1.0.100: --help plus local CLI validation text",
};

const DEVIN: HarnessSpec = HarnessSpec {
    harness: "devin",
    model_flag: Some("--model"),
    provider_flag: None,
    effort: EffortCapability::Unsupported("the devin CLI has no exact effort selection surface"),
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
    effort: EffortCapability::Unsupported("the CLI clamps or substitutes effort by model, and Everett has no per-model catalog to validate the exact effective level"),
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

fn model_validation(harness: &str) -> (&'static str, &'static str) {
    match harness {
        "codex" => ("catalog", "exact ids and per-model efforts come from the catalog loaded by the spawned codex CLI when it matches that executable and is no older than 14 days"),
        "omp" | "pi" => ("unsupported", "the CLI fuzzy-matches model selectors, so Everett cannot prove the exact model before launch"),
        "claude" | "hermes" | "grok" | "devin" | "muse" => ("unsupported", "no local exact-model catalog or verified strict pre-launch rejection exists"),
        "t3" => ("unsupported", "the protocol-4 local runtime does not reject unknown exact models before thread creation; use the attested T3 MCP gateway path instead"),
        _ => ("unsupported", "unknown harness"),
    }
}

fn codex_control_error(message: String, accepted: Vec<String>) -> ControlError {
    ControlError::new(
        ControlCode::UnsupportedSelection,
        "codex",
        Op::Create,
        message,
        accepted,
    )
}

fn codex_cli_version() -> std::result::Result<String, ControlError> {
    let path = std::env::var("PATH").unwrap_or_else(|_| ":/bin:/usr/bin".into());
    let Some(binary) = crate::proc::which("codex", &path) else {
        return Err(codex_control_error(
            "codex model selection requires the codex executable Everett would spawn to be on PATH"
                .into(),
            Vec::new(),
        ));
    };
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    if let Some(version) = CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .ok()
        .and_then(|cache| cache.get(&binary).cloned())
    {
        return Ok(version);
    }
    let output = Command::new(&binary)
        .arg("--version")
        .env_clear()
        .envs(crate::execution::child_env(&HashMap::new()))
        .output()
        .map_err(|error| {
            codex_control_error(
                format!(
                    "could not run the codex executable Everett would spawn for --version: {error}"
                ),
                Vec::new(),
            )
        })?;
    if !output.status.success() {
        return Err(codex_control_error(
            format!(
                "the codex executable Everett would spawn exited {} for --version",
                output.status
            ),
            Vec::new(),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = stdout
        .split_whitespace()
        .filter_map(|token| semver::Version::parse(token).ok())
        .map(|version| version.to_string())
        .next()
        .ok_or_else(|| {
            codex_control_error(
                format!(
                    "could not parse codex --version output from the spawned executable: {}",
                    stdout.trim()
                ),
                Vec::new(),
            )
        })?;
    if let Ok(mut cache) = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        cache.insert(binary, version.clone());
    }
    Ok(version)
}

fn nested_toml_key(value: &toml::Value, key: &str) -> bool {
    match value {
        toml::Value::Table(table) => table
            .iter()
            .any(|(name, child)| (name == key) || nested_toml_key(child, key)),
        toml::Value::Array(items) => items.iter().any(|item| nested_toml_key(item, key)),
        _ => false,
    }
}

fn codex_catalog_path() -> std::result::Result<std::path::PathBuf, ControlError> {
    let home = crate::adapters::codex::data_home();
    let config_path = home.join("config.toml");
    let unresolved = || {
        codex_control_error(
            "codex config uses a profile or catalog override Everett cannot fully resolve; use a top-level model_catalog_json path or refresh the default catalog".into(),
            Vec::new(),
        )
    };
    if let Ok(config_text) = std::fs::read_to_string(&config_path) {
        let config: toml::Value = config_text.parse().map_err(|_| {
            codex_control_error(
                format!("codex config at {} is not valid TOML; cannot resolve the effective model catalog", config_path.display()),
                Vec::new(),
            )
        })?;
        let table = config.as_table().cloned().unwrap_or_default();
        let mut nested = table.clone();
        let top_override = nested.remove("model_catalog_json");
        if table.contains_key("profile")
            || nested_toml_key(&toml::Value::Table(nested), "model_catalog_json")
        {
            return Err(unresolved());
        }
        if let Some(value) = top_override {
            let Some(path) = value.as_str() else {
                return Err(unresolved());
            };
            let path = if let Some(rest) = path.strip_prefix("~/") {
                crate::session::home().join(rest)
            } else {
                let path = std::path::PathBuf::from(path);
                if path.is_absolute() {
                    path
                } else {
                    home.join(path)
                }
            };
            return Ok(path);
        }
    }
    Ok(home.join("models_cache.json"))
}

fn codex_catalog_efforts(model: &str) -> std::result::Result<Vec<Effort>, ControlError> {
    let path = codex_catalog_path()?;
    let error = |message: String, accepted: Vec<String>| codex_control_error(message, accepted);
    let raw = std::fs::read_to_string(&path).map_err(|_| {
        error(
            format!("codex model selection requires the CLI-maintained catalog at {}; run codex once, or omit model", path.display()),
            Vec::new(),
        )
    })?;
    let catalog: Value = serde_json::from_str(&raw).map_err(|_| {
        error(
            format!(
                "codex model catalog at {} is not valid JSON",
                path.display()
            ),
            Vec::new(),
        )
    })?;
    let cli_version = codex_cli_version()?;
    let client_version = catalog
        .get("client_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    if client_version != cli_version {
        return Err(error(
            "codex model catalog was written by a different CLI version; run codex once to refresh its model catalog".to_string(),
            Vec::new(),
        ));
    }
    let fetched = catalog
        .get("fetched_at")
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&chrono::Utc));
    let Some(fetched) = fetched else {
        return Err(error(
            "codex model catalog has no valid fetched_at timestamp; run codex once to refresh its model catalog".to_string(),
            Vec::new(),
        ));
    };
    let age = chrono::Utc::now().signed_duration_since(fetched);
    if age < chrono::Duration::zero() {
        return Err(error(
            "codex model catalog is future-dated; run codex once to refresh its model catalog"
                .to_string(),
            Vec::new(),
        ));
    }
    if age > chrono::Duration::days(14) {
        return Err(error(
            "codex model catalog is older than 14 days; run codex once to refresh its model catalog".to_string(),
            Vec::new(),
        ));
    }
    let models = catalog
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let accepted: Vec<String> = models
        .iter()
        .filter(|m| {
            m.get("supported_in_api")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        })
        .filter_map(|m| m.get("slug").and_then(Value::as_str).map(str::to_string))
        .collect();
    let Some(entry) = models.iter().find(|m| {
        m.get("slug").and_then(Value::as_str) == Some(model)
            && m.get("supported_in_api")
                .and_then(Value::as_bool)
                .unwrap_or(true)
    }) else {
        return Err(error(
            format!("model {model:?} is not in codex's local exact-model catalog"),
            accepted,
        ));
    };
    let efforts = entry
        .get("supported_reasoning_levels")
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(|level| level.get("effort").and_then(Value::as_str))
                .filter_map(Effort::parse)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if efforts.is_empty() {
        return Err(error(
            format!("codex catalog lists no Everett-supported effort values for {model}"),
            Vec::new(),
        ));
    }
    Ok(efforts)
}

/// Validate a create-time selection before a command path, process, session or
/// receipt exists. `provider` is deliberately rejected for headless CLIs: their
/// provider-like flags do not identify T3 provider instances and are outside this surface.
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
            "provider selection is available only for T3 starts; omit provider for a headless harness",
            Vec::new(),
        ));
    }
    let mut argv = Vec::new();
    let mut catalog_efforts = None;
    let model = if let Some(model) = &selection.model {
        validate_token("model", model, harness)?;
        if harness != "codex" {
            let (_, reason) = model_validation(harness);
            return Err(ControlError::new(
                ControlCode::UnsupportedSelection,
                harness,
                Op::Create,
                format!("model selection is not supported for {harness}: {reason}"),
                Vec::new(),
            ));
        }
        catalog_efforts = Some(codex_catalog_efforts(model)?);
        let flag = spec.model_flag.expect("codex has a model flag");
        argv.extend([flag.to_string(), model.clone()]);
        Some(model.clone())
    } else {
        None
    };
    let effort = if let Some(effort) = selection.effort {
        if harness == "codex" {
            let Some(model_efforts) = catalog_efforts.as_deref() else {
                return Err(ControlError::invalid_request(
                    harness,
                    Op::Create,
                    "codex effort requires an explicit catalog-validated model because the default model is unobserved",
                ));
            };
            if !model_efforts.contains(&effort) {
                return Err(ControlError::new(
                    ControlCode::UnsupportedSelection,
                    harness,
                    Op::Create,
                    format!(
                        "effort {:?} is not supported for {} on {}; accepted values: {}",
                        effort.as_str(),
                        selection.model.as_deref().unwrap_or("the selected model"),
                        harness,
                        Effort::names(model_efforts).join(", ")
                    ),
                    Effort::names(model_efforts),
                ));
            }
        }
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
                    format!("effort is not supported for {harness}: {reason}"),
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

/// Validate the selectable part of a T3 start. Everett passes provider/model
/// through to `t3`; effort is rejected because the CLI exposes only generic
/// `--option id=value` passthrough, with ids and values dependent on the model.
pub fn validate_t3(selection: &Selection) -> std::result::Result<(), ControlError> {
    if selection.provider.is_some() && selection.model.is_none() {
        return Err(ControlError::invalid_request(
            "t3",
            Op::Create,
            "provider requires model",
        ));
    }
    if selection.provider.is_some() || selection.model.is_some() || selection.effort.is_some() {
        return Err(ControlError::new(
            ControlCode::UnsupportedSelection,
            "t3",
            Op::Create,
            "provider/model/effort selection is not supported for local T3 starts because the protocol-4 runtime does not validate exact values before thread creation; use the attested T3 MCP gateway path instead",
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
    if spec.harness == "t3" {
        json!({"state":"unsupported","reason":"the protocol-4 local runtime does not validate exact provider instances before thread creation; use the attested T3 MCP gateway path instead","argument":spec.provider_flag,"applies_to":[]})
    } else if spec.provider_flag.is_some() {
        json!({"state":"supported","reason":Value::Null,"argument":spec.provider_flag,"applies_to":["create"]})
    } else {
        json!({"state":"impossible","reason":"provider-instance selection exists only for T3 starts","applies_to":[]})
    }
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
    fn validation_builds_documented_selection_argv() {
        let claude = validate("claude", &selection(None, Some(Effort::High))).unwrap_err();
        assert_eq!(claude.code, ControlCode::UnsupportedSelection);
        assert!(validate("claude", &selection(Some("sonnet"), None)).is_err());
        let grok = validate("grok", &selection(None, Some(Effort::Low))).unwrap_err();
        assert_eq!(grok.code, ControlCode::UnsupportedSelection);

        if !crate::test_support::isolated(
            "capability::tests::validation_builds_documented_selection_argv",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let codex_bin = bin.join("codex");
        std::fs::write(&codex_bin, "#!/bin/sh
echo 'codex-cli 0.174.0'
").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&codex_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
        std::env::set_var("CODEX_HOME", home.path());
        std::fs::write(
            home.path().join("models_cache.json"),
            serde_json::json!({"client_version":"0.174.0","fetched_at":chrono::Utc::now().to_rfc3339(),"models":[{"slug":"gpt-6.2-sol","supported_in_api":true,
                "supported_reasoning_levels":[{"effort":"low"},{"effort":"xhigh"}]}]})
            .to_string(),
        )
        .unwrap();
        let codex = validate(
            "codex",
            &selection(Some("gpt-6.2-sol"), Some(Effort::Xhigh)),
        )
        .unwrap();
        assert_eq!(
            codex.argv,
            ["-m", "gpt-6.2-sol", "-c", "model_reasoning_effort=xhigh"]
        );
        let ultra = validate(
            "codex",
            &selection(Some("gpt-6.2-sol"), Some(Effort::Ultra)),
        )
        .unwrap_err();
        assert_eq!(ultra.code, ControlCode::UnsupportedSelection);
        std::env::remove_var("CODEX_HOME");
        std::env::set_var("PATH", path);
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
