"""Exercise Everett's local session and stdio paths with an isolated Claude store."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer


SENDER = "02345678-1234-4321-8765-123456789abc"
RECIPIENT = "12345678-1234-4321-8765-123456789abc"
TOPIC = "Repair zebra database checkpoint corruption"


class Issuer(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v2/relay/whoami":
            self.send_error(404)
            return
        body = json.dumps({
            "result": {"owner": "fixture-owner", "deviceId": "fixture-agent", "role": "member"}
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def verify_windows_acl(path):
    command = """
$ErrorActionPreference = 'Stop'
$acl = [System.IO.File]::GetAccessControl($env:EVERETT_TEST_INBOX)
$user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$allowed = @($user, 'S-1-5-18')
$rules = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
if (-not $acl.AreAccessRulesProtected -or $rules.Count -ne 2) {
    throw 'Expected two explicit rules and a protected inbox ACL'
}
foreach ($rule in $rules) {
    if ($rule.AccessControlType -ne 'Allow' -or $rule.IdentityReference.Value -notin $allowed) {
        throw 'Unexpected inbox ACL rule'
    }
}
"""
    subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        env={**os.environ, "EVERETT_TEST_INBOX": str(path)}, check=True, timeout=30,
    )


def scenario(exe, home, issuer, claude=None):
    env = {
        key: value for key, value in os.environ.items()
        if key.upper() in {"SYSTEMROOT", "WINDIR", "TEMP", "TMP", "SYSTEMDRIVE"}
    }
    env.update(
        USERPROFILE=str(home),
        APPDATA=str(home / "AppData" / "Roaming"),
        LOCALAPPDATA=str(home / "AppData" / "Local"),
        EVERETT_NOTIFY="none",
        EVERETT_ROUTER="local",
        PATH=str(home / "bin"),
    )

    if os.name != "nt":
        env["HOME"] = str(home)

    def run(*args, caller=None, data=None, allowed_codes=(0,)):
        child_env = env.copy()
        if caller:
            child_env["CLAUDE_CODE_SESSION_ID"] = caller
        result = subprocess.run(
            [str(exe), *args], cwd=home, env=child_env, input=data,
            capture_output=True, text=True, encoding="utf-8", timeout=30,
        )
        assert result.returncode in allowed_codes, (args, result.stdout, result.stderr)
        return result.stdout

    def call(caller, name, arguments):
        initialize = {
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05", "capabilities": {},
                "clientInfo": {"name": "everett-local-fixture", "version": "1"},
            },
        }
        request = {
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }
        data = "".join(json.dumps(row) + "\n" for row in (initialize, request))
        out = run("mcp", caller=caller, data=data)
        responses = [json.loads(line) for line in out.splitlines()]
        response = next(row for row in responses if row.get("id") == 1)
        assert "error" not in response, response
        result = response["result"]
        assert result["isError"] is False, result
        return result["structuredContent"]

    for session, topic in ((SENDER, "Review customer billing rules"), (RECIPIENT, TOPIC)):
        project = home / f"project {session[0]}"
        project.mkdir()
        path = home / ".claude" / "projects" / project.name / f"{session}.jsonl"
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps({
            "sessionId": session, "cwd": str(project), "type": "user",
            "message": {"content": topic},
        }) + "\n", encoding="utf-8")

    credential = home / ".everett" / "cloudflare-auth.json"
    credential.parent.mkdir()
    credential.write_text(json.dumps({
        "issuer": issuer, "owner": "fixture-owner", "agent_id": "fixture-agent",
        "device_name": "Fixture", "token": "evt_" + "a" * 64, "expires_at": 2**64 - 1,
    }), encoding="utf-8")
    credential.chmod(0o600)

    if claude is not None:
        run("install-mcp", "--claude", "--apply")
        config_path = home / ".claude.json"
        config = json.loads(config_path.read_text(encoding="utf-8"))
        launcher = config["mcpServers"]["everett"]
        assert Path(launcher["command"]).resolve() == exe, launcher
        assert launcher["args"] == ["mcp"], launcher
        claude_env = {
            **env,
            "CLAUDE_CONFIG_DIR": str(home),
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "NO_COLOR": "1",
        }
        if os.name == "nt":
            bash = Path(os.environ["ProgramFiles"]) / "Git" / "bin" / "bash.exe"
            claude_env["CLAUDE_CODE_GIT_BASH_PATH"] = str(bash.resolve(strict=True))
        checked = subprocess.run(
            [str(claude), "mcp", "get", "everett"],
            cwd=home,
            env=claude_env,
            capture_output=True, text=True, encoding="utf-8", timeout=40,
        )
        assert checked.returncode == 0 and "Connected" in checked.stdout, checked
        if os.name == "nt":
            launcher["command"] = str(exe.with_name("EvErEtT.ExE"))
            saved = json.dumps(config)
            config_path.write_text(saved, encoding="utf-8")
            repeated = run("install-mcp", "--claude", "--apply")
            assert "already registered" in repeated, repeated
            assert config_path.read_text(encoding="utf-8") == saved
            doctor = run("doctor", allowed_codes=(0, 1))
            assert any(
                line.startswith("[ok  ]   claude ") and "initialize + tools/list + tools/call passed" in line
                for line in doctor.splitlines()
            ), doctor

    sessions = json.loads(run("ls", "--json"))
    assert {session["id"] for session in sessions} == {SENDER, RECIPIENT}, sessions
    route = json.loads(run("route", TOPIC, "--router", "local", "--json"))
    assert route["session"]["id"] == RECIPIENT, route
    sent = call(SENDER, "everett_send", {
        "to": RECIPIENT, "text": "Check the checkpoint", "mode": "inbox",
    })
    assert sent["queued"], sent
    second = call(SENDER, "everett_send", {
        "to": RECIPIENT, "text": "Check the database log", "mode": "inbox",
    })
    assert second["queued"], second
    received = call(RECIPIENT, "everett_inbox", {})["messages"]
    assert [(m["text"], m["from"]) for m in received] == [
        ("Check the checkpoint", SENDER), ("Check the database log", SENDER)
    ], received
    original_id = received[0]["id"]
    call(RECIPIENT, "everett_send", {"reply_to": original_id, "text": "Checkpoint repaired"})
    replies = call(SENDER, "everett_inbox", {})["messages"]
    assert [(m["reply_to"], m["text"]) for m in replies] == [
        (original_id, "Checkpoint repaired")
    ], replies
    if os.name == "nt":
        verify_windows_acl(home / ".everett" / "inbox" / f"{RECIPIENT}.jsonl")


def main():
    executable = Path(sys.argv[1]).resolve(strict=True)
    claude = Path(sys.argv[2]).resolve(strict=True) if len(sys.argv) > 2 else None
    with tempfile.TemporaryDirectory(prefix="everett local ") as directory:
        with HTTPServer(("127.0.0.1", 0), Issuer) as server:
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            try:
                scenario(executable, Path(directory), f"http://127.0.0.1:{server.server_port}", claude)
            finally:
                server.shutdown()
                worker.join()
    print("Local session listing, routing, and MCP inbox round trip passed")


if __name__ == "__main__":
    main()
