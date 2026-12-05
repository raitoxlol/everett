//! Explicit owner grant to promote remote text to a fixed T3 project's prompt.
//! This does not grant general control, wake, transcript access or destinations.
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use rmcp::model::Tool;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
#[cfg(any(unix, test))]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};

use super::{Binding, OAuthAgent, MAX_RESULT};
use crate::adapters::t3_cli::{self, Dispatch};
use crate::run_state::{Evidence, Event, RunState};

mod t3_mcp;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    owner_account: String,
    client_id: String,
    command: PathBuf,
    project_id: String,
    provider: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<Effort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_mode: Option<RuntimeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allowed_selections: Vec<AllowedSelection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    approved_projects: BTreeMap<String, ProjectGrant>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ProjectGrant {
    project_id: String,
    provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_mode: Option<RuntimeMode>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct AllowedSelection {
    model: String,
    effort: Effort,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Selection<'a> {
    model: &'a str,
    effort: Option<Effort>,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Effort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl Policy {
    pub(super) fn validate(&self, binding: &Binding) -> Result<(), String> {
        let token =
            |s: &str| !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic());
        if binding.oauth.is_none()
            || !token(&self.owner_account)
            || !token(&self.client_id)
            || !super::valid_destination(&self.project_id)
            || self.project_id.starts_with('-')
            || !token(&self.provider)
            || !token(&self.model)
            || !self.command.is_absolute()
            || !crate::proc::is_executable(&self.command.to_string_lossy())
        {
            return Err("native_start requires OAuth, an exact owner_account/client_id, executable absolute command, fixed project_id, provider and model".into());
        }
        match (&self.mcp_endpoint, self.effort) {
            (None, None) if self.allowed_selections.is_empty() => {}
            (Some(endpoint), Some(_)) if t3_mcp::loopback_endpoint(endpoint) => {}
            _ => return Err(
                "native_start effort requires a matching mcp_endpoint at a loopback T3 /mcp URL"
                    .into(),
            ),
        }
        if self.mcp_endpoint.is_none()
            && (self.runtime_mode.is_some()
                || self.approved_projects.values().any(|grant| grant.runtime_mode.is_some()))
        {
            return Err("native_start runtime_mode requires a matching mcp_endpoint at a loopback T3 /mcp URL".into());
        }
        if self.allowed_selections.len() > 32
            || self
                .allowed_selections
                .iter()
                .enumerate()
                .any(|(index, pair)| {
                    !token(&pair.model)
                        || (pair.model == self.model && Some(pair.effort) == self.effort)
                        || self.allowed_selections[..index].contains(pair)
                })
        {
            return Err("native_start allowed_selections must contain at most 32 distinct non-default model/effort pairs".into());
        }
        if self.approved_projects.len() > 32
            || self.approved_projects.iter().any(|(alias, grant)| {
                alias == "default"
                    || alias.len() > 64
                    || !super::valid_destination(alias)
                    || !super::valid_destination(&grant.project_id)
                    || grant.project_id.starts_with('-')
                    || !token(&grant.provider)
            })
        {
            return Err("native_start approved_projects requires distinct aliases and exact project/provider instances".into());
        }
        Ok(())
    }

    fn permitted_projects(&self) -> String {
        std::iter::once("default")
            .chain(self.approved_projects.keys().map(String::as_str))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn permitted_selections(&self) -> String {
        let pair = |model: &str, effort: Option<Effort>| {
            let effort = effort
                .and_then(|effort| serde_json::to_value(effort).ok())
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| "owner-fixed-effort".into());
            format!("{model}/{effort}")
        };
        std::iter::once(pair(&self.model, self.effort))
            .chain(self.allowed_selections.iter().map(|selection| pair(&selection.model, Some(selection.effort))))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn project_error(&self, reason: &str) -> String {
        format!("{reason}; permitted project aliases: {}", self.permitted_projects())
    }

    fn selection_error(&self, reason: &str) -> String {
        format!("{reason}; permitted model/effort pairs: {}", self.permitted_selections())
    }

    fn resolve_project(&self, args: &Map<String, Value>) -> Result<Self, String> {
        let alias = match args.get("project") {
            None => "default",
            Some(value) => value.as_str().ok_or_else(|| self.project_error("project must be an approved alias"))?,
        };
        let mut selected = self.clone();
        if alias != "default" {
            let grant = self
                .approved_projects
                .get(alias)
                .ok_or_else(|| self.project_error("project is not owner-approved"))?;
            selected.project_id = grant.project_id.clone();
            selected.provider = grant.provider.clone();
            if grant.runtime_mode.is_some() {
                selected.runtime_mode = grant.runtime_mode;
            }
        }
        Ok(selected)
    }

    pub(super) fn scope_info(&self) -> Value {
        let describe = |project: &str, provider: &str, runtime_mode: Option<RuntimeMode>| {
            json!({
                "fixed_project":project, "configured_provider":provider,
                "default_selection":self.default_selection(),
                "runtime_mode":runtime_mode,
                "receipt_mode":if self.mcp_endpoint.is_some() { "attested" } else { "legacy" }
            })
        };
        let mut projects = serde_json::Map::new();
        projects.insert("default".into(), describe(&self.project_id, &self.provider, self.runtime_mode));
        for (alias, grant) in &self.approved_projects {
            projects.insert(alias.clone(), describe(&grant.project_id, &grant.provider, grant.runtime_mode.or(self.runtime_mode)));
        }
        let mut scope = describe(&self.project_id, &self.provider, self.runtime_mode);
        scope["default_project"] = json!("default");
        scope["projects"] = json!(projects);
        scope
    }

    fn default_selection(&self) -> Selection<'_> {
        Selection {
            model: &self.model,
            effort: self.effort,
        }
    }

    fn resolve_selection<'a>(
        &'a self,
        args: &'a Map<String, Value>,
    ) -> Result<Selection<'a>, String> {
        if self.mcp_endpoint.is_none()
            && (args.contains_key("model") || args.contains_key("effort"))
        {
            return Err(self.selection_error("explicit model or effort requires the T3 MCP transport"));
        }
        let model = match args.get("model") {
            Some(value) => value.as_str().ok_or_else(|| self.selection_error("model must be a string"))?,
            None => &self.model,
        };
        let effort = match args.get("effort") {
            Some(value) => Some(
                serde_json::from_value::<Effort>(value.clone())
                    .map_err(|_| self.selection_error("effort must be a supported reasoning effort string"))?,
            ),
            None => self.effort,
        };
        let selection = Selection { model, effort };
        if selection == self.default_selection()
            || self
                .allowed_selections
                .iter()
                .any(|pair| pair.model == model && Some(pair.effort) == effort)
        {
            return Ok(selection);
        }
        Err(self.selection_error("model and effort must match an owner-authorized pair"))
    }

    pub(super) fn permits(&self, agent: Option<&OAuthAgent>) -> bool {
        agent.is_some_and(|a| {
            a.account.as_deref() == Some(self.owner_account.as_str())
                && a.client_id == self.client_id
        })
    }
}

