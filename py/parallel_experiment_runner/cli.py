"""Command-line entry point for parallel-experiment-runner.

Subcommands:
  run          run a seed sweep CONTAINED under dagrun's two-level cgroup scope
  plan-round   resolve + print ONE round's enforced width and lowered DAG (dry, no boxing)
  quickstart   print a self-contained getting-started guide
  userguide    print the full embedded user guide

``--json`` stands before or after either reporting command, and stdout then carries one
document and nothing else. Every dependency-free invocation (``--help``, ``--version``, no
args) exits 0 without importing any optional dependency: YAML is imported lazily only when a
``.yaml`` spec file is read.
"""

from __future__ import annotations

def _build_commit(env: str) -> str:
    import os as _os, re as _re, subprocess as _sp, sys as _sys
    if not any(len(a.split("=")[0])>2 and "--version".startswith(a.split("=")[0]) for a in _sys.argv[1:]): return "unknown"  # incl. argparse abbreviations (--vers)
    value = _os.environ.get(env, "")
    if _re.fullmatch(r"[0-9a-f]{40}", value): return value
    try:
        d = str(__import__("pathlib").Path(__file__).parent)
        if _sp.run(["git","-C",d,"ls-files","--error-unmatch",__import__("pathlib").Path(__file__).name],capture_output=True,timeout=2).returncode: return "unknown"
        out=_sp.run(["git","-C",d,"rev-parse","HEAD"],capture_output=True,text=True,timeout=2)
        return out.stdout.strip() if _re.fullmatch(r"[0-9a-f]{40}", out.stdout.strip()) else "unknown"
    except Exception: return "unknown"

import argparse
import contextlib
import json
import os
import re
import sys
from collections.abc import Mapping, Sequence
from importlib.resources import files
from pathlib import Path

from parallel_experiment_runner import __version__
from parallel_experiment_runner.model import DEFAULT_WALL_TIMEOUT_S, ExperimentSpec

PROG = "parallel-experiment-runner"

#: The commands that answer a report, and so take ``--json``. The guides are
#: text by definition, so asking either for JSON is a usage error rather than
#: a document wrapping a book.
_JSON_COMMANDS = ("run", "plan-round")
_COMMANDS = (*_JSON_COMMANDS, "quickstart", "userguide")

#: Flags that carry one value. The error prescan skips that value, so a
#: workload or a name spelled ``--json`` can't ask for a document, and a
#: ``--format`` value isn't mistaken for the command. Multi-value flags are
#: separate because they eat the bare words behind them.
_VALUE_FLAGS = frozenset({
    "--cpu-cores", "--cpu-timeout", "--detached-resource-report",
    "--detached-unit-prefix", "--disk", "--format", "--hit-regex", "--lane",
    "--log-dir", "--max-concurrency", "--max-pids", "--memory",
    "--memory-reserve", "--name", "--pids", "--profile-key",
    "--profile-store", "--seeds", "--slice-cpu", "--slice-disk",
    "--slice-memory", "--spec", "--wall-timeout", "--work-dir",
})
_MULTI_VALUE_FLAGS = frozenset({"--hit-exit-codes", "--identity"})


def _scan_argv(argv: Sequence[str]) -> tuple[bool, str | None]:
    """Whether a broken line asked for JSON, and the command it names.

    Only the spellings a caller writes count -- ``--json``, ``--format json``
    and ``--format=json`` -- and the scan stops at ``--`` or at the first
    bare word behind the command, because everything from there is the
    workload's own argv. An abbreviation argparse would accept (``--jso``)
    still works on a line that parses; it just doesn't earn a JSON document
    for a line that doesn't. A repeated ``--format`` keeps argparse's last
    value, so the scan does too, while an outright ``--json`` beside it has
    already asked. The command is the first bare word, so
    ``--json nonsense run`` doesn't blame ``run`` for a line whose command
    was ``nonsense``.
    """
    words = list(argv)
    wanted = False
    chosen: str | None = None
    command: str | None = None
    seen_command = False
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--":
            break
        if word == "--json":
            wanted = True
        elif word.startswith("--format="):
            chosen = word.removeprefix("--format=")
        elif word in _VALUE_FLAGS:
            if word == "--format" and index + 1 < len(words):
                chosen = words[index + 1]
            index += 1
        elif word in _MULTI_VALUE_FLAGS:
            while index + 1 < len(words) and not words[index + 1].startswith("-"):
                index += 1
        elif not word.startswith("-"):
            if seen_command:
                break
            seen_command = True
            command = word if word in _COMMANDS else None
        index += 1
    return wanted or chosen == "json", command


def _error_document(command: str | None, message: str, exit_code: int) -> None:
    print(json.dumps(
        {"schema": "parallel-experiment-runner-error/v1", "command": command,
         "error": message, "exit_code": exit_code},
        indent=1, sort_keys=True))


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    json_argv: Sequence[str] = ()

    def error(self, message: str) -> None:  # type: ignore[override]
        wanted, command = _scan_argv(self.json_argv)
        if wanted:
            _error_document(command, message, 2)
        super().error(message)


