//! `everett setup uninstall`: take Everett's registrations back out of harness settings.
//!
//! A dry run unless `--apply`. Only what Everett writes is removed: its exact
//! hook commands and MCP launches, the retired Python package's equivalents, and
//! extension files that match a released template. A wrapper or any other entry
//! that merely names Everett stays. Files that cannot be edited safely are left
//! alone and listed for the user. `~/.everett` and the binary are never touched.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Item};

use super::settings::SettingsFile;
use super::*;
use crate::adapters::pi;

/// SHA-256 of every extension template Everett has shipped, with LF line ends
/// and the install-time binary path put back to `__EVERETT_BIN__`. Keep old
/// entries: they are how an install that was never refreshed is recognized.
const SHIPPED_EXTENSIONS: &[&str] = &[
    // OMP: 1.4, 1.5-1.6, 2.0-2.1, 2.2-2.5, 2.6
    "b1e6db9bc73ac45f242aee505df3a4b84a0e32830a54284d7f091233a372fd9e",
    "89997b62c85882e4bcb56ffda08540d80c4384310f717925617d64f24bb1a33e",
    "697565230d5c09ab25b8e75262375871acf7c9252d8b5f48e1f86f078f7b3b6e",
    "85163e6723a162d994313c35dd86e0453daeebd686a29ac75048c3de0c33dcf7",
    "a390ecf493b11c631e8aac645e39010d1e2f271f7960c204546751e60e33c9a7",
    // Pi: 2.0-2.3, 2.4-2.6, next (wake watcher)
    "c78e34142e0e413779a03b2fc121fffe5951ba6a6d25e75cdf364822c05e4f67",
    "be7080be951084ad29e586e93002c2a557d1c053f6ec953e745e32f3e3a71e76",
    "37c7828ed427bae4fb37ef0f8365ea1ac12a651397cc6c207cd6e47ca985d336",
];

const CODEX_PLUGIN: &str = "everett-direct@everett-direct-local";
const CODEX_MARKETPLACE: &str = "everett-direct-local";

/// A file Everett may have registered itself in.
struct Target {
    harness: &'static str,
    path: PathBuf,
    name: &'static str,
    extension: bool,
    hooks: bool,
    servers: Option<&'static str>,
}

/// What one target needs.
#[derive(Default)]
struct Plan {
    /// What would be removed, in words. Empty when there is nothing to do.
    removes: Vec<String>,
    /// Entries that name Everett but are not Everett's to remove.
    kept: Vec<String>,
    /// Why the user has to edit this file themselves.
    manual: Option<String>,
    /// The text the plan was made from, and its replacement (`None` deletes).
    original: String,
    updated: Option<String>,
}

fn targets() -> Vec<Target> {
    let mut targets: Vec<Target> = Vec::new();
    let mut add = |harness, path: PathBuf, name: &'static str, extension, hooks, servers| {
        // The same file reached by two spellings of a profile is one target.
        let key = |path: &Path| match (path.parent().and_then(|dir| fs::canonicalize(dir).ok()), path.file_name()) {
            (Some(dir), Some(file)) => dir.join(file),
            _ => path.to_path_buf(),
        };
        match targets.iter_mut().find(|target| key(&target.path) == key(&path)) {
            Some(target) => {
                target.hooks |= hooks;
                target.servers = target.servers.or(servers);
            }
            None => targets.push(Target { harness, path, name, extension, hooks, servers }),
        }
    };

    // Releases before the profile was followed wrote to the default one, so
    // look there as well as in the selected and the saved profile.
    let default = home().join(".claude");
    let mut claude_profiles = vec![(claude::config_dir(), claude::state_file())];
    claude_profiles.extend(claude::saved_dir().map(|dir| (dir.clone(), dir.join(".claude.json"))));
    claude_profiles.push((default, home().join(".claude.json")));
    for (dir, state) in claude_profiles {
        add("claude", dir.join("settings.json"), "settings.json", false, true, None);
        add("claude", state, ".claude.json", false, false, Some("mcpServers"));
    }
    for dir in codex_homes() {
        add("codex", dir.join("hooks.json"), "hooks.json", false, true, None);
        add("codex", dir.join("config.toml"), "config.toml", false, false, Some("mcp_servers"));
    }
    add("grok", settings_path("grok"), "everett.json", false, true, None);
    add("grok", mcp_path("grok"), "config.toml", false, false, Some("mcp_servers"));
    add("omp", mcp_path("omp"), "mcp.json", false, false, Some("mcpServers"));
    add("omp", omp_extension_path(), "everett.ts", true, false, None);
    for dir in [pi::agent_dir(), home().join(".pi/agent")] {
        add("pi", dir.join("extensions").join("everett.ts"), "everett.ts", true, false, None);
    }
    add("devin", settings_path("devin"), "config.json", false, true, None);
    add("devin", mcp_path("devin"), "mcp_config.json", false, false, Some("mcpServers"));
    add("muse", settings_path("muse"), "settings.json", false, true, Some("mcp_servers"));
    targets
}