pub(super) fn tool(policy: &Policy) -> Tool {
    let mut schema = json!({
        "name":"everett_start",
        "description":"Start a NEW native T3 run in the owner's fixed default project/provider or an explicitly approved project alias; it cannot reach an existing thread -- for a handoff to an existing session or T3 Code thread, use everett_send with an ID from everett_directory. When advertised, choose an owner-authorized model and effort pair or omit both to use the default. This promotes text to a model prompt and may consume the owner's model allowance. Reuse the same request ID and inputs after an uncertain result. A dispatch receipt establishes only T3 dispatch.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["request_id","text","identity_handle"],"properties":{
            "request_id":{"type":"string","minLength":32,"maxLength":128},
            "text":{"type":"string","minLength":1,"maxLength":16000},
            "identity_handle":{"type":"string","minLength":64,"maxLength":64}
        }},
        "annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true}
    });
    if !policy.approved_projects.is_empty() {
        let aliases: Vec<_> = std::iter::once("default")
            .chain(policy.approved_projects.keys().map(String::as_str))
            .collect();
        schema["inputSchema"]["properties"]["project"] = json!({"type":"string","enum":aliases,"default":"default", "description":"Owner-approved alias. Omit for the original fixed grant."});
    }
    if let Some(effort) = policy.effort {
        let mut models = vec![policy.model.as_str()];
        let mut efforts = vec![effort];
        let mut choices = vec![json!({"properties":{
            "model":{"const":policy.model}, "effort":{"const":effort}
        }})];
        for pair in &policy.allowed_selections {
            let mut required = Vec::new();
            if pair.model != policy.model {
                required.push("model");
            }
            if pair.effort != effort {
                required.push("effort");
            }
            choices.push(json!({"required":required, "properties":{
                "model":{"const":pair.model}, "effort":{"const":pair.effort}
            }}));
            if !models.contains(&pair.model.as_str()) {
                models.push(&pair.model);
            }
            if !efforts.contains(&pair.effort) {
                efforts.push(pair.effort);
            }
        }
        let props = &mut schema["inputSchema"]["properties"];
        props["model"] = json!({"type":"string", "enum":models, "default":policy.model});
        props["effort"] = json!({"type":"string", "enum":efforts, "default":effort,
            "description": "Use with a matching model from the allowed pairs."});
        schema["inputSchema"]["anyOf"] = json!(choices);
    }
    serde_json::from_value(schema).expect("native start tool schema")
}

pub(super) fn status_tool() -> Tool {
    serde_json::from_value(json!({
        "name":"everett_start_status",
        "description":"Read-only reconciliation of this registered identity's own accepted native start. Supply its original request_id, never a thread ID. Reports T3 run metadata, not transcript or inbox reply proof. No dispatch or control.",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["request_id","identity_handle"],"properties":{
            "request_id":{"type":"string","minLength":32,"maxLength":128},
            "identity_handle":{"type":"string","minLength":64,"maxLength":64}
        }},
        "annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}
    })).expect("native status schema")
}

