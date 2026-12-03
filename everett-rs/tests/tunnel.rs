#![cfg(unix)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn binary() -> PathBuf {
    std::env::var_os("EVERETT_VERIFY_BINARY").map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_everett").into())
}

struct KillRecorded {
    marker: PathBuf,
    everett: Option<u32>,
}

impl Drop for KillRecorded {
    fn drop(&mut self) {
        if let Some(pid) = self.everett {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Ok(text) = fs::read_to_string(&self.marker) {
            for line in text.lines() {
                if let Some(pid) = line.strip_prefix("pid ") {
                    let _ = Command::new("kill")
                        .args(["-KILL", pid])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
    }
}

fn write_exec(path: &std::path::Path, body: &str) {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o755)
        .open(path)
        .unwrap();
    file.write_all(body.as_bytes()).unwrap();
}

fn write_secret(path: &std::path::Path, body: &str, mode: u32) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn loose_env_file_is_refused_before_start() {
    let dir = tempfile::tempdir().unwrap();
    let env_file = dir.path().join("tunnel.env");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o644);
    let output = Command::new(binary())
        .args([
            "tunnel",
            "watch",
            "--env-file",
            env_file.to_str().unwrap(),
            "--tunnel-client",
            "tunnel-client",
            "--max-restarts",
            "0",
        ])
        .env("OPENAI_ADMIN_KEY", "admin-test-secret")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("chmod 0600"), "{stderr}");
    assert!(!stderr.contains("test-runtime-key"), "{stderr}");
    assert!(!stderr.contains("admin-test-secret"), "{stderr}");
}

#[test]
fn expected_resource_refuses_wrong_routes_before_launching_a_client() {
    let id="tunnel_11111111111111111111111111111111";
    let resource=format!("https://tunnel-service.gateway.unified-0.internal.api.openai.org/v1/mcp/{id}");
    for runtime in [None,Some("tunnel_22222222222222222222222222222222"),Some(id)] {
        let dir=tempfile::tempdir().unwrap();
        let marker=dir.path().join("started");
        let env_file=dir.path().join("tunnel.env");
        let client=dir.path().join("fixture-tunnel");
        let mut settings="CONTROL_PLANE_API_KEY=synthetic-private-runtime-key\n".to_owned();
        if let Some(runtime)=runtime { settings+=&format!("CONTROL_PLANE_TUNNEL_ID={runtime}\n"); }
        write_secret(&env_file,&settings,0o600);
        // The installed client's `run` help lists this option; `--tunnel-id`
        // belongs to `init` and is rejected by the real run parser.
        write_exec(&client,&format!("#!/bin/sh\n[ \"$#\" -eq 5 ] && [ \"$1\" = run ] && [ \"$2\" = --profile ] && [ \"$4\" = --control-plane.tunnel-id ] || exit 64\nprintf '%s\\n' \"$@\" > {marker:?}\n"));
        let output=Command::new(binary()).args(["tunnel","watch","--env-file",env_file.to_str().unwrap(),
            "--tunnel-client",client.to_str().unwrap(),"--expected-resource",&resource,"--max-restarts","1","--restart-delay","0"]).output().unwrap();
        let stderr=String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("synthetic-private-runtime-key"));
        if runtime==Some(id) { assert!(output.status.success(),"{stderr}");assert!(marker.exists(),"client rejected launch arguments: {stderr}");assert_eq!(fs::read_to_string(&marker).unwrap(),format!("run\n--profile\neverett-dot\n--control-plane.tunnel-id\n{id}\n")); }
        else { assert_eq!(output.status.code(),Some(2),"{stderr}");assert!(!marker.exists());assert!(stderr.contains("reconcile the gateway, runtime and connector")); }
    }
}