fn codex_homes() -> Vec<PathBuf> {
    let mut homes = vec![codex::data_home()];
    if homes[0] != home().join(".codex") {
        homes.push(home().join(".codex"));
    }
    homes
}

fn hook_scripts() -> impl Iterator<Item = &'static str> {
    HOOKS.iter().flat_map(|(_, hooks)| hooks.iter().map(|(_, script, _)| *script))
}

fn names_everett(text: &str) -> bool {
    text.to_ascii_lowercase().contains("everett")
}

/// For a file that cannot be parsed: could it hold one of Everett's entries?
/// A renamed binary is only recognizable by the hook script it runs.
fn may_register_everett(text: &str) -> bool {
    names_everett(text) || hook_scripts().any(|script| text.contains(script))
}

/// Exactly `<everett> hook <script>`, or the retired package's `<python>
/// <...>/everett/hooks/<script>.py`. Anything longer is someone's wrapper.
fn owned_hook(command: &str, own_exe: &str) -> bool {
    let Some(tokens) = command_tokens(command) else { return false };
    if hook_scripts().any(|script| own_hook_form_tokens(&tokens, script, own_exe)) {
        return true;
    }
    let [interpreter, path] = tokens.as_slice() else { return false };
    let interpreter = interpreter.rsplit(['/', '\\']).next().unwrap_or_default();
    let path = path.replace('\\', "/");
    interpreter.to_ascii_lowercase().starts_with("python")
        && hook_scripts().any(|script| path.ends_with(&format!("/everett/hooks/{script}.py")))
}

