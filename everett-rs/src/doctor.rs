//! `everett setup doctor`: one screen of what Everett can see and what is missing.

use serde_json::{json, Value};

use crate::install::presence::{detected_harnesses, store_path, stores, which};
use crate::adapters::devin as devin_adapter;

/// Spawn the server once: initialize, tools/list and one read-only tools/call,
/// because a server can list tools it then refuses to run.
fn probe_mcp(launch: Option<(String, Vec<String>, std::collections::HashMap<String, String>)>) -> (bool, String) {
    let (command, args, env) = launch.unwrap_or_else(crate::install::mcp_launch);
    let catalog = if args.iter().any(|arg| arg == "--all-tools" || arg == "hermes")
        || crate::mcp::gateway_bound(|key| env.contains_key(key))
    {
        crate::mcp::tools().as_slice()
    } else {
        crate::mcp::everyday_tools()
    };
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "everett-doctor", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        // Local and read-only: needs no account, session binding or network.
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "everett_ls", "arguments": {"hours": 0}}}),
    ];
    let input: String = requests
        .iter()
        .map(|r| serde_json::to_string(r).unwrap_or_default() + "\n")
        .collect();
    let mut cmd = vec![command.clone()];
    cmd.extend(args.clone());
    // The probe starts the registered MCP server, so it is a child like any other:
    // it gets the allowlist, and only the server's own configured `env` on top.
    let mut child_env: std::collections::HashMap<String, String> = crate::execution::inherited_env();
    child_env.extend(env);
    let result = match crate::proc::run_capture_stdin(&cmd, None, &child_env, 5.0, Some(&input)) {
        Ok(r) => r,
        Err(e) => {
            return (false, format!(
                "MCP stdio probe failed: {}; reinstall Everett and run `everett setup doctor`",
                e
            ))
        }
    };
    if result.timed_out {
        return (false, "MCP stdio probe failed: TimeoutExpired; reinstall Everett and run `everett setup doctor`".to_string());
    }
    let mut replies: std::collections::HashMap<i64, Value> = std::collections::HashMap::new();
    for line in result.stdout.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(id) = v.get("id").and_then(|i| i.as_i64()) {
                replies.insert(id, v);
            }
        }
    }
    let tools = replies
        .get(&2)
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("tools"))
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    let names: std::collections::HashSet<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
        .collect();
    let expected: std::collections::HashSet<&str> =
        catalog.iter().filter_map(|t| t["name"].as_str()).collect();
    if result.code != 0 || names != expected || tools.len() != catalog.len() {
        return (false, format!(
            "MCP probe failed: expected {} tools, received {}; run `everett connect mcp`",
            catalog.len(),
            tools.len()
        ));
    }
    let has_tools_cap = replies
        .get(&1)
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("capabilities"))
        .and_then(|c| c.get("tools"))
        .is_some();
    if !has_tools_cap {
        return (false, "MCP initialize did not advertise tools".to_string());
    }
    let version = replies
        .get(&1)
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("serverInfo"))
        .and_then(|s| s.get("version"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if version != env!("CARGO_PKG_VERSION") {
        return (false, "registered server runs an older Everett; refresh it with `everett setup mcp --repair --apply`".to_string());
    }
    let call = replies.get(&3);
    let called = call
        .and_then(|r| r.get("result"))
        .is_some_and(|r| r.get("isError").and_then(Value::as_bool) != Some(true));
    if !called {
        return (false, format!("MCP tool call failed: {}", call_failure(call)));
    }
    (true, format!("{} tools over stdio (initialize + tools/list + tools/call passed)", tools.len()))
}

fn call_failure(reply: Option<&Value>) -> String {
    let message = reply
        .and_then(|r| r.pointer("/error/message").or_else(|| r.pointer("/result/content/0/text")))
        .and_then(Value::as_str)
        .unwrap_or("no reply");
    let message = serde_json::from_str::<Value>(message)
        .ok()
        .and_then(|data| data.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| message.to_string());
    message.chars().take(160).collect()
}

fn pi_extension_baked(source: &str) -> Option<&str> {
    let marker = "existsSync(\"";
    let start = source.find(marker)? + marker.len();
    let mut escaped = false;
    for (end, c) in source[start..].char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return Some(&source[start..start + end]);
        }
    }
    None
}