#[test]
fn watch_restarts_after_poll_timeouts_and_hides_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let env_file = dir.path().join("tunnel.env");
    let client = dir.path().join("fake-tunnel");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o600);
    write_exec(
        &client,
        &format!(
            r#"#!/bin/sh
marker={marker:?}
printf 'pid %s\n' "$$" >> "$marker"
printf 'start\n' >> "$marker"
if [ -n "${{OPENAI_ADMIN_KEY:-}}" ]; then
  printf 'admin\n' >> "$marker"
fi
if [ "${{CONTROL_PLANE_API_KEY:-}}" = "test-runtime-key" ]; then
  printf 'runtime\n' >> "$marker"
else
  printf 'runtime-missing\n' >> "$marker"
fi
echo "CONTROL_PLANE_API_KEY=${{CONTROL_PLANE_API_KEY:-}}"
echo "OPENAI_ADMIN_KEY=${{OPENAI_ADMIN_KEY:-missing}}"
starts=$(grep -c '^start$' "$marker" || true)
if [ "$starts" -ge 2 ]; then
  exit 0
fi
echo 'poll timed out; backing off error="controlplane poll transport failed (timeout)"'
echo 'poll timed out; backing off error="controlplane poll transport failed (timeout)"'
echo 'poll timed out; backing off error="controlplane poll transport failed (timeout)"'
sleep 30
"#,
            marker = marker.display()
        ),
    );
    let mut child = Command::new(binary())
        .args([
            "tunnel",
            "watch",
            "--profile",
            "everett-dot",
            "--tunnel-client",
            client.to_str().unwrap(),
            "--env-file",
            env_file.to_str().unwrap(),
            "--timeout-streak",
            "3",
            "--restart-delay",
            "0",
            "--max-restarts",
            "1",
        ])
        .env("OPENAI_ADMIN_KEY", "admin-test-secret")
        .env_remove("CONTROL_PLANE_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut guard = KillRecorded {
        marker: marker.clone(),
        everett: Some(child.id()),
    };
    let start = Instant::now();
    let finished = loop {
        if start.elapsed() > Duration::from_secs(8) {
            let _ = child.kill();
            break None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(error) => panic!("{error}"),
        }
    };
    let output = child.wait_with_output().expect("reap everett");
    guard.everett = None;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let status = match finished {
        Some(status) => status,
        None => panic!("watch did not finish\n{stderr}"),
    };
    assert!(status.success(), "{stderr}");
    assert!(
        stderr.contains("restarting tunnel-client after 3 consecutive poll timeouts"),
        "{stderr}"
    );
    assert!(!stderr.contains("test-runtime-key"), "{stderr}");
    assert!(!stderr.contains("admin-test-secret"), "{stderr}");
    assert!(
        stderr.contains("CONTROL_PLANE_API_KEY=[redacted]"),
        "{stderr}"
    );
    let record = fs::read_to_string(&marker).unwrap();
    assert_eq!(record.matches("start").count(), 2, "{record}");
    assert_eq!(record.matches("runtime").count(), 2, "{record}");
    assert!(!record.contains("admin"), "{record}");
    assert!(!record.contains("runtime-missing"), "{record}");
}

