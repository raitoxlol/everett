"""Run the Windows wake CLI against a native fake Claude connector and daemon."""
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


SESSION = "12345678-1234-4321-8765-123456789abc"
CLIENT = r"""
use std::{env, io::Write, os::windows::io::AsRawHandle, process, thread, time::Duration};

#[link(name = "kernel32")]
extern "system" {
    fn GetConsoleMode(handle: *mut std::ffi::c_void, mode: *mut u32) -> i32;
}

// Everett launches harnesses with an allowlisted environment, so fixture data
// travels in files beside this executable rather than in environment variables.
fn fixture_file(name: &str) -> std::path::PathBuf {
    env::current_exe().unwrap().parent().unwrap().join(name)
}

fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => println!("2.1.330 (Claude Code fixture)"),
        Some("agents") => print!("{}", std::fs::read_to_string(fixture_file("fixture-agents.json")).unwrap()),
        Some("--resume") => {
            assert_eq!(args.len(), 3);
            assert_eq!(args[1], "12345678-1234-4321-8765-123456789abc");
            assert!(args[2].contains("inbox --session"));
            assert!(!args[2].contains("untrusted message body"));
            assert!(env::var_os("ANTHROPIC_API_KEY").is_none());
            assert!(env::var_os("APPDATA").is_some());
            let mut console = std::fs::OpenOptions::new()
                .read(true).write(true).open("CONOUT$").unwrap();
            let mut mode = 0;
            assert_ne!(unsafe { GetConsoleMode(console.as_raw_handle(), &mut mode) }, 0);
            let path = std::fs::read_to_string(fixture_file("fixture-connector-path.txt")).unwrap();
            std::fs::write(path, process::id().to_string()).unwrap();
            writeln!(console, "Sent your prompt to the background session (12345678)").unwrap();
            loop { thread::sleep(Duration::from_secs(60)); }
        }
        Some("launch-everett") => {
            let console_input = std::fs::File::open("CONIN$").unwrap();
            let status = process::Command::new(&args[1])
                .args(&args[2..]).stdin(process::Stdio::from(console_input))
                .status().unwrap();
            process::exit(status.code().unwrap_or(1));
        }
        Some("daemon") => loop { thread::sleep(Duration::from_secs(60)); },
        _ => process::exit(2),
    }
}
"""


def scenario(exe, root):
    source = root / "claude.rs"
    bin_dir = root / "harness bin"
    bin_dir.mkdir()
    claude = bin_dir / "claude.exe"
    source.write_text(CLIENT, encoding="utf-8")
    subprocess.run(["rustc", str(source), "-o", str(claude)], check=True, timeout=60)
    project = root / "test project"
    project.mkdir()
    transcript = root / ".claude" / "projects" / "project" / f"{SESSION}.jsonl"
    transcript.parent.mkdir(parents=True)
    transcript.write_text(json.dumps({
        "sessionId": SESSION, "cwd": str(project), "type": "user",
        "message": {"content": "Test Windows terminal wake"},
    }) + "\n", encoding="utf-8")

    with subprocess.Popen([str(claude), "daemon"]) as daemon:
        try:
            run_wake(exe, root, claude, project, daemon)
        finally:
            daemon.kill()
            daemon.wait(timeout=10)


def run_wake(exe, root, claude, project, daemon):
    connector = root / "connector.txt"
    env = {
        key: value for key, value in os.environ.items()
        if key.upper() in {"SYSTEMROOT", "WINDIR", "TEMP", "TMP"}
    }
    env.update(
        USERPROFILE=str(root), APPDATA=str(root / "AppData" / "Roaming"),
        LOCALAPPDATA=str(root / "AppData" / "Local"), Path=str(claude.parent),
        EVERETT_HOME=str(root), EVERETT_ROUTER="local", EVERETT_NOTIFY="none",
        ANTHROPIC_API_KEY="fixture-never-forward-this",
    )
    (claude.parent / "fixture-connector-path.txt").write_text(str(connector), encoding="utf-8")
    (claude.parent / "fixture-agents.json").write_text(json.dumps([{
        "sessionId": SESSION, "pid": daemon.pid, "cwd": str(project),
        "kind": "background", "state": "done", "status": "idle",
    }]), encoding="utf-8")
    run = subprocess.run(
        [str(claude), "launch-everett", str(exe), "send", "--to", SESSION, "--mode", "inbox", "--wake", "--json",
         "untrusted message body"],
        cwd=root, env=env, capture_output=True, text=True, encoding="utf-8", timeout=50,
        creationflags=subprocess.CREATE_NEW_CONSOLE,
    )
    assert run.returncode == 0, run
    result = json.loads(run.stdout)
    assert result["wake"]["state"] == "prompt_sent", result
    assert result["wake"]["target_pid"] == daemon.pid and daemon.poll() is None, result
    connector_pid = int(connector.read_text())
    assert result["wake"]["client_pid"] == connector_pid, result
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    process = kernel.OpenProcess(0x00100000, False, connector_pid)
    if process:
        try:
            assert kernel.WaitForSingleObject(process, 3000) == 0, "Claude connector is still running"
        finally:
            kernel.CloseHandle(process)
    else:
        assert ctypes.get_last_error() == 87, "could not verify connector exit"


def main():
    with tempfile.TemporaryDirectory(prefix="everett wake ") as home:
        scenario(Path(sys.argv[1]).resolve(strict=True), Path(home))


if __name__ == "__main__":
    main()