pub(crate) fn pi_extension_baked_value(source: &str) -> Option<String> {
    serde_json::from_str::<String>(&format!("\"{}\"", pi_extension_baked(source)?)).ok()
}

fn pi_extension_encoding_current(source: &str) -> bool {
    let (Some(raw), Some(cooked)) = (pi_extension_baked(source), pi_extension_baked_value(source)) else {
        return false;
    };
    serde_json::to_string(&cooked).is_ok_and(|encoded| encoded == format!("\"{raw}\""))
}

/// The binary the installed Pi extension launches: its baked path when that file
/// exists, else `everett` on PATH. The extension makes the same choice.
fn pi_extension_binary(source: &str) -> String {
    pi_extension_baked_value(source)
        .filter(|baked| std::path::Path::new(baked).exists())
        .unwrap_or_else(|| "everett".to_string())
}

/// Compare extension source while ignoring only the install-time binary path.
/// That path is expected to move with package-manager upgrades; the bridge code
/// around it must still match what this Everett install would write.
fn pi_extension_normalized(source: &str) -> String {
    match pi_extension_baked(source) {
        Some(baked) if baked != "everett" => source.replace(baked, "__EVERETT_BIN__"),
        _ => source.to_string(),
    }
}

fn pi_extension_current(source: &str) -> bool {
    pi_extension_encoding_current(source)
        && pi_extension_normalized(source) == pi_extension_normalized(&crate::install::pi_extension_source())
}

/// How a default `ping` reaches each harness on this machine: a live path (ok), or an honest
/// inbox fallback (`--`, queued and not pinged). Informational; it adds no problems.
fn ping_report(seen: &[String], sessions: &[crate::session::Session]) -> Vec<(Option<bool>, String)> {
    let mut out = Vec::new();
    let has = |h: &str| seen.iter().any(|s| s == h);
    let armed = |harness: &str, check: &dyn Fn(&str) -> bool| {
        sessions.iter().filter(|s| s.harness == harness && check(&s.id)).count()
    };
    let fallback = "open sessions: queued in the inbox, not pinged";
    if has("claude") {
        let installed = crate::install::installed("claude", None).unwrap_or_default();
        let watcher = ["SessionStart", "Stop"].iter().all(|e| installed.get(*e).map(String::as_str) == Some("ok"));
        let count = armed("claude", &|id| crate::rewake::armed(id));
        out.push(if watcher {
            (Some(true), format!("  {:<7} asyncRewake wake watcher (claude-rewake), armed in {count} session(s); idle closed sessions resume headlessly", "claude"))
        } else {
            (None, format!("  {:<7} no wake watcher hook: {fallback}; run `everett setup hooks --claude --apply`", "claude"))
        });
    }
    if has("codex") {
        out.push(if crate::codex_queue::supported(None) {
            (Some(true), format!("  {:<7} open TUIs: `codex queue` (codex-queue); idle closed sessions resume headlessly", "codex"))
        } else {
            (None, format!("  {:<7} {fallback} (`codex queue` needs Codex 0.174+); idle closed sessions resume headlessly", "codex"))
        });
    }
    if has("hermes") {
        let count = armed("hermes", &|id| crate::inbox::wake_armed(id, "hermes"));
        out.push((if count > 0 { Some(true) } else { None }, format!(
            "  {:<7} native plugin live wake (hermes-wake), armed in {count} session(s); unarmed sessions: queued in the inbox, not pinged", "hermes")));
    }
    if has("omp") {
        let ok = crate::install::installed("omp", None).ok()
            .and_then(|e| e.get("extension").cloned()).as_deref() == Some("ok");
        out.push((ok.then_some(true), format!("  {:<7} {}", "omp", if ok {
            "live Everett extension watcher (omp-extension) on OMP 18.12.2+"
        } else {
            "extension not installed: open sessions queued in the inbox, not pinged; run `everett setup hooks --omp --apply`"
        })));
    }
    if has("pi") {
        let count = armed("pi", &|id| crate::rewake::armed_for(id, "pi"));
        out.push(if count > 0 {
            (Some(true), format!("  {:<7} Everett extension wake watcher (pi-wake), armed in {count} session(s); idle closed sessions resume headlessly", "pi"))
        } else {
            (None, format!("  {:<7} no armed wake watcher: {fallback}; `everett setup hooks --pi --apply` installs the extension that arms it", "pi"))
        });
    }
    for harness in ["grok", "devin"] {
        if has(harness) {
            out.push((None, format!("  {harness:<7} no live ping surface: {fallback}; idle closed sessions resume headlessly")));
        }
    }
    if has("muse") {
        out.push((None, format!("  {:<7} {fallback}; Muse cannot resume headlessly", "muse")));
    }
    if sessions.iter().any(crate::capability::session_is_t3_bound) {
        out.push((Some(true), format!("  {:<7} owning T3 thread nudged with `t3 thread send` (t3)", "t3code")));
    }
    let externals: Vec<&crate::session::Session> = sessions.iter().filter(|s| crate::adapters::external::is_external(&s.harness)).collect();
    if !externals.is_empty() {
        out.push((None, format!(
            "  {:<7} {} registered external agent(s): queued in the inbox; pinged only when an owner webhook rule accepts the nudge (receiver-webhook.json)",
            "external", externals.len())));
    }
    out
}