#[test]
fn exited_client_descendants_do_not_block_restart() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let env_file = dir.path().join("tunnel.env");
    let client = dir.path().join("fake-tunnel");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o600);
    write_exec(
        &client,
        &format!(
            r#"#!/bin/sh
printf 'pid %s\n' "$$" >> {marker:?}
sleep 30 &
printf 'pid %s\n' "$!" >> {marker:?}
exit 1
"#,
            marker = marker.display()
        ),
    );
    let mut child = Command::new(binary())
        .args([
            "tunnel",
            "watch",
            "--env-file",
            env_file.to_str().unwrap(),
            "--tunnel-client",
            client.to_str().unwrap(),
            "--restart-delay",
            "0",
            "--max-restarts",
            "1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = KillRecorded {
        marker: marker.clone(),
        everett: Some(child.id()),
    };
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            guard.everett = None;
            assert!(status.success());
            assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 4);
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "descendant held watcher pipes open"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn watch_forwards_termination_to_client() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let env_file = dir.path().join("tunnel.env");
    let client = dir.path().join("fake-tunnel");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o600);
    write_exec(
        &client,
        &format!(
            r#"#!/bin/sh
marker={marker:?}
printf 'pid %s\n' "$$" >> "$marker"
printf 'started\n' >> "$marker"
trap 'printf "graceful\n" >> "$marker"; exit 0' TERM INT
while :; do sleep 1; done
"#,
            marker = marker.display()
        ),
    );
    let mut watcher = Command::new(binary())
        .args([
            "tunnel",
            "watch",
            "--env-file",
            env_file.to_str().unwrap(),
            "--tunnel-client",
            client.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut guard = KillRecorded {
        marker: marker.clone(),
        everett: Some(watcher.id()),
    };
    let start = Instant::now();
    while !fs::read_to_string(&marker)
        .unwrap_or_default()
        .contains("started")
    {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "client did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let status = Command::new("kill")
        .args(["-TERM", &watcher.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let status = watcher.wait().unwrap();
    guard.everett = None;
    assert!(status.success());
    assert!(
        fs::read_to_string(&marker).unwrap().contains("graceful"),
        "client did not handle SIGTERM gracefully"
    );
}

#[test]
fn silent_closed_pipe_and_noisy_clients_are_renewed_and_resume_pickup() {
    for wedge in ["sleep 30", "exec 1>&- 2>&-; sleep 30", "while :; do echo unrelated; done"] {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let pending = dir.path().join("pending");
        let result = dir.path().join("result");
        let env_file = dir.path().join("tunnel.env");
        let client = dir.path().join("fake-tunnel");
        fs::write(&pending, "request-123").unwrap();
        write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o600);
        write_exec(&client, &format!("#!/bin/sh\nprintf 'pid %s\\n' \"$$\" >> {marker:?}\nif [ -f {marker:?}.started ]; then cat {pending:?} > {result:?}; exit 0; fi\ntouch {marker:?}.started\n{wedge}\n"));
        let mut child = Command::new(binary())
            .args(["tunnel", "watch", "--env-file", env_file.to_str().unwrap(), "--tunnel-client", client.to_str().unwrap(),
                "--max-connection-age", "1", "--restart-delay", "0", "--max-restarts", "1"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let mut guard = KillRecorded { marker: marker.clone(), everett: Some(child.id()) };
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                guard.everett = None;
                assert!(status.success());
                assert_eq!(fs::read_to_string(&result).unwrap(), "request-123");
                assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 2);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(8), "silent connection was not renewed: {wedge}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

#[test]
fn missing_client_can_recover_without_restarting_the_watcher() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let env_file = dir.path().join("tunnel.env");
    let client = dir.path().join("temporarily-missing-client");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=test-runtime-key\n", 0o600);
    let mut child = Command::new(binary())
        .args(["tunnel", "watch", "--env-file", env_file.to_str().unwrap(), "--tunnel-client", client.to_str().unwrap(),
            "--restart-delay", "1", "--max-restarts", "1"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let mut guard = KillRecorded { marker: marker.clone(), everett: Some(child.id()) };
    std::thread::sleep(Duration::from_millis(300));
    write_exec(&client, &format!("#!/bin/sh\nprintf 'recovered\\n' > {marker:?}\n"));
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            guard.everett = None;
            assert!(status.success());
            assert_eq!(fs::read_to_string(&marker).unwrap(), "recovered\n");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(6));
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn fresh_poll_health_preserves_pending_work_then_stale_health_renews() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let completed = dir.path().join("completed");
    let env_file = dir.path().join("tunnel.env");
    let client = dir.path().join("fake-tunnel");
    write_secret(&env_file, "CONTROL_PLANE_API_KEY=synthetic-runtime\n", 0o600);
    write_exec(&client, &format!(r#"#!/bin/sh
printf 'pid %s\n' "$$" >> {marker:?}
if [ -f {marker:?}.started ]; then exit 0; fi
touch {marker:?}.started
echo '{{"client_instance_id":"owned-health-fixture"}}'
sleep 3
echo completed > {completed:?}
sleep 30
"#));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/health?details=true", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let stop_server = stop.clone();
    let done = completed.clone();
    let server = std::thread::spawn(move || {
        while !stop_server.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                    let mut bytes = [0; 2048];
                    let _ = stream.read(&mut bytes);
                    let last = chrono::Utc::now() - chrono::Duration::seconds(if done.exists() { 90 } else { 0 });
                    let body = serde_json::json!({"live":true,"ready":true,"runtime":{"instance_id":"owned-health-fixture"},
                        "components":{"control-plane":{"status":"ok","details":{"last_success":last.to_rfc3339(),
                            "deadline_seconds":35,"current_poll_age_seconds":1}}}}).to_string();
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    });
    let mut child = Command::new(binary()).args(["tunnel", "watch", "--env-file", env_file.to_str().unwrap(),
        "--tunnel-client", client.to_str().unwrap(), "--max-connection-age", "1", "--restart-delay", "0",
        "--max-restarts", "1", "--health-url", &url])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut guard = KillRecorded { marker: marker.clone(), everett: Some(child.id()) };
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() { break Some(status); }
        if start.elapsed() > Duration::from_secs(10) { break None; }
        std::thread::sleep(Duration::from_millis(30));
    };
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let status = status.expect("stale health did not renew the silent client");
    guard.everett = None;
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(status.success(), "{stderr}");
    assert!(completed.exists(), "healthy pending work was interrupted: {stderr}");
    assert_eq!(fs::read_to_string(marker).unwrap().lines().count(), 2);
    assert!(stderr.contains("retaining connection"), "{stderr}");
}
