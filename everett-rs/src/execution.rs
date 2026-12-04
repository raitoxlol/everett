use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::{EverettError, Result};

/// Names copied from Everett's own environment into every child it spawns.
///
/// Harness CLIs (Claude Code, Codex, Hermes, ...) authenticate from their own config
/// files, so provider credentials (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
/// `TYPESAFE_API_KEY`, ...) are deliberately absent: Everett must never hand one
/// vendor's key to another vendor's CLI. `EVERETT_*` rides along by prefix below.
const PASS_ENV: &[&str] = &[
    "PATH",
    #[cfg(windows)]
    "PATHEXT",
    "HOME",
    #[cfg(windows)]
    "USERPROFILE",
    #[cfg(windows)]
    "APPDATA",
    #[cfg(windows)]
    "LOCALAPPDATA",
    #[cfg(windows)]
    "SYSTEMROOT",
    #[cfg(windows)]
    "CLAUDE_CODE_GIT_BASH_PATH",
    // Some CLIs resolve config or expand `~` from the passwd entry; keep it in step with HOME.
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "LANGUAGE",
    "TZ",
    "TERM",
    "TMPDIR",
    "TMP",
    "TEMP",
    // Harness config/cache locations when the user relocated them off $HOME.
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    // Git over SSH inside a spawned harness signs with the running agent's socket.
    "SSH_AUTH_SOCK",
    // `hermes` picks its profile by HERMES_HOME; a spawned child must stay in the
    // profile Everett is running under instead of falling back to ~/.hermes.
    "HERMES_HOME",
    "HERMES_PROFILE",
    // Each harness CLI finds its own config and login through these when the owner
    // relocated them. They name folders, never hold credentials.
    "T3CODE_HOME",
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "DEVIN_HOME",
    "PI_CODING_AGENT_DIR",
    "MUSE_DATA_HOME",
    // TLS trust for CLIs behind a custom certificate authority.
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn passes_to_child(name: &str) -> bool {
    PASS_ENV.contains(&name) || name.starts_with("EVERETT_")
}

pub type ChildEnv = HashMap<String, OsString>;

fn inherited_os_env() -> ChildEnv {
    let vars =
        std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value)));
    #[cfg(windows)]
    let vars = vars.map(|(name, value)| (name.to_ascii_uppercase(), value));
    let mut env: ChildEnv = vars.filter(|(name, _)| passes_to_child(name)).collect();
    if env.remove("EVERETT_GATEWAY_OWNER_AGENT").is_some() {
        for key in [
            "EVERETT_SESSION_ID",
            "EVERETT_HARNESS_NAME",
            "EVERETT_GATEWAY_WORKER",
        ] {
            env.remove(key);
        }
    }
    env
}

pub(crate) fn inherited_env() -> HashMap<String, String> {
    inherited_os_env()
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.into_string().ok()?)))
        .collect()
}

/// Environment for a headless harness run: card hooks stay quiet, hop count carries over.
pub fn child_env(extra: &HashMap<String, String>) -> ChildEnv {
    let mut env = inherited_os_env();
    env.insert("EVERETT_SEND".into(), "1".into());
    for (k, v) in extra {
        env.insert(k.clone(), v.into());
    }
    if let Some(path) = env.get_mut("CODEX_HOME").filter(|path| !path.is_empty()) {
        *path =
            crate::adapters::codex::absolute_home(PathBuf::from(path.as_os_str())).into_os_string();
    }
    env
}

/// Headless command that starts a NEW session with this request.
pub fn spawn_command(
    harness: &str,
    text: &str,
    session_id: &str,
    out_file: &str,
) -> Result<Vec<String>> {
    spawn_command_with_selection(
        harness,
        text,
        session_id,
        out_file,
        &crate::capability::Selection::default(),
    )
}

/// Headless start argv. Base flags live here; every provider/model/effort flag
/// comes from capability::validate so execution cannot drift from the matrix.
pub fn spawn_command_with_selection(
    harness: &str,
    text: &str,
    session_id: &str,
    out_file: &str,
    selection: &crate::capability::Selection,
) -> Result<Vec<String>> {
    if crate::harness::EXTERNAL.contains(&harness) {
        return Err(EverettError::new(
            2,
            "External agents must be registered explicitly and are inbox-only; Everett cannot spawn them.",
        ));
    }
    if text.trim().is_empty() {
        return Err(EverettError::new(2, "The request must not be empty."));
    }
    let validated =
        crate::capability::validate(harness, selection).map_err(|error| error.everett())?;
    let (mut cmd, prompt_switch): (Vec<String>, Option<&str>) = match harness {
        "claude" => {
            let base = if session_id.is_empty() {
                vec!["claude".into()]
            } else {
                vec!["claude".into(), "--session-id".into(), session_id.into()]
            };
            (base, Some("--print"))
        }
        "codex" => {
            let mut cmd = vec![
                "codex".into(),
                "exec".into(),
                "--skip-git-repo-check".into(),
            ];
            if !out_file.is_empty() {
                cmd.push("-o".into());
                cmd.push(out_file.into());
            }
            (cmd, None)
        }
        "omp" => (vec!["omp".into()], Some("-p")),
        "pi" => (vec!["pi".into()], Some("-p")),
        "hermes" => (
            vec!["hermes".into(), "chat".into(), "-Q".into()],
            Some("-q"),
        ),
        "grok" => {
            let base = if session_id.is_empty() {
                vec!["grok".into()]
            } else {
                vec!["grok".into(), "--session-id".into(), session_id.into()]
            };
            (base, Some("-p"))
        }
        "devin" => (vec!["devin".into()], Some("-p")),
        "muse" => (vec!["muse".into(), "exec".into()], None),
        other => {
            return Err(EverettError::new(
                2,
                format!(
                    "Cannot spawn harness {:?}; choose one of {}.",
                    other,
                    crate::harness::SPAWNABLE.join(", ")
                ),
            ))
        }
    };
    cmd.extend(validated.argv);
    if let Some(switch) = prompt_switch {
        cmd.push(switch.into());
    }
    cmd.push(text.into());
    Ok(cmd)
}

