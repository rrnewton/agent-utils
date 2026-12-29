"""Tab-gardening state for `status` and `list` (#2878).

Runner detection by the exact keeper and timer unit names plus the
watch health file, judged into the per-registry `tab_hygiene`
object status and list carry: state on, off, pinned-off, or
unknown, with the runner that gardens the registry, its last
completed pass, and the enable fix while off. A host with no
`systemctl`, no foreground watch and no pin is silence for those
ordinary commands (#3402); whoever asks about gardening itself
still gets the whole judgement, missing tool named.
"""

from __future__ import annotations

import hashlib
import json
import os
import stat
import subprocess
import time
import unicodedata
from pathlib import Path

PIN_FILE = "tab-hygiene.pin"
KEEPER_UNIT = "agent-watch.service"
OFF_WARNING = "agentctl: warning: tab hygiene is off; run `agentctl tabs enable` to turn it on"
HEALTH_FRESH_SECONDS = 900.0
FOREGROUND_FILE = "tab-hygiene-foreground.json"
FOREGROUND_SCHEMA = "agentctl-tab-hygiene-foreground/v1"
FOREGROUND_FIX = (
    "restart the supervised agentctl --registry REGISTRY watch "
    "(agentctl userguide: Hosts without systemd), or run agentctl tabs enable where systemd runs"
)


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


def _program_missing(program: str) -> bool:
    """Whether `program` resolves to no executable (#3402), as the
    Rust edition judges it: a path where it stands, and a bare name
    on PATH, exactly as spawning it would judge both. A missing tool
    and a tool that ran and failed aren't the same fact, since an
    ordinary command owes the first no line at all while the second
    may be exactly what somebody needs to see."""

    def executable(path: str) -> bool:
        try:
            metadata = os.stat(path)
        except OSError:
            return False
        return stat.S_ISREG(metadata.st_mode) and bool(metadata.st_mode & 0o111)

    if "/" in program:
        return not executable(program)
    path = os.environ.get("PATH")
    return path is None or not any(
        executable(os.path.join(directory, program))
        for directory in path.split(os.pathsep)
    )


def _run(argv: list[str]) -> tuple[int | None, str, str]:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=30, check=False)
    except subprocess.TimeoutExpired:
        # The other edition's captured-run wording, so a probe that
        # can't run names the same reason in both (#3165): a missing
        # systemctl used to read "systemctl could not run" here and
        # "cannot run systemctl: ..." there, which no differential
        # on a systemd host could ever see.
        return None, "", f"{argv[0]} did not finish within 30s"
    except OSError as error:
        reason = error.strerror or str(error)
        if error.errno is not None:
            reason = f"{reason} (os error {error.errno})"
        return None, "", f"cannot run {argv[0]}: {reason}"
    return done.returncode, done.stdout, done.stderr


def _is_active(unit: str) -> tuple[str, str]:
    """Judge `is-active` by its token (mirrors the Rust
    `classify_active`): a binary that exists while no user manager
    answers exits nonzero with nothing on stdout, and that's
    unproven, never a clean no-runner an automatic install may act
    on."""
    status, stdout, stderr = _run([_systemctl_program(), "--user", "is-active", unit])
    if status is not None and stdout.strip() in {"active", "activating", "reloading"}:
        return "active", ""
    if status is not None and stdout.strip() in {"inactive", "failed"}:
        return "inactive", ""
    if stderr.strip():
        return "unknown", stderr.strip()
    if stdout.strip():
        return "unknown", f"the unit is {stdout.strip()}"
    return "unknown", "systemctl could not run"


