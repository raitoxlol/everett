//! `everett mcp`: a stdio MCP server (JSON-RPC 2.0, newline-delimited).
//! Protocol output goes to stdout only; diagnostics go to ~/.everett/mcp.log.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::error::EverettError;
use crate::host::caller_identity;
use crate::send::refuse_self;
use crate::session::{now, Session};

pub const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
/// Largest encoded tool result the gateway forwards; bigger replies would be
/// dropped after delivery, so batch under it instead of consuming the inbox.
const MAX_TOOL_RESULT: usize = 240 * 1024;

const EVERYDAY_INSTRUCTIONS: &str =
    "Local tools work signed out. Cloudflare needs `everett account login`. \
     Preview with everett_route, hand off with everett_send(text), or reply with reply_to. \
     Check everett_status before resending. For advanced tools, add --all-tools to the server arguments.";

const INSTRUCTIONS: &str =
    "Local tools work signed out and offline. SSH peers use your SSH access. Cloudflare relay needs `everett account login`. \
     Use everett_ls for an overview and everett_route for a preview. Hand off with everett_send(text=...). \
     Set `to` for a user-named destination or reply with reply_to. Check everett_status before resending. \
     Use everett_learn to save facts, everett_core to manage shared context and everett_recall to search memory. \
     Update your card with everett_card and report progress with everett_event. \
     Use everett_skill(action=\"get\", name=...) for named skills or action=\"match\" with the task.";

pub(crate) const EXACT_DESTINATION_IDS: &str = "everettExactDestinationIds";
pub(crate) const RECIPIENT_BOUND_INBOX: &str = "everettVerifiedRecipientInbox";
pub(crate) const EXACT_INBOX_PICKUP: &str = "everettExactInboxPickup";
const HERMES_QUEUE_ONLY_INBOX: &str = "everettHermesQueueOnlyInbox";

fn hermes_queue_only_inbox(launch: Option<&str>) -> bool {
    launch == Some("hermes")
        && std::env::var("EVERETT_HERMES_QUEUE_ONLY_INBOX").as_deref() == Ok("1")
}

fn requires_hermes_installation(name: &str, args: &Map<String, Value>) -> bool {
    let action = args.get("action").and_then(Value::as_str);
    match name {
        "everett_inbox" | "everett_send" | "everett_broadcast" | "everett_sent" | "everett_status"
        | "everett_retry" | "everett_agent_send" | "everett_agent_status" | "everett_event"
        | "everett_subscribe" => true,
        "everett_control" => matches!(action, Some("start" | "send" | "wake")),
        "everett_agent_relay" => matches!(action, Some("expose" | "withdraw")),
        _ => false,
    }
}

fn s(desc: &str) -> Value {
    json!({"type": "string", "description": desc})
}

fn hours_prop() -> Value {
    json!({"type": "number", "description": "Look-back hours (default 72).", "minimum": 0})
}

// Discovery is not authorization. Existing callers can still invoke the original
// names, and the gateway keeps its own per-tool grants over the full catalog.
pub(crate) fn everyday_tools() -> &'static [Value] {
    static EVERYDAY: OnceLock<Vec<Value>> = OnceLock::new();
    EVERYDAY.get_or_init(|| {
        let tool = |name: &str| tools().iter().find(|t| t["name"] == name).expect("known MCP tool");
        let mut ls = tool("everett_ls").clone();
        ls["description"] = json!("List recent local sessions, or search titles, requests and cards with query. Copy the chosen search result's `to` into everett_send when present.");
        let search = &tool("everett_search")["inputSchema"]["properties"];
        let props = &mut ls["inputSchema"]["properties"];
        props["query"] = search["query"].clone();
        props["limit"] = search["limit"].clone();
        props["limit"].as_object_mut().unwrap().remove("default");
        props["limit"]["description"] = json!("Only with query. Defaults to 10.");

        let mut status = tool("everett_status").clone();
        status["description"] = json!("List recent local requests. Filter by to, or pass message_id alone to check pickup and read a reply.");
        status["inputSchema"].as_object_mut().unwrap().remove("required");
        status["inputSchema"]["properties"]["to"] = tool("everett_sent")["inputSchema"]["properties"]["to"].clone();

        vec![
            ls, tool("everett_route").clone(), tool("everett_send").clone(),
            tool("everett_inbox").clone(), status, tool("everett_whoami").clone(),
            tool("everett_learn").clone(), tool("everett_recall").clone(), tool("everett_skill").clone(),
        ]
    })
}

