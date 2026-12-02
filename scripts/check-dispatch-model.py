#!/usr/bin/env python3
"""Compatibility entry point for the dispatch model check."""
import os
import sys
from pathlib import Path

runner = Path(__file__).with_name("check-runtime-model.py")
os.execv(sys.executable, [sys.executable, str(runner), "dispatch", *sys.argv[1:]])