def _json_wanted(ns: argparse.Namespace) -> bool:
    return bool(getattr(ns, "json_global", False) or getattr(ns, "json", False)
                or getattr(ns, "format", None) == "json")


def _refusal(ns: argparse.Namespace, message: str, exit_code: int) -> int:
    """Refuse in the form the line asked for: words on stderr either way."""
    if _json_wanted(ns):
        _error_document(getattr(ns, "subcommand", None), message, exit_code)
    print(f"{PROG}: {message}", file=sys.stderr)
    return exit_code


def _load_userguide() -> str:
    """The embedded user guide (a real package resource, present in the wheel)."""
    return (files("parallel_experiment_runner") / "USER_GUIDE.md").read_text(encoding="utf-8")


def parse_seeds(spec: str) -> tuple[int, ...]:
    """Parse a seed spec: comma-separated ints and/or inclusive ``lo-hi`` ranges.

    ``"0-4,10,20-22"`` -> ``(0,1,2,3,4,10,20,21,22)``. Order is preserved and duplicates kept
    (a caller may deliberately repeat a seed). Raises ``ValueError`` on malformed input.
    """
    out: list[int] = []
    for part in spec.split(","):
        token = part.strip()
        if not token:
            continue
        if "-" in token.lstrip("-"):
            # a range lo-hi (allow negative lo via the lstrip guard above)
            lo_s, _, hi_s = token.partition("-") if not token.startswith("-") else _split_neg(token)
            lo, hi = int(lo_s), int(hi_s)
            if hi < lo:
                raise ValueError(f"seed range {token!r} has hi < lo")
            out.extend(range(lo, hi + 1))
        else:
            out.append(int(token))
    if not out:
        raise ValueError(f"no seeds parsed from {spec!r}")
    return tuple(out)


def _split_neg(token: str) -> tuple[str, str, str]:
    """Split a range whose low bound is negative, e.g. ``-3-5`` -> (-3, 5)."""
    rest = token[1:]
    lo_rest, _, hi = rest.partition("-")
    return (f"-{lo_rest}", "-", hi)


def _size(flag: str, value: str | None) -> int | None:
    """One size flag, refused by name when it doesn't parse.

    ``dagrun.parse_size`` answers None for a bad size, and None is also how
    an omitted cap reads, so ``--memory bogus`` used to run every worker
    with no memory cap at all and say nothing. A typo in a cap is the one
    mistake this tool can't afford to guess at.
    """
    from dagrun import parse_size

    if value is None:
        return None
    parsed = parse_size(value)
    if parsed is None:
        raise ValueError(f"{flag} {value!r} isn't a size (try 4G, 512M or a byte count)")
    return int(parsed)


def _check_hit_regex(pattern: str | None) -> str | None:
    """Compile the hit regex now, not after a round of workers has run."""
    if pattern is None:
        return None
    try:
        re.compile(pattern)
    except re.error as exc:
        raise ValueError(f"hit regex {pattern!r} doesn't compile: {exc}") from exc
    return pattern


def _parse_kv(pairs: Sequence[str]) -> dict[str, str]:
    out: dict[str, str] = {}
    for pair in pairs:
        key, sep, value = pair.partition("=")
        if not sep:
            raise ValueError(f"identity field {pair!r} must be key=value")
        out[key.strip()] = value.strip()
    return out


def _spec_from_args(ns: argparse.Namespace) -> "object":
    """Build an ExperimentSpec from a spec file (JSON/YAML) or inline flags."""
    from parallel_experiment_runner.model import ExperimentSpec, HitCondition, WorkerLimits

    # argparse REMAINDER keeps a leading "--" as the first token; drop it so it is not argv[0].
    command = list(ns.command)
    if command and command[0] == "--":
        command = command[1:]
    if isinstance(ns.spec, str):
        if not ns.spec:
            raise ValueError("--spec '' names no file; give a spec path or leave the flag out")
        if command:
            # The spec overrides inline flags, which its help says, but a
            # workload on the line is a second experiment rather than a
            # flag. Running the file's command while dropping that one
            # would sweep something nobody asked for.
            raise ValueError(
                "--spec and a workload after `--` contradict each other; "
                "the spec file already names the command"
            )
        return _spec_from_file(Path(ns.spec))
    if not command:
        raise ValueError("provide a command after `--` (or a --spec file)")
    ns.command = command
    memory = _size("--memory", ns.memory)
    disk = _size("--disk", ns.disk)
    limits = WorkerLimits(
        cpu_cores=int(ns.cpu_cores),
        memory_bytes=memory,
        cpu_timeout_s=int(ns.cpu_timeout) if ns.cpu_timeout is not None else None,
        pids_max=int(ns.pids) if ns.pids is not None else None,
        wall_timeout_s=int(ns.wall_timeout) if ns.wall_timeout is not None else None,
        disk_bytes=disk,
    )
    exit_codes = tuple(int(x) for x in ns.hit_exit_codes)
    if ns.hit_regex or exit_codes:
        hit = HitCondition(regex=_check_hit_regex(ns.hit_regex), hit_exit_codes=exit_codes)
    else:
        hit = HitCondition(hit_exit_codes=(0,))
    identity = _parse_kv(ns.identity)
    return ExperimentSpec(
        name=ns.name,
        command=tuple(ns.command),
        worker_limits=limits,
        hit=hit,
        identity=identity,
        profile_key=ns.profile_key or None,
        detached_resource_report=ns.detached_resource_report,
        detached_unit_prefix=ns.detached_unit_prefix,
    )


