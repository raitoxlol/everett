"""Human approval for Everett calls that can start or resume agent runs.

Hermes's ``pre_tool_call`` hook turns a returned ``{"action": "approve", ...}`` into a user
approval prompt and fails closed when nobody can answer. ``everett_send`` and
``everett_broadcast`` need approval only for resume or spawn; ``everett_control`` for start,
send, and wake. Plain sends into an existing inbox are
ordinary message delivery and stay unapproved.
"""

from __future__ import annotations

from typing import Any, Mapping


TEXT_PREVIEW_CHARS = 200
DEFAULT_WAKE_TEXT = "Check your Everett inbox with everett_inbox and act on pending messages."


def _clip(text: Any, limit: int = TEXT_PREVIEW_CHARS) -> str:
    flat = " ".join(str(text or "").split())
    if len(flat) <= limit:
        return flat
    return flat[:limit].rstrip() + "..."


def _first(args: Mapping[str, Any], *keys: str) -> str:
    for key in keys:
        value = args.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return ""


def _send_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    mode = str(args.get("mode") or "ping").strip().lower() or "ping"
    spawn = args.get("spawn") is True
    if not spawn and mode != "resume":
        return None
    harness = _first(args, "harness") or "auto"
    target = _first(args, "to") or "auto-routed"
    directory = _first(args, "dir") or cwd or "the current session directory"
    verb = "start a new" if spawn else "resume an"
    return {
        "action": "approve",
        "rule_key": "everett_send:spawn" if spawn else "everett_send:resume",
        "message": (
            f"everett_send (mode={mode}) will {verb} {harness} run for target {target} "
            f"in {directory} with: {_clip(args.get('text'))!r}"
        ),
    }


def _broadcast_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    # everett_broadcast forwards every argument to one everett_send per target, so a resume or a
    # stray spawn flag starts runs in each target just as a single send would.
    mode = str(args.get("mode") or "ping").strip().lower() or "ping"
    spawn = args.get("spawn") is True
    if not spawn and mode != "resume":
        return None
    raw_targets = args.get("targets")
    targets = [t.strip() for t in raw_targets if isinstance(t, str) and t.strip()] if isinstance(raw_targets, list) else []
    shown = ", ".join(targets[:5]) + (f" and {len(targets) - 5} more" if len(targets) > 5 else "")
    verb = "start or resume" if spawn else "resume"
    return {
        "action": "approve",
        "rule_key": "everett_broadcast:spawn" if spawn else "everett_broadcast:resume",
        "message": (
            f"everett_broadcast (mode={mode}) will {verb} agent runs in {len(targets)} targets "
            f"({shown or 'none given'}) from {cwd or 'the current session directory'} "
            f"with: {_clip(args.get('text'))!r}"
        ),
    }


def _control_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    action = str(args.get("action") or "").strip().lower()
    if action not in ("start", "send", "wake"):
        return None
    harness = _first(args, "harness") or "auto"
    target = _first(args, "session", "thread") or "the addressed session"
    directory = _first(args, "cwd", "project") or cwd or "the target's directory"
    text = args.get("text")
    if not isinstance(text, str) or not text.strip():
        text = DEFAULT_WAKE_TEXT if action == "wake" else ""
    profile = ""
    if action == "start":
        parts = [part for part in (
            f"provider {_first(args, 'provider')}" if _first(args, "provider") else "",
            f"model {_first(args, 'model')}" if _first(args, "model") else "",
            f"title {_first(args, 'title')!r}" if _first(args, "title") else "",
        ) if part]
        if parts:
            profile = " (" + ", ".join(parts) + ")"
    verb = {
        "start": f"launch a new {harness} run",
        "send": f"start the next {harness} run for {target}",
        "wake": f"nudge {target} (harness {harness}) and run",
    }[action]
    return {
        "action": "approve",
        "rule_key": f"everett_control:{action}",
        "message": (
            f"everett_control {action} will {verb} in {directory}{profile} "
            f"with: {_clip(text)!r}"
        ),
    }


def approval_directive(tool_name: str, args: Any, cwd: str = "") -> dict[str, str] | None:
    """Return the Hermes ``pre_tool_call`` approve directive for a run-starting shape."""
    if not isinstance(args, Mapping):
        return None
    if tool_name == "everett_send":
        return _send_directive(args, cwd)
    if tool_name == "everett_broadcast":
        return _broadcast_directive(args, cwd)
    if tool_name == "everett_control":
        return _control_directive(args, cwd)
    return None
