mod common;

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;

use common::{fixture, mcp_calls, tool_json};
use serde_json::{json, Value};

const THREAD: &str = "thread-123";

fn fake_t3(fx: &common::Fixture, exit: i32) -> String {
    let path = fx.home().join("fake-t3");
    let send = common::t3_send_receipt(THREAD);
    let start = json!({"threadId":THREAD,"projectId":"project-1","runId":"run-1"});
    let waited = json!({"threadId":THREAD,"runId":"run-1","status":if exit == 2 { "waiting" } else { "completed" },"reply":"commentary only","error":null});
    let list = json!([{"threadId":THREAD}]);
    fs::write(&path, format!(
        "#!/bin/sh\ncase \"$2\" in\nlist) receipt='{list}' ;;\nstart) receipt='{start}' ;;\n*) receipt='{send}' ;;\nesac\nfor arg in \"$@\"; do\nif [ \"$arg\" = --wait ]; then receipt='{waited}'; fi\ndone\nprintf '%s\\n' \"$receipt\"\nexit {exit}\n"
    )).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path.to_string_lossy().into_owned()
}

fn call(fx: &common::Fixture, t3: &str, args: Value) -> Value {
    mcp_calls(fx, &[], &[("EVERETT_T3_BIN", t3), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", args)]).remove(0)
}

fn control_call_with_path(fx: &common::Fixture, path: Option<OsString>, args: Value) -> Value {
    common::native_mcp_account(&fx.home());
    let mut command = common::fixture_command(&fx.home());
    command.arg("mcp").env("EVERETT_SESSION_ID", "caller")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(path) = path { command.env("PATH", path); } else { command.env_remove("PATH"); }
    let mut child = command.spawn().unwrap();
    let messages = [
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"everett_control","arguments":args}}),
    ];
    child.stdin.take().unwrap().write_all(messages.iter().map(|m| m.to_string() + "\n").collect::<String>().as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().rfind(|line| line.contains("\"id\":1")).unwrap_or_else(|| panic!("no control response: {stdout}"));
    serde_json::from_str::<Value>(line).unwrap()["result"].clone()
}

