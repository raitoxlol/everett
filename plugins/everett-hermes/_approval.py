"""Human approval for Everett calls that can start or resume agent runs."""

from __future__ import annotations

from typing import Any, Mapping


RUN_DELIVERY_MODES = frozenset({"ping", "auto", "resume"})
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


def _delivery_mode(args: Mapping[str, Any]) -> str:
    return str(args.get("mode") or "ping").strip().lower() or "ping"


def _send_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    mode = _delivery_mode(args)
    spawn = args.get("spawn") is True
    if not spawn and (mode not in RUN_DELIVERY_MODES or _first(args, "reply_to")):
        return None
    harness = _first(args, "harness") or "auto"
    target = _first(args, "to") or "auto-routed"
    directory = _first(args, "dir") or cwd or "the current session directory"
    verb = "will start a new run" if spawn else "may start or resume a run"
    return {
        "action": "approve",
        "rule_key": f"everett_send:{'spawn' if spawn else mode}",
        "message": (
            f"everett_send (mode={mode}) {verb} (harness {harness}) for target {target} "
            f"in {directory} with: {_clip(args.get('text'))!r}"
        ),
    }


def _broadcast_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    mode = _delivery_mode(args)
    spawn = args.get("spawn") is True
    if not spawn and mode not in RUN_DELIVERY_MODES:
        return None
    raw_targets = args.get("targets")
    targets = [t.strip() for t in raw_targets if isinstance(t, str) and t.strip()] if isinstance(raw_targets, list) else []
    shown = ", ".join(targets[:5]) + (f" and {len(targets) - 5} more" if len(targets) > 5 else "")
    label = "target" if len(targets) == 1 else "targets"
    return {
        "action": "approve",
        "rule_key": f"everett_broadcast:{'spawn' if spawn else mode}",
        "message": (
            f"everett_broadcast (mode={mode}) may start or resume agent runs for {len(targets)} {label} "
            f"({shown or 'none given'}) from {cwd or 'the current session directory'} "
            f"with: {_clip(args.get('text'))!r}"
        ),
    }


def _control_directive(args: Mapping[str, Any], cwd: str) -> dict[str, str] | None:
    action = str(args.get("action") or "").strip().lower()
    if action not in ("start", "send", "wake"):
        return None
    harness = _first(args, "harness") or "auto"
    if action == "wake" and harness != "auto" and harness != "t3":
        return None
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
            f"effort {_first(args, 'effort')}" if _first(args, "effort") else "",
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
    if tool_name == "everett_retry" and (message_id := _first(args, "message_id")):
        return {
            "action": "approve",
            "rule_key": "everett_retry",
            "message": f"Retrying Everett message {message_id!r} may start another T3 turn.",
        }
    if tool_name == "everett_control":
        return _control_directive(args, cwd)
    return None


def approval_bypass_disabled() -> bool:
    """Check that Hermes can enforce the approval directive."""
    try:
        from tools.approval import is_approval_bypass_active

        return not is_approval_bypass_active()
    except Exception:
        return False