def _is_enabled(unit: str) -> bool | None:
    """Whether one unit is systemd-enabled for boot; None when the
    probe can't prove it either way (mirrors the Rust
    `classify_enabled`). A missing unit file can't start at boot,
    while a missing user manager proves nothing."""
    status, stdout, stderr = _run([_systemctl_program(), "--user", "is-enabled", unit])
    if status is None:
        return None
    token = stdout.strip()
    if token in {"enabled", "enabled-runtime", "linked", "linked-runtime", "alias"}:
        return True
    if token in {
        "disabled", "masked", "masked-runtime", "static", "indirect",
        "generated", "transient", "bad", "not-found",
    }:
        return False
    if (
        not token
        and "unit file state" in stderr
        and ("No such file" in stderr or "does not exist" in stderr)
    ):
        return False
    return None


def _has_control(text: str) -> bool:
    """Any Cc control character, C1 included (Rust `is_control`)."""
    return any(unicodedata.category(c) == "Cc" for c in text)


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
    return _exec_flag_value(exec_start, "--registry")


def _exec_flag_value(exec_start: str, flag: str) -> str | None:
    words = iter(exec_start.split())
    for word in words:
        if word == flag:
            return next(words, None)
        if word.startswith(flag + "="):
            return word[len(flag) + 1 :]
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


_DUTY_NAMES = {
    "notify", "status_requests", "tab_hygiene", "unit_repair",
    "herdr", "slot_images", "restore_check", "queue_drain",
}
_WATCH_KEYS = {
    "duties", "herdr_unit", "timers", "bare_shell_grace_seconds", "close_bare_shells",
    "daily_turnover_source_max_age_seconds",
}
_RESUME_BRIEF_VARIABLES = {
    "boot_id", "boot_time", "finished_at", "agent",
    "coordinator", "slot", "slot_outcome", "report",
}


class _ConfigObject(dict):  # type: ignore[type-arg]
    """A JSON object remembering which keys it repeated."""

    duplicates: set[str]


def _config_pairs(pairs: list[tuple[str, object]]) -> _ConfigObject:
    found = _ConfigObject()
    duplicates: set[str] = set()
    found.duplicates = duplicates
    for key, value in pairs:
        if key in found:
            found.duplicates.add(key)
        found[key] = value
    return found


def _read_config(path: Path) -> tuple[bool, _ConfigObject | None]:
    """(readable, document); a missing file reads as (True, None)."""
    try:
        text = path.read_text()
    except FileNotFoundError:
        return True, None
    except OSError:
        return False, None
    try:
        document = json.loads(text, object_pairs_hook=_config_pairs)
    except json.JSONDecodeError:
        return False, None
    if not isinstance(document, _ConfigObject):
        return False, None
    return True, document


def _is_u64(value: object) -> bool:
    return type(value) is int and value >= 0


def _is_str(value: object) -> bool:
    return isinstance(value, str)


def _is_opt_str(value: object) -> bool:
    return value is None or isinstance(value, str)


def _is_opt_u64(value: object) -> bool:
    return value is None or _is_u64(value)


def _is_str_list(value: object) -> bool:
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _agent_name(value: object) -> bool:
    return (
        isinstance(value, str)
        and 1 <= len(value) <= 32
        and value[0] in "abcdefghijklmnopqrstuvwxyz"
        and all(c in "abcdefghijklmnopqrstuvwxyz0123456789-" for c in value)
        and value != "archive"
    )


def _unit_name(value: object) -> bool:
    return (
        isinstance(value, str)
        and 0 < len(value) <= 256
        and not value.startswith("-")
        and "." in value
        and all(c.isascii() and (c.isalnum() or c in "@._-:\\") for c in value)
    )


def _calendar_schedule(value: object) -> bool:
    return (
        isinstance(value, str)
        and 0 < len(value) <= 128
        and value.strip() == value
        and all(c.isascii() and (c.isalnum() or c in " -,.:/*_+") for c in value)
    )


def _no_duplicates(document: dict, known: set[str]) -> bool:  # type: ignore[type-arg]
    duplicates: set[str] = getattr(document, "duplicates", set())
    return not (duplicates & known)


def _valid_duties(value: object) -> bool:
    """WatchDuties: an object of known duty names to booleans only."""
    return (
        isinstance(value, dict)
        and _no_duplicates(value, _DUTY_NAMES)
        and set(value) <= _DUTY_NAMES
        and all(type(item) is bool for item in value.values())
    )


