#!/usr/bin/env python3
"""Time everyday Everett commands on a synthetic history.

Usage: bench-hooks.py BINARY [BINARY ...]
Prints the median milliseconds for each binary. Runs alternate between the
binaries, so machine load affects them equally. No real sessions are read.
"""
import json, os, pathlib, random, shutil, statistics, subprocess, sys, tempfile, time, uuid

SESSIONS, LIVE, RUNS = 566, 909, 9
HOOK = json.dumps({"session_id": "worker", "hook_event_name": "PostToolUse", "tool_name": "Bash"})


def history(home):
    rng = random.Random(uuid.uuid4().int)
    for n in range(SESSIONS):
        session = str(uuid.UUID(int=rng.getrandbits(128)))
        path = home / f".claude/projects/p{n % 40}/{session}.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        rows = [{"type": "user", "sessionId": session, "cwd": f"/work/p{n % 40}", "timestamp": "2026-12-20T00:00:00Z",
                 "message": {"content": f"Task {n}"}}]
        rows += [{"type": "assistant", "sessionId": session, "message": {"content": [{"type": "text", "text": "word " * rng.randint(20, 400)}]}}
                 for _ in range(rng.randint(20, 220))]
        path.write_text("".join(json.dumps(row) + "\n" for row in rows))
    live = home / ".everett/inbox/live"
    live.mkdir(parents=True)
    for folder in (home / ".everett", home / ".everett/inbox", live):
        folder.chmod(0o700)
    for n in range(LIVE):
        (live / f"live-{n}.json").write_text(json.dumps({"pid": 1, "harness": "codex", "state": "turn", "ts": time.time()}))


def queue(home, read):
    row = {"id": "m1", "kind": "message", "from": "a", "to": "worker", "to_harness": "claude", "text": "Check", "ts": time.time()}
    (home / ".everett/inbox/worker.jsonl").write_text(json.dumps(row) + "\n")
    done = home / ".everett/inbox/worker.done"
    done.write_text("m1\n") if read else done.unlink(missing_ok=True)


def timed(binary, home, args, stdin=""):
    env = {"HOME": str(home), "EVERETT_HOME": str(home), "PATH": "/usr/bin:/bin", "EVERETT_NOTIFY": "none"}
    start = time.perf_counter()
    done = subprocess.run([binary, *args], input=stdin, text=True, capture_output=True, env=env, check=True)
    return (time.perf_counter() - start) * 1000, done.stdout


def main(binaries):
    root = pathlib.Path(tempfile.mkdtemp(prefix="everett-bench-"))
    try:
        history(root)
        cases = {"message shown": False, "nothing new": True, "ls": None}
        listed = set()
        times = {(binary, case): [] for binary in binaries for case in cases}
        for turn in range(RUNS + 1):
            for binary in binaries:
                for case, read in cases.items():
                    if read is None:
                        took, out = timed(binary, root, ["ls", "--hours", "9999", "--json"])
                        listed.add(len(json.loads(out)))
                    else:
                        queue(root, read)
                        took, out = timed(binary, root, ["hook", "claude_inbox"], HOOK)
                        assert ("Check" in out) != read, f"{case}: wrong output {out!r}"
                    if turn:  # the first turn warms the cache
                        times[binary, case].append(took)
        assert len(listed) == 1 and listed != {0}, f"binaries list different sessions: {listed}"
        for binary in binaries:
            print(f"{binary}: " + ", ".join(f"{case} {statistics.median(times[binary, case]):.0f} ms" for case in cases))
    finally:
        shutil.rmtree(root)


if __name__ == "__main__":
    main(sys.argv[1:] or sys.exit(__doc__))