def _spec_from_file(path: Path) -> "object":
    """Load an ExperimentSpec from a JSON or YAML file (YAML imported lazily)."""
    from parallel_experiment_runner.model import ExperimentSpec, HitCondition, WorkerLimits

    text = path.read_text(encoding="utf-8")
    if path.suffix in (".yaml", ".yml"):
        try:
            import yaml
        except ModuleNotFoundError as exc:
            raise ValueError(
                f"reading {path} needs PyYAML (pip install pyyaml), or use a .json spec"
            ) from exc
        try:
            data = yaml.safe_load(text)
        except yaml.YAMLError as exc:
            # YAMLError is neither ValueError nor OSError, so a malformed
            # file would otherwise reach a --json caller as a traceback
            # with no document, where a malformed JSON file refuses.
            raise ValueError(f"{path}: isn't valid YAML: {exc}") from exc
    else:
        data = json.loads(text)
    if not isinstance(data, Mapping):
        raise ValueError(f"{path}: top level must be a mapping")

    raw_limits = data.get("worker_limits")
    if raw_limits is None:
        raw_limits = {}
    if not isinstance(raw_limits, Mapping):
        raise ValueError(f"{path}: 'worker_limits' must be a mapping, got {raw_limits!r}")
    unknown = sorted(str(key) for key in raw_limits if key not in _LIMIT_FIELDS)
    if unknown:
        # The envelope is a closed set, and an ignored key is an uncapped
        # sweep spelled plausibly: "memory": "4G" or a typo'd field name
        # used to run with no cap at all.
        raise ValueError(
            f"{path}: 'worker_limits' has unknown field(s) {', '.join(unknown)} "
            f"(known: {', '.join(_LIMIT_FIELDS)})"
        )
    cpu_cores = _spec_int(path, "cpu_cores", raw_limits.get("cpu_cores"))
    limits = WorkerLimits(
        cpu_cores=1 if cpu_cores is None else cpu_cores,
        memory_bytes=_spec_int(path, "memory_bytes", raw_limits.get("memory_bytes")),
        cpu_timeout_s=_spec_int(path, "cpu_timeout_s", raw_limits.get("cpu_timeout_s")),
        pids_max=_spec_int(path, "pids_max", raw_limits.get("pids_max")),
        # Omit or null -> derive the wall backstop at ~3x the CPU budget (see WorkerLimits).
        wall_timeout_s=_spec_int(path, "wall_timeout_s", raw_limits.get("wall_timeout_s")),
        disk_bytes=_spec_int(path, "disk_bytes", raw_limits.get("disk_bytes")),
    )
    hd = data.get("hit", {})
    hd = hd if isinstance(hd, Mapping) else {}
    codes = tuple(int(x) for x in hd.get("hit_exit_codes", ()) or ())
    regex = hd.get("regex")
    hit = (
        HitCondition(
            regex=_check_hit_regex(regex if isinstance(regex, str) else None),
            hit_exit_codes=codes,
        )
        if (regex or codes)
        else HitCondition(hit_exit_codes=(0,))
    )
    identity = data.get("identity", {})
    identity = {str(k): str(v) for k, v in identity.items()} if isinstance(identity, Mapping) else {}
    env = data.get("env", {})
    env = {str(k): str(v) for k, v in env.items()} if isinstance(env, Mapping) else {}
    command = data.get("command", ())
    if not isinstance(command, Sequence) or isinstance(command, str):
        raise ValueError(f"{path}: 'command' must be a list of argv strings")
    return ExperimentSpec(
        name=str(data.get("name", path.stem)),
        command=tuple(str(x) for x in command),
        worker_limits=limits,
        hit=hit,
        identity=identity,
        profile_key=(str(data["profile_key"]) if data.get("profile_key") else None),
        env=env,
        detached_resource_report=(
            str(data["detached_resource_report"])
            if data.get("detached_resource_report")
            else None
        ),
        detached_unit_prefix=(
            str(data["detached_unit_prefix"])
            if data.get("detached_unit_prefix")
            else None
        ),
    )


#: The whole per-worker envelope a spec file may spell. It has to stay in
#: step with ``WorkerLimits``, and a spec is refused for anything outside it.
_LIMIT_FIELDS = (
    "cpu_cores", "memory_bytes", "cpu_timeout_s",
    "pids_max", "wall_timeout_s", "disk_bytes",
)


