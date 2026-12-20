//! Native user schedules for nightly shared-core merging.

mod systemd;
#[cfg(windows)]
mod windows;

pub use systemd::{render as render_systemd, SystemdUnits};

#[cfg(unix)]
use std::collections::HashMap;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::error::{EverettError, Result};
#[cfg(unix)]
use crate::proc::run_capture;
use crate::session::home;

pub const LABEL: &str = "dev.everett.core-merge";

#[derive(Clone, Copy)]
pub enum Scheduler {
    Launchd,
    Systemd,
    #[cfg(windows)]
    Windows,
}

impl Scheduler {
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "macos") {
            Some(Self::Launchd)
        } else if cfg!(target_os = "linux") {
            Some(Self::Systemd)
        } else {
            #[cfg(windows)]
            { Some(Self::Windows) }
            #[cfg(not(windows))]
            { None }
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Launchd => "launchd",
            Self::Systemd => "systemd user timer",
            #[cfg(windows)]
            Self::Windows => "Windows Task Scheduler",
        }
    }

    pub fn path(self) -> PathBuf {
        match self {
            Self::Launchd => plist_path(),
            Self::Systemd => systemd::timer_path(),
            #[cfg(windows)]
            Self::Windows => windows::path(),
        }
    }

    pub fn preview(self, at: &str, llm: &str) -> Result<String> {
        match self {
            Self::Launchd => Ok(format!(
                "would write {}, then `launchctl bootstrap` it:\n{}",
                self.path().display(), String::from_utf8_lossy(&render_plist(at, llm)?),
            )),
            #[cfg(windows)]
            Self::Windows => windows::preview(at, llm),
            Self::Systemd => {
                let units = render_systemd(at, llm)?;
                Ok(format!(
                    "would write {}, then `systemctl --user daemon-reload` and `systemctl --user enable --now {}.timer`:\n\n# {}\n{}\n# {}\n{}",
                    self.path().display(), LABEL,
                    systemd::service_path().display(), units.service,
                    self.path().display(), units.timer,
                ))
            }
        }
    }

    #[cfg(unix)]
    pub fn install(self, at: &str, llm: &str) -> Result<Map<String, Value>> {
        match self {
            Self::Launchd => {
                let result = install(at, llm, None, None)?;
                if result.get("launchctl_ok").and_then(Value::as_bool) != Some(true) {
                    return Err(EverettError::new(5, format!(
                        "launchctl bootstrap failed; the plist remains at {}. {}",
                        self.path().display(), result.get("stderr").and_then(Value::as_str).unwrap_or(""),
                    )));
                }
                Ok(result)
            }
            Self::Systemd => systemd::install(at, llm),
        }
    }

    #[cfg(unix)]
    pub fn remove(self) -> Result<Map<String, Value>> {
        match self {
            Self::Launchd => Ok(remove(None)),
            Self::Systemd => systemd::remove(),
        }
    }

    #[cfg(windows)]
    pub fn install(self, at: &str, llm: &str) -> Result<Map<String, Value>> {
        windows::install(at, llm)
    }

    #[cfg(windows)]
    pub fn remove(self) -> Result<Map<String, Value>> {
        windows::remove()
    }

    pub fn logs(self) -> String {
        match self {
            Self::Launchd => log_path().display().to_string(),
            #[cfg(windows)]
            Self::Windows => log_path().display().to_string(),
            Self::Systemd => format!("journalctl --user -u {LABEL}.service"),
        }
    }

    pub fn status(self) -> (Option<bool>, String) {
        match self {
            Self::Launchd => {
                if !is_scheduled(None) {
                    return (None, "not scheduled (optional, launchd; `everett memory trunk schedule --apply`)".into());
                }
                if is_stale(None) {
                    return (Some(false), format!("stale ({}); run `everett memory trunk schedule --apply`", self.path().display()));
                }
                (Some(true), format!("configured launchd plist ({})", self.path().display()))
            }
            Self::Systemd => systemd::status(),
            #[cfg(windows)]
            Self::Windows => windows::status(),
        }
    }
}

pub fn plist_path() -> PathBuf {
    home().join("Library").join("LaunchAgents").join(format!("{}.plist", LABEL))
}

pub fn log_path() -> PathBuf {
    home().join(".everett").join("logs").join("merge.log")
}

/// The `everett` binary invocation for this install.
fn everett_command() -> Vec<String> {
    let exe = crate::install::launcher::current()
        .map(|(path, _)| path.to_string_lossy().to_string())
        .unwrap_or_else(|| "everett".to_string());
    vec![exe]
}