fn line(warnings: &mut Vec<String>, ok: Option<bool>, text: &str) {
    if ok == Some(false) {
        warnings.push(text.to_string());
    }
    let mark = match ok {
        Some(true) => "ok  ",
        Some(false) => "warn",
        None => "--  ",
    };
    println!("[{}] {}", mark, text);
}

pub fn device_revocation_checks() -> Vec<(Option<bool>, String)> {
    vec![(None, "device revocations: Cloudflare SSH revocation check unavailable; SSH authorizations unchanged".into())]
}

fn owner_label(owner: &str) -> String {
    serde_json::from_str::<Vec<String>>(owner)
        .ok()
        .and_then(|parts| parts.into_iter().last())
        .unwrap_or_else(|| owner.to_string())
}

const SIGN_IN_WARNING_DAYS: f64 = 7.0;

fn account_check() -> (Option<bool>, String) {
    match crate::config::get("auth.provider", Some("EVERETT_AUTH_PROVIDER"), "cloudflare").as_str() {
        "cloudflare" => match crate::cloudflare_auth::load() {
            Ok(Some(stored)) if stored.expired() => (
                Some(false),
                "account: Cloudflare credential expired; run `everett account login` (only Cloudflare relay features need it)".into(),
            ),
            Ok(Some(stored)) if stored.days_left() < SIGN_IN_WARNING_DAYS => (
                Some(false),
                format!("account: Cloudflare sign-in expires in {} days; run `everett account login` before then to keep this device connected", stored.days_left().floor()),
            ),
            Ok(Some(stored)) => (
                None,
                format!(
                    "account: Cloudflare {} via {} ({}; stored credential, not verified online)",
                    owner_label(&stored.owner), stored.issuer, stored.device_name
                ),
            ),
            Ok(None) => (None, "account: not signed in to Cloudflare (optional; local tools work signed out)".into()),
            Err(e) => (Some(false), format!("account: {e}")),
        },
        _ => (Some(false), "account: auth.provider must be cloudflare".into()),
    }
}