def _spec_int(path: Path, field: str, value: object) -> int | None:
    """One spec-file limit, refused by field name when it isn't an integer.

    This is ``_size``'s refusal reached by the other door. The old reader
    answered None for anything that wasn't a number, and None is also how
    an omitted cap reads, so copying ``"4G"`` across from ``--memory`` -- or
    merely quoting a number in JSON -- swept with no memory cap, no CPU
    budget and no PID cap, and said nothing. Booleans went the other way,
    since ``true`` became a one-byte cap, and ``4.9`` truncated to four.

    Omitted and null stay unset, integers pass, and an integral float such
    as ``4e9`` still passes, because the old reader accepted it and it names
    exactly one integer. A spec carries plain numbers, so the flag's size
    spellings don't belong in it.
    """
    if value is None:
        return None
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    if isinstance(value, float) and value.is_integer():
        return int(value)
    raise ValueError(
        f"{path}: worker_limits.{field} {value!r} isn't an integer "
        "(a spec carries plain numbers, so a byte count rather than '4G'; "
        "omit it or use null to leave it unset)"
    )


def _default_slice(work_dir: Path, ns: argparse.Namespace) -> "object":
    """Build the ResourceSlice for this lane: explicit --slice-* flags, else the whole machine."""
    from dagrun import mem_available_bytes

    from parallel_experiment_runner.model import ResourceSlice

    cpu = int(ns.slice_cpu) if ns.slice_cpu is not None else (os.cpu_count() or 1)
    # A lane size that doesn't parse used to read as zero, which is at least
    # safe, and a reserve that doesn't parse also read as zero, which isn't:
    # it's the memory somebody asked to keep outside the lane.
    mem = (_size("--slice-memory", ns.slice_memory) or 0) if ns.slice_memory is not None else (
        mem_available_bytes() or 0
    )
    if ns.slice_disk is not None:
        disk = _size("--slice-disk", ns.slice_disk) or 0
    else:
        try:
            st = os.statvfs(str(work_dir))
            disk = st.f_bavail * st.f_frsize
        except OSError:
            disk = 0
    reserve = _size("--memory-reserve", ns.memory_reserve) or 0
    return ResourceSlice(
        revision=0,
        cpu_cores=cpu,
        memory_bytes=mem,
        disk_bytes=disk,
        lane=ns.lane,
        memory_reserve_bytes=reserve or 0,
    )


def _check_detached_reports(spec: ExperimentSpec, seeds: Sequence[int]) -> None:
    """Refuse a detached report path the sweep couldn't launch with.

    ``execute_round`` checks the same two things and keeps checking them,
    because programmatic callers reach it directly and a report can still
    appear between here and a later round. Leaving it only there meant a
    deliberate refusal arrived after boxing, with the progress already
    printed and nothing catching its ``ValueError``, so a ``--json`` caller
    got a traceback and an empty stdout. Checking every seed rather than a
    round also catches a repeated seed whose duplicate would otherwise
    only meet its own report in a later round. The words are the execution
    boundary's, so a caller sees one refusal rather than two spellings.
    """
    paths = [
        Path(path).resolve()
        for seed in seeds
        if (path := spec.resource_report_path(seed)) is not None
    ]
    if len(set(paths)) != len(paths):
        raise ValueError("detached resource report paths must be unique per seed")
    preexisting = [path for path in paths if path.exists()]
    if preexisting:
        raise ValueError(
            "detached resource report paths must not exist before launch: "
            + ", ".join(str(path) for path in preexisting)
        )


def _prepared(
    ns: argparse.Namespace,
) -> tuple[object, tuple[int, ...], Path, object, int]:
    """Everything a line can get wrong, judged before anything is boxed.

    A sweep used to establish containment first and read its spec inside the
    scope, so a bad spec on a host without a scope answered exit 3 about
    containment rather than exit 2 about the line, and a lane the model
    refuses reached whoever called it as a traceback. Reading a spec file
    and sizing a lane run no workload, so none of this needs the box.
    """
    from typing import cast

    spec = _spec_from_args(ns)
    seeds = parse_seeds(ns.seeds)
    if getattr(ns, "subcommand", None) == "run":
        # A plan stays dry: it answers what a round would look like, and a
        # report left over from an earlier sweep doesn't change that.
        _check_detached_reports(cast(ExperimentSpec, spec), seeds)
    ceiling = int(ns.max_concurrency)
    if ceiling < 1:
        raise ValueError(f"--max-concurrency must be at least 1, got {ceiling}")
    work_dir = Path(ns.work_dir).resolve()
    return spec, seeds, work_dir, _default_slice(work_dir, ns), ceiling