/// An `everett` MCP server that starts this program's stdio server.
fn owned_server(entry: &Value, own_exe: &str) -> bool {
    let Some(entry) = entry.as_object() else { return false };
    if entry.get("url").and_then(Value::as_str).is_some_and(|url| !url.is_empty()) {
        return false;
    }
    if is_legacy_mcp(entry) {
        return true;
    }
    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .and_then(|args| args.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
    let stdio = match args.as_deref() {
        Some(["mcp"]) => true,
        Some(["mcp", "--harness", harness]) => crate::host::DETECTABLE.contains(harness),
        _ => false,
    };
    let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
    let name = Path::new(command).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    stdio
        && (name == "everett"
            || (cfg!(windows) && name.eq_ignore_ascii_case("everett.exe"))
            || same_file(command, own_exe))
}

/// Remove Everett's hooks, returning the events changed and the events that
/// still hold something naming Everett.
fn strip_hooks(data: &mut Map<String, Value>, own_exe: &str) -> (Vec<String>, Vec<String>) {
    let (mut changed, mut kept, mut emptied) = (Vec::new(), Vec::new(), Vec::new());
    let Some(events) = data.get_mut("hooks").and_then(Value::as_object_mut) else {
        return (changed, kept);
    };
    for (event, groups) in events.iter_mut() {
        if let Some(groups) = groups.as_array_mut() {
            let mut removed = false;
            groups.retain_mut(|group| {
                let Some(group) = group.as_object_mut() else { return true };
                let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
                let before = hooks.len();
                hooks.retain(|hook| {
                    !hook.get("command").and_then(Value::as_str).is_some_and(|command| owned_hook(command, own_exe))
                });
                if hooks.len() == before {
                    return true;
                }
                removed = true;
                // Drop a group this emptied, unless it carries more than a matcher.
                !(hooks.is_empty() && group.keys().all(|key| key == "hooks" || key == "matcher"))
            });
            if removed {
                changed.push(event.clone());
                if groups.is_empty() {
                    emptied.push(event.clone());
                }
            }
        }
        if names_everett(&groups.to_string()) {
            kept.push(event.clone());
        }
    }
    // `retain` keeps the user's key order; `remove` would not.
    events.retain(|event, _| !emptied.contains(event));
    if events.is_empty() && !changed.is_empty() {
        data.retain(|key, _| key != "hooks");
    }
    (changed, kept)
}

fn describe_hooks(events: &[String]) -> String {
    format!("hooks ({})", events.join(", "))
}

const SERVER: &str = "the everett MCP server";

fn kept_server() -> String {
    "an \"everett\" MCP server that does not launch Everett the way setup does".to_string()
}

fn plan_json(target: &Target, text: &str, own_exe: &str, plan: &mut Plan) -> std::result::Result<(), String> {
    let mut data = parse_settings_json(&target.path, text)?;
    if target.hooks {
        let (changed, kept) = strip_hooks(&mut data, own_exe);
        if !changed.is_empty() {
            plan.removes.push(describe_hooks(&changed));
        }
        if !kept.is_empty() {
            plan.kept.push(format!("hooks naming Everett that it did not write ({})", kept.join(", ")));
        }
    }
    if let Some(key) = target.servers {
        let mut emptied = false;
        if let Some(servers) = data.get_mut(key).and_then(Value::as_object_mut) {
            if let Some(entry) = servers.get("everett") {
                if owned_server(entry, own_exe) {
                    servers.retain(|name, _| name != "everett");
                    emptied = servers.is_empty();
                    plan.removes.push(SERVER.to_string());
                } else {
                    plan.kept.push(kept_server());
                }
            }
        }
        if emptied {
            data.retain(|name, _| name != key);
        }
    }
    // Grok loads every file in its hooks directory; ours is empty once stripped.
    let drop_file = target.harness == "grok" && target.name == "everett.json" && data.is_empty();
    if !plan.removes.is_empty() && !drop_file {
        plan.updated = Some(settings_json(&data).map_err(|error| error.to_string())?);
    }
    Ok(())
}

fn plan_toml(text: &str, own_exe: &str, plan: &mut Plan) -> std::result::Result<(), String> {
    let data = parse_mcp_toml(text)?;
    let Some(entry) = data.get("mcp_servers").and_then(|servers| servers.get("everett")) else {
        return Ok(());
    };
    if !owned_server(entry, own_exe) {
        plan.kept.push(kept_server());
        return Ok(());
    }
    let mut document: DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| error.to_string())?;
    let servers = document
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .ok_or("mcp_servers must be a table")?;
    let removed = servers.remove("everett");
    let empty = servers.is_empty();
    // A comment above the removed header belongs to the user; keep it.
    let comment = removed
        .as_ref()
        .and_then(Item::as_table)
        .and_then(|table| table.decor().prefix())
        .and_then(|prefix| prefix.as_str())
        .filter(|prefix| prefix.contains('#'))
        .map(str::to_string);
    if empty && !document.get("mcp_servers").and_then(Item::as_table).is_some_and(|table| !table.is_implicit()) {
        document.remove("mcp_servers");
    }
    if let Some(comment) = comment {
        let trailing = format!("{}{}", comment, document.trailing().as_str().unwrap_or_default());
        document.set_trailing(trailing);
    }
    plan.removes.push(SERVER.to_string());
    plan.updated = Some(document.to_string());
    Ok(())
}