/// Names a relocated Claude config directory and why Everett selected it.
fn claude_profile_check() -> Option<(Option<bool>, String)> {
    use crate::adapters::claude::{relocated, saved_dir, DirSource};
    let (dir, source) = relocated()?;
    let config = crate::config::config_path();
    let missing = if dir.is_dir() { "" } else { "; the directory does not exist" };
    let default = crate::session::home().join(".claude");
    let default_alias = if dir == default {
        format!(
            "; this is the default directory, but treating it as relocated puts MCP state in {} while Claude started without CLAUDE_CONFIG_DIR reads {}",
            dir.join(".claude.json").display(),
            crate::session::home().join(".claude.json").display(),
        )
    } else {
        String::new()
    };
    let healthy = missing.is_empty() && default_alias.is_empty();
    Some(match source {
        DirSource::Environment if saved_dir().as_ref() != Some(&dir) => (
            Some(false),
            format!(
                "claude config: {} (from CLAUDE_CONFIG_DIR, not saved{missing}); Everett started without the variable reads {}. Run `everett setup mcp --claude --apply` to save it{default_alias}",
                dir.display(),
                saved_dir().unwrap_or_else(|| crate::session::home().join(".claude")).display(),
            ),
        ),
        DirSource::Environment => (
            Some(healthy),
            format!("claude config: {} (from CLAUDE_CONFIG_DIR{missing}){default_alias}", dir.display()),
        ),
        DirSource::EverettConfig => (
            Some(healthy),
            format!(
                "claude config: {} (from claude_config_dir in {}{missing}); remove that line to use ~/.claude{default_alias}",
                dir.display(),
                config.display(),
            ),
        ),
    })
}

