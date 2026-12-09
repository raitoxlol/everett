#!/usr/bin/env python3
"""Measure Everett ping latency (send -> correlated reply) per target.

Runs `everett proof wake --to TARGET --json` RUNS times for each target and prints
harness | transport | passed | median and min/max latency. Each proof sends one
nonce canary through the default ping path and waits for the recipient's exact
correlated reply, so the number is end-to-end: dispatch, wake, the model's turn,
and the reply landing in the sender's inbox.

    scripts/ping-latency.py max 92fb53f2-... --runs 3 --timeout 120 [--json]

The sender is the local human (EVERETT_SESSION_ID and Claude session variables are
cleared), so replies land in the human inbox, not the calling agent's. Targets
with no live ping path are reported as `no_transport`; nothing is queued for them.
"""
import argparse
import json
import os
import statistics
import subprocess
import sys
import time


def proof(everett, target, timeout):
    env = {k: v for k, v in os.environ.items()
           if k not in ("EVERETT_SESSION_ID", "CLAUDE_CODE_SESSION_ID", "CLAUDECODE")}
    out = subprocess.run([everett, "proof", "wake", "--to", target, "--timeout", str(timeout), "--json"],
                         capture_output=True, text=True, env=env, timeout=timeout + 30)
    try:
        return json.loads(out.stdout)
    except json.JSONDecodeError:
        return {"status": "error", "detail": (out.stderr or out.stdout).strip()[:200], "total_latency_ms": 0}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("targets", nargs="+")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--pause", type=float, default=3, help="seconds between runs")
    parser.add_argument("--everett", default=os.environ.get("EVERETT_BIN", "everett"))
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    rows = []
    for target in args.targets:
        reports = []
        for i in range(args.runs):
            reports.append(proof(args.everett, target, args.timeout))
            if reports[-1].get("status") == "no_transport":
                break
            if i + 1 < args.runs:
                time.sleep(args.pause)
        resolved = next((r.get("target_resolved") for r in reports if r.get("target_resolved")), None) or {}
        passed = [r["total_latency_ms"] / 1000 for r in reports if r.get("status") == "passed"]
        rows.append({
            "target": target,
            "harness": resolved.get("harness", "?"),
            "transport": resolved.get("transport", "?"),
            "passed": f"{len(passed)}/{len(reports)}",
            "median_s": round(statistics.median(passed), 1) if passed else None,
            "min_s": round(min(passed), 1) if passed else None,
            "max_s": round(max(passed), 1) if passed else None,
            "runs_s": [round(r.get("total_latency_ms", 0) / 1000, 1) for r in reports],
            "statuses": [r.get("status") for r in reports],
            "detail": next((r.get("detail") for r in reports if r.get("status") != "passed"), ""),
        })
    if args.json:
        json.dump(rows, sys.stdout, indent=2)
        print()
        return
    print("| target | harness | transport | passed | median | min-max | runs |")
    print("| --- | --- | --- | --- | --- | --- | --- |")
    for row in rows:
        span = f"{row['min_s']}-{row['max_s']} s" if row["median_s"] is not None else row["detail"][:60]
        median = f"{row['median_s']} s" if row["median_s"] is not None else "-"
        runs = ", ".join(f"{t} s {'ok' if st == 'passed' else st}" for t, st in zip(row["runs_s"], row["statuses"]))
        print(f"| {row['target'][:24]} | {row['harness']} | {row['transport']} | {row['passed']} | {median} | {span} | {runs} |")


if __name__ == "__main__":
    main()
