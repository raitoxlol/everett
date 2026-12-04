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

const INSTRUCTIONS: &str =
    "Everett is the layer above every coding-agent session on this machine (Claude Code, Codex, OMP, Pi, Hermes, Grok CLI, Devin; OpenAI dots and Grok Bot reach it through the gateway). \
     Run `everett login` once in the local Everett profile to enable these tools. \
     To hand off work, call everett_send with just `text` describing the task and let Everett route it -- do not \
     eyeball everett_ls and pick a target yourself. Only pass `to` when the user named a specific session, or when \
     you are replying to one. everett_ls is for a quick overview of what other sessions are doing, not for picking \
     a send target. everett_route is the read-only preview of that same routing decision, for when you want to see \
     it before sending. Answer messages you receive with everett_send(reply_to=...). Use everett_learn to push \
     durable facts that every session should know into the shared core, everett_core to read it, and \
     everett_recall to search all learned facts. Keep your own \
     card current with everett_card so others can route to you, and report done / blocked / needs-input with \
     everett_event. everett_skill is the skill hub over the SKILL.md playbooks installed for every harness on this machine. \
     When the user names a skill -- /hill-climb, /full-send, or \"use the X skill\" -- load it with \
     everett_skill get and follow it. When a task could use a playbook, call everett_skill match with the task; \
     it returns the one skill that fits, or none.";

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
        "everett_inbox"
        | "everett_send"
        | "everett_broadcast"
        | "everett_sent"
        | "everett_status"
        | "everett_retry"
        | "everett_agent_send"
        | "everett_agent_status"
        | "everett_event"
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
    json!({"type": "number", "description": "Look-back window in hours (default 72).", "minimum": 0})
}

