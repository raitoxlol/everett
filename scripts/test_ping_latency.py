import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("ping-latency.py")

FAKE = """#!/usr/bin/env python3
import json, os, sys
target = sys.argv[sys.argv.index("--to") + 1]
assert "EVERETT_SESSION_ID" not in os.environ
if target == "none":
    print(json.dumps({"status": "no_transport", "detail": "No live ping path", "total_latency_ms": 3,
                      "target_resolved": {"harness": "grok", "transport": "none"}}))
else:
    print(json.dumps({"status": "passed", "detail": "ok", "total_latency_ms": 11000,
                      "target_resolved": {"harness": "claude", "transport": "claude-rewake"}}))
"""


class PingLatencyTest(unittest.TestCase):
    def test_reports_median_per_target_and_stops_on_no_transport(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "everett"
            fake.write_text(FAKE)
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
            env = dict(os.environ, EVERETT_SESSION_ID="caller")
            out = subprocess.run([sys.executable, str(SCRIPT), "live", "none", "--runs", "2", "--pause", "0",
                                  "--everett", str(fake), "--json"], capture_output=True, text=True, env=env, check=True)
            rows = json.loads(out.stdout)
            self.assertEqual(rows[0]["transport"], "claude-rewake")
            self.assertEqual(rows[0]["passed"], "2/2")
            self.assertEqual(rows[0]["median_s"], 11.0)
            self.assertEqual(rows[1]["statuses"], ["no_transport"])
            self.assertIsNone(rows[1]["median_s"])


if __name__ == "__main__":
    unittest.main()