fn fake_codex_0174(path: &std::path::Path, stdout_script: &str, last_message: Option<&str>) {
    let write_last = last_message
        .map(|message| format!("[ -n \"$out\" ] && printf '%s' '{message}' > \"$out\""))
        .unwrap_or_else(|| ":".into());
    fs::write(path, format!(r#"#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
{stdout_script}
{write_last}
exit 0
"#)).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn fake_claude(path: &std::path::Path) {
    fs::write(path, "#!/bin/sh\necho harness-ok\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}


#[test]
fn action_schema_names_stay_in_wire_order() {
    assert_eq!(everett::control::Action::names(), vec!["threads", "capabilities", "start", "send", "wake", "read", "stop"]);
}

#[test]
fn send_t3_wrapper_rejects_a_non_t3_target_before_preparation() {
    if std::env::var_os("CONTROL_T3_WRAPPER_CHILD").is_some() {
        let session = everett::session::Session::new("codex", "target", ".", "", "", 0.0);
        let error = everett::control::send_t3("", Some(&session), "x", false, None, Some("caller")).unwrap_err();
        assert!(error.message.contains("No T3 thread resolves"), "{error}");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "send_t3_wrapper_rejects_a_non_t3_target_before_preparation", "--nocapture"])
        .env_clear().env("PATH", "/definitely-missing-everett-test-bin").env("CONTROL_T3_WRAPPER_CHILD", "1")
        .output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn missing_launchers_fail_in_authorize_before_log() {
    let fx = fixture();
    let empty = fx.home().join("empty-bin");
    fs::create_dir(&empty).unwrap();
    let path = empty.to_string_lossy().into_owned();
    let missing_t3 = fx.home().join("missing-t3").to_string_lossy().into_owned();
    let env = [("PATH", path.as_str()), ("EVERETT_T3_BIN", missing_t3.as_str()), ("EVERETT_SESSION_ID", "caller")];
    for args in [
        json!({"action":"threads"}),
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}),
    ] {
        let result = mcp_calls(&fx, &[], &env, &[("everett_control", args)]).remove(0);
        assert_eq!(result["isError"], true, "{result}");
        assert_no_control_call_log(&fx);
    }

    let server_bin = fx.home().join("server-bin");
    fs::create_dir(&server_bin).unwrap();
    let claude = server_bin.join("claude");
    fs::write(&claude, "#!/bin/sh\necho unexpected\n").unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
    let target = fx.home().join("target-cwd");
    fs::create_dir(&target).unwrap();
    let result = mcp_calls(&fx, &[], &[("PATH", "server-bin"), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"claude","cwd":target,"text":"x","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("`claude` is not on PATH"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn path_unset_cwd_only_launcher_fails_in_authorize_before_log() {
    let fx = fixture();
    fake_claude(&fx.home().join("claude"));
    let result = control_call_with_path(&fx, None,
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}));
    assert_eq!(result["isError"], true, "{result}");
    assert_no_control_call_log(&fx);
}

#[cfg(unix)]
#[test]
fn non_utf8_path_launcher_uses_one_authorized_resolution() {
    use std::os::unix::ffi::OsStringExt;
    let fx = fixture();
    let dir = fx.home().join(OsString::from_vec(vec![b'l', b'a', b'u', b'n', b'c', b'h', 0xff]));
    match fs::create_dir(&dir) {
        Ok(()) => {}
        // APFS requires valid UTF-8 names; skip where the filesystem cannot host the fixture.
        Err(error) if cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EILSEQ) => {
            eprintln!("{} cannot host the raw-byte test fixture: {error}", dir.display());
            return;
        }
        Err(error) => panic!("cannot create raw-byte fixture {dir:?}: {error}"),
    }
    fake_claude(&dir.join("claude"));
    let mut bytes = dir.as_os_str().as_encoded_bytes().to_vec();
    bytes.extend(b":/usr/bin:/bin");
    let result = control_call_with_path(&fx, Some(OsString::from_vec(bytes)),
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}));
    assert_ne!(result["isError"], true, "{result}");
    assert!(result["content"][0]["text"].as_str().unwrap().contains("harness-ok"), "{result}");
}

