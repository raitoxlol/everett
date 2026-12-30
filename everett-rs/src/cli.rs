//! CLI commands: thin shell over the store/parsing layer. Everything user-visible
//! (text, json, exit code) happens here; the modules it calls stay pure of stdout.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use serde_json::{json, Map, Value};
use unicode_truncate::{Alignment, UnicodeTruncateStr};

use crate::session::{now, project_label, Session};

/// Keep the exit code and diagnostic identical across text and JSON output.
pub fn report<T>(result: crate::error::Result<T>, render: impl FnOnce(T)) -> i32 {
    match result {
        Ok(value) => {
            render(value);
            0
        }
        Err(error) => {
            eprintln!("everett: {error}");
            error.code
        }
    }
}

pub fn cmd_external_add(id: &str, harness: &str, title: &str, cwd: &str, device: Option<&str>, replace: bool) -> i32 {
    match crate::adapters::external::register(id, harness, title, cwd, device, replace) {
        Ok(record) => {
            println!("{}", serde_json::to_string(&record).unwrap());
            0
        }
        Err(error) => {
            eprintln!("everett.external: {error}");
            2
        }
    }
}

pub fn cmd_external_list() -> i32 {
    println!("{}", serde_json::to_string(&crate::adapters::external::records()).unwrap());
    0
}

pub fn cmd_external_remove(id: &str) -> i32 {
    match crate::adapters::external::remove(id) {
        Ok(()) => {
            println!("Removed registration {id}. Its inbox is retained.");
            0
        }
        Err(error) => {
            eprintln!("everett.external: {error}");
            2
        }
    }
}

pub const ROUTERS: [&str; 2] = ["local", "jev"];

#[derive(clap::Args)]
pub struct SendArgs {
    text: String,
    /// retry an explicit --mode inbox send without posting twice (local: use a full session ID)
    #[arg(long)]
    idempotency_key: Option<String>,
    #[arg(long)]
    json: bool,
    /// preview the transport or resume command without sending or queueing
    #[arg(long)]
    dry_run: bool,
    /// maximum wait for the session reply in seconds
    #[arg(long, default_value_t = 120.0)]
    timeout: f64,
    #[arg(long, value_parser = ROUTERS)]
    router: Option<String>,
    /// copy local:HARNESS/SESSION from everett ls, or use an ID prefix, T3 thread ID, card name, project, or unique Hermes profile
    #[arg(long, value_name = "SESSION")]
    to: Option<String>,
    /// when routing says NEW, start a new headless session
    #[arg(long)]
    spawn: bool,
    /// directory for --spawn
    #[arg(long)]
    dir: Option<String>,
    /// harness for --spawn (default: config default_harness, else claude)
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(crate::harness::SPAWNABLE.to_vec()))]
    harness: Option<String>,
    /// ping can fall back to the local inbox. Use --mode inbox for queue-only or remote sends
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(crate::send::MODES.to_vec()), default_value = "ping")]
    mode: String,
    /// wait up to S seconds for a local inbox reply
    #[arg(long, value_name = "S", default_value_t = 0.0)]
    wait: f64,
    /// also wake one exact local Claude background session after queueing
    #[arg(long)]
    wake: bool,
}

#[derive(clap::Args)]
pub struct InboxArgs {
    /// default: the calling session, else the human inbox
    #[arg(long)]
    session: Option<String>,
    /// do not mark them delivered
    #[arg(long)]
    peek: bool,
    /// only show and mark delivered this message id
    #[arg(long)]
    message: Option<String>,
    /// only show replies to this original message id
    #[arg(long)]
    reply_to: Option<String>,
    #[arg(long)]
    json: bool,
    #[arg(long, hide = true, requires_all = ["peek", "json"], conflicts_with_all = ["message", "reply_to"])]
    snapshot: Option<std::path::PathBuf>,
    /// rebind one pending legacy message to the independently verified --session
    #[arg(long, requires = "session", conflicts_with_all = ["peek", "message", "reply_to", "snapshot", "recipient_installation"])]
    rebind: Option<String>,
    #[arg(long, hide = true, conflicts_with_all = ["peek", "message", "reply_to", "snapshot"])]
    recipient_installation: bool,
    #[arg(long, hide = true, requires = "recipient_installation")]
    profile_generation: bool,
    /// revoke this Hermes database's existing Everett delivery generation
    #[arg(long, requires = "session", conflicts_with_all = ["rebind", "peek", "message", "reply_to", "snapshot", "recipient_installation"])]
    rotate_installation: bool,
}

#[derive(clap::Args)]
pub struct TrunkArgs {
    #[arg(value_parser = ["view", "merge", "schedule"], default_value = "view")]
    action: String,
    /// print instead of writing
    #[arg(long)]
    dry_run: bool,
    /// merge engine (default: config merge_llm, else claude)
    #[arg(long, value_parser = ["claude", "codex", "none"])]
    llm: Option<String>,
    /// schedule: time of day HH:MM (default 04:00)
    #[arg(long, default_value = "04:00")]
    at: String,
    /// schedule: write and activate a launchd job or systemd user timer
    #[arg(long)]
    apply: bool,
    /// schedule: uninstall the native user schedule
    #[arg(long)]
    remove: bool,
}

#[derive(clap::Args)]
pub struct InstallArgs {
    #[arg(long)]
    claude: bool,
    #[arg(long)]
    codex: bool,
    #[arg(long)]
    omp: bool,
    #[arg(long)]
    grok: bool,
    /// Pi extension: exposes Everett tools through Pi's registerTool API per session
    #[arg(long)]
    pi: bool,
    /// Devin CLI
    #[arg(long)]
    devin: bool,
    /// Muse Code
    #[arg(long)]
    muse: bool,
    /// back up and update the agent settings
    #[arg(long)]
    apply: bool,
}

fn ago(ts: f64) -> String {
    crate::events::age(crate::session::now() - ts)
}

fn width() -> usize {
    terminal_size::terminal_size()
        .map(|(w, _)| w.0 as usize)
        .unwrap_or(100)
}

// A prefix unique in a capped list can still match hidden sessions on send.
pub(crate) fn send_args(session: &Session, hours: f64) -> Option<String> {
    let target = crate::registry::local_target(&session.harness, &session.id)?;
    let mut args = format!("--to {target}");
    if crate::adapters::external::is_external(&session.harness) {
        args.push_str(" --mode inbox");
        if session.remote_registration {
            args.push_str(" --dry-run");
        }
    }
    if hours > crate::registry::DEFAULT_HOURS {
        args.push_str(&format!(" --hours {hours}"));
    }
    Some(args)
}

fn clipped(text: &str, columns: usize) -> std::borrow::Cow<'_, str> {
    let (visible, _) = text.unicode_truncate(columns);
    if visible.len() == text.len() || columns == 0 {
        visible.into()
    } else {
        format!("{}…", text.unicode_truncate(columns - 1).0).into()
    }
}