def _valid_timer(value: object) -> bool:
    if not isinstance(value, dict):
        return False
    if not _no_duplicates(value, {"unit", "max_age_seconds", "repair_stopped"}):
        return False
    if not _unit_name(value.get("unit")):
        return False
    unit = value.get("unit")
    if not isinstance(unit, str) or not unit.endswith(".timer"):
        return False
    if not _is_u64(value.get("max_age_seconds")) or value.get("max_age_seconds") == 0:
        return False
    return type(value.get("repair_stopped", False)) is bool


def _valid_timers(value: object) -> bool:
    return isinstance(value, list) and all(_valid_timer(item) for item in value)


def _valid_scheduled(value: object) -> bool:
    if not isinstance(value, list):
        return False
    names: set[str] = set()
    known = {"name", "on_calendar", "command", "timeout_start_seconds",
              "environment", "after", "success_exit_status"}
    for entry in value:
        if not isinstance(entry, dict) or not _no_duplicates(entry, known):
            return False
        name = entry.get("name")
        if not _agent_name(name) or name in names:
            return False
        names.add(str(name))
        if not _calendar_schedule(entry.get("on_calendar")):
            return False
        command = entry.get("command")
        if not _is_str_list(command) or not command:
            return False
        assert isinstance(command, list)
        if not Path(command[0]).is_absolute():
            return False
        if any(not arg or _has_control(arg) for arg in command):
            return False
        timeout = entry.get("timeout_start_seconds")
        if timeout is not None and (not _is_u64(timeout) or timeout == 0 or timeout > 86_400):
            return False
        after = entry.get("after", [])
        if not _is_str_list(after) or any(not _unit_name(unit) for unit in after):
            return False
        codes = entry.get("success_exit_status", [])
        if not isinstance(codes, list) or any(
            type(code) is not int or not 0 <= code <= 255 for code in codes
        ):
            return False
        environment = entry.get("environment", {})
        if not isinstance(environment, dict):
            return False
        for key, item in environment.items():
            if not key or not all(c.isascii() and (c.isalnum() or c == "_") for c in key):
                return False
            if not isinstance(item, str) or _has_control(item) or any(
                c in '"\\' for c in item
            ):
                return False
    return True


def _valid_resume_brief(value: object) -> bool:
    if value is None:
        return True
    if not isinstance(value, str):
        return False
    rest = value
    while "{{" in rest:
        after = rest.split("{{", 1)[1]
        if "}}" not in after:
            return False
        name, rest = after.split("}}", 1)
        if name.strip() not in _RESUME_BRIEF_VARIABLES:
            return False
    return True


def _valid_source_max_age(value: object) -> bool:
    """#3083: absent or null for no age check, else positive seconds."""
    return _is_opt_u64(value) and value != 0


