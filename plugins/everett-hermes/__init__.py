"""Native Hermes Agent plugin for Everett."""

from __future__ import annotations

import atexit
from collections import OrderedDict
from contextlib import contextmanager
import json
import logging
import os
from pathlib import Path
import threading
import time
from typing import Any, Mapping

from ._approval import approval_bypass_disabled, approval_directive
from ._commands import make_everett_command
from ._everett import (
    McpPool,
    bind_live_session,
    discover_tools,
    find_binary,
    missing_binary_message,
    release_live_session,
    recipient_installation,
    resolved_hermes_home,
    run_cli,
    session_start_prompt_context,
    write_fallback_auto_card,
)
from ._inbox import ProfileInboxTrackers, format_inbox_notice, valid_session_id
from ._wake import LIVE_WAKE_REASON, LIVE_WAKE_UNAVAILABLE, InboxWakeWatcher, host_isolated


TOOLSET_NAME = "everett"
PLUGIN_DIR = Path(__file__).resolve().parent
SKILL_PATH = PLUGIN_DIR / "skills" / "everett-hermes" / "SKILL.md"
logger = logging.getLogger("everett-hermes")


def _host_can_inject(ctx: Any) -> bool:
    """A live messaging gateway in this process can start turns by route key (restored wake)."""
    manager = getattr(ctx, "_manager", None)
    return bool(getattr(manager, "has_gateway_message_injector", False))


def _setting(ctx: Any, key: str, default: Any) -> Any:
    getter = getattr(ctx, "get_config", None)
    if not callable(getter):
        return default
    try:
        value = getter(key, default)
    except Exception:
        return default
    if value is None:
        return default
    if isinstance(default, bool):
        return value if isinstance(value, bool) else default
    if isinstance(default, int):
        return value if type(value) is int else default
    if isinstance(default, float):
        return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else default
    if isinstance(default, str):
        return value if isinstance(value, str) else default
    return value


def _in_everett_send() -> bool:
    return bool(os.environ.get("EVERETT_SEND"))


def _session_cwd(ctx: Any) -> str:
    fn = getattr(ctx, "session_cwd", None)
    if callable(fn):
        try:
            value = fn()
            if isinstance(value, str) and value.strip():
                return value
        except Exception:
            pass
    return ""


def _session_route_key(ctx: Any, session_id: str, explicit: str = "") -> str | None:
    """Resolve a task-local route key verified to belong to *session_id* (never borrow os.environ)."""
    if isinstance(explicit, str) and explicit.strip():
        return explicit.strip()
    fn = getattr(ctx, "session_key", None)
    if callable(fn):
        try:
            value = fn()
            if isinstance(value, str) and value.strip():
                return value.strip()
        except Exception:
            pass
    try:
        from gateway.session_context import get_session_env
        # Public accessor only. It falls back to process env when no task-local value is bound,
        # so a value equal to os.environ is ambient, not proof, and must never cross-bind sessions.
        missing = object()
        raw_sid = get_session_env("HERMES_SESSION_ID", missing)
        if raw_sid is missing or raw_sid != session_id:
            return None
        value = get_session_env("HERMES_SESSION_KEY", missing)
        if value is missing or (isinstance(value, str) and value == os.environ.get("HERMES_SESSION_KEY")):
            return None
        if isinstance(value, str) and value.strip():
            return value.strip()
    except Exception:
        pass
    return None


def _normalize_parameters(raw_schema: Any) -> dict[str, Any]:
    if not isinstance(raw_schema, Mapping):
        return {"type": "object", "properties": {}}
    schema = dict(raw_schema)
    schema.setdefault("type", "object")
    if not isinstance(schema.get("properties"), Mapping):
        schema["properties"] = {}
    return schema