/// Put the install-time binary path back to the template's placeholder.
fn unbake(line: &str) -> &str {
    let body = line.trim_end_matches('\n');
    let literal = body.strip_prefix("const installedBinary = ").and_then(|rest| rest.strip_suffix(';'));
    if literal.is_some_and(|literal| serde_json::from_str::<String>(literal).is_ok()) {
        return "const installedBinary = \"__EVERETT_BIN__\";\n";
    }
    let path = body
        .strip_prefix("const EVERETT_BIN = existsSync(\"")
        .and_then(|rest| rest.split_once("\") ? \""));
    if path.is_some_and(|(first, rest)| rest.strip_suffix("\" : \"everett\";") == Some(first)) {
        return "const EVERETT_BIN = existsSync(\"__EVERETT_BIN__\") ? \"__EVERETT_BIN__\" : \"everett\";\n";
    }
    line
}

fn template_digest(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let unbaked: String = text.split_inclusive('\n').map(unbake).collect();
    hex::encode(Sha256::digest(unbaked.as_bytes()))
}

/// A released template, or the retired package's two-line re-export.
fn everett_extension(text: &str) -> bool {
    if SHIPPED_EXTENSIONS.contains(&template_digest(text).as_str()) {
        return true;
    }
    let lines: Vec<&str> = text.lines().collect();
    let [header, export] = lines.as_slice() else { return false };
    *header == "// Everett session cards + shared core (installed by `everett install-hooks --omp`)."
        && export.starts_with("export { default } from \"")
        && export.ends_with("/everett/hooks/omp_session_start.mjs\";")
}

fn plan(target: &Target, own_exe: &str) -> Plan {
    let mut plan = Plan::default();
    let link = match fs::symlink_metadata(&target.path) {
        Ok(metadata) => metadata.file_type().is_symlink(),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return plan,
        Err(error) => {
            plan.manual = Some(format!("cannot inspect it ({error})"));
            return plan;
        }
    };
    match fs::metadata(&target.path) {
        Ok(metadata) if metadata.is_file() => {}
        // A dangling link registers nothing.
        Err(error) if link && error.kind() == ErrorKind::NotFound => return plan,
        _ => {
            plan.manual = Some("it is not a readable regular file".into());
            return plan;
        }
    }
    let bytes = match fs::read(&target.path) {
        Ok(bytes) => bytes,
        Err(error) => {
            plan.manual = Some(format!("cannot read it ({error})"));
            return plan;
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            if may_register_everett(&String::from_utf8_lossy(error.as_bytes())) {
                plan.manual = Some("it is not UTF-8; remove Everett's entries from it".into());
            }
            return plan;
        }
    };
    if target.extension {
        if everett_extension(&text) {
            plan.removes.push("the Everett extension".into());
        } else if names_everett(&text) {
            plan.manual = Some(
                "it differs from every extension Everett has shipped (edited?); delete it if you no longer want it".into(),
            );
        } else {
            plan.kept.push("a file at Everett's extension path that Everett did not write".into());
        }
    } else {
        let planned = if target.name.ends_with(".toml") {
            plan_toml(&text, own_exe, &mut plan)
        } else {
            plan_json(target, &text, own_exe, &mut plan)
        };
        // Parser messages quote the file, which may hold secrets, so say less.
        if planned.is_err() {
            plan = Plan::default();
            if may_register_everett(&text) {
                plan.manual = Some(
                    "Everett cannot parse it (a comment or syntax error?); remove Everett's hooks and \"everett\" MCP server from it".into(),
                );
            }
        }
    }
    if link && !plan.removes.is_empty() {
        let real = fs::canonicalize(&target.path).unwrap_or_else(|_| target.path.clone());
        plan.manual = Some(if target.extension {
            format!("it is a link to {}, so it was not removed; delete the link", real.display())
        } else {
            format!(
                "it is a link, so it was not rewritten; remove {} from {}",
                plan.removes.join(" and "),
                real.display()
            )
        });
        plan.removes.clear();
    }
    plan.original = text;
    plan
}

