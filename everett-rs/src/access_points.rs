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

/// Long-running Everett processes as (role, program) from `ps` output.
fn running(ps: &str) -> Vec<(String, String)> {
    ps.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let program = words.next().filter(|program| Path::new(program).is_absolute() && is_everett(program))?;
        let mut role = words.next()?;
        if role == "connect" {
            role = words.next()?;
        }
        ["relay", "gateway", "tunnel", "mcp"].contains(&role).then(|| (role.to_owned(), program.to_owned()))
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
    // An isolated Everett home says nothing about the rest of the machine's processes.
    let isolated = std::env::var_os("EVERETT_HOME").is_some_and(|home| !home.is_empty());
    let ps = if isolated { String::new() } else { crate::proc::ps_commands() };
    found.extend(running(&ps).into_iter().map(|(role, path)| (format!("running {role}"), path)));

    let mut known = HashMap::new();
    let mut points: Vec<AccessPoint> = Vec::new();
    for (name, path) in found {
        if points.iter().any(|point| point.name == name && point.path == path) {
            continue;
        }
        let version = version(&path, &mut known);
        points.push(AccessPoint { name, path, version });
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_long_running_everett_processes_only() {
        let ps = "/opt/everett-709eff5 relay\n/usr/bin/vim everett relay\n/opt/everett connect gateway --port 1\n\
                  /opt/everett ls\neverett relay\n";
        assert_eq!(running(ps), [("relay".into(), "/opt/everett-709eff5".into()), ("gateway".into(), "/opt/everett".into())]);
    }

    #[test]
    fn reads_everett_programs_from_hermes_yaml() {
        let yaml = "mcp_servers:\n  everett:\n    command: \"/opt/v1/everett\"\n  other:\n    command: /opt/other\n# x: /opt/everett\n";
        assert_eq!(hermes_programs(yaml), ["/opt/v1/everett"]);
    }
}
