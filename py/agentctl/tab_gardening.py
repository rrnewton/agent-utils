"""Tab-gardening state for `status` and `list` (#2878).

Mirrors the Rust edition's runner detection and verdict
(`rs/agentctl/src/tab_gardening.rs`) exactly for the shared
status/list surfaces: the same exact unit names, the same health
file, the same states and detail strings, so the cross-edition
differential compares like with like. The `tabs` subcommands
themselves stay Rust-only, as `watch` and `install-units` are.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import time
from pathlib import Path

PIN_FILE = "tab-hygiene.pin"
KEEPER_UNIT = "agent-watch.service"
OFF_WARNING = "agentctl: warning: tab hygiene is off; run `agentctl tabs enable` to turn it on"
HEALTH_FRESH_SECONDS = 900.0


def _timer_unit(registry: Path) -> str:
    canonical = os.path.realpath(registry)
    suffix = hashlib.sha256(os.fsencode(canonical)).hexdigest()[:12]
    return f"agentctl-tab-hygiene-{suffix}.timer"


def _timer_service(registry: Path) -> str:
    return _timer_unit(registry)[: -len(".timer")] + ".service"


def _systemctl_program() -> str:
    seam = os.environ.get("AGENTCTL_SYSTEMCTL")
    if seam:
        return seam
    if "AGENTCTL_TEST_HARNESS" in os.environ:
        return "/nonexistent/agentctl-test-harness-refusal"
    return "systemctl"


def _run(argv: list[str]) -> tuple[int | None, str, str]:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None, "", ""
    return done.returncode, done.stdout, done.stderr


def _is_active(unit: str) -> tuple[str, str]:
    status, stdout, stderr = _run([_systemctl_program(), "--user", "is-active", unit])
    if status == 0 and stdout.strip() == "active":
        return "active", ""
    if status is None:
        return "unknown", stderr.strip() or "systemctl could not run"
    return "inactive", ""


def _show(unit: str, properties: str) -> dict[str, str] | None:
    status, stdout, _stderr = _run(
        [_systemctl_program(), "--user", "show", unit, "-p", properties]
    )
    if status is None:
        return None
    found: dict[str, str] = {}
    for line in stdout.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            found[key.strip()] = value.strip()
    return found


def _exec_registry(exec_start: str) -> str | None:
    words = iter(exec_start.split())
    for word in words:
        if word == "--registry":
            return next(words, None)
        if word.startswith("--registry="):
            return word[len("--registry=") :]
    return None


def _same_path(left: str, right: Path) -> bool:
    return os.path.realpath(left) == os.path.realpath(right)


def _read_json(path: Path) -> tuple[bool, object]:
    """(readable, document); a missing file reads as (True, None)."""
    try:
        text = path.read_text()
    except FileNotFoundError:
        return True, None
    except OSError:
        return False, None
    try:
        return True, json.loads(text)
    except json.JSONDecodeError:
        return False, None


def _duty(registry: Path) -> tuple[bool, bool]:
    """(tab_hygiene duty, known), mirroring load_for_watch's homes."""
    watch_ok, watch = _read_json(registry / "watch.json")
    restore_ok, restore = _read_json(registry / "restore.json")
    if not watch_ok or not restore_ok:
        return False, False
    for document, schema in (
        (watch, "agentctl-watch/v1"),
        (restore, "agentctl-restore/v1"),
    ):
        if document is not None:
            if not isinstance(document, dict):
                return False, False
            if document.get("schema") not in (None, schema):
                return False, False
    watch_duties = watch.get("duties") if isinstance(watch, dict) else None
    restore_duties = restore.get("duties") if isinstance(restore, dict) else None
    if watch_duties is not None and restore_duties is not None:
        return False, False
    duties = watch_duties if watch_duties is not None else restore_duties
    if duties is None:
        return True, True
    if not isinstance(duties, dict):
        return False, False
    value = duties.get("tab_hygiene", True)
    if not isinstance(value, bool):
        return False, False
    return value, True


def _pin_reason(registry: Path) -> str | None:
    try:
        text = (registry / PIN_FILE).read_bytes()
    except FileNotFoundError:
        return None
    except OSError as error:
        return f"pin unreadable: {error}"
    reason = text.decode("utf-8", "replace").strip()
    return reason if reason else "pin names no reason"


def _health_path() -> Path | None:
    state = os.environ.get("XDG_STATE_HOME")
    if state:
        return Path(state) / "agentctl" / "watch" / "health.json"
    home = os.environ.get("HOME")
    if not home:
        return None
    return Path(home) / ".local" / "state" / "agentctl" / "watch" / "health.json"


def _boot_id() -> str | None:
    try:
        value = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    except OSError:
        return None
    if len(value) == 36 and all(c in "0123456789abcdefABCDEF-" for c in value):
        return value
    return None


def _health_problem(health: dict[str, object] | None, boot_id: str | None, now: float) -> str | None:
    if health is None:
        return "the keeper is active but no watch health file is readable"
    health_boot = health.get("boot_id")
    if boot_id and health_boot and boot_id != health_boot:
        return "the watch health file belongs to another boot"
    checked = health.get("checked_at")
    if not isinstance(checked, (int, float)):
        return "the watch health file names no pass time"
    if now - checked > HEALTH_FRESH_SECONDS:
        return f"the watch health file is stale (last pass {now - checked:.0f}s ago)"
    duties = health.get("duties")
    duty = duties.get("tab_hygiene") if isinstance(duties, dict) else None
    if duty is True:
        return None
    if duty is False:
        return "the running keeper loaded the tab_hygiene duty off"
    return "the watch health file names no tab_hygiene duty"