#[test]
fn nul_headless_prompt_fails_in_authorize_before_log() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    fs::create_dir(&bin).unwrap();
    fake_claude(&bin.join("claude"));
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH).into();
    let result = control_call_with_path(&fx, Some(path),
        json!({"action":"start","harness":"claude","cwd":".","text":"x\u{0000}y","timeout":5}));
    assert_eq!(result["isError"], true, "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn nul_t3_prompt_fails_in_authorize_before_log() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let result = call(&fx, &t3, json!({"action":"start","cwd":".","text":"x\u{0000}y","timeout":5}));
    assert_eq!(result["isError"], true, "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn broken_shim_falls_back_to_a_later_working_launcher() {
    let fx = fixture();
    let shim = fx.home().join("shim-bin");
    let work = fx.home().join("work-bin");
    fs::create_dir_all(&shim).unwrap();
    fs::create_dir_all(&work).unwrap();
    let broken = shim.join("claude");
    fs::write(&broken, "#!/missing-everett-interpreter\necho broken\n").unwrap();
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
    fake_claude(&work.join("claude"));
    let path = format!("{}:{}:{}", shim.display(), work.display(), common::HERMETIC_PATH).into();
    let result = control_call_with_path(&fx, Some(path),
        json!({"action":"start","harness":"claude","cwd":".","text":"x","timeout":5}));
    assert_ne!(result["isError"], true, "{result}");
    assert!(result["content"][0]["text"].as_str().unwrap().contains("harness-ok"), "{result}");
}

#[test]
fn nul_threads_project_fails_in_authorize_before_log() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let result = call(&fx, &t3, json!({"action":"threads","project":"x\u{0000}y"}));
    assert_eq!(result["isError"], true, "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn busy_codex_ping_fails_in_authorize_before_log() {
    let fx = fixture();
    let id = "codex-busy-target";
    codex_session(&fx, id);
    let transcript = fx.home().join(format!(".codex/sessions/2026/11/14/{id}.jsonl"));
    fs::File::open(&transcript).unwrap().set_modified(std::time::SystemTime::now()).unwrap();
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    fake_claude(&bin.join("codex"));
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("stayed busy"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn codex_ping_outside_git_passes_skip_git_repo_check() {
    let fx = fixture();
    let work = fx.home().join("outside-git");
    fs::create_dir(&work).unwrap();
    let id = "codex-outside-git-target";
    codex_session_in(&fx, id, &work.to_string_lossy());
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, r#"#!/bin/sh
seen=
for arg in "$@"; do
  if [ "$arg" = --skip-git-repo-check ]; then seen=1; fi
done
if [ -z "$seen" ]; then
  echo 'Error: Not inside a git repository' >&2
  exit 9
fi
printf '%s\n' 'outside git answer'
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    assert_ne!(result["isError"], true, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["state"], "completed", "{receipt}");
    assert_eq!(receipt["reply"], "outside git answer", "{receipt}");
}

#[test]
fn headless_exit_zero_reports_completed_without_classifying_reply() {
    for (stdout_script, last_message, start_reply, resume_reply) in [
        (
            "printf '%s\\n' 'OpenAI Codex v0.174.0' 'codex' 'plain answer'",
            Some("plain answer"),
            "plain answer",
            "OpenAI Codex v0.174.0\ncodex\nplain answer",
        ),
        ("printf '%s\\n' 'thread started'", None, "thread started", "thread started"),
        (
            "printf '%s\\n' 'thinking' 'commentary only'",
            Some("commentary only"),
            "commentary only",
            "thinking\ncommentary only",
        ),
    ] {
        for start in [true, false] {
            let fx = fixture();
            let bin = fx.home().join("bin");
            fs::create_dir_all(&bin).unwrap();
            fake_codex_0174(&bin.join("codex"), stdout_script, last_message);
            let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
            let args = if start {
                json!({"action":"start","harness":"codex","cwd":".","text":"go","timeout":5})
            } else {
                let id = "codex-evidence-target";
                codex_session(&fx, id);
                json!({"action":"send","session":id,"text":"go","timeout":5})
            };
            let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")], &[("everett_control", args)]).remove(0);
            assert_ne!(result["isError"], true, "start={start} {result}");
            let receipt = tool_json(&result);
            assert_eq!(receipt["state"], "completed", "start={start} {result}");
            assert_eq!(receipt["reply"], if start { start_reply } else { resume_reply }, "start={start} {result}");
        }
    }
}

#[test]
fn codex_auth_failure_preserves_main_error_and_adds_failed_evidence() {
    for start in [true, false] {
        let fx = fixture();
        let bin = fx.home().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        fs::write(&codex, "#!/bin/sh
echo authentication required >&2
exit 3
").unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
        let args = if start {
            json!({"action":"start","harness":"codex","cwd":".","text":"go","timeout":5})
        } else {
            codex_session(&fx, "codex-auth-target");
            json!({"action":"send","session":"codex-auth-target","text":"go","timeout":5})
        };
        let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")], &[("everett_control", args)]).remove(0);
        assert_eq!(result["isError"], true, "start={start} {result}");
        let main_error = "codex exited 3: authentication required";
        assert_eq!(result["content"][0]["text"], main_error, "start={start} {result}");
        let data = &result["structuredContent"];
        assert_eq!(data["error"], main_error, "start={start} {result}");
        assert_eq!(data["state"], "failed", "start={start} {result}");
        assert_eq!(data["exit_code"], 3, "start={start} {result}");
        assert!(data.get("delivered").is_none(), "start={start} {result}");
    }
}

fn symlinked_tmpdir(fx: &common::Fixture) -> String {
    let real = fx.home().join("real-tmp");
    fs::create_dir(&real).unwrap();
    let link = fx.home().join("tmp-link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    link.to_string_lossy().into_owned()
}

fn codex_resume_with_tmpdir(fx: &common::Fixture, id: &str, script: &str, tmpdir: &str) -> Value {
    codex_session(fx, id);
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, script).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    mcp_calls(fx, &[], &[("PATH", &path), ("TMPDIR", tmpdir), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0)
}

#[test]
fn codex_resume_with_a_symlinked_tmpdir_succeeds_as_on_main() {
    let fx = fixture();
    let tmpdir = symlinked_tmpdir(&fx);
    let result = codex_resume_with_tmpdir(&fx, "codex-tmpdir-link-target", "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = -o ] || [ \"$arg\" = --output-last-message ]; then exit 44; fi\ndone\nprintf '%s\\n' 'plain answer'\n", &tmpdir);
    assert_ne!(result["isError"], true, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["state"], "completed", "{receipt}");
    assert_eq!(receipt["reply"], "plain answer", "{receipt}");
}

#[test]
fn codex_resume_creates_no_world_readable_last_message_file() {
    let fx = fixture();
    let tmpdir = symlinked_tmpdir(&fx);
    let result = codex_resume_with_tmpdir(&fx, "codex-tmpdir-mode-target", r#"#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "$out" ]; then
  printf 'plain answer' > "$out"
  stat -c %a "$out" > "$HOME/codex-output-mode"
fi
printf '%s\n' 'plain answer'
"#, &tmpdir);
    assert_ne!(result["isError"], true, "{result}");
    assert!(!fx.home().join("codex-output-mode").exists(), "resume created a last-message file: {result}");
}

#[test]
fn codex_start_creates_last_message_file_owner_only() {
    let fx = fixture();
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, r#"#!/bin/sh
umask 022
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "$out" ]; then
  printf 'private answer' > "$out"
  cp -p "$out" "$HOME/codex-output-copy"
fi
printf '%s\n' 'stdout noise'
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"codex","cwd":".","text":"go","timeout":5}))]).remove(0);
    assert_ne!(result["isError"], true, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["reply"], "private answer", "{receipt}");
    let mode = fs::metadata(fx.home().join("codex-output-copy")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn codex_start_with_relative_tmpdir_uses_one_absolute_private_output() {
    let fx = fixture();
    let target = fx.home().join("target-cwd");
    fs::create_dir(&target).unwrap();
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, r#"#!/bin/sh
umask 022
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' "$out" > "$HOME/codex-output-path"
if [ -n "$out" ]; then
  printf 'private answer' > "$out"
fi
printf '%s\n' 'stdout noise'
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("TMPDIR", "."), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"codex","cwd":target,"text":"go","timeout":5}))]).remove(0);
    assert_ne!(result["isError"], true, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["reply"], "private answer", "{receipt}");

    let output = fs::read_to_string(fx.home().join("codex-output-path")).unwrap();
    let output = std::path::PathBuf::from(output.trim());
    assert!(output.is_absolute(), "Codex received a relative output path: {}", output.display());
    assert!(!output.exists(), "output cleanup followed a different path: {}", output.display());
    let leaked = fs::read_dir(&target).unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("everett-codex-"))
        .collect::<Vec<_>>();
    assert!(leaked.is_empty(), "Codex created a second reply file in its cwd: {leaked:?}");
}