def _cmd_run(ns: argparse.Namespace) -> int:
    from typing import cast

    from parallel_experiment_runner.execute import _resolve_cgroup_manager, run_sweep
    from parallel_experiment_runner.model import ExperimentSpec, ResourceSlice
    from parallel_experiment_runner.profile import ProfileStore

    try:
        spec, seeds, work_dir, slice_, ceiling = _prepared(ns)
    except (ValueError, OSError) as exc:
        return _refusal(ns, str(exc), 2)

    log_dir = Path(ns.log_dir).resolve() if ns.log_dir else work_dir / "ignored" / "logs"
    store_path = Path(ns.profile_store).resolve() if ns.profile_store else (
        work_dir / "ignored" / "parallel-experiment-profile.json"
    )

    def emit(line: str) -> None:
        """Print one prefixed progress line immediately."""
        print(f"[{PROG}] {line}", flush=True)

    # Under --json, stdout belongs to the sweep document, and a contained
    # sweep talks on stdout in three places this tool doesn't own: the
    # re-exec in dagrun's cgroup bring-up, the scheduler's status lines and
    # its leftover reaper. Pointing Python's stdout at stderr for the boxing
    # and the sweep covers all of them without reaching into dagrun, and it
    # survives the re-exec, because the inner process parses the same line
    # and makes the same choice before it prints anything. A file-descriptor
    # redirect couldn't: the exec would inherit it and lose the real stdout
    # the document needs. Workers already redirect their own streams to
    # their logs, and dagrun pipes its steps, so nothing here is a child's
    # output. Text mode keeps every line where it was.
    quiet_stdout = (
        contextlib.redirect_stdout(sys.stderr) if _json_wanted(ns) else contextlib.nullcontext()
    )
    with quiet_stdout:
        # Boxing may re-exec into a systemd scope and never return.
        manager, code, error = _resolve_cgroup_manager(bool(ns.allow_cgroup_failure))
        if code == 0:
            # Fork-bomb containment (the PID axis) is applied uniformly to
            # every child cgroup at runtime, so it is set on the manager
            # here rather than serialized per-step in the DAG.
            if manager is not None:
                manager.set_worker_pids_max(
                    cast(ExperimentSpec, spec).worker_limits.pids_max
                )
            sweep = run_sweep(
                cast(ExperimentSpec, spec),
                seeds,
                cgroups=manager,
                work_dir=work_dir,
                log_dir=log_dir,
                profile_store=ProfileStore(store_path),
                slice_provider=lambda: cast(ResourceSlice, slice_),
                ceiling=ceiling,
                emit=emit,
            )
    if code != 0:
        return _refusal(ns, error or "resource containment could not be established", code)
    if _json_wanted(ns):
        # The sweep keeps its exact keys, wrapper and schema included as an
        # absence: --format json already spelled this document, and a
        # cleanup shouldn't move a shape scripts read. A sweep with
        # breaches stays the sweep at exit 1, because the outcomes are what
        # the caller ran it for.
        print(_sweep_json(sweep))
    # Exit nonzero if any seed hit an infrastructure breach (a kill), so a wrapper notices.
    return 1 if sweep.breaches else 0


def _sweep_json(sweep: "object") -> str:
    from parallel_experiment_runner.execute import SweepResult

    s = sweep if isinstance(sweep, SweepResult) else None
    if s is None:
        return "{}"
    payload = {
        "spec": s.spec_name,
        "profile_key": s.profile_key,
        "ephemeral": s.ephemeral,
        "estimate": {
            "wall_s": s.up_front.wall_s,
            "cpu_s": s.up_front.cpu_s,
            "peak_mem_bytes": s.up_front.peak_mem_bytes,
            "peak_tasks": s.up_front.peak_tasks,
            "samples": s.up_front.samples,
            "source": s.up_front.source,
        },
        "total_wall_s": s.total_wall_s,
        "total_cpu_s": s.total_cpu_s,
        "throughput_seeds_per_s": s.throughput_seeds_per_s,
        "hits": list(s.hits),
        "rounds": [
            {
                "width": r.width,
                "wall_s": r.wall_s,
                "cpu_s": r.cpu_s,
                "limiting_dimension": r.limiting_dimension,
                "reaped_leftovers": r.reaped_leftovers,
                "outcomes": [
                    {
                        "seed": o.seed,
                        "status": o.status,
                        "returncode": o.returncode,
                        "wall_s": o.wall_s,
                        "cpu_s": o.cpu_s,
                        "peak_bytes": o.peak_bytes,
                        "tasks_peak": o.tasks_peak,
                        "breach": o.breach,
                        "log_path": o.log_path,
                        "resource_report_error": o.resource_report_error,
                    }
                    for o in r.outcomes
                ],
            }
            for r in s.rounds
        ],
    }
    return json.dumps(payload, indent=2, sort_keys=True)