def tab_hygiene_status(registry: Path) -> dict[str, object]:
    """The per-registry `tab_hygiene` object status and list carry."""
    now = time.time()
    boot_id = _boot_id()
    keeper, keeper_unknown = _is_active(KEEPER_UNIT)
    timer_name = _timer_unit(registry)
    timer, timer_unknown = _is_active(timer_name)
    keeper_active = keeper == "active"
    timer_active = timer == "active"
    keeper_serves: bool | None = None
    if keeper_active:
        props = _show(KEEPER_UNIT, "ExecStart")
        if props is not None:
            served = _exec_registry(props.get("ExecStart", ""))
            if served is not None:
                keeper_serves = _same_path(served, registry)
    keeper_ours = keeper_active and keeper_serves is True
    health: dict[str, object] | None = None
    health_path = _health_path()
    if health_path is not None:
        _ok, document = _read_json(health_path)
        if isinstance(document, dict):
            health = {str(key): value for key, value in document.items()}
    duty_on, duty_known = _duty(registry)
    pin_reason = _pin_reason(registry)
    timer_failed: bool | None = None
    timer_never_ran = False
    props = (
        _show(_timer_service(registry), "Result,ExecMainStatus,ExecMainStartTimestamp")
        if timer_active
        else None
    )
    if props is not None:
        started = bool(props.get("ExecMainStartTimestamp"))
        timer_never_ran = not started
        if started:
            timer_failed = props.get("Result") not in (None, "success") or props.get(
                "ExecMainStatus"
            ) not in (None, "0")
    _ok, timer_state = _read_json(registry / "tab-hygiene.json")
    timer_last_pass = None
    timer_closed = None
    if isinstance(timer_state, dict):
        checked = timer_state.get("checked_at")
        if isinstance(checked, (int, float)):
            timer_last_pass = float(checked)
        closed = timer_state.get("closed_bare_shells")
        if isinstance(closed, list):
            timer_closed = len(closed)
    last_pass = None
    if keeper_ours and health is not None:
        checked = health.get("checked_at")
        if isinstance(checked, (int, float)):
            last_pass = {"checked_at": float(checked)}
            closed = health.get("closed_bare_shells")
            if isinstance(closed, list):
                last_pass["closed_bare_shells"] = len(closed)
    elif timer_active and timer_last_pass is not None:
        last_pass = {"checked_at": timer_last_pass}
        if timer_closed is not None:
            last_pass["closed_bare_shells"] = timer_closed

    def verdict(state: str, via: str, unit: str | None, detail: str) -> dict[str, object]:
        return {
            "state": state,
            "via": via,
            "unit": unit,
            "duty_tab_hygiene": duty_on if duty_known else None,
            "pin_reason": pin_reason,
            "last_pass": last_pass,
            "fix": "agentctl tabs enable" if state == "off" else None,
            "detail": detail,
        }

    if pin_reason is not None:
        if keeper_ours:
            return verdict("pinned-off", "watch", KEEPER_UNIT, f"pinned off: {pin_reason}")
        if timer_active:
            return verdict("pinned-off", "timer", timer_name, f"pinned off: {pin_reason}")
        return verdict("pinned-off", "none", None, f"pinned off: {pin_reason}")
    if keeper_ours and timer_active:
        return verdict(
            "on", "watch", KEEPER_UNIT, "both the keeper and the timer are active"
        )
    if keeper_ours:
        if not duty_known:
            return verdict(
                "unknown", "watch", KEEPER_UNIT, "the tab_hygiene duty cannot be read"
            )
        if not duty_on:
            return verdict(
                "off", "watch", KEEPER_UNIT, "the tab_hygiene duty is off"
            )
        problem = _health_problem(health, boot_id, now)
        if problem is not None:
            return verdict("off", "watch", KEEPER_UNIT, problem)
        return verdict(
            "on",
            "watch",
            KEEPER_UNIT,
            "the keeper is active and its health is fresh with tab_hygiene on",
        )
    if keeper_active and keeper_serves is None and not timer_active:
        return verdict(
            "unknown",
            "watch",
            KEEPER_UNIT,
            "the keeper unit is active but cannot be proven to serve this registry",
        )
    if timer_active:
        if duty_known and not duty_on:
            return verdict("off", "timer", timer_name, "the tab_hygiene duty is off")
        if timer_failed:
            return verdict("off", "timer", timer_name, "the timer's last pass failed")
        if timer_never_ran and timer_last_pass is None:
            return verdict("off", "timer", timer_name, "the timer's pass has never run")
        return verdict(
            "on",
            "timer",
            timer_name,
            "the tab-hygiene timer is active and its last pass completed",
        )
    if keeper == "unknown" or timer == "unknown":
        if keeper == "unknown":
            reason = f"the keeper unit cannot be probed: {keeper_unknown}"
        else:
            reason = f"the timer unit cannot be probed: {timer_unknown}"
        return verdict("unknown", "none", None, reason)
    if keeper_active and keeper_serves is False:
        return verdict(
            "off",
            "none",
            None,
            f"{KEEPER_UNIT} serves another registry and no timer is active",
        )
    return verdict("off", "none", None, "no keeper or timer is active")