#[test]
fn codex_start_reply_stays_in_a_private_directory_outside_tmpdir() {
    let fx = fixture();
    let attacker_tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(attacker_tmp.path(), fs::Permissions::from_mode(0o777)).unwrap();
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, r#"#!/bin/sh
umask 022
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' "$out" > "$HOME/codex-output-path"
if [ -n "$out" ]; then
  parent=$(dirname "$out")
  root=$(dirname "$parent")
  parent_mode=$(stat -c %a "$parent" 2>/dev/null || stat -f %Lp "$parent")
  root_mode=$(stat -c %a "$root" 2>/dev/null || stat -f %Lp "$root")
  printf '%s\n%s\n' "$parent_mode" "$root_mode" > "$HOME/codex-output-dir-modes"
  printf 'private answer' > "$out"
fi
printf '%s\n' 'stdout noise'
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let tmpdir = attacker_tmp.path().to_string_lossy().into_owned();
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("TMPDIR", &tmpdir), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"codex","cwd":".","text":"go","timeout":5}))]).remove(0);
    assert_ne!(result["isError"], true, "{result}");
    let receipt = tool_json(&result);
    assert_eq!(receipt["reply"], "private answer", "{receipt}");

    let output = fs::read_to_string(fx.home().join("codex-output-path")).unwrap();
    let output = std::path::PathBuf::from(output.trim());
    let root = fx.home().join(".everett").join("codex-replies").canonicalize().unwrap();
    assert!(output.starts_with(&root), "Codex reply escaped the private root: {}", output.display());
    assert!(!output.starts_with(attacker_tmp.path()), "Codex reply stayed in attacker-writable TMPDIR: {}", output.display());
    let relative = output.strip_prefix(&root).unwrap();
    assert_eq!(relative.components().count(), 2, "reply must sit in a per-command private directory: {}", output.display());
    assert_eq!(relative.file_name().and_then(|name| name.to_str()), Some("reply.txt"));
    assert!(!output.parent().unwrap().exists(), "private reply directory was not cleaned up: {}", output.display());
    assert_eq!(fs::read_to_string(fx.home().join("codex-output-dir-modes")).unwrap().lines().collect::<Vec<_>>(), ["700", "700"]);
    assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(root.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
}

