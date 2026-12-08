//! Live ping for an open Codex TUI through `codex queue` (Codex 0.174 and newer).
//!
//! `codex queue --thread <id> --message <text>` queues a user message for an existing thread;
//! a Codex TUI that has the thread open submits it as the next turn (about 2 s after queueing
//! when idle, after the current turn when busy). Everett queues a fixed nudge naming only the
//! inbox message ID, never sender text; the session's Everett `UserPromptSubmit` hook then
//! surfaces the message itself. The inbox stays the source of truth.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::error::{EverettError, Result};
use crate::session::Session;

const TIMEOUT_SECS: f64 = 15.0;

fn env_for(session: &Session) -> HashMap<String, std::ffi::OsString> {
    let mut env = crate::execution::child_env(&HashMap::new());
    if let Some(home) = &session.codex_home {
        env.insert("CODEX_HOME".into(), home.as_os_str().to_owned());
    }
    env
}

/// True when the `codex` on PATH has the `queue` subcommand. Checked once per process.
pub fn supported() -> bool {
    if std::env::var_os("EVERETT_CODEX_QUEUE").is_some_and(|v| v == "0") {
        return false;
    }
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let env = crate::execution::child_env(&HashMap::new());
        crate::proc::run_capture(&["codex", "queue", "--help"], None, &env, 5.0)
            .is_ok_and(|out| out.code == 0 && !out.timed_out && out.stdout.contains("--thread") && out.stdout.contains("--message"))
    })
}

/// The argv Everett runs for `message_id`.
pub fn command(session: &Session, message_id: &str) -> Result<Vec<String>> {
    if !crate::inbox::valid_id(&session.id) || !crate::rewake::valid_message_id(message_id) {
        return Err(EverettError::new(2, "codex queue needs a valid session and message ID."));
    }
    Ok(vec![
        "codex".into(), "queue".into(), "--thread".into(), session.id.clone(),
        "--message".into(), crate::rewake::nudge_text_for(&session.id, "codex", &[message_id.to_owned()]),
    ])
}

/// Queue the fixed nudge for `message_id` on the session's thread. Returns Codex's receipt line.
pub fn dispatch(session: &Session, message_id: &str) -> Result<String> {
    let argv = command(session, message_id)?;
    let cwd = (!session.cwd.is_empty() && std::path::Path::new(&session.cwd).is_dir()).then_some(session.cwd.as_str());
    let out = crate::proc::run_capture(&argv, cwd, &env_for(session), TIMEOUT_SECS)
        .map_err(|error| EverettError::new(4, format!("cannot run codex queue: {error}")))?;
    if out.timed_out {
        return Err(EverettError::new(4, "codex queue did not finish within 15 s"));
    }
    if out.code != 0 {
        let detail = out.stderr.lines().chain(out.stdout.lines()).find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
        return Err(EverettError::new(4, format!("codex queue exited {}: {detail}", out.code)));
    }
    Ok(out.stdout.trim().to_owned())
}