fn receipt_policy(policy: &Policy, receipt: &Value) -> Result<Policy, String> {
    let mut selected = policy.clone();
    let configured = receipt.get("configured");
    let project_id = receipt
        .get("project_id")
        .or_else(|| configured.and_then(|value| value.get("project_id")))
        .and_then(Value::as_str);
    let provider = receipt
        .get("configured_provider")
        .or_else(|| configured.and_then(|value| value.get("provider")))
        .and_then(Value::as_str);
    if let Some(project_id) = project_id {
        let default_matches = project_id == policy.project_id
            && provider.is_none_or(|provider| provider == policy.provider);
        if !default_matches {
            let grant = policy
                .approved_projects
                .values()
                .find(|grant| {
                    project_id == grant.project_id
                        && provider.is_none_or(|provider| provider == grant.provider)
                })
                .ok_or("native receipt no longer matches an approved project/provider")?;
            selected.project_id = grant.project_id.clone();
            selected.provider = grant.provider.clone();
        }
    } else if provider.is_some_and(|provider| provider != policy.provider) {
        return Err("native receipt no longer matches an approved project/provider".into());
    }
    selected.runtime_mode = match receipt
        .get("configured_runtime_mode")
        .or_else(|| configured.and_then(|value| value.get("runtime_mode")))
    {
        None | Some(Value::Null) => None,
        Some(mode) => serde_json::from_value(mode.clone()).map_err(|_| STORE_ERROR)?,
    };
    Ok(selected)
}