#[test]
fn codex_start_uses_the_canonical_reply_path_through_chained_symlinks() {
    let fx = fixture();
    let real_home = fx.home().join("real-home");
    let links = fx.home().join("links");
    let target = fx.home().join("target-cwd");
    fs::create_dir(&real_home).unwrap();
    fs::create_dir(&links).unwrap();
    fs::create_dir(&target).unwrap();
    let intermediate = links.join("intermediate-home");
    std::os::unix::fs::symlink(&real_home, &intermediate).unwrap();
    let outer = fx.home().join("outer-home");
    std::os::unix::fs::symlink(&intermediate, &outer).unwrap();

    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, r#"#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output-last-message) out="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '%s\n' "$out" > "$HOME/codex-canonical-output-path"
if [ -n "$out" ]; then
  printf 'canonical private answer' > "$out"
fi
printf '%s\n' 'stdout noise'
"#).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();

    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let mut command = common::fixture_command(&fx.home());
    command
        .args(["send", "go", "--spawn", "--harness", "codex", "--dir"])
        .arg(&target)
        .arg("--json")
        .env("EVERETT_HOME", &outer)
        .env("PATH", &path);
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "everett send failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(receipt["reply"], "canonical private answer", "{receipt}");

    let output = fs::read_to_string(fx.home().join("codex-canonical-output-path")).unwrap();
    let output = std::path::PathBuf::from(output.trim());
    let root = real_home.canonicalize().unwrap().join(".everett").join("codex-replies");
    assert!(
        output.starts_with(&root),
        "Codex did not receive the validated canonical reply root {}: {}",
        root.display(),
        output.display()
    );
    assert!(!output.starts_with(&outer), "Codex received the unchecked outer symlink spelling: {}", output.display());
    assert!(!output.starts_with(&links), "Codex received an unchecked intermediate symlink spelling: {}", output.display());
    assert!(!output.exists(), "canonical reply file survived cleanup: {}", output.display());
    assert!(!output.parent().unwrap().exists(), "canonical reply directory survived cleanup: {}", output.display());
}

#[test]
fn dispatch_state_migration_is_documented() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let changelog = fs::read_to_string(root.join("CHANGELOG.md")).unwrap();
    let delivery = fs::read_to_string(root.join("docs/message-delivery.md")).unwrap();
    assert!(changelog.contains("dispatch_state") && changelog.contains("dispatch_unconfirmed"), "CHANGELOG migration note missing");
    assert!(delivery.contains("dispatch_state") && delivery.contains("dispatch_unconfirmed"), "delivery migration note missing");
}