pub fn tools() -> &'static Vec<Value> {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        vec![
            json!({
                "name": "everett_ls",
                "description": "List recent local sessions (newest first) with cards for overview only; use everett_send to route tasks.",
                "inputSchema": {"type": "object", "properties": {
                    "hours": hours_prop(),
                    "all": {"type": "boolean", "description": "Include automation sessions (default false)."},
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Filter by harness."},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_route",
                "description": "Dry-run routing preview: returns SESSION, NEW, or ASK with confidence and router without sending.",
                "inputSchema": {"type": "object", "properties": {
                    "text": s("Request text to route."),
                    "router": {"type": "string", "enum": ["local", "jev"], "description": "Default: jev if set, else local."},
                    "hours": hours_prop(),
                }, "required": ["text"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_send",
                "description": "Route a request or send to `to`. A ping can resume an idle session, nudge a live session or queue locally with pinged=false. A nudge does not confirm pickup. Use reply_to for replies and spawn=true to allow NEW. Local and SSH sends need no account. Cloudflare sends and replies require `everett account login`.",
                "inputSchema": {"type": "object", "properties": {
                    "text": s("Self-contained request text."),
                    "to": s("Exact local:HARNESS/SESSION, ID prefix, T3 thread ID, title, card, project, id:AGENT/HARNESS/SESSION, or LOCAL@SCOPE."),
                    "idempotency_key": s("Stable key for remote sends or mode=inbox to an exact local session ID. Local retries reuse the same sender's receipt for seven days."),
                    "hours": hours_prop(),
                    "spawn": {"type": "boolean", "description": "Allow spawning NEW session.", "default": false},
                    "dir": s("Working directory for spawned session."),
                    "harness": {"type": "string", "enum": crate::harness::SPAWNABLE, "description": "Harness for spawned session."},
                    "timeout": {"type": "number", "description": "Reply wait seconds (default 300).", "minimum": 1, "maximum": 1800},
                    "mode": {"type": "string", "enum": crate::send::MODES, "description": "Default ping. Use mode=inbox for queue-only delivery and all remote sends."},
                    "wait": {"type": "number", "minimum": 0, "maximum": 1800, "description": "Local inbox reply wait in seconds (default 0)."},
                    "reply_to": s("Message ID to reply to."),
                }, "required": ["text"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_directory",
                "description": "Label exact destination IDs with kind, project, title, host, availability, and permitted actions.",
                "annotations": {"readOnlyHint": true, "openWorldHint": false},
                "inputSchema": {"type": "object", "properties": {
                    "ids": {"type": "array", "minItems": 1, "maxItems": 64, "items": {"type": "string", "maxLength": 128}, "description": "Exact destination IDs to label."},
                    "name": {"type": "string", "minLength": 1, "maxLength": 100, "description": "Exact case-insensitive name filter."},
                }, "required": ["ids"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_inbox",
                "description": "Read pending Everett messages for your session and mark delivered.",
                "inputSchema": {"type": "object", "properties": {
                    "peek": {"type": "boolean", "description": "Leave unread.", "default": false},
                    "message_id": s("Read only this message ID."),
                    "reply_to": s("Read only replies to this message ID."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_sent",
                "description": "List up to 50 recent local requests sent by your session, newest first.",
                "inputSchema": {"type": "object", "properties": {
                    "to": s("Filter by exact recipient session ID."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_status",
                "description": "Check pickup and recover retained reply for a sent local message_id without marking unread replies read.",
                "inputSchema": {"type": "object", "properties": {
                    "message_id": s("Sent request message_id."),
                }, "required": ["message_id"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_retry",
                "description": "Re-nudge the T3 thread for a queued local ping using its original message_id.",
                "inputSchema": {"type": "object", "properties": {
                    "message_id": s("Original T3 request message_id."),
                }, "required": ["message_id"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_event",
                "description": "Report session status (done, blocked, needs-input, info). blocked/needs-input notify the human and subscribers.",
                "inputSchema": {"type": "object", "properties": {
                    "kind": {"type": "string", "enum": crate::events::KINDS},
                    "message": {"type": "string", "description": "One-line status.", "maxLength": crate::events::MAX_TEXT},
                    "project": s("Project name (default: cwd project)."),
                }, "required": ["kind", "message"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_subscribe",
                "description": "Subscribe/unsubscribe to events from a session or project.",
                "inputSchema": {"type": "object", "properties": {
                    "target": s("Session ID/name, project, \"project:<name>\", or \"*\"."),
                    "unsubscribe": {"type": "boolean", "default": false},
                }, "required": ["target"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_learn",
                "description": "Store one fact (max 500 chars; secrets rejected) in shared core and Teresis memory.db. Optional ttl_seconds makes it temporary/search-only.",
                "inputSchema": {"type": "object", "properties": {
                    "fact": {"type": "string", "description": "Self-contained fact.", "maxLength": crate::core::MAX_LEARNING},
                    "project": s("Project name (default: cwd project)."),
                    "scope": {"type": "string", "enum": ["global", "project"]},
                    "key": {"type": "string", "maxLength": 100, "description": "Stable key for replaceable facts."},
                    "ttl_seconds": {"type":"integer", "minimum":1, "maximum":crate::core::MAX_TTL_SECONDS, "description":"Optional TTL in seconds (search-only)."},
                }, "required": ["fact"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_recall",
                "description": "Search durable memory in Teresis memory.db (project + global by default) with stem and typo-tolerant matching.",
                "annotations": {"readOnlyHint":false, "destructiveHint":false, "openWorldHint":false},
                "inputSchema": {"type": "object", "properties": {
                    "query": {"type": "string", "maxLength": crate::core::MAX_LEARNING},
                    "project": s("Project name (default: cwd project)."),
                    "scope": {"type": "string", "enum": ["global", "project"]},
                    "limit": {"type":"integer", "minimum":1, "maximum":50, "default":5},
                    "explain": {"type": "boolean", "default": false},
                }, "required": ["query"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_core",
                "description": "Read (default), BM25 search, forget, or correct facts in shared core and pending learnings.",
                "annotations": {"readOnlyHint":false, "destructiveHint":true, "openWorldHint":false},
                "inputSchema": {"type": "object", "properties": {
                    "project": s("Project name (default: cwd project)."),
                    "action": {"type":"string", "enum":["read", "search", "forget", "correct"], "default":"read"},
                    "query": {"type":"string", "description":"Literal search words (action=search).", "maxLength":crate::core::MAX_LEARNING},
                    "limit": {"type":"integer", "description":"Max search results (default 5).", "minimum":1, "maximum":20},
                    "fact": {"type":"string", "description":"Existing fact without bullet (forget/correct)."},
                    "replacement": {"type":"string", "description":"Replacement fact (action=correct).", "maxLength":crate::core::MAX_LEARNING},
                    "scope": {"type":"string", "enum":["global", "project"]},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_card",
                "description": "Write your session card (What/State/Next, <=50 words total) for routing.",
                "inputSchema": {"type": "object", "properties": {
                    "what": s("Session topic."),
                    "state": s("Current state."),
                    "next": s("Next step."),
                }, "required": ["what", "state", "next"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_skill",
                "description": "Skill hub over installed SKILL.md playbooks. Prefer action=match(task) over list; use action=get(name) for named skills; action=list(query) browses.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["match", "get", "list"], "default": "list"},
                    "task": s("Task description (action=match)."),
                    "query": s("Filter (action=list)."),
                    "name": s("Skill name (action=get)."),
                    "source": s("Optional source: claude, codex, agents, devin, hermes, claude-plugins, devin-plugins, project, extra."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_whoami",
                "description": "Show host-bound caller session ID, harness, detection source, and account state (signed_out, verified, or unverified).",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            }),
            json!({
                "name": "everett_control",
                "description": "Owner-local control: capabilities, start (T3/headless), send, wake (T3 nudge), read (transcript). Remote callers refused.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": crate::control::Action::names()},
                    "session": s("Session ID or unique prefix."),
                    "thread": s("T3 thread ID."),
                    "text": {"type": "string", "maxLength": 65536, "description": "Message for start/send/wake."},
                    "harness": {"type": "string", "enum": crate::capability::ControlHarness::names()},
                    "project": s("T3 project ID or path."),
                    "cwd": s("Working directory (headless start)."),
                    "title": s("T3 thread title."),
                    "provider": s("Provider selection; unsupported for every harness: harness may substitute or clamp it."),
                    "model": s("Model selection; unsupported for every harness: harness may substitute or clamp it."),
                    "effort": {"type": "string", "description": "Effort selection; unsupported for every harness: harness may substitute or clamp it."},
                    "worktree": s("T3 worktree base ref."),
                    "branch": s("T3 worktree branch name."),
                    "wait": {"type": "boolean", "description": "Wait for reply (T3 start/send)."},
                    "messages": {"type": "integer", "minimum": 1, "maximum": 50, "description": "Latest messages to read (default 10)."},
                    "timeout": {"type": "number", "exclusiveMinimum": 0, "maximum": 1800, "description": "Timeout seconds (default 30, or 600 if waiting)."}
                }, "required": ["action"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_agent_relay",
                "description": "Cloudflare relay control: authors, expose/withdraw card, directory/devices, diagnose, identity, register, pair/unpair, credentials, memberships, and revocations. Needs `everett account login`, except local diagnose and unpair.",
                "inputSchema": {"type":"object","properties":{
                    "action":{"type":"string","enum":["diagnose","identity","register","directory","devices","authors","expose","withdraw","names","pair","unpair","credentials","memberships","revoke-membership","revoke-agent","revoke-credential"]},
                    "id":s("Agent ID, provider subject (revoke-membership), or alias (unpair)."),
                    "name":s("Optional relay alias for pair."),
                    "fingerprint":s("64-hex fingerprint confirmed out of band.")
                },"required":["action"],"additionalProperties":false}
            }),
            json!({
                "name":"everett_agent_send",
                "description":"Legacy queue-only encrypted Cloudflare relay send (does not wake). Needs `everett account login`. Prefer everett_send.",
                "inputSchema":{"type":"object","properties":{
                    "agent":s("Pinned relay alias or agent ID."),"session":s("Exact recipient session ID."),
                    "harness":s("Recipient harness."),"text":{"type":"string","maxLength":65536},
                    "idempotency_key":s("Required stable unique key."),
                },"required":["agent","session","harness","text","idempotency_key"],"additionalProperties":false}
            }),
            json!({
                "name":"everett_agent_status",
                "description":"Sender-only relay status (unconfirmed, expired, queued, delivered, claimed, replied) and local posted flag. Needs `everett account login`.",
                "inputSchema":{"type":"object","properties":{"message_id":s("Outgoing message ID.")},"required":["message_id"],"additionalProperties":false}
            }),
            json!({
                "name": "everett_search",
                "description": "Search recent sessions by titles, requests, cards, and cwds across harnesses.",
                "annotations": {"readOnlyHint": true, "openWorldHint": false},
                "inputSchema": {"type": "object", "properties": {
                    "query": {"type": "string", "description": "Search terms.", "maxLength": 500},
                    "hours": hours_prop(),
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Filter by harness."},
                    "all": {"type": "boolean", "description": "Include automation sessions (default false)."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
                }, "required": ["query"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_peers",
                "description": "List paired SSH/relay peers (action=list) or one SSH peer's recent sessions (action=sessions).",
                "annotations": {"readOnlyHint": true, "openWorldHint": true},
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["list", "sessions"], "default": "list"},
                    "peer": s("Peer name (action=sessions)."),
                    "hours": hours_prop(),
                    "all": {"type": "boolean", "description": "Include automation sessions."},
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Filter by harness."},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_broadcast",
                "description": "Send one request to up to 16 explicit targets sequentially through everett_send; one failure does not stop the rest and does not roll back earlier deliveries.",
                "inputSchema": {"type": "object", "properties": {
                    "text": {"type": "string", "description": "Request text sent to each target.", "maxLength": 65536},
                    "targets": {"type": "array", "minItems": 1, "maxItems": 16, "items": {"type": "string", "maxLength": 256}, "description": "Target values accepted by everett_send `to`."},
                    "mode": {"type": "string", "enum": crate::send::MODES, "description": "Delivery mode (default ping)."},
                    "timeout": {"type": "number", "minimum": 1, "maximum": 1800, "description": "Per-target wait seconds (default 300)."},
                    "wait": {"type": "number", "minimum": 0, "maximum": 1800, "description": "Inbox mode wait seconds (default 0)."},
                    "hours": hours_prop(),
                }, "required": ["text", "targets"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_tasks",
                "description": "Shared project task board (<project>/.everett/tasks.json): list (default), add, claim, done, remove.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "claim", "done", "remove"], "default": "list"},
                    "id": s("Task ID (claim/done/remove)."),
                    "title": s("Task text (add)."),
                }, "additionalProperties": false},
            }),
        ]
    })
}

pub(crate) enum ToolFailure {
    Tool(EverettError),
    Ping(crate::send::PingFailure),
    Params(String),
}

impl From<EverettError> for ToolFailure {
    fn from(e: EverettError) -> Self {
        ToolFailure::Tool(e)
    }
}

impl ToolFailure {
    pub(crate) fn message(&self) -> String {
        match self {
            ToolFailure::Tool(error) => error.message.clone(),
            ToolFailure::Ping(failure) => failure.error.message.clone(),
            ToolFailure::Params(message) => message.clone(),
        }
    }
}


fn log(event: &str, fields: Map<String, Value>) {
    let mut doc = Map::new();
    doc.insert(
        "ts".into(),
        json!(crate::timefmt::strftime_local("%Y-%m-%dT%H:%M:%S", now())),
    );
    doc.insert("event".into(), json!(event));
    for (k, v) in fields {
        let v = match v.as_str() {
            Some(s) if s.chars().count() > 200 => {
                json!(format!("{}…", s.chars().take(200).collect::<String>()))
            }
            _ => v,
        };
        doc.insert(k, v);
    }
    let path = crate::session::home().join(".everett").join("mcp.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all((serde_json::to_string(&doc).unwrap_or_default() + "\n").as_bytes());
    }
}


pub(crate) fn session_brief(s: &Session) -> Map<String, Value> {
    let mut b = Map::new();
    b.insert("id".into(), json!(s.id));
    b.insert("harness".into(), json!(s.harness));
    b.insert("cwd".into(), json!(s.cwd));
    b.insert("running".into(), json!(s.running));
    b.insert(
        "minutes_ago".into(),
        json!(((now() - s.last_active).max(0.0) / 60.0) as i64),
    );
    b.insert("card".into(), json!(s.card));
    b.insert(
        "card_source".into(),
        s.card_source
            .clone()
            .map(|v| json!(v))
            .unwrap_or(Value::Null),
    );
    b.insert("title".into(), json!(s.title));
    b.insert(
        "first_request".into(),
        json!(s.first_user.chars().take(160).collect::<String>()),
    );
    b.insert(
        "last_request".into(),
        json!(s.last_user.chars().take(160).collect::<String>()),
    );
    if !s.profile.is_empty() {
        b.insert("profile".into(), json!(s.profile));
    }
    if !s.source.is_empty() {
        b.insert("source".into(), json!(s.source));
    }
    if !s.state.is_empty() {
        b.insert("state".into(), json!(s.state));
        b.insert("state_kind".into(), json!(s.state_kind));
    }
    b
}

fn string_arg(args: &Map<String, Value>, key: &str, required: bool) -> std::result::Result<String, String> {
    match args.get(key) {
        None | Some(Value::Null) if required => Err(format!("\"{}\" is required", key)),
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(v)) if required && v.trim().is_empty() => Err(format!("\"{}\" must not be empty", key)),
        Some(Value::String(v)) => Ok(v.clone()),
        _ => Err(format!("\"{}\" must be a string", key)),
    }
}

fn str_arg(
    args: &Map<String, Value>,
    key: &str,
    required: bool,
) -> std::result::Result<String, ToolFailure> {
    string_arg(args, key, required).map_err(ToolFailure::Params)
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> std::result::Result<bool, ToolFailure> {
    args.get(key).map_or(Some(false), Value::as_bool)
        .ok_or_else(|| ToolFailure::Params(format!("\"{key}\" must be a boolean")))
}

fn hours_arg(args: &Map<String, Value>) -> std::result::Result<f64, ToolFailure> {
    match args.get("hours") {
        None | Some(Value::Null) => Ok(crate::registry::DEFAULT_HOURS),
        Some(value) => value.as_f64().filter(|h| h.is_finite() && *h >= 0.0)
            .ok_or_else(|| ToolFailure::Params("\"hours\" must be a finite non-negative number".into())),
    }
}

fn err2(code: i32, msg: impl Into<String>) -> ToolFailure {
    ToolFailure::Tool(EverettError::new(code, msg.into()))
}

/// A stdio MCP request is model-controlled. When the host identifies its
/// harness session, that binding is authoritative for safety and lineage.
/// Model-supplied arguments cannot establish a missing host binding.
fn call_identity(params: &Map<String, Value>, launch: Option<&str>) -> Map<String, Value> {
    let launch = launch.filter(|h| !h.is_empty());
    let identity = match launch {
        Some(h) => crate::host::caller_identity_for(h),
        None => caller_identity(),
    };
    if identity
        .get("session_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
    {
        return identity;
    }
    if launch.is_none_or(|h| h == "codex") {
        if let Some(thread_id) = params
            .get("_meta")
            .and_then(Value::as_object)
            .and_then(|meta| meta.get("threadId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let mut identity = Map::new();
            identity.insert("session_id".into(), json!(thread_id));
            identity.insert("harness".into(), json!("codex"));
            identity.insert("source".into(), json!("request _meta.threadId"));
            return identity;
        }
    }
    match crate::host::identify(launch) {
        Ok(Some(found)) => found,
        Ok(None) => identity,
        Err(reason) => {
            let mut identity = identity;
            identity.insert("harness".into(), json!(launch.unwrap_or("")));
            identity.insert("unbound".into(), json!(reason));
            identity
        }
    }
}

/// Why this caller has no session, and how to fix it, in one readable sentence.
fn unbound_message(identity: &Map<String, Value>) -> String {
    let harness = identity.get("harness").and_then(Value::as_str).unwrap_or("");
    let reason = identity
        .get("unbound")
        .and_then(Value::as_str)
        .map(|r| format!(" ({})", r))
        .unwrap_or_default();
    format!(
        "Cannot tell which session you are{}. {}",
        reason,
        crate::host::setup_hint(harness)
    )
}

fn caller_session(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<(String, bool), ToolFailure> {
    let requested = str_arg(args, "session_id", false)?;
    let bound = identity
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !bound.is_empty() {
        if !requested.is_empty() && requested != bound {
            return Err(ToolFailure::Tool(EverettError::new(
                2,
                "\"session_id\" conflicts with the host-detected caller session; omit it, Everett binds the caller itself.",
            )));
        }
        return Ok((bound, true));
    }
    if !requested.is_empty() {
        return Err(ToolFailure::Tool(EverettError::new(
            2,
            format!("\"session_id\" cannot establish identity. {}", unbound_message(identity)),
        )));
    }
    Ok((String::new(), false))
}

fn tool_ls(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let hours = hours_arg(args)?;
    let harness = str_arg(args, "harness", false)?;
    let include_auto = args.get("all").and_then(Value::as_bool).unwrap_or(false);
    let sessions = crate::registry::scan(hours, include_auto, Some(crate::registry::CAP), &harness);
    let me = identity
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let list: Vec<Value> = sessions
        .iter()
        .map(|s| {
            let mut b = session_brief(s);
            if let Some(thread) = &s.t3_thread_id {
                b.insert("t3_thread_id".into(), json!(thread));
            }
            if !me.is_empty() && s.id == me {
                b.insert("you".into(), json!(true));
            }
            Value::Object(b)
        })
        .collect();
    let mut out = Map::new();
    out.insert("sessions".into(), json!(list));
    Ok(out)
}

fn tool_route(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let text = str_arg(args, "text", true)?;
    let router = str_arg(args, "router", false)?;
    let (caller, _) = caller_session(args, identity)?;
    let sessions = crate::registry::scan(hours_arg(args)?, false, Some(crate::registry::CAP), "");
    let crate::route::RouteSelection { response: r, session } = crate::route::route_selection(
        &text,
        &sessions,
        (!router.is_empty()).then_some(router.as_str()),
        (!caller.is_empty()).then_some(caller.as_str()),
    )?;
    let mut out = Map::new();
    for k in [
        "decision",
        "confidence",
        "router",
        "suggested",
        "candidates",
        "command",
        "fallback_from",
        "warning",
    ] {
        if let Some(v) = r.get(k) {
            if !v.is_null() {
                out.insert(k.to_string(), v.clone());
            }
        }
    }
    if let Some(session) = session {
        out.insert("session".into(), Value::Object(session_brief(&session)));
    }
    Ok(out)
}

enum ControlPreflightError {
    Tool(EverettError),
    Params(String),
}

fn control_str_arg(args: &Map<String, Value>, key: &str, required: bool) -> std::result::Result<String, ControlPreflightError> {
    string_arg(args, key, required).map_err(ControlPreflightError::Params)
}

fn control_error(
    code: crate::capability::ControlCode,
    harness: &str,
    op: crate::capability::Op,
    message: impl Into<String>,
    accepted: Vec<String>,
) -> ControlPreflightError {
    ControlPreflightError::Tool(crate::capability::ControlError::new(code, harness, op, message, accepted).everett())
}

fn selection_string(args: &Map<String, Value>, key: &str) -> std::result::Result<Option<String>, ControlPreflightError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(ControlPreflightError::Params(format!("\"{key}\" must be a string"))),
    }
}

fn parse_selection(
    args: &Map<String, Value>,
    harness: &str,
) -> std::result::Result<crate::capability::Selection, ControlPreflightError> {
    let provider = selection_string(args, "provider")?;
    let model = selection_string(args, "model")?;
    let effort = match selection_string(args, "effort")? {
        Some(raw) => Some(crate::capability::Effort::parse(&raw).ok_or_else(|| {
            control_error(
                crate::capability::ControlCode::InvalidRequest,
                harness,
                crate::capability::Op::Create,
                format!("unknown effort {raw:?}"),
                crate::capability::Effort::names(crate::capability::Effort::ALL),
            )
        })?),
        None => None,
    };
    Ok(crate::capability::Selection { provider, model, effort })
}

fn control_intent(args: &Map<String, Value>) -> std::result::Result<crate::control::Intent, ControlPreflightError> {
    use crate::control::{Action, Intent};
    let action = control_str_arg(args, "action", true)?;
    let Some(action) = Action::parse(&action) else {
        return Err(ControlPreflightError::Params(format!("unknown action {action:?}")));
    };
    let harness = control_str_arg(args, "harness", false)?;
    let selected = ["provider", "model", "effort"].iter().any(|key| args.get(*key).is_some_and(|value| !value.is_null()));
    let selection = if action == Action::Start {
        let schema_harness = if harness.is_empty() { "unknown" } else { &harness };
        parse_selection(args, schema_harness)?
    } else {
        crate::capability::Selection {
            provider: args.get("provider").and_then(Value::as_str).map(str::to_string),
            model: args.get("model").and_then(Value::as_str).map(str::to_string),
            effort: args.get("effort").and_then(Value::as_str).and_then(crate::capability::Effort::parse),
        }
    };
    let wait = match args.get("wait") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(ControlPreflightError::Params("\"wait\" must be a boolean".into())),
    };
    let timeout = match args.get("timeout") {
        None | Some(Value::Null) => None,
        Some(v) if !v.is_boolean() && v.as_f64().is_some() => v.as_f64(),
        _ => return Err(ControlPreflightError::Params("\"timeout\" must be a number".into())),
    };
    let mut intent = Intent::new(action);
    intent.session = control_str_arg(args, "session", false)?;
    intent.thread = control_str_arg(args, "thread", false)?;
    intent.text = control_str_arg(args, "text", false)?;
    intent.harness = harness;
    intent.project = control_str_arg(args, "project", false)?;
    intent.cwd = control_str_arg(args, "cwd", false)?;
    intent.title = control_str_arg(args, "title", false)?;
    intent.worktree = control_str_arg(args, "worktree", false)?;
    intent.branch = control_str_arg(args, "branch", false)?;
    intent.selection = selection;
    intent.selection_present = selected;
    intent.wait = wait;
    intent.timeout = timeout;
    intent.messages = args.get("messages").and_then(Value::as_u64).unwrap_or(10) as usize;
    Ok(intent)
}

fn control_pipeline<'a>(
    args: &Map<String, Value>,
    identity: &'a Map<String, Value>,
) -> std::result::Result<crate::control::Authorized<'a>, ControlPreflightError> {
    let intent = control_intent(args)?;
    let action = intent.action();
    let legacy_params = |error: EverettError| {
        if action == crate::control::Action::Send
            && (error.message == "send needs session or thread" || error.message == "\"text\" must not be empty")
        {
            ControlPreflightError::Params(error.message)
        } else {
            ControlPreflightError::Tool(error)
        }
    };
    let binding = if identity.get("session_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
        { crate::control::CallerBinding::HostBound } else { crate::control::CallerBinding::Unbound };
    let authorized = intent
        .resolve(identity)
        .and_then(|resolved| resolved.authorize(binding))
        .map_err(legacy_params)?;
    Ok(authorized)
}

fn tool_control(auth: &crate::control::Authorized<'_>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    crate::control::execute(auth)
        .map(crate::control::as_map)
        .map_err(ToolFailure::Tool)
}

pub(crate) fn tool_send(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    exact_ids: bool,
    queue_only_inbox: bool,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    use crate::send::{send_for_recipient, send_inbox_with_options, spawn_for_recipient, InboxOptions};
    let text = str_arg(args, "text", true)?;
    let to = str_arg(args, "to", false)?;
    let hours = hours_arg(args)?;
    let spawn_ok = bool_arg(args, "spawn")?;
    let timeout = args.get("timeout").map_or(Some(300.0), Value::as_f64)
        .filter(|t| *t > 0.0)
        .ok_or_else(|| ToolFailure::Params("\"timeout\" must be a positive number".into()))?;
    // The stdio server answers one request at a time; an unbounded wait would
    // stall every later call, so cap at the same bound everett_control uses.
    let timeout = timeout.min(crate::control::MAX_WAIT);
    let (caller, caller_bound) = caller_session(args, identity)?;
    let caller_harness = identity.get("harness").and_then(Value::as_str);
    let mode = str_arg(args, "mode", false)?;
    let mode = if mode.is_empty() {
        "ping".to_string()
    } else {
        mode
    };
    if !crate::send::MODES.contains(&mode.as_str()) {
        return Err(ToolFailure::Params(format!(
            "\"mode\" must be one of {}",
            crate::send::MODES.join(", ")
        )));
    }
    if !caller_bound && (spawn_ok || mode == "resume") {
        return Err(err2(
            2,
            "Caller identity is not host-detected; spawn and resume are unavailable.",
        ));
    }
    let wait = args.get("wait").map_or(Some(0.0), Value::as_f64)
        .filter(|w| *w >= 0.0)
        .ok_or_else(|| ToolFailure::Params("\"wait\" must be a non-negative number".into()))?
        .min(crate::control::MAX_WAIT);
    let reply_to = str_arg(args, "reply_to", false)?;
    if exact_ids && (spawn_ok || mode != "inbox" || (to.is_empty() && reply_to.is_empty())) {
        return Err(err2(
            2,
            "Gateway delivery requires inbox mode and an explicit exact destination or reply.",
        ));
    }
    if !reply_to.is_empty() {
        if args.get("idempotency_key").is_some_and(|key| !key.is_null()) {
            return Err(err2(2, "Replies do not support idempotency_key."));
        }
        if !caller_bound {
            return Err(err2(
                2,
                "Cannot authenticate the calling session for delivery; use a host-bound MCP session.",
            ));
        }
        let result = crate::send::reply_checked(&reply_to, &text, Some(&caller), caller_harness, || {
            crate::account::require(crate::account::CloudflareAction::Reply)
        })?;
        let mut out = Map::new();
        out.insert("delivered".into(), json!(false));
        out.insert("queued".into(), json!(true));
        out.insert("wake".into(), json!(false));
        for (k, v) in result {
            out.insert(k, v);
        }
        return Ok(out);
    }
    let idempotency_key = str_arg(args, "idempotency_key", false)?;
    if crate::peer::target(&to).is_ok() || crate::relay::inbox_address(&to) {
        if !caller_bound {
            return Err(err2(
                2,
                "Cannot authenticate the calling session for relay forwarding; use a host-bound MCP session.",
            ));
        }
        if exact_ids {
            return Err(err2(2, "Gateway remote destinations are not allowed; use an authorized exact local session id."));
        }
        crate::send::validate_remote_send(&mode, spawn_ok, wait)?;
        crate::account::require_if_relay_destination(&to, crate::account::CloudflareAction::Send)?;
        let value = crate::peer::send_as(
            &to,
            &text,
            if idempotency_key.is_empty() {
                None
            } else {
                Some(&idempotency_key)
            },
            Some(&caller),
            caller_harness,
        )
        .map_err(ToolFailure::Tool)?;
        let mut out = value
            .as_object()
            .cloned()
            .ok_or_else(|| err2(6, "invalid remote send result"))?;
        out.insert("decision".into(), json!("SESSION"));
        out.insert("router".into(), json!("direct-remote"));
        out.insert("mode".into(), json!("inbox"));
        out.insert("delivered".into(), json!(false));
        out.insert("queued".into(), json!(true));
        out.insert("wake".into(), json!(false));
        return Ok(out);
    }
    if args.get("idempotency_key").is_some_and(|key| !key.is_null())
        && (idempotency_key.is_empty() || mode != "inbox" || to.is_empty() || exact_ids)
    {
        return Err(err2(2, "Use a non-empty idempotency_key with mode=inbox and an exact local session ID outside the gateway."));
    }
    let caller = if caller.is_empty() {
        None
    } else {
        Some(caller.as_str())
    };
    let caller_recipient = crate::inbox::Recipient::caller(identity);
    crate::send::guard_delivery_for(&mode, spawn_ok, caller_recipient).map_err(ToolFailure::Tool)?;
    let env = crate::send::hop_env_for_recipient(caller_recipient).map_err(ToolFailure::Tool)?;
    let mut decision = Map::new();
    let session;
    if !to.is_empty() {
        if spawn_ok {
            return Err(ToolFailure::Params(
                "\"to\" and \"spawn\" are exclusive".to_string(),
            ));
        }
        let found = if exact_ids {
            let sessions = crate::registry::scan(hours, true, None, "");
            let mut matches = sessions
                .iter()
                .filter(|s| s.id == to || s.t3_thread_id.as_deref() == Some(to.as_str()));
            match (matches.next(), matches.next()) {
                (Some(s), None) => Ok(s.clone()),
                (None, None) => {
                    if let Some((harness, target, _)) = crate::directory::t3_thread(&to).filter(|_| caller_bound) {
                        return crate::send::queue_conversation_inbox(
                            crate::inbox::Recipient::new(&target, &harness),
                            &text,
                            caller.unwrap_or(""),
                            caller_harness.unwrap_or(""),
                        )
                        .map(|mut out| {
                            out.extend([
                                ("resolved_from".into(), json!(to)),
                                ("resolved_to".into(), json!(target)),
                                ("decision".into(), json!("SESSION")),
                                ("router".into(), json!("direct")),
                                ("note".into(), json!("Queued in the T3 thread's provider session inbox; it is outside the session scan, so pickup happens when that session next reads its inbox. Read replies with everett_inbox.")),
                            ]);
                            out
                        })
                        .map_err(ToolFailure::Tool);
                    }
                    Err(crate::error::EverettError::new(2, "Gateway destination must match one exact session or T3 thread id."))
                }
                _ => Err(crate::error::EverettError::new(2, "Gateway destination must match one exact session or T3 thread id.")),
            }
        } else {
            crate::control::resolve_session(&to, hours)
        }.map_err(|e| {
            err2(2, if exact_ids {
                format!("{} Call everett_directory for the authorized destination IDs and their session, T3 thread or conversation labels.", e.message)
            } else {
                format!("{} In MCP, use everett_ls with a larger hours window (e.g. 168), then pass its exact session id and the same hours to everett_send.", e.message)
            })
        })?;
        session = found;
        if !idempotency_key.is_empty() {
            crate::send::validate_retry_target(&session, &to, &idempotency_key)?;
        }
        if session.id != to {
            decision.insert("resolved_from".into(), json!(to));
            decision.insert("resolved_to".into(), json!(session.id.clone()));
        }
        decision.insert("decision".into(), json!("SESSION"));
        decision.insert("router".into(), json!("direct"));
        decision.insert("confidence".into(), json!(1.0));
    } else {
        let sessions = crate::registry::scan(hours, false, Some(crate::registry::CAP), "");
        let crate::route::RouteSelection { response: r, session: selected } =
            crate::route::route_selection(&text, &sessions, None, caller).map_err(ToolFailure::Tool)?;
        decision.insert(
            "decision".into(),
            r.get("decision").cloned().unwrap_or(Value::Null),
        );
        decision.insert(
            "confidence".into(),
            r.get("confidence").cloned().unwrap_or(Value::Null),
        );
        decision.insert(
            "router".into(),
            r.get("router").cloned().unwrap_or(Value::Null),
        );
        for key in ["fallback_from", "warning"] {
            if let Some(v) = r.get(key) {
                decision.insert(key.into(), v.clone());
            }
        }
        if r.get("decision").and_then(|v| v.as_str()) == Some("NEW") {
            if !spawn_ok
                || r.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0)
                    < crate::route::MIN_CONFIDENCE
            {
                let mut out = decision.clone();
                out.insert("delivered".into(), json!(false));
                out.insert(
                    "note".into(),
                    json!("No existing session fits. Nothing was sent; call again with spawn=true to start one."),
                );
                return Ok(out);
            }
            let harness = str_arg(args, "harness", false)?;
            let harness = if harness.is_empty() { crate::route::default_harness() } else { harness };
            let cwd = match args.get("dir").and_then(|v| v.as_str()) {
                Some(d) => crate::paths::realpath(&crate::paths::expanduser(d))
                    .to_string_lossy()
                    .to_string(),
                None => {
                    let bd = crate::route::best_dir(&text, &sessions);
                    if !bd.is_empty() {
                        bd
                    } else {
                        std::env::current_dir()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_default()
                    }
                }
            };
            let result = spawn_for_recipient(&harness, &text, &cwd, timeout, Some(&env), caller_recipient)
                .map_err(ToolFailure::Tool)?;
            let mut out = decision.clone();
            crate::send::record_exit(&mut out, &result.reply);
            out.insert("spawned".into(), json!(true));
            out.insert("harness".into(), json!(harness));
            out.insert("cwd".into(), json!(cwd));
            out.insert("session_id".into(), json!(result.session_id));
            out.insert("reply".into(), json!(result.reply));
            return Ok(out);
        }
        let Some(selected) = selected else {
            let mut out = decision.clone();
            out.insert("delivered".into(), json!(false));
            out.insert(
                "suggested".into(),
                r.get("suggested").cloned().unwrap_or(Value::Null),
            );
            out.insert(
                "candidates".into(),
                r.get("candidates").cloned().unwrap_or(json!([])),
            );
            out.insert(
                "note".into(),
                json!("Ambiguous. Nothing was sent; pass `to` with the session you mean."),
            );
            return Ok(out);
        };
        session = selected;
    }
    refuse_self(&session, caller).map_err(ToolFailure::Tool)?;
    let delivery = crate::send::plan_send(&session, &mode, caller_recipient, &text, timeout)?;
    if !caller_bound {
        return Err(err2(
            2,
            "Cannot authenticate the calling session for delivery; use a host-bound MCP session.",
        ));
    }
    if matches!(delivery, crate::send::Delivery::Ping { .. }) {
        let mut out = decision;
        let outcome = crate::send::ping_execute(&session, &text, timeout, caller, caller_harness, &delivery, None)
            .map_err(ToolFailure::Ping)?;
        out.extend(outcome.receipt);
        out.insert("session".into(), Value::Object(session_brief(&session)));
        return Ok(out);
    }
    if matches!(delivery, crate::send::Delivery::Inbox) {
        // An external agent registered on another device is reached through its
        // peer transport. Gateway delivery refuses it below.
        let device = crate::adapters::external::is_external(&session.harness)
            .then(|| crate::adapters::external::device_target(&session.id))
            .flatten();
        if let Some(device) = device.filter(|_| !exact_ids) {
            crate::send::validate_remote_send(&mode, spawn_ok, wait)?;
            crate::account::require_if_relay_destination(&device, crate::account::CloudflareAction::Send)?;
        }
        let result = send_inbox_with_options(
            &session,
            &text,
            caller,
            caller_harness,
            InboxOptions {
                wait: if exact_ids { 0.0 } else { wait },
                poll: 1.0,
                key: (!exact_ids && !idempotency_key.is_empty()).then_some(idempotency_key.as_str()),
                t3_binding: None,
                local_only: exact_ids || mode == "ping" || spawn_ok,
                dispatch_local_webhook: !(queue_only_inbox && mode == "inbox"),
                // Explicit inbox sends never wake; a ping that fell back may be woken later.
                ping_wake: mode == "ping",
            },
        )
        .map_err(ToolFailure::Tool)?;
        let note = if result.get("replayed").and_then(Value::as_bool) == Some(true) {
            "Retry matched the original message. Nothing was sent again. Check delivered for pickup and everett_status for replies.".to_string()
        } else if let Some(note) = result.get("pickup_note").and_then(Value::as_str) {
            note.to_owned()
        } else if result.get("delivered").and_then(Value::as_bool) == Some(true) {
            "Inbox pickup was observed. No ping or wake was sent. Read replies with everett_inbox."
                .to_string()
        } else if crate::adapters::external::is_external(&session.harness) {
            match result.get("webhook").and_then(|value| value.get("state")).and_then(Value::as_str) {
                Some("accepted") => "Queued for the external agent. The owner webhook returned HTTP 200, so a routine run was accepted. That is not inbox consumption. Read replies with everett_inbox.".to_string(),
                Some(_) => "Queued for the external agent to poll through MCP. The owner webhook did not accept a routine run. No provider wake-up or consumption is confirmed. Read replies with everett_inbox.".to_string(),
                None => "Queued for the external agent to poll through MCP. No provider wake-up or consumption is confirmed. Read replies with everett_inbox.".to_string(),
            }
        } else {
            "Explicit inbox send. Hooks or everett_inbox must pick it up; no ping or wake was sent. \
             The delivered field reports observed inbox pickup. Read replies with everett_inbox."
                .to_string()
        };
        let mut out = decision;
        out.insert("session".into(), Value::Object(session_brief(&session)));
        out.extend(result);
        out.insert("note".into(), json!(note));
        if mode == "ping" {
            crate::send::mark_ping_fallback(&mut out, &session);
        }
        return Ok(out);
    }
    let result = send_for_recipient(
        &session,
        &text,
        timeout,
        crate::send::IDLE_WAIT,
        Some(&env),
        caller_recipient,
    )
    .map_err(ToolFailure::Tool)?;
    let mut out = decision;
    crate::send::record_exit(&mut out, &result.reply);
    out.insert("session".into(), Value::Object(session_brief(&session)));
    out.insert("reply".into(), json!(result.reply));
    Ok(out)
}

fn tool_learn(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let fact = str_arg(args, "fact", true)?;
    let project = str_arg(args, "project", false)?;
    let scope = str_arg(args, "scope", false)?;
    let ttl_seconds = match args.get("ttl_seconds") {
        None => None,
        Some(value) => Some(value.as_u64().filter(|ttl| (1..=crate::core::MAX_TTL_SECONDS).contains(ttl))
            .ok_or_else(|| ToolFailure::Params("ttl_seconds must be an integer between 1 and 31536000".into()))?),
    };
    let key = str_arg(args, "key", false)?;
    let entry = crate::core::learn_keyed(
        &fact,
        if project.is_empty() {
            None
        } else {
            Some(&project)
        },
        if scope.is_empty() { None } else { Some(&scope) },
        None,
        ttl_seconds,
        if key.is_empty() { None } else { Some(&key) },
    )
    .map_err(ToolFailure::Tool)?;
    let mut out = Map::new();
    out.insert("learned".into(), json!(true));
    out.insert("stored".into(), json!(true));
    out.insert("pending".into(), json!(ttl_seconds.is_none()));
    out.insert("expires_at".into(), entry.get("expires_at").cloned().unwrap_or(Value::Null));
    out.insert("id".into(), entry.get("id").cloned().unwrap_or(Value::Null));
    out.insert(
        "scope".into(),
        entry.get("scope").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "project".into(),
        entry.get("project").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "note".into(),
        json!(if ttl_seconds.is_some() { "Stored for local search until expires_at; excluded from merge and injected core." }
            else { "Stored for search and queued in the inbox; the next `everett memory trunk merge` updates the shared core." }),
    );
    out.insert(
        "memory".into(),
        entry.get("memory").cloned().unwrap_or(Value::Null),
    );
    Ok(out)
}

fn tool_recall(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let query = str_arg(args, "query", true)?;
    let project = str_arg(args, "project", false)?;
    let scope = str_arg(args, "scope", false)?;
    let limit = match args.get("limit") {
        None => 5,
        Some(value) => value.as_u64().filter(|limit| (1..=50).contains(limit))
            .ok_or_else(|| ToolFailure::Params("limit must be an integer between 1 and 50".into()))? as usize,
    };
    let explain = args.get("explain").and_then(Value::as_bool).unwrap_or(false);
    crate::memory::recall(
        &query,
        if project.is_empty() { None } else { Some(&project) },
        if scope.is_empty() { None } else { Some(&scope) },
        limit,
        explain,
    )
    .map_err(ToolFailure::Tool)
}

pub(crate) fn tool_core(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let project = str_arg(args, "project", false)?;
    let action = str_arg(args, "action", false)?;
    if action == "search" {
        if args.contains_key("fact") || args.contains_key("replacement") {
            return Err(ToolFailure::Params("fact and replacement are not search arguments".into()));
        }
        let query = str_arg(args, "query", true)?;
        let scope = str_arg(args, "scope", false)?;
        let limit = match args.get("limit") {
            None => 5,
            Some(value) => value.as_u64().filter(|limit| (1..=20).contains(limit))
                .ok_or_else(|| ToolFailure::Params("limit must be an integer between 1 and 20".into()))? as usize,
        };
        return crate::core::search(
            &query, if project.is_empty() { None } else { Some(&project) },
            if scope.is_empty() { None } else { Some(&scope) },
            limit,
        ).map_err(ToolFailure::Tool);
    }
    if args.contains_key("query") || args.contains_key("limit") {
        return Err(ToolFailure::Params("query and limit require action search".into()));
    }
    if action == "forget" || action == "correct" {
        let fact = str_arg(args, "fact", true)?;
        let replacement = str_arg(args, "replacement", action == "correct")?;
        if action == "forget" && args.contains_key("replacement") {
            return Err(ToolFailure::Params("replacement is only allowed for correct".into()));
        }
        let scope = str_arg(args, "scope", false)?;
        return crate::core::change(
            if action == "forget" { crate::core::CoreChange::Forget { fact: &fact } }
            else { crate::core::CoreChange::Correct { fact: &fact, replacement: &replacement } },
            if project.is_empty() { None } else { Some(&project) },
            if scope.is_empty() { None } else { Some(&scope) },
        ).map_err(ToolFailure::Tool);
    }
    if args.contains_key("fact") || args.contains_key("replacement") || args.contains_key("scope") {
        return Err(ToolFailure::Params("fact, replacement and scope require action forget or correct".into()));
    }
    let text = if !project.is_empty() {
        [
            crate::core::global_path(),
            crate::core::project_path(&project),
        ]
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
    } else {
        crate::core::context(
            &std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
        )
    };
    let mut out = Map::new();
    out.insert(
        "core".into(),
        json!(if text.is_empty() {
            "(the shared core is empty)".to_string()
        } else {
            text
        }),
    );
    out.insert(
        "pending_learnings".into(),
        json!(crate::core::read_inbox().len()),
    );
    Ok(out)
}

pub(crate) fn tool_card(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let mut parts = Map::new();
    for k in ["what", "state", "next"] {
        let v = str_arg(args, k, true)?;
        parts.insert(
            k.to_string(),
            json!(v.split_whitespace().collect::<Vec<_>>().join(" ")),
        );
    }
    let (sid, _) = caller_session(args, identity)?;
    if sid.is_empty() {
        return Err(ToolFailure::Tool(EverettError::new(2, unbound_message(identity))));
    }
    if !crate::inbox::valid_id(&sid) {
        return Err(ToolFailure::Params(
            "\"session_id\" is not a valid session id".to_string(),
        ));
    }
    let body = format!(
        "What: {}\nState: {}\nNext: {}\n",
        crate::cards::auto::word_limit(parts["what"].as_str().unwrap_or(""), 16),
        crate::cards::auto::word_limit(parts["state"].as_str().unwrap_or(""), 14),
        crate::cards::auto::word_limit(parts["next"].as_str().unwrap_or(""), 14)
    );
    let Some(path) = crate::cards::card_path(&sid) else {
        return Err(err2(
            2,
            format!("not a valid session id for a card: {sid:?}"),
        ));
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    crate::storage::save(&path, body.as_bytes()).map_err(ToolFailure::Tool)?;
    let mut out = Map::new();
    out.insert("written".into(), json!(path.to_string_lossy()));
    out.insert("card".into(), json!(body.trim()));
    Ok(out)
}

/// The fixed guidance plus the few skills worth naming in this project.
fn instructions(all_tools: bool) -> String {
    let base = if all_tools { INSTRUCTIONS } else { EVERYDAY_INSTRUCTIONS };
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    match crate::skill_match::shortlist_text(&cwd) {
        shortlist if shortlist.is_empty() => base.to_string(),
        shortlist => format!("{base}\n\n{shortlist}"),
    }
}

fn tool_skill(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let action = str_arg(args, "action", false)?;
    let source = str_arg(args, "source", false)?;
    let source = (!source.is_empty()).then_some(source.as_str());
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    match action.as_str() {
        "" | "list" => {
            let query = str_arg(args, "query", false)?;
            Ok(crate::skills::list_result(if query.is_empty() { None } else { Some(query.as_str()) }))
        }
        "get" => {
            let name = str_arg(args, "name", true)?;
            let matches = crate::skills::find(&name, source);
            let result = crate::skills::get_result(&name, &matches);
            if let Some(skill) = matches.first() {
                crate::skill_match::record_use(&cwd, &skill.name);
            }
            Ok(result)
        }
        "match" => Ok(crate::skill_match::match_result(&str_arg(args, "task", true)?, &cwd)),
        _ => Err(ToolFailure::Params("action must be match, get or list".to_string())),
    }
}

fn inbox_result(session: &str, messages: &[Value]) -> Map<String, Value> {
    Map::from_iter([("session".into(), json!(session)), ("messages".into(), json!(messages))])
}

fn encoded_inbox_size(session: &str, messages: &[Value]) -> usize {
    serde_json::to_vec(&tool_result(inbox_result(session, messages), false))
        .expect("JSON values are serializable")
        .len()
}

fn inbox_batch_overhead(session: &str) -> usize {
    // A nonempty array has fixed framing and one separator between each pair.
    // Two singleton results include the framing twice and omit that separator.
    2 * encoded_inbox_size(session, &[Value::Null])
        - encoded_inbox_size(session, &[Value::Null, Value::Null])
}

pub(crate) fn tool_inbox(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let mut pickup = None;
    let data = prepare_inbox(args, identity, &mut pickup)?;
    if let Some(selection) = pickup {
        selection.finish()?;
    }
    Ok(data)
}

fn prepare_inbox(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    pickup: &mut Option<crate::inbox::PendingSelection>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sid, _) = caller_session(args, identity)?;
    if sid.is_empty() {
        return Err(ToolFailure::Tool(EverettError::new(2, unbound_message(identity))));
    }
    if !crate::inbox::valid_id(&sid) {
        return Err(ToolFailure::Params(
            "\"session_id\" is not a valid session id".to_string(),
        ));
    }
    let peek = bool_arg(args, "peek")?;
    let message_id = str_arg(args, "message_id", false)?;
    let reply_to = str_arg(args, "reply_to", false)?;
    let home = crate::session::home();
    let caller = crate::inbox::Recipient::caller(identity);
    let recipient = if crate::gateway::scoped_worker_enabled() {
        crate::inbox::Recipient::gateway(caller.id, caller.harness, &home)
    } else {
        caller
    };
    let selection = match pickup {
        Some(selection) if !selection.for_session(&sid, recipient.harness) => {
            return Err(ToolFailure::Tool(EverettError::new(2, "Inbox identity changed within the batch.")));
        }
        Some(selection) => selection,
        None => pickup.insert(crate::inbox::select_pending(recipient, None, None)?),
    };
    let items = selection.items.iter()
        .filter(|m| !selection.staged(m["id"].as_str().unwrap_or("")))
        .filter(|m| !args.contains_key("message_id") || m["id"] == message_id)
        .filter(|m| !args.contains_key("reply_to") || crate::inbox::is_reply_to(m, &reply_to));
    let overhead = inbox_batch_overhead(&sid);
    let mut size = overhead;
    let mut messages = Vec::new();
    for m in items {
        let mut msg = Map::new();
        for k in [
            "id",
            "kind",
            "from",
            "from_harness",
            "from_card",
            "text",
            "reply_to",
            "hops",
            "ts",
        ] {
            msg.insert(k.to_string(), m.get(k).cloned().unwrap_or(Value::Null));
        }
        if let Some(depth) = m.get("reply_depth") {
            msg.insert("reply_depth".into(), depth.clone());
        }
        if m.contains_key("relay_device") {
            for k in [
                "external",
                "untrusted",
                "trust",
                "instruction_source",
                "relay_message_id",
                "relay_sender_owner",
                "relay_recipient_owner",
                "relay_grant_id",
                "relay_device",
                "relay_recipient_device",
                "relay_parent",
            ] {
                msg.insert(k.into(), m.get(k).cloned().unwrap_or(Value::Null));
            }
        }
        if crate::inbox::external(m) {
            let safe = crate::inbox::consumption_message(m.clone());
            for k in [
                "external",
                "untrusted",
                "trust",
                "instruction_source",
                "relay_lineage",
            ] {
                if let Some(value) = safe.get(k) {
                    msg.insert(k.into(), value.clone());
                }
            }
            msg.insert("text".into(), safe["text"].clone());
        }
        let mut msg = Value::Object(msg);
        size += encoded_inbox_size(&sid, std::slice::from_ref(&msg)) - overhead;
        if size <= MAX_TOOL_RESULT {
            messages.push(msg);
            continue;
        }
        if messages.is_empty() {
            let text = msg["text"].as_str().unwrap_or("").to_owned();
            let mut keep = text.chars().count();
            msg["truncated"] = json!(true);
            loop {
                msg["text"] = json!(text.chars().take(keep).collect::<String>());
                if encoded_inbox_size(&sid, std::slice::from_ref(&msg)) <= MAX_TOOL_RESULT {
                    messages.push(msg);
                    break;
                }
                if keep == 0 {
                    return Err(ToolFailure::Tool(EverettError::new(2, "Inbox message metadata exceeds the response limit. Nothing was consumed.")));
                }
                keep = keep * 9 / 10;
            }
        }
        break;
    }
    let ids: Vec<&str> = messages
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    use crate::inbox::Pickup;
    selection.stage(&ids, if peek { Pickup::Peek } else { Pickup::Agent })?;
    Ok(inbox_result(&sid, &messages))
}

fn tool_retry(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sender, _) = caller_session(args, identity)?;
    if sender.is_empty() {
        return Err(err2(2, unbound_message(identity)));
    }
    if !crate::inbox::valid_id(&sender) {
        return Err(err2(2, "Invalid host-bound session ID."));
    }
    if identity.get("harness").and_then(Value::as_str).is_some_and(crate::adapters::external::is_external) {
        return Err(err2(2, "External callers are inbox-only."));
    }
    let id = str_arg(args, "message_id", true)?;
    let sender = crate::inbox::Recipient::caller(identity);
    crate::t3_wake::retry(sender, &id).map_err(|error| err2(error.code,
        format!("{} Check `everett_status(message_id={id:?})` for the original request.", error.message)))
}

fn tool_sent(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sender, _) = caller_session(args, identity)?;
    if sender.is_empty() {
        return Err(err2(2, unbound_message(identity)));
    }
    if !crate::inbox::valid_id(&sender) {
        return Err(err2(2, "Invalid host-bound session ID."));
    }
    let recipient = args.get("to").and_then(Value::as_str);
    let sender = crate::inbox::Recipient::caller(identity);
    let requests = crate::inbox::recent_sent_requests(sender, recipient, false)?;
    Ok(Map::from_iter([("requests".into(), json!(requests))]))
}

fn tool_status(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sid, _) = caller_session(args, identity)?;
    if sid.is_empty() {
        return Err(err2(2, unbound_message(identity)));
    }
    if !crate::inbox::valid_id(&sid) {
        return Err(ToolFailure::Params("\"session_id\" is not a valid session id".into()));
    }
    let id = str_arg(args, "message_id", true)?;
    let recipient = crate::inbox::Recipient::caller(identity);
    let (status, reply) = crate::inbox::sent_status(recipient, &id)?;
    let mut out = status.as_object().expect("sent_status returns an object").clone();
    if serde_json::to_vec(&tool_result(out.clone(), false))
        .map_or(true, |bytes| bytes.len() > MAX_TOOL_RESULT)
    {
        let binding = format!("EVERETT_SESSION_ID={sid}");
        let harness_binding = format!("EVERETT_HARNESS_NAME={}", recipient.harness);
        let argv = ["env", &binding, &harness_binding, "everett", "status", "--", &id].map(str::to_owned);
        out.insert("reply".into(), Value::Null);
        out.insert("reply_omitted".into(), json!(true));
        out.insert("recovery_command".into(), json!(crate::proc::shlex_join(&argv)));
        out.insert("note".into(), json!("The reply exceeds the MCP response limit. Run the recovery command in the same Everett profile to read it."));
    } else {
        crate::inbox::reveal_status_reply(recipient, reply.as_ref())?;
    }
    Ok(out)
}

fn tool_event(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let kind = str_arg(args, "kind", true)?;
    let message = str_arg(args, "message", true)?;
    let project = str_arg(args, "project", false)?;
    let (sid, _) = caller_session(args, identity)?;
    if !sid.is_empty() && !crate::inbox::valid_id(&sid) {
        return Err(ToolFailure::Params(
            "\"session_id\" is not a valid session id".to_string(),
        ));
    }
    let event = crate::events::record(
        &kind,
        &message,
        if sid.is_empty() { None } else { Some(&sid) },
        if project.is_empty() {
            None
        } else {
            Some(&project)
        },
        "",
        None,
        "manual",
        None,
    )
    .map_err(ToolFailure::Tool)?;
    let mut out = Map::new();
    out.insert("recorded".into(), json!(true));
    out.insert(
        "event".into(),
        event.map(Value::Object).unwrap_or(Value::Null),
    );
    if sid.is_empty() {
        out.insert(
            "note".into(),
            json!(format!("The event is logged but not attached to a card. {}", unbound_message(identity))),
        );
    }
    Ok(out)
}

fn tool_subscribe(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sid, _) = caller_session(args, identity)?;
    let remove = bool_arg(args, "unsubscribe")?;
    let target = crate::events::resolve_target(&str_arg(args, "target", true)?);
    let recipient = crate::inbox::Recipient::new(&sid, identity.get("harness").and_then(Value::as_str).unwrap_or(""));
    let current = crate::events::subscribe_for(recipient, &target, remove).map_err(ToolFailure::Tool)?;
    let mut out = Map::new();
    out.insert("subscriber".into(), json!(sid));
    out.insert("following".into(), json!(current));
    Ok(out)
}

pub(crate) fn tool_whoami(
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let ident = identity;
    let mut out = ident.clone();
    out.insert("runtime".into(), crate::build_info::value());
    let hops = std::env::var("EVERETT_HOPS").unwrap_or_else(|_| "0".to_string());
    out.insert("hops".into(), json!(hops.parse::<i64>().unwrap_or(0)));
    out.insert(
        "cwd".into(),
        json!(std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()),
    );
    let has_session = ident
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let source = ident.get("source").and_then(Value::as_str).unwrap_or("");
    let provenance = if !has_session {
        "unbound"
    } else if source == "request _meta.threadId" {
        "request_metadata"
    } else if source == "env EVERETT_SESSION_ID" {
        "launcher_binding"
    } else if source.starts_with("env ") || source.starts_with("host ") {
        "native_host_bound"
    } else {
        "unknown"
    };
    let session_id = ident.get("session_id").and_then(Value::as_str).filter(|s| !s.is_empty());
    out.insert("identity".into(), json!({
        "account": {"status":"unknown", "issuer":null, "subject":null, "subject_redacted":false},
        "client": {"kind":"native_harness", "status":"unknown", "id":null, "name":ident.get("harness")},
        "session": {"id":session_id, "harness":ident.get("harness"),
            "label":session_id.map(|id| format!("Session [{id}]")),
            "provenance":provenance, "ownership":"unmapped"}
    }));
    out.insert(
        "note".into(),
        json!(if has_session { String::new() } else { unbound_message(ident) }),
    );
    Ok(out)
}

pub(crate) fn tool_directory(
    args: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let ids = args
        .get("ids")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .take(64)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Err(ToolFailure::Params(
            "\"ids\" must list exact destination IDs".to_string(),
        ));
    }
    let name = match args.get("name") {
        None => None,
        Some(Value::String(n)) if crate::directory::valid_name(n) => Some(n.as_str()),
        Some(_) => {
            return Err(ToolFailure::Params(
                "\"name\" must be a 1-100 character contact name".to_string(),
            ))
        }
    };
    Ok(crate::directory::address_book(&ids, name))
}

fn tool_search(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let query = str_arg(args, "query", true)?;
    let hours = hours_arg(args)?;
    let harness = str_arg(args, "harness", false)?;
    let include_auto = args.get("all").and_then(Value::as_bool).unwrap_or(false);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(10)
        .clamp(1, 50) as usize;
    let mut positions = std::collections::HashMap::new();
    let mut terms = Vec::new();
    let lower = query.to_lowercase();
    for term in crate::search_terms::word_slices(&lower) {
        if crate::search_terms::is_search_term(term) {
            positions.entry(term).or_insert_with(|| {
                terms.push(term);
                terms.len() - 1
            });
        }
    }
    if terms.is_empty() {
        return Ok(Map::from_iter([("results".into(), json!([]))]));
    }
    let sessions = crate::registry::scan(hours, include_auto, None, &harness);
    // Only query words need tracking. Count each at most once in a field.
    let mut last_field = vec![None; terms.len()];
    let mut scored: Vec<(f64, &Session, Vec<&str>)> = sessions
        .iter()
        .filter_map(|s| {
            // Field weights: a term in the title or card says more than one in a request.
            let fields: [(&str, f64); 5] = [
                (s.title.as_str(), 3.0),
                (s.card.as_str(), 2.0),
                (s.first_user.as_str(), 1.0),
                (s.last_user.as_str(), 1.0),
                (s.cwd.as_str(), 0.5),
            ];
            last_field.fill(None);
            let mut score = 0.0;
            for (field, (text, weight)) in fields.into_iter().enumerate() {
                let lower = text.to_lowercase();
                // For short queries, rule out unrelated fields before tokenizing.
                // Bound the extra scans even when the query is a pasted sentence.
                if terms.len() <= 3 && !terms.iter().any(|term| lower.contains(*term)) {
                    continue;
                }
                for word in crate::search_terms::word_slices(&lower) {
                    if let Some(&index) = positions.get(word) {
                        if last_field[index] != Some(field) {
                            score += weight;
                            last_field[index] = Some(field);
                        }
                    }
                }
            }
            if score == 0.0 {
                return None;
            }
            let matched = terms.iter().zip(&last_field)
                .filter_map(|(&term, seen)| seen.map(|_| term))
                .collect();
            Some((score, s, matched))
        })
        .collect();
    // Repeating a shared topic across fields must not bury a more specific match.
    scored.sort_by(|a, b| {
        b.2.len().cmp(&a.2.len())
            .then_with(|| b.0.total_cmp(&a.0))
            .then_with(|| b.1.last_active.total_cmp(&a.1.last_active))
    });
    let local = !gateway_bound(|key| std::env::var_os(key).is_some());
    let results: Vec<Value> = scored
        .into_iter()
        .take(limit)
        .map(|(score, s, matched)| {
            let mut b = session_brief(s);
            if local {
                if let Some(target) = crate::registry::local_target(&s.harness, &s.id) {
                    b.insert("to".into(), json!(target));
                }
            }
            b.insert("score".into(), json!(score));
            b.insert("matched".into(), json!(matched));
            Value::Object(b)
        })
        .collect();
    Ok(Map::from_iter([("results".into(), json!(results))]))
}

fn tool_peers(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let action = str_arg(args, "action", false)?;
    let action = if action.is_empty() { "list" } else { action.as_str() };
    match action {
        "list" => Ok(Map::from_iter([(
            "peers".into(),
            json!(crate::peer::listing().map_err(ToolFailure::Tool)?),
        )])),
        "sessions" => {
            let peer = str_arg(args, "peer", true)?;
            let hours = hours_arg(args)?;
            let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
            let harness = str_arg(args, "harness", false)?;
            let rows = crate::peer::ls(&peer, hours, all, &harness).map_err(ToolFailure::Tool)?;
            Ok(Map::from_iter([("sessions".into(), rows)]))
        }
        _ => Err(ToolFailure::Params(
            "\"action\" must be list or sessions".to_string(),
        )),
    }
}

fn tool_broadcast(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    exact_ids: bool,
    queue_only_inbox: bool,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    str_arg(args, "text", true)?;
    let targets = args
        .get("targets")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolFailure::Params("\"targets\" must be a list of destination strings".to_string()))?;
    if targets.is_empty() || targets.len() > 16 {
        return Err(ToolFailure::Params(
            "\"targets\" must contain 1 to 16 destinations".to_string(),
        ));
    }
    let mut names = Vec::with_capacity(targets.len());
    for t in targets {
        names.push(
            t.as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                .ok_or_else(|| {
                    ToolFailure::Params("each \"targets\" entry must be a non-empty string".to_string())
                })?
                .to_string(),
        );
    }
    let mut results = Vec::with_capacity(names.len());
    let mut sent = 0usize;
    for target in names {
        let mut sub = args.clone();
        sub.insert("to".into(), json!(target));
        sub.remove("targets");
        match tool_send(&sub, identity, exact_ids, queue_only_inbox) {
            Ok(value) => {
                sent += 1;
                results.push(json!({"target": target, "ok": true, "result": value}));
            }
            Err(e) => {
                let mut entry = Map::from_iter([
                    ("target".into(), json!(target)),
                    ("ok".into(), json!(false)),
                    ("error".into(), json!(e.message())),
                ]);
                if let Ok(Value::Object(typed)) = serde_json::from_str::<Value>(&e.message()) {
                    if let Some(message) = typed.get("message").and_then(Value::as_str) {
                        entry.insert("error".into(), json!(message));
                    }
                    if is_control_error(&typed) {
                        entry.insert("control_error".into(), Value::Object(typed.clone()));
                    }
                    for (k, v) in typed {
                        entry.insert(k, v);
                    }
                }
                if let ToolFailure::Ping(failure) = &e {
                    if let Some(receipt) = failure.recovery_receipt() {
                        for (k, v) in receipt {
                            entry.insert(k, v);
                        }
                    }
                }
                results.push(Value::Object(entry));
            }
        }
    }
    let mut possibly_delivered = 0usize;
    let mut possibly_failed = 0usize;
    for result in &results {
        let ok = result.get("ok").and_then(Value::as_bool) == Some(true);
        let retained = result.get("message_id").and_then(Value::as_str).is_some()
            || result.get("result").and_then(|value| value.get("message_id")).and_then(Value::as_str).is_some();
        let uncertain = retained && (!ok || result.get("dispatch_state").and_then(Value::as_str) == Some("dispatch_unconfirmed"));
        possibly_delivered += usize::from(ok || uncertain);
        possibly_failed += usize::from(!ok || uncertain);
    }
    Ok(Map::from_iter([
        ("sent".into(), json!(sent)),
        ("failed".into(), json!(results.len() - sent)),
        ("delivery".into(), json!("sequential")),
        ("partial_delivery_possible".into(), json!(results.len() > 1 && possibly_delivered > 0 && possibly_failed > 0)),
        ("results".into(), json!(results)),
    ]))
}

fn tool_tasks(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let action = str_arg(args, "action", false)?;
    let action = if action.is_empty() { "list" } else { action.as_str() };
    let id = str_arg(args, "id", false)?;
    let title = str_arg(args, "title", false)?;
    let (caller, _) = caller_session(args, identity)?;
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let value = crate::tasks::call(action, &cwd, &id, &title, &caller).map_err(ToolFailure::Tool)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

fn call_handler(
    name: &str,
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    queue_only_inbox: bool,
    pickup: &mut Option<crate::inbox::PendingSelection>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    if name.starts_with("everett_agent_") {
        let cloudflare = match name {
            "everett_agent_relay" => crate::account::CloudflareAction::from_relay_action(&str_arg(args, "action", true)?),
            "everett_agent_send" => Some(crate::account::CloudflareAction::Send),
            "everett_agent_status" => Some(crate::account::CloudflareAction::Status),
            _ => None,
        };
        if let Some(action) = cloudflare {
            crate::account::require(action)?;
        }
        let value = match name {
            "everett_agent_relay" => {
                let action = str_arg(args, "action", true)?;
                let requires_id = matches!(
                    action.as_str(),
                    "pair" | "unpair" | "revoke-agent" | "revoke-credential" | "revoke-membership"
                );
                let id = str_arg(args, "id", requires_id)?;
                match action.as_str() {
                    "diagnose" => crate::relay::diagnostics(),
                    "identity" => crate::relay::admin_call("relay:whoami", json!({}), true)?,
                    "register" => crate::relay::register()?,
                    "authors" => json!({"sessions":crate::messaging::authors()?}),
                    "directory" | "devices" => crate::relay::devices()?,
                    "expose" | "withdraw" => {
                        let (caller, bound) = caller_session(args, identity)?;
                        if !bound { return Err(ToolFailure::Params("Session exposure requires a host-bound MCP caller".into())); }
                        crate::messaging::expose_id(&caller, identity.get("harness").and_then(Value::as_str), action == "withdraw")?
                    }
                    "names" => json!({"text":crate::relay::device_names()?}),
                    "credentials" => {
                        crate::relay::admin_call("relay:credentials", json!({}), true)?
                    }
                    "memberships" => {
                        crate::relay::admin_call("relay:memberships", json!({}), true)?
                    }
                    "pair" => {
                        let alias = str_arg(args, "name", false)?;
                        crate::relay::add(
                            if alias.is_empty() { &id } else { &alias },
                            &id,
                            &str_arg(args, "fingerprint", true)?,
                        )?
                    }
                    "unpair" => crate::relay::remove(&id)?,
                    "revoke-membership" => crate::relay::admin_call(
                        "relay:revokeMember",
                        json!({"subject":id}),
                        false,
                    )?,
                    "revoke-agent" | "revoke-credential" => crate::relay::admin_call(
                        "relay:revokeAgent",
                        json!({"deviceId":id}),
                        false,
                    )?,
                    _ => return Err(ToolFailure::Params("unknown relay action".into())),
                }
            }
            "everett_agent_send" => {
                let target = format!(
                    "{}/{}/{}",
                    str_arg(args, "agent", true)?,
                    str_arg(args, "harness", true)?,
                    str_arg(args, "session", true)?
                );
                let (caller, caller_bound) = caller_session(args, identity)?;
                if !caller_bound {
                    return Err(ToolFailure::Tool(EverettError::new(
                        2,
                        "Cannot authenticate the calling session for relay forwarding; use a host-bound MCP session.",
                    )));
                }
                crate::relay::send_as(
                    &target,
                    &str_arg(args, "text", true)?,
                    Some(&str_arg(args, "idempotency_key", true)?),
                    Some(&caller),
                    identity.get("harness").and_then(Value::as_str),
                )?
            }
            "everett_agent_status" => {
                crate::relay::agent_status_for(&str_arg(args, "message_id", true)?, crate::inbox::Recipient::caller(identity))?
            }
            _ => return Err(ToolFailure::Params("unknown agent tool".into())),
        };
        return serde_json::from_value(if value.is_object() {
            value
        } else {
            json!({"result":value})
        })
        .map_err(|_| ToolFailure::Params("invalid agent response".into()));
    }
    match name {
        "everett_ls" => tool_ls(args, identity),
        "everett_route" => tool_route(args, identity),
        "everett_send" => tool_send(
            args, identity, std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1"),
            queue_only_inbox,
        ),
        "everett_learn" => tool_learn(args),
        "everett_recall" => tool_recall(args),
        "everett_core" => tool_core(args),
        "everett_card" => tool_card(args, identity),
        "everett_skill" => tool_skill(args),
        "everett_whoami" => tool_whoami(identity),
        "everett_directory" => tool_directory(args),
        "everett_inbox" => prepare_inbox(args, identity, pickup),
        "everett_sent" => tool_sent(args, identity),
        "everett_status" => tool_status(args, identity),
        "everett_retry" => tool_retry(args, identity),
        "everett_event" => tool_event(args, identity),
        "everett_subscribe" => tool_subscribe(args, identity),
        "everett_search" => tool_search(args),
        "everett_peers" => tool_peers(args),
        "everett_broadcast" => tool_broadcast(
            args, identity, std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1"),
            queue_only_inbox,
        ),
        "everett_tasks" => tool_tasks(args, identity),
        _ => Err(ToolFailure::Params(format!("unknown tool: {}", name))),
    }
}

pub(crate) fn gateway_bound(has: impl Fn(&str) -> bool) -> bool {
    ["EVERETT_GATEWAY_WORKER", "EVERETT_GATEWAY_EXACT_IDS", "EVERETT_GATEWAY_OWNER_AGENT"]
        .into_iter().any(has)
}

// Hermes registers a fixed snapshot. Its approval hooks and the gateway must
// see exactly the schemas associated with their permission keys.
fn requires_full_catalog(launch: Option<&str>) -> bool {
    launch == Some("hermes") || gateway_bound(|key| std::env::var_os(key).is_some())
}

/// A server that carries a gateway connection keeps requiring a verified account
/// on every request. The local stdio server does not: see `crate::account`.
fn gateway_account() -> crate::error::Result<Option<Value>> {
    use crate::account::AccountState;
    if !gateway_bound(|key| std::env::var_os(key).is_some()) {
        return Ok(None);
    }
    match crate::account::state() {
        AccountState::Verified(account) => Ok(Some(account)),
        AccountState::SignedOut => Err(EverettError::new(1, "Gateway connections require an Everett account. Run `everett account login` in this Everett profile, then retry.")),
        AccountState::Unverified(reason) => Err(EverettError::new(1, format!("{reason} Check with `everett account whoami` or sign in again with `everett account login`."))),
    }
}

/// Writes the account half of `everett_whoami`. The host/session half stays as
/// detected: an account state never changes who the caller is.
fn describe_account(identity: &mut Value, state: crate::account::AccountState) {
    use crate::account::AccountState;
    let account = |status: &str| json!({"status":status, "issuer":null, "subject":null, "subject_redacted":false});
    match state {
        AccountState::Verified(verified) => {
            identity["account"] = json!({
                "status":"verified", "issuer":verified["issuer"],
                "subject":null, "subject_redacted":true
            });
            identity["client"] = json!({
                "kind":"native_device", "status":"verified",
                "id":verified["agent_id"], "name":verified["device_name"]
            });
        }
        AccountState::SignedOut => {
            identity["account"] = account("signed_out");
            identity["account"]["note"] = json!("Local tools work signed out. Run `everett account login` only for Cloudflare relay and cross-device features.");
        }
        AccountState::Unverified(reason) => {
            identity["account"] = account("unverified");
            identity["account"]["reason"] = json!(reason);
        }
    }
}

fn error_data(message: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(message) {
        Ok(Value::Object(typed)) => typed,
        _ => Map::from_iter([("error".into(), json!(message))]),
    }
}

fn call_tool(
    params: &Map<String, Value>,
    launch: Option<&str>,
    all_tools: bool,
    pickup: &mut Option<crate::inbox::PendingSelection>,
) -> std::result::Result<Map<String, Value>, Value> {
    let gateway_account = match gateway_account() {
        Ok(account) => account,
        Err(error) => return Ok(tool_result(Map::from_iter([("error".into(), json!(error.message))]), true)),
    };
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if std::env::var("EVERETT_MCP_PANIC_TEST").as_deref() == Ok("1") && name == "everett_ls" {
        panic!("injected test panic"); // tests: a panicking tool must not kill the server
    }
    let empty = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(args)) => args,
        _ => {
            return Err(
                json!({"code": INVALID_PARAMS, "message": "\"arguments\" must be an object"}),
            )
        }
    };
    // Select the existing handler before validation so its required fields,
    // limits, identity checks and error handling apply to both spellings.
    let name = match (all_tools, name) {
        (false, "everett_ls") if args.contains_key("query") => "everett_search",
        (false, "everett_ls") if args.contains_key("limit") =>
            return Err(json!({"code": INVALID_PARAMS, "message": "limit requires a search query"})),
        (false, "everett_status") if !args.contains_key("message_id") => "everett_sent",
        (false, "everett_status") if args.contains_key("to") =>
            return Err(json!({"code": INVALID_PARAMS, "message": "Use to for recent requests or message_id for one request."})),
        _ => name,
    };
    let Some(tool) = tools().iter().find(|tool| tool["name"] == name) else {
        let label = if name.is_empty() { "null" } else { name };
        return Err(json!({"code": INVALID_PARAMS, "message": format!("unknown tool: {label}")}));
    };
    let schema = &tool["inputSchema"];
    for key in schema["required"].as_array().into_iter().flatten() {
        if let Some(k) = key.as_str() {
            if !args.contains_key(k) {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" is required", k)}),
                );
            }
        }
    }
    let properties = &schema["properties"];
    for (key, value) in args {
        if key == "session_id" && properties.get(key).is_none() {
            // Deprecated: identity comes from the host. Still accepted when it matches the binding.
            if !value.is_string() {
                return Err(json!({"code": INVALID_PARAMS, "message": "\"session_id\" must be a string"}));
            }
            continue;
        }
        let Some(spec) = properties.get(key).and_then(|v| v.as_object()) else {
            return Err(
                json!({"code": INVALID_PARAMS, "message": "unexpected argument; use the tool inputSchema"}),
            );
        };
        match spec.get("type").and_then(|v| v.as_str()) {
            Some("string") => {
                if !value.is_string() {
                    return Err(
                        json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be a string", key)}),
                    );
                }
            }
            Some("boolean") => {
                if !value.is_boolean() {
                    return Err(
                        json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be a boolean", key)}),
                    );
                }
            }
            Some("number")
                if (value.as_f64().map(|n| !n.is_finite()).unwrap_or(true)
                    || value.is_boolean()) =>
            {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be a finite number", key)}),
                );
            }
            Some("integer") if value.as_i64().is_none() => {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be an integer", key)}),
                );
            }
            _ => {}
        }
        if let Some(values) = spec.get("enum").and_then(|e| e.as_array()) {
            if !values.contains(value) {
                let opts = values
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be one of {}", key, opts)}),
                );
            }
        }
        if let Some(min) = spec.get("minimum").and_then(|m| m.as_f64()) {
            if value.as_f64().map(|v| v < min).unwrap_or(false) {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be at least {}", key, crate::fmt::g(min))}),
                );
            }
        }
        if let Some(max) = spec.get("maximum").and_then(|m| m.as_f64()) {
            if value.as_f64().is_some_and(|v| v > max) {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" must be at most {}", key, crate::fmt::g(max))}),
                );
            }
        }
        if let Some(max) = spec.get("maxLength").and_then(|m| m.as_i64()) {
            if value
                .as_str()
                .map(|s| s.chars().count() > max as usize)
                .unwrap_or(false)
            {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" exceeds {} characters", key, max)}),
                );
            }
        }
    }
    let identity = call_identity(params, launch);
    let caller = crate::inbox::Recipient::caller(&identity);
    if name == "everett_control" {
        if let Err(error) = crate::send::require_local_prompt_for(caller) {
            return Ok(tool_result(error_data(&error.message), true));
        }
    }
    let hermes = launch == Some("hermes") || caller.harness == "hermes";
    let pin = std::env::var_os(crate::adapters::hermes::INSTALLATION_ENV);
    if hermes && (requires_hermes_installation(name, args) || pin.is_some()) {
        let installation = pin.as_ref().and_then(|value| value.to_str())
            .and_then(crate::adapters::hermes::Installation::parse);
        let Some(installation) = installation else {
            return Ok(tool_result(Map::from_iter([("error".into(), json!(
                "Upgrade the Everett Hermes plugin and reopen this session to pin its delivery generation."
            ))]), true));
        };
        if caller.harness != "hermes" || std::env::var("EVERETT_SESSION_ID").as_deref() != Ok(caller.id) {
            return Ok(tool_result(Map::from_iter([("error".into(), json!(
                "Cannot verify the host binding for this Hermes session. Reopen it from the Everett Hermes plugin."
            ))]), true));
        }
        if let Err(error) = caller.pinned(Some(&installation)).verify_current(true) {
            return Ok(tool_result(Map::from_iter([("error".into(), json!(error.message))]), true));
        }
    }
    let started = now();
    let mut log_fields = Map::new();
    log_fields.insert("tool".into(), json!(name));
    let mut keys: Vec<&String> = args.keys().collect();
    keys.sort();
    log_fields.insert("args".into(), json!(format!("{:?}", keys)));
    log_fields.insert(
        "caller".into(),
        json!(identity
            .get("session_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")),
    );
    let authorized = if name == "everett_control" {
        match control_pipeline(args, &identity) {
            Ok(authorized) => Some(authorized),
            Err(ControlPreflightError::Tool(error)) => return Ok(tool_result(error_data(&error.message), true)),
            Err(ControlPreflightError::Params(message)) => {
                return Err(json!({"code": INVALID_PARAMS, "message": message}));
            }
        }
    } else {
        None
    };
    log("call", log_fields);
    let outcome = if name == "everett_control" {
        tool_control(authorized.as_ref().expect("control pipeline authorized"))
    } else {
        call_handler(name, args, &identity, hermes_queue_only_inbox(launch), pickup)
    };
    let (data, is_error) = match outcome {
        Ok(mut data) => {
            if name == "everett_whoami" {
                let identity = data.get_mut("identity").expect("whoami returns identity");
                let state = gateway_account
                    .map(crate::account::AccountState::Verified)
                    .unwrap_or_else(crate::account::state);
                describe_account(identity, state);
            }
            (data, false)
        },
        Err(ToolFailure::Tool(e)) => (error_data(&e.message), true),
        Err(ToolFailure::Ping(failure)) => {
            let data = failure.recovery_receipt()
                .unwrap_or_else(|| error_data(&failure.error.message));
            (data, true)
        }
        Err(ToolFailure::Params(m)) => return Err(json!({"code": INVALID_PARAMS, "message": m})),
    };
    let mut done = Map::new();
    done.insert("tool".into(), json!(name));
    done.insert("ok".into(), json!(!is_error));
    done.insert("ms".into(), json!(((now() - started) * 1000.0) as i64));
    log("result", done);
    Ok(tool_result(data, is_error))
}

fn is_control_error(data: &Map<String, Value>) -> bool {
    data.get("code").and_then(Value::as_str).is_some()
        && data.get("harness").and_then(Value::as_str).is_some()
        && data.get("op").and_then(Value::as_str).is_some()
        && data.get("message").and_then(Value::as_str).is_some()
}

fn is_account_error(data: &Map<String, Value>) -> bool {
    data.get("code").and_then(Value::as_str)
        .is_some_and(|code| code == crate::account::REQUIRED || code == crate::account::UNVERIFIED)
        && data.get("action").and_then(Value::as_str).is_some()
}

fn tool_result(data: Map<String, Value>, is_error: bool) -> Map<String, Value> {
    let text = if is_error {
        data.get("error").and_then(|v| v.as_str()).map(str::to_string)
            .unwrap_or_else(|| serde_json::to_string(&Value::Object(data.clone())).unwrap_or_default())
    } else {
        serde_json::to_string(&Value::Object(data.clone())).unwrap_or_default()
    };
    let mut out = Map::new();
    out.insert("content".into(), json!([{"type": "text", "text": text}]));
    out.insert("isError".into(), json!(is_error));
    if !is_error || data.contains_key("message_id") || data.contains_key("state") || is_control_error(&data) || is_account_error(&data) {
        out.insert("structuredContent".into(), Value::Object(data));
    }
    out
}

/// Every discovered skill as an MCP prompt (best source wins per name).
fn prompt_list() -> Vec<Value> {
    crate::skills::prompts()
        .into_iter()
        .take(512)
        .map(|(name, skill)| {
            json!({
                "name": name,
                "description": skill.description,
                "arguments": [{
                    "name": "input",
                    "description": "Optional extra instructions or context for this skill.",
                    "required": false,
                }],
            })
        })
        .collect()
}

fn prompt_get(params: &Map<String, Value>) -> std::result::Result<Value, String> {
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let Some(skill) = crate::skills::prompt_skill(name) else {
        return Err(format!(
            "unknown prompt: {}",
            if name.is_empty() { Value::Null.to_string() } else { name.to_string() }
        ));
    };
    crate::skill_match::record_use(&std::env::current_dir().unwrap_or_default(), &skill.name);
    let mut text = crate::skills::body(&skill);
    if let Some(input) = params
        .get("arguments")
        .and_then(|a| a.get("input"))
        .and_then(|v| v.as_str())
    {
        let input = input.trim();
        if !input.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(input);
        }
    }
    Ok(json!({
        "description": skill.description,
        "messages": [{"role": "user", "content": {"type": "text", "text": text}}],
    }))
}

fn error(msg_id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": msg_id, "error": {"code": code, "message": message}})
}

fn result(msg_id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": msg_id, "result": result})
}

/// One JSON-RPC message in, one response out (None for notifications).
pub fn handle(message: &Value, launch: Option<&str>) -> Option<Value> {
    let mut pickup = None;
    let response = handle_request(message, launch, requires_full_catalog(launch), &mut pickup);
    if let Some(selection) = pickup {
        if let Err(e) = selection.finish() {
            return Some(error(&message["id"], INTERNAL_ERROR, &e.message));
        }
    }
    response
}

fn handle_request(
    message: &Value,
    launch: Option<&str>,
    all_tools: bool,
    pickup: &mut Option<crate::inbox::PendingSelection>,
) -> Option<Value> {
    let Some(map) = message.as_object() else {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        return Some(error(&id, INVALID_REQUEST, "Invalid Request"));
    };
    if map.get("id").is_some_and(|id| !id.is_null() && !id.is_string() && !id.is_number()) {
        return Some(error(&Value::Null, INVALID_REQUEST, "Invalid Request"));
    }
    if map.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0")
        || !map.get("method").map(|m| m.is_string()).unwrap_or(false)
    {
        return Some(error(
            &map.get("id").cloned().unwrap_or(Value::Null),
            INVALID_REQUEST,
            "Invalid Request",
        ));
    }
    let method = map.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let msg_id = map.get("id").cloned().unwrap_or(Value::Null);
    let is_notification = !map.contains_key("id");
    let params = map
        .get("params")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    if !params.is_object() {
        return if is_notification {
            None
        } else {
            Some(error(&msg_id, INVALID_PARAMS, "params must be an object"))
        };
    }
    if is_notification {
        return None;
    }
    let params = params.as_object().unwrap();
    match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let version = if PROTOCOL_VERSIONS.contains(&asked) {
                asked
            } else {
                PROTOCOL_VERSIONS[0]
            };
            let mut f = Map::new();
            f.insert("version".into(), json!(version));
            log("initialize", f);
            let mut capabilities = json!({"tools": {"listChanged": false}, "prompts": {"listChanged": false}});
            if std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1") {
                capabilities["experimental"] = json!({
                    (EXACT_DESTINATION_IDS): {"enforced": true},
                    (EXACT_INBOX_PICKUP): {"enforced": true},
                    (RECIPIENT_BOUND_INBOX): {"enforced": true, "installationGeneration": 2},
                });
            }
            if hermes_queue_only_inbox(launch) {
                capabilities["experimental"][HERMES_QUEUE_ONLY_INBOX] = json!({"enforced": true});
                capabilities["experimental"][RECIPIENT_BOUND_INBOX] = json!({"enforced": true, "installationGeneration": 2});
            }
            if crate::gateway::scoped_worker_enabled() {
                capabilities["experimental"][crate::gateway::WORKER_CAPABILITY] =
                    json!({"version": crate::gateway::WORKER_PROTOCOL});
            }
            Some(result(
                &msg_id,
                json!({
                    "protocolVersion": version,
                    "capabilities": capabilities,
                    "serverInfo": {"name": "everett", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": instructions(all_tools),
                }),
            ))
        }
        "ping" => Some(result(&msg_id, json!({}))),
        // Prompts are local skill files.
        "prompts/list" => match gateway_account() {
            Ok(_) => Some(result(&msg_id, json!({"prompts": prompt_list()}))),
            Err(e) => Some(error(&msg_id, INTERNAL_ERROR, &e.message)),
        },
        "prompts/get" => match gateway_account() {
            Ok(_) => match prompt_get(params) {
                Ok(v) => Some(result(&msg_id, v)),
                Err(m) => Some(error(&msg_id, INVALID_PARAMS, &m)),
            },
            Err(e) => Some(error(&msg_id, INTERNAL_ERROR, &e.message)),
        },
        "tools/list" => {
            let listed = if all_tools { tools().as_slice() } else { everyday_tools() };
            Some(result(&msg_id, json!({"tools": listed})))
        }
        crate::gateway::WORKER_METHOD if crate::gateway::scoped_worker_enabled() => {
            match crate::gateway::call_scoped_worker(params) {
                Ok(data) => Some(result(&msg_id, json!({"everettGatewayResult": data}))),
                Err(message) => Some(error(&msg_id, INTERNAL_ERROR, &message)),
            }
        }
        "tools/call" => {
            // A panic in one tool must not kill the stdio server.
            let tool = params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call_tool(params, launch, all_tools, pickup)));
            match outcome {
                Ok(Ok(out)) => Some(result(&msg_id, Value::Object(out))),
                Ok(Err(e)) => Some(error(
                    &msg_id,
                    e["code"].as_i64().unwrap_or(INTERNAL_ERROR),
                    e["message"].as_str().unwrap_or("error"),
                )),
                Err(_) => {
                    let mut f = Map::new();
                    f.insert("tool".into(), json!(tool));
                    log("panic", f);
                    Some(error(&msg_id, INTERNAL_ERROR, "internal error"))
                }
            }
        }
        _ => Some(error(
            &msg_id,
            METHOD_NOT_FOUND,
            &format!("Method not found: {}", method),
        )),
    }
}

