"""Canonical JSON and YAML (de)serialization for a :class:`~tick_hub.model.TickConfig`.

This is the on-disk / interchange form the CLI loads via ``--config FILE``. The schema mirrors the
dataclasses field-for-field. Parsing is STRICT and fails loudly on a malformed document
(:class:`TickConfigError`), never silently defaulting a wrong-typed field.

YAML (:func:`config_from_yaml` / :func:`config_to_yaml`) is ISOMORPHIC to the JSON schema: the
parsed YAML object is funneled through the SAME strict narrowing as JSON, so both syntaxes build an
identical model. YAML additionally allows comments and multi-line block scalars (handy for
``description`` fields). Plain (unquoted) YAML scalars are resolved with YAML-1.2 core-schema rules,
so ``no``/``yes``/``on``/``off`` stay strings rather than becoming booleans.

``json.loads`` / ``yaml.load`` yield ``Any``; both are pinned to ``object`` at the parse boundary
and every field's type is re-validated here, so no ``Any`` leaks into the model.
"""

from __future__ import annotations

import json
import os
import sys
from collections.abc import Mapping, Sequence
from typing import TYPE_CHECKING, NoReturn

if TYPE_CHECKING:
    # PyYAML is declared but imported lazily, keeping JSON paths and startup diagnostics usable if
    # an installation is damaged.
    import yaml

from tick_hub.cadence import INTERNAL_STATE_PREFIX
from tick_hub.model import (
    AfterEdge,
    Emit,
    EmitKind,
    Gate,
    GateWhen,
    HealthCheck,
    Reminder,
    TickConfig,
)
from tick_hub.yamlcore import _MISSING_YAML_MSG, core_dump, core_load

__all__ = [
    "config_from_json",
    "config_from_yaml",
    "config_to_json",
    "config_to_yaml",
    "TickConfigError",
]

# Bound arbitrary-precision integers to the format's documented signed 64-bit range.
_I64_MIN = -(2**63)
_I64_MAX = 2**63 - 1


class TickConfigError(ValueError):
    """Raised when a tick-hub config document is malformed."""


def _check_i64(n: int, where: str) -> int:
    if not (_I64_MIN <= n <= _I64_MAX):
        raise TickConfigError(f"{where}: integer {n} does not fit a signed 64-bit range")
    return n


# --- typed narrowing helpers (json.loads yields Any; narrow explicitly, no Any leaks) ---