pub(crate) struct HeadlessCommand {
    pub argv: Vec<String>,
    output: Option<PathBuf>,
}

impl HeadlessCommand {
    pub fn new(harness: &str, text: &str, session_id: &str, out_file: &str) -> Result<Self> {
        Self::new_with_selection(
            harness,
            text,
            session_id,
            out_file,
            &crate::capability::Selection::default(),
        )
    }

    pub fn new_with_selection(
        harness: &str,
        text: &str,
        session_id: &str,
        out_file: &str,
        selection: &crate::capability::Selection,
    ) -> Result<Self> {
        let out_file = if harness == "codex" { out_file } else { "" };
        Ok(Self {
            argv: spawn_command_with_selection(harness, text, session_id, out_file, selection)?,
            output: (!out_file.is_empty()).then(|| PathBuf::from(out_file)),
        })
    }

    pub fn output(&self) -> Option<String> {
        self.output
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .filter(|text| !text.is_empty())
    }
}

impl Drop for HeadlessCommand {
    fn drop(&mut self) {
        if let Some(path) = &self.output {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub(names: &[&str]) {
        for name in names {
            std::env::remove_var(name);
        }
    }

    #[test]
    fn spawned_child_gets_the_allowlist_and_never_a_provider_key() {
        if !crate::test_support::isolated(
            "execution::tests::spawned_child_gets_the_allowlist_and_never_a_provider_key",
        ) {
            return;
        }
        let secrets = [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "TYPESAFE_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
        ];
        for name in secrets {
            std::env::set_var(name, "sk-parent-only");
        }
        std::env::set_var("UNRELATED_PARENT_VAR", "leaked");
        let env = child_env(&HashMap::new());
        scrub(&secrets);
        std::env::remove_var("UNRELATED_PARENT_VAR");

        let command = vec!["/bin/sh".into(), "-c".into(),
            "for k in OPENAI_API_KEY ANTHROPIC_API_KEY TYPESAFE_API_KEY AWS_SECRET_ACCESS_KEY UNRELATED_PARENT_VAR; do \
             eval \"v=\\${$k-unset}\"; echo \"$k=$v\"; done; echo \"PATH=$PATH\"; echo \"EVERETT_SEND=$EVERETT_SEND\""
                .into()];
        let output = crate::proc::run_capture_os(&command, None, &env, 10.0).unwrap();
        assert_eq!(output.code, 0, "{}", output.stderr);
        let mut checked = 0;
        for line in output.stdout.lines() {
            let (name, value) = line.split_once('=').unwrap_or((line, ""));
            match name {
                "PATH" => assert!(!value.is_empty(), "PATH must survive"),
                "EVERETT_SEND" => assert_eq!(value, "1"),
                _ => assert_eq!(value, "unset", "{name} must not reach the child"),
            }
            checked += 1;
        }
        assert_eq!(checked, 7, "every probe line must be observed");
    }

    #[test]
    fn inherited_env_keeps_everett_and_hermes_profile_names() {
        if !crate::test_support::isolated(
            "execution::tests::inherited_env_keeps_everett_and_hermes_profile_names",
        ) {
            return;
        }
        std::env::set_var("EVERETT_HOME", "/tmp/everett-home-test");
        std::env::set_var("HERMES_HOME", "/tmp/hermes-home-test");
        let env = inherited_env();
        assert_eq!(
            env.get("EVERETT_HOME").map(String::as_str),
            Some("/tmp/everett-home-test")
        );
        assert_eq!(
            env.get("HERMES_HOME").map(String::as_str),
            Some("/tmp/hermes-home-test")
        );
        // A relocated harness home must reach the harness, or its CLI cannot find its data.
        std::env::set_var("T3CODE_HOME", "/tmp/t3-home-test");
        assert_eq!(
            inherited_env().get("T3CODE_HOME").map(String::as_str),
            Some("/tmp/t3-home-test")
        );
        std::env::remove_var("T3CODE_HOME");
        std::env::remove_var("EVERETT_HOME");
        std::env::remove_var("HERMES_HOME");
    }

    #[test]
    fn spawn_full_argv_is_exact_for_every_headless_harness() {
        let cases: &[(&str, &[&str])] = &[
            (
                "claude",
                &["claude", "--session-id", "sid", "--print", "hello"],
            ),
            (
                "codex",
                &[
                    "codex",
                    "exec",
                    "--skip-git-repo-check",
                    "-o",
                    "out.txt",
                    "hello",
                ],
            ),
            ("omp", &["omp", "-p", "hello"]),
            ("pi", &["pi", "-p", "hello"]),
            ("hermes", &["hermes", "chat", "-Q", "-q", "hello"]),
            ("grok", &["grok", "--session-id", "sid", "-p", "hello"]),
            ("devin", &["devin", "-p", "hello"]),
            ("muse", &["muse", "exec", "hello"]),
        ];
        for (harness, expected) in cases {
            let argv = spawn_command(harness, "hello", "sid", "out.txt").unwrap();
            assert_eq!(
                argv,
                expected.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "{harness}"
            );
        }
    }
}