pub fn cmd_ls(hours: f64, peer: Option<&str>, harness: Option<&str>, all: bool, json: bool) -> i32 {
    if let Some(peer) = peer {
        return report(crate::peer::ls(peer, hours, all, harness.unwrap_or("")), |rows| {
            if json {
                println!("{rows:#}");
                return;
            }
            let rows = rows.as_array().expect("peer::ls validates the response");
            let columns = width();
            for row in rows {
                let cwd = row["cwd"].as_str().unwrap_or_default();
                let title = row["card"].as_str().filter(|s| !s.is_empty()).or_else(|| row["title"].as_str()).unwrap_or_default();
                let label = format!("{cwd}  {title}").replace(char::is_control, " ");
                println!("{}", clipped(&label, columns));
                let id = row["id"].as_str().expect("peer::ls validates each id");
                if crate::peer::target(id).is_ok() {
                    let sep = if id.starts_with('-') { "=" } else { " " };
                    println!("  --to{sep}{} --mode inbox --dry-run", crate::proc::shlex_quote(id));
                } else {
                    println!("  Invalid peer address {id:?}");
                }
            }
            if rows.is_empty() { println!("no sessions on {peer}"); }
        });
    }
    let sessions = crate::registry::scan(hours, all, Some(crate::registry::CAP), harness.unwrap_or(""));
    if json {
        let rows: Vec<_> = sessions.iter().map(|s| {
            let mut row = s.to_dict();
            if let Some(thread) = &s.t3_thread_id {
                row["t3_thread_id"] = json!(thread);
            }
            row
        }).collect();
        println!("{}", serde_json::to_string_pretty(&rows).unwrap_or_default());
        return 0;
    }
    if sessions.is_empty() {
        println!("no sessions");
        println!("Next: start a coding agent, or look back further with `everett ls --hours 168`; `everett setup doctor` shows what Everett can read.");
        return 0;
    }
    let columns = width();
    let mut project_width = 0;
    let mut harness_width = 6;
    let rows: Vec<_> = sessions.iter().map(|s| {
        let profile = s.profile.trim();
        let label = if s.harness == "hermes" && !profile.is_empty() {
            format!("hermes ({profile})")
        } else {
            s.harness.clone()
        };
        let project = project_label(&s.cwd);
        harness_width = harness_width.max(label.unicode_truncate(24).1);
        project_width = project_width.max(project.unicode_truncate(20).1);
        (s, label, project)
    }).collect();
    for (s, harness, project) in rows {
        let dot = if s.running { "●" } else { "○" };
        let harness = clipped(&harness, harness_width);
        let project = clipped(&project, project_width);
        let mut work = s.summary().unwrap_or("(no text)").to_owned();
        if s.source == "t3code" {
            work = format!("[t3code] {}", work);
        }
        if ["blocked", "needs-input"].contains(&s.state_kind.as_str()) {
            work = format!("⚠ {} · {}", s.state, work);
        }
        let line = format!(
            "{dot} {} {:>4}  {}  {work}",
            harness.unicode_pad(harness_width, Alignment::Left, false),
            ago(s.last_active),
            project.unicode_pad(project_width, Alignment::Left, false),
        );
        println!("{}", clipped(&line, columns));
        if let Some(flags) = send_args(s, hours) {
            let indent = if flags.len() + 2 <= columns { "  " } else { "" };
            println!("{indent}{flags}");
        }
    }
    0
}

pub fn cmd_cards(hours: f64, regenerate_auto: bool, dry_run: bool) -> i32 {
    let sessions = crate::registry::scan(hours, true, None, "");
    if regenerate_auto {
        let (rewritten, skipped) = match crate::cards::regenerate_auto(&sessions, dry_run) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("everett: {e}");
                return 2;
            }
        };
        let label = if dry_run { "Would rewrite" } else { "Rewrote" };
        println!("{} {} auto card(s), skipped {} (last {} hours).", label, rewritten, skipped, crate::fmt::g(hours));
        return 0;
    }
    let (counts, totals) = crate::cards::coverage(&sessions);
    println!("Sessions (last {} hours): {}", crate::fmt::g(hours), totals.total());
    println!("Agent cards: {}", totals.agent);
    println!("Auto cards: {}", totals.auto);
    println!("Missing: {}", totals.missing);
    println!("Per harness:");
    for (harness, item) in &counts {
        println!(
            "  {}: {} sessions, {} agent, {} auto, {} missing",
            harness, item.total(), item.agent, item.auto, item.missing
        );
    }
    0
}

fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// `everett ls skills --match TASK`: the one skill that fits, exit 1 when none does.
pub fn cmd_skill_match(task: &str, json: bool) -> i32 {
    let result = crate::skill_match::match_result(task, &cwd());
    if json {
        let missing = result["skill"].is_null();
        println!("{}", Value::Object(result));
        return if missing { 1 } else { 0 };
    }
    match result["skill"]["content"].as_str() {
        Some(content) => {
            println!("{}", content.trim_end());
            0
        }
        None => {
            eprintln!("everett: no skill fits");
            1
        }
    }
}

/// `everett ls skills --shortlist`: what every session in this project is told up front.
pub fn cmd_skill_shortlist(json: bool) -> i32 {
    let cwd = cwd();
    if json {
        let rows: Vec<Value> = crate::skill_match::shortlist(&cwd).iter().map(|s| Value::Object(crate::skills::to_dict(s))).collect();
        println!("{}", Value::Array(rows));
    } else {
        println!("{}", crate::skill_match::shortlist_text(&cwd));
    }
    0
}

/// `everett ls skills`: the CLI face of the MCP skill hub.
pub fn cmd_skills(query: Option<&str>, get: Option<&str>, source: Option<&str>, json: bool) -> i32 {
    if let Some(name) = get {
        let matches = crate::skills::find(name, source);
        let Some(skill) = matches.first() else {
            eprintln!("everett: no skill named \"{name}\"");
            return 1;
        };
        if matches.len() > 1 {
            let others: Vec<&str> = matches[1..].iter().map(|s| s.source.as_str()).collect();
            eprintln!("everett: using {} (also in {}; pass --source to pick)", skill.source, others.join(", "));
        }
        crate::skill_match::record_use(&cwd(), &skill.name);
        println!("{}", crate::skills::body(skill).trim_end());
        return 0;
    }
    let skills = crate::skills::search(query);
    if json {
        let rows: Vec<Value> = skills.iter().map(|s| Value::Object(crate::skills::to_dict(s))).collect();
        println!("{}", serde_json::to_string_pretty(&rows).unwrap_or_default());
        return 0;
    }
    if skills.is_empty() {
        println!("no skills");
        return 0;
    }
    let name_w = skills.iter().map(|s| s.name.chars().count()).max().unwrap_or(0).min(28);
    let src_w = skills.iter().map(|s| s.source.chars().count()).max().unwrap_or(0);
    for s in &skills {
        let mut name = s.name.clone();
        if name.chars().count() > name_w {
            name = format!("{}…", name.chars().take(name_w.saturating_sub(1)).collect::<String>());
        }
        println!(
            "{:<nw$}  {:<sw$}  {}",
            name,
            s.source,
            s.description.lines().next().unwrap_or(""),
            nw = name_w,
            sw = src_w
        );
    }
    0
}

fn session_label(session: &Session) -> String {
    let work = session.summary().unwrap_or_default();
    format!("[{}] {} — {work:.80}", session.harness, session.cwd)
}

pub fn cmd_route(hours: f64, text: &str, router: Option<&str>, json: bool) -> i32 {
    let sessions = crate::registry::scan(hours, false, Some(crate::registry::CAP), "");
    let caller = crate::host::caller_session_id();
    let crate::route::RouteSelection { response: r, session } = match crate::route::route_selection(
        text,
        &sessions,
        router,
        if caller.is_empty() { None } else { Some(caller.as_str()) },
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    warn_fallback(&r);
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        return 0;
    }
    println!(
        "{}  (choice={}, confidence={:.2}, router={})",
        r.get("decision").and_then(|v| v.as_str()).unwrap_or(""),
        r.get("choice").and_then(|v| v.as_str()).unwrap_or(""),
        r.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0),
        r.get("router").and_then(|v| v.as_str()).unwrap_or("jev")
    );
    if let Some(session) = session {
        println!("  → {}", session_label(&session));
    }
    if let Some(suggested) = r.get("suggested").and_then(|v| v.as_str()) {
        if !suggested.is_empty() {
            println!("  closest: {}", suggested);
        }
    }
    if let Some(cands) = r.get("candidates").and_then(|v| v.as_array()) {
        for c in cands {
            println!("  candidate: {}", c.as_str().unwrap_or(""));
        }
    }
    if let Some(command) = r.get("command").and_then(|v| v.as_str()) {
        if !command.is_empty() {
            println!("  {}", command);
        }
    }
    0
}

fn warn_fallback(r: &Map<String, Value>) {
    if let Some(warning) = r.get("warning").and_then(|v| v.as_str()) {
        eprintln!("everett: warning: {}", warning);
    }
}

fn emit(json_mode: bool, payload: &Map<String, Value>, lines: Vec<Option<String>>) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&Value::Object(payload.clone())).unwrap_or_default());
    } else {
        println!("{}", lines.iter().flatten().cloned().collect::<Vec<_>>().join("\n"));
    }
}

