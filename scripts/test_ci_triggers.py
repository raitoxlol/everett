#!/usr/bin/env python3
"""Keep branch pushes from duplicating pull-request CI runs."""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class CiTriggerTests(unittest.TestCase):
    def test_release_journey_pushes_only_main(self):
        text = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertIn(
            "on:\n  push:\n    branches: [main]\n  pull_request:\n  workflow_dispatch:",
            text,
        )

    def test_cloudflare_pushes_only_main(self):
        text = (ROOT / ".github/workflows/cloudflare.yml").read_text(encoding="utf-8")
        self.assertRegex(
            text,
            r"(?m)^on:\n  push:\n    branches: \[main\]\n  pull_request:\n  workflow_dispatch:\n  workflow_call:",
        )
        self.assertNotIn("branches: ['**']", text)


if __name__ == "__main__":
    unittest.main()
