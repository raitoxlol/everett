//! The voices in the demo are scripted. Delivery, acknowledgements, correlation,
//! and reopening by question ID all go through the normal executable.
use super::{terminal_error, Board, EverettError, Output, Result, Watch};
use serde_json::{json, Value};
use std::{fs, io, path::Path, process::Command, time::Duration};

const QUESTION: &str = "Can we ship automatic upload retries?";
const RESPONDERS: [(&str, &str, &str); 3] = [
    ("claude", "api", "Only if a retry cannot save the same file twice. Reuse the upload ID."),
    ("codex", "tests", "Test a lost response after a successful save. Assert one file and one charge."),
    ("pi", "rollout", "Start with one project. Track duplicate uploads before expanding."),
];

fn demo_error(error: impl std::fmt::Display) -> EverettError {
    EverettError::new(4, format!("Local demo failed: {error}"))
}

fn seed(home: &Path) -> io::Result<()> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    let cwd = home.join("uploads");
    for (file, row) in [
        (
            ".claude/projects/uploads/api.jsonl",
            json!({"type":"user","sessionId":"api","timestamp":timestamp,
            "cwd":cwd,"message":{"role":"user","content":"Review the upload API"}}),
        ),
        (
            ".codex/sessions/2026/01/01/rollout-tests.jsonl",
            json!({"type":"session_meta","timestamp":timestamp,
            "payload":{"id":"tests","cwd":cwd,"timestamp":timestamp}}),
        ),
        (
            ".pi/agent/sessions/uploads/rollout.jsonl",
            json!({"type":"session","version":3,"id":"rollout",
            "cwd":cwd,"timestamp":timestamp,"title":"Rollout plan"}),
        ),
    ] {
        let path = home.join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, format!("{row}\n"))?;
    }
    Ok(())
}

fn run_cli(home: &Path, actor: Option<usize>, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new(std::env::current_exe().map_err(demo_error)?);
    child
        .env_clear()
        .current_dir(home)
        .args(args)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("EVERETT_HOME", home)
        .env("TEMP", home)
        .env("TMP", home)
        .env("TMPDIR", home)
        .env("PATH", home.join("empty-bin"))
        .env("EVERETT_NOTIFY", "none")
        .env("EVERETT_ROUTER", "local");
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        child.env("SystemRoot", system_root);
    }
    if let Some(index) = actor {
        let (harness, id, _) = RESPONDERS[index];
        child.env("EVERETT_SESSION_ID", id).env("EVERETT_HARNESS_NAME", harness);
    }
    let result = child.output().map_err(demo_error)?;
    if !result.status.success() {
        return Err(demo_error(String::from_utf8_lossy(&result.stderr).trim()));
    }
    Ok(result.stdout)
}

fn snapshot(home: &Path, args: &[&str]) -> Result<Board> {
    let mut board: Board = serde_json::from_slice(&run_cli(home, None, args)?).map_err(demo_error)?;
    board.demo = true;
    Ok(board)
}

pub(super) fn run(output: &Output) -> Result<()> {
    let home = tempfile::Builder::new().prefix("everett-demo-").tempdir().map_err(demo_error)?;
    let home = home.path();
    seed(home).map_err(demo_error)?;
    let mut board =
        snapshot(home, &["ask", QUESTION, "--to", "api", "--to", "tests", "--to", "rollout", "--json"])?;
    let id = board.question_id.clone().ok_or_else(|| demo_error("no question ID"))?;
    let mut watch = if output.interactive() && std::env::var_os("EVERETT_NO_ANIM").is_none() {
        Some(Watch::open().map_err(terminal_error)?)
    } else {
        None
    };
    // A different pickup and reply order demonstrates independent answers.
    for (index, reply) in [(1, false), (0, false), (1, true), (2, false), (2, true), (0, true)] {
        if let Some(ui) = watch.as_mut() {
            if !ui.show(&board, Duration::from_millis(660)).map_err(terminal_error)? {
                return Ok(());
            }
        }
        let mid = board
            .results
            .get(index)
            .and_then(|r| r.message_id.as_deref())
            .ok_or_else(|| demo_error("missing local request"))?;
        if reply {
            run_cli(home, Some(index), &["reply", mid, RESPONDERS[index].2])?;
        } else {
            let raw = run_cli(home, Some(index), &["inbox", "--message", mid, "--json"])?;
            let receipt: Value = serde_json::from_slice(&raw).map_err(demo_error)?;
            if receipt["messages"][0]["id"] != mid || receipt["messages"][0]["text"] != QUESTION {
                return Err(demo_error("the intended session did not pick up its question"));
            }
        }
        board = snapshot(home, &["answers", &id, "--json"])?;
    }
    if board.replied() != RESPONDERS.len() {
        return Err(demo_error("missing reply"));
    }
    if let Some(ui) = watch.as_mut() {
        ui.show(&board, Duration::from_millis(1800)).map_err(terminal_error)?;
    }
    drop(watch);
    output.print(&board);
    Ok(())
}