def _valid_restore(document: _ConfigObject) -> bool:
    """Mirror RestoreConfig::load plus validate, field by field."""
    known = {
        "schema", "coordinator", "also_registered", "early_units", "units", "exclude",
        "agents", "certificate_file", "certificate_fetch",
        "certificate_wait_seconds", "herdr_version", "startup_delay_seconds",
        "herdr_wait_seconds", "report_dir", "herdr_unit", "timers",
        "scheduled", "bare_shell_grace_seconds", "close_bare_shells",
        "daily_turnover_source_max_age_seconds", "resume_brief", "duties",
    }
    if not _no_duplicates(document, known):
        return False
    if document.get("schema") != "agentctl-restore/v1":
        return False
    coordinator = document.get("coordinator")
    if coordinator is not None and not _agent_name(coordinator):
        return False
    exclude = document.get("exclude", [])
    if not _is_str_list(exclude):
        return False
    assert isinstance(exclude, list)
    if any(not _agent_name(name) or name == coordinator for name in exclude):
        return False
    agents = document.get("agents")
    if agents is not None and (
        not _is_str_list(agents) or any(not _agent_name(name) for name in agents)
    ):
        return False
    also = document.get("also_registered", [])
    if not isinstance(also, list):
        return False
    for entry in also:
        if not isinstance(entry, dict):
            return False
        if not _no_duplicates(entry, {"registry", "name"}):
            return False
        registry = entry.get("registry")
        if not isinstance(registry, str) or not Path(registry).is_absolute():
            return False
        if not _agent_name(entry.get("name")):
            return False
    early_units = document.get("early_units", [])
    if not _is_str_list(early_units) or any(
        not _unit_name(unit) for unit in early_units
    ):
        return False
    units = document.get("units", [])
    if not _is_str_list(units) or any(not _unit_name(unit) for unit in units):
        return False
    herdr_unit = document.get("herdr_unit")
    if herdr_unit is not None and not _unit_name(herdr_unit):
        return False
    if not _valid_timers(document.get("timers", [])):
        return False
    if not _valid_scheduled(document.get("scheduled", [])):
        return False
    if not _is_opt_str(document.get("certificate_file")):
        return False
    if not _is_opt_str(document.get("certificate_fetch")):
        return False
    if not _is_opt_str(document.get("herdr_version")):
        return False
    certificate_wait = document.get("certificate_wait_seconds")
    if not _is_opt_u64(certificate_wait) or (
        isinstance(certificate_wait, int) and certificate_wait > 3600
    ):
        return False
    startup_delay = document.get("startup_delay_seconds", 20)
    if not _is_u64(startup_delay) or startup_delay > 600:
        return False
    herdr_wait = document.get("herdr_wait_seconds", 300)
    if not _is_u64(herdr_wait) or herdr_wait > 3600:
        return False
    report_dir = document.get("report_dir")
    if report_dir is not None and (
        not isinstance(report_dir, str) or not Path(report_dir).is_absolute()
    ):
        return False
    if not _valid_resume_brief(document.get("resume_brief")):
        return False
    if not _is_u64(document.get("bare_shell_grace_seconds", 600)):
        return False
    if type(document.get("close_bare_shells", True)) is not bool:
        return False
    if not _valid_source_max_age(document.get("daily_turnover_source_max_age_seconds")):
        return False
    if "duties" in document and not _valid_duties(document["duties"]):
        return False
    return True


def _valid_watch(document: _ConfigObject) -> bool:
    """Mirror WatchFile (deny_unknown_fields) plus merged validation."""
    if not _no_duplicates(document, {"schema"} | _WATCH_KEYS):
        return False
    if set(document) - ({"schema"} | _WATCH_KEYS):
        return False
    if document.get("schema") != "agentctl-watch/v1":
        return False
    duties = document.get("duties")
    if duties is not None and not _valid_duties(duties):
        return False
    herdr_unit = document.get("herdr_unit")
    if herdr_unit is not None and not _unit_name(herdr_unit):
        return False
    timers = document.get("timers")
    if timers is not None and not _valid_timers(timers):
        return False
    if not _is_opt_u64(document.get("bare_shell_grace_seconds")):
        return False
    close = document.get("close_bare_shells")
    if close is not None and type(close) is not bool:
        return False
    if not _valid_source_max_age(document.get("daily_turnover_source_max_age_seconds")):
        return False
    return True


def _duty(registry: Path) -> tuple[bool, bool]:
    """(tab_hygiene duty, known), mirroring load_for_watch's rejections."""
    watch_ok, watch = _read_config(registry / "watch.json")
    restore_ok, restore = _read_config(registry / "restore.json")
    if not watch_ok or not restore_ok:
        return False, False
    if restore is not None and not _valid_restore(restore):
        return False, False
    if watch is not None and not _valid_watch(watch):
        return False, False
    if watch is not None and restore is not None:
        if (set(watch) & _WATCH_KEYS) & (set(restore) & _WATCH_KEYS):
            return False, False
    duties: object = None
    if watch is not None and isinstance(watch.get("duties"), dict):
        duties = watch["duties"]
    elif restore is not None and isinstance(restore.get("duties"), dict):
        duties = restore["duties"]
    if duties is None:
        return True, True
    assert isinstance(duties, dict)
    return bool(duties.get("tab_hygiene", True)), True