#[test]
fn t3_control_receipts_report_the_evidenced_run_state() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);

    let started = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it"})));
    assert_eq!(started["state"], "delivered", "{started}");
    let waited_start = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it","wait":true})));
    assert_eq!(waited_start["state"], "completed", "{waited_start}");

    let sent = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(sent["state"], "delivered", "{sent}");

    let completed = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(completed["state"], "completed", "{completed}");
}


#[test]
fn t3_launch_without_a_run_id_omits_run_state() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let receipt = json!({"threadId":THREAD,"projectId":"project-1","runId":null,"messageId":"message-1"});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"start","project":"/work/p","text":"build it","wait":true})));
    assert!(result.get("state").is_none(), "{result}");
}


#[test]
fn t3_delivery_queued_reports_queued_not_delivered() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 0);
    let receipt = json!({"threadId":THREAD,"messageId":"message-1","runId":"run-1","status":"queued","delivery":"queued"});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"next step"})));
    assert_eq!(result["state"], "queued", "{result}");
}

fn error_json(result: &Value) -> Value {
    assert_eq!(result["isError"], true, "{result}");
    tool_json(result)
}

#[test]
fn non_start_selection_is_create_only_before_effort_validation() {
    let fx = fixture();
    let result = mcp_calls(
        &fx,
        &[],
        &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"missing","text":"hi","effort":"bogus"}))],
    )
    .remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert!(error["message"].as_str().unwrap().contains("create-only"), "{error}");
}


fn codex_session_in(fx: &common::Fixture, id: &str, cwd: &str) {
    let path = format!(".codex/sessions/2026/11/14/{id}.jsonl");
    fx.write(&path, &common::jsonl(&[
        json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"timestamp":chrono::Utc::now().to_rfc3339()}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ready"}]}}),
    ]));
    fs::File::open(fx.home().join(path)).unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
}

fn codex_session(fx: &common::Fixture, id: &str) {
    let cwd = fx.home().to_string_lossy().into_owned();
    codex_session_in(fx, id, &cwd);
}

#[test]
fn t3_waiting_for_other_run_does_not_mark_queued_run_awaiting_approval() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 2);
    let receipt = json!({"threadId":THREAD,"runId":"run-1","status":"waiting","reply":null,"error":null});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\\n' '{receipt}'\nexit 2\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(result["result"]["waiting_for_answer"], true, "{result}");
    assert_ne!(result["state"], "awaiting_approval", "{result}");
    assert_eq!(result["state"], "accepted", "{result}");
}

#[test]
fn blank_start_text_precedes_timeout_validation() {
    let fx = fixture();
    let cwd = fx.home().to_string_lossy().to_string();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"claude","cwd":cwd,"text":" ","timeout":0}))]).remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "invalid_request", "{error}");
    assert!(error["message"].as_str().unwrap().contains("text must not be empty"), "{error}");
}

#[test]
fn empty_provider_is_unsupported_selection_not_params() {
    let fx = fixture();
    let cwd = fx.home().to_string_lossy().to_string();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"start","harness":"claude","cwd":cwd,"text":"x","provider":""}))]).remove(0);
    let error = error_json(&result);
    assert_eq!(error["code"], "unsupported_selection", "{error}");
    assert!(error["message"].as_str().unwrap().contains("Everett cannot verify this selection before launch; claude may substitute or clamp it."), "{error}");
}

#[test]
fn missing_send_target_is_params_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","text":"hi"}))]).remove(0);
    assert_eq!(result["error"]["code"], -32602, "{result}");
    assert!(result["error"]["message"].as_str().unwrap().contains("send needs session or thread"), "{result}");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "missing target logged: {log}");
}


#[test]
fn t3_waited_delivery_field_does_not_mark_queued_run_awaiting_approval() {
    let fx = fixture();
    let t3 = fake_t3(&fx, 2);
    let receipt = json!({"threadId":THREAD,"runId":"run-1","status":"waiting","delivery":"steered","reply":null,"error":null});
    fs::write(&t3, format!("#!/bin/sh\nprintf '%s\n' '{receipt}'\nexit 2\n")).unwrap();
    fs::set_permissions(&t3, fs::Permissions::from_mode(0o700)).unwrap();
    let result = tool_json(&call(&fx, &t3, json!({"action":"send","thread":THREAD,"text":"finish","wait":true})));
    assert_eq!(result["result"]["waiting_for_answer"], true, "{result}");
    assert_eq!(result["state"], "accepted", "{result}");
}