fn spawn_cmd(args: &SendArgs, r: &Map<String, Value>, sessions: &[Session]) -> i32 {
    let harness = args.harness.clone().unwrap_or_else(crate::route::default_harness);
    let cwd = match &args.dir {
        Some(d) => crate::paths::realpath(&crate::paths::expanduser(d)).to_string_lossy().to_string(),
        None => {
            let bd = crate::route::best_dir(args.text.as_str(), sessions);
            if !bd.is_empty() {
                bd
            } else {
                std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
            }
        }
    };
    if args.dry_run {
        let command = crate::execution::spawn_command(
            &harness,
            args.text.as_str(),
            if harness == "claude" || harness == "grok" { "<new-session-id>" } else { "" },
            "",
        )
        .unwrap_or_default();
        let mut payload = r.clone();
        payload.insert("delivered".into(), json!(false));
        payload.insert("dry_run".into(), json!(true));
        payload.insert("spawn".into(), json!(true));
        payload.insert("harness".into(), json!(harness));
        payload.insert("cwd".into(), json!(cwd));
        payload.insert("command".into(), json!(command));
        emit(
            args.json,
            &payload,
            vec![
                Some(format!("DRY RUN  spawn NEW [{}] {}", harness, cwd)),
                Some(format!("  {}", crate::proc::shlex_join(&command))),
            ],
        );
        return 0;
    }
    let env = match crate::send::hop_env() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    match crate::send::spawn(&harness, args.text.as_str(), &cwd, args.timeout, Some(&env)) {
        Ok(result) => {
            let mut payload = r.clone();
            crate::send::record_exit(&mut payload, &result.reply);
            payload.insert("spawn".into(), json!(true));
            payload.insert("harness".into(), json!(harness));
            payload.insert("cwd".into(), json!(cwd));
            payload.insert("session_id".into(), json!(result.session_id));
            payload.insert("command".into(), json!(result.command));
            payload.insert("reply".into(), json!(result.reply));
            emit(
                args.json,
                &payload,
                vec![
                    Some(format!(
                        "SPAWNED  [{}] {}  session {}",
                        harness,
                        cwd,
                        if result.session_id.is_empty() { "(id not found)" } else { &result.session_id }
                    )),
                    Some(if payload["delivered"] == true {
                        result.reply
                    } else {
                        format!("NO REPLY  {}", crate::send::NO_REPLY_NOTE)
                    }),
                ],
            );
            0
        }
        Err(e) => {
            eprintln!("everett: {}", e.message);
            e.code
        }
    }
}

fn peer_status_command(peer: &str, id: &str) -> String {
    let peer_sep = if peer.starts_with('-') { "=" } else { " " };
    let id_sep = if id.starts_with('-') { " -- " } else { " " };
    format!("everett status --peer{peer_sep}{}{id_sep}{}", crate::proc::shlex_quote(peer), crate::proc::shlex_quote(id))
}

fn cmd_remote_send(args: &SendArgs, to: &str) -> i32 {
    if let Err(error) = crate::send::validate_remote_send(&args.mode, args.spawn, args.wait) {
        eprintln!("everett: {error}");
        return error.code;
    }
    if args.dry_run {
        if crate::relay::inbox_address(to) {
            println!("{}", json!({
                "target":to, "address":to, "mode":"inbox", "dry_run":true,
                "transport":"cloudflare", "pickup":"Cloudflare relay"
            }));
            return 0;
        }
        let preview = crate::peer::target(to).and_then(|(peer, harness, _)| {
            let relay = crate::peer::uses_cloudflare(peer)?;
            if relay {
                crate::relay::validate_unaddressed_recipient(harness)?;
            }
            Ok(json!({
                "peer":peer, "target":to, "mode":"inbox", "dry_run":true,
                "transport":if relay { "cloudflare" } else { "ssh" },
                "pickup":if relay { "Cloudflare relay" } else { "status polling" }
            }))
        });
        return report(preview, |value| println!("{value}"));
    }
    report(crate::peer::send(to, &args.text, args.idempotency_key.as_deref(), None), |value| {
        if args.json {
            println!("{value:#}");
            return;
        }
        let state = value["state"].as_str().unwrap_or("queued").to_uppercase();
        let id = value["message_id"].as_str().unwrap_or_default();
        let follow = peer_status_command(value["peer"].as_str().unwrap_or_default(), id);
        println!("{state}  remote inbox {to} message {id}. Poll: {follow}");
        println!("idempotency key: {}", value["idempotency_key"].as_str().unwrap_or(""));
    })
}

pub fn cmd_proof_wake(to: &str, hours: f64, timeout: f64, dry_run: bool, json: bool) -> i32 {
    let report = crate::proof_wake::run(to, hours, timeout, dry_run);
    if json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!("{}", report.human());
    }
    report.exit_code
}

