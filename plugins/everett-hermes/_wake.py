"""Live Everett inbox watcher using Hermes's ctx.inject_message.

The watcher remembers each wakeable session's route key in the profile's plugin data. After a
Hermes or gateway restart it restores those sessions as soon as the host can inject, so Everett
can ping them before their next turn. A per-session file lock keeps one watcher per session
across Hermes processes, so one message never starts two turns.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
import json
import os
import threading
import time
from typing import Any, Callable

try:
    import fcntl
except ImportError:  # Windows: one Hermes process per profile, so ownership is not contended.
    fcntl = None  # type: ignore[assignment]

from ._inbox import ProfileInboxTrackers, everett_home, format_inbox_notice, valid_session_id


# Set by Hermes in the out-of-process plugin host it starts for ``plugins.isolation: host``
# (``hermes_cli/plugin_isolation.py::HOST_PROCESS_ENV``).
HOST_PROCESS_ENV = "HERMES_PLUGIN_HOST_PROCESS"

LIVE_WAKE_REASON = "plugins.isolation: host - no session route key in Hermes's plugin host"

LIVE_WAKE_UNAVAILABLE = (
    f"Live wake is unavailable ({LIVE_WAKE_REASON}): ctx.inject_message cannot start a turn in "
    "an idle session. Unread IDs still surface on your next turn."
)


def host_isolated() -> bool:
    """True when Hermes loaded this plugin into its out-of-process plugin host."""
    return os.environ.get(HOST_PROCESS_ENV) == "1"


@dataclass
class _TrackedSession:
    session_id: str
    session_key: str | None
    platform: str
    home: Path | None
    profile_home: Path | None
    installation: str | None


# Re-arm well inside Everett's 24h liveness TTL so an idle session stays pingable.
REARM_SECONDS = 600.0
# Refused nudges retry on every poll at first, then back off (doubling, capped) so a host
# that keeps refusing (for example without allow_gateway_injection) is not hit every second.
QUICK_RETRIES = 3
MAX_RETRY_SECONDS = 30.0


# Restored after a restart: the most recent route keys, at most this many and this old.
MAX_WAKE_TARGETS = 16
WAKE_TARGET_MAX_AGE = 14 * 86400.0
WAKE_TARGETS_FILE = "wake-targets.json"
_MAX_ROUTE_KEY = 512


def _plugin_data(profile_home: Path) -> Path:
    return profile_home / "plugin-data" / "everett-hermes"


def _private_dir(path: Path) -> None:
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    if path.is_symlink() or not path.is_dir():
        raise OSError(f"unsafe plugin data path: {path}")


class WakeTargets:
    """Route keys Hermes handed this plugin for wakeable sessions, persisted per profile (0600)."""

    def __init__(self, profile_home: Path):
        self._dir = _plugin_data(profile_home)
        self._path = self._dir / WAKE_TARGETS_FILE

    def load(self, now: float | None = None) -> list[dict[str, Any]]:
        """Fresh, valid targets, most recently seen first."""
        now = time.time() if now is None else now
        try:
            if self._path.is_symlink():
                return []
            data = json.loads(self._path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return []
        targets = data.get("targets") if isinstance(data, dict) else None
        if not isinstance(targets, dict):
            return []
        out = []
        for session_id, entry in targets.items():
            if not valid_session_id(session_id) or not isinstance(entry, dict):
                continue
            key, platform, seen = entry.get("session_key"), entry.get("platform", ""), entry.get("seen")
            if not isinstance(key, str) or not key or len(key) > _MAX_ROUTE_KEY:
                continue
            if not isinstance(platform, str) or type(seen) not in (int, float) or now - seen > WAKE_TARGET_MAX_AGE:
                continue
            out.append({"session_id": session_id, "session_key": key, "platform": platform, "seen": float(seen)})
        out.sort(key=lambda entry: entry["seen"], reverse=True)
        return out[:MAX_WAKE_TARGETS]

    def _save(self, entries: list[dict[str, Any]]) -> None:
        _private_dir(self._dir)
        body = {"version": 1, "targets": {
            entry["session_id"]: {key: entry[key] for key in ("session_key", "platform", "seen")}
            for entry in entries[:MAX_WAKE_TARGETS]
        }}
        tmp = self._dir / f".{WAKE_TARGETS_FILE}.{os.getpid()}.{threading.get_ident()}.tmp"
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0), 0o600)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                json.dump(body, handle)
            os.replace(tmp, self._path)
        except BaseException:
            try:
                tmp.unlink()
            except OSError:
                pass
            raise

    def remember(self, session_id: str, session_key: str, platform: str, now: float | None = None) -> None:
        if not valid_session_id(session_id) or not session_key or len(session_key) > _MAX_ROUTE_KEY:
            return
        entries = [entry for entry in self.load(now) if entry["session_id"] != session_id]
        entries.insert(0, {"session_id": session_id, "session_key": session_key, "platform": platform,
                           "seen": time.time() if now is None else now})
        self._save(entries)

    def forget(self, session_id: str) -> None:
        entries = self.load()
        kept = [entry for entry in entries if entry["session_id"] != session_id]
        if len(kept) != len(entries):
            self._save(kept)

    def claim(self, session_id: str) -> int | None:
        """Hold this session's owner lock for the life of the returned fd; None if another process holds it."""
        owners = self._dir / "owners"
        _private_dir(owners)
        fd = os.open(str(owners / f"{session_id}.lock"),
                     os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0), 0o600)
        if fcntl is None:
            return fd
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            os.close(fd)
            return None
        return fd