/// Back up, then rewrite or delete. Refuses a file that changed since planning.
fn execute(target: &Target, plan: &Plan) -> std::result::Result<PathBuf, String> {
    let changed = || "it changed while Everett was reading it; run the command again".to_string();
    let backup = match &plan.updated {
        Some(updated) => {
            let parent = target.path.parent().ok_or("it has no parent directory")?;
            let settings = SettingsFile::open(parent, target.name)?;
            if settings.text != plan.original {
                return Err(changed());
            }
            settings.replace(updated)?.ok_or_else(changed)?
        }
        None => {
            let saved = backup(&target.path).ok_or("it could not be backed up")?;
            if fs::read(&target.path).ok().as_deref() != Some(plan.original.as_bytes()) {
                return Err(changed());
            }
            fs::remove_file(&target.path).map_err(|error| format!("cannot remove it ({error})"))?;
            saved
        }
    };
    Ok(backup)
}

/// Everett registrations that belong to another program's own tooling.
fn other_registrations() -> Vec<String> {
    let mut steps = Vec::new();
    if let Some(scheduler) = crate::trunk_schedule::Scheduler::current() {
        #[cfg(windows)]
        let scheduled = scheduler.status().0.is_some();
        #[cfg(not(windows))]
        let scheduled = scheduler.path().exists() || scheduler.path().with_extension("service").exists();
        if scheduled {
            steps.push(format!("{} nightly merge: `everett memory trunk schedule --remove --apply`", scheduler.name()));
        }
    }
    let hermes = hermes_active_home();
    if hermes.join("plugins").join("everett-hermes").exists() {
        steps.push(format!("Hermes plugin in {}: `hermes plugins remove everett-hermes`", hermes.display()));
    }
    let config = hermes.join("config.yaml");
    if hermes_yaml_flags(&fs::read_to_string(&config).unwrap_or_default()).2 {
        steps.push(format!("remove mcp_servers.everett from {} (Everett does not edit YAML)", config.display()));
    }
    for dir in codex_homes() {
        let path = dir.join("config.toml");
        let Some(data) = fs::read_to_string(&path).ok().and_then(|text| parse_mcp_toml(&text).ok()) else {
            continue;
        };
        let listed = |table: &str, key: &str| data.get(table).and_then(|table| table.get(key)).is_some();
        if listed("plugins", CODEX_PLUGIN) {
            steps.push(format!("Codex plugin in {}: `codex plugin remove {CODEX_PLUGIN}`", path.display()));
        }
        if listed("marketplaces", CODEX_MARKETPLACE) {
            steps.push(format!(
                "Codex marketplace in {}: `codex plugin marketplace remove {CODEX_MARKETPLACE}`",
                path.display()
            ));
        }
    }
    let keys = fs::read_to_string(home().join(".ssh/authorized_keys")).unwrap_or_default();
    for (_, client) in keys.lines().filter_map(|line| line.rsplit_once("# everett-peer:")) {
        let step = format!("SSH peer key: `everett connect peer revoke {}`", shlex_quote(client.trim()));
        if !steps.contains(&step) {
            steps.push(step);
        }
    }
    steps
}