pub fn cmd_send(args: &SendArgs, hours: f64) -> i32 {
    let text = args.text.as_str();
    if text.trim().is_empty() {
        let action = if args.mode == "ping" { "Ping" } else { "Send" };
        eprintln!("everett: {action} requires non-empty text.");
        return 2;
    }
    if !args.wait.is_finite() || args.wait < 0.0 {
        eprintln!("everett: --wait must be a finite number of seconds, 0 or more.");
        return 2;
    }
    if args.wake {
        if args.to.is_none() || args.spawn || args.mode == "resume" {
            eprintln!("everett: --wake requires one exact --to Claude session and cannot be combined with --spawn or --mode resume.");
            return 2;
        }
        if !std::io::stdin().is_terminal() {
            eprintln!("everett: --wake is available only from a local interactive terminal.");
            return 2;
        }
        let caller = crate::host::caller_session_id();
        if !caller.is_empty() || crate::send::current_hops() > 0 {
            eprintln!("everett: Claude wake is restricted to direct local human sends.");
            return 2;
        }
        if let Err(e) = crate::send::require_local_prompt(None) {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    }
    if let Some(to) = args
        .to
        .as_deref()
        .filter(|to| crate::peer::target(to).is_ok() || crate::relay::inbox_address(to))
    {
        if args.wake {
            eprintln!("everett: --wake cannot target a remote peer session.");
            return 2;
        }
        return cmd_remote_send(args, to);
    }
    if args.idempotency_key.is_some() && (args.mode != "inbox" || args.to.is_none() || args.wake) {
        eprintln!("everett: local --idempotency-key requires --mode inbox and an exact --to without --wake.");
        return 2;
    }
    if !args.timeout.is_finite() || args.timeout <= 0.0 {
        eprintln!("everett: --timeout must be a finite number greater than zero.");
        return 2;
    }
    let identity = crate::host::caller_identity();
    let caller = crate::inbox::Recipient::caller(&identity);
    if let Err(e) = crate::send::guard_delivery_for(&args.mode, args.spawn, caller) {
        eprintln!("everett: {}", e.message);
        return e.code;
    }
    if let Err(e) = crate::send::hop_env_for_recipient(caller) {
        eprintln!("everett: {}", e.message);
        return e.code;
    }
    let mut r = Map::new();
    let session = if let Some(to) = &args.to {
        if args.spawn {
            eprintln!("everett: --to and --spawn are exclusive.");
            return 2;
        }
        let sessions = crate::registry::candidates(to, hours);
        let session = match crate::registry::find_cli_target(to, &sessions) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("everett: {}", e.message);
                return 2;
            }
        };
        if let Some(key) = &args.idempotency_key {
            if let Err(error) = crate::send::validate_retry_target(&session, to, key) {
                eprintln!("everett: {error}");
                return error.code;
            }
        }
        if args.wake && session.id != to.as_str() {
            eprintln!("everett: --wake requires the full exact session ID; prefixes and names are not allowed.");
            return 2;
        }
        r.insert("input".into(), json!(args.text));
        r.insert("decision".into(), json!("SESSION"));
        r.insert("choice".into(), json!("to"));
        r.insert("confidence".into(), json!(1.0));
        r.insert("router".into(), json!("direct"));
        r.insert("session".into(), session.to_dict());
        session
    } else {
        let sessions = crate::registry::scan(hours, false, Some(crate::registry::CAP), "");
        let caller = crate::host::caller_session_id();
        let crate::route::RouteSelection { response: result, session: selected } = match crate::route::route_selection(
            args.text.as_str(),
            &sessions,
            args.router.as_deref(),
            if caller.is_empty() { None } else { Some(caller.as_str()) },
        ) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("everett: {}", e.message);
                return e.code;
            }
        };
        warn_fallback(&result);
        if result.get("decision").and_then(|v| v.as_str()) == Some("NEW")
            && args.spawn
            && result.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0) >= crate::route::MIN_CONFIDENCE
        {
            return spawn_cmd(args, &result, &sessions);
        }
        let Some(selected) = selected else {
            let mut r = result;
            r.insert("delivered".into(), json!(false));
            let hint = if r.get("decision").and_then(|v| v.as_str()) == Some("NEW") {
                "  nothing was sent (add --spawn to start a new session)"
            } else {
                "  nothing was sent"
            };
            let mut lines: Vec<Option<String>> = vec![Some(format!(
                "{}  (choice={}, confidence={:.2}, router={})",
                r.get("decision").and_then(|v| v.as_str()).unwrap_or(""),
                r.get("choice").and_then(|v| v.as_str()).unwrap_or(""),
                r.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0),
                r.get("router").and_then(|v| v.as_str()).unwrap_or("local")
            ))];
            if let Some(cands) = r.get("candidates").and_then(|v| v.as_array()) {
                for c in cands {
                    lines.push(Some(format!("  candidate: {}", c.as_str().unwrap_or(""))));
                }
            }
            lines.push(Some(hint.to_string()));
            emit(args.json, &r, lines);
            return 0;
        };
        r = result;
        selected
    };
    let label = session_label(&session);
    let routed_line = if args.to.is_some() {
        None
    } else {
        Some(format!(
            "routed by {} → {} ({:.2})",
            r.get("router").and_then(|v| v.as_str()).unwrap_or("local"),
            label,
            r.get("confidence").and_then(|v| v.as_f64()).unwrap_or(0.0)
        ))
    };
    if let Err(e) = crate::send::refuse_self(&session, identity["session_id"].as_str()) {
        eprintln!("everett: {}", e.message);
        return e.code;
    }
    let delivery = if args.wake {
        crate::send::Delivery::Inbox
    } else {
        match crate::send::plan_send(&session, &args.mode, caller, text, args.timeout) {
            Ok(delivery) => delivery,
            Err(error) => {
                eprintln!("everett: {error}");
                return error.code;
            }
        }
    };
    if session.remote_registration {
        if let Err(error) = crate::send::validate_remote_send(&args.mode, args.spawn, args.wait) {
            eprintln!("everett: {error}");
            return error.code;
        }
    }
    if args.dry_run {
        if args.mode == "inbox" && !args.wake && crate::adapters::external::is_external(&session.harness) {
            if let Some(to) = crate::adapters::external::device_target(&session.id) {
                return cmd_remote_send(args, &to);
            }
        }
        if let Err(e) = delivery.validate_inbox_target(&session) {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    }
    let mode = delivery.mode();
    if mode == "inbox" {
        if args.wake {
            return send_wake_cmd(args, &r, &session, &label, routed_line);
        }
        return send_inbox_cmd(args, &r, &session, &label, routed_line);
    }
    if !args.dry_run && matches!(delivery, crate::send::Delivery::Ping { .. }) {
        return match crate::send::ping_execute(&session, text, args.timeout, None, None, &delivery, None) {
            Ok(outcome) => {
                let result = outcome.receipt;
                let heading = if result.get("process_exited").is_some() && result["delivered"] == false {
                    "NO REPLY"
                } else if result.get("pinged").and_then(Value::as_bool) == Some(true) {
                    "PINGED"
                } else if result.get("fallback").and_then(Value::as_str) == Some("inbox") {
                    "QUEUED, NOT PINGED"
                } else {
                    "PENDING"
                };
                let follow = result.get("message_id").and_then(Value::as_str)
                    .map(|id| format!("  To follow the request, run `everett status {id}`."));
                let mut payload = r.clone();
                payload.extend(result);
                emit(args.json, &payload, vec![
                    routed_line,
                    Some(format!("{heading}  {label}")),
                    payload.get("note").and_then(Value::as_str).map(|note| format!("  {note}")),
                    follow,
                    payload.get("reply").and_then(Value::as_str).map(str::to_string),
                ]);
                0
            }
            Err(failure) => {
                eprintln!("everett: {}", failure.error.message);
                if args.json {
                    if let Some(receipt) = failure.recovery_receipt() {
                        let mut stdout = std::io::stdout().lock();
                        if serde_json::to_writer_pretty(&mut stdout, &receipt).is_ok() {
                            let _ = stdout.write_all(b"\n");
                        }
                    }
                }
                failure.error.code
            }
        };
    }
    if args.dry_run {
        let transport = if let crate::send::Delivery::Ping { transport, .. } = &delivery {
            transport.name()
        } else {
            "resume"
        };
        let command = match delivery.preview_command(&session, text) {
            Ok(command) => command,
            // An open Claude session that is not a verified background agent has no native
            // nudge; a real send queues in its inbox as the ping fallback, so preview that.
            Err(_) if matches!(delivery, crate::send::Delivery::Ping { transport: crate::send::PingTransport::Attached, .. }) => {
                return send_inbox_cmd(args, &r, &session, &label, routed_line);
            }
            Err(error) => {
                eprintln!("everett: {}", error.message);
                return error.code;
            }
        };
        let blocked_running = transport == "resume"
            && (session.running || crate::registry::session_running(&session, None, None));
        let mut payload = r.clone();
        payload.insert("manual_command".into(), if command.is_some() {
            r.get("command").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        });
        payload.insert("delivered".into(), json!(false));
        payload.insert("queued".into(), json!(false));
        payload.insert("pinged".into(), json!(false));
        payload.insert("dry_run".into(), json!(true));
        payload.insert("mode".into(), json!(mode));
        payload.insert("transport".into(), json!(transport));
        payload.insert("command".into(), json!(command));
        payload.insert("blocked_running".into(), json!(blocked_running));
        if let crate::send::Delivery::Ping { binding: Some(binding), .. } = &delivery {
            payload.insert("thread_id".into(), json!(binding.thread));
        }
        let preview = command.as_ref().map(|argv| crate::proc::shlex_join(argv))
            .unwrap_or_else(|| format!("{transport} inbox nudge; no provider resume command"));
        emit(
            args.json,
            &payload,
            vec![
                routed_line,
                Some(format!("DRY RUN  {}", label)),
                Some(format!("  {preview}")),
                if blocked_running { Some("  blocked: target session is marked running".to_string()) } else { None },
            ],
        );
        return 0;
    }
    let env = match crate::send::hop_env() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    match crate::send::send(&session, text, args.timeout, 120.0, Some(&env)) {
        Ok(result) => {
            let mut payload = r.clone();
            payload.insert("manual_command".into(), r.get("command").cloned().unwrap_or(Value::Null));
            crate::send::record_exit(&mut payload, &result.reply);
            payload.insert("command".into(), json!(result.command));
            payload.insert("reply".into(), json!(result.reply));
            emit(
                args.json,
                &payload,
                vec![
                    routed_line,
                    Some(format!("{}  {}", if payload["delivered"] == true { "SENT" } else { "NO REPLY" }, label)),
                    payload.get("note").and_then(Value::as_str).map(|note| format!("  {note}")),
                    if result.reply.is_empty() { None } else { Some(result.reply) },
                ],
            );
            0
        }
        Err(e) => {
            eprintln!("everett: {}", e.message);
            e.code
        }
    }
}