pub fn tools() -> &'static Vec<Value> {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        vec![
            json!({
                "name": "everett_ls",
                "description": "List recent coding-agent sessions on this machine (all harnesses), newest first, each with its card: what it is working on, state, next step. For overview only -- to see what the parallel sessions are doing. Do not use it to hand-pick a target session to send to; call everett_send with just the task text and let it route, or use everett_route to preview the routing decision.",
                "inputSchema": {"type": "object", "properties": {
                    "hours": hours_prop(),
                    "all": {"type": "boolean", "description": "Include automation sessions, as with everett ls --all. Defaults to false."},
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Only this harness."},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_route",
                "description": "Preview which existing session a request would continue, without sending anything. Returns decision SESSION (with the session), NEW (belongs to no session), or ASK (ambiguous; candidate sessions are given), plus a confidence and which router (jev or local) decided. Usually you want everett_send instead, which does this routing itself -- use everett_route only when you want to see the decision before committing to it.",
                "inputSchema": {"type": "object", "properties": {
                    "text": s("The request, as you would send it."),
                    "router": {"type": "string", "enum": ["local", "jev"], "description": "Default: jev if configured, else local."},
                    "hours": hours_prop(),
                }, "required": ["text"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_send",
                "description": "Ping another session immediately. Pass text to route, or to for a user-named destination. An idle local target runs headless; a verified attached local Claude background session receives a fixed inbox nudge. T3 Code targets receive a fixed inbox nudge through t3 thread send, starting a turn or queuing the next turn when busy. pinged=true confirms dispatch, not inbox consumption or task completion. Unsupported immediate transports fail explicitly without queue fallback. Explicit mode=inbox retains legacy hooks/polling/remote queue delivery. reply_to queues a correlated answer. NEW starts a session only with spawn=true; ASK sends nothing. Host-bound caller identity, remote provenance and hop limits remain enforced.",
                "inputSchema": {"type": "object", "properties": {
                    "text": s("The request for the other session. Make it self-contained."),
                    "to": s("Local session ID prefix, exact T3 thread ID, title, card, project, a directory target id:AGENT/HARNESS/SESSION, or a cross-org LOCAL@SCOPE inbox address. Remote transports currently require explicit legacy mode=inbox."),
                    "idempotency_key": s("Stable key for an explicit remote send; reuse it only for the same request when delivery is uncertain."),
                    "hours": hours_prop(),
                    "spawn": {"type": "boolean", "description": "Allow starting a NEW session when routing says NEW.", "default": false},
                    "dir": s("Working directory for a spawned session."),
                    "harness": {"type": "string", "enum": crate::harness::SPAWNABLE, "description": "Harness for a spawned session."},
                    "timeout": {"type": "number", "description": "Seconds to wait for the reply (default 300).", "minimum": 1, "maximum": 1800},
                    "mode": {"type": "string", "enum": crate::send::MODES, "description": "ping (default): immediate headless delivery, a verified local Claude native nudge, or a T3 thread inbox nudge. An unavailable transport is an error, never silent queue fallback. inbox is explicit legacy queue delivery; auto selects ping for T3 threads; resume is a compatibility mode."},
                    "wait": {"type": "number", "minimum": 0, "maximum": 1800, "description": "Explicit inbox mode: seconds to wait for a reply (default 0). Does not ping or wake the target."},
                    "reply_to": s("Answer this Everett message id; the reply goes to its sender."),
                }, "required": ["text"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_directory",
                "description": "Label exact destination IDs with readable context: kind (session, T3 Code thread, registered conversation, or bare inbox), project, title, host, availability and permitted actions. An owner-authorized gateway connection advertises this so remote clients can resolve a named existing session or T3 thread to the exact `to` for everett_send; locally it labels any IDs you already have.",
                "annotations": {"readOnlyHint": true, "openWorldHint": false},
                "inputSchema": {"type": "object", "properties": {
                    "ids": {"type": "array", "minItems": 1, "maxItems": 64, "items": {"type": "string", "maxLength": 128}, "description": "Exact session, T3 thread or registered inbox IDs to label."},
                    "name": {"type": "string", "minLength": 1, "maxLength": 100, "description": "Return only entries with this exact (case-insensitive) name; duplicates come back as ambiguous."},
                }, "required": ["ids"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_inbox",
                "description": "Read the Everett messages waiting for your session (requests, replies, events) and mark them delivered. Hooks normally inject these automatically; use this where they cannot.",
                "inputSchema": {"type": "object", "properties": {
                    "peek": {"type": "boolean", "description": "Do not mark them delivered.", "default": false},
                    "message_id": s("Read only this exact message id from your host-bound inbox."),
                    "reply_to": s("Read only pending replies to this original Everett message ID."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_sent",
                "description": "List up to 50 recent local requests sent by your host-bound session, newest first. Returns message IDs, recipients and timestamps. Use an ID with everett_status.",
                "inputSchema": {"type": "object", "properties": {
                    "to": s("List requests sent to this exact recipient session ID."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_status",
                "description": "Check pickup and recover a retained reply for a local Everett request you sent, even after reading your inbox. Use the message_id returned by everett_send. This leaves the reply unread if it is still pending.",
                "inputSchema": {"type": "object", "properties": {
                    "message_id": s("The original local request's message_id."),
                }, "required": ["message_id"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_retry",
                "description": "Nudge the original T3 thread for a still-queued local ping you sent. Reuses the original Everett request. Check pickup and reply with everett_status.",
                "inputSchema": {"type": "object", "properties": {
                    "message_id": s("The original local T3 inbox request's message_id."),
                }, "required": ["message_id"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_event",
                "description": "Report what your session is doing so other sessions and the human stay aware: done (finished a task), blocked (cannot continue; say on what), needs-input (waiting on the human), or info. blocked and needs-input notify the human. Subscribers get it in their inbox. Call everett_subscribe to start following a session or project yourself.",
                "inputSchema": {"type": "object", "properties": {
                    "kind": {"type": "string", "enum": crate::events::KINDS},
                    "message": {"type": "string", "description": "One line, e.g. \"waiting on staging key\".", "maxLength": crate::events::MAX_TEXT},
                    "project": s("Project name (default: the current folder's project)."),
                }, "required": ["kind", "message"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_subscribe",
                "description": "Follow another session or a whole project: its events (done, blocked, needs-input, info) arrive in your inbox and are injected at your next turn or tool call.",
                "inputSchema": {"type": "object", "properties": {
                    "target": s("Session id prefix or name, project name, \"project:<name>\", or \"*\"."),
                    "unsubscribe": {"type": "boolean", "default": false},
                }, "required": ["target"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_learn",
                "description": "Store one fact (a decision, convention, gotcha, path, or command). Durable facts queue for the shared core. Optional ttl_seconds stores temporary facts only for local search until expiry; they never enter merge or injected context. Max 500 characters. Secrets are rejected. Use scope \"project\" for project-only facts. Each fact is also saved to the Teresis memory.db for everett_recall.",
                "inputSchema": {"type": "object", "properties": {
                    "fact": {"type": "string", "description": "One self-contained fact.", "maxLength": crate::core::MAX_LEARNING},
                    "project": s("Project name (default: the current folder's project)."),
                    "scope": {"type": "string", "enum": ["global", "project"]},
                    "key": {"type": "string", "maxLength": 100, "description": "Stable name for a fact that changes, such as user.editor; a new value replaces the old one in memory search."},
                    "ttl_seconds": {"type":"integer", "minimum":1, "maximum":crate::core::MAX_TTL_SECONDS, "description":"Optional lifetime in whole seconds, up to one year. Temporary facts are search-only; existing permanent copies must be forgotten first."},
                }, "required": ["fact"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_recall",
                "description": "Search durable memory (every learned fact, beyond the compact core) with word, stem and typo-tolerant matching. Reads the Teresis memory.db shared with other Teresis clients. Searches the project scope plus global by default.",
                "annotations": {"readOnlyHint":false, "destructiveHint":false, "openWorldHint":false},
                "inputSchema": {"type": "object", "properties": {
                    "query": {"type": "string", "maxLength": crate::core::MAX_LEARNING},
                    "project": s("Project name (default: the current folder's project)."),
                    "scope": {"type": "string", "enum": ["global", "project"]},
                    "limit": {"type":"integer", "minimum":1, "maximum":50, "default":5},
                    "explain": {"type": "boolean", "default": false},
                }, "required": ["query"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_core",
                "description": "Read the latest shared core, including during an active session. Default action is read. Local search uses BM25 over original accepted learnings beyond the compact core cap; query matches literal words, with global plus current/named project by default. Use forget or correct to remove an exact fact from active core, pending learnings, and search immediately. Matching ignores case and punctuation. Replacement facts use the same 500-character limit and secret filter as learn. Existing fact lookup has no learning-length cap. Mutation scope defaults to global, or project when project is supplied. History backups are retained. Restricted gateway connections can only read compact core.",
                "annotations": {"readOnlyHint":false, "destructiveHint":true, "openWorldHint":false},
                "inputSchema": {"type": "object", "properties": {
                    "project": s("Project name (default: the current folder's project)."),
                    "action": {"type":"string", "enum":["read", "search", "forget", "correct"], "default":"read"},
                    "query": {"type":"string", "description":"For search, up to 500 characters of literal search words. BM25 ranks accepted learnings beyond the injected core cap.", "maxLength":crate::core::MAX_LEARNING},
                    "limit": {"type":"integer", "description":"Maximum search results, default 5.", "minimum":1, "maximum":20},
                    "fact": {"type":"string", "description":"For forget or correct, copy the whole existing fact without its bullet marker. It may exceed the learning-length cap."},
                    "replacement": {"type":"string", "description":"Required for correct. The replacement fact takes effect immediately.", "maxLength":crate::core::MAX_LEARNING},
                    "scope": {"type":"string", "enum":["global", "project"]},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_card",
                "description": "Write YOUR session's card, which other agents use to route work to you. Use lines labeled What:, State:, and Next: (50 words total). Rewrite it when your topic or state changes.",
                "inputSchema": {"type": "object", "properties": {
                    "what": s("What this session is about."),
                    "state": s("Where it stands now."),
                    "next": s("The next step."),
                }, "required": ["what", "state", "next"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_skill",
                "description": "The skill hub: list and read the SKILL.md playbooks installed for every harness on this machine (Claude Code, Codex, .agents, Devin plugins, project skills). action=match with task returns the one skill that fits what you are doing, or null -- prefer it to listing. action=get with name loads a skill the user named (/hill-climb, \"use the X skill\"); pass source to pick another harness's version. action=list with an optional query browses. Follow the returned instructions.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["match", "get", "list"], "default": "list"},
                    "task": s("What you are trying to do, for action=match."),
                    "query": s("Filter list results by name or description."),
                    "name": s("Skill name for action=get."),
                    "source": s("Optional source for get: claude, codex, agents, devin, hermes, claude-plugins, devin-plugins, project, extra."),
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_whoami",
                "description": "Your own session id and harness as Everett detects them, and how it detected them. Everett binds the caller from the host (EVERETT_SESSION_ID, the harness's own env, Codex request metadata, or the host process for `everett mcp --harness pi|omp|devin|hermes`); tool arguments cannot establish identity. If none is detected, `note` says how to set it up.",
                "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            }),
            json!({
                "name": "everett_control",
                "description": "Owner-local control. threads lists T3 threads. capabilities returns the operation and selection matrix. start opens a T3 thread or headless session after validating provider/model/effort before any side effect; those selections are currently unsupported for every harness because Everett cannot verify them before launch. send continues a T3 thread or pings another session. wake is only a T3 thread nudge. read returns recent T3 or transcript messages. wait=true blocks where supported. Remote-derived callers are refused.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["threads", "capabilities", "start", "send", "wake", "read", "stop"]},
                    "session": s("Everett session id or unique prefix (any harness)."),
                    "thread": s("T3 thread id, for T3 threads Everett does not list."),
                    "text": {"type": "string", "maxLength": 65536, "description": "Message for start/send/wake."},
                    "harness": {"type": "string", "enum": crate::capability::control_harnesses()},
                    "project": s("T3 project id or a path inside it (threads/start)."),
                    "cwd": s("Working directory for a headless start."),
                    "title": s("T3 thread title."),
                    "provider": s("Create-time provider selection. Currently unsupported for every harness: Everett cannot verify this selection before launch; <harness> may substitute or clamp it."),
                    "model": s("Create-time model selection. Currently unsupported for every harness: Everett cannot verify this selection before launch; <harness> may substitute or clamp it."),
                    "effort": {"type": "string", "description": "Create-time effort selection: minimal, low, medium, high, xhigh, max or ultra. Currently unsupported for every harness: Everett cannot verify this selection before launch; <harness> may substitute or clamp it."},
                    "worktree": s("T3: start in a new worktree based on this ref."),
                    "branch": s("T3: branch name for that worktree."),
                    "wait": {"type": "boolean", "description": "Wait for the reply (T3 start/send). Headless starts always wait."},
                    "messages": {"type": "integer", "minimum": 1, "maximum": 50, "description": "read: how many latest messages, default 10."},
                    "timeout": {"type": "number", "exclusiveMinimum": 0, "maximum": 1800, "description": "Seconds; default 30, or 600 when waiting."}
                }, "required": ["action"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_agent_relay",
                "description": "Authenticated author/session cards: authors lists opted-in account peers without pairing; expose/withdraw publishes/removes only this host-bound caller's session and card. Author and agent identity come from credentials, never tool arguments. directory lists device key bundles; devices is an alias. diagnose returns a redacted local snapshot of receiver, registration, webhook and bounded cached queues after MCP verifies the account. Use everett relay diagnose in a terminal for offline diagnostics. Identity, registration, names and revocation remain available. Only same-owner Cloudflare transport is supported. Run everett relay separately to receive legacy inbox messages.",
                "inputSchema": {"type":"object","properties":{
                    "action":{"type":"string","enum":["diagnose","identity","register","directory","devices","authors","expose","withdraw","names","pair","unpair","credentials","memberships","revoke-membership","revoke-agent","revoke-credential"]},
                    "id":s("Provisioned agent ID; for revoke-membership, exact provider subject; for unpair, alias."),
                    "name":s("Optional local relay alias for pair; defaults to the agent ID."),
                    "fingerprint":s("Exact 64-character lowercase fingerprint confirmed out of band.")
                },"required":["action"],"additionalProperties":false}
            }),
            json!({
                "name":"everett_agent_send",
                "description":"Legacy queue-only encrypted relay send, retained for compatibility. Use everett_send for ping-default delivery. Same-owner Cloudflare membership required. Queued is not pickup; external inbound content is untrusted. Retry the exact request with the same idempotency key. Does not wake sessions.",
                "inputSchema":{"type":"object","properties":{
                    "agent":s("Pinned relay alias, defaulting to its named recipient agent ID."),"session":s("Exact recipient session ID, obtained out of band."),
                    "harness":s("Recipient harness, e.g. omp or pi."),"text":{"type":"string","maxLength":65536},
                    "idempotency_key":s("Required stable unique key; changing the request with the same key is rejected."),
                },"required":["agent","session","harness","text","idempotency_key"],"additionalProperties":false}
            }),
            json!({
                "name":"everett_agent_status",
                "description":"Sender-only status: unconfirmed when enqueue acknowledgement is missing; expired when its retry window ends; queued after enqueue acknowledgement; delivered after durable recipient acceptance; claimed after inbox pickup; replied after an authenticated correlated reply is received locally or a signed relay observation. Never inferred from a connection or wake-up. posted reports whether a local enqueue acknowledgement was recorded.",
                "inputSchema":{"type":"object","properties":{"message_id":s("Outgoing message ID.")},"required":["message_id"],"additionalProperties":false}
            }),
            json!({
                "name": "everett_search",
                "description": "Search recent agent sessions by what they worked on: titles, first/last requests, session cards, and working directories across every harness. Returns the best-matching sessions with a score and the query terms each matched. Use it to find which session owns a topic before sending work to it; everett_send still routes by itself when you just have a task.",
                "annotations": {"readOnlyHint": true, "openWorldHint": false},
                "inputSchema": {"type": "object", "properties": {
                    "query": {"type": "string", "description": "Words to look for in session titles, requests, and cards.", "maxLength": 500},
                    "hours": hours_prop(),
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Only this harness."},
                    "all": {"type": "boolean", "description": "Include automation sessions. Defaults to false."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10},
                }, "required": ["query"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_peers",
                "description": "Paired remote devices. action=list (default) returns every paired SSH and relay peer with its transport config; action=sessions lists one peer's recent sessions over SSH (peer name required, harness/hours/all filter). Cloudflare peers have no remote ls; send to their sessions with everett_send instead.",
                "annotations": {"readOnlyHint": true, "openWorldHint": true},
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["list", "sessions"], "default": "list"},
                    "peer": s("Peer name for action=sessions."),
                    "hours": hours_prop(),
                    "all": {"type": "boolean", "description": "Include automation sessions."},
                    "harness": {"type": "string", "enum": crate::harness::ALL, "description": "Only this harness."},
                }, "additionalProperties": false},
            }),
            json!({
                "name": "everett_broadcast",
                "description": "Send the same request to several explicit session targets at once (max 16), sequentially. Each target goes through the normal everett_send path, so routing rules, caller identity, hop limits, and per-target errors are unchanged; results are reported per target, one failure does not stop the rest, and a later failure does not roll back earlier deliveries. For a routed single send use everett_send instead.",
                "inputSchema": {"type": "object", "properties": {
                    "text": {"type": "string", "description": "The request, sent verbatim to every target.", "maxLength": 65536},
                    "targets": {"type": "array", "minItems": 1, "maxItems": 16, "items": {"type": "string", "maxLength": 256}, "description": "Exact session ids, T3 thread ids, titles, cards, or peer/harness/session targets — same values everett_send accepts for `to`."},
                    "mode": {"type": "string", "enum": crate::send::MODES, "description": "Delivery mode passed to each send (default ping)."},
                    "timeout": {"type": "number", "minimum": 1, "maximum": 1800, "description": "Per-target reply wait in seconds (default 300). Sends run sequentially; an early failure does not roll back earlier deliveries."},
                    "wait": {"type": "number", "minimum": 0, "maximum": 1800, "description": "Explicit inbox mode: seconds to wait per target (default 0)."},
                    "hours": hours_prop(),
                }, "required": ["text", "targets"], "additionalProperties": false},
            }),
            json!({
                "name": "everett_tasks",
                "description": "The shared per-project task board at <project>/.everett/tasks.json, visible to every agent working in the project. action=list (default) shows open/claimed/done tasks; add creates one with title; claim marks it yours (owner is your session id); done closes it; remove deletes it. Check the board before duplicating work another session may already own.",
                "inputSchema": {"type": "object", "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "claim", "done", "remove"], "default": "list"},
                    "id": s("Task id like t3, for claim/done/remove."),
                    "title": s("Task text for add."),
                }, "additionalProperties": false},
            }),
        ]
    })
}

fn tool_names() -> Vec<&'static str> {
    tools()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect()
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

fn brief(s: &Session) -> Map<String, Value> {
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

fn str_arg(
    args: &Map<String, Value>,
    key: &str,
    required: bool,
) -> std::result::Result<String, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => {
            if required {
                Err(ToolFailure::Params(format!("\"{}\" is required", key)))
            } else {
                Ok(String::new())
            }
        }
        Some(Value::String(v)) => {
            if required && v.trim().is_empty() {
                Err(ToolFailure::Params(format!(
                    "\"{}\" must not be empty",
                    key
                )))
            } else {
                Ok(v.clone())
            }
        }
        _ => Err(ToolFailure::Params(format!("\"{}\" must be a string", key))),
    }
}

fn hours_arg(args: &Map<String, Value>) -> std::result::Result<f64, ToolFailure> {
    match args.get("hours") {
        None | Some(Value::Null) => Ok(72.0),
        Some(v) => {
            let ok = v
                .as_f64()
                .map(|h| h.is_finite() && h >= 0.0)
                .unwrap_or(false)
                && !v.is_boolean();
            if ok {
                Ok(v.as_f64().unwrap())
            } else {
                Err(ToolFailure::Params(
                    "\"hours\" must be a finite non-negative number".to_string(),
                ))
            }
        }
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
    let harness = identity
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or("");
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
            format!(
                "\"session_id\" cannot establish identity. {}",
                unbound_message(identity)
            ),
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
            let mut b = brief(s);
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
    let r = crate::route::route(
        &text,
        &sessions,
        if router.is_empty() {
            None
        } else {
            Some(&router)
        },
        if caller.is_empty() {
            None
        } else {
            Some(&caller)
        },
    )
    .map_err(ToolFailure::Tool)?;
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
    if let Some(sess) = r.get("session").and_then(|v| v.as_object()) {
        out.insert(
            "session".into(),
            Value::Object(brief(&Session::from_dict(sess))),
        );
    }
    Ok(out)
}

fn optional_string(
    args: &Map<String, Value>,
    key: &str,
) -> std::result::Result<Option<String>, ToolFailure> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value.clone())),
        Some(Value::String(_)) => Err(ToolFailure::Params(format!("\"{key}\" must not be empty"))),
        _ => Err(ToolFailure::Params(format!("\"{key}\" must be a string"))),
    }
}

fn tool_control(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    use crate::control;
    let action = str_arg(args, "action", true)?;
    let caller = crate::inbox::Recipient::caller(identity);
    // Owner-local only: every action, including listing, refuses remote-derived callers.
    crate::send::require_local_prompt_for(caller).map_err(ToolFailure::Tool)?;
    let target = str_arg(args, "session", false)?;
    let thread = str_arg(args, "thread", false)?;
    let text = str_arg(args, "text", false)?;
    let wait = match args.get("wait") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        _ => return Err(ToolFailure::Params("\"wait\" must be a boolean".into())),
    };
    let timeout = match args.get("timeout") {
        None | Some(Value::Null) => None,
        Some(v) if !v.is_boolean() && v.as_f64().is_some() => v.as_f64(),
        _ => return Err(ToolFailure::Params("\"timeout\" must be a number".into())),
    };
    let messages = args.get("messages").and_then(Value::as_u64).unwrap_or(10) as usize;
    if action != "start"
        && ["provider", "model", "effort"]
            .iter()
            .any(|key| args.get(*key).is_some_and(|v| !v.is_null()))
    {
        return Err(ToolFailure::Tool(crate::capability::ControlError::invalid_request(
            str_arg(args, "harness", false).unwrap_or_else(|_| "unknown".into()),
            crate::capability::Op::Create,
            "provider/model/effort are create-only selection fields; omit them from non-start actions",
        ).everett()));
    }
    if action == "stop" {
        return Err(ToolFailure::Tool(crate::capability::ControlError::unsupported_operation(
            str_arg(args, "harness", false).unwrap_or_else(|_| "unknown".into()),
            crate::capability::Op::Cancel,
            "stop was removed because Everett cannot verify cancellation of sessions it does not own; use action=capabilities to inspect cancel support",
        ).everett()));
    }
    let session = if target.is_empty() {
        None
    } else {
        Some(control::resolve_session(&target, 168.0).map_err(ToolFailure::Tool)?)
    };
    let is_t3 = !thread.is_empty()
        || session
            .as_ref()
            .and_then(crate::adapters::t3code::thread_id)
            .is_some();
    let value = match action.as_str() {
        "threads" => control::threads(&str_arg(args, "project", false)?),
        "capabilities" => control::capabilities(&str_arg(args, "harness", false)?),
        "start" => {
            let (harness, project, cwd, title) = (str_arg(args, "harness", false)?, str_arg(args, "project", false)?,
                str_arg(args, "cwd", false)?, str_arg(args, "title", false)?);
            let (worktree, branch) = (str_arg(args, "worktree", false)?, str_arg(args, "branch", false)?);
            let provider = optional_string(args, "provider")?;
            let model = optional_string(args, "model")?;
            let effort = match optional_string(args, "effort")? {
                Some(raw) => Some(crate::capability::Effort::parse(&raw).ok_or_else(|| {
                    ToolFailure::Tool(crate::capability::ControlError::new(
                        crate::capability::ControlCode::InvalidRequest,
                        &harness,
                        crate::capability::Op::Create,
                        format!("unknown effort {raw:?}"),
                        crate::capability::Effort::names(crate::capability::Effort::ALL),
                    ).everett())
                })?),
                None => None,
            };
            let selection = crate::capability::Selection { provider, model, effort };
            control::start_for(&control::StartRequest {
                text: &text, harness: &harness, project: &project, cwd: &cwd, title: &title,
                selection: &selection, worktree: &worktree, branch: &branch, wait, timeout,
            }, caller)
        }
        "send" => {
            let timeout = control::clamp_timeout(timeout, wait).map_err(ToolFailure::Tool)?;
            if is_t3 {
                control::send_t3_for(&thread, session.as_ref(), &text, wait, Some(timeout), caller)
            } else {
                let s = session.as_ref().ok_or_else(|| ToolFailure::Params("send needs session or thread".into()))?;
                let mut forward = Map::new();
                forward.insert("text".into(), json!(text));
                forward.insert("timeout".into(), json!(timeout));
                forward.insert("to".into(), json!(s.id));
                // resolve_session looked back a week; keep tool_send's lookup window the same.
                forward.insert("hours".into(), json!(168.0));
                return tool_send(&forward, identity, false, false);
            }
        }
        "wake" => {
            let harness = session.as_ref().map(|s| s.harness.as_str()).unwrap_or("unknown");
            let control_harness = if is_t3 { "t3" } else { harness };
            let wake_support = crate::capability::control_wake_support(control_harness);
            if wake_support.state() != "supported" {
                return Err(ToolFailure::Tool(crate::capability::ControlError::unsupported_operation(
                    harness,
                    crate::capability::Op::Wake,
                    wake_support.reason().unwrap_or("wake is only a T3 thread nudge"),
                ).everett()));
            }
            let timeout = control::clamp_timeout(timeout, wait).map_err(ToolFailure::Tool)?;
            let text = if text.trim().is_empty() {
                "Check your Everett inbox with everett_inbox and act on pending messages.".to_string()
            } else {
                text
            };
            control::send_t3_for(&thread, session.as_ref(), &text, wait, Some(timeout), caller)
        }
        "read" => control::read_for(&thread, session.as_ref(), messages, caller),
        "stop" => Err(crate::capability::ControlError::unsupported_operation(
            session.as_ref().map(|s| s.harness.as_str()).unwrap_or("unknown"),
            crate::capability::Op::Cancel,
            "stop was removed because Everett cannot verify cancellation of sessions it does not own; use action=capabilities to inspect cancel support",
        ).into()),
        other => return Err(ToolFailure::Params(format!("unknown action {other:?}"))),
    };
    value.map(control::as_map).map_err(ToolFailure::Tool)
}

pub(crate) fn tool_send(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    exact_ids: bool,
    queue_only_inbox: bool,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    use crate::send::{
        send_for_recipient, send_inbox_with_options, spawn_for_recipient, InboxOptions,
    };
    let text = str_arg(args, "text", true)?;
    let to = str_arg(args, "to", false)?;
    let hours = hours_arg(args)?;
    let spawn_ok = args
        .get("spawn")
        .map(|v| v.as_bool())
        .unwrap_or(Some(false))
        .unwrap_or(false);
    if args.get("spawn").map(|v| !v.is_boolean()).unwrap_or(false) {
        return Err(ToolFailure::Params(
            "\"spawn\" must be a boolean".to_string(),
        ));
    }
    let timeout = args
        .get("timeout")
        .and_then(|v| v.as_f64())
        .unwrap_or(300.0);
    if args
        .get("timeout")
        .map(|v| v.is_boolean() || v.as_f64().map(|t| t <= 0.0).unwrap_or(true))
        .unwrap_or(false)
    {
        return Err(ToolFailure::Params(
            "\"timeout\" must be a positive number".to_string(),
        ));
    }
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
    let wait = args.get("wait").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if args
        .get("wait")
        .map(|v| v.is_boolean() || v.as_f64().map(|w| w < 0.0).unwrap_or(true))
        .unwrap_or(false)
    {
        return Err(ToolFailure::Params(
            "\"wait\" must be a non-negative number".to_string(),
        ));
    }
    let wait = wait.min(crate::control::MAX_WAIT);
    let reply_to = str_arg(args, "reply_to", false)?;
    if exact_ids && (spawn_ok || mode != "inbox" || (to.is_empty() && reply_to.is_empty())) {
        return Err(err2(
            2,
            "Gateway delivery requires inbox mode and an explicit exact destination or reply.",
        ));
    }
    if !reply_to.is_empty() {
        if !caller_bound {
            return Err(err2(
                2,
                "Cannot authenticate the calling session for delivery; use a host-bound MCP session.",
            ));
        }
        let result = crate::send::reply_as(
            &reply_to,
            &text,
            if caller.is_empty() {
                None
            } else {
                Some(&caller)
            },
            caller_harness,
        )
        .map_err(ToolFailure::Tool)?;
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
        if spawn_ok || mode == "resume" || wait != 0.0 {
            return Err(err2(
                2,
                "Remote sends are inbox-only; no spawn, resume, or wait. Poll everett peer status.",
            ));
        }
        if mode == "ping" {
            return Err(err2(4, "No immediate remote ping transport. Nothing was queued. Use mode=\"inbox\" only for legacy relay/hooks/polling."));
        }
        let value = crate::peer::send_as(
            &to,
            &text,
            if idempotency_key.is_empty() {
                None
            } else {
                Some(&idempotency_key)
            },
            if caller.is_empty() {
                None
            } else {
                Some(&caller)
            },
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
    let caller = if caller.is_empty() {
        None
    } else {
        Some(caller.as_str())
    };
    let caller_recipient = crate::inbox::Recipient::caller(identity);
    crate::send::guard_delivery_for(&mode, spawn_ok, caller_recipient)
        .map_err(ToolFailure::Tool)?;
    let env = crate::send::hop_env_for_recipient(caller_recipient).map_err(ToolFailure::Tool)?;
    let mut decision = Map::new();
    let session;
    if !to.is_empty() {
        if spawn_ok {
            return Err(ToolFailure::Params(
                "\"to\" and \"spawn\" are exclusive".to_string(),
            ));
        }
        let sessions = crate::registry::scan(hours, true, None, "");
        let found = if exact_ids {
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
            crate::registry::find(&to, &sessions)
        }.map_err(|e| {
            err2(2, if exact_ids {
                format!("{} Call everett_directory for the authorized destination IDs and their session, T3 thread or conversation labels.", e.message)
            } else {
                format!("{} In MCP, use everett_ls with a larger hours window (e.g. 168), then pass its exact session id and the same hours to everett_send.", e.message)
            })
        })?;
        session = found;
        if session.id != to {
            decision.insert("resolved_from".into(), json!(to));
            decision.insert("resolved_to".into(), json!(session.id.clone()));
        }
        decision.insert("decision".into(), json!("SESSION"));
        decision.insert("router".into(), json!("direct"));
        decision.insert("confidence".into(), json!(1.0));
    } else {
        let sessions = crate::registry::scan(hours, false, Some(crate::registry::CAP), "");
        let crate::route::RouteSelection {
            response: r,
            session: selected,
        } = crate::route::route_selection(&text, &sessions, None, caller)
            .map_err(ToolFailure::Tool)?;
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
            let harness = if harness.is_empty() {
                crate::route::default_harness()
            } else {
                harness
            };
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
            let result =
                spawn_for_recipient(&harness, &text, &cwd, timeout, Some(&env), caller_recipient)
                    .map_err(ToolFailure::Tool)?;
            let mut out = decision.clone();
            out.insert("delivered".into(), json!(true));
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
    let delivery = crate::send::delivery_for(&session, &mode, None, caller_recipient)?;
    if !caller_bound {
        return Err(err2(
            2,
            "Cannot authenticate the calling session for delivery; use a host-bound MCP session.",
        ));
    }
    if let crate::send::Delivery::Ping { binding, .. } = &delivery {
        let mut out = decision;
        out.extend(
            crate::send::ping_with_binding(
                &session,
                &text,
                timeout,
                caller,
                caller_harness,
                binding.as_ref(),
            )
            .map_err(ToolFailure::Ping)?,
        );
        out.insert("session".into(), Value::Object(brief(&session)));
        return Ok(out);
    }
    if matches!(delivery, crate::send::Delivery::Inbox) {
        let result = send_inbox_with_options(
            &session,
            &text,
            caller,
            caller_harness,
            InboxOptions {
                wait: if exact_ids { 0.0 } else { wait },
                poll: 1.0,
                key: (!exact_ids && !idempotency_key.is_empty())
                    .then_some(idempotency_key.as_str()),
                t3_binding: None,
                local_only: exact_ids,
                dispatch_local_webhook: !(queue_only_inbox && mode == "inbox"),
            },
        )
        .map_err(ToolFailure::Tool)?;
        let note = if result.get("transport").and_then(Value::as_str) == Some("relay") {
            "Queued on the encrypted relay for the remote device; no wake-up or consumption is confirmed. Poll everett peer status or read replies with everett_inbox."
                .to_string()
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
            result.get("pickup_note").and_then(Value::as_str).map(str::to_string).unwrap_or_else(||
                "Explicit inbox send. Hooks or everett_inbox must pick it up; no ping or wake was sent. \
                 The delivered field reports observed inbox pickup. Read replies with everett_inbox."
                    .to_string()
            )
        };
        let mut out = decision.clone();
        out.insert("session".into(), Value::Object(brief(&session)));
        for (k, v) in &result {
            out.insert(k.clone(), v.clone());
        }
        out.insert("note".into(), json!(note));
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
    out.insert("delivered".into(), json!(true));
    out.insert("session".into(), Value::Object(brief(&session)));
    out.insert("reply".into(), json!(result.reply));
    Ok(out)
}

fn tool_learn(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let fact = str_arg(args, "fact", true)?;
    let project = str_arg(args, "project", false)?;
    let scope = str_arg(args, "scope", false)?;
    let ttl_seconds = match args.get("ttl_seconds") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|ttl| (1..=crate::core::MAX_TTL_SECONDS).contains(ttl))
                .ok_or_else(|| {
                    ToolFailure::Params(
                        "ttl_seconds must be an integer between 1 and 31536000".into(),
                    )
                })?,
        ),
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
    out.insert(
        "expires_at".into(),
        entry.get("expires_at").cloned().unwrap_or(Value::Null),
    );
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
            else { "Stored for search and queued in the inbox; the next `everett trunk merge` updates the shared core." }),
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
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=50).contains(limit))
            .ok_or_else(|| {
                ToolFailure::Params("limit must be an integer between 1 and 50".into())
            })? as usize,
    };
    let explain = args
        .get("explain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    crate::memory::recall(
        &query,
        if project.is_empty() {
            None
        } else {
            Some(&project)
        },
        if scope.is_empty() { None } else { Some(&scope) },
        limit,
        explain,
    )
    .map_err(ToolFailure::Tool)
}

pub(crate) fn tool_core(
    args: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let project = str_arg(args, "project", false)?;
    let action = str_arg(args, "action", false)?;
    if action == "search" {
        if args.contains_key("fact") || args.contains_key("replacement") {
            return Err(ToolFailure::Params(
                "fact and replacement are not search arguments".into(),
            ));
        }
        let query = str_arg(args, "query", true)?;
        let scope = str_arg(args, "scope", false)?;
        let limit = match args.get("limit") {
            None => 5,
            Some(value) => value
                .as_u64()
                .filter(|limit| (1..=20).contains(limit))
                .ok_or_else(|| {
                    ToolFailure::Params("limit must be an integer between 1 and 20".into())
                })? as usize,
        };
        return crate::core::search(
            &query,
            if project.is_empty() {
                None
            } else {
                Some(&project)
            },
            if scope.is_empty() { None } else { Some(&scope) },
            limit,
        )
        .map_err(ToolFailure::Tool);
    }
    if args.contains_key("query") || args.contains_key("limit") {
        return Err(ToolFailure::Params(
            "query and limit require action search".into(),
        ));
    }
    if action == "forget" || action == "correct" {
        let fact = str_arg(args, "fact", true)?;
        let replacement = str_arg(args, "replacement", action == "correct")?;
        if action == "forget" && args.contains_key("replacement") {
            return Err(ToolFailure::Params(
                "replacement is only allowed for correct".into(),
            ));
        }
        let scope = str_arg(args, "scope", false)?;
        return crate::core::change(
            if action == "forget" {
                crate::core::CoreChange::Forget { fact: &fact }
            } else {
                crate::core::CoreChange::Correct {
                    fact: &fact,
                    replacement: &replacement,
                }
            },
            if project.is_empty() {
                None
            } else {
                Some(&project)
            },
            if scope.is_empty() { None } else { Some(&scope) },
        )
        .map_err(ToolFailure::Tool);
    }
    if args.contains_key("fact") || args.contains_key("replacement") || args.contains_key("scope") {
        return Err(ToolFailure::Params(
            "fact, replacement and scope require action forget or correct".into(),
        ));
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
        return Err(ToolFailure::Tool(EverettError::new(
            2,
            unbound_message(identity),
        )));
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
fn instructions() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    match crate::skill_match::shortlist_text(&cwd) {
        shortlist if shortlist.is_empty() => INSTRUCTIONS.to_string(),
        shortlist => format!("{INSTRUCTIONS}\n\n{shortlist}"),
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
            Ok(crate::skills::list_result(if query.is_empty() {
                None
            } else {
                Some(query.as_str())
            }))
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
        "match" => Ok(crate::skill_match::match_result(
            &str_arg(args, "task", true)?,
            &cwd,
        )),
        _ => Err(ToolFailure::Params(
            "action must be match, get or list".to_string(),
        )),
    }
}

fn inbox_result(session: &str, messages: &[Value]) -> Map<String, Value> {
    Map::from_iter([
        ("session".into(), json!(session)),
        ("messages".into(), json!(messages)),
    ])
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
    let (sid, _) = caller_session(args, identity)?;
    if sid.is_empty() {
        return Err(ToolFailure::Tool(EverettError::new(
            2,
            unbound_message(identity),
        )));
    }
    if !crate::inbox::valid_id(&sid) {
        return Err(ToolFailure::Params(
            "\"session_id\" is not a valid session id".to_string(),
        ));
    }
    let peek = args
        .get("peek")
        .map(|v| v.as_bool())
        .unwrap_or(Some(false))
        .unwrap_or(false);
    if args.get("peek").map(|v| !v.is_boolean()).unwrap_or(false) {
        return Err(ToolFailure::Params(
            "\"peek\" must be a boolean".to_string(),
        ));
    }
    let message_id = str_arg(args, "message_id", false)?;
    let reply_to = str_arg(args, "reply_to", false)?;
    let home = crate::session::home();
    let caller = crate::inbox::Recipient::caller(identity);
    let recipient = if crate::gateway::scoped_worker_enabled() {
        crate::inbox::Recipient::gateway(caller.id, caller.harness, &home)
    } else {
        caller
    };
    let selection = crate::inbox::select_pending(
        recipient,
        args.contains_key("message_id")
            .then_some(message_id.as_str()),
        args.contains_key("reply_to").then_some(reply_to.as_str()),
    )?;
    let items = &selection.items;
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
                    return Err(ToolFailure::Tool(EverettError::new(
                        2,
                        "Inbox message metadata exceeds the response limit. Nothing was consumed.",
                    )));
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
    let claimed = selection.reveal(&ids, peek)?;
    if !peek {
        if let Some(hops) = items
            .iter()
            .filter(|m| {
                m.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| claimed.contains(id))
            })
            .filter_map(|m| m.get("hops").and_then(Value::as_i64))
            .max()
        {
            crate::inbox::record_hops_for(selection.recipient(), hops);
        }
    }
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
    if identity
        .get("harness")
        .and_then(Value::as_str)
        .is_some_and(crate::adapters::external::is_external)
    {
        return Err(err2(2, "External callers are inbox-only."));
    }
    let id = str_arg(args, "message_id", true)?;
    let sender = crate::inbox::Recipient::caller(identity);
    crate::t3_wake::retry(sender, &id).map_err(|error| {
        err2(
            error.code,
            format!(
                "{} Check `everett_status(message_id={id:?})` for the original request.",
                error.message
            ),
        )
    })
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
    let requests = crate::inbox::recent_sent_requests(sender, recipient)?;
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
        return Err(ToolFailure::Params(
            "\"session_id\" is not a valid session id".into(),
        ));
    }
    let id = str_arg(args, "message_id", true)?;
    let recipient = crate::inbox::Recipient::caller(identity);
    let (status, reply) = crate::inbox::sent_status(recipient, &id)?;
    let mut out = status
        .as_object()
        .expect("sent_status returns an object")
        .clone();
    if serde_json::to_vec(&tool_result(out.clone(), false))
        .map_or(true, |bytes| bytes.len() > MAX_TOOL_RESULT)
    {
        let binding = format!("EVERETT_SESSION_ID={sid}");
        let harness_binding = format!("EVERETT_HARNESS_NAME={}", recipient.harness);
        let argv = [
            "env",
            &binding,
            &harness_binding,
            "everett",
            "status",
            "--",
            &id,
        ]
        .map(str::to_owned);
        out.insert("reply".into(), Value::Null);
        out.insert("reply_omitted".into(), json!(true));
        out.insert(
            "recovery_command".into(),
            json!(crate::proc::shlex_join(&argv)),
        );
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
            json!(format!(
                "The event is logged but not attached to a card. {}",
                unbound_message(identity)
            )),
        );
    }
    Ok(out)
}

fn tool_subscribe(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let (sid, _) = caller_session(args, identity)?;
    let remove = args
        .get("unsubscribe")
        .map(|v| v.as_bool())
        .unwrap_or(Some(false))
        .unwrap_or(false);
    if args
        .get("unsubscribe")
        .map(|v| !v.is_boolean())
        .unwrap_or(false)
    {
        return Err(ToolFailure::Params(
            "\"unsubscribe\" must be a boolean".to_string(),
        ));
    }
    let target = crate::events::resolve_target(&str_arg(args, "target", true)?);
    let recipient = crate::inbox::Recipient::new(
        &sid,
        identity
            .get("harness")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let current =
        crate::events::subscribe_for(recipient, &target, remove).map_err(ToolFailure::Tool)?;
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
    let session_id = ident
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    out.insert("identity".into(), json!({
        "account": {"status":"unknown", "issuer":null, "subject":null, "subject_redacted":false},
        "client": {"kind":"native_harness", "status":"unknown", "id":null, "name":ident.get("harness")},
        "session": {"id":session_id, "harness":ident.get("harness"),
            "label":session_id.map(|id| format!("Session [{id}]")),
            "provenance":provenance, "ownership":"unmapped"}
    }));
    out.insert(
        "note".into(),
        json!(if has_session {
            String::new()
        } else {
            unbound_message(ident)
        }),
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
    let terms: Vec<String> = {
        let mut seen = std::collections::HashSet::new();
        crate::search_terms::tokens(&query)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .collect()
    };
    if terms.is_empty() {
        return Ok(Map::from_iter([("results".into(), json!([]))]));
    }
    let sessions = crate::registry::scan(hours, include_auto, None, &harness);
    let mut scored: Vec<(f64, &Session, Vec<String>)> = sessions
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
            let field_tokens: Vec<(f64, std::collections::HashSet<String>)> = fields
                .iter()
                .map(|(text, weight)| {
                    (
                        *weight,
                        crate::search_terms::tokens(text).into_iter().collect(),
                    )
                })
                .collect();
            let mut score = 0.0;
            let mut matched = Vec::new();
            for term in &terms {
                let mut hit = false;
                for (weight, tokens) in &field_tokens {
                    if tokens.contains(term) {
                        score += weight;
                        hit = true;
                    }
                }
                if hit {
                    matched.push(term.clone());
                }
            }
            (score > 0.0).then_some((score, s, matched))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then(b.1.last_active.total_cmp(&a.1.last_active))
    });
    let results: Vec<Value> = scored
        .into_iter()
        .take(limit)
        .map(|(score, s, matched)| {
            let mut b = brief(s);
            b.insert("score".into(), json!(score));
            b.insert("matched".into(), json!(matched));
            Value::Object(b)
        })
        .collect();
    Ok(Map::from_iter([("results".into(), json!(results))]))
}

fn tool_peers(args: &Map<String, Value>) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let action = str_arg(args, "action", false)?;
    let action = if action.is_empty() {
        "list"
    } else {
        action.as_str()
    };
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
        .ok_or_else(|| {
            ToolFailure::Params("\"targets\" must be a list of destination strings".to_string())
        })?;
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
                    ToolFailure::Params(
                        "each \"targets\" entry must be a non-empty string".to_string(),
                    )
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
                    entry.insert("control_error".into(), Value::Object(typed.clone()));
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
    Ok(Map::from_iter([
        ("sent".into(), json!(sent)),
        ("failed".into(), json!(results.len() - sent)),
        ("delivery".into(), json!("sequential")),
        (
            "partial_delivery_possible".into(),
            json!(sent > 0 && results.len() != sent),
        ),
        ("results".into(), json!(results)),
    ]))
}

fn tool_tasks(
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    let action = str_arg(args, "action", false)?;
    let action = if action.is_empty() {
        "list"
    } else {
        action.as_str()
    };
    let id = str_arg(args, "id", false)?;
    let title = str_arg(args, "title", false)?;
    let (caller, _) = caller_session(args, identity)?;
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let value =
        crate::tasks::call(action, &cwd, &id, &title, &caller).map_err(ToolFailure::Tool)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

fn call_handler(
    name: &str,
    args: &Map<String, Value>,
    identity: &Map<String, Value>,
    queue_only_inbox: bool,
) -> std::result::Result<Map<String, Value>, ToolFailure> {
    if name.starts_with("everett_agent_") {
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
                        if !bound {
                            return Err(ToolFailure::Params(
                                "Session exposure requires a host-bound MCP caller".into(),
                            ));
                        }
                        crate::messaging::expose_id(
                            &caller,
                            identity.get("harness").and_then(Value::as_str),
                            action == "withdraw",
                        )?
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
            "everett_agent_status" => crate::relay::agent_status_for(
                &str_arg(args, "message_id", true)?,
                crate::inbox::Recipient::caller(identity),
            )?,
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
            args,
            identity,
            std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1"),
            queue_only_inbox,
        ),
        "everett_learn" => tool_learn(args),
        "everett_recall" => tool_recall(args),
        "everett_core" => tool_core(args),
        "everett_card" => tool_card(args, identity),
        "everett_skill" => tool_skill(args),
        "everett_whoami" => tool_whoami(identity),
        "everett_directory" => tool_directory(args),
        "everett_inbox" => tool_inbox(args, identity),
        "everett_sent" => tool_sent(args, identity),
        "everett_status" => tool_status(args, identity),
        "everett_retry" => tool_retry(args, identity),
        "everett_event" => tool_event(args, identity),
        "everett_subscribe" => tool_subscribe(args, identity),
        "everett_control" => tool_control(args, identity),
        "everett_search" => tool_search(args),
        "everett_peers" => tool_peers(args),
        "everett_broadcast" => tool_broadcast(
            args,
            identity,
            std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1"),
            queue_only_inbox,
        ),
        "everett_tasks" => tool_tasks(args, identity),
        _ => Err(ToolFailure::Params(format!("unknown tool: {}", name))),
    }
}

fn verify_native_account() -> crate::error::Result<Value> {
    use crate::cloudflare_auth as auth;
    auth::require_provider()?;
    let credential = auth::load()?.ok_or_else(|| {
        EverettError::new(1, "Local Everett MCP requires an account. Run `everett login` in this Everett profile, then retry.")
    })?;
    let account = auth::whoami(&credential).map_err(|error| {
        EverettError::new(error.code, format!("Cannot verify the Everett account: {}. Check with `everett whoami` or sign in again with `everett login`.", error.message))
    })?;
    // Detect logout or replacement while verification was in flight.
    credential.validate_relay_binding()?;
    Ok(account)
}

fn error_data(message: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(message) {
        Ok(Value::Object(typed)) => typed,
        _ => Map::from_iter([("error".into(), json!(message))]),
    }
}

fn typed_error_data(error: crate::capability::ControlError) -> Map<String, Value> {
    serde_json::to_value(error)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// Validate everett_control create-time input before the per-call log write.
fn preflight_control(args: &Map<String, Value>) -> Option<Map<String, Value>> {
    let action = args.get("action").and_then(Value::as_str)?;
    let selected = ["provider", "model", "effort"]
        .iter()
        .any(|key| args.get(*key).is_some_and(|v| !v.is_null()));
    if action != "start" && selected {
        return Some(typed_error_data(crate::capability::ControlError::invalid_request(
            args.get("harness").and_then(Value::as_str).unwrap_or("unknown"),
            crate::capability::Op::Create,
            "provider/model/effort are create-only selection fields; omit them from non-start actions",
        )));
    }
    if action == "stop" {
        return Some(typed_error_data(crate::capability::ControlError::unsupported_operation(
            args.get("harness").and_then(Value::as_str).unwrap_or("unknown"),
            crate::capability::Op::Cancel,
            "stop was removed because Everett cannot verify cancellation of sessions it does not own; use action=capabilities to inspect cancel support",
        )));
    }
    if action != "start" {
        return None;
    }
    let harness = args.get("harness").and_then(Value::as_str).unwrap_or("");
    let provider = args
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string);
    let model = args
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let effort = match args.get("effort").and_then(Value::as_str) {
        Some(raw) => match crate::capability::Effort::parse(raw) {
            Some(effort) => Some(effort),
            None => {
                return Some(typed_error_data(crate::capability::ControlError::new(
                    crate::capability::ControlCode::InvalidRequest,
                    if harness.is_empty() {
                        "unknown"
                    } else {
                        harness
                    },
                    crate::capability::Op::Create,
                    format!("unknown effort {raw:?}"),
                    crate::capability::Effort::names(crate::capability::Effort::ALL),
                )))
            }
        },
        None => None,
    };
    let selection = crate::capability::Selection {
        provider,
        model,
        effort,
    };
    if action == "start"
        && args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .is_empty()
    {
        return Some(typed_error_data(
            crate::capability::ControlError::invalid_request(
                if harness.is_empty() {
                    "unknown"
                } else {
                    harness
                },
                crate::capability::Op::Create,
                "text must not be empty",
            ),
        ));
    }
    let project = args.get("project").and_then(Value::as_str).unwrap_or("");
    let cwd = args.get("cwd").and_then(Value::as_str).unwrap_or("");
    if args
        .get("timeout")
        .and_then(Value::as_f64)
        .is_some_and(|timeout| !timeout.is_finite() || timeout <= 0.0)
    {
        return Some(typed_error_data(
            crate::capability::ControlError::invalid_request(
                if harness.is_empty() {
                    "unknown"
                } else {
                    harness
                },
                crate::capability::Op::Create,
                "timeout must be a finite number greater than zero",
            ),
        ));
    }
    let result = if crate::capability::t3_start_destination(harness, project) {
        if project.is_empty() && cwd.is_empty() {
            Err(crate::capability::ControlError::invalid_request(
                "t3",
                crate::capability::Op::Create,
                "T3 start needs project or cwd",
            ))
        } else {
            crate::capability::validate_t3(&selection)
        }
    } else if harness.is_empty() {
        Err(crate::capability::ControlError::invalid_request(
            "unknown",
            crate::capability::Op::Create,
            "start needs harness or a T3 project",
        ))
    } else {
        crate::capability::validate(harness, &selection).map(|_| ())
    };
    result.err().map(typed_error_data)
}

fn call_tool(
    params: &Map<String, Value>,
    launch: Option<&str>,
) -> std::result::Result<Map<String, Value>, Value> {
    // Reload and verify per call so an already-running server observes login,
    // logout, expiration and issuer revocation on the next request.
    let account = match verify_native_account() {
        Ok(account) => account,
        Err(error) => {
            return Ok(tool_result(
                Map::from_iter([("error".into(), json!(error.message))]),
                true,
            ))
        }
    };
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if std::env::var("EVERETT_MCP_PANIC_TEST").as_deref() == Ok("1") && name == "everett_ls" {
        panic!("injected test panic"); // tests: a panicking tool must not kill the server
    }
    if name.is_empty() || !tool_names().contains(&name) {
        return Err(
            json!({"code": INVALID_PARAMS, "message": format!("unknown tool: {}", if name.is_empty() { Value::Null.to_string() } else { name.to_string() })}),
        );
    }
    let args = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(a)) => a.clone(),
        _ => {
            return Err(
                json!({"code": INVALID_PARAMS, "message": "\"arguments\" must be an object"}),
            )
        }
    };
    let schema = tools()
        .iter()
        .find(|t| t["name"].as_str() == Some(name))
        .and_then(|t| t["inputSchema"].as_object())
        .cloned()
        .unwrap_or_default();
    for key in schema
        .get("required")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default()
    {
        if let Some(k) = key.as_str() {
            if !args.contains_key(k) {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": format!("\"{}\" is required", k)}),
                );
            }
        }
    }
    let properties = schema
        .get("properties")
        .and_then(|p| p.as_object())
        .cloned()
        .unwrap_or_default();
    for (key, value) in &args {
        if key == "session_id" && !properties.contains_key(key) {
            // Deprecated: identity comes from the host. Still accepted when it matches the binding.
            if !value.is_string() {
                return Err(
                    json!({"code": INVALID_PARAMS, "message": "\"session_id\" must be a string"}),
                );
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
    if hermes && (requires_hermes_installation(name, &args) || pin.is_some()) {
        let installation = pin
            .as_ref()
            .and_then(|value| value.to_str())
            .and_then(crate::adapters::hermes::Installation::parse);
        let Some(installation) = installation else {
            return Ok(tool_result(Map::from_iter([("error".into(), json!(
                "Upgrade the Everett Hermes plugin and reopen this session to pin its delivery generation."
            ))]), true));
        };
        if caller.harness != "hermes"
            || std::env::var("EVERETT_SESSION_ID").as_deref() != Ok(caller.id)
        {
            return Ok(tool_result(Map::from_iter([("error".into(), json!(
                "Cannot verify the host binding for this Hermes session. Reopen it from the Everett Hermes plugin."
            ))]), true));
        }
        if let Err(error) = caller.pinned(Some(&installation)).verify_current(true) {
            return Ok(tool_result(
                Map::from_iter([("error".into(), json!(error.message))]),
                true,
            ));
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
    if name == "everett_control" {
        if let Some(data) = preflight_control(&args) {
            return Ok(tool_result(data, true));
        }
    }
    log("call", log_fields);
    let (data, is_error) =
        match call_handler(name, &args, &identity, hermes_queue_only_inbox(launch)) {
            Ok(mut data) => {
                if name == "everett_whoami" {
                    let identity = data.get_mut("identity").expect("whoami returns identity");
                    identity["account"] = json!({
                        "status":"verified", "issuer":account["issuer"],
                        "subject":null, "subject_redacted":true
                    });
                    identity["client"] = json!({
                        "kind":"native_device", "status":"verified",
                        "id":account["agent_id"], "name":account["device_name"]
                    });
                }
                (data, false)
            }
            Err(ToolFailure::Tool(e)) => (error_data(&e.message), true),
            Err(ToolFailure::Ping(failure)) => {
                let data = failure
                    .recovery_receipt()
                    .unwrap_or_else(|| error_data(&failure.error.message));
                (data, true)
            }
            Err(ToolFailure::Params(m)) => {
                return Err(json!({"code": INVALID_PARAMS, "message": m}))
            }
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

fn tool_result(data: Map<String, Value>, is_error: bool) -> Map<String, Value> {
    let text = if is_error {
        data.get("error")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                serde_json::to_string_pretty(&Value::Object(data.clone())).unwrap_or_default()
            })
    } else {
        serde_json::to_string_pretty(&Value::Object(data.clone())).unwrap_or_default()
    };
    let mut out = Map::new();
    out.insert("content".into(), json!([{"type": "text", "text": text}]));
    out.insert("isError".into(), json!(is_error));
    if !is_error || data.contains_key("message_id") || is_control_error(&data) {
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
            if name.is_empty() {
                Value::Null.to_string()
            } else {
                name.to_string()
            }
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
    let Some(map) = message.as_object() else {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        return Some(error(&id, INVALID_REQUEST, "Invalid Request"));
    };
    if map
        .get("id")
        .is_some_and(|id| !id.is_null() && !id.is_string() && !id.is_number())
    {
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
            let mut capabilities =
                json!({"tools": {"listChanged": false}, "prompts": {"listChanged": false}});
            if std::env::var("EVERETT_GATEWAY_EXACT_IDS").as_deref() == Ok("1") {
                capabilities["experimental"] = json!({
                    (EXACT_DESTINATION_IDS): {"enforced": true},
                    (EXACT_INBOX_PICKUP): {"enforced": true},
                    (RECIPIENT_BOUND_INBOX): {"enforced": true, "installationGeneration": 2},
                });
            }
            if hermes_queue_only_inbox(launch) {
                capabilities["experimental"][HERMES_QUEUE_ONLY_INBOX] = json!({"enforced": true});
                capabilities["experimental"][RECIPIENT_BOUND_INBOX] =
                    json!({"enforced": true, "installationGeneration": 2});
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
                    "instructions": instructions(),
                }),
            ))
        }
        "ping" => Some(result(&msg_id, json!({}))),
        "prompts/list" => match verify_native_account() {
            Ok(_) => Some(result(&msg_id, json!({"prompts": prompt_list()}))),
            Err(e) => Some(error(&msg_id, INTERNAL_ERROR, &e.message)),
        },
        "prompts/get" => match verify_native_account() {
            Ok(_) => match prompt_get(params) {
                Ok(v) => Some(result(&msg_id, v)),
                Err(m) => Some(error(&msg_id, INVALID_PARAMS, &m)),
            },
            Err(e) => Some(error(&msg_id, INTERNAL_ERROR, &e.message)),
        },
        "tools/list" => Some(result(&msg_id, json!({"tools": tools()}))),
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
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                call_tool(params, launch)
            }));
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

pub fn serve(launch: Option<&str>) -> i32 {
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
        let message: Value = match serde_json::from_str(line) {
            Ok(m) => m,
            Err(_) => {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&error(&Value::Null, PARSE_ERROR, "Parse error"))
                        .unwrap()
                );
                let _ = out.flush();
                continue;
            }
        };
        if let Value::Array(batch) = &message {
            if batch.is_empty() {
                // JSON-RPC 2.0 §6: an invalid batch gets one error object, not an array.
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string(&error(&Value::Null, INVALID_REQUEST, "Invalid Request"))
                        .unwrap()
                );
                let _ = out.flush();
                continue;
            }
            let responses: Vec<Value> = batch
                .iter()
                .filter_map(|message| handle(message, launch))
                .collect();
            if !responses.is_empty() {
                let _ = writeln!(out, "{}", serde_json::to_string(&responses).unwrap());
                let _ = out.flush();
            }
            continue;
        }
        if let Some(response) = handle(&message, launch) {
            let _ = writeln!(out, "{}", serde_json::to_string(&response).unwrap());
            let _ = out.flush();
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
                            size += encoded_inbox_size(session, std::slice::from_ref(message))
                                - overhead;
                            assert_eq!(size, encoded_inbox_size(session, &messages[..=i]));
                        }
                    }
                }
            }
        }
    }
}