def _as_obj(value: object, where: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise TickConfigError(f"{where}: expected an object, got {type(value).__name__}")
    out: dict[str, object] = {}
    for key, val in value.items():
        if not isinstance(key, str):
            raise TickConfigError(f"{where}: object keys must be strings")
        if key == "<<":
            raise TickConfigError(f"{where}: mapping key '<<' is reserved and not supported")
        out[key] = val
    return out


def _reject_unknown(m: Mapping[str, object], allowed: frozenset[str], where: str) -> None:
    unknown = sorted(set(m) - allowed)
    if unknown:
        raise TickConfigError(f"{where}: unknown field(s): {', '.join(unknown)}")


def _require_nonempty(value: str, field: str, where: str) -> str:
    if not value.strip():
        raise TickConfigError(f"{where}: field '{field}' must be non-empty")
    return value


def _require_reminder_name(value: str, where: str) -> str:
    value = _require_nonempty(value, "name", where)
    if "=" in value or any(char.isspace() for char in value):
        raise TickConfigError(
            f"{where}: field 'name' must not contain whitespace or '=' "
            "(it is a fired-state key)"
        )
    if value.startswith(INTERNAL_STATE_PREFIX):
        raise TickConfigError(
            f"{where}: field 'name' must not start with reserved internal-state prefix "
            f"{INTERNAL_STATE_PREFIX!r}"
        )
    return value


def _req_str(m: Mapping[str, object], key: str, where: str) -> str:
    val = m.get(key)
    if not isinstance(val, str):
        raise TickConfigError(f"{where}: field '{key}' must be a string")
    return val


def _opt_str(m: Mapping[str, object], key: str, default: str, where: str) -> str:
    val = m.get(key, default)
    if not isinstance(val, str):
        raise TickConfigError(f"{where}: field '{key}' must be a string")
    return val


def _opt_int(m: Mapping[str, object], key: str, default: int, where: str) -> int:
    val = m.get(key, default)
    if isinstance(val, bool) or not isinstance(val, int):
        raise TickConfigError(f"{where}: field '{key}' must be an integer")
    return _check_i64(val, f"{where}.{key}")


def _opt_nonnegative_int(m: Mapping[str, object], key: str, default: int, where: str) -> int:
    value = _opt_int(m, key, default, where)
    if value < 0:
        raise TickConfigError(f"{where}: field '{key}' must be non-negative")
    return value


def _opt_positive_int_or_none(
    m: Mapping[str, object], key: str, where: str
) -> int | None:
    if key not in m:
        return None
    value = _opt_int(m, key, 0, where)
    if value <= 0:
        raise TickConfigError(f"{where}: field '{key}' must be positive")
    return value


def _opt_bool(m: Mapping[str, object], key: str, default: bool, where: str) -> bool:
    val = m.get(key, default)
    if not isinstance(val, bool):
        raise TickConfigError(f"{where}: field '{key}' must be a boolean")
    return val


def _opt_str_list(m: Mapping[str, object], key: str, where: str) -> tuple[str, ...]:
    if key not in m:
        return ()
    val = m[key]
    if not isinstance(val, list):
        raise TickConfigError(f"{where}: field '{key}' must be a list of strings")
    out: list[str] = []
    for item in val:
        if not isinstance(item, str):
            raise TickConfigError(f"{where}: field '{key}' must contain only strings")
        out.append(item)
    return tuple(out)


def _opt_str_str_map(m: Mapping[str, object], key: str, where: str) -> dict[str, str]:
    if key not in m:
        return {}
    val = m[key]
    obj = _as_obj(val, f"{where}.{key}")
    out: dict[str, str] = {}
    for name, text in obj.items():
        if not isinstance(text, str):
            raise TickConfigError(f"{where}.{key}.{name}: must be a string")
        out[name] = text
    return out


def _gate_from(value: object, where: str) -> Gate | None:
    if value is None:
        return None
    obj = _as_obj(value, where)
    _reject_unknown(
        obj, frozenset({"cmd", "when", "capture", "timeout_secs", "parallel"}), where
    )
    when_name = _opt_str(obj, "when", GateWhen.SUCCESS.value, where)
    try:
        when = GateWhen(when_name)
    except ValueError as exc:
        raise TickConfigError(
            f"{where}.when: unknown value {when_name!r} "
            f"(allowed: {[w.value for w in GateWhen]})"
        ) from exc
    return Gate(
        cmd=_req_str(obj, "cmd", where),
        when=when,
        capture=_opt_bool(obj, "capture", False, where),
        timeout_secs=_opt_positive_int_or_none(obj, "timeout_secs", where),
        parallel=_opt_bool(obj, "parallel", False, where),
    )


def _emit_from(value: object, where: str) -> Emit:
    obj = _as_obj(value, where)
    _reject_unknown(obj, frozenset({"kind", "title", "skill", "fields"}), where)
    kind_name = _opt_str(obj, "kind", EmitKind.ACTION.value, where)
    try:
        kind = EmitKind(kind_name)
    except ValueError as exc:
        raise TickConfigError(
            f"{where}.kind: unknown value {kind_name!r} "
            f"(allowed: {[k.value for k in EmitKind]})"
        ) from exc
    emit = Emit(
        kind=kind,
        title=_opt_str(obj, "title", "", where),
        skill=_opt_str(obj, "skill", "", where),
        fields=_opt_str_str_map(obj, "fields", where),
    )
    if emit.kind is EmitKind.ACTION and not emit.skill.strip():
        raise TickConfigError(f"{where}: an ACTION emit requires a non-empty 'skill'")
    return emit


def _after_from(value: object, where: str) -> tuple[AfterEdge, ...]:
    if value is None:
        return ()
    if not isinstance(value, list):
        raise TickConfigError(f"{where}: field 'after' must be a list of edge objects")
    out: list[AfterEdge] = []
    for index, entry in enumerate(value):
        edge_where = f"{where}.after[{index}]"
        obj = _as_obj(entry, edge_where)
        _reject_unknown(obj, frozenset({"name", "require_success"}), edge_where)
        out.append(
            AfterEdge(
                name=_require_reminder_name(_req_str(obj, "name", edge_where), edge_where),
                require_success=_opt_bool(obj, "require_success", False, edge_where),
            )
        )
    return tuple(out)


def _reminder_from(value: object, where: str) -> Reminder:
    obj = _as_obj(value, where)
    _reject_unknown(
        obj,
        frozenset(
            {
                "name",
                "emit",
                "cadence_secs",
                "cadence_offset_secs",
                "cadence_window_secs",
                "requires_flags",
                "depends_on",
                "gate",
                "max_duration_secs",
                "after",
            }
        ),
        where,
    )
    emit_raw = obj.get("emit")
    if emit_raw is None:
        raise TickConfigError(f"{where}: field 'emit' is required")
    depends_on = _opt_str_list(obj, "depends_on", where)
    for index, dependency in enumerate(depends_on):
        _require_reminder_name(dependency, f"{where}.depends_on[{index}]")
    cadence_secs = _opt_nonnegative_int(obj, "cadence_secs", 0, where)
    cadence_offset_secs: int | None = None
    if obj.get("cadence_offset_secs") is not None:
        # Refuse a phase that cannot mean what it says, rather than silently
        # normalising it: an offset on an every-tick reminder has no window to sit
        # in, and an offset at or beyond the cadence aliases onto a different
        # window than the author wrote. Both are configuration mistakes that would
        # otherwise show up as a reminder quietly running on the wrong tick.
        cadence_offset_secs = _opt_nonnegative_int(obj, "cadence_offset_secs", 0, where)
        if cadence_secs <= 0:
            raise TickConfigError(
                f"{where}: 'cadence_offset_secs' requires a positive 'cadence_secs'; "
                "an every-tick reminder is always due and cannot be phased"
            )
        if cadence_offset_secs >= cadence_secs:
            raise TickConfigError(
                f"{where}: 'cadence_offset_secs' ({cadence_offset_secs}) must be less than "
                f"'cadence_secs' ({cadence_secs}); a larger offset names the same instants "
                "as offset % cadence and hides which tick the author meant"
            )
    cadence_window_secs: int | None = None
    if obj.get("cadence_window_secs") is not None:
        cadence_window_secs = _opt_nonnegative_int(obj, "cadence_window_secs", 0, where)
        if cadence_offset_secs is None:
            raise TickConfigError(
                f"{where}: 'cadence_window_secs' requires 'cadence_offset_secs'; "
                "a window only means anything relative to a phase"
            )
        if not 0 < cadence_window_secs <= cadence_secs:
            raise TickConfigError(
                f"{where}: 'cadence_window_secs' ({cadence_window_secs}) must be greater "
                f"than 0 and at most 'cadence_secs' ({cadence_secs})"
            )
    max_duration_secs: int | None = None
    if obj.get("max_duration_secs") is not None:
        max_duration_secs = _opt_positive_int_or_none(obj, "max_duration_secs", where)
    return Reminder(
        name=_require_reminder_name(_req_str(obj, "name", where), where),
        emit=_emit_from(emit_raw, f"{where}.emit"),
        cadence_secs=cadence_secs,
        cadence_offset_secs=cadence_offset_secs,
        cadence_window_secs=cadence_window_secs,
        requires_flags=_opt_str_list(obj, "requires_flags", where),
        depends_on=depends_on,
        gate=_gate_from(obj.get("gate"), f"{where}.gate"),
        max_duration_secs=max_duration_secs,
        after=_after_from(obj.get("after"), where),
    )


def _validate_dependencies(reminders: Sequence[Reminder]) -> None:
    by_name = {reminder.name: reminder for reminder in reminders}
    for reminder in reminders:
        if len(set(reminder.depends_on)) != len(reminder.depends_on):
            raise TickConfigError(
                f"<root>: reminder {reminder.name!r} has duplicate depends_on entries"
            )
        for dependency in reminder.depends_on:
            if dependency == reminder.name:
                raise TickConfigError(
                    f"<root>: reminder {reminder.name!r} cannot depend on itself"
                )
            if dependency not in by_name:
                raise TickConfigError(
                    f"<root>: reminder {reminder.name!r} depends on unknown reminder "
                    f"{dependency!r}"
                )

    visiting: set[str] = set()
    visited: set[str] = set()

    def visit(name: str, path: tuple[str, ...]) -> None:
        if name in visited:
            return
        if name in visiting:
            cycle = " -> ".join((*path, name))
            raise TickConfigError(f"<root>: reminder dependency cycle: {cycle}")
        visiting.add(name)
        for dependency in by_name[name].depends_on:
            visit(dependency, (*path, name))
        visiting.remove(name)
        visited.add(name)

    for reminder in reminders:
        visit(reminder.name, ())

    for reminder in reminders:
        edge_names = [edge.name for edge in reminder.after]
        if len(set(edge_names)) != len(edge_names):
            raise TickConfigError(
                f"<root>: reminder {reminder.name!r} has duplicate after entries"
            )
        for edge in reminder.after:
            if edge.name == reminder.name:
                raise TickConfigError(
                    f"<root>: reminder {reminder.name!r} cannot run after itself"
                )
            if edge.name not in by_name:
                raise TickConfigError(
                    f"<root>: reminder {reminder.name!r} runs after unknown reminder "
                    f"{edge.name!r}"
                )
            if not isinstance(edge.require_success, bool):
                raise TickConfigError(
                    f"<root>: reminder {reminder.name!r} after entry for "
                    f"{edge.name!r} must declare require_success as a boolean"
                )

    after_visiting: set[str] = set()
    after_visited: set[str] = set()

    def visit_after(name: str, path: tuple[str, ...]) -> None:
        if name in after_visited:
            return
        if name in after_visiting:
            cycle = " -> ".join((*path, name))
            raise TickConfigError(f"<root>: reminder after cycle: {cycle}")
        after_visiting.add(name)
        for edge in by_name[name].after:
            visit_after(edge.name, (*path, name))
        after_visiting.remove(name)
        after_visited.add(name)

    for reminder in reminders:
        visit_after(reminder.name, ())


def _health_from(value: object, where: str) -> HealthCheck:
    obj = _as_obj(value, where)
    _reject_unknown(obj, frozenset({"name", "glob", "threshold_secs", "detail"}), where)
    return HealthCheck(
        name=_require_nonempty(_req_str(obj, "name", where), "name", where),
        glob=_require_nonempty(_req_str(obj, "glob", where), "glob", where),
        threshold_secs=_opt_nonnegative_int(obj, "threshold_secs", 0, where),
        detail=_opt_str(obj, "detail", "", where),
    )


# --- the common health-check catalog (#3332 tick-hub-health-library) ---
#
# One line by name expands, in the loader, into the reminder the engine
# already runs. Cadence, deadlines, ordering, no-result handling, and
# fired-state therefore stay here rather than in each checker, and a
# catalog entry can't quietly get weaker semantics than a hand-written
# gate. Every wrapper exits 0 to fire, 1 when healthy, and 75 when it
# couldn't check, which the engine renders as NO_RESULT before it ever
# looks at `when`. A checker that couldn't check must not read healthy.

_CATALOG_EXTERNAL = r"""
import subprocess, sys
mode, argv = sys.argv[1], sys.argv[2:]
try:
    run = subprocess.run(argv, capture_output=True, text=True, errors="replace")
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
lines = [line.strip() for line in (run.stdout + run.stderr).splitlines() if line.strip()]
detail = " ".join((lines[0] if lines else "no output").split())[:240]
print(f"exit={run.returncode}\ndetail={detail}")
if run.returncode == 0:
    raise SystemExit(1)
# Only documented verdict exits fire. A broken dependency, usage error,
# or missing tool is could-not-check, never a host violation.
fire = {"bridge": {1, 3}, "nonzero": {1}, "ready": {7, 22, 28}}[mode]
if run.returncode not in fire:
    print(f"summary=could-not-check: {argv[0]} exited {run.returncode}: {detail}")
    raise SystemExit(75)
raise SystemExit(0)
"""

_CATALOG_BTRFS = r"""
import re, subprocess, sys
mount, warn = sys.argv[1], int(sys.argv[2])
try:
    out = subprocess.run(["btrfs", "filesystem", "usage", "-b", mount],
                         capture_output=True, text=True, errors="replace")
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
found = re.search(r"^Metadata,[^:]+: Size:(\d+), Used:(\d+)", out.stdout, re.M)
free = re.search(r"Free \(estimated\):\s+(\d+)", out.stdout)
if out.returncode or not found or not int(found.group(1)):
    print("summary=could-not-check: btrfs usage gave no metadata row")
    raise SystemExit(75)
size, used = int(found.group(1)), int(found.group(2))
pct = used * 100.0 / size
print(f"metadata_pct={pct:.1f}")
print(f"metadata_used_gib={used / 2**30:.1f}")
print(f"free_gib={int(free.group(1)) / 2**30:.1f}" if free else "free_gib=unknown")
raise SystemExit(0 if pct >= warn else 1)
"""

_CATALOG_EDEN = r"""
import sys
maximum = int(sys.argv[1])
try:
    mounts = open("/proc/mounts", encoding="utf-8", errors="replace").read()
except OSError as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
points = [p[1] for line in mounts.splitlines()
          if len(p := line.split()) > 2 and p[2] == "fuse.edenfs"]
print(f"checkouts={len(points)}")
print("mounts=" + (",".join(points[:8]) or "none"))
raise SystemExit(0 if len(points) > maximum else 1)
"""

_CATALOG_DISK = r"""
import json, subprocess, sys
requested = [sys.argv[i + 1].split("=", 1)[0] for i, a in enumerate(sys.argv) if a == "--team"]
try:
    run = subprocess.run([sys.executable, *sys.argv[1:]], capture_output=True, text=True, errors="replace")
    if run.returncode:
        raise ValueError(f"checker exited {run.returncode}")
    report = json.loads(run.stdout)
    if not isinstance(report, dict) or not isinstance(report.get("teams"), list):
        raise ValueError("report has no teams list")
    teams = report["teams"]
    seen = []
    gaps = []
    for team in teams:
        if not isinstance(team, dict) or not isinstance(team.get("team"), str) \
                or not isinstance(team.get("gaps"), list) \
                or not all(isinstance(g, str) for g in team["gaps"]):
            raise ValueError("a team row has no name or gaps list")
        seen.append(team["team"])
        gaps += [(team["team"], gap) for gap in team["gaps"]]
    if sorted(seen) != sorted(requested):
        raise ValueError(f"report covers {seen}, not the requested {requested}")
    host = report["gaps"]
    if not isinstance(host, list) or not all(isinstance(g, str) for g in host):
        raise ValueError("host gaps aren't a list of strings")
    gaps += [("host", gap) for gap in host]
except Exception as error:
    print(f"summary=could-not-check: {error}")
    raise SystemExit(75)
print(f"teams={len(teams)}")
print(f"gaps={len(gaps)}")
print("detail=" + " ".join(("; ".join(f"{t}: {g}" for t, g in gaps[:4]) or "compliant").split())[:300])
raise SystemExit(0 if gaps else 1)
"""


def _catalog_quote(value: str) -> str:
    return "'" + value.replace("'", "'\\''") + "'"


def _catalog_cmd(script: str, *args: str) -> str:
    script = "try:\n" + "\n".join("    " + line for line in script.splitlines()) + (
        "\nexcept SystemExit:\n    raise\nexcept Exception as error:\n"
        "    print(f'summary=could-not-check: {error}')\n    raise SystemExit(75)\n")
    inner = " ".join([_catalog_quote(sys.executable), "-c", _catalog_quote(script), *map(_catalog_quote, args)])
    return (f"{inner}; rc=$?; case $rc in 0|1|75) exit $rc;; *) "
            "echo \"summary=could-not-check: catalog wrapper exited $rc\"; exit 75;; esac")


def _catalog_str(obj: Mapping[str, object], key: str, where: str, default: str = "") -> str:
    value = _opt_str(obj, key, default, where)
    return os.path.expanduser(_require_nonempty(value, key, where))


def _check_from(value: object, where: str) -> Reminder:
    obj = _as_obj(value, where)
    use = _require_nonempty(_req_str(obj, "use", where), "use", where)
    common = {"use", "name", "cadence_secs"}
    specs: dict[str, tuple[frozenset[str], int, int]] = {
        # name: (parameters, cadence, gate timeout). Cadences are slow on
        # purpose: these are host conditions, not request paths, and a
        # check that runs every tick teaches people to ignore it.
        "btrfs-metadata": (frozenset({"mount", "warn_pct"}), 3600, 30),
        "eden-checkouts": (frozenset({"max"}), 3600, 30),
        "bridge-health": (frozenset({"registry", "bridge_state", "agentctl"}), 300, 60),
        "agent-watch": (frozenset({"registry", "agentctl"}), 900, 300),
        "slot-orphans": (frozenset({"project_root", "wrkslots"}), 21600, 600),
        "vibe-talk-ready": (frozenset({"url"}), 300, 30),
        "disk-nested-images": (frozenset({"checker", "teams", "top_coordinator"}), 21600, 300),
    }
    if use not in specs:
        raise TickConfigError(
            f"{where}: unknown check {use!r}; the catalog holds {', '.join(sorted(specs))}"
        )
    params, cadence, timeout = specs[use]
    _reject_unknown(obj, frozenset(common | params), where)
    name = _require_reminder_name(_opt_str(obj, "name", use, where), where)
    cadence = _opt_nonnegative_int(obj, "cadence_secs", cadence, where)
    if use == "btrfs-metadata":
        # 75% leaves room to act. The host that prompted this died with
        # metadata effectively full and data space to spare.
        mount = _catalog_str(obj, "mount", where)
        warn = _opt_int(obj, "warn_pct", 75, where)
        if not 1 <= warn <= 99:
            raise TickConfigError(f"{where}: field 'warn_pct' must be between 1 and 99")
        cmd = _catalog_cmd(_CATALOG_BTRFS, mount, str(warn))
        title = f"btrfs metadata on {mount} is {{metadata_pct}}% ({{metadata_used_gib}} GiB, {{free_gib}} GiB free)"
    elif use == "eden-checkouts":
        maximum = _opt_nonnegative_int(obj, "max", 5, where)
        cmd = _catalog_cmd(_CATALOG_EDEN, str(maximum))
        title = f"{{checkouts}} live Eden checkouts, over the {maximum} this host allows: {{mounts}}"
    elif use == "bridge-health":
        cmd = _catalog_cmd(
            _CATALOG_EXTERNAL, "bridge", _catalog_str(obj, "agentctl", where, "agentctl"),
            "--registry", _catalog_str(obj, "registry", where), "chat", "health",
            "--bridge-state", _catalog_str(obj, "bridge_state", where),
        )
        title = "chat bridge isn't healthy (exit {exit}): {detail}"
    elif use == "agent-watch":
        cmd = _catalog_cmd(
            _CATALOG_EXTERNAL, "nonzero", _catalog_str(obj, "agentctl", where, "agentctl"),
            "--registry", _catalog_str(obj, "registry", where), "watch", "--once", "--check-only",
        )
        title = "agent watch didn't pass, could-not-check included (exit {exit}): {detail}"
    elif use == "slot-orphans":
        cmd = _catalog_cmd(
            _CATALOG_EXTERNAL, "nonzero", _catalog_str(obj, "wrkslots", where, "wrkslots"),
            "--project-root", _catalog_str(obj, "project_root", where), "audit", "--gate",
        )
        title = "slots need attention (exit {exit}): {detail}"
    elif use == "vibe-talk-ready":
        # readyz, never healthz: healthz is process liveness and passes
        # while channel views answer 503.
        cmd = _catalog_cmd(_CATALOG_EXTERNAL, "ready", "curl", "-fsS", "-m", "10",
                           _catalog_str(obj, "url", where))
        title = "vibe-talk isn't ready (curl exit {exit}): {detail}"
    else:
        # A reporter, not an alarm (#3330). The checker always exits 0,
        # so this wrapper judges its JSON; deleted cgroup scopes vanish
        # between samples and direct md0 writes include loop writeback,
        # which is why the note says look rather than act.
        teams = _opt_str_str_map(obj, "teams", where)
        if not teams:
            raise TickConfigError(f"{where}: field 'teams' must name at least one team")
        args = [_catalog_str(obj, "checker", where)]
        for team in sorted(teams):
            args += ["--team", f"{team}={os.path.expanduser(teams[team])}"]
        if "top_coordinator" in obj:
            args += ["--top-coordinator", _catalog_str(obj, "top_coordinator", where)]
        cmd = _catalog_cmd(_CATALOG_DISK, *args)
        title = ("strict disk report: {gaps} gaps over {teams} teams — {detail} "
                 "(report only, not enforcement)")
    # Every check delivers as an action, disk included: tick-deliver
    # never delivers notes, and the title carries the reporter limit.
    emit = Emit(kind=EmitKind.ACTION, title=title, skill="tick-hub",
                fields={"check": use})
    return Reminder(
        name=name, emit=emit, cadence_secs=cadence,
        gate=Gate(cmd=cmd, when=GateWhen.SUCCESS, capture=True, timeout_secs=timeout),
        max_duration_secs=timeout,
    )

def _reject_json_constant(token: str) -> NoReturn:
    """Reject JSON's non-standard ``Infinity`` / ``-Infinity`` / ``NaN`` literals.

    Python's ``json`` accepts these by default, but they are outside this format's strict JSON
    contract."""
    raise TickConfigError(f"invalid JSON: non-finite float literal {token!r} is not allowed")


def config_from_json(text: str) -> TickConfig:
    """Parse a tick-hub config JSON document into a :class:`TickConfig`."""
    try:
        def unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
            result: dict[str, object] = {}
            for key, value in pairs:
                if key in result:
                    raise TickConfigError(f"invalid JSON: duplicate object key {key!r}")
                result[key] = value
            return result

        raw: object = json.loads(
            text,
            parse_constant=_reject_json_constant,
            object_pairs_hook=unique_object,
        )
    except json.JSONDecodeError as exc:
        raise TickConfigError(f"invalid JSON: {exc}") from exc
    return _config_from_obj(raw)


def config_from_yaml(text: str) -> TickConfig:
    """Parse a tick-hub config YAML document into a :class:`TickConfig`.

    YAML is ISOMORPHIC to the JSON schema: the parsed object funnels through the same typed
    narrowing (:func:`_config_from_obj`), and plain scalars resolve with YAML-1.2 core-schema rules
    (:mod:`tick_hub.yamlcore`).

    If the declared PyYAML dependency is missing, this raises :class:`TickConfigError` with an
    actionable repair hint (JSON remains available)."""
    try:
        import yaml
    except ModuleNotFoundError as exc:
        raise TickConfigError(_MISSING_YAML_MSG) from exc
    try:
        raw: object = core_load(text)
    except yaml.YAMLError as exc:
        raise TickConfigError(f"invalid YAML: {exc}") from exc
    return _config_from_obj(raw)


def _config_from_obj(raw: object) -> TickConfig:
    doc = _as_obj(raw, "<root>")
    _reject_unknown(
        doc, frozenset({"reminders", "health_checks", "checks", "description", "deadline_secs"}), "<root>"
    )
    reminders: list[Reminder] = []
    if "reminders" in doc:
        reminders_raw = doc["reminders"]
        if not isinstance(reminders_raw, list):
            raise TickConfigError("<root>: 'reminders' must be a list")
        for i, entry in enumerate(reminders_raw):
            reminders.append(_reminder_from(entry, f"reminders[{i}]"))
    if "checks" in doc:
        # An empty checks: section is the setup template before anyone
        # uncomments an entry, so null means no checks rather than an error.
        checks_raw = doc["checks"] if doc["checks"] is not None else []
        if not isinstance(checks_raw, list):
            raise TickConfigError("<root>: 'checks' must be a list")
        for i, entry in enumerate(checks_raw):
            reminders.append(_check_from(entry, f"checks[{i}]"))
    reminder_names = [reminder.name for reminder in reminders]
    if len(set(reminder_names)) != len(reminder_names):
        raise TickConfigError("<root>: reminder names must be unique")
    _validate_dependencies(reminders)
    health: list[HealthCheck] = []
    if "health_checks" in doc:
        health_raw = doc["health_checks"]
        if not isinstance(health_raw, list):
            raise TickConfigError("<root>: 'health_checks' must be a list")
        for i, entry in enumerate(health_raw):
            health.append(_health_from(entry, f"health_checks[{i}]"))
    health_names = [check.name for check in health]
    if len(set(health_names)) != len(health_names):
        raise TickConfigError("<root>: health check names must be unique")
    deadline_secs: int | None = None
    if doc.get("deadline_secs") is not None:
        deadline_secs = _opt_positive_int_or_none(doc, "deadline_secs", "<root>")
    return TickConfig(
        reminders=tuple(reminders),
        health_checks=tuple(health),
        description=_opt_str(doc, "description", "", "<root>"),
        deadline_secs=deadline_secs,
    )


# --- serialization (canonical, deterministic) ---


def _gate_to_obj(gate: Gate | None) -> object:
    if gate is None:
        return None
    obj: dict[str, object] = {
        "cmd": gate.cmd,
        "when": gate.when.value,
        "capture": gate.capture,
    }
    if gate.timeout_secs is not None:
        obj["timeout_secs"] = gate.timeout_secs
    if gate.parallel:
        obj["parallel"] = True
    return obj


def _emit_to_obj(emit: Emit) -> dict[str, object]:
    if "<<" in emit.fields:
        raise TickConfigError("emit.fields: mapping key '<<' is reserved and not supported")
    return {
        "kind": emit.kind.value,
        "title": emit.title,
        "skill": emit.skill,
        "fields": dict(sorted(emit.fields.items())),
    }


def _reminder_to_obj(rem: Reminder) -> dict[str, object]:
    obj: dict[str, object] = {
        "name": rem.name,
        "cadence_secs": rem.cadence_secs,
        **(
            {"cadence_offset_secs": rem.cadence_offset_secs}
            if rem.cadence_offset_secs is not None
            else {}
        ),
        **(
            {"cadence_window_secs": rem.cadence_window_secs}
            if rem.cadence_window_secs is not None
            else {}
        ),
        "requires_flags": list(rem.requires_flags),
        "gate": _gate_to_obj(rem.gate),
        "emit": _emit_to_obj(rem.emit),
    }
    if rem.depends_on:
        obj["depends_on"] = list(rem.depends_on)
    if rem.max_duration_secs is not None:
        obj["max_duration_secs"] = rem.max_duration_secs
    if rem.after:
        obj["after"] = [
            {"name": edge.name, "require_success": edge.require_success} for edge in rem.after
        ]
    return obj


def _health_to_obj(hc: HealthCheck) -> dict[str, object]:
    return {
        "name": hc.name,
        "glob": hc.glob,
        "threshold_secs": hc.threshold_secs,
        "detail": hc.detail,
    }


def _config_to_obj(cfg: TickConfig) -> dict[str, object]:
    obj: dict[str, object] = {
        "description": cfg.description,
        "health_checks": [_health_to_obj(h) for h in cfg.health_checks],
        "reminders": [_reminder_to_obj(r) for r in cfg.reminders],
    }
    if cfg.deadline_secs is not None:
        obj["deadline_secs"] = cfg.deadline_secs
    # Public dataclasses are directly constructible. Validate them through the same strict
    # narrowing path before serializing so every emitted document is guaranteed loadable.
    _config_from_obj(obj)
    return obj


def config_to_json(cfg: TickConfig) -> str:
    """Serialize a :class:`TickConfig` to canonical, deterministic JSON (2-space indent)."""
    return json.dumps(_config_to_obj(cfg), indent=2, ensure_ascii=False)


def config_to_yaml(cfg: TickConfig) -> str:
    """Serialize a :class:`TickConfig` to a YAML document that round-trips through
    :func:`config_from_yaml`.

    If the declared PyYAML dependency is missing, this raises :class:`TickConfigError` with an
    actionable repair hint (JSON remains available)."""
    try:
        return core_dump(_config_to_obj(cfg))
    except ModuleNotFoundError as exc:
        raise TickConfigError(_MISSING_YAML_MSG) from exc
