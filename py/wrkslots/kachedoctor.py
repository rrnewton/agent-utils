"""Kache store identity for the full doctor (#3067, first slice).

Proves, from ``/proc`` and the store's small JSON state alone, that the
configured daemon unit serves the configured store, and names second
daemons and wrappers without that store. It never invokes kache -- a
bare probe can self-spawn a daemon -- and it never deletes, restarts,
or edits anything: doctor names, custody decides. Budget, registered
bytes, and the GC trigger are the next slice, once the trigger is
settled from source rather than inferred.
"""

from __future__ import annotations

import dataclasses
import datetime as dt
import json
import os
import subprocess
import time
from collections.abc import Callable, Mapping
from pathlib import Path

#: One bounded ``systemctl`` call: argv in, (return code, stdout) or
#: None when the user manager cannot be asked at all.
Runner = Callable[[list[str]], "tuple[int, str] | None"]

_ALLOWED_ENV = (b"RUSTC_WRAPPER", b"RUSTC_WORKSPACE_WRAPPER", b"WRKSLOTS_SLOT")


def run_systemctl(argv: list[str], timeout: float = 10.0) -> tuple[int, str] | None:
    """Run one bounded ``systemctl`` call, returning (return code, stdout).

    None when the timeout is not positive or the user manager cannot be
    asked at all (spawn failure or timeout); stderr is discarded.
    """
    if timeout <= 0:
        return None
    try:
        proc = subprocess.run(
            argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    return proc.returncode, proc.stdout


def _canonical(value: str | Path) -> str:
    # No expanduser: an env value may be taken literally by kache, and a
    # non-absolute one is judged unverifiable before it ever reaches here.
    return os.path.realpath(str(value))


def _check_deadline(deadline: float | None) -> None:
    if deadline is not None and time.monotonic() >= deadline:
        raise TimeoutError("kache check passed the doctor scan deadline")


def _in_group(cgroup: str | None, control_group: str | None) -> bool:
    return bool(
        cgroup and control_group
        and (cgroup == control_group or cgroup.startswith(control_group.rstrip("/") + "/"))
    )


def _in_named_unit(cgroup: str | None, unit: str) -> bool:
    # Exact path component, so a child counts and a lookalike name does not.
    return cgroup is not None and unit in cgroup.strip("/").split("/")


def _read_cmdline(pid_dir: Path) -> tuple[str, ...] | None:
    try:
        raw = (pid_dir / "cmdline").read_bytes()
    except OSError:
        return None
    return tuple(
        part.decode(errors="surrogateescape") for part in raw.split(b"\0") if part
    )


def _read_env(pid_dir: Path) -> dict[str, str] | None:
    """Only the wrapper/store/slot keys, filtered at parse: the rest of
    another process's environment is never kept or printed."""
    try:
        raw = (pid_dir / "environ").read_bytes()
    except OSError:
        return None
    env: dict[str, str] = {}
    for item in raw.split(b"\0"):
        key, sep, value = item.partition(b"=")
        if sep and (key in _ALLOWED_ENV or key.startswith(b"KACHE_")):
            env[key.decode()] = value.decode(errors="surrogateescape")
    return env


def _read_cgroup(pid_dir: Path) -> str | None:
    try:
        text = (pid_dir / "cgroup").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        parts = line.split(":", 2)
        if len(parts) == 3 and parts[2]:
            return parts[2]
    return None


def _boot_time(proc_root: Path) -> int | None:
    try:
        for line in (proc_root / "stat").read_text(encoding="ascii").splitlines():
            if line.startswith("btime "):
                return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        pass
    return None


def _started_at(pid_dir: Path, boot: int | None) -> float | None:
    if boot is None:
        return None
    try:
        raw = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
        # Fields after the parenthesised comm; starttime is field 22.
        fields = raw.rsplit(")", 1)[1].split()
        ticks = int(fields[19])
    except (OSError, ValueError, IndexError):
        return None
    return boot + ticks / os.sysconf("SC_CLK_TCK")


def _iso(moment: float | None) -> str | None:
    if moment is None:
        return None
    return dt.datetime.fromtimestamp(moment, dt.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ"
    )


def _is_daemon(cmdline: tuple[str, ...]) -> bool:
    # Only the measured daemon form. `kache daemon status` and friends are
    # clients; an unrecognised daemon argv reads unverifiable, never false.
    return (
        len(cmdline) >= 3 and Path(cmdline[0]).name == "kache-engine"
        and cmdline[1:3] == ("daemon", "run")
    )


def _index_fds(pid_dir: Path) -> list[tuple[str, bool]] | None:
    """(target, deleted) per open ``index.db``; None when fds are unreadable."""
    try:
        names = os.listdir(pid_dir / "fd")
    except OSError:
        return None
    found: list[tuple[str, bool]] = []
    for name in names:
        try:
            target = os.readlink(pid_dir / "fd" / name)
        except OSError:
            return None  # one unreadable link makes the fd evidence incomplete
        deleted = target.endswith(" (deleted)")
        target = target.removesuffix(" (deleted)")
        if Path(target).name == "index.db":
            found.append((target, deleted))
    return found


def _same_file(one: str | Path, two: str | Path) -> bool:
    try:
        first, second = os.stat(one), os.stat(two)
    except OSError:
        return _canonical(one) == _canonical(two)
    return (first.st_dev, first.st_ino) == (second.st_dev, second.st_ino)


def _daemon_state_pid(store: Path | None) -> int | None:
    if store is None:
        return None
    try:
        raw = json.loads((store / "run" / "daemon.state.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    pid = raw.get("pid") if isinstance(raw, dict) else None
    return pid if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0 else None


@dataclasses.dataclass
class _Process:
    pid: int
    cmdline: tuple[str, ...]
    env: dict[str, str]
    cgroup: str | None
    started: float | None


def _unit_pid(
    store: Path | None, unit: str, proc_root: Path, runner: Runner
) -> tuple[str, int | None, str | None, str | None]:
    """(state, pid, pid source, control group). Never asks for the unit's Environment:
    a generic unit's environment may hold secrets."""
    asked = runner(
        ["systemctl", "--user", "show", unit, "-p", "MainPID,ActiveState,ControlGroup"]
    )
    if asked is not None and asked[0] == 0:
        fields = dict(
            line.split("=", 1) for line in asked[1].splitlines() if "=" in line
        )
        control_group = fields.get("ControlGroup") or None
        if fields.get("ActiveState") != "active":
            return "inactive", None, "systemctl", control_group
        try:
            pid = int(fields.get("MainPID", "0"))
        except ValueError:
            pid = 0
        return "active", pid or None, "systemctl", control_group
    # No user bus (inside a box, say): the lane-env fallback -- the
    # state file's pid, only while its cgroup ends in the unit.
    recorded = _daemon_state_pid(store)
    if recorded is not None:
        cgroup = _read_cgroup(proc_root / str(recorded))
        if cgroup is not None and cgroup.rstrip("/").endswith(f"/{unit}"):
            return "active", recorded, "daemon-state-fallback", cgroup
    return "unverifiable", None, None, None


def _identity(
    store: Path, pid: int, proc_root: Path, control_group: str | None
) -> tuple[str, str, list[str], list[str]]:
    """(identity, fd basis, proven mismatches, unverifiable reasons)."""
    pid_dir = proc_root / str(pid)
    cmdline = _read_cmdline(pid_dir)
    if cmdline is None or not _is_daemon(cmdline):
        return "unverifiable", "unverifiable", [], [
            f"pid {pid} is not a readable kache daemon process"
        ]
    if not _in_group(_read_cgroup(pid_dir), control_group):
        return "unverifiable", "unverifiable", [], [
            f"pid {pid} is not provably in the unit control group "
            f"{control_group or 'unknown'} (the main pid may have been reused)"
        ]
    env = _read_env(pid_dir)
    if env is None:
        return "unverifiable", "unverifiable", [], [f"pid {pid} environment is unreadable"]
    mismatches: list[str] = []
    unverifiable: list[str] = []
    # Empty is absent. A relative or ~ value is unverifiable, not resolved
    # against this doctor's cwd or the daemon's current cwd: the cwd at
    # exec, which decided it, is unknowable.
    cache_dir = env.get("KACHE_CACHE_DIR") or None
    if cache_dir is None:
        mismatches.append(
            "the daemon has no KACHE_CACHE_DIR, so it serves kache's default store"
        )
    elif not Path(cache_dir).is_absolute():
        unverifiable.append(f"the daemon's KACHE_CACHE_DIR is not absolute ({cache_dir})")
    elif _canonical(cache_dir) != _canonical(store):
        mismatches.append(f"the daemon's KACHE_CACHE_DIR is {cache_dir}")
    for key, want in (("KACHE_CONFIG", store / "kache.toml"), ("KACHE_RUNTIME_DIR", store / "run")):
        value = env.get(key) or None
        if value is not None and not Path(value).is_absolute():
            unverifiable.append(f"the daemon's {key} is not absolute ({value})")
        elif value is not None and _canonical(value) != _canonical(want):
            mismatches.append(f"the daemon's {key} is {value}, not {want}")
    fds = _index_fds(pid_dir)
    fd_basis = "unverifiable"
    if fds:
        elsewhere = [
            target + (" (deleted)" if deleted else "")
            for target, deleted in fds
            if deleted or not _same_file(target, store / "index.db")
        ]
        if elsewhere:
            fd_basis = "mismatch"
            mismatches.append(f"the daemon holds index.db at {', '.join(sorted(elsewhere))}")
        else:
            fd_basis = "matched"
    if mismatches:
        return "mismatch", fd_basis, mismatches, []
    if fd_basis == "matched":
        return ("fd" if unverifiable else "fd+env"), fd_basis, [], []
    if unverifiable:
        return "unverifiable", fd_basis, [], unverifiable
    # No index fd proves nothing either way (an idle close is
    # unexcluded); the environment basis stands.
    return "env", fd_basis, [], []


def _wrapper_problem(env: Mapping[str, str], store: Path | None) -> str | None:
    """Why an environment wrapping rustc in kache lacks the store, or None."""
    if not any(
        Path(env.get(key, "")).name == "kache"
        for key in ("RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER")
    ):
        return None
    if store is None:
        return "no kache_store is configured"
    cache_dir = env.get("KACHE_CACHE_DIR") or None
    if cache_dir is None:
        return "KACHE_CACHE_DIR is absent, so kache's default store is used"
    if not Path(cache_dir).is_absolute():
        return (
            f"KACHE_CACHE_DIR is not absolute ({cache_dir}), so which store "
            "it names is unverifiable from here"
        )
    if _canonical(cache_dir) != _canonical(store):
        return f"KACHE_CACHE_DIR is {cache_dir}, not the configured store {store}"
    return None


def _scan(
    proc_root: Path, uid: int, bound_seconds: float
) -> tuple[list[_Process], int, bool]:
    """One same-uid, time-bounded pass; counts are host-visible only."""
    try:
        names = sorted((name for name in os.listdir(proc_root) if name.isdigit()), key=int)
    except OSError:
        return [], 0, True  # an unreadable proc root is incomplete, not empty
    boot = _boot_time(proc_root)
    deadline = time.monotonic() + bound_seconds
    processes: list[_Process] = []
    unreadable = 0
    for name in names:
        if time.monotonic() >= deadline:
            return processes, unreadable, True
        pid_dir = proc_root / name
        try:
            if pid_dir.stat().st_uid != uid:
                continue
        except OSError:
            continue  # exited mid-scan, as everywhere in a census
        cmdline, env = _read_cmdline(pid_dir), _read_env(pid_dir)
        if cmdline is None or env is None:
            if pid_dir.exists():
                unreadable += 1
            continue
        processes.append(
            _Process(int(name), cmdline, env, _read_cgroup(pid_dir), _started_at(pid_dir, boot))
        )
    return processes, unreadable, False


def inspect(
    store: Path | None,
    unit: str,
    sandbox_env: tuple[tuple[str, str], ...],
    *,
    environ: Mapping[str, str] | None = None,
    proc_root: Path = Path("/proc"),
    runner: Runner = run_systemctl,
    uid: int | None = None,
    own_pid: int | None = None,
    scan_bound_seconds: float = 30.0,
    deadline: float | None = None,
) -> tuple[dict[str, object], list[tuple[str, str]]]:
    """The kache section and its (kind, detail) findings, opted-in only.

    The caller gates on ``kache == "opt-in"``, so an unadopted project
    pays no scan and is not judged for another project's daemon.
    """
    _check_deadline(deadline)
    own_env = os.environ if environ is None else environ
    findings: list[tuple[str, str]] = []
    state, pid, source, control_group = _unit_pid(store, unit, proc_root, runner)
    state_pid = _daemon_state_pid(store)
    identity, fd_basis = "unconfigured" if store is None else state, "unverifiable"
    if store is not None and state == "active":
        if pid is None:
            identity = "unverifiable"
            findings.append((
                "kache-daemon-unverifiable",
                f"unit {unit} is active but names no main pid, so whether it "
                f"serves {store} is unprovable",
            ))
        else:
            identity, fd_basis, mismatches, unverifiable = _identity(
                store, pid, proc_root, control_group
            )
            if mismatches:
                findings.append((
                    "kache-daemon-store-mismatch",
                    f"unit {unit} pid {pid} does not serve the configured store "
                    f"{store}: " + "; ".join(mismatches),
                ))
            elif unverifiable:
                findings.append((
                    "kache-daemon-unverifiable",
                    f"unit {unit} is active but whether it serves {store} is "
                    "unprovable: " + "; ".join(unverifiable),
                ))
    elif store is not None and state == "unverifiable":
        findings.append((
            "kache-daemon-unverifiable",
            f"unit {unit} cannot be asked and no daemon state file proves a "
            f"pid serving {store} (a doctor inside a box sees this)",
        ))
    if store is not None and state == "active" and pid is not None \
            and state_pid is not None and state_pid != pid:
        # Drift only: a stale state file does not disprove an open index.
        findings.append((
            "kache-daemon-state-drift",
            f"{store / 'run' / 'daemon.state.json'} names pid {state_pid}, "
            f"not unit {unit} pid {pid}; the state file may be stale",
        ))
    # An inactive daemon is a section field only: uncached builds are
    # the documented fallback, not a defect.
    _check_deadline(deadline)
    bound = scan_bound_seconds
    if deadline is not None:
        bound = min(bound, max(0.0, deadline - time.monotonic()))
    processes, unreadable, truncated = _scan(
        proc_root, os.getuid() if uid is None else uid, bound
    )
    _check_deadline(deadline)
    daemons = [item for item in processes if _is_daemon(item.cmdline)]
    second: list[dict[str, object]] = []
    held_indexes: list[str] = []
    unreadable_fds = 0
    for item in daemons:
        found = _index_fds(proc_root / str(item.pid))
        if found is None:
            unreadable_fds += 1
        fds = found or []
        # A deleted inode is not the live file a recreated path names.
        held_indexes.extend(target for target, deleted in fds if not deleted)
        if item.pid == pid or _in_group(item.cgroup, control_group):
            continue
        if control_group is None and _in_named_unit(item.cgroup, unit):
            # No control group was named -- no bus and no state file
            # proving a pid, say -- so identity stays as judged above;
            # a daemon in the unit's own cgroup is still not a second
            # daemon. A control group systemctl did name is authoritative.
            continue
        membership = (
            "outside" if item.cgroup and control_group else "unverifiable"
        )
        fd_store = str(Path(fds[0][0]).parent) if fds else None
        second.append({
            "pid": item.pid,
            "cgroup": item.cgroup,
            "started_at": _iso(item.started),
            "env_store": item.env.get("KACHE_CACHE_DIR") or None,
            "fd_store": fd_store,
            "unit_membership": membership,
        })
        where = (
            f"outside unit {unit}" if membership == "outside" else
            f"not the unit main pid, and whether it is in unit {unit} is unverifiable"
        )
        findings.append((
            "kache-second-daemon",
            f"pid {item.pid} is a kache daemon {where} "
            f"(cgroup {item.cgroup or 'unknown'}, started {_iso(item.started) or 'unknown'}, "
            + (
                f"KACHE_CACHE_DIR={item.env['KACHE_CACHE_DIR']}"
                if "KACHE_CACHE_DIR" in item.env
                else "no KACHE_CACHE_DIR"
            )
            + f", index store {fd_store or 'unverifiable'}); a deliberate second "
            "project is possible, so identify its writers before retiring anything",
        ))
    cache_home = own_env.get("XDG_CACHE_HOME") or ""
    if not Path(cache_home).is_absolute():
        cache_home = str(Path.home() / ".cache")
    default_index = Path(cache_home) / "kache" / "index.db"
    if (
        default_index.is_file()
        and (store is None or _canonical(default_index.parent) != _canonical(store))
        and not any(_same_file(held, default_index) for held in held_indexes)
    ):
        incomplete = [
            *(["the scan was truncated"] if truncated else []),
            *([f"{unreadable} process(es) were unreadable"] if unreadable else []),
            *([f"{unreadable_fds} daemon fd dir(s) were unreadable"] if unreadable_fds else []),
        ]
        if incomplete:
            findings.append((
                "kache-default-store-unverifiable",
                f"kache's default store {default_index.parent} exists and no "
                "readable daemon holds it, but " + ", ".join(incomplete)
                + "; not a retirement candidate on this evidence",
            ))
        else:
            findings.append((
                "kache-default-store",
                f"kache's default store {default_index.parent} exists, differs from "
                "the configured store, and no host-visible daemon holds it; a "
                "retirement candidate, named only",
            ))
    bare = _bare_wrappers(processes, store, os.getpid() if own_pid is None else own_pid)
    findings.extend(bare[1])
    own_problem = _wrapper_problem(own_env, store)
    if own_problem is not None:
        findings.append((
            "kache-wrapper-without-store",
            f"this doctor process carries a kache rustc wrapper but {own_problem}; "
            "restart the session or re-source its lane environment",
        ))
    configured = dict(sandbox_env)
    sandbox_problem = _wrapper_problem(configured, store)
    if sandbox_problem is not None:
        findings.append((
            "kache-wrapper-without-store",
            f"configuration.sandbox.env re-adds a kache rustc wrapper but "
            f"{sandbox_problem}; it is applied last, including in boxes where "
            "no store is exported",
        ))
    section: dict[str, object] = {
        "store": None if store is None else str(store),
        "unit": unit,
        "daemon_state": state,
        "pid": pid,
        "pid_source": source,
        "identity": identity,
        "fd": fd_basis,
        "daemon_state_pid": state_pid,
        "daemons": len(daemons),
        "second_daemons": second,
        "bare_wrappers": bare[0],
        "unreadable_processes": unreadable,
        "scan_truncated": truncated,
        "host_visible": True,
    }
    _check_deadline(deadline)
    return section, findings


def _bare_wrappers(
    processes: list[_Process], store: Path | None, own_pid: int
) -> tuple[int, list[tuple[str, str]]]:
    """Wrapper-without-store processes, one finding per session.

    Grouped by ``WRKSLOTS_SLOT`` else cgroup: dozens of processes share
    one inherited environment per session, and a finding each would
    bury the sessions that need restarting. This process is judged
    from its own environment by the caller, not counted twice.
    """
    groups: dict[str, list[tuple[_Process, str]]] = {}
    for item in processes:
        problem = _wrapper_problem(item.env, store) if item.pid != own_pid else None
        if problem is None:
            continue
        slot = item.env.get("WRKSLOTS_SLOT")
        key = f"slot {slot}" if slot else f"cgroup {item.cgroup or 'unknown'}"
        groups.setdefault(key, []).append((item, problem))
    findings: list[tuple[str, str]] = []
    for key in sorted(groups):
        members = groups[key]
        oldest = min(
            (item for item, _problem in members),
            key=lambda item: (item.started is None, item.started or 0.0, item.pid),
        )
        problems = sorted({problem for _item, problem in members})
        cgroups = sorted({item.cgroup for item, _p in members if item.cgroup})[:3]
        findings.append((
            "kache-wrapper-without-store",
            f"{len(members)} host-visible process(es) in {key} carry a kache "
            f"rustc wrapper but {'; '.join(problems)} (oldest pid {oldest.pid}, "
            f"started {_iso(oldest.started) or 'unknown'}"
            + (f", cgroups {', '.join(cgroups)}" if cgroups else "")
            + "); restart the session or re-source its lane environment",
        ))
    return sum(len(members) for members in groups.values()), findings


def format_section(section: Mapping[str, object]) -> str:
    """The one text line; the JSON object carries the same fields."""
    def text(key: str) -> str:
        value = section.get(key)
        return "-" if value is None else str(value)

    line = (
        f"kache: store={text('store')} unit={text('unit')} "
        f"daemon={text('daemon_state')} pid={text('pid')} "
        f"identity={text('identity')} fd={text('fd')} "
        f"daemons={text('daemons')} bare_wrappers={text('bare_wrappers')} "
        f"(host-visible, unreadable={text('unreadable_processes')}"
    )
    if section.get("scan_truncated"):
        line += ", scan truncated at its bound"
    return line + ")"
