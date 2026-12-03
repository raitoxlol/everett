"""Drive the Windows tunnel watchdog with a native client that leaves a child running."""
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


CLIENT = r"""
use std::{env, process::Command, thread, time::Duration};

fn main() {
    if env::args().nth(1).as_deref() == Some("descendant") {
        loop { thread::sleep(Duration::from_secs(60)); }
    }
    assert_eq!(env::var("CONTROL_PLANE_API_KEY").unwrap(), "fixture-private-test-key");
    assert!(env::var_os("OPENAI_ADMIN_KEY").is_none());
    let mut child = Command::new(env::current_exe().unwrap())
        .arg("descendant").spawn().unwrap();
    println!("fixture descendant {}", child.id());
    println!("CONTROL_PLANE_API_KEY=fixture-private-test-key");
    println!("poll timed out");
    let _ = child.wait();
}
"""


def set_acl(path, private):
    command = r"""
$ErrorActionPreference = 'Stop'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$acl = [System.Security.AccessControl.FileSecurity]::new()
$sddl = 'O:' + $user + 'D:P(A;;FA;;;' + $user + ')(A;;FA;;;SY)'
if ($env:EVERETT_TUNNEL_PRIVATE -eq '0') { $sddl += '(A;;FR;;;WD)' }
$acl.SetSecurityDescriptorSddlForm($sddl)
[IO.File]::SetAccessControl($env:EVERETT_TUNNEL_ENV, $acl)
"""
    subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        env={**os.environ, "EVERETT_TUNNEL_ENV": str(path), "EVERETT_TUNNEL_PRIVATE": str(int(private))},
        check=True, timeout=25,
    )


def assert_exited(pid):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.WaitForSingleObject.restype = wintypes.DWORD
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel.OpenProcess(0x00100000, False, pid)
    if handle:
        try:
            assert kernel.WaitForSingleObject(handle, 5000) == 0, f"descendant {pid} is still active"
        finally:
            kernel.CloseHandle(handle)
    else:
        assert ctypes.get_last_error() == 87, f"could not inspect descendant {pid}"


def main():
    exe = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="everett tunnel ") as directory:
        root = Path(directory)
        source = root / "client.rs"
        client = root / "fixture tunnel-client.exe"
        source.write_text(CLIENT, encoding="utf-8")
        subprocess.run(["rustc", str(source), "-o", str(client)], check=True, timeout=60)
        env_file = root / "tunnel.env"
        env_file.write_text("CONTROL_PLANE_API_KEY=fixture-private-test-key\n", encoding="ascii")
        args = [
            str(exe), "tunnel", "watch", "--tunnel-client", str(client),
            "--env-file", str(env_file), "--timeout-streak", "1",
            "--restart-delay", "0", "--max-restarts", "1", "--max-connection-age", "5",
        ]

        def run():
            return subprocess.run(
                args, env={**os.environ, "OPENAI_ADMIN_KEY": "fixture-admin-test-key"},
                capture_output=True, text=True, timeout=25,
            )

        set_acl(env_file, private=False)
        denied = run()
        assert denied.returncode == 2 and "grant access only" in denied.stderr, denied
        set_acl(env_file, private=True)
        result = run()
        log = result.stdout + result.stderr
        assert result.returncode == 0, result
        assert "fixture-private-test-key" not in log and "fixture-admin-test-key" not in log, log
        assert "restarting tunnel-client after 1 consecutive poll timeouts" in log, log
        pids = re.findall(r"fixture descendant (\d+)", log)
        assert len(pids) == 2, log
        for pid in pids:
            assert_exited(int(pid))


if __name__ == "__main__":
    main()