def register(ctx: Any) -> None:
    """Register Everett tools, lifecycle hooks, prompt context, slash command, and skill."""

    def resolve_binary() -> str | None:
        configured = _setting(ctx, "binary", "")
        return find_binary(configured)

    max_clients = _setting(ctx, "max_cached_clients", 16)
    pool = McpPool(
        resolve_binary,
        max_clients=max_clients,
        missing_message=lambda: missing_binary_message(_setting(ctx, "binary", "")),
    )

    def verify_installation(session_id: str, profile_home: Path) -> str | None:
        return recipient_installation(resolve_binary(), session_id, profile_home)

    inbox_tracker = ProfileInboxTrackers(verify_installation)

    def pinned_recipient(session_id: str) -> tuple[Path, str] | None:
        with session_meta_lock:
            meta = session_meta.get(session_id, {})
            installation = meta.get("installation")
            home = meta.get("hermes_home")
        return (Path(home), installation) if home and installation else None

    def notice_tracker(session_id: str):
        recipient = pinned_recipient(session_id)
        if recipient is None or recipient[0] != resolved_hermes_home():
            return None
        home, installation = recipient
        return inbox_tracker.for_session(session_id, home, expected_installation=installation)

    def claim_inbox_ids(session_id: str) -> list[str]:
        tracker = notice_tracker(session_id)
        return tracker.claim_new_ids(session_id) if tracker else []

    def peek_inbox_ids(session_id: str) -> list[str]:
        tracker = notice_tracker(session_id)
        return tracker.peek_ids(session_id) if tracker else []

    session_meta_lock = threading.Lock()
    session_meta: dict[str, dict[str, str]] = {}
    last_live_bind: dict[str, float] = {}
    max_tracked_generations = 512
    session_generations: OrderedDict[str, int] = OrderedDict()
    session_gen_pins: dict[str, int] = {}
    deleted_sessions: OrderedDict[str, None] = OrderedDict()
    # Short-lived verified route handoff for gateway `/new` (Hermes finalizes old_sid before reset).
    recent_routes: OrderedDict[str, tuple[float, str, str, str, str]] = OrderedDict()
    live_bind_locks: dict[str, list[Any]] = {}

    @contextmanager
    def _live_bind_lock(session_id: str):
        with session_meta_lock:
            entry = live_bind_locks.get(session_id)
            if entry is None:
                entry = [threading.Lock(), 0]
                live_bind_locks[session_id] = entry
            entry[1] += 1
        entry[0].acquire()
        try:
            yield
        finally:
            entry[0].release()
            with session_meta_lock:
                entry[1] -= 1
                if (
                    entry[1] == 0
                    and session_id not in session_meta
                    and live_bind_locks.get(session_id) is entry
                ):
                    live_bind_locks.pop(session_id, None)

    def _current_session_gen_locked(session_id: str) -> int:
        return session_generations.get(session_id, 0)

    def _evict_session_generations_locked(keep: str = "") -> None:
        if len(session_generations) <= max_tracked_generations:
            return
        for sid in list(session_generations.keys()):
            if len(session_generations) <= max_tracked_generations:
                break
            if (
                sid != keep
                and sid not in session_meta
                and sid not in live_bind_locks
                and sid not in session_gen_pins
            ):
                session_generations.pop(sid, None)

    def _bump_session_generation_locked(session_id: str) -> None:
        session_generations[session_id] = session_generations.get(session_id, 0) + 1
        session_generations.move_to_end(session_id)
        _evict_session_generations_locked(keep=session_id)

    @contextmanager
    def _pin_session_generation(session_id: str):
        """Pin this session's generation for the duration of a callback so eviction never resets it."""
        with session_meta_lock:
            session_gen_pins[session_id] = session_gen_pins.get(session_id, 0) + 1
            gen = _current_session_gen_locked(session_id)
        try:
            yield gen
        finally:
            with session_meta_lock:
                remaining = session_gen_pins.get(session_id, 1) - 1
                if remaining <= 0:
                    session_gen_pins.pop(session_id, None)
                    _evict_session_generations_locked()
                else:
                    session_gen_pins[session_id] = remaining

    def _session_generation(session_id: str) -> int:
        with session_meta_lock:
            return _current_session_gen_locked(session_id)

    # Live wake needs the session's route key to target an idle session. Under
    # plugins.isolation: host the plugin runs in Hermes's separate host process with no session
    # context, and no public hook delivers a route key outside a slash command, so the watcher is
    # not started: say so once, plainly, instead of polling into refusals.
    live_wake_requested = bool(_setting(ctx, "live_wake", True))
    live_wake_unavailable = live_wake_requested and host_isolated() and not _in_everett_send()
    wake_watcher: InboxWakeWatcher | None = None
    if live_wake_requested and not _in_everett_send():
        if live_wake_unavailable:
            logger.warning(
                "Everett live_wake is off: %s; unread IDs still surface on your next turn.",
                LIVE_WAKE_REASON,
            )
        else:
            wake_watcher = InboxWakeWatcher(
                ctx,
                poll_seconds=_setting(ctx, "wake_poll_seconds", 1.0),
                profile_trackers=ProfileInboxTrackers(verify_installation, max_seen_per_session=10_000),
                arm=lambda sid: bind_live_session(resolve_binary(), sid, wake=True),
                restore_home=resolved_hermes_home(),
                can_restore=lambda: _host_can_inject(ctx),
            )
            # Start polling at load: a restarted gateway restores its remembered sessions
            # without waiting for any of them to take a turn.
            wake_watcher.start()

    def _live_wake_note() -> str:
        return LIVE_WAKE_REASON if live_wake_unavailable else ""

    def _remember_session(
        session_id: str,
        *,
        cwd: str = "",
        platform: str = "",
        session_key: str | None = None,
        expected_gen: int | None = None,
    ) -> bool:
        resolved_key = _session_route_key(ctx, session_id, session_key or "")
        profile_home = resolved_hermes_home()
        profile_key = str(profile_home) if profile_home is not None else ""
        with _live_bind_lock(session_id):
            with session_meta_lock:
                if expected_gen is not None and _current_session_gen_locked(session_id) != expected_gen:
                    return False
                meta = session_meta.setdefault(session_id, {})
                existing_home = meta.get("hermes_home")
                if existing_home is not None and existing_home != profile_key:
                    return False
                needs_capture = "profile_generation" not in meta
                if needs_capture:
                    meta["hermes_home"] = profile_key
                if cwd:
                    meta["cwd"] = cwd
                if platform:
                    meta["platform"] = platform
                if resolved_key:
                    meta["session_key"] = resolved_key
                effective_key = meta.get("session_key") or None
                effective_platform = meta.get("platform") or ""
            if needs_capture:
                generation = None
                if profile_home is not None:
                    generation = recipient_installation(
                        resolve_binary(), session_id, profile_home, require_session=False,
                    )
                with session_meta_lock:
                    meta["profile_generation"] = generation or ""
            installation = meta.get("installation")
            captured = meta["profile_generation"]
            # Hermes can create the session row after on_session_start.
            if installation is None and captured:
                verified = inbox_tracker.installation(session_id, profile_home)
                if verified == captured:
                    installation = verified
                    with session_meta_lock:
                        meta["installation"] = verified
            if wake_watcher is not None and installation:
                wake_watcher.track(
                    session_id, session_key=effective_key, platform=effective_platform,
                    profile_home=profile_home, installation=installation,
                )
            return True

    def _ensure_live_bound(
        session_id: str,
        *,
        cwd: str = "",
        force: bool = False,
        expected_gen: int | None = None,
    ) -> None:
        # Serialize bind and release per session and guard with lifecycle generation so a
        # paused pre-turn/start callback cannot resurrect live state after finalization.
        with _live_bind_lock(session_id):
            now = time.monotonic()
            with session_meta_lock:
                if expected_gen is not None and _current_session_gen_locked(session_id) != expected_gen:
                    return
                last = last_live_bind.get(session_id)
                if not force and last is not None and (now - last) < 30.0:
                    return
                last_live_bind[session_id] = now
            bind_live_session(resolve_binary(), session_id, cwd=cwd or None)

    # 1. Register Everett MCP tools as first-class native Hermes tools with per-session identity.
    def call_session_tool(name: str, args: Mapping[str, Any], session_id: str | None) -> str:
        if not valid_session_id(session_id):
            return pool.call_tool(name, args, session_id=session_id)
        sid = str(session_id)
        with _pin_session_generation(sid) as gen, pool.pin_generation(sid) as ticket:
            if ticket is None or _session_generation(sid) != gen:
                return json.dumps({"error": "Everett MCP session was closed.", "isError": True})
            cwd = _session_cwd(ctx)
            if not _remember_session(sid, cwd=cwd, expected_gen=gen):
                return json.dumps({"error": "Everett MCP session was closed.", "isError": True})
            return pool.call_tool(
                name,
                args,
                session_id=sid,
                cwd=cwd or None,
                generation_ticket=ticket,
                recipient=pinned_recipient(sid),
            )

    tools = discover_tools(resolve_binary())
    for tool in tools:
        tool_name = str(tool["name"])
        description = str(tool.get("description") or f"Everett tool {tool_name}.")
        if live_wake_unavailable and tool_name in ("everett_inbox", "everett_status"):
            description = f"{description} {LIVE_WAKE_UNAVAILABLE}"
        parameters = _normalize_parameters(tool.get("inputSchema"))

        def _make_handler(name: str):
            def _handler(args: Mapping[str, Any] | None = None, session_id: str | None = None, **_kw: Any) -> str:
                clean_args = dict(args) if isinstance(args, Mapping) else {}
                return call_session_tool(name, clean_args, session_id)

            return _handler

        ctx.register_tool(
            name=tool_name,
            toolset=TOOLSET_NAME,
            schema={"name": tool_name, "description": description, "parameters": parameters},
            handler=_make_handler(tool_name),
            description=description,
        )

    # 2. Prompt-cache-safe system prompt section (rendered once at new session creation).
    if hasattr(ctx, "register_system_prompt_section"):
        def _prompt_section(session_info: Mapping[str, Any]) -> str:
            if _in_everett_send() or not _setting(ctx, "inject_core", True):
                return ""
            sid = str(session_info.get("session_id") or "")
            cwd = str(session_info.get("cwd") or "") or _session_cwd(ctx)
            return session_start_prompt_context(resolve_binary(), sid, cwd=cwd or None)

        ctx.register_system_prompt_section(
            "everett",
            _prompt_section,
            position="after_memory",
            max_chars=3500,
        )

    # 3. Lifecycle hooks:
    # - on_session_start binds liveness and registers the session for live wake.
    # - on_session_end fires after every turn; ensure fallback auto-card exists while keeping
    #   live wake tracking and session liveness active while the session sits idle.
    # - on_session_finalize fires on close/eviction/teardown; untrack, release liveness, close MCP.
    def _on_session_start(session_id: str = "", platform: str = "", session_key: str = "", **_kw: Any) -> None:
        if _in_everett_send() or not valid_session_id(session_id):
            return
        with session_meta_lock:
            deleted_sessions.pop(session_id, None)
        with _pin_session_generation(session_id) as gen:
            cwd = _session_cwd(ctx)
            if not _remember_session(session_id, cwd=cwd, platform=str(platform or ""), session_key=session_key, expected_gen=gen):
                return
            _ensure_live_bound(session_id, cwd=cwd, force=True, expected_gen=gen)

    def _turn_state(completed: bool | None, failed: bool | None, interrupted: bool | None) -> str:
        if failed:
            return "Session ended with error"
        if interrupted:
            return "Session interrupted"
        if completed:
            return "Session completed"
        return "Session ended"

    def _on_turn_end(
        session_id: str = "",
        platform: str = "",
        completed: bool | None = None,
        failed: bool | None = None,
        interrupted: bool | None = None,
        **_kw: Any,
    ) -> None:
        if not valid_session_id(session_id):
            return
        with _pin_session_generation(session_id) as gen:
            cwd = _session_cwd(ctx)
            _remember_session(session_id, cwd=cwd, platform=str(platform or ""), expected_gen=gen)
            if _in_everett_send() or not _setting(ctx, "auto_cards", True):
                return
            with _live_bind_lock(session_id):
                with session_meta_lock:
                    if _current_session_gen_locked(session_id) != gen or session_id in deleted_sessions:
                        return
                    meta = dict(session_meta.get(session_id, {}))
                write_fallback_auto_card(
                    session_id,
                    cwd=meta.get("cwd") or cwd,
                    platform=str(platform or meta.get("platform") or ""),
                    state=_turn_state(completed, failed, interrupted),
                )

    def _teardown_session(
        session_id: str,
        *,
        platform: str = "",
        completed: bool | None = None,
        failed: bool | None = None,
        interrupted: bool | None = None,
        write_card: bool = True,
        write_card_only_if_active: bool = False,
        retain_route: bool = False,
        mark_deleted: bool = False,
    ) -> None:
        if not valid_session_id(session_id):
            return
        with _live_bind_lock(session_id):
            # Retire the MCP pool session BEFORE bumping session_generations so a concurrent tool
            # handler (which pins session_generations first, then pool.pin_generation) can never
            # pair the post-teardown plugin generation with a pre-teardown MCP ticket.
            pool.close_session(session_id)
            with session_meta_lock:
                _bump_session_generation_locked(session_id)
                was_active = session_id in session_meta
                meta = session_meta.pop(session_id, {})
                last_live_bind.pop(session_id, None)
                if mark_deleted:
                    deleted_sessions[session_id] = None
                    deleted_sessions.move_to_end(session_id)
                    while len(deleted_sessions) > max_tracked_generations:
                        deleted_sessions.popitem(last=False)
                was_deleted = session_id in deleted_sessions
                if retain_route and not was_deleted and meta.get("session_key"):
                    recent_routes[session_id] = (
                        time.monotonic(),
                        meta["session_key"],
                        meta.get("cwd", ""),
                        meta.get("platform", ""),
                        meta.get("hermes_home", ""),
                    )
                    recent_routes.move_to_end(session_id)
                    while len(recent_routes) > 64:
                        recent_routes.popitem(last=False)
                elif not retain_route or was_deleted:
                    recent_routes.pop(session_id, None)
            inbox_tracker.clear_session(session_id)
            # Finalize (close, idle eviction) keeps the session pingable through its remembered
            # route key; /new and delete forget it, since the key now names another session.
            keep_wake = retain_route and not was_deleted
            if wake_watcher is not None:
                if keep_wake:
                    wake_watcher.untrack(session_id)
                else:
                    wake_watcher.forget(session_id)
            cwd = meta.get("cwd") or _session_cwd(ctx)
            should_write_card = (
                write_card
                and not was_deleted
                and (not write_card_only_if_active or was_active)
                and _setting(ctx, "auto_cards", True)
            )
            if not _in_everett_send():
                release_live_session(resolve_binary(), session_id, cwd=cwd or None)
                if wake_watcher is not None and keep_wake:
                    wake_watcher.retain(session_id)
                if should_write_card:
                    write_fallback_auto_card(
                        session_id,
                        cwd=cwd,
                        platform=str(platform or meta.get("platform") or ""),
                        state=_turn_state(completed, failed, interrupted),
                    )

    def _on_session_finalize(
        session_id: str = "",
        platform: str = "",
        completed: bool | None = None,
        failed: bool | None = None,
        interrupted: bool | None = None,
        **_kw: Any,
    ) -> None:
        _teardown_session(
            session_id,
            platform=platform,
            completed=completed,
            failed=failed,
            interrupted=interrupted,
            write_card=True,
            retain_route=True,
        )

    def _on_session_reset(
        session_id: str = "",
        old_session_id: str = "",
        new_session_id: str = "",
        platform: str = "",
        session_key: str = "",
        **_kw: Any,
    ) -> None:
        old_sid = str(old_session_id or "")
        new_sid = str(new_session_id or session_id or "")
        carried_key = str(session_key or "").strip()
        carried_cwd = ""
        carried_platform = str(platform or "")
        if valid_session_id(old_sid):
            profile_home = resolved_hermes_home()
            profile_key = str(profile_home) if profile_home is not None else ""
            with session_meta_lock:
                old_meta = dict(session_meta.get(old_sid, {}))
                stashed = recent_routes.pop(old_sid, None)
            if old_meta.get("hermes_home") != profile_key:
                old_meta = {}
            if stashed is not None and stashed[4] != profile_key:
                stashed = None
            if not carried_key:
                if old_meta.get("session_key"):
                    carried_key = old_meta["session_key"]
                elif stashed is not None and (time.monotonic() - stashed[0]) <= 60.0:
                    carried_key = stashed[1]
            if not carried_cwd:
                carried_cwd = old_meta.get("cwd") or (stashed[2] if stashed is not None else "")
            if not carried_platform:
                carried_platform = old_meta.get("platform") or (stashed[3] if stashed is not None else "")
        if valid_session_id(old_sid) and old_sid != new_sid:
            _teardown_session(
                old_sid,
                platform=carried_platform,
                write_card=True,
                write_card_only_if_active=True,
                retain_route=False,
            )
        if not _in_everett_send() and valid_session_id(new_sid) and new_sid != old_sid:
            with session_meta_lock:
                deleted_sessions.pop(new_sid, None)
            with _pin_session_generation(new_sid) as gen:
                cwd = _session_cwd(ctx) or carried_cwd
                _remember_session(
                    new_sid,
                    cwd=cwd,
                    platform=carried_platform,
                    session_key=carried_key or None,
                    expected_gen=gen,
                )
                _ensure_live_bound(new_sid, cwd=cwd, force=True, expected_gen=gen)

    def _on_session_delete(
        session_id: str = "",
        deleted_ids: Any = None,
        **_kw: Any,
    ) -> None:
        targets: list[str] = []
        if valid_session_id(session_id):
            targets.append(session_id)
        if isinstance(deleted_ids, (list, tuple, set)):
            for item in deleted_ids:
                if valid_session_id(item) and item not in targets:
                    targets.append(str(item))
        for sid in targets:
            _teardown_session(sid, write_card=False, retain_route=False, mark_deleted=True)

    # 4. Authorize inbox notices before reading IDs from the bounded local scan.
    def _pre_llm_call(session_id: str = "", platform: str = "", session_key: str = "", **_kw: Any) -> Any:
        if _in_everett_send() or not valid_session_id(session_id):
            return None
        with _pin_session_generation(session_id) as gen:
            cwd = _session_cwd(ctx)
            if not _remember_session(session_id, cwd=cwd, platform=str(platform or ""), session_key=session_key, expected_gen=gen):
                return None
            # Resumed Hermes sessions reuse their saved prompt and skip on_session_start,
            # so restore/refresh Everett live binding here as well.
            _ensure_live_bound(session_id, cwd=cwd, expected_gen=gen)
            if not _setting(ctx, "inbox_hooks", True):
                return None
            with _live_bind_lock(session_id):
                if _session_generation(session_id) != gen:
                    return None
                fresh = claim_inbox_ids(session_id)
            if not fresh:
                return None
            notice = format_inbox_notice(session_id, fresh)
            return {"context": notice} if notice else None

    def _transform_tool_result(
        tool_name: str = "",
        result: Any = None,
        session_id: str = "",
        **_kw: Any,
    ) -> Any:
        if _in_everett_send() or not isinstance(result, str) or tool_name == "everett_inbox":
            return None
        if not valid_session_id(session_id) or not _setting(ctx, "inbox_hooks", True):
            return None
        # Decide how to attach the notice before claiming IDs so we never break JSON tool results,
        # overwrite an existing `everett_inbox_notice` field, or burn IDs on non-object JSON.
        parsed_obj: dict[str, Any] | None = None
        is_plain_text = False
        try:
            parsed = json.loads(result)
            if isinstance(parsed, dict) and "everett_inbox_notice" not in parsed:
                parsed_obj = parsed
            else:
                return None
        except json.JSONDecodeError:
            is_plain_text = True

        with _live_bind_lock(session_id):
            fresh = claim_inbox_ids(session_id)
        if not fresh:
            return None
        notice = format_inbox_notice(session_id, fresh)
        if not notice:
            return None
        if parsed_obj is not None:
            updated = dict(parsed_obj)
            updated["everett_inbox_notice"] = notice
            return json.dumps(updated)
        if is_plain_text:
            return f"{result}\n\n{notice}"
        return None

    def _pre_verify(session_id: str = "", **_kw: Any) -> Any:
        if _in_everett_send() or not valid_session_id(session_id) or not _setting(ctx, "inbox_hooks", True):
            return None
        with _live_bind_lock(session_id):
            fresh = claim_inbox_ids(session_id)
        if not fresh:
            return None
        notice = format_inbox_notice(session_id, fresh)
        return {"action": "continue", "message": notice} if notice else None

    def _authorize_tool_call(tool_name: str = "", args: Any = None, **_kw: Any) -> Any:
        directive = approval_directive(tool_name, args, cwd=_session_cwd(ctx))
        if directive is None:
            return None
        if not _in_everett_send():
            if directive["rule_key"] == "everett_send:ping" and _setting(ctx, "allow_ping_without_prompt", False):
                return None
            if approval_bypass_disabled():
                return directive
        return {
            "action": "block",
            "message": f"{tool_name} requires a Hermes approval prompt to start an agent turn.",
        }

    try:
        from hermes_cli.plugins import SUPPORTS_FINAL_TOOL_AUTHORIZATION
    except ImportError:
        SUPPORTS_FINAL_TOOL_AUTHORIZATION = False
    approval_hook = "pre_tool_authorize" if SUPPORTS_FINAL_TOOL_AUTHORIZATION is True else "pre_tool_call"
    ctx.register_hook(approval_hook, _authorize_tool_call)
    ctx.register_hook("on_session_start", _on_session_start)
    ctx.register_hook("on_session_end", _on_turn_end)
    ctx.register_hook("on_session_finalize", _on_session_finalize)
    ctx.register_hook("on_session_reset", _on_session_reset)
    ctx.register_hook("on_session_delete", _on_session_delete)
    ctx.register_hook("pre_llm_call", _pre_llm_call)
    ctx.register_hook("transform_tool_result", _transform_tool_result)
    ctx.register_hook("pre_verify", _pre_verify)

    def read_sent_requests(session_id: str) -> str | None:
        with _live_bind_lock(session_id):
            recipient = pinned_recipient(session_id)
            if recipient is None or recipient[0] != resolved_hermes_home():
                return None
            home, installation = recipient
            result = run_cli(
                resolve_binary(), ["sent", "--json"], session_id=session_id,
                profile_home=home, installation=installation,
            )
            return result.stdout if result is not None and result.returncode == 0 else None

    # 5. Native /everett slash command across CLI, TUI, Desktop, and gateway.
    if hasattr(ctx, "register_command"):
        ctx.register_command(
            "everett",
            make_everett_command(
                binary_resolver=resolve_binary,
                cwd_resolver=lambda: _session_cwd(ctx),
                live_wake_enabled=lambda: wake_watcher is not None,
                live_wake_note=_live_wake_note,
                peek_inbox_ids=peek_inbox_ids,
                sent_requests=read_sent_requests,
                on_session_key=lambda sid, key: _remember_session(sid, session_key=key),
            ),
            description="Inspect Everett status, local sessions, inbox, card, sent requests, and shared core.",
            args_hint="[status|ls|inbox|card|sent|core|help]",
        )

    # 6. Bundled skill registered directly in Hermes's skill registry.
    if hasattr(ctx, "register_skill") and SKILL_PATH.is_file():
        ctx.register_skill(
            "everett-hermes",
            SKILL_PATH,
            description="Use Everett's native Hermes tools, /everett command, inbox pickup, and shared core.",
        )

    # 7. Clean teardown on plugin unload or interpreter exit.
    def _cleanup() -> None:
        if wake_watcher is not None:
            wake_watcher.stop()
        pool.close_all()

    if hasattr(ctx, "on_unload"):
        ctx.on_unload(_cleanup)
    atexit.register(_cleanup)