fn parse_at(at: &str) -> Result<(i64, i64)> {
    let at = if at.is_empty() { "04:00" } else { at };
    let (hour_s, minute_s) = at.split_once(':').unwrap_or((at, ""));
    let hour: i64 = hour_s
        .parse()
        .map_err(|_| EverettError::new(2, format!("--at must be HH:MM, got {:?}", at)))?;
    let minute: i64 = if minute_s.is_empty() {
        0
    } else {
        minute_s
            .parse()
            .map_err(|_| EverettError::new(2, format!("--at must be HH:MM, got {:?}", at)))?
    };
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return Err(EverettError::new(2, format!("--at must be HH:MM (00-23:00-59), got {:?}", at)));
    }
    Ok((hour, minute))
}

pub fn plist_data(at: &str, llm: &str) -> Result<Map<String, Value>> {
    let (hour, minute) = parse_at(at)?;
    validate_llm(llm)?;
    let log = log_path().to_string_lossy().to_string();
    let mut env = Map::new();
    env.insert(
        "PATH".into(),
        json!(std::env::var("PATH").unwrap_or_else(|_| ":/bin:/usr/bin".to_string())),
    );
    for (k, v) in crate::install::mcp_launch().2 {
        env.insert(k, json!(v));
    }
    let mut args = everett_command();
    args.extend(["trunk", "merge", "--llm", llm].iter().map(|s| s.to_string()));
    let mut d = Map::new();
    d.insert("Label".into(), json!(LABEL));
    d.insert("ProgramArguments".into(), json!(args));
    d.insert("EnvironmentVariables".into(), Value::Object(env));
    let mut interval = Map::new();
    interval.insert("Hour".into(), json!(hour));
    interval.insert("Minute".into(), json!(minute));
    d.insert("StartCalendarInterval".into(), Value::Object(interval));
    d.insert("StandardOutPath".into(), json!(log));
    d.insert("StandardErrorPath".into(), json!(log));
    d.insert("RunAtLoad".into(), json!(false));
    Ok(d)
}

fn validate_llm(llm: &str) -> Result<()> {
    if ["claude", "codex", "none"].contains(&llm) {
        Ok(())
    } else {
        Err(EverettError::new(2, "--llm must be claude, codex, or none."))
    }
}

fn plist_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn plist_value(v: &Value, depth: usize, out: &mut Vec<String>) {
    let ind = "\t".repeat(depth);
    match v {
        Value::Object(map) => {
            out.push(format!("{}<dict>", ind));
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                out.push(format!("{}<key>{}</key>", "\t".repeat(depth + 1), plist_escape(key)));
                plist_value(&map[key], depth + 1, out);
            }
            out.push(format!("{}</dict>", ind));
        }
        Value::Array(items) => {
            out.push(format!("{}<array>", ind));
            for item in items {
                plist_value(item, depth + 1, out);
            }
            out.push(format!("{}</array>", ind));
        }
        Value::String(s) => out.push(format!("{}<string>{}</string>", ind, plist_escape(s))),
        Value::Number(n) => out.push(format!("{}<integer>{}</integer>", ind, n)),
        Value::Bool(b) => out.push(format!("{}<{} />", ind, if *b { "true" } else { "false" })),
        _ => out.push(format!("{}<string></string>", ind)),
    }
}

pub fn render_plist(at: &str, llm: &str) -> Result<Vec<u8>> {
    let data = plist_data(at, llm)?;
    let mut out = vec![
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>".to_string(),
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">"
            .to_string(),
        "<plist version=\"1.0\">".to_string(),
    ];
    plist_value(&Value::Object(data), 0, &mut out);
    out.push("</plist>".to_string());
    Ok((out.join("\n") + "\n").into_bytes())
}

pub fn is_scheduled(path: Option<&PathBuf>) -> bool {
    path.cloned().unwrap_or_else(plist_path).exists()
}