def _wakeable(item: "_TrackedSession") -> bool:
    """The watcher can start a turn here: a route key (or the classic CLI) and a verified local inbox."""
    return bool(item.session_key or item.platform == "cli") and item.installation is not None


class InboxWakeWatcher:
    """Polls tracked active Hermes sessions and injects fixed ID-only inbox nudges.

    ``arm(session_id)`` tells Everett this process can wake the session, so Everett pings it
    instead of queueing for the next turn. A nudge Hermes does not accept is retried on the
    next poll; the inbox copy stays as the fallback that surfaces on the next ordinary turn.
    """

    def __init__(
        self,
        ctx: Any,
        *,
        poll_seconds: float = 1.0,
        profile_trackers: ProfileInboxTrackers,
        arm: Callable[[str], None] | None = None,
        restore_home: Path | None = None,
        can_restore: Callable[[], bool] | None = None,
    ):
        self._ctx = ctx
        self._poll_seconds = max(1.0, min(float(poll_seconds), 60.0))
        self._profile_trackers = profile_trackers
        self._arm = arm
        self._armed_at: dict[str, float] = {}
        # session_id -> (consecutive refusals, monotonic time of the next allowed attempt)
        self._refused: dict[str, tuple[int, float]] = {}
        # session_id -> owner-lock fd (or -1 when the profile home is unknown and nothing is locked)
        self._owned: dict[str, int] = {}
        self._restore_home = restore_home
        self._can_restore = can_restore
        self._restored = restore_home is None or can_restore is None
        self._lock = threading.Lock()
        self._session_locks: dict[str, list[Any]] = {}
        self._sessions: dict[str, _TrackedSession] = {}
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    @contextmanager
    def _session_lock(self, session_id: str):
        with self._lock:
            entry = self._session_locks.get(session_id)
            if entry is None:
                entry = [threading.Lock(), 0]
                self._session_locks[session_id] = entry
            entry[1] += 1
        entry[0].acquire()
        try:
            yield
        finally:
            entry[0].release()
            with self._lock:
                entry[1] -= 1
                if (
                    entry[1] == 0
                    and session_id not in self._sessions
                    and self._session_locks.get(session_id) is entry
                ):
                    self._session_locks.pop(session_id, None)

    @property
    def running(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    def is_tracked(self, session_id: str) -> bool:
        with self._lock:
            return session_id in self._sessions

    def tracked_session_key(self, session_id: str) -> str | None:
        with self._lock:
            item = self._sessions.get(session_id)
            return item.session_key if item else None

    def track(
        self, session_id: str, *, session_key: str | None = None, platform: str = "",
        profile_home: Path | None = None, installation: str | None = None,
    ) -> None:
        if not valid_session_id(session_id):
            return
        with self._lock:
            previous = self._sessions.get(session_id)
        if previous is not None and previous.profile_home != profile_home:
            return
        existing = previous
        if existing is not None and existing.installation is not None:
            installation = existing.installation
        if installation is None:
            installation = self._profile_trackers.installation(session_id, profile_home)
        key = session_key if session_key else (existing.session_key if existing else None)
        surf = platform.strip().lower() if platform else (existing.platform if existing else "")
        item = _TrackedSession(session_id, key, surf, everett_home(), profile_home, installation)
        with self._lock:
            if self._sessions.get(session_id) is not previous:
                return
            self._sessions[session_id] = item
            if self._thread is None and not self._stop.is_set():
                self._thread = threading.Thread(
                    target=self._run,
                    name="everett-hermes-wake",
                    daemon=True,
                )
                self._thread.start()
        self._arm_if_due(session_id)

    def start(self) -> None:
        """Start the poll thread now, so a restarted host restores its wake targets with no turn."""
        with self._lock:
            if self._thread is None and not self._stop.is_set():
                self._thread = threading.Thread(target=self._run, name="everett-hermes-wake", daemon=True)
                self._thread.start()

    def _owns(self, item: _TrackedSession) -> bool:
        """Claim (or keep) the cross-process owner lock for a wakeable session."""
        with self._lock:
            if item.session_id in self._owned:
                return True
        if item.profile_home is None:
            fd: int | None = -1
        else:
            try:
                fd = WakeTargets(item.profile_home).claim(item.session_id)
            except OSError:
                fd = None
        if fd is None:
            return False
        with self._lock:
            if self._sessions.get(item.session_id) is item and item.session_id not in self._owned:
                self._owned[item.session_id] = fd
                return True
        if fd >= 0:
            os.close(fd)
        with self._lock:
            return item.session_id in self._owned

    def _release(self, session_id: str) -> None:
        with self._lock:
            fd = self._owned.pop(session_id, None)
        if fd is not None and fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass

    def _arm_if_due(self, session_id: str) -> None:
        """Own, remember and arm a wakeable session once, then every REARM_SECONDS."""
        if self._stop.is_set() or not hasattr(self._ctx, "inject_message"):
            return
        now = time.monotonic()
        with self._lock:
            item = self._sessions.get(session_id)
            last = self._armed_at.get(session_id)
        if item is None or not _wakeable(item) or (last is not None and now - last < REARM_SECONDS):
            return
        if not self._owns(item):
            return
        with self._lock:
            if self._sessions.get(session_id) is not item:
                return
            self._armed_at[session_id] = now
        try:
            if item.session_key and item.profile_home is not None:
                WakeTargets(item.profile_home).remember(session_id, item.session_key, item.platform)
            if self._arm is not None:
                self._arm(session_id)
        except Exception:
            with self._lock:
                if self._armed_at.get(session_id) == now:
                    self._armed_at.pop(session_id, None)

    def _restore_targets(self) -> None:
        """Re-track the profile's remembered sessions once the host can inject (no turn needed)."""
        if self._restored or self._restore_home is None or self._can_restore is None:
            return
        try:
            if not self._can_restore():
                return
        except Exception:
            return
        self._restored = True
        for entry in WakeTargets(self._restore_home).load():
            if self._stop.is_set():
                return
            session_id = entry["session_id"]
            if self.is_tracked(session_id):
                continue
            installation = self._profile_trackers.installation(session_id, self._restore_home)
            if installation is None:
                continue
            self.track(session_id, session_key=entry["session_key"], platform=entry["platform"],
                       profile_home=self._restore_home, installation=installation)

    def retain(self, session_id: str) -> None:
        """After Hermes finalizes a session, keep it pingable through its remembered route key."""
        if self._restore_home is None or self._can_restore is None or self._stop.is_set():
            return
        try:
            if not self._can_restore():
                return
        except Exception:
            return
        entry = next((e for e in WakeTargets(self._restore_home).load() if e["session_id"] == session_id), None)
        if entry is None:
            return
        installation = self._profile_trackers.installation(session_id, self._restore_home)
        if installation is not None:
            self.track(session_id, session_key=entry["session_key"], platform=entry["platform"],
                       profile_home=self._restore_home, installation=installation)

    def forget(self, session_id: str) -> None:
        """A deleted or replaced session: stop watching it and drop its remembered route key."""
        with self._lock:
            item = self._sessions.get(session_id)
        self.untrack(session_id)
        home = item.profile_home if item is not None else self._restore_home
        if home is not None:
            try:
                WakeTargets(home).forget(session_id)
            except OSError:
                pass

    def untrack(self, session_id: str) -> None:
        # Hold the per-session lock so any in-flight poll finishes or aborts before untrack returns.
        with self._session_lock(session_id):
            with self._lock:
                self._sessions.pop(session_id, None)
                self._armed_at.pop(session_id, None)
                self._refused.pop(session_id, None)
            self._release(session_id)
            self._profile_trackers.clear_session(session_id)

    def poll_once(self) -> int:
        """Scan every tracked session once and return the number of nudges accepted."""
        if not hasattr(self._ctx, "inject_message"):
            return 0
        with self._lock:
            session_ids = list(self._sessions.keys())
        nudged = 0
        for session_id in session_ids:
            if self._stop.is_set():
                break
            with self._session_lock(session_id):
                with self._lock:
                    item = self._sessions.get(session_id)
                if item is None or self._stop.is_set():
                    continue
                # Shared hosts (TUI, Desktop, messaging gateways) require an explicit route key;
                # keyless injection is allowed only for a single-session classic CLI REPL.
                if not item.session_key and item.platform != "cli":
                    continue
                # Another Hermes process owns this session's wake; it nudges, not this one.
                with self._lock:
                    owned = session_id in self._owned
                if not owned and not self._owns(item):
                    continue
                # Live wake nudges local Everett requests only; remote/relay/peer traffic stays passive.
                if item.installation is None:
                    continue
                tracker = self._profile_trackers.for_session(
                    item.session_id, item.profile_home, item.home, expected_installation=item.installation,
                )
                if tracker is None:
                    continue
                fresh_ids = tracker.unseen_ids(
                    item.session_id,
                    home=item.home,
                    local_only=True,
                )
                if not fresh_ids:
                    continue
                notice = format_inbox_notice(item.session_id, fresh_ids)
                if not notice:
                    continue
                with self._lock:
                    refusals, retry_at = self._refused.get(session_id, (0, 0.0))
                if time.monotonic() < retry_at:
                    continue
                with self._lock:
                    if self._sessions.get(session_id) is not item:
                        continue
                try:
                    accepted = bool(
                        self._ctx.inject_message(
                            notice,
                            role="user",
                            session_key=item.session_key,
                        )
                    )
                except Exception:
                    # Uncertain delivery after raising: claim to avoid double-nudging.
                    tracker.mark_claimed(item.session_id, fresh_ids)
                    continue
                with self._lock:
                    if accepted:
                        self._refused.pop(session_id, None)
                    else:
                        refusals += 1
                        delay = 0.0 if refusals <= QUICK_RETRIES else min(
                            MAX_RETRY_SECONDS, self._poll_seconds * 2 ** (refusals - QUICK_RETRIES))
                        self._refused[session_id] = (refusals, time.monotonic() + delay)
                if accepted:
                    tracker.mark_claimed(item.session_id, fresh_ids)
                    nudged += 1
        return nudged

    def _run(self) -> None:
        while not self._stop.wait(self._poll_seconds):
            try:
                self._restore_targets()
            except Exception:
                pass
            try:
                self.poll_once()
            except Exception:
                pass
            with self._lock:
                session_ids = list(self._sessions.keys())
            for session_id in session_ids:
                self._arm_if_due(session_id)

    def stop(self) -> None:
        self._stop.set()
        thread = self._thread
        if thread is not None and thread.is_alive() and thread is not threading.current_thread():
            thread.join(timeout=2.0)
        self._thread = None
        for session_id in list(self._owned):
            self._release(session_id)
        with self._lock:
            self._sessions.clear()
            self._session_locks.clear()
            self._armed_at.clear()
            self._refused.clear()