def _cmd_plan_round(ns: argparse.Namespace) -> int:
    """Resolve ONE round's enforced width and print the lowered DAG — dry, no boxing, for
    inspection and tests. Uses the DECLARED per-worker caps as the per-instance footprint."""
    from dagrun import to_ascii

    from parallel_experiment_runner.calibrate import (
        PerInstance,
        live_capacity,
        resolve_width,
    )
    from parallel_experiment_runner.model import CostEstimate
    from parallel_experiment_runner.planner import RoundPlan, generate_round_dag
    from parallel_experiment_runner.profile import profile_identity

    try:
        spec, seeds, work_dir, slice_, ceiling = _prepared(ns)
    except (ValueError, OSError) as exc:
        return _refusal(ns, str(exc), 2)

    from typing import cast

    from parallel_experiment_runner.model import ExperimentSpec, ResourceSlice

    spec_t = cast(ExperimentSpec, spec)
    live = live_capacity(work_dir)
    limits = spec_t.worker_limits
    per_inst = PerInstance(
        cpu_cores=limits.cpu_cores, memory_bytes=limits.memory_bytes, disk_bytes=limits.disk_bytes
    )
    fit = resolve_width(cast(ResourceSlice, slice_), live, per_inst, ceiling)
    width = max(1, fit.width) if fit.width >= 1 else 0
    identity = profile_identity(spec_t)
    first_batch = tuple(seeds[:width]) if width else ()
    dag = None
    if width:
        dag = generate_round_dag(RoundPlan(
            spec=spec_t,
            seeds=first_batch,
            width=width,
            slice_revision=0,
            limiting_dimension=fit.limiting_dimension,
            log_dir=work_dir / "ignored" / "logs",
            per_worker_estimate=CostEstimate.unset(),
        ))
    if _json_wanted(ns):
        # The document names the steps the text drawing names and no more.
        # dagrun's canonical graph would also carry each worker's command
        # and environment, which the drawing never showed, and a format
        # flag shouldn't widen what a plan gives away. A box too small for
        # one worker is the answer the caller asked for, so it stays a
        # plan at exit 0 rather than becoming an error.
        print(json.dumps({
            "schema": "parallel-experiment-runner-plan-round/v1",
            "profile_key": identity.key,
            "ephemeral": identity.ephemeral,
            "resolved_width": fit.width,
            "limiting_dimension": fit.limiting_dimension,
            "cpu_slots": fit.cpu_slots,
            "mem_slots": fit.mem_slots,
            "disk_slots": fit.disk_slots,
            "ceiling": fit.ceiling,
            "first_round": None if dag is None else {
                "seeds": list(first_batch),
                "width": width,
                "steps": [step.tag for step in dag.steps],
            },
        }, indent=1, sort_keys=True))
        return 0
    print(f"profile key: {identity.key}{' (ephemeral)' if identity.ephemeral else ''}")
    print(
        f"resolved width: {fit.width} (limiting={fit.limiting_dimension}; "
        f"cpu_slots={fit.cpu_slots}, mem_slots={fit.mem_slots}, disk_slots={fit.disk_slots}, "
        f"ceiling={fit.ceiling})"
    )
    if dag is None:
        print("box too small for even one worker under the current lane/live capacity.")
        return 0
    print(f"first round: {len(first_batch)} seed(s) at width {width}")
    print(to_ascii(dag))
    return 0


class _VersionAction(argparse.Action):
    """Print --version verbatim, then exit.

    argparse's own version action reflows the text through the help
    formatter, which under the default formatter collapses the
    canonical "<tool> <version>\ncommit <sha>" stamp onto one line
    (or wraps it mid-stamp), diverging from the Rust edition.
    """

    def __init__(self, option_strings: list[str], version: str,
                 dest: str = argparse.SUPPRESS) -> None:
        super().__init__(option_strings=option_strings, dest=dest,
                         default=argparse.SUPPRESS, nargs=0,
                         help="show program's version number and exit")
        self.version = version

    def __call__(self, parser: argparse.ArgumentParser,
                 namespace: argparse.Namespace, values: object,
                 option_string: str | None = None) -> None:
        print(self.version)
        parser.exit()