fn send_wake_cmd(args: &SendArgs, r: &Map<String, Value>, session: &Session, label: &str, routed_line: Option<String>) -> i32 {
    if let Err(e) = crate::claude_wake::validate_target(session) {
        eprintln!("everett: {}", e.message);
        return e.code;
    }
    if args.dry_run {
        let mut payload = r.clone();
        payload.insert("dry_run".into(), json!(true));
        payload.insert("queued".into(), json!(false));
        payload.insert("mode".into(), json!("inbox"));
        payload.insert("wake".into(), json!("claude-background"));
        emit(args.json, &payload, vec![
            routed_line,
            Some(format!("DRY RUN  {}", label)),
            Some("  would queue the request, then attach through a PTY with a fixed inbox nudge".into()),
        ]);
        return 0;
    }
    let prepared = match crate::claude_wake::prepare(session) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("everett: {}", error.message);
            return error.code;
        }
    };
    let queued = match crate::send::send_inbox(session, args.text.as_str(), 0.0, None, 1.0, None) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("everett: {}", error.message);
            return error.code;
        }
    };
    let message_id = queued.get("message_id").and_then(Value::as_str).unwrap_or("").to_string();
    let wake = crate::claude_wake::wake(&prepared, &message_id);
    let (reply, reply_error) = if matches!(&wake, crate::claude_wake::WakeOutcome::Cancelled { .. }) {
        (None, None)
    } else if args.wait > 0.0 && !message_id.is_empty() {
        match crate::inbox::wait_target_reply(crate::inbox::HUMAN, &message_id, &session.id, args.wait, 1.0) {
            Ok(reply) => (reply, None),
            Err(error) => (None, Some(error)),
        }
    } else {
        (None, None)
    };
    let reply_text = reply.as_ref().map(crate::inbox::consumption_text);
    let mut payload = r.clone();
    payload.insert("mode".into(), json!("inbox"));
    payload.insert("queued".into(), json!(true));
    payload.insert("message_id".into(), json!(message_id));
    payload.insert("reply_inbox".into(), json!(crate::inbox::HUMAN));
    payload.insert("wake".into(), wake_json(&wake));
    payload.insert("reply".into(), json!(reply_text));
    payload.insert("reply_received".into(), json!(reply.is_some()));
    payload.insert("reply_id".into(), reply.as_ref().and_then(|m| m.get("id")).cloned().unwrap_or(Value::Null));
    payload.insert("reply_to".into(), reply.as_ref().and_then(|m| m.get("reply_to")).cloned().unwrap_or(Value::Null));
    if let Some(error) = &reply_error { payload.insert("reply_error".into(), json!(error)); }
    let wake_line = match &wake {
        crate::claude_wake::WakeOutcome::PromptSent { client_pid, target_pid } => Some(format!("WAKE PROMPT SENT  client {} / background {}", client_pid, target_pid)),
        crate::claude_wake::WakeOutcome::NotAttached { detail } => Some(format!("WAKE DEFERRED  {}", detail)),
        crate::claude_wake::WakeOutcome::TimedOut { client_pid, target_pid } => Some(format!("WAKE TIMED OUT  client {} / background {}", client_pid, target_pid)),
        crate::claude_wake::WakeOutcome::Cancelled { client_pid, target_pid } => Some(format!("WAKE CANCELLED  client {} / background {}; request remains recorded; it may already be read", client_pid, target_pid)),
        crate::claude_wake::WakeOutcome::Failed { detail }
        | crate::claude_wake::WakeOutcome::PromptNotSent { detail } => Some(format!("WAKE FAILED  {}", detail)),
    };
    let mut lines = vec![routed_line, Some(format!("QUEUED  {}", label)), Some(format!("  Everett message {}", message_id)), wake_line];
    if let Some(reply) = reply_text {
        lines.push(Some(reply));
    } else if let Some(error) = &reply_error {
        lines.push(Some(format!("  reply wait failed: {}; message {} remains recorded; it may already be read", error, message_id)));
    } else if args.wait > 0.0 {
        lines.push(Some(format!("  no linked reply within {}s; the request remains recorded; it may already be read", crate::fmt::g(args.wait))));
    }
    emit(args.json, &payload, lines);
    if reply.is_some() || (args.wait == 0.0 && matches!(&wake, crate::claude_wake::WakeOutcome::PromptSent { .. })) {
        0
    } else if matches!(&wake, crate::claude_wake::WakeOutcome::Cancelled { .. }) {
        130
    } else if reply_error.is_some()
        || matches!(&wake, crate::claude_wake::WakeOutcome::Failed { .. } | crate::claude_wake::WakeOutcome::PromptNotSent { .. })
    {
        5
    } else {
        4
    }
}

fn wake_json(outcome: &crate::claude_wake::WakeOutcome) -> Value {
    match outcome {
        crate::claude_wake::WakeOutcome::PromptSent { client_pid, target_pid } => json!({"state":"prompt_sent","client_pid":client_pid,"target_pid":target_pid}),
        crate::claude_wake::WakeOutcome::NotAttached { detail } => json!({"state":"not_attached","detail":detail}),
        crate::claude_wake::WakeOutcome::TimedOut { client_pid, target_pid } => json!({"state":"timed_out","client_pid":client_pid,"target_pid":target_pid}),
        crate::claude_wake::WakeOutcome::Cancelled { client_pid, target_pid } => json!({"state":"cancelled","client_pid":client_pid,"target_pid":target_pid}),
        crate::claude_wake::WakeOutcome::Failed { detail }
        | crate::claude_wake::WakeOutcome::PromptNotSent { detail } => json!({"state":"failed","detail":detail}),
    }
}

fn send_inbox_cmd(args: &SendArgs, r: &Map<String, Value>, session: &Session, label: &str, routed_line: Option<String>) -> i32 {
    if args.dry_run {
        let mut payload = r.clone();
        payload.insert("delivered".into(), json!(false));
        payload.insert("queued".into(), json!(false));
        payload.insert("wake".into(), json!(false));
        payload.insert("dry_run".into(), json!(true));
        payload.insert("mode".into(), json!("inbox"));
        let fallback = args.mode == "ping";
        if fallback {
            payload.insert("fallback".into(), json!("inbox"));
            payload.insert("requested_mode".into(), json!("ping"));
            payload.insert("pinged".into(), json!(false));
            payload.insert("transport".into(), json!("inbox"));
        }
        emit(
            args.json,
            &payload,
            vec![
                routed_line,
                Some(format!("DRY RUN  {}", label)),
                Some(if fallback {
                    "  no live ping path: would queue in the inbox as the ping fallback; not pinged".to_string()
                } else {
                    "  would explicitly queue for hooks or polling; no ping or wake".to_string()
                }),
            ],
        );
        return 0;
    }
    let text = args.text.as_str();
    let fallback = args.mode == "ping";
    let result = match crate::send::send_inbox_with_options(session, text, None, None, crate::send::InboxOptions {
        wait: args.wait, poll: 1.0, key: args.idempotency_key.as_deref(), t3_binding: None,
        local_only: fallback || args.spawn, dispatch_local_webhook: true,
        // A ping that fell back may still be woken by a watcher that arms later.
        ping_wake: fallback,
    }) {
        Ok(mut r) => {
            if fallback {
                crate::send::mark_ping_fallback(&mut r, session);
            }
            r
        }
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    let picked_up = result.get("delivered").and_then(Value::as_bool) == Some(true);
    let remote = result.get("peer").and_then(Value::as_str);
    let webhook_state = result.get("webhook").and_then(|value| value.get("state")).and_then(Value::as_str);
    let wake_clause = match webhook_state {
        _ if result.get("replayed").and_then(Value::as_bool) == Some(true) => "retry matched the original message, no new send",
        Some("accepted") => "owner webhook returned HTTP 200; routine acceptance is not inbox consumption",
        Some(_) => "owner webhook did not accept a routine run",
        None => "no ping or wake was sent",
    };
    let mut lines = vec![
        routed_line,
        Some(format!("{}  {}", if picked_up {
            "PICKED UP"
        } else if result.get("fallback").and_then(Value::as_str) == Some("inbox") && result.get("pinged") != Some(&json!(true)) {
            "QUEUED, NOT PINGED"
        } else {
            "QUEUED"
        }, label)),
        Some(format!(
            "  message {}: {wake_clause}; {}",
            result.get("message_id").and_then(|v| v.as_str()).unwrap_or(""),
            if remote.is_some() {
                "queued for the remote device".to_string()
            } else if picked_up {
                "inbox pickup was observed".to_string()
            } else if result.get("hooked").and_then(|v| v.as_bool()).unwrap_or(false) {
                "hooks or `everett inbox` must pick it up".to_string()
            } else {
                format!("no {} inbox hook; it must run `everett inbox`", session.harness)
            }
        )),
    ];
    if let Some(webhook) = result.get("webhook") {
        lines.push(Some(format!(
            "  webhook {}",
            serde_json::to_string(webhook).unwrap_or_else(|_| "{}".to_string())
        )));
    }
    let id = result.get("message_id").and_then(Value::as_str).unwrap_or_default();
    let follow = if let Some(peer) = remote {
        format!("check with `{}`", peer_status_command(peer, id))
    } else {
        format!("check with `everett status {id}`")
    };
    if args.wait > 0.0 {
        match result.get("reply") {
            Some(Value::String(reply)) => lines.push(Some(reply.clone())),
            _ => lines.push(Some(format!(
                "  no reply within {}s. To follow the request, {follow}.",
                crate::fmt::g(args.wait)
            ))),
        }
    } else {
        lines.push(Some(format!("  To follow the request, {follow}.")));
    }
    if result.get("fallback").and_then(Value::as_str) == Some("inbox") {
        if let Some(note) = result.get("note").and_then(Value::as_str) {
            lines.push(Some(format!("  {note}")));
        }
    }
    let mut payload = r.clone();
    for (k, v) in &result {
        payload.insert(k.clone(), v.clone());
    }
    emit(args.json, &payload, lines);
    0
}

pub fn cmd_reply(id: &str, text: &str) -> i32 {
    let caller = crate::host::caller_session_id();
    report(crate::send::reply(id, text, (!caller.is_empty()).then_some(caller.as_str())), |result| {
        let field = |key: &str| result.get(key).and_then(Value::as_str).unwrap_or_default();
        let original = field("reply_to");
        if field("mode") == "peer-reply" {
            println!("RETAINED  reply to {original} for status polling by the sender; no callback or remote inbox delivery claimed");
        } else {
            let inbox = field("to");
            let message = field("message_id");
            println!("REPLIED  to {original} (inbox {inbox}), message {message}");
        }
    })
}

pub fn cmd_sent(to: Option<&str>, json: bool) -> i32 {
    let identity = crate::host::caller_identity();
    let sender = crate::inbox::Recipient::caller(&identity);
    report(crate::inbox::recent_sent_requests(sender, to, !json), |requests| {
        if json {
            println!("{:#}", json!({"requests": requests}));
        } else if requests.is_empty() {
            println!("No recent local requests sent.");
        } else {
            for request in requests {
                let stamp = crate::timefmt::strftime_local("%m-%d %H:%M", request.ts);
                use crate::delivery_status::DeliveryState::*;
                let state = match request.state {
                    Queued => "QUEUED",
                    PickedUp => "PICKED UP",
                    Replied => "REPLIED",
                    Expired => "EXPIRED",
                    Unknown => "UNKNOWN",
                };
                println!("{state:<9}  {}  {stamp}  to {}", request.message_id, request.to);
            }
            println!("Read a reply with `everett status MESSAGE_ID`.");
        }
    })
}

pub fn cmd_retry(message_id: &str, json: bool) -> i32 {
    let identity = crate::host::caller_identity();
    let sender = crate::inbox::Recipient::caller(&identity);
    match crate::t3_wake::retry(sender, message_id) {
        Ok(receipt) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&receipt).unwrap());
            } else {
                let heading = if receipt["already_dispatched"] == true { "ALREADY PINGED" } else { "PINGED" };
                println!("{heading}  original request {message_id}\n  Check pickup and reply: everett status {message_id}");
            }
            0
        }
        Err(error) => {
            let mut command = vec!["everett".to_owned(), "status".to_owned()];
            if message_id.starts_with('-') {
                command.push("--".into());
            }
            command.push(message_id.into());
            let follow = crate::proc::shlex_join(&command);
            eprintln!("everett: {} Check `{follow}` for the original request.", error.message);
            error.code
        }
    }
}