pub fn run(hours: f64) -> i32 {
    if !hours.is_finite() || hours < 0.0 {
        eprintln!("everett setup doctor: --hours must be finite and nonnegative.");
        return 2;
    }
    let mut problems = 0;
    let mut next_steps: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    line(&mut warnings, Some(true), &format!("everett {} (single binary; no interpreter needed)", env!("CARGO_PKG_VERSION")));

    match crate::config::values() {
        Ok(_) => {
            let path = crate::config::config_path();
            let exists = path.exists();
            line(
                &mut warnings,
                if exists { Some(true) } else { None },
                &format!("config {}{}", path.display(), if exists { "" } else { " (none; defaults in use)" }),
            );
        }
        Err(e) => {
            problems += 1;
            line(&mut warnings, Some(false), &e);
        }
    }

    if let Some((ok, detail)) = claude_profile_check() {
        line(&mut warnings, ok, &detail);
    }

    let seen = detected_harnesses();
    println!("harnesses:");
    for (harness, rel) in stores() {
        let path = if *harness == "devin" {
            devin_adapter::data_dirs()
                .into_iter()
                .find(|dir| dir.exists())
                .unwrap_or_else(devin_adapter::data_dir)
        } else if *harness == "t3code" {
            crate::adapters::t3code::db_path()
        } else {
            store_path(harness, rel)
        };
        let found = path.exists();
        let cli = if *harness != "t3code" { which(harness) } else { None };
        let state = match (found, cli.is_some()) {
            (true, _) => "found",
            (false, true) => "no sessions yet",
            (false, false) => "not found",
        };
        let extra = if *harness == "t3code" {
            if found {
                format!(
                    "{} thread(s) with a harness session id",
                    crate::adapters::t3code::threads(&crate::adapters::t3code::db_path()).len()
                )
            } else {
                "desktop app".to_string()
            }
        } else {
            format!("cli: {}", cli.as_deref().unwrap_or("not on PATH"))
        };
        line(
            &mut warnings,
            if cli.is_some() || found { Some(true) } else { None },
            &format!("  {:<7} {} ({}); {}", harness, path.display(), state, extra),
        );
        if *harness != "t3code" && found && cli.is_none() {
            line(&mut warnings, Some(false), &format!(
                "  {}: install its CLI and add it to PATH before headless resume", harness
            ));
        }
    }
    if seen.is_empty() {
        line(&mut warnings, Some(false), "No harness CLI or session store found. Install a supported harness first.");
        next_steps.push("Install a harness, then run `everett setup --yes`.".to_string());
    }

    println!("hooks:");
    let mut broken_hooks: Vec<&str> = Vec::new();
    // Pi's extension is also its MCP registration; probed below when it can start.
    let mut pi_binary: Option<String> = None;
    for harness in ["claude", "codex", "omp", "pi", "grok", "devin", "muse"] {
        if !seen.iter().any(|h| h == harness) {
            continue;
        }
        if harness == "pi" {
            let (ok, state) = match std::fs::read_to_string(crate::install::pi_extension_path()) {
                Ok(source) if !pi_extension_current(&source) => {
                    problems += 1;
                    broken_hooks.push(harness);
                    (false, "stale extension; run `everett setup hooks --pi --apply`")
                }
                Ok(source) if crate::proc::executable_ok(&pi_extension_binary(&source)) => {
                    pi_binary = Some(pi_extension_binary(&source));
                    (true, "installed")
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    broken_hooks.push(harness);
                    (false, "missing extension; run `everett setup hooks --pi --apply`")
                }
                _ => {
                    problems += 1;
                    broken_hooks.push(harness);
                    (false, "stale extension (it cannot start everett); run `everett setup hooks --pi --apply`")
                }
            };
            line(&mut warnings, Some(ok), &format!("  {:<7} {}", harness, state));
            continue;
        }
        let events = match crate::install::installed(harness, None) {
            Ok(e) => e,
            Err(e) => {
                problems += 1;
                line(&mut warnings, Some(false), &format!("  {:<7} cannot read config: {}", harness, e));
                continue;
            }
        };
        let stale: Vec<&String> = events.iter().filter(|(_, s)| s.as_str() == "stale").map(|(k, _)| k).collect();
        let missing: Vec<&String> = events.iter().filter(|(_, s)| s.as_str() == "missing").map(|(k, _)| k).collect();
        if !stale.is_empty() || !missing.is_empty() {
            broken_hooks.push(harness);
        }
        if !stale.is_empty() {
            problems += 1;
            let names: Vec<String> = stale.iter().map(|m| m.to_string()).collect();
            line(&mut warnings, Some(false), &format!(
                "  {:<7} stale {}; run `everett setup hooks --{} --apply`",
                harness,
                names.join(", "),
                harness
            ));
        } else if !missing.is_empty() {
            let names: Vec<String> = missing.iter().map(|m| m.to_string()).collect();
            line(&mut warnings, Some(false), &format!(
                "  {:<7} missing {}; run `everett setup hooks --{} --apply`",
                harness,
                names.join(", "),
                harness
            ));
        } else {
            line(&mut warnings, Some(true), &format!("  {:<7} installed", harness));
        }
    }
    if !broken_hooks.is_empty() {
        next_steps.push(format!(
            "everett setup hooks {} --apply",
            broken_hooks.iter().map(|h| format!("--{}", h)).collect::<Vec<_>>().join(" ")
        ));
    }

    println!("mcp:");
    let (ok, detail) = probe_mcp(None);
    if !ok {
        problems += 1;
    }
    line(&mut warnings, Some(ok), &format!("  server: {}", detail));
    let mcp_harnesses: Vec<&str> = ["claude", "codex", "omp", "grok", "devin", "muse"]
        .iter()
        .filter(|h| seen.iter().any(|s| s == *h) || crate::install::mcp_path(h).exists())
        .cloned()
        .collect();
    let mut missing_mcp: Vec<&str> = Vec::new();
    let mut stale_mcp: Vec<&str> = Vec::new();
    for harness in &mcp_harnesses {
        let (state, detail) = crate::install::mcp_status(harness);
        let mut ready = state == "ready";
        let mut detail = detail;
        if ready {
            let data = crate::install::mcp_config(harness).unwrap_or_default();
            let entry = crate::install::mcp_entry(harness, &data).ok().flatten();
            let entry = entry.and_then(|e| e.as_object().cloned()).unwrap_or_default();
            let (probe_ok, probe_detail) = probe_mcp(Some((
                entry.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                entry
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                    .unwrap_or_default(),
                entry
                    .get("env")
                    .and_then(|v| v.as_object())
                    .map(|e| {
                        e.iter()
                            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                            .collect()
                    })
                    .unwrap_or_default(),
            )));
            ready = probe_ok;
            detail = probe_detail;
        }
        line(&mut warnings, Some(ready), &format!("  {:<7} {}", harness, detail));
        if state == "missing" {
            missing_mcp.push(harness);
        } else if !ready {
            problems += 1;
            stale_mcp.push(harness);
        }
    }
    if let Some(binary) = pi_binary {
        let (ok, detail) = probe_mcp(Some((binary, vec!["mcp".to_string()], Default::default())));
        line(&mut warnings, Some(ok), &format!("  {:<7} {}", "pi", detail));
        if !ok {
            problems += 1;
            stale_mcp.push("pi");
        }
    }
    if !missing_mcp.is_empty() {
        next_steps.push(format!(
            "everett setup mcp {} --apply",
            missing_mcp.iter().map(|h| format!("--{}", h)).collect::<Vec<_>>().join(" ")
        ));
    }
    if !stale_mcp.is_empty() {
        next_steps.push(format!(
            "everett setup mcp {} --repair --apply",
            stale_mcp.iter().map(|h| format!("--{}", h)).collect::<Vec<_>>().join(" ")
        ));
    }
    if !missing_mcp.is_empty() || !stale_mcp.is_empty() {
        next_steps.push("Restart your MCP client after registering or repairing Everett, then run `everett setup doctor`.".to_string());
    }
    if seen.iter().any(|s| s == "hermes") || crate::install::hermes_active_home().exists() {
        let (hermes_ok, hermes_detail, hermes_step) = crate::install::hermes_plugin_status();
        line(&mut warnings, hermes_ok, &format!("  {:<7} {}", "hermes", hermes_detail));
        if let Some(step) = hermes_step {
            next_steps.push(step.to_string());
        }
    }

    println!("versions:");
    let points = crate::access_points::collect();
    let mut behind = false;
    for point in &points {
        behind |= !point.current();
        line(&mut warnings, Some(point.current()), &format!("  {}: {} ({})", point.name,
            point.version.as_deref().unwrap_or("no version reported"), point.path));
    }
    if points.is_empty() {
        line(&mut warnings, None, "  no everett command, hooks or MCP registrations found");
    }
    if behind {
        next_steps.push("everett setup update --apply".to_string());
    }

    let sessions = crate::registry::scan(hours, false, None, "");
    println!("ping:");
    for (ok, text) in ping_report(&seen, &sessions) {
        line(&mut warnings, ok, &text);
    }
    let (_, totals) = crate::cards::coverage(&sessions);
    line(
        &mut warnings,
        if totals.total() > 0 { Some(true) } else { None },
        &format!(
            "cards (last {} h, interactive): {} sessions, {} agent, {} auto, {} missing",
            crate::fmt::g(hours),
            totals.total(),
            totals.agent,
            totals.auto,
            totals.missing
        ),
    );

    let (key, source) = crate::config::jev_key();
    let forced = crate::config::get("router", Some("EVERETT_ROUTER"), "");
    let source = match source {
        Some(crate::config::JevKeySource::Env) => "TYPESAFE_API_KEY in the environment",
        Some(crate::config::JevKeySource::Config) => "typesafe_api_key in ~/.everett/config.toml",
        None => "an unknown source",
    };
    if key.is_empty() {
        line(&mut warnings, Some(true), "router: local lexical matching (no Jev key; routing stays on this machine)");
    } else if forced == "local" {
        line(&mut warnings, Some(true), "router: local lexical matching (router = local is set; the Jev key is not used)");
    } else {
        match crate::route::check_key(&key) {
            Ok(()) => line(
                &mut warnings,
                Some(true),
                &format!("router: jev (key from {} accepted by Jev; --router local also available)", source),
            ),
            Err(reason) if reason.contains("401") || reason.contains("403") => {
                problems += 1;
                line(
                    &mut warnings,
                    Some(false),
                    &format!(
                        "router: jev key REJECTED ({}; key from {}); route and send fall back to local matching with a warning",
                        reason, source
                    ),
                );
                next_steps.push(format!(
                    "Replace the Jev key ({}): `everett setup --yes --jev-key-env VAR`, or delete it to route locally.",
                    source
                ));
            }
            Err(reason) => line(
                &mut warnings,
                Some(false),
                &format!(
                    "router: jev unreachable ({}; key from {}); route and send fall back to local matching with a warning",
                    reason, source
                ),
            ),
        }
    }

    // A working router says nothing about delivery, so keep the two apart.
    line(&mut warnings, None, "messages: a route that did not send is not sent; done requires a reply");

    let folder = crate::trunk::vault_folder();
    line(
        &mut warnings,
        if folder.is_none() { None } else { Some(true) },
        &format!(
            "vault: {}",
            folder
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not configured (optional)".to_string())
        ),
    );

    if let Some(scheduler) = crate::trunk_schedule::Scheduler::current() {
        let (ok, detail) = scheduler.status();
        if ok == Some(false) {
            problems += 1;
        }
        line(
            &mut warnings,
            ok,
            &format!("trunk schedule: {}", detail),
        );
    } else {
        line(
            &mut warnings,
            None,
            "trunk schedule: automatic scheduling requires macOS launchd or Linux systemd; run `everett memory trunk merge --llm none` manually",
        );
    }
    let (ok, detail) = account_check();
    line(&mut warnings, ok, &detail);
    for (ok, detail) in device_revocation_checks() {
        line(&mut warnings, ok, &detail);
    }
    let warnings_only = warnings.len() - problems;
    println!();
    match (problems, warnings_only) {
        _ if seen.is_empty() => println!("Not ready: no coding agent found yet."),
        (0, 0) => println!("Ready."),
        (0, n) => println!("Ready. {} warning(s) limit what Everett can do.", n),
        (p, _) => println!("{} problem(s) to fix; setup needs attention.", p),
    }
    println!("Next:");
    let steps = if next_steps.is_empty() {
        vec!["everett ls".to_string(), "Use `everett_whoami` in your MCP client to check caller identity.".to_string()]
    } else {
        next_steps
    };
    for step in steps {
        println!("  {}", step);
    }
    if problems > 0 {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_probe_child_gets_the_allowlist_and_never_a_provider_key() {
        if !crate::test_support::isolated("doctor::tests::mcp_probe_child_gets_the_allowlist_and_never_a_provider_key") {
            return;
        }
        let dump = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("probe-env-{}.txt", std::process::id()));
        std::env::set_var("OPENAI_API_KEY", "sk-parent-only");
        let configured = std::collections::HashMap::from([
            ("EVERETT_PROBE_MARKER".to_string(), "configured".to_string()),
            ("EVERETT_PROBE_DUMP".to_string(), dump.display().to_string()),
        ]);
        let script = "for k in OPENAI_API_KEY EVERETT_PROBE_MARKER PATH; do \
             eval \"v=\\${$k-unset}\"; echo \"$k=$v\"; done > \"$EVERETT_PROBE_DUMP\"";
        let launch = Some(("/bin/sh".to_string(), vec!["-c".to_string(), script.to_string()], configured));
        let _ = probe_mcp(launch);
        std::env::remove_var("OPENAI_API_KEY");
        let text = std::fs::read_to_string(&dump).expect("the probe child must run");
        let _ = std::fs::remove_file(&dump);
        assert!(text.contains("OPENAI_API_KEY=unset"), "{text}");
        assert!(text.contains("EVERETT_PROBE_MARKER=configured"), "{text}");
        assert!(!text.contains("PATH=unset"), "{text}");
    }

    #[test]
    fn pi_binary_is_decoded_like_a_js_string() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("everett\\tbin");
        std::fs::write(&binary, b"binary").unwrap();
        let raw = binary.display().to_string();
        let encoded = serde_json::to_string(&raw).unwrap();
        let source = format!("const EVERETT_BIN = existsSync({0}) ? {0} : \"everett\";", encoded);
        assert_eq!(pi_extension_binary(&source), raw);
    }

    #[test]
    fn uncooked_pi_binary_escapes_make_the_extension_stale() {
        let current = crate::install::pi_extension_source();
        let baked = pi_extension_baked(&current).unwrap().to_string();
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("everett\\Users").display().to_string();
        let source = current.replace(&baked, &raw);
        assert!(!pi_extension_current(&source));
    }

    #[test]
    fn owner_label_prefers_the_account_id_from_a_claim_array() {
        assert_eq!(owner_label("github:282002453"), "github:282002453");
        assert_eq!(
            owner_label(r#"["https://everett.raitox.tech","account","github:282002453"]"#),
            "github:282002453"
        );
        assert_eq!(owner_label("[]"), "[]");
    }
}