#[test]
fn unbound_stdio_control_send_is_refused_before_state_writes() {
    let fx = fixture();
    let id = "codex-state-target";
    codex_session(&fx, id);
    let result = mcp_calls(&fx, &[], &[],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Cannot authenticate the calling session for delivery"), "{result}");
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "{log}");
    assert!(!fx.home().join(".everett/inbox").exists(), "inbox was written");
}


fn assert_no_control_call_log(fx: &common::Fixture) {
    let log = fs::read_to_string(fx.home().join(".everett/mcp.log")).unwrap_or_default();
    assert!(!log.contains("\"event\":\"call\""), "refusal logged a call: {log}");
}

#[test]
fn hop_limited_start_fails_in_authorize_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[
        ("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "99"), ("EVERETT_HOP_LIMIT", "on"),
    ], &[("everett_control", json!({"action":"start","harness":"claude","cwd":".","text":"x"}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Hop limit reached"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn hop_limited_wake_fails_in_authorize_before_log() {
    let fx = fixture();
    let result = mcp_calls(&fx, &[], &[
        ("EVERETT_SESSION_ID", "caller"), ("EVERETT_HOPS", "99"), ("EVERETT_HOP_LIMIT", "on"),
    ], &[("everett_control", json!({"action":"wake","thread":THREAD}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Hop limit reached"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn non_t3_self_send_fails_in_authorize_before_log() {
    let fx = fixture();
    codex_session(&fx, "caller");
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"caller","text":"x","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Refusing to send to the calling session itself"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn removed_headless_cwd_fails_in_authorize_before_log() {
    let fx = fixture();
    let missing = fx.home().join("removed-cwd");
    codex_session_in(&fx, "removed-target", &missing.to_string_lossy());
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh
echo should-not-run
").unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":"removed-target","text":"go","timeout":5}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("Resume requires the existing working directory"), "{result}");
    assert_no_control_call_log(&fx);
}

fn devin_sqlite_session(fx: &common::Fixture, id: &str) {
    let base = fx.home().join(".local/share/devin/cli");
    fs::create_dir_all(&base).unwrap();
    let db = rusqlite::Connection::open(base.join("sessions.db")).unwrap();
    db.execute_batch("CREATE TABLE sessions (id TEXT, working_directory TEXT, title TEXT, created_at REAL, last_activity_at REAL);").unwrap();
    db.execute("INSERT INTO sessions VALUES (?1,?2,'Devin task',?3,?3)",
        rusqlite::params![id, fx.home().to_string_lossy().to_string(), everett::session::now() - 60.0]).unwrap();
}

#[test]
fn devin_sqlite_read_fails_in_authorize_before_log() {
    let fx = fixture();
    devin_sqlite_session(&fx, "d-sqlite");
    let result = mcp_calls(&fx, &[], &[("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"read","session":"d-sqlite"}))]).remove(0);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("read is not supported for devin SQLite sessions yet"), "{result}");
    assert_no_control_call_log(&fx);
}

#[test]
fn non_t3_control_send_reports_evidenced_state() {
    let fx = fixture();
    let id = "codex-state-target";
    codex_session(&fx, id);
    let bin = fx.home().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    fake_codex_0174(&codex, "printf '%s\n' 'OpenAI Codex v0.174.0' 'codex' 'codex answer'", Some("codex answer"));
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!("{}:{}", bin.display(), common::HERMETIC_PATH);
    let result = mcp_calls(&fx, &[], &[("PATH", &path), ("EVERETT_SESSION_ID", "caller")],
        &[("everett_control", json!({"action":"send","session":id,"text":"go","timeout":5}))]).remove(0);
    let receipt = tool_json(&result);
    assert_eq!(receipt["state"], "completed", "{receipt}");
}