pub fn cmd_status(message_id: &str, peer: Option<&str>, json: bool) -> i32 {
    let result = if let Some(peer) = peer {
        crate::peer::status(peer, message_id)
    } else {
        let identity = crate::host::caller_identity();
        let sender = crate::inbox::Recipient::caller(&identity);
        crate::inbox::sent_status(sender, message_id).and_then(|(status, reply)| {
            crate::inbox::reveal_status_reply(sender, reply.as_ref())?;
            Ok(status)
        })
    };
    report(result, |status| {
        if json {
            println!("{status:#}");
            return;
        }
        let state = status["state"].as_str().unwrap_or("unknown").replace('_', " ").to_uppercase();
        let to = peer.or_else(|| status["to"].as_str()).unwrap_or_default();
        println!("{state}  {message_id}  to {to}");
        if let Some(note) = status["note"].as_str() {
            println!("  {note}");
        }
        if let Some(reply) = status["reply"].as_object() {
            let author = reply.get("from").and_then(Value::as_str).unwrap_or(to);
            let text = if peer.is_some() {
                crate::inbox::consumption_text(reply)
            } else {
                let pickup = if status["picked_up"] == true { "observed" } else { "unconfirmed" };
                println!("  Inbox pickup {pickup}");
                // Local status has already labeled external replies.
                reply.get("text").and_then(Value::as_str).unwrap_or_default().to_owned()
            };
            println!("  Reply from {author}\n{text}");
        }
    })
}

pub fn cmd_inbox(args: &InboxArgs) -> i32 {
    let rebind = args.rebind.as_deref();
    let identity = crate::host::caller_identity();
    let caller = identity.get("session_id").and_then(Value::as_str).unwrap_or("");
    let sid = args.session.as_deref().unwrap_or(if caller.is_empty() { crate::inbox::HUMAN } else { caller });
    if !caller.is_empty() && sid != caller {
        eprintln!("everett: --session conflicts with the host-detected caller session.");
        return 2;
    }
    let harness = if !caller.is_empty() {
        identity["harness"].as_str().unwrap_or("").to_owned()
    } else if args.session.is_some() && sid != crate::inbox::HUMAN {
        match crate::registry::inbox_owner(sid, None) {
            Ok(harness) => harness.unwrap_or_default(),
            Err(error) => {
                eprintln!("everett: {error}");
                return error.code;
            }
        }
    } else {
        String::new()
    };
    let recipient = crate::inbox::Recipient::new(sid, &harness);
    if rebind.is_some() || args.rotate_installation {
        use std::io::IsTerminal;
        if !caller.is_empty() || !std::io::stdin().is_terminal() {
            eprintln!("everett: inbox ownership changes require a direct local terminal.");
            return 2;
        }
        if args.rotate_installation {
            return match crate::inbox::rotate_hermes_installation(sid) {
                Ok(()) => {
                    println!("ROTATED  Hermes installation for {sid}");
                    0
                }
                Err(error) => {
                    eprintln!("everett: {error}");
                    error.code
                }
            };
        }
    }
    if let Some(message_id) = rebind {
        return match crate::inbox::rebind(recipient, message_id) {
            Ok(()) => {
                if args.json {
                    println!("{}", json!({"session": sid, "message_id": message_id, "rebound": true}));
                } else {
                    println!("REBOUND  {message_id} to {harness}/{sid}");
                }
                0
            }
            Err(error) => {
                eprintln!("everett: {error}");
                error.code
            }
        };
    }
    if args.recipient_installation {
        let result = if args.profile_generation {
            if caller.is_empty() || harness != "hermes" {
                return 4;
            }
            crate::adapters::hermes::calling_installation().map(Some)
        } else {
            recipient.installation(true)
        };
        return match result {
            Ok(Some(installation)) => {
                println!("{}", json!({"installation": installation}));
                0
            }
            _ => 4,
        };
    }
    if let Some(snapshot) = &args.snapshot {
        return match crate::inbox::snapshot_ids(recipient, snapshot) {
            Ok(messages) => {
                println!("{}", json!({"session":sid,"messages":messages}));
                0
            }
            Err(error) => {
                eprintln!("everett: {error}");
                error.code
            }
        };
    }
    let mut selection = match crate::inbox::select_pending(recipient, args.message.as_deref(), args.reply_to.as_deref()) {
        Ok(selection) => selection,
        Err(error) => {
            eprintln!("everett: {error}");
            return error.code;
        }
    };
    let ids: Vec<_> = selection.items.iter().filter_map(|row| row["id"].as_str().map(str::to_owned)).collect();
    let viewed_ids: Vec<_> = ids.iter().map(String::as_str).collect();
    use crate::inbox::Pickup;
    let pickup = if args.peek { Pickup::Peek } else if caller.is_empty() { Pickup::Owner } else { Pickup::Agent };
    let result = selection.stage(&viewed_ids, pickup).and_then(|()| {
        write_inbox(sid, &selection.items, args.json)
            .map_err(|error| crate::error::EverettError::new(2, format!("cannot write inbox: {error}")))?;
        selection.finish()
    });
    report(result, |_| {})
}

fn write_inbox(sid: &str, items: &[Map<String, Value>], json: bool) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        let messages = items.iter().cloned().map(crate::inbox::consumption_message).collect::<Vec<_>>();
        writeln!(out, "{}", serde_json::to_string_pretty(&json!({"session": sid, "messages": messages}))?)?;
        return out.flush();
    }
    if items.is_empty() {
        writeln!(out, "inbox {}: empty", sid)?;
    }
    for m in items {
        let kind = match m.get("kind").and_then(|v| v.as_str()) {
            Some("reply") => format!("reply to {}", m.get("reply_to").and_then(|v| v.as_str()).unwrap_or("")),
            Some("event") => "event".to_string(),
            _ => "message".to_string(),
        };
        writeln!(out,
            "{}  {} ago  from {}  ({})",
            m.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            ago(m.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0)),
            m.get("from").and_then(|v| v.as_str()).unwrap_or(""),
            kind
        )?;
        let text = crate::inbox::consumption_text(m);
        writeln!(out, "  {}", text.replace('\n', "\n  "))?;
    }
    out.flush()
}