def build_parser(argv: Sequence[str] | None = None) -> argparse.ArgumentParser:
    """Build the complete command-line parser."""
    parser = _Parser(
        prog=PROG,
        description=(
            "Run N concurrent seed-sweep workers under dagrun's cgroup RESOURCE "
            "CONTAINMENT (CPU-time / memory / PID / wall caps). Concurrency is a "
            "declared number sized from measured idle headroom, and plan-round "
            "shows one round's width without running anything. There is no "
            "project to discover: --spec always spells the file out, and "
            "--work-dir (default: the current directory) says where logs and "
            "samples live."
        ),
        epilog=(
            "Exit status: 0 = the plan or a clean sweep (a box too small for one "
            "worker included), 1 = a sweep in which a worker breached a cap, "
            "2 = a line or spec the runner refuses, 3 = containment required "
            "but unavailable.\n\n"
            "Examples:\n"
            f"  {PROG} quickstart\n"
            f"  {PROG} plan-round --seeds 0-99 --cpu-cores 2 --memory 8G "
            "-- ./workload {seed}\n"
            f"  {PROG} run --json --spec sweep.json\n"
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--version", action=_VersionAction, dest=argparse.SUPPRESS, version=f"{PROG} {__version__}\ncommit {_build_commit('EXPERIMENT_RUNNER_SOURCE_COMMIT')}")
    parser.add_argument(
        "--json", action="store_true", dest="json_global",
        help="print the report as JSON on stdout and nothing else, progress "
        "included on stderr; a refusal prints a "
        "parallel-experiment-runner-error/v1 document there too, with the "
        "words on stderr (also spelled after the command)",
    )
    # The guide is a command. The flag stays as a hidden alias for a release
    # cycle, because scripts may still spell it.
    parser.add_argument("--userguide", action="store_true", help=argparse.SUPPRESS)
    sub = parser.add_subparsers(dest="subcommand", metavar="<command>", parser_class=_Parser)
    if argv is not None:
        parser.json_argv = argv

    for name, help_text, description in (
        (
            "run",
            "run a seed sweep under cgroup resource containment",
            "Run a seed sweep under cgroup resource containment. The line is "
            "judged before anything is boxed, so a bad cap or spec refuses at "
            "exit 2 rather than running uncapped or answering about "
            "containment. Exit 1 means a worker breached a cap and the sweep "
            "is still the report; exit 3 means containment was required and "
            "unavailable. Everything after -- is the workload's own argv, "
            "--json included.",
        ),
        (
            "plan-round",
            "resolve + print one round's width and DAG (dry, no containment)",
            "Resolve one round's width and print its steps, dry and without "
            "containment. This is the run's dry run, and it needs no separate "
            "flag: it uses the declared per-worker caps, so it can't promise "
            "the widths a calibration ramp will measure. A box too small for "
            "one worker exits 0, since that is the answer; a line the runner "
            "refuses exits 2.",
        ),
    ):
        sp = sub.add_parser(name, help=help_text, description=description)
        if argv is not None and isinstance(sp, _Parser):
            sp.json_argv = argv
        sp.add_argument("--name", default="sweep", help="experiment name (default: sweep)")
        sp.add_argument("--spec", default=None, help="JSON/YAML spec file, which names the command too (it overrides "
            "inline flags, and a workload after -- beside it refuses)")
        sp.add_argument("--seeds", default="0-9", help="seed spec, e.g. '0-99,200,300-305' (default: 0-9)")
        sp.add_argument("--cpu-cores", type=int, default=1, help="per-worker CPU cores (cpu.max; default: 1)")
        sp.add_argument("--memory", default=None, help="per-worker memory cap, e.g. 4G (memory.max). Omit = no cap; "
            "a size that doesn't parse refuses rather than uncapping")
        sp.add_argument(
            "--cpu-timeout",
            type=int,
            default=None,
            help="per-worker CPU-SECOND budget (user+sys). Omit = UNSET (never wall-derived)",
        )
        sp.add_argument(
            "--pids",
            "--max-pids",
            type=int,
            default=None,
            dest="pids",
            help="per-worker PID cap (pids.max) — the fork-bomb guard. Omit = no cap",
        )
        sp.add_argument(
            "--wall-timeout",
            type=int,
            default=None,
            help=(
                "per-worker wall backstop seconds (defence-in-depth). Omit = DERIVE: ~3x the "
                f"--cpu-timeout budget when set, else {DEFAULT_WALL_TIMEOUT_S}"
            ),
        )
        sp.add_argument("--disk", default=None, help="per-worker disk reserve, e.g. 8G")
        sp.add_argument(
            "--hit-regex", default=None, help="regex over a worker's log that marks a HIT"
        )
        sp.add_argument(
            "--hit-exit-codes",
            type=int,
            nargs="*",
            default=(),
            metavar="CODE",
            help="exit codes that mark a HIT (default: 0 when no regex/codes given)",
        )
        sp.add_argument(
            "--identity",
            nargs="*",
            default=(),
            metavar="K=V",
            help="apples-to-apples identity fields hashed into the profile key",
        )
        sp.add_argument("--profile-key", default=None, help="manual profile key label")
        sp.add_argument(
            "--max-concurrency",
            type=int,
            default=64,
            help=(
                "requested ceiling on concurrent workers (default 64; machine hard cap 316)"
            ),
        )
        sp.add_argument("--slice-cpu", type=int, default=None, help="lane CPU cores (default: all)")
        sp.add_argument("--slice-memory", default=None, help="lane memory, e.g. 64G (default: avail)")
        sp.add_argument(
            "--memory-reserve",
            default="0",
            help=(
                "memory kept outside the lane and subtracted from live MemAvailable every round "
                "(default: 0; e.g. 64G)"
            ),
        )
        sp.add_argument("--slice-disk", default=None, help="lane disk, e.g. 200G (default: free)")
        sp.add_argument("--lane", default="", help="lane label (informational)")
        sp.add_argument("--work-dir", default=".", help="base dir for logs + profile store (default: .)")
        sp.add_argument("--log-dir", default=None, help="per-worker log dir (default: <wd>/ignored/logs)")
        sp.add_argument("--profile-store", default=None, help="profile-store JSON path (default: "
            "<wd>/ignored/parallel-experiment-profile.json)")
        sp.add_argument(
            "--detached-resource-report",
            default=None,
            help=(
                "per-seed append-friendly key=value report for a child unit outside the worker "
                "cgroup; must contain {seed}"
            ),
        )
        sp.add_argument(
            "--detached-unit-prefix",
            default=None,
            help=(
                "required unit-name prefix for detached report accounting and cleanup; must be "
                "set with --detached-resource-report"
            ),
        )
        sp.add_argument(
            "--json", action="store_true",
            help="print the report as JSON on stdout and nothing else, "
            "progress included on stderr; a refusal prints a "
            "parallel-experiment-runner-error/v1 document",
        )
        sp.add_argument("--format", choices=["human", "json"], default=None,
                        help=argparse.SUPPRESS)
        if name == "run":
            sp.add_argument(
                "--allow-cgroup-failure",
                action="store_true",
                help="run UNCONTAINED if cgroup containment can't be established (NOT recommended)",
            )
        sp.add_argument(
            "command",
            nargs=argparse.REMAINDER,
            help="the workload argv after `--`, using {seed} where the seed goes",
        )

    for guide, help_text in (
        ("quickstart", "print a self-contained getting-started guide"),
        ("userguide", "print the full embedded user guide (the complete reference)"),
    ):
        guide_parser = sub.add_parser(guide, help=help_text, description=help_text)
        if argv is not None and isinstance(guide_parser, _Parser):
            guide_parser.json_argv = argv
    return parser


_QUICKSTART = f"""\
{PROG} — run N concurrent seed-sweep workers under dagrun's RESOURCE CONTAINMENT.

Why: unbounded parallel experiments once saturated the host to ~470 concurrent processes,
starving the very measurements they existed to produce. This is a resource box, not a
security sandbox — it defends against a BUG in our own code (leak memory, run forever, fork
bomb), NOT against an adversary, so it never reaches for seccomp or user-namespace isolation.
It makes concurrency a DECLARED, ENFORCED number and runs every worker under four cgroup
axes, each mapped to one failure mode, with a clean kill that NAMES what breached:

  * cpu    — "run forever": a CPU-SECOND budget (--cpu-timeout), the load-immune guard.
  * memory — "leak memory": an inner memory.max cap (--memory).
  * pids   — "fork bomb":   an inner pids.max cap (--pids). A fork bomb exhausts PIDs, which
             neither the cpu nor the memory cap can contain — this is a distinct axis.
  * wall   — defence-in-depth hang backstop only (--wall-timeout); derived at ~3x the CPU
             budget when left unset.

Example — sweep seeds 0..199, 1 core + 4G + a 120 CPU-second budget + a 512-PID cap per
worker, hunting a divergence in the log, capped at 32 concurrent workers:

  {PROG} run \\
    --name chaos-divergence --seeds 0-199 \\
    --cpu-cores 1 --memory 4G --cpu-timeout 120 --pids 512 \\
    --hit-regex 'DIVERGENCE|panic' --max-concurrency 32 \\
    --identity backend=ptrace image=demo5 \\
    -- ./workload --chaos --seed {{seed}}

Notes:
  * CPU-time is the real, load-immune guard; omit --cpu-timeout to leave it UNSET (honest).
    Never derive a CPU budget from wall time — on an N-core host it would be ~1/N too tight.
  * --wall-timeout is only a backstop; omit it to derive ~3x the CPU budget automatically.
  * The runner ramps width 1 -> 2 -> 4 -> …, measuring per-worker footprint before scaling.
  * Per-worker logs go to <work-dir>/ignored/logs/seed-<n>.log; the run prints only a summary.
  * `plan-round` shows the resolved width + DAG without running (and needs no cgroups).
  * `--json`, before or after either command, puts one document on stdout and nothing
    else there; progress and warnings go to stderr, and a refusal gets a document too.
    Everything after `--` is the workload's own argv, `--json` included.
  * A cap that doesn't parse refuses at exit 2 before anything is boxed. It never reads
    as an omitted cap, because an uncapped sweep is the failure this tool prevents.
  * Exit status: 0 clean (a box too small included), 1 a worker breached a cap,
    2 a refused line or spec, 3 containment required but unavailable.
"""


def main(argv: Sequence[str] | None = None) -> int:
    """Run the command-line interface and return its process exit code."""
    words = list(sys.argv[1:] if argv is None else argv)
    parser = build_parser(words)
    ns = parser.parse_args(words)
    name = ns.subcommand if isinstance(getattr(ns, "subcommand", None), str) else None

    if bool(getattr(ns, "userguide", False)) and name is not None:
        # The alias used to win over the command after it, so a sweep spelled
        # that way printed the guide and ran nothing.
        return _refusal(
            ns, "--userguide takes no command; run the guide or the command, not both", 2
        )
    if _json_wanted(ns) and name not in _JSON_COMMANDS:
        return _refusal(
            ns,
            "--json needs a command that answers a report "
            f"({', '.join(_JSON_COMMANDS)}); the guides are text",
            2,
        )
    if getattr(ns, "format", None) == "human" and (
        getattr(ns, "json_global", False) or getattr(ns, "json", False)
    ):
        return _refusal(ns, "--json and --format human contradict each other", 2)

    if bool(getattr(ns, "userguide", False)) or name == "userguide":
        sys.stdout.write(_load_userguide())
        return 0
    if name is None:
        parser.print_help()
        return 0
    if name == "quickstart":
        print(_QUICKSTART)
        return 0
    if name == "run":
        return _cmd_run(ns)
    if name == "plan-round":
        return _cmd_plan_round(ns)
    parser.print_help()
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