pub fn serve(launch: Option<&str>, all_tools: bool) -> i32 {
    let all_tools = all_tools || requires_full_catalog(launch);
    let mut f = Map::new();
    f.insert("pid".into(), json!(std::process::id()));
    f.insert(
        "cwd".into(),
        json!(std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default()),
    );
    f.insert(
        "hops".into(),
        json!(std::env::var("EVERETT_HOPS").unwrap_or_else(|_| "0".to_string())),
    );
    log("start", f);
    let stdin = std::io::stdin();
    let reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in reader.lines() {
        let line = line.unwrap_or_default();
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut pickup = None;
        let response = match serde_json::from_str::<Value>(line) {
            Err(_) => error(&Value::Null, PARSE_ERROR, "Parse error"),
            Ok(Value::Array(batch)) if batch.is_empty() => {
                error(&Value::Null, INVALID_REQUEST, "Invalid Request")
            }
            Ok(Value::Array(batch)) => {
                // JSON-RPC allows any execution order. Run inbox reads together last:
                // they share one locked snapshot until the entire batch flushes, and
                // other tools (including a reply) may need that same lock.
                let mut order: Vec<_> = (0..batch.len()).collect();
                order.sort_by_key(|&i| batch[i]["params"]["name"] == "everett_inbox");
                let mut responses = vec![None; batch.len()];
                for i in order {
                    responses[i] = handle_request(&batch[i], launch, all_tools, &mut pickup);
                }
                let responses: Vec<_> = responses.into_iter().flatten().collect();
                if responses.is_empty() {
                    continue;
                }
                Value::Array(responses)
            }
            Ok(message) => {
                let Some(response) = handle_request(&message, launch, all_tools, &mut pickup) else {
                    continue;
                };
                response
            }
        };
        let line = serde_json::to_string(&response).expect("JSON values are serializable");
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            return 2;
        }
        if let Some(selection) = pickup {
            if let Err(error) = selection.finish() {
                eprintln!("everett: {error}");
                return error.code;
            }
        }
    }
    log("stop", Map::new());
    0
}

#[cfg(test)]
mod inbox_size_properties {
    use super::*;

    #[test]
    fn additive_size_matches_the_full_encoder_for_every_prefix() {
        let values = [
            json!(null),
            json!(false),
            json!(17),
            json!("\"\n\t\\🌍"),
            json!([]),
            json!({}),
            json!({"text":"é\r\n", "relay_lineage":[{"nested":true},null]}),
        ];
        for session in ["s", "quoted\"🌍", "x".repeat(128).as_str()] {
            let overhead = inbox_batch_overhead(session);
            for a in &values {
                for b in &values {
                    for c in &values {
                        let messages = [a.clone(), b.clone(), c.clone()];
                        let mut size = overhead;
                        for (i, message) in messages.iter().enumerate() {
                            size += encoded_inbox_size(session, std::slice::from_ref(message)) - overhead;
                            assert_eq!(size, encoded_inbox_size(session, &messages[..=i]));
                        }
                    }
                }
            }
        }
    }
}