pub fn cmd_event(kind: &str, message: &str, session: Option<&str>, project: Option<&str>) -> i32 {
    match crate::events::record(
        kind,
        message,
        session,
        project,
        "",
        None,
        "manual",
        None,
    ) {
        Ok(Some(event)) => {
            println!(
                "event {}: {} [{}] {}{}",
                event.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                event.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
                event.get("project").and_then(|v| v.as_str()).filter(|p| !p.is_empty()).unwrap_or("-"),
                event.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                if event.get("session").and_then(|v| v.as_str()).map(|s| s.is_empty()).unwrap_or(true) {
                    "  (no session detected; not attached to a card)"
                } else {
                    ""
                }
            );
            0
        }
        Ok(None) => 0,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            e.code
        }
    }
}

pub fn cmd_events(since: &str, session: Option<&str>, json: bool, check: bool) -> i32 {
    let window = match crate::events::parse_since(since) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    if check {
        for data in crate::events::check_escalations(None, None) {
            let tag = data
                .get("project")
                .and_then(|v| v.as_str())
                .filter(|p| !p.is_empty())
                .map(|p| p.to_string())
                .unwrap_or_else(|| {
                    data.get("session")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(8)
                        .collect()
                });
            println!("escalated: {} [{}]", crate::events::describe(&data, None), tag);
        }
    }
    let filter = session.unwrap_or_default();
    let items: Vec<Map<String, Value>> = crate::events::read(now() - window)
        .into_iter()
        .filter(|e| filter.is_empty() || e.get("session").and_then(|v| v.as_str()).unwrap_or("").starts_with(filter))
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&items).unwrap_or_default());
        return 0;
    }
    if items.is_empty() {
        println!("no events in the last {}", since);
        return 0;
    }
    for e in &items {
        let where_ = e.get("project").and_then(|v| v.as_str()).filter(|p| !p.is_empty()).unwrap_or("-");
        let who = format!(
            "{} {}",
            e.get("harness").and_then(|v| v.as_str()).filter(|h| !h.is_empty()).unwrap_or("?"),
            e.get("session").and_then(|v| v.as_str()).unwrap_or("-").chars().take(8).collect::<String>()
        );
        let stamp = crate::timefmt::strftime_local("%m-%d %H:%M", e.get("ts").and_then(|v| v.as_f64()).unwrap_or(0.0));
        let text = e.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let mut line = format!("{}  {:<11} {:<16} {:<14} {}", stamp, e.get("kind").and_then(|v| v.as_str()).unwrap_or(""), who, where_, text);
        let maxw = width() + 40;
        if line.chars().count() > maxw {
            line = line.chars().take(maxw).collect();
        }
        if e.get("source").and_then(|v| v.as_str()) == Some("auto") {
            line.push_str("  (auto)");
        }
        println!("{}", line);
    }
    0
}

pub fn cmd_subscribe(target: &str, subscriber: Option<&str>, remove: bool) -> i32 {
    let identity = crate::host::caller_identity();
    let caller = crate::inbox::Recipient::caller(&identity);
    let subscriber = subscriber.unwrap_or_else(|| identity.get("session_id").and_then(Value::as_str).unwrap_or(""));
    if caller.id != crate::inbox::HUMAN && subscriber != caller.id {
        eprintln!("everett: --as conflicts with the host-detected caller session.");
        return 2;
    }
    let harness = if subscriber == caller.id { caller.harness } else { "" };
    let recipient = crate::inbox::Recipient::new(subscriber, harness);
    let target = crate::events::resolve_target(target);
    match crate::events::subscribe_for(recipient, &target, remove) {
        Ok(current) => {
            let verb = if remove { "unsubscribed from" } else { "subscribed to" };
            println!(
                "{} {} {}; now following: {}",
                subscriber,
                verb,
                target,
                if current.is_empty() { "nothing".to_string() } else { current.join(", ") }
            );
            0
        }
        Err(e) => {
            eprintln!("everett: {}", e.message);
            e.code
        }
    }
}

pub fn cmd_trunk(args: &TrunkArgs, hours: f64) -> i32 {
    match args.action.as_str() {
        "merge" => cmd_merge(args),
        "schedule" => cmd_trunk_schedule(args),
        _ => {
            let sessions = crate::registry::scan(hours, false, Some(crate::registry::CAP), "");
            if args.dry_run {
                println!("{}", crate::trunk::render(&sessions, None));
                return 0;
            }
            match crate::trunk::write(&sessions, None) {
                Ok(path) => {
                    println!("wrote {}", path.display());
                    0
                }
                Err(e) => {
                    eprintln!("everett: {}", e.message);
                    2
                }
            }
        }
    }
}

fn cmd_merge(args: &TrunkArgs) -> i32 {
    let llm = args.llm.clone().unwrap_or_else(crate::core::default_llm);
    let result = match crate::core::merge(&llm, args.dry_run) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("everett: {}", e.message);
            return e.code;
        }
    };
    if !result.get("merged").and_then(|v| v.as_i64()).map(|m| m > 0).unwrap_or(false) {
        println!("inbox is empty; nothing to merge");
        return 0;
    }
    let verb = if args.dry_run { "would write" } else { "wrote" };
    println!(
        "merged {} learning(s) with --llm {}",
        result.get("merged").and_then(|v| v.as_i64()).unwrap_or(0),
        llm
    );
    if let Some(files) = result.get("files").and_then(|v| v.as_object()) {
        for (path, text) in files {
            let text = text.as_str().unwrap_or("");
            println!("{} {} ({} words)", verb, path, crate::core::words(text));
            if args.dry_run {
                println!("{}", text);
            }
        }
    }
    if let Some(history) = result.get("history").and_then(|v| v.as_str()) {
        println!("previous core and inbox saved to {}", history);
    }
    if let Some(mirror) = result.get("mirror").and_then(|v| v.as_str()) {
        println!("mirrored to {}", mirror);
    }
    0
}

