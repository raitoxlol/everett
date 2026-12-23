//! Which Everett each entry point on this machine starts: the `everett` on PATH,
//! every hook and MCP registration, and Everett processes that stay running.
//! They are registered separately, so one can keep an old version after an upgrade.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{json, Value};

pub struct AccessPoint {
    pub name: String,
    pub path: String,
    /// None when the program is missing or does not report a version.
    pub version: Option<String>,
}

impl AccessPoint {
    pub fn current(&self) -> bool {
        self.version.as_deref() == Some(env!("CARGO_PKG_VERSION"))
    }

    pub fn value(&self) -> Value {
        json!({"name": self.name, "path": self.path, "version": self.version, "current": self.current()})
    }
}

fn is_everett(program: &str) -> bool {
    let name = Path::new(program).file_name().and_then(|name| name.to_str()).unwrap_or_default();
    name == "everett" || name.eq_ignore_ascii_case("everett.exe") || name.starts_with("everett-")
}

/// Version reported by `path`, asked once per program.
fn version(path: &str, known: &mut HashMap<String, Option<String>>) -> Option<String> {
    if let Some(version) = known.get(path) {
        return version.clone();
    }
    let command = [path.to_owned(), "--version".to_owned()];
    let version = crate::proc::run_capture(&command, None, &crate::execution::inherited_env(), 2.0).ok()
        .filter(|out| out.code == 0 && !out.timed_out)
        .and_then(|out| out.stdout.lines().next()?.strip_prefix("everett ").map(|text| text.trim().to_owned()));
    known.insert(path.to_owned(), version.clone());
    version
}

/// `command:` values and assignments in Hermes YAML that start Everett.
fn hermes_programs(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.trim_start_matches("- ").split_once(':'))
        .map(|(_, value)| value.trim().trim_matches(['"', '\'']).to_owned())
        .filter(|value| Path::new(value).is_absolute() && is_everett(value))
        .collect()
}

/// The role of a long-running Everett process, from its arguments.
fn role(words: &[&str]) -> Option<String> {
    let words = if words.first() == Some(&"connect") { &words[1..] } else { words };
    words.first().filter(|role| ["relay", "gateway", "tunnel", "mcp"].contains(role)).map(|role| (*role).to_owned())
}

/// Running Everett processes as (role, path to show, program to ask). `/proc/PID/exe` is the
/// program in memory, even after an update replaced its file.
#[cfg(target_os = "linux")]
fn running() -> Vec<(String, String, String)> {
    let mut found: Vec<(String, String, String)> = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let process = entry.path();
        // Another user's process has no readable link.
        let Ok(program) = std::fs::read_link(process.join("exe")) else { continue };
        let line = std::fs::read(process.join("cmdline")).unwrap_or_default();
        let words: Vec<String> = line.split(|byte| *byte == 0).map(|word| String::from_utf8_lossy(word).into_owned()).collect();
        let Some((first, rest)) = words.split_first().filter(|(first, _)| is_everett(first)) else { continue };
        let Some(role) = role(&rest.iter().map(String::as_str).collect::<Vec<_>>()) else { continue };
        let program = program.to_string_lossy();
        let shown = program.strip_suffix(" (deleted)").map_or_else(|| program.to_string(), |_| format!("{first}, since replaced"));
        if !found.iter().any(|(known, path, _)| *known == role && *path == shown) {
            found.push((role, shown, process.join("exe").to_string_lossy().into_owned()));
        }
    }
    found
}

/// Elsewhere only the file a process was started from can be asked.
#[cfg(not(target_os = "linux"))]
fn running() -> Vec<(String, String, String)> {
    crate::proc::ps_commands().lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (program, rest) = words.split_first().filter(|(program, _)| Path::new(program).is_absolute() && is_everett(program))?;
        Some((role(rest)?, (*program).to_owned(), (*program).to_owned()))
    }).collect()
}

pub fn collect() -> Vec<AccessPoint> {
    let mut found: Vec<(String, String)> = Vec::new();
    if let Some(path) = crate::proc::which("everett", &std::env::var("PATH").unwrap_or_default()) {
        found.push(("command".into(), path));
    }
    for harness in ["claude", "codex", "omp", "pi", "grok", "devin", "muse"] {
        found.extend(crate::install::hook_programs(harness).into_iter().map(|path| (format!("{harness} hooks"), path)));
        if let Some(path) = crate::install::mcp_program(harness) {
            found.push((format!("{harness} mcp"), path));
        }
    }
    let hermes = crate::install::hermes_active_home();
    let text = std::fs::read_to_string(hermes.join("config.yaml")).unwrap_or_default();
    found.extend(hermes_programs(&text).into_iter().map(|path| ("hermes config".to_owned(), path)));
    // Settings can name any program. Only ask the ones that are Everett.
    found.retain(|(_, path)| is_everett(path));
    let mut found: Vec<(String, String, String)> = found.into_iter().map(|(name, path)| (name, path.clone(), path)).collect();
    // An isolated Everett home says nothing about the rest of the machine's processes.
    if !std::env::var_os("EVERETT_HOME").is_some_and(|home| !home.is_empty()) {
        found.extend(running().into_iter().map(|(role, path, program)| (format!("running {role}"), path, program)));
    }

    let mut known = HashMap::new();
    let mut points: Vec<AccessPoint> = Vec::new();
    for (name, path, program) in found {
        if points.iter().any(|point| point.name == name && point.path == path) {
            continue;
        }
        let version = version(&program, &mut known);
        points.push(AccessPoint { name, path, version });
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_long_running_roles_only() {
        assert_eq!(role(&["relay"]).as_deref(), Some("relay"));
        assert_eq!(role(&["connect", "gateway", "--port", "1"]).as_deref(), Some("gateway"));
        assert_eq!(role(&["ls"]), None);
        assert!(is_everett("/opt/everett-709eff5") && !is_everett("/usr/bin/vim"));
    }

    #[test]
    fn reads_everett_programs_from_hermes_yaml() {
        let yaml = "mcp_servers:\n  everett:\n    command: \"/opt/v1/everett\"\n  other:\n    command: /opt/other\n# x: /opt/everett\n";
        assert_eq!(hermes_programs(yaml), ["/opt/v1/everett"]);
    }
}