def _pin_reason(registry: Path) -> str | None:
    try:
        text = (registry / PIN_FILE).read_bytes()
    except FileNotFoundError:
        return None
    except OSError as error:
        return f"pin unreadable: {error}"
    reason = text.decode("utf-8", "replace").strip()
    return reason if reason else "pin names no reason"


def _number_value(value: object) -> float | None:
    """A JSON number as a float; a boolean is not one (serde's
    as_f64 agrees) and names no number."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    return float(value)


def _health_path() -> Path | None:
    # A relative XDG_STATE_HOME is ignored, as the Rust default does.
    state = os.environ.get("XDG_STATE_HOME")
    if state and Path(state).is_absolute():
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
    if not isinstance(health_boot, str):
        health_boot = None
    if boot_id and health_boot and boot_id != health_boot:
        return "the watch health file belongs to another boot"
    checked = _number_value(health.get("checked_at"))
    if checked is None:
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


def _live_start_ticks(pid: int) -> str | None:
    """The /proc start ticks (field 22) of a live, non-zombie pid."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
    except (OSError, UnicodeDecodeError):
        return None
    _head, sep, rest = stat.rpartition(")")
    fields = rest.split()
    if not sep or len(fields) < 20 or fields[0] in ("Z", "X"):
        return None
    return fields[19]


def _foreground_record(registry: Path) -> dict[str, object] | None:
    """The foreground-runner record a supervised `agentctl watch`
    writes after each pass (#3208), with the recorded pid's liveness."""
    _ok, document = _read_json(registry / FOREGROUND_FILE)
    if not isinstance(document, dict) or document.get("schema") != FOREGROUND_SCHEMA:
        return None
    pid = document.get("pid")
    if isinstance(pid, bool) or not isinstance(pid, int) or pid < 0:
        pid = None
    pid_start = document.get("pid_start")
    boot = document.get("boot_id")
    return {
        "pid": pid,
        "pid_start": pid_start if isinstance(pid_start, str) else None,
        "boot_id": boot if isinstance(boot, str) else None,
        "checked_at": _number_value(document.get("checked_at")),
        "interval_seconds": _number_value(document.get("interval_seconds")),
        "live_start": _live_start_ticks(pid) if pid is not None else None,
    }


def _foreground_liveness_problem(record: dict[str, object], boot_id: str | None) -> str | None:
    pid = record["pid"]
    start = record["pid_start"]
    if pid is None or start is None:
        return "the foreground watch record names no pid and start time"
    recorded_boot = record["boot_id"]
    if boot_id is not None and recorded_boot is not None and boot_id != recorded_boot:
        return "the foreground watch record belongs to another boot"
    if recorded_boot is None:
        return "the foreground watch record names no boot"
    live = record["live_start"]
    if live is None:
        return f"the foreground watch (pid {pid}) is no longer running"
    if live != start:
        return f"the foreground watch's pid {pid} now belongs to another process"
    return None