/// The plist exists but its baked ProgramArguments executable is gone or
/// non-executable (e.g. a moved binary): launchd then fails silently.
pub fn is_stale(path: Option<&PathBuf>) -> bool {
    let target = path.cloned().unwrap_or_else(plist_path);
    let Ok(text) = fs::read_to_string(&target) else {
        return false;
    };
    // The plist Everett writes stores ProgramArguments as the first <array>
    // of <string>s; pull its first element without a full plist parser.
    let marker = "<key>ProgramArguments</key>";
    let Some(after) = text.split(marker).nth(1) else {
        return true;
    };
    let Some(start) = after.find("<string>") else {
        return true;
    };
    let rest = &after[start + "<string>".len()..];
    let Some(end) = rest.find("</string>") else {
        return true;
    };
    // Undo plist_escape in reverse: `&amp;` last, so an escaped `&lt;` stays literal.
    let exe = rest[..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    exe.is_empty() || !crate::proc::executable_ok(&exe)
}

#[cfg(unix)]
fn domain() -> String {
    format!("gui/{}", unsafe { libc::getuid() })
}

/// `launchctl` is found through PATH, so it runs with the caller's PATH and HOME only.
#[cfg(unix)]
fn launchctl_env() -> HashMap<String, String> {
    ["PATH", "HOME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect()
}

#[cfg(unix)]
fn launchctl(action: &str, plist: &std::path::Path) -> std::result::Result<crate::proc::RunOutput, String> {
    let command = ["launchctl", action, &domain(), &plist.to_string_lossy()].map(String::from);
    run_capture(&command, None, &launchctl_env(), 15.0)
}

/// Write the plist (idempotent) and `launchctl bootstrap` it.
#[cfg(unix)]
pub fn install(at: &str, llm: &str, path: Option<&PathBuf>, log: Option<&PathBuf>) -> Result<Map<String, Value>> {
    install_inner(at, llm, path, log, &mut |cmd| run_capture(cmd, None, &launchctl_env(), 15.0))
}

#[cfg(unix)]
fn install_inner(
    at: &str,
    llm: &str,
    path: Option<&PathBuf>,
    log: Option<&PathBuf>,
    run: &mut dyn FnMut(&[String]) -> std::result::Result<crate::proc::RunOutput, String>,
) -> Result<Map<String, Value>> {
    let target = path.cloned().unwrap_or_else(plist_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| EverettError::new(2, e.to_string()))?;
    }
    if let Some(parent) = log.cloned().unwrap_or_else(log_path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&target, render_plist(at, llm)?).map_err(|e| EverettError::new(2, e.to_string()))?;
    let _ = fs::set_permissions(&target, PermissionsExt::from_mode(0o644));
    // Bootout first so re-applying with a changed --at/--llm replaces the loaded job;
    // bootout fails harmlessly when nothing is loaded yet.
    let _ = run(&[
        "launchctl".to_string(),
        "bootout".to_string(),
        domain(),
        target.to_string_lossy().to_string(),
    ]);
    let result = run(&[
        "launchctl".to_string(),
        "bootstrap".to_string(),
        domain(),
        target.to_string_lossy().to_string(),
    ]);
    let (ok, stderr) = match result {
        Ok(r) => (r.code == 0, r.stderr.trim().to_string()),
        Err(e) => (false, e),
    };
    let mut r = Map::new();
    r.insert("path".into(), json!(target.to_string_lossy()));
    r.insert("launchctl_ok".into(), json!(ok));
    r.insert("stderr".into(), json!(stderr));
    Ok(r)
}

/// Bootout and delete the plist. Safe to call when nothing is scheduled.
#[cfg(unix)]
pub fn remove(path: Option<&PathBuf>) -> Map<String, Value> {
    let target = path.cloned().unwrap_or_else(plist_path);
    let existed = target.exists();
    if existed {
        let _ = launchctl("bootout", &target);
        let _ = fs::remove_file(&target);
    }
    let mut r = Map::new();
    r.insert("path".into(), json!(target.to_string_lossy()));
    r.insert("removed".into(), json!(existed));
    r
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn stale_when_baked_program_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("dev.everett.core-merge.plist");
        let xml = concat!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>",
            "<key>Label</key><string>dev.everett.core-merge</string>",
            "<key>ProgramArguments</key><array>",
            "<string>/gone/everett</string><string>trunk</string><string>merge</string>",
            "</array></dict></plist>"
        );
        fs::write(&plist, xml).unwrap();
        assert!(is_stale(Some(&plist)));

        let ok = render_plist("04:00", "none").unwrap();
        fs::write(&plist, ok).unwrap();
        assert!(!is_stale(Some(&plist)));
    }

    #[test]
    fn baked_program_with_literal_entity_text_is_not_stale() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("a&lt;b");
        fs::write(&exe, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let plist = dir.path().join("dev.everett.core-merge.plist");
        let xml = format!(
            "<plist><dict><key>ProgramArguments</key><array><string>{}</string></array></dict></plist>",
            plist_escape(&exe.to_string_lossy())
        );
        fs::write(&plist, xml).unwrap();
        assert!(!is_stale(Some(&plist)));
    }

    #[test]
    fn bootout_runs_before_bootstrap() {
        let dir = tempfile::tempdir().unwrap();
        let plist = dir.path().join("dev.everett.core-merge.plist");
        let calls = std::cell::RefCell::new(Vec::new());
        install_inner(
            "04:00",
            "none",
            Some(&plist),
            Some(&plist),
            &mut |cmd| {
                calls.borrow_mut().push(cmd[1].clone());
                Ok(crate::proc::RunOutput {
                    code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: false,
                })
            },
        )
        .unwrap();
        assert_eq!(*calls.borrow(), vec!["bootout", "bootstrap"]);
    }
}