pub(super) async fn status(
    binding: &Binding,
    policy: &Policy,
    args: Map<String, Value>,
) -> Result<Value, String> {
    if args.len() != 1 {
        return Err("status requires only the original request_id".into());
    }
    let key = args
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|s| {
            (32..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or("invalid request_id")?;
    let oauth = binding
        .oauth
        .as_ref()
        .ok_or("native status requires OAuth")?;
    let scope = hash(
        &serde_json::to_vec(&(
            &oauth.issuer,
            &oauth.resource,
            &policy.owner_account,
            &policy.client_id,
        ))
        .map_err(|_| STORE_ERROR)?,
    );
    let request_key =
        hash(&serde_json::to_vec(&(&binding.agent_id, key)).map_err(|_| STORE_ERROR)?);
    let path = binding.home.join(".everett/gateway-starts.sqlite");
    if !path.exists() {
        return Err("no native request owned by this identity".into());
    }
    if !crate::storage::path_is_private(&path) {
        return Err(STORE_ERROR.into());
    }
    let con = journal(binding)?;
    let raw: String = con
        .query_row(
            "SELECT result FROM starts WHERE scope=?1 AND request_key=?2",
            params![scope, request_key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| STORE_ERROR)?
        .ok_or("no native request owned by this identity")?;
    if raw.len() > MAX_RESULT {
        return Err(STORE_ERROR.into());
    }
    let receipt: Value = serde_json::from_str(&raw).map_err(|_| STORE_ERROR)?;
    if receipt["request_id"] != key {
        return Err(STORE_ERROR.into());
    }
    let selected = receipt_policy(policy, &receipt)?;
    cached_receipt(&raw, key, &selected, &receipt["requested"])?;
    if receipt["dispatch_confirmed"] != true {
        return Ok(
            json!({"receipt":receipt,"reconciliation":{"source":null,"diagnostic":"no_accepted_run","pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false}}),
        );
    }
    if selected.mcp_endpoint.is_none() {
        return Ok(
            json!({"receipt":receipt,"reconciliation":{"source":null,"diagnostic":"legacy_dispatch_only","pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false}}),
        );
    }
    let Some(run_id) = receipt["run_id"].as_str().map(str::to_owned) else {
        return Ok(
            json!({"receipt":receipt,"reconciliation":{"source":null,"diagnostic":"thread_only_no_run","pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false}}),
        );
    };
    // Read, poll, and compare-and-swap: the slow T3 network read never holds a
    // journal write lock, and its sequence detects stale responses after races.
    let (base_checkpoint, base_row) = read_checkpoint(&con, &scope, &request_key)?;
    let copy = receipt.clone();
    let duration = Duration::from_secs_f64(binding.timeout);
    let (observed_seq, observed) = tokio::task::spawn_blocking(move || {
        (observation_seq(), t3_mcp::reconcile(&selected, &copy, duration))
    })
    .await
    .map_err(|_| "native status unavailable")?;
    let observation = observed.as_ref().ok().and_then(|value| {
        Evidence::run_status(&run_id, value["status"].as_str()?, value["reply_confirmed"] == true)
    });
    let checkpoint = persist_checkpoint(
        &con,
        &scope,
        &request_key,
        &run_id,
        (base_checkpoint, base_row),
        observation.as_ref(),
        observed_seq,
    )?;
    let state = checkpoint.state;
    let mut reconciliation = observed.unwrap_or_else(|code| json!({"source":null,"diagnostic":code,"pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false}));
    // Public booleans remain poll-local for compatibility. Historical terminal
    // evidence is internal only; when it cannot agree with this poll, state is omitted.
    if let Some(state) = state {
        let compatible = reconciliation["completion_confirmed"] == true
            || !matches!(state, RunState::Completed | RunState::Replied);
        if compatible {
            reconciliation["state"] = json!(state);
        }
    }
    Ok(json!({"receipt":receipt,"reconciliation":reconciliation}))
}

const STORE_ERROR: &str =
    "native start journal unavailable; reconcile existing requests before retrying";

const RECOVERY: &str = "Reuse this request_id and identical text to read its receipt. Do not launch under a new ID until the owner reconciles T3; a previous dispatch may have succeeded.";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DispatchDiagnostic {
    InterruptedOrPending,
    CliUnavailable,
    CliIoError,
    CliExit,
    CliTimeout,
    CliOutputTooLarge,
    InvalidReceipt,
    DestinationMismatchOrMissingRun,
    // Retain diagnostic spellings accepted in receipts written by older builds.
    T3McpUnavailable,
    T3ModelOrEffortUnavailable,
    T3McpLaunchUnconfirmed,
    T3EffectiveSelectionMismatch,
    T3EffectiveRuntimeModeMismatch,
    T3RuntimeModeAttestationUnavailable,
}

// T3 thread/run IDs are opaque receipt values, never Everett inbox paths.
fn valid_receipt_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_caller_requested(value: &Value) -> bool {
    let Some(object) = value.as_object() else { return false };
    object.len() == 3
        && ["project", "model", "effort"].iter().all(|key| {
            object.get(*key).is_some_and(|value| {
                value.is_null()
                    || value.as_str().is_some_and(|text| {
                        !text.is_empty()
                            && if *key == "effort" {
                                serde_json::from_value::<Effort>(value.clone()).is_ok()
                            } else {
                                valid_receipt_id(text)
                            }
                    })
            })
        })
}

fn valid_configured_selection(value: &Value, policy: &Policy) -> bool {
    let Some(object) = value.as_object() else { return false };
    object.len() == 5
        && object.get("project_id") == Some(&json!(policy.project_id))
        && object.get("provider") == Some(&json!(policy.provider))
        && object.get("model").and_then(Value::as_str).is_some_and(valid_receipt_id)
        && object.get("effort").is_some_and(|effort| {
            effort.is_null() || serde_json::from_value::<Effort>(effort.clone()).is_ok()
        })
        && object.get("runtime_mode").is_some_and(|mode| {
            mode.is_null() || serde_json::from_value::<RuntimeMode>(mode.clone()).is_ok()
        })
}

fn modern_receipt(value: &Value) -> bool {
    value.get("caller_requested").is_some()
        || value.get("configured").is_some()
        || value.get("effective_source").is_some()
}

fn cached_receipt(
    raw: &str,
    key: &str,
    policy: &Policy,
    requested: &Value,
) -> Result<Value, String> {
    if raw.len() > MAX_RESULT {
        return Err(STORE_ERROR.into());
    }
    let value: Value = serde_json::from_str(raw).map_err(|_| STORE_ERROR)?;
    let object = value.as_object().ok_or(STORE_ERROR)?;
    if value["request_id"] != key
        || [
            "pickup_confirmed",
            "completion_confirmed",
            "reply_confirmed",
        ]
        .iter()
        .any(|k| value[*k] != false)
    {
        return Err(STORE_ERROR.into());
    }
    let allowed: &[&str] = match value["state"].as_str() {
        Some("dispatch_confirmed")
            if value["dispatch_confirmed"] == true
                && value["project_id"] == policy.project_id
                && value.get("native_session_id") == Some(&Value::Null)
                && value["thread_id"].as_str().is_some_and(valid_receipt_id)
                && value["run_id"].as_str().is_some_and(valid_receipt_id) =>
        {
            &[
                "state",
                "dispatch_confirmed",
                "request_id",
                "thread_id",
                "run_id",
                "project_id",
                "native_session_id",
                "pickup_confirmed",
                "completion_confirmed",
                "reply_confirmed",
            ]
        }
        Some("dispatch_unconfirmed")
            if value["dispatch_confirmed"] == false
                && value["recovery"] == RECOVERY
                && value["diagnostic"].as_str().is_some_and(|diagnostic| {
                    use serde::de::{value::StrDeserializer, IntoDeserializer};
                    let value: StrDeserializer<'_, serde::de::value::Error> =
                        diagnostic.into_deserializer();
                    DispatchDiagnostic::deserialize(value).is_ok()
                }) =>
        {
            &[
                "state",
                "dispatch_confirmed",
                "diagnostic",
                "request_id",
                "pickup_confirmed",
                "completion_confirmed",
                "reply_confirmed",
                "recovery",
            ]
        }
        _ => return Err(STORE_ERROR.into()),
    };
    if object.keys().any(|k| {
        !matches!(
            k.as_str(),
            "requested"
                | "effective"
                | "caller_requested"
                | "configured"
                | "effective_source"
                | "configured_provider"
                | "effective_provider"
                | "configured_runtime_mode"
                | "effective_runtime_mode"
                | "receipt_mode"
        ) && !allowed.contains(&k.as_str())
    }) {
        return Err(STORE_ERROR.into());
    }
    if value.get("effective_provider").is_some_and(|v| {
        v != &if policy.mcp_endpoint.is_some() {
            json!(policy.provider)
        } else {
            Value::Null
        }
    }) {
        return Err(STORE_ERROR.into());
    }
    let configured_runtime = json!(policy.runtime_mode);
    let effective_runtime = if policy.mcp_endpoint.is_some() { configured_runtime.clone() } else { Value::Null };
    if value
        .get("configured_provider")
        .is_some_and(|v| v != &policy.provider)
        || value.get("configured_runtime_mode").is_some_and(|v| *v != configured_runtime)
        || value.get("effective_runtime_mode").is_some_and(|v| *v != effective_runtime)
        || value.get("receipt_mode").is_some_and(|v| {
            v != if policy.mcp_endpoint.is_some() {
                "attested"
            } else {
                "legacy"
            }
        })
    {
        return Err(STORE_ERROR.into());
    }
    let modern = modern_receipt(&value);
    if modern {
        let configured = value.get("configured").ok_or(STORE_ERROR)?;
        if !valid_caller_requested(&value["caller_requested"])
            || !valid_configured_selection(configured, policy)
            || value.get("requested") != Some(configured)
        {
            return Err(STORE_ERROR.into());
        }
        let source = value
            .get("effective_source")
            .and_then(Value::as_str)
            .ok_or(STORE_ERROR)?;
        if value["effective"].is_null() {
            if source != EFFECTIVE_SOURCE_UNOBSERVED {
                return Err(STORE_ERROR.into());
            }
        } else if source != EFFECTIVE_SOURCE_T3_NATIVE_LAUNCH || value["effective"] != *configured {
            return Err(STORE_ERROR.into());
        }
    }
    let effective = if value["dispatch_confirmed"] == true && policy.mcp_endpoint.is_some() {
        requested.clone()
    } else {
        Value::Null
    };
    let legacy = policy.mcp_endpoint.is_none()
        && value.get("requested").is_none()
        && value.get("effective").is_none();
    if !legacy
        && (value.get("requested") != Some(requested) || value.get("effective") != Some(&effective))
    {
        return Err(STORE_ERROR.into());
    }
    Ok(value)
}

const EFFECTIVE_SOURCE_UNOBSERVED: &str = "unobserved";
const EFFECTIVE_SOURCE_T3_NATIVE_LAUNCH: &str = "t3_native_launch";

fn caller_requested(args: &Map<String, Value>) -> Value {
    json!({
        "project": args.get("project").cloned().unwrap_or(Value::Null),
        "model": args.get("model").cloned().unwrap_or(Value::Null),
        "effort": args.get("effort").cloned().unwrap_or(Value::Null),
    })
}

fn configured_selection(policy: &Policy, selection: Selection<'_>) -> Value {
    json!({
        "project_id": policy.project_id,
        "provider": policy.provider,
        "model": selection.model,
        "effort": selection.effort,
        "runtime_mode": policy.runtime_mode,
    })
}

fn effective_selection(dispatch_confirmed: bool, policy: &Policy, configured: &Value) -> (Value, &'static str) {
    if dispatch_confirmed && policy.mcp_endpoint.is_some() {
        (configured.clone(), EFFECTIVE_SOURCE_T3_NATIVE_LAUNCH)
    } else {
        (Value::Null, EFFECTIVE_SOURCE_UNOBSERVED)
    }
}

fn hash(value: &[u8]) -> String {
    hex::encode(Sha256::digest(value))
}

// The start journal persists one bounded fold checkpoint per request, never a log.
#[derive(Clone, Serialize, Deserialize)]
struct RunEvidenceCheckpoint {
    state: Option<RunState>, epoch: u64, seen_events: Vec<Event>, terminal: bool,
    consistent: bool, version: u64, last_observed_seq: u64,
}

impl RunEvidenceCheckpoint {
    fn empty() -> Self {
        Self { state: None, epoch: 0, seen_events: vec![], terminal: false, consistent: true, version: 0, last_observed_seq: 0 }
    }

    fn seeded(run_id: &str) -> Self {
        let mut checkpoint = Self::empty();
        checkpoint.fold(&Evidence::Dispatched { run_id: run_id.into() });
        checkpoint.version = 1;
        checkpoint
    }

    fn fold(&mut self, evidence: &Evidence) {
        if active_evidence(evidence) && self.terminal {
            self.epoch += 1;
            self.state = Some(if self.seen_events.contains(&Event::DispatchConfirmed) { RunState::Delivered } else { RunState::Queued });
            self.seen_events.retain(|event| *event == Event::DispatchConfirmed);
            self.consistent = true;
            self.terminal = false;
        }
        if !self.consistent { return; }
        let mut state = self.state.unwrap_or(RunState::Queued);
        let mut events = evidence.events();
        if state == RunState::AwaitingApproval
            && matches!(evidence, Evidence::RunStatus { status, .. } if matches!(status.as_str(), "running" | "completed"))
        {
            events.insert(0, Event::Resumed);
        }
        for event in events {
            if self.seen_events.contains(&event) { continue; }
            match state.advance(event) {
                Ok(next) => { state = next; self.seen_events.push(event); }
                Err(_) => { self.consistent = false; self.state = None; return; }
            }
        }
        self.state = Some(state);
        self.terminal = matches!(state, RunState::Completed | RunState::Failed | RunState::Cancelled | RunState::Replied);
    }
}

fn active_evidence(evidence: &Evidence) -> bool {
    matches!(evidence, Evidence::RunStatus { status, .. } if matches!(status.as_str(),
        "preparing" | "queued" | "starting" | "running" | "waiting" |
        "awaiting_approval" | "approval_required" | "needs_input" | "waiting_for_answer"))
}

fn decode_checkpoint(stored: &str, version: u64) -> Result<RunEvidenceCheckpoint, String> {
    let value: Value = serde_json::from_str(stored).map_err(|_| STORE_ERROR)?;
    let legacy = if value.is_array() { Some(value.clone()) } else { value.get("evidence").cloned() };
    if let Some(value) = legacy {
        let evidence: Vec<Evidence> = serde_json::from_value(value).map_err(|_| STORE_ERROR)?;
        let mut checkpoint = RunEvidenceCheckpoint::empty();
        for item in evidence { checkpoint.fold(&item); }
        checkpoint.version = version;
        return Ok(checkpoint);
    }
    let mut checkpoint: RunEvidenceCheckpoint = serde_json::from_value(value).map_err(|_| STORE_ERROR)?;
    checkpoint.version = version;
    Ok(checkpoint)
}

fn read_checkpoint(con: &Connection, scope: &str, request_key: &str) -> Result<(RunEvidenceCheckpoint, bool), String> {
    let row: Option<(String, u64)> = con
        .query_row(
            "SELECT evidence,version FROM start_evidence WHERE scope=?1 AND request_key=?2",
            params![scope, request_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| STORE_ERROR)?;
    Ok(match row {
        Some((stored, version)) => (decode_checkpoint(&stored, version)?, true),
        None => (RunEvidenceCheckpoint::empty(), false),
    })
}

fn observation_seq() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64).unwrap_or(1)
}

fn write_checkpoint(
    con: &Connection, scope: &str, request_key: &str, candidate: &RunEvidenceCheckpoint, row_exists: bool,
) -> Result<bool, String> {
    let next = candidate.version + 1;
    let mut stored = candidate.clone();
    stored.version = next;
    let encoded = serde_json::to_string(&stored).map_err(|_| STORE_ERROR)?;
    if encoded.len() > MAX_RESULT { return Err(STORE_ERROR.into()); }
    let changed = if row_exists {
        con.execute(
            "UPDATE start_evidence SET evidence=?3,version=?4 WHERE scope=?1 AND request_key=?2 AND version=?5",
            params![scope, request_key, encoded, next, candidate.version],
        )
    } else {
        con.execute(
            "INSERT OR IGNORE INTO start_evidence(scope,request_key,evidence,version) VALUES(?1,?2,?3,?4)",
            params![scope, request_key, encoded, next],
        )
    }
    .map_err(|_| STORE_ERROR)?;
    Ok(changed == 1)
}

fn persist_checkpoint(
    con: &Connection, scope: &str, request_key: &str, run_id: &str,
    base: (RunEvidenceCheckpoint, bool), observation: Option<&Evidence>, observed_seq: u64,
) -> Result<RunEvidenceCheckpoint, String> {
    let (mut base, mut row_exists) = base;
    for _ in 0..8 {
        let mut candidate = base.clone();
        if candidate.seen_events.is_empty() {
            candidate.fold(&Evidence::Dispatched { run_id: run_id.into() });
        }
        if let Some(observation) = observation {
            if observed_seq <= candidate.last_observed_seq { return Ok(candidate); }
            candidate.last_observed_seq = observed_seq;
            candidate.fold(observation);
        }
        if write_checkpoint(con, scope, request_key, &candidate, row_exists)? {
            candidate.version += 1;
            return Ok(candidate);
        }
        let reread = read_checkpoint(con, scope, request_key)?;
        base = reread.0;
        row_exists = reread.1;
        if !row_exists { return Err(STORE_ERROR.into()); }
    }
    Err(STORE_ERROR.into())
}

fn evidence_has_version(con: &Connection) -> Result<bool, String> {
    let columns = con.prepare("PRAGMA table_info(start_evidence)").map_err(|_| STORE_ERROR)?
        .query_map([], |row| row.get::<_, String>(1)).map_err(|_| STORE_ERROR)?
        .collect::<Result<Vec<_>, _>>().map_err(|_| STORE_ERROR)?;
    Ok(columns.iter().any(|column| column == "version"))
}

fn journal(binding: &Binding) -> Result<Connection, String> {
    let dir = binding.home.join(".everett");
    #[cfg(unix)]
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|_| STORE_ERROR)?;
    let path = dir.join("gateway-starts.sqlite");
    #[cfg(unix)]
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(STORE_ERROR.into()),
    }
    #[cfg(windows)]
    {
        crate::storage::private_dir_io(&dir).map_err(|_| STORE_ERROR)?;
        crate::storage::open_private_lock(&path).map_err(|_| STORE_ERROR)?;
    }
    if !crate::storage::path_is_private(&path) {
        return Err(STORE_ERROR.into());
    }
    let con = Connection::open(&path).map_err(|_| STORE_ERROR)?;
    con.busy_timeout(Duration::from_secs(2))
        .map_err(|_| STORE_ERROR)?;
    con.execute_batch("PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS starts (
        scope TEXT NOT NULL, request_key TEXT NOT NULL, fingerprint TEXT NOT NULL, result TEXT NOT NULL,
        PRIMARY KEY(scope,request_key));
        CREATE TABLE IF NOT EXISTS start_evidence (
        scope TEXT NOT NULL, request_key TEXT NOT NULL, evidence TEXT NOT NULL,
        version INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(scope,request_key));").map_err(|_| STORE_ERROR)?;
    if !evidence_has_version(&con)? {
        let migrated = con.execute("ALTER TABLE start_evidence ADD COLUMN version INTEGER NOT NULL DEFAULT 0", []).is_ok();
        if !migrated && !evidence_has_version(&con)? { return Err(STORE_ERROR.into()); }
    }
    Ok(con)
}

pub(super) async fn start(
    binding: &Binding,
    policy: &Policy,
    args: Map<String, Value>,
) -> Result<Value, String> {
    if args.keys().any(|k| {
        !matches!(
            k.as_str(),
            "request_id" | "text" | "model" | "effort" | "project"
        )
    }) {
        return Err("unexpected native start argument".into());
    }
    let selected_policy = policy.resolve_project(&args)?;
    let policy = &selected_policy;
    let key = args
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|s| {
            (32..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or("request_id must be 32..128 URL-safe characters")?;
    let selection = policy.resolve_selection(&args)?;
    let caller = caller_requested(&args);
    let configured = configured_selection(policy, selection);
    let requested = configured.clone();
    super::require_text(&args, "text", 16000)?;
    let text = args["text"].as_str().expect("validated text");
    let oauth = binding
        .oauth
        .as_ref()
        .ok_or("native start requires OAuth")?;
    let scope = hash(
        &serde_json::to_vec(&(
            &oauth.issuer,
            &oauth.resource,
            &policy.owner_account,
            &policy.client_id,
        ))
        .map_err(|_| STORE_ERROR)?,
    );
    let request_key =
        hash(&serde_json::to_vec(&(&binding.agent_id, key)).map_err(|_| STORE_ERROR)?);
    let legacy_fingerprint = hash(
        &if selection == policy.default_selection() {
            serde_json::to_vec(&(policy, text))
        } else {
            serde_json::to_vec(&(policy, text, selection))
        }
        .map_err(|_| STORE_ERROR)?,
    );
    let fingerprint = hash(
        &serde_json::to_vec(&(policy, text, &caller)).map_err(|_| STORE_ERROR)?,
    );
    let legacy_requested = json!(selection);
    let unknown = json!({"state":"dispatch_unconfirmed","dispatch_confirmed":false,"diagnostic":DispatchDiagnostic::InterruptedOrPending,"request_id":key,
        "caller_requested":caller.clone(),"configured":configured.clone(),"requested":requested.clone(),"effective":null,"effective_source":EFFECTIVE_SOURCE_UNOBSERVED,
        "pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false,
        "recovery":RECOVERY});
    let mut con = journal(binding)?;
    {
        let tx = con
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORE_ERROR)?;
        let prior: Option<(String, String)> = tx
            .query_row(
                "SELECT fingerprint,result FROM starts WHERE scope=?1 AND request_key=?2",
                params![scope, request_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| STORE_ERROR)?;
        if let Some((old, result)) = prior {
            let stored: Value = serde_json::from_str(&result).map_err(|_| STORE_ERROR)?;
            let modern = modern_receipt(&stored);
            let matches = if modern {
                old == fingerprint
            } else {
                old == legacy_fingerprint
            };
            if !matches {
                return Err(
                    "request_id belongs to a different native start request or owner policy".into(),
                );
            }
            let expected_requested = if modern { &requested } else { &legacy_requested };
            return cached_receipt(&result, key, policy, expected_requested);
        }
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM starts WHERE scope=?1",
                [&scope],
                |r| r.get(0),
            )
            .map_err(|_| STORE_ERROR)?;
        if count >= 256 {
            return Err("native start journal limit reached; owner reconciliation required".into());
        }
        tx.execute(
            "INSERT INTO starts(scope,request_key,fingerprint,result) VALUES(?1,?2,?3,?4)",
            params![scope, request_key, fingerprint, unknown.to_string()],
        )
        .map_err(|_| STORE_ERROR)?;
        // Commit before dispatch. Cancellation/crash at any later point must never replay a prompt.
        tx.commit().map_err(|_| STORE_ERROR)?;
    }
    let receipt = if policy.mcp_endpoint.is_some() {
        let request_key_for_t3 = hash(format!("{scope}/{request_key}").as_bytes());
        let policy = policy.clone();
        let model = selection.model.to_owned();
        let effort = selection.effort;
        let prompt = text.to_owned();
        let timeout = Duration::from_secs_f64(binding.timeout);
        tokio::task::spawn_blocking(move || {
            let selection = Selection {
                model: &model,
                effort,
            };
            t3_mcp::launch(&policy, selection, &prompt, &request_key_for_t3, timeout)
        })
        .await
        .unwrap_or(Err(t3_mcp::LaunchError::Unconfirmed(
            DispatchDiagnostic::T3McpLaunchUnconfirmed,
        )))
    } else {
        launch_cli(binding, policy, text)
            .await
            .map_err(t3_mcp::LaunchError::Unconfirmed)
    };
    let result = match receipt {
        Ok(receipt) => {
            let (effective, effective_source) = effective_selection(true, policy, &configured);
            let mut value = json!({"state":"dispatch_confirmed","dispatch_confirmed":true,"request_id":key,
            "thread_id":receipt["threadId"],"run_id":receipt["runId"],"project_id":receipt["projectId"],
            "caller_requested":caller.clone(),"configured":configured.clone(),"requested":requested.clone(),
            "configured_provider":policy.provider,
            "effective_provider":policy.mcp_endpoint.as_ref().map(|_| &policy.provider),
            "receipt_mode":if policy.mcp_endpoint.is_some() { "attested" } else { "legacy" },
            "effective":effective,"effective_source":effective_source,
            "native_session_id":null,"pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false});
            if let Some(runtime_mode) = policy.runtime_mode {
                value["configured_runtime_mode"] = json!(runtime_mode);
                value["effective_runtime_mode"] = json!(runtime_mode);
            }
            value
        }
        Err(t3_mcp::LaunchError::BeforeLaunch(code)) => {
            con.execute(
                "DELETE FROM starts WHERE scope=?1 AND request_key=?2 AND fingerprint=?3",
                params![scope, request_key, fingerprint],
            )
            .map_err(|_| STORE_ERROR)?;
            return Ok(
                json!({"state":"dispatch_not_started","dispatch_confirmed":false,
                "diagnostic":code,"request_id":key,"caller_requested":caller.clone(),"configured":configured.clone(),"requested":requested.clone(),"effective":null,"effective_source":EFFECTIVE_SOURCE_UNOBSERVED,
                "pickup_confirmed":false,"completion_confirmed":false,"reply_confirmed":false,
                "recovery":"Resolve the T3 preflight issue and retry with the same request_id and inputs."}),
            );
        }
        Err(t3_mcp::LaunchError::Unconfirmed(code)) => {
            let mut unknown = unknown;
            unknown["diagnostic"] = json!(code);
            unknown
        }
    };
    let tx = con
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORE_ERROR)?;
    tx.execute(
        "UPDATE starts SET result=?3 WHERE scope=?1 AND request_key=?2",
        params![scope, request_key, result.to_string()],
    )
    .map_err(|_| STORE_ERROR)?;
    if policy.mcp_endpoint.is_some() {
        if let Some(run_id) = result["run_id"].as_str() {
            let evidence = serde_json::to_string(&RunEvidenceCheckpoint::seeded(run_id))
                .map_err(|_| STORE_ERROR)?;
            tx.execute(
                "INSERT OR IGNORE INTO start_evidence(scope,request_key,evidence,version) VALUES(?1,?2,?3,1)",
                params![scope, request_key, evidence],
            )
            .map_err(|_| STORE_ERROR)?;
        }
    }
    tx.commit().map_err(|_| STORE_ERROR)?;
    Ok(result)
}

struct OwnedCli {
    child: Child,
    #[cfg(unix)]
    group: u32,
}
impl Drop for OwnedCli {
    fn drop(&mut self) {
        // Only this CLI's group is owned, never the independently running T3 server/model.
        #[cfg(unix)]
        if let Ok(group) = i32::try_from(self.group) {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }
}

async fn launch_cli(binding: &Binding, policy: &Policy, text: &str) -> Result<Value, DispatchDiagnostic> {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(&policy.command);
    command
        .args([
            "thread",
            "start",
            "--json",
            "--title",
            "Everett owner request",
            "--provider",
            &policy.provider,
            "--model",
            &policy.model,
            &policy.project_id,
            "-",
        ])
        .current_dir(&binding.cwd)
        .env_clear()
        .env("HOME", &binding.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in ["PATH", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(unix)]
    command.as_std_mut().process_group(0);
    let child = command.spawn().map_err(|_| DispatchDiagnostic::CliUnavailable)?;
    #[cfg(unix)]
    let group = child.id().ok_or(DispatchDiagnostic::CliUnavailable)?;
    let mut owned = OwnedCli {
        child,
        #[cfg(unix)]
        group,
    };
    let mut stdin = owned.child.stdin.take().ok_or(DispatchDiagnostic::CliIoError)?;
    let stdout = owned.child.stdout.take().ok_or(DispatchDiagnostic::CliIoError)?;
    let operation = async {
        let send = async {
            stdin
                .write_all(text.as_bytes())
                .await
                .map_err(|_| DispatchDiagnostic::CliIoError)?;
            stdin.shutdown().await.map_err(|_| DispatchDiagnostic::CliIoError)?;
            drop(stdin);
            Ok::<(), DispatchDiagnostic>(())
        };
        let receive = async {
            let mut bytes = Vec::new();
            stdout
                .take((MAX_RESULT + 1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| DispatchDiagnostic::CliIoError)?;
            if bytes.len() > MAX_RESULT {
                return Err(DispatchDiagnostic::CliOutputTooLarge);
            }
            Ok(bytes)
        };
        let (_, bytes) = tokio::try_join!(send, receive)?;
        let status = owned.child.wait().await.map_err(|_| DispatchDiagnostic::CliIoError)?;
        if !status.success() {
            return Err(DispatchDiagnostic::CliExit);
        }
        let stdout = std::str::from_utf8(&bytes).map_err(|_| DispatchDiagnostic::InvalidReceipt)?;
        let receipt = t3_cli::parse_json_output(stdout).ok_or(DispatchDiagnostic::InvalidReceipt)?;
        t3_cli::validate_dispatch(
            &receipt,
            Dispatch::Start,
            false,
            status.code().unwrap_or(-1),
        )
        .map_err(|_| DispatchDiagnostic::InvalidReceipt)?;
        if receipt["projectId"] != policy.project_id
            || !receipt["threadId"].as_str().is_some_and(valid_receipt_id)
            || !receipt["runId"].as_str().is_some_and(valid_receipt_id)
        {
            return Err(DispatchDiagnostic::DestinationMismatchOrMissingRun);
        }
        Ok(receipt)
    };
    timeout(Duration::from_secs_f64(binding.timeout), operation)
        .await
        .map_err(|_| DispatchDiagnostic::CliTimeout)?
}