fn cmd_trunk_schedule(args: &TrunkArgs) -> i32 {
    let Some(scheduler) = crate::trunk_schedule::Scheduler::current() else {
        eprintln!("everett: automatic scheduling requires macOS launchd or Linux systemd. Run `everett memory trunk merge --llm none` manually.");
        return 2;
    };
    let llm = args.llm.clone().unwrap_or_else(|| "claude".to_string());
    if args.remove {
        let path = scheduler.path();
        if !args.apply {
            println!("would remove {} (run again with --apply)", path.display());
            return 0;
        }
        let result = match scheduler.remove() {
            Ok(result) => result,
            Err(error) => {
                eprintln!("everett: {}", error.message);
                return error.code;
            }
        };
        if result.get("removed").and_then(|v| v.as_bool()).unwrap_or(false) {
            println!("removed {}", result.get("path").and_then(|v| v.as_str()).unwrap_or(""));
        } else {
            println!("not scheduled ({})", result.get("path").and_then(|v| v.as_str()).unwrap_or(""));
        }
        return 0;
    }
    let preview = match scheduler.preview(&args.at, &llm) {
        Ok(preview) => preview,
        Err(error) => {
            eprintln!("everett: {}", error.message);
            return error.code;
        }
    };
    if !args.apply {
        println!("{}", preview);
        println!("# run again with --apply to install it");
        return 0;
    }
    match scheduler.install(&args.at, &llm) {
        Ok(result) => {
            println!("wrote {}", result.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            println!("{} activation: ok", scheduler.name());
            println!("logs: {}", scheduler.logs());
            0
        }
        Err(e) => {
            eprintln!("everett: {}", e.message);
            e.code
        }
    }
}

pub fn cmd_learn(fact: &str, project: Option<&str>, scope: Option<&str>, ttl_seconds: Option<u64>, key: Option<&str>) -> i32 {
    report(crate::core::learn_keyed(fact, project, scope, None, ttl_seconds, key), |entry| {
        let where_ = if entry.get("scope").and_then(|v| v.as_str()) == Some("project") {
            format!("project {}", entry.get("project").and_then(|v| v.as_str()).unwrap_or(""))
        } else {
            "global".to_string()
        };
        if let Some(expires_at) = entry.get("expires_at") {
            println!("learned ({where_}) for local search; expires at Unix time {expires_at}");
        } else {
            println!("learned ({}); it joins the shared core at the next `everett memory trunk merge`", where_);
        }
        if let Some(memory) = entry.get("memory") {
            if let Some(error) = memory.get("error").and_then(Value::as_str) {
                eprintln!("everett: learned, but memory.db was not updated: {error}");
            }
            let redacted: Vec<&str> = memory
                .get("redacted")
                .and_then(Value::as_array)
                .map(|kinds| kinds.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if !redacted.is_empty() {
                eprintln!("everett: memory.db copy had {} redacted", redacted.join(", "));
            }
        }
    })
}

pub fn cmd_recall(query: &str, project: Option<&str>, scope: Option<&str>, limit: usize, json: bool, explain: bool) -> i32 {
    report(crate::memory::recall(query, project, scope, limit, explain), |result| {
        if json {
            println!("{}", Value::Object(result));
            return;
        }
        let memories = result["memories"].as_array().expect("recall returns a memories array");
        if memories.is_empty() {
            println!("No matching memories.");
        }
        for memory in memories {
            println!(
                "{}  [{}]",
                memory["content"].as_str().expect("memories contain content"),
                memory["scope"].as_str().expect("memories contain scope")
            );
            if explain {
                println!("    score {} {}", memory["score"], memory["why"]);
            }
        }
    })
}

fn run_control(intent: crate::control::Intent) -> crate::error::Result<Value> {
    let identity = crate::host::caller_identity();
    let binding = if identity.get("session_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
        { crate::control::CallerBinding::HostBound } else { crate::control::CallerBinding::LocalHuman };
    let authorized = intent.resolve(&identity)?.authorize(binding)?;
    crate::control::execute(&authorized)
}

pub fn cmd_control_threads(project: &str) -> i32 {
    let mut intent = crate::control::Intent::new(crate::control::Action::Threads);
    intent.project = project.to_string();
    report(run_control(intent), |value| println!("{value}"))
}

pub fn cmd_control_read(thread: &str, session: Option<&str>, messages: usize, hours: f64) -> i32 {
    let mut intent = crate::control::Intent::new(crate::control::Action::Read);
    intent.thread = thread.to_string();
    intent.session = session.unwrap_or_default().to_string();
    intent.messages = messages;
    intent.since_hours = hours;
    report(run_control(intent), |value| println!("{value}"))
}

pub fn cmd_control_capabilities(harness: &str, markdown: bool) -> i32 {
    let mut intent = crate::control::Intent::new(crate::control::Action::Capabilities);
    intent.harness = harness.to_string();
    intent.markdown = markdown;
    report(run_control(intent), |value| {
        if markdown {
            print!("{}", value.as_str().expect("capabilities markdown returns text"));
        } else {
            println!("{value}");
        }
    })
}

pub fn cmd_core_search(query: &str, project: Option<&str>, json: bool) -> i32 {
    report(crate::core::search(query, project, None, 5), |result| {
        if json {
            println!("{}", Value::Object(result));
            return;
        }
        let facts = result["facts"].as_array().expect("core search returns a facts array");
        if facts.is_empty() {
            println!("No matching facts.");
        }
        for fact in facts {
            println!("{}", fact["text"].as_str().expect("stored facts contain text"));
        }
    })
}

pub fn cmd_core(action: &str, requested: Option<&str>) -> i32 {
    let project = match requested {
        Some(p) => crate::core::slug(p),
        None => crate::core::project_for(
            &std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        ),
    };
    match action {
        "edit-path" => {
            println!(
                "{}",
                (if requested.is_some() {
                    crate::core::project_path(&project)
                } else {
                    crate::core::global_path()
                })
                .display()
            );
            0
        }
        "history" => {
            let mut snaps: Vec<PathBuf> = std::fs::read_dir(crate::core::history_dir())
                .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
                .unwrap_or_default();
            snaps.sort();
            if snaps.is_empty() {
                println!("no merges yet");
            } else {
                for snap in snaps {
                    println!("{}", snap.display());
                }
            }
            0
        }
        _ => {
            let text = if requested.is_none() {
                crate::core::context(
                    &std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
                )
            } else {
                format!(
                    "{}\n\n{}",
                    crate::core::read_file(&crate::core::global_path()).trim(),
                    crate::core::read_file(&crate::core::project_path(&project)).trim()
                )
                .trim()
                .to_string()
            };
            println!("{}", if text.is_empty() { "(empty)" } else { &text });
            let pending = crate::core::read_inbox().len();
            if pending > 0 {
                println!("\n({} learning(s) waiting in the inbox; run `everett memory trunk merge`)", pending);
            }
            0
        }
    }
}

pub enum Install {
    Hooks,
    Mcp { hermes: bool, repair: bool },
}

fn harnesses(args: &InstallArgs, hermes: bool) -> Vec<&'static str> {
    let choices = [
        ("claude", args.claude),
        ("codex", args.codex),
        ("omp", args.omp),
        ("grok", args.grok),
        ("pi", args.pi),
        ("devin", args.devin),
        ("hermes", hermes),
        ("muse", args.muse),
    ];
    let explicit: Vec<_> = choices.iter().filter_map(|&(name, selected)| selected.then_some(name)).collect();
    if !explicit.is_empty() {
        return explicit;
    }
    choices.iter().map(|&(name, _)| name).filter(|&name| match name {
        "claude" | "codex" => true,
        "hermes" => false,
        _ => crate::install::harness_present(name),
    }).collect()
}

pub fn cmd_install(args: &InstallArgs, install: Install) -> i32 {
    if matches!(install, Install::Mcp { repair: true, .. }) && !args.apply {
        eprintln!("everett: --repair requires --apply (backs up and refreshes the Everett entry).");
        return 2;
    }
    for harness in harnesses(args, matches!(install, Install::Mcp { hermes: true, .. })) {
        if !args.apply {
            let snippet = match install {
                Install::Hooks => crate::install::snippet(harness),
                Install::Mcp { .. } => crate::install::mcp_snippet(harness),
            };
            println!("## {harness}\n{snippet}");
            continue;
        }
        let result = match install {
            Install::Hooks => crate::install::apply(harness, None),
            Install::Mcp { repair, .. } => crate::install::apply_mcp(harness, repair),
        };
        match result {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("everett: {harness}: {e}");
                return 1;
            }
        }
    }
    if !args.apply {
        let action = match install {
            Install::Hooks => "merge these",
            Install::Mcp { .. } => "register it",
        };
        println!("# run again with --apply to {action} (a backup is written first)");
    } else if let Some(note) = crate::install::launcher::note() {
        println!("{note}");
    }
    0
}

fn auth_provider(provider: Option<&str>) -> crate::error::Result<()> {
    match provider {
        Some("cloudflare") => Ok(()),
        Some(_) => Err(crate::error::EverettError::new(2, "auth.provider must be cloudflare")),
        None => crate::cloudflare_auth::require_provider(),
    }
}

pub fn cmd_login(provider: Option<&str>, options: &crate::cloudflare_auth::LoginOptions, json: bool) -> i32 {
    match auth_provider(provider) {
        Ok(()) => crate::cloudflare_auth::cmd_login(options, json),
        Err(e) => { eprintln!("everett account login: {e}"); e.code },
    }
}

pub fn cmd_whoami(provider: Option<&str>, json: bool) -> i32 {
    match auth_provider(provider) {
        Ok(()) => crate::cloudflare_auth::cmd_whoami(json),
        Err(e) => { eprintln!("everett account whoami: {e}"); e.code },
    }
}

pub fn cmd_logout(provider: Option<&str>, revoke_device: bool, json: bool) -> i32 {
    match auth_provider(provider) {
        Ok(()) => crate::cloudflare_auth::cmd_logout(revoke_device, json),
        Err(e) => { eprintln!("everett account logout: {e}"); e.code },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_status_preserves_the_name_as_one_argument() {
        assert_eq!(peer_status_command("-box", "-id"), "everett status --peer=-box -- -id");
        assert_eq!(peer_status_command("Max NUC", "123"), "everett status --peer 'Max NUC' 123");
    }

    #[test]
    fn wake_cli_rejects_noninteractive_invocation_before_session_lookup() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct TestSend {
            #[command(flatten)]
            args: SendArgs,
        }
        let args = TestSend::parse_from([
            "send", "request", "--wake", "--to", "1f57ab77-c669-4bb6-9ac8-f9a9073de8ea",
        ]);
        assert_eq!(cmd_send(&args.args, crate::registry::DEFAULT_HOURS), 2);
    }
}