def _tab_hygiene_judgement(
    registry: Path,
) -> tuple[dict[str, object], bool]:
    """The per-registry `tab_hygiene` object, beside whether an
    absent `systemctl` is the whole of it (#3402)."""
    now = time.time()
    boot_id = _boot_id()
    timer_name = _timer_unit(registry)
    # No systemctl means no unit probe can run, so none is attempted:
    # four spawns that can only fail would tax every list and status
    # on a host that never had systemd (#3402).
    if _program_missing(_systemctl_program()):
        keeper = timer = "tool-missing"
        keeper_unknown = timer_unknown = ""
        keeper_enabled = timer_enabled = None
    else:
        keeper, keeper_unknown = _is_active(KEEPER_UNIT)
        timer, timer_unknown = _is_active(timer_name)
        # Boot presence (#2878 M3): systemd enablement plus the
        # restore.json listing, probed like the Rust detection.
        keeper_enabled = _is_enabled(KEEPER_UNIT)
        timer_enabled = _is_enabled(timer_name)
    keeper_active = keeper == "active"
    timer_active = timer == "active"
    _ok, restore_document = _read_json(registry / "restore.json")
    restore_units: list[str] = []
    if isinstance(restore_document, dict):
        for key in ("early_units", "units"):
            units = restore_document.get(key)
            if isinstance(units, list):
                restore_units.extend(unit for unit in units if isinstance(unit, str))
    keeper_serves: bool | None = None
    keeper_state_dir: str | None = None
    # The keeper's ExecStart is read while it runs and while it is
    # enabled for boot: which registry it serves decides boot
    # presence too.
    if keeper_active or keeper_enabled is True:
        props = _show(KEEPER_UNIT, "ExecStart")
        if props is not None:
            served = _exec_registry(props.get("ExecStart", ""))
            if served is not None:
                keeper_serves = _same_path(served, registry)
            keeper_state_dir = _exec_flag_value(props.get("ExecStart", ""), "--state-dir")
    keeper_ours = keeper_active and keeper_serves is True
    keeper_boot_present = (
        keeper_enabled is True and keeper_serves is True
    ) or (KEEPER_UNIT in restore_units and keeper_serves is not False)
    timer_boot_present = timer_enabled is True or any(
        unit in (timer_name, _timer_service(registry)) for unit in restore_units
    )
    health: dict[str, object] | None = None
    health_path = _health_path()
    if health_path is not None:
        _ok, document = _read_json(health_path)
        if isinstance(document, dict):
            health = {str(key): value for key, value in document.items()}
    if health is None and keeper_state_dir:
        # A keeper with a custom watch state directory writes its
        # health there, not at the default path.
        _ok, document = _read_json(Path(keeper_state_dir) / "health.json")
        if isinstance(document, dict):
            health = {str(key): value for key, value in document.items()}
    duty_on, duty_known = _duty(registry)
    pin_reason = _pin_reason(registry)
    foreground = _foreground_record(registry)
    foreground_live = (
        foreground is not None and _foreground_liveness_problem(foreground, boot_id) is None
    )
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
    timer_pass_boot = None
    timer_closed = None
    if isinstance(timer_state, dict):
        timer_last_pass = _number_value(timer_state.get("checked_at"))
        pass_boot = timer_state.get("boot_id")
        if isinstance(pass_boot, str):
            timer_pass_boot = pass_boot
        closed = timer_state.get("closed_bare_shells")
        if isinstance(closed, list):
            timer_closed = len(closed)
    # The last pass comes from the judged runner's own evidence:
    # the keeper's health when the keeper is ours, else the timer's
    # state. A keeper with no readable health names no pass, even
    # when a conflicting timer has one.
    last_pass = None
    if keeper_ours:
        if health is not None:
            checked = _number_value(health.get("checked_at"))
            if checked is not None:
                last_pass = {"checked_at": checked}
                closed = health.get("closed_bare_shells")
                if isinstance(closed, list):
                    last_pass["closed_bare_shells"] = len(closed)
    elif timer_active:
        if timer_last_pass is not None:
            last_pass = {"checked_at": timer_last_pass}
            if timer_closed is not None:
                last_pass["closed_bare_shells"] = timer_closed
    elif foreground is not None:
        foreground_checked = foreground["checked_at"]
        if isinstance(foreground_checked, float):
            last_pass = {"checked_at": foreground_checked}

    def verdict(
        state: str,
        via: str,
        unit: str | None,
        detail: str,
        problem: str | None = None,
        fix: str | None = None,
    ) -> tuple[dict[str, object], bool]:
        # An on verdict carrying a proven problem surfaces it in
        # the detail and names its remedy as the fix (#2878 M3),
        # mirroring the Rust status object.
        if state == "on" and problem is not None:
            detail = f"{detail}; {problem}"
            fix_value: str | None = fix
        else:
            fix_value = fix if fix is not None else (
                (FOREGROUND_FIX if via == "foreground" else "agentctl tabs enable")
                if state == "off"
                else None
            )
        absent_tool_only = (
            keeper == "tool-missing"
            and timer == "tool-missing"
            and foreground is None
            and state == "unknown"
        )
        return {
            "state": state,
            "via": via,
            "unit": unit,
            "duty_tab_hygiene": duty_on if duty_known else None,
            "pin_reason": pin_reason,
            "last_pass": last_pass,
            "fix": fix_value,
            "detail": detail,
        }, absent_tool_only

    if pin_reason is not None:
        if keeper_ours:
            return verdict("pinned-off", "watch", KEEPER_UNIT, f"pinned off: {pin_reason}")
        if timer_active:
            return verdict("pinned-off", "timer", timer_name, f"pinned off: {pin_reason}")
        if foreground_live:
            return verdict("pinned-off", "foreground", None, f"pinned off: {pin_reason}")
        return verdict("pinned-off", "none", None, f"pinned off: {pin_reason}")
    if keeper_ours and timer_active:
        return verdict(
            "on",
            "watch",
            KEEPER_UNIT,
            "both the keeper and the timer are active",
            problem=(
                f"both {KEEPER_UNIT} and {timer_name} are active; "
                "exactly one runner may garden a registry"
            ),
            fix=(
                f"disable one runner: systemctl --user disable --now {timer_name} "
                "to keep the keeper (then run agentctl tabs enable to clear the "
                f"timer's boot listing), or systemctl --user disable --now {KEEPER_UNIT} "
                "to keep the timer (then run agentctl tabs enable --timer to clear "
                "the keeper's boot listing), then rerun agentctl tabs check"
            ),
        )
    if foreground_live and (keeper_ours or timer_active):
        # Exactly one runner (#3208): a live foreground watch beside
        # an active systemd runner is a proven conflict.
        assert foreground is not None
        unit = KEEPER_UNIT if keeper_ours else timer_name
        pid = foreground["pid"]
        return verdict(
            "on",
            "watch" if keeper_ours else "timer",
            unit,
            f"both {unit} and a foreground agentctl watch (pid {pid}) are active",
            problem=(
                f"a foreground agentctl watch (pid {pid}) gardens while {unit} is active; "
                "exactly one runner may garden a registry"
            ),
            fix=(
                f"stop one runner: stop the supervised foreground agentctl watch to keep {unit}, "
                f"or systemctl --user disable --now {unit} to keep the foreground watch, "
                "then rerun agentctl tabs check"
            ),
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
        detail = "the keeper is active and its health is fresh with tab_hygiene on"
        if timer_boot_present:
            # On, but the timer also starts at boot: `tabs enable`
            # clears the timer's boot presence.
            return verdict(
                "on",
                "watch",
                KEEPER_UNIT,
                detail,
                problem=(
                    f"{timer_name} is enabled for boot while {KEEPER_UNIT} gardens; "
                    "exactly one runner may garden a registry"
                ),
                fix="agentctl tabs enable",
            )
        return verdict("on", "watch", KEEPER_UNIT, detail)
    if keeper_active and keeper_serves is None and not timer_active:
        return verdict(
            "unknown",
            "watch",
            KEEPER_UNIT,
            "the keeper unit is active but cannot be proven to serve this registry",
        )
    if timer_active:
        # Mirror the keeper rule: an unreadable duty is unknown.
        if not duty_known:
            return verdict(
                "unknown", "timer", timer_name, "the tab_hygiene duty cannot be read"
            )
        if not duty_on:
            return verdict("off", "timer", timer_name, "the tab_hygiene duty is off")
        if timer_failed:
            return verdict("off", "timer", timer_name, "the timer's last pass failed")
        # A pass from another boot never ran this boot.
        other_boot = bool(
            boot_id and timer_pass_boot and boot_id != timer_pass_boot
        )
        same_boot_pass = None if other_boot else timer_last_pass
        if same_boot_pass is None:
            if other_boot:
                detail = (
                    "the timer's last pass belongs to another boot; "
                    "it has not run this boot"
                )
            elif timer_never_ran:
                detail = "the timer's pass has never run"
            else:
                detail = "the timer has not completed a pass this boot"
            return verdict("off", "timer", timer_name, detail)
        if now - same_boot_pass > HEALTH_FRESH_SECONDS:
            return verdict(
                "off",
                "timer",
                timer_name,
                f"the timer's last pass is stale (last pass {now - same_boot_pass:.0f}s ago)",
            )
        detail = "the tab-hygiene timer is active and its last pass completed"
        if keeper_boot_present:
            # On, but the keeper also starts at boot:
            # `tabs enable --timer` clears its boot presence.
            return verdict(
                "on",
                "timer",
                timer_name,
                detail,
                problem=(
                    f"{KEEPER_UNIT} is enabled for boot while {timer_name} gardens; "
                    "exactly one runner may garden a registry"
                ),
                fix="agentctl tabs enable --timer",
            )
        return verdict("on", "timer", timer_name, detail)
    if foreground is not None:
        # No systemd runner gardens: the foreground watch's record
        # decides (#3208), even where systemctl cannot run at all.
        if not duty_known:
            return verdict("unknown", "foreground", None, "the tab_hygiene duty cannot be read")
        if not duty_on:
            return verdict("off", "foreground", None, "the tab_hygiene duty is off")
        problem = _foreground_liveness_problem(foreground, boot_id)
        if problem is None:
            passed_at = foreground["checked_at"]
            interval = foreground["interval_seconds"]
            bound = max(HEALTH_FRESH_SECONDS, 3.0 * (interval if isinstance(interval, float) else 0.0))
            if not isinstance(passed_at, float):
                problem = "the foreground watch record names no pass time"
            elif now - passed_at > bound:
                problem = f"the foreground watch's last pass is stale (last pass {now - passed_at:.0f}s ago)"
        if problem is not None:
            return verdict("off", "foreground", None, problem)
        return verdict(
            "on",
            "foreground",
            None,
            f"a foreground agentctl watch (pid {foreground['pid']}) is running "
            "and its last pass is fresh with tab_hygiene on",
        )
    if keeper in ("unknown", "tool-missing") or timer in ("unknown", "tool-missing"):
        if keeper == "unknown":
            reason = f"the keeper unit cannot be probed: {keeper_unknown}"
        elif timer == "unknown":
            reason = f"the timer unit cannot be probed: {timer_unknown}"
        else:
            reason = "systemctl is not installed, so no systemd runner can be probed"
        return verdict("unknown", "none", None, reason)
    if keeper_active and keeper_serves is False:
        return verdict(
            "off",
            "none",
            None,
            f"{KEEPER_UNIT} serves another registry and no timer is active",
        )
    return verdict("off", "none", None, "no keeper or timer is active")


def tab_hygiene_status(registry: Path) -> dict[str, object]:
    """The whole per-registry `tab_hygiene` judgement (#2878).

    Asking by name gets the whole answer, an absent `systemctl`
    included: the Rust edition's `tabs check` judges these same
    facts and names the missing tool as its unproven reason, and
    this edition has no tabs command of its own.
    """
    return _tab_hygiene_judgement(registry)[0]


def ordinary_tab_hygiene_status(registry: Path) -> dict[str, object] | None:
    """The `tab_hygiene` object an ordinary command carries, when it
    carries one (#3402).

    `list` and `status` say nothing about gardening on a host with no
    `systemctl`, no foreground watch and no pin: there is no runner
    anybody configured, only a tool that isn't there. A pin, a
    foreground watch, or a probe that ran and failed all keep their
    object, because each of those is a fact about this registry.
    """
    status, absent_tool_only = _tab_hygiene_judgement(registry)
    return None if absent_tool_only else status