/// Print the plan, or with `apply` carry it out. Returns 1 when `apply` left an
/// Everett registration behind in a file it could not edit.
pub fn run(apply: bool) -> i32 {
    let own_exe = exe();
    let (mut done, mut kept, mut by_hand) = (Vec::new(), Vec::new(), Vec::new());
    let mut blocked = false;
    for target in targets() {
        let mut plan = plan(&target, &own_exe);
        let label = format!("{}: {}", target.harness, target.path.display());
        kept.extend(plan.kept.drain(..).map(|note| format!("{label}: {note}, left in place")));
        let what = plan.removes.join(" and ");
        if !plan.removes.is_empty() {
            if !apply {
                done.push(format!("{label}: would remove {what}"));
            } else {
                match execute(&target, &plan) {
                    Ok(saved) => done.push(format!("{label}: removed {what} (backup {})", saved.display())),
                    Err(error) => plan.manual = Some(format!("{error}; remove {what}")),
                }
            }
        }
        if let Some(reason) = plan.manual {
            blocked = true;
            by_hand.push(format!("{label}: {reason}"));
        }
    }
    by_hand.extend(other_registrations());

    println!("everett setup uninstall{}", if apply { "" } else { " (dry run: nothing has changed)" });
    let removals = !done.is_empty();
    if !removals {
        println!("Nothing to remove: no Everett hooks, MCP servers or extensions that can be removed automatically.");
    }
    for (heading, lines) in [("", done), ("Not Everett's own:", kept), ("By hand:", by_hand)] {
        if lines.is_empty() {
            continue;
        }
        if !heading.is_empty() {
            println!("\n{heading}");
        }
        for line in lines {
            println!("  {line}");
        }
    }
    println!("\nKept: ~/.everett (cards, memory, config) and the everett binary.");
    if removals && !apply {
        println!("Run `everett setup uninstall --apply` to remove them; each file is backed up first.");
    } else if removals {
        println!("Restart running agents so they stop calling Everett.");
    }
    i32::from(apply && blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_extension_templates_are_recorded_as_shipped() {
        for template in [include_str!("../omp_session_start.mjs"), include_str!("../pi_session_start.ts")] {
            let digest = template_digest(template);
            assert!(
                SHIPPED_EXTENSIONS.contains(&digest.as_str()),
                "an extension template changed: add {digest} to SHIPPED_EXTENSIONS and keep the old entries"
            );
        }
    }

    fn stripped_toml(text: &str) -> String {
        let mut plan = Plan::default();
        plan_toml(text, "/opt/everett", &mut plan).unwrap();
        plan.updated.expect("an Everett server to remove")
    }

    #[test]
    fn every_toml_spelling_of_the_server_is_removed_and_comments_stay() {
        let server = "command = \"everett\"\nargs = [\"mcp\"]\n";
        assert_eq!(stripped_toml(&format!("[mcp_servers.everett]\n{server}")), "");
        assert_eq!(
            stripped_toml("mcp_servers = { everett = { command = \"everett\", args = [\"mcp\"] } }\na = 1\n"),
            "a = 1\n"
        );
        assert_eq!(
            stripped_toml("mcp_servers.everett.command = \"everett\"\nmcp_servers.everett.args = [\"mcp\"]\na = 1\n"),
            "a = 1\n"
        );
        assert_eq!(
            stripped_toml("[mcp_servers]\neverett = { command = \"everett\", args = [\"mcp\"] }\n"),
            "[mcp_servers]\n"
        );
        assert_eq!(
            stripped_toml(&format!("a = 1\n\n# my note\n[mcp_servers.everett]\n{server}")),
            "a = 1\n\n# my note\n"
        );
    }

    #[test]
    fn quoted_windows_commands_are_recognized_and_wrappers_are_not() {
        let own = r"C:\tools\everett.exe";
        assert!(owned_hook(r"'C:\tools\everett.exe' hook claude_stop", own));
        assert!(owned_hook(r"'C:\Python312\python.exe' 'C:\site-packages\everett\hooks\claude_stop.py'", own));
        assert!(!owned_hook(r"cmd /c 'C:\tools\everett.exe' hook claude_stop", own));
        // Another directory's everett.exe is recognized by name where `\` separates paths.
        assert_eq!(owned_hook(r"'D:\other\everett.exe' hook claude_stop", own), cfg!(windows));
        // Unquoted backslashes read as escapes, so this stays for the user.
        assert!(!owned_hook(r"C:\other\everett.exe hook claude_stop", own));
    }

    #[test]
    fn installed_extensions_match_whatever_path_was_baked_in() {
        let omp = include_str!("../omp_session_start.mjs");
        let pi = include_str!("../pi_session_start.ts");
        for path in ["/opt/everett/bin/everett", r"C:\Users\me\everett.exe"] {
            let quoted = serde_json::to_string(path).unwrap();
            assert!(everett_extension(&omp.replace("\"__EVERETT_BIN__\"", &quoted)));
            let installed = pi.replace("__EVERETT_BIN__", path);
            assert!(everett_extension(&installed));
            assert!(everett_extension(&installed.replace('\n', "\r\n")));
            assert!(!everett_extension(&format!("{installed}\n// mine\n")));
        }
        assert!(!everett_extension(&omp.replace("\"__EVERETT_BIN__\"", "process.env.MINE")));
    }
}
