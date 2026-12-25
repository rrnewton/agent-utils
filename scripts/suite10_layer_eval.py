#!/usr/bin/env python3
"""Clean-environment layer evals for #3402 suite10-typed-assignments.

The layers are a contract, so this eval proves them in order, on one store,
and it checks after each addition that the layer below still means what it
meant before:

- Layer 0, core alone: ``mb init`` plus create/list/close of human issues.
  Nothing named ``assignments`` may appear anywhere under the temp root,
  core output may not mention assignments at all, and the filesystem diff
  must stay inside the core store's own files.
- Layer 1, assignments: ``assignment init`` with no scratch root on that
  same store, which already holds human issues, then one dispatch with no
  disk fields through claim, the typed finish door, and close. The human
  issue files must stay byte-identical, and core ``list --json`` must mean
  exactly what it meant.
- Layer 1b, a writable set and nothing else: on that same store, still with
  no scratch root, one dispatch declares a writable set and a byte bound but
  no allocation and no build directory. A writable set alone needs no
  scratch root, so the walk runs the whole door on a root-less store:
  ``check-writable`` refuses an out-of-set path and accepts the in-set one,
  the typed finish passes the writable-set guard, and the close and a
  recycle follow. The recycle has nothing to remove, so the declared
  outputs and the out-of-set file must come through untouched. Nothing
  scratch-shaped may appear anywhere under the temp root, the layer-1 record
  must fold as it did, and the human issues must not move by a byte.
- Layer 2, disk: a second ``assignment init`` adds the scratch root the
  store lacked, because a team that adopted assignments first shouldn't
  have to rebuild anything to gain disk declarations later. The receipt
  names what it added, the original creation facts stay put, an identical
  re-init writes nothing, and a different scratch root refuses by name
  without touching the config. A third assignment then carries a writable
  set and a scratch allocation. ``check-writable`` must refuse an
  out-of-set path (that refusal is expected, not faked), accept the in-set
  path, and the assignment then finishes, closes, and recycles. The
  allocation must be gone, while the layer-1 and layer-1b records still
  fold to the same JSON, which is what "no store migration" means for a
  writable set, and the human issues still haven't moved by a byte.
- Rollback, exercised: the store is copied, ``assignments/`` is deleted in
  the copy, and core reads and writes pass there. That's prototype rollback
  for its authors. It isn't a supported downgrade path, and nothing here
  promises one.

Every ``mb`` call runs with an allowlisted environment: an empty HOME and
XDG tree under the temp root, a minimal PATH, and no tokens, proxies, or
inherited variables of any kind. Assignment actor variables are added only
for assignment commands, so core commands never need them even after the
upper layers arrive. This isn't a network sandbox, though: the eval invokes
only the local binary on a local store and hands it no credentials or
proxies, but it doesn't block syscalls.

One fact about the current CLI shapes the flow, and the eval says so rather
than working around it quietly. ``mb init`` ignores ``--mb-beads-dir`` and
always creates ``.minibeads/`` in the current directory, so init runs in the
work directory without the flag while every other command passes it. The
owner377 upgrade used to need a workaround too, because a second
``assignment init`` silently left a store's config alone. Re-init now merges
the config a store lacks and refuses contradictions by name, so this eval
takes the upgrade path for real instead of declaring everything up front.

``command_history.log`` changes on every command, reads included, so the
byte-identical assertions cover the issue and config files and never the
whole store. The agentctl core eval lives in scripts/agentctl_core_eval.py,
and this script doesn't claim anything about agentctl.

Usage:
    python3 scripts/suite10_layer_eval.py --mb /path/to/mb [--root DIR]

Exit 0 when every layer passes, 1 with the named layer and step on the
first failure. A default temp root is removed on success and kept, with its
path printed, on failure; ``--root`` always keeps the tree it names.
"""

from __future__ import annotations

import argparse
import json
import shlex
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

# Files the core tracker owns inside .minibeads/. Anything else appearing
# there during layer 0 is hidden state, whatever it's called.
CORE_STORE_FILES = frozenset({
    ".gitignore",
    "command_history.log",
    "config-minibeads.yaml",
    "config.yaml",
})
CORE_STORE_DIRS = ("comments/", "issues/")
COMMAND_TIMEOUT_SECONDS = 120


class EvalFailure(Exception):
    """One named layer/step didn't hold; the message carries both."""

    def __init__(self, layer: str, step: str, detail: str) -> None:
        super().__init__(f"{layer} step {step}: {detail}")
        self.layer = layer
        self.step = step
        self.detail = detail


def require(condition: bool, layer: str, step: str, detail: str) -> None:
    if not condition:
        raise EvalFailure(layer, step, detail)


def clean_environment(root: Path) -> dict[str, str]:
    """The whole environment a core command gets. Nothing is inherited.

    An allowlist rather than a denylist is the point: tokens, proxies, and
    variables nobody thought of can't leak in, because only these keys
    exist.
    """
    return {
        "HOME": str(root / "home"),
        "XDG_CONFIG_HOME": str(root / "xdg-config"),
        "XDG_CACHE_HOME": str(root / "xdg-cache"),
        "XDG_DATA_HOME": str(root / "xdg-data"),
        "XDG_STATE_HOME": str(root / "xdg-state"),
        "TMPDIR": str(root / "tmp"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
    }


def assignment_environment(base: Mapping[str, str], lane: str) -> dict[str, str]:
    """The clean environment plus one lane's actor identity.

    The digest is a made-up eval value, never a token or session id, and
    each lane gets its own so one-active-per-lane is real in the eval.
    """
    env = dict(base)
    env["MB_ASSIGNMENT_REGISTRY"] = "eval-registry"
    env["MB_ASSIGNMENT_LANE"] = lane
    env["MB_ASSIGNMENT_GENERATION_DIGEST"] = f"sha256:eval-{lane}"
    return env


def prepare_root(root: Path) -> None:
    for name in ("home", "xdg-config", "xdg-cache", "xdg-data", "xdg-state",
                 "tmp", "work"):
        (root / name).mkdir(parents=True, exist_ok=True)


def snapshot_files(root: Path) -> dict[str, bytes]:
    """Every file under root, by relative POSIX path, with its bytes."""
    files: dict[str, bytes] = {}
    if not root.exists():
        return files
    for path in sorted(root.rglob("*")):
        if path.is_file() and not path.is_symlink():
            files[path.relative_to(root).as_posix()] = path.read_bytes()
    return files


def read_text_or_none(path: Path) -> str | None:
    """A file's text, or None once it's gone.

    A check that a file survived has to treat a deletion as a failed check.
    Letting the read raise would turn the very failure it looks for into a
    crash with no layer or step in it.
    """
    try:
        return path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None


def is_core_store_path(relative_to_store: str) -> bool:
    return (relative_to_store in CORE_STORE_FILES
            or relative_to_store.startswith(CORE_STORE_DIRS))


def core_only_problems(files: Mapping[str, bytes]) -> list[str]:
    """Why a layer-0 filesystem snapshot isn't core alone, if it isn't.

    Keys are relative to the temp root. A file outside ``work/.minibeads/``
    means the empty HOME/XDG/tmp tree collected state, and an unlisted file
    inside the store means core grew something it didn't declare.
    """
    problems: list[str] = []
    prefix = "work/.minibeads/"
    for name in sorted(files):
        if not name.startswith(prefix):
            problems.append(f"state outside the store: {name}")
        elif not is_core_store_path(name[len(prefix):]):
            problems.append(f"not a core store file: {name}")
    if not any(name.startswith(prefix + "issues/") for name in files):
        problems.append("no human issue files were written at all")
    return problems


def core_state(store: Path) -> dict[str, bytes]:
    """The core store's meaning, as bytes: config plus human prose.

    ``command_history.log`` is excluded because every command appends to
    it, and ``assignments/`` because that's the layer being added. Any
    other new or changed file shows up here, which is exactly the point.
    """
    return {name: data for name, data in snapshot_files(store).items()
            if name != "command_history.log"
            and not name.startswith("assignments/")}


def describe_diff(before: Mapping[str, bytes],
                  after: Mapping[str, bytes]) -> str:
    parts: list[str] = []
    for name in sorted(set(after) - set(before)):
        parts.append(f"added {name}")
    for name in sorted(set(before) - set(after)):
        parts.append(f"removed {name}")
    for name in sorted(set(before) & set(after)):
        if before[name] != after[name]:
            parts.append(f"changed {name}")
    return "; ".join(parts) or "no file difference"


def mentions_assignments(text: str) -> bool:
    return "assignment" in text.lower()


def parse_json(text: str, layer: str, step: str) -> object:
    try:
        value: object = json.loads(text)
    except json.JSONDecodeError as exc:
        raise EvalFailure(layer, step,
                          f"expected JSON, got {text!r} ({exc})") from exc
    return value


def as_mapping(value: object, layer: str, step: str, what: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise EvalFailure(layer, step, f"{what} isn't a JSON object: {value!r}")
    result: dict[str, object] = {}
    for key, item in value.items():
        if not isinstance(key, str):
            raise EvalFailure(layer, step, f"{what} has a non-string key: {key!r}")
        result[key] = item
    return result


def field(mapping: Mapping[str, object], key: str, layer: str, step: str) -> object:
    if key not in mapping:
        raise EvalFailure(layer, step,
                          f"missing {key!r} in {sorted(mapping)}")
    return mapping[key]


def optional_guard_status(assignment: Mapping[str, object], name: str,
                          layer: str, step: str) -> str | None:
    """A finish guard's status, or None when the record carries no such guard.

    A guard the dispatch never declared may be absent or not-applicable, and
    the eval shouldn't pin which. A malformed finish record still fails.
    """
    finish = as_mapping(field(assignment, "finish", layer, step),
                        layer, step, "finish")
    guards = field(finish, "guards", layer, step)
    if not isinstance(guards, list):
        raise EvalFailure(layer, step, f"guards isn't a list: {guards!r}")
    for entry in guards:
        guard = as_mapping(entry, layer, step, "guard")
        if guard.get("name") == name:
            status = guard.get("status")
            if isinstance(status, str):
                return status
    return None


def guard_status(assignment: Mapping[str, object], name: str,
                 layer: str, step: str) -> str:
    status = optional_guard_status(assignment, name, layer, step)
    if status is None:
        raise EvalFailure(layer, step,
                          f"no {name!r} guard in the finish record")
    return status


# What a prototype allocation leaves behind: the directory it makes under a
# scratch root, and the marker that recycling later checks.
SCRATCH_DIR_NAMES = frozenset({"scratch", "allocations"})
ALLOCATION_MARKER = ".mb-assignment-allocation.json"


def scratch_artifacts(relative_paths: Sequence[str]) -> list[str]:
    """Paths that look like allocation state, from POSIX paths under the root.

    The root-less layers prove a negative, so the check has to be about
    shape and not about the one directory name the eval happens to configure
    later: any path component named like a scratch root, or any allocation
    marker, is something a store with no scratch root shouldn't have made.
    """
    found: list[str] = []
    for name in sorted(relative_paths):
        parts = name.split("/")
        if parts[-1] == ALLOCATION_MARKER or SCRATCH_DIR_NAMES & set(parts):
            found.append(name)
    return found


def scratch_upgrade_problems(before: Mapping[str, object],
                             receipt: Mapping[str, object],
                             after: Mapping[str, object],
                             scratch_root: Path) -> list[str]:
    """Why a scratch-root re-init wasn't a clean upgrade, if it wasn't.

    The store has to gain exactly the root it lacked. Its creation facts
    can't move in the process, because adding a layer isn't a chance to
    rebuild the layer below, and the receipt can't claim a merge the
    config on disk doesn't show.
    """
    problems: list[str] = []
    if "scratch_root" in before:
        problems.append("the layer-1 store already had a scratch root")
    if receipt.get("created") is not False:
        problems.append("the re-init claimed it created the store")
    expected = f"scratch root {scratch_root}"
    if receipt.get("added") != [expected]:
        problems.append(
            f"the receipt doesn't name exactly {expected!r}: "
            f"{receipt.get('added')!r}")
    if after.get("scratch_root") != str(scratch_root):
        problems.append(
            f"the config on disk holds {after.get('scratch_root')!r}, "
            f"not {str(scratch_root)!r}")
    for key in ("schema", "partition", "created_at", "created_op",
                "retention", "transition_table_hash", "lane_exemptions"):
        if after.get(key) != before.get(key):
            problems.append(f"adding disk config moved {key}")
    return problems


@dataclass
class LayerEval:
    mb: Path
    root: Path

    @property
    def work(self) -> Path:
        return self.root / "work"

    @property
    def store(self) -> Path:
        return self.work / ".minibeads"

    @property
    def scratch_root(self) -> Path:
        return self.root / "allocations"

    def run(self, layer: str, step: str, args: Sequence[str], *,
            env: Mapping[str, str], cwd: Path | None = None,
            store: Path | None = None, pass_store: bool = True,
            expect: int = 0) -> subprocess.CompletedProcess[str]:
        argv = [str(self.mb)]
        if pass_store:
            argv += ["--mb-beads-dir", str(store or self.store)]
        argv += list(args)
        try:
            proc = subprocess.run(
                argv, cwd=cwd or self.work, env=dict(env),
                capture_output=True, text=True, check=False,
                timeout=COMMAND_TIMEOUT_SECONDS)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise EvalFailure(layer, step,
                              f"{shlex.join(argv)} didn't run: {exc}") from exc
        if proc.returncode != expect:
            raise EvalFailure(
                layer, step,
                f"{shlex.join(argv)} exited {proc.returncode}, expected "
                f"{expect}\nstdout: {proc.stdout}\nstderr: {proc.stderr}")
        return proc

    def core(self, layer: str, step: str, *args: str,
             cwd: Path | None = None, store: Path | None = None,
             pass_store: bool = True) -> subprocess.CompletedProcess[str]:
        """One core command, which must never mention assignments."""
        proc = self.run(layer, step, args, env=clean_environment(self.root),
                        cwd=cwd, store=store, pass_store=pass_store)
        require(not mentions_assignments(proc.stdout + proc.stderr),
                layer, step,
                f"core output mentions assignments: "
                f"{(proc.stdout + proc.stderr)!r}")
        return proc

    def assignment(self, layer: str, step: str, *args: str,
                   lane: str = "eval-coord",
                   expect: int = 0) -> subprocess.CompletedProcess[str]:
        env = assignment_environment(clean_environment(self.root), lane)
        return self.run(layer, step, args, env=env, expect=expect)

    def core_list(self, layer: str, step: str, *, cwd: Path | None = None,
                  store: Path | None = None) -> object:
        proc = self.core(layer, step, "--json", "list", cwd=cwd, store=store)
        issues = parse_json(proc.stdout, layer, step)
        require(isinstance(issues, list), layer, step,
                f"core list isn't a JSON list: {issues!r}")
        return issues

    def show_assignment(self, layer: str, step: str,
                        assignment_id: str) -> dict[str, object]:
        proc = self.assignment(layer, step, "--json", "assignment", "show",
                               assignment_id, "--events")
        shown = as_mapping(parse_json(proc.stdout, layer, step),
                           layer, step, "assignment show")
        return as_mapping(field(shown, "assignment", layer, step),
                          layer, step, "assignment")

    def fold(self, layer: str, step: str, assignment_id: str) -> object:
        proc = self.assignment(layer, step, "--json", "assignment", "show",
                               assignment_id, "--events")
        return parse_json(proc.stdout, layer, step)

    def assignment_config(self, layer: str, step: str) -> dict[str, object]:
        path = self.store / "assignments/config.json"
        require(path.is_file(), layer, step, f"{path} wasn't created")
        return as_mapping(parse_json(path.read_text(encoding="utf-8"),
                                     layer, step),
                          layer, step, "assignment config")

    def require_core_unchanged(self, layer: str, step: str,
                               before_state: Mapping[str, bytes],
                               before_list: object) -> None:
        after_state = core_state(self.store)
        require(after_state == dict(before_state), layer, step,
                "human issues or core config moved: "
                + describe_diff(before_state, after_state))
        require(self.core_list(layer, step) == before_list, layer, step,
                "core list --json changed in meaning")

    def layer0_core(self) -> tuple[dict[str, bytes], object]:
        layer = "layer 0 (core alone)"
        # init ignores --mb-beads-dir, so it runs bare in the work directory.
        self.core(layer, "init", "init", "--prefix", "eval", pass_store=False)
        self.core(layer, "create-open", "create", "Human issue that stays",
                  "--id", "eval-1", "--description",
                  "Human prose, with ünicode. DONE: hand-typed prose "
                  "verifies nothing.")
        self.core(layer, "create-closed", "create", "Human issue that closes",
                  "--id", "eval-2")
        self.core(layer, "list-before-close", "list")
        self.core(layer, "close", "close", "eval-2", "--reason", "eval done")
        issues = self.core_list(layer, "list")
        self.core(layer, "show", "show", "eval-1")
        described = issues if isinstance(issues, list) else []
        require(len(described) == 2, layer, "list",
                f"expected two human issues, got {issues!r}")
        stray = [path for path in self.root.rglob("*")
                 if path.name == "assignments"]
        require(not stray, layer, "no-assignments-anywhere",
                f"assignments state exists before opt-in: {stray}")
        problems = core_only_problems(snapshot_files(self.root))
        require(not problems, layer, "filesystem-diff",
                "; ".join(problems))
        print(f"{layer}: PASS — init, two human issues, one closed; no "
              "assignments/ anywhere, no assignment word in core output, "
              "and the empty HOME/XDG/tmp tree collected nothing.")
        return core_state(self.store), issues

    def finish_and_close(self, layer: str, assignment_id: str, lane: str,
                         deliverable: str) -> str:
        """Record the deliverable, use the typed door, then close."""
        stem = assignment_id.removeprefix("eval-")
        self.assignment(layer, "deliverable", "assignment", "deliverable",
                        assignment_id, "--op", f"op-{stem}-deliverable", "--claim-generation", "1",
                        "--deliverable", deliverable, "--kind", "report",
                        "--description", f"{stem} output",
                        "--head", f"eval-{stem}-head-1", lane=lane)
        proc = self.assignment(
            layer, "typed-finish", "assignment", "report", assignment_id,
            "--kind", "finished", "--op", f"op-{stem}-finish", "--claim-generation", "1",
            "--deliverable", deliverable,
            "--handoff-ref", f"handoffs/{stem}.md",
            "--validation-ref", "suite10 layer eval",
            "--declared-outputs-collected",
            "--summary", f"{stem} done", lane=lane)
        done = [line for line in proc.stdout.splitlines()
                if line.startswith("DONE:")]
        require(len(done) == 1 and assignment_id in done[0],
                layer, "typed-finish",
                f"the door didn't generate one DONE: line: {proc.stdout!r}")
        self.assignment(layer, "close", "assignment", "close", assignment_id,
                        "--op", f"op-{stem}-close", "--reason", "eval verified")
        return done[0]

    def layer1_assignments(self, state: Mapping[str, bytes],
                           issues: object) -> object:
        layer = "layer 1 (core + assignments)"
        # No scratch root here. Assignments have to be complete on their
        # own, and layer 2 proves the disk config can arrive later.
        proc = self.assignment(layer, "init", "--json", "assignment",
                               "init", "--partition", "eval-partition",
                               "--op", "op-eval-init", "--coordinator-lane", "eval-registry/eval-coord")
        receipt = as_mapping(parse_json(proc.stdout, layer, "init"),
                             layer, "init", "init receipt")
        require(receipt.get("created") is True
                and receipt.get("added") == [], layer, "init",
                f"the first init didn't report a plain creation: {receipt!r}")
        config = self.assignment_config(layer, "init")
        require("scratch_root" not in config
                and not self.scratch_root.exists(), layer, "init",
                f"layer 1 already has disk config or allocations: {config!r}")
        self.assignment(layer, "dispatch", "assignment", "create",
                        "eval-plain", "--op", "op-plain-create",
                        "--task-ref", "eval-1", "--role", "worker",
                        "--summary", "plain assignment",
                        "--deliverable", "plain-out")
        claim = self.assignment(layer, "claim", "assignment", "claim",
                                "eval-plain", "--op", "op-plain-claim",
                                lane="eval-worker-1")
        require("generation=1" in claim.stdout, layer, "claim",
                f"claim didn't land at generation 1: {claim.stdout!r}")
        self.assignment(layer, "evidence", "assignment", "evidence",
                        "eval-plain", "--op", "op-plain-evidence", "--claim-generation", "1",
                        "--kind", "note", "--ref", "eval://plain",
                        "--text", "plain work happened", lane="eval-worker-1")
        done = self.finish_and_close(layer, "eval-plain", "eval-worker-1",
                                     "plain-out")
        shown = self.show_assignment(layer, "show", "eval-plain")
        facts = as_mapping(field(shown, "facts", layer, "show"),
                           layer, "show", "facts")
        require(field(shown, "state", layer, "show") == "closed",
                layer, "show", f"eval-plain isn't closed: {shown.get('state')!r}")
        require("writable_set" not in facts and "build_output" not in facts
                and facts.get("allocations") == [],
                layer, "no-disk-fields",
                f"a disk-free assignment grew disk fields: {facts!r}")
        require(guard_status(shown, "writable_set", layer, "show")
                == "not-applicable", layer, "show",
                "the writable-set guard should be not-applicable without "
                "a disk declaration")
        self.require_core_unchanged(layer, "core-unchanged", state, issues)
        print(f"{layer}: PASS — init with no scratch root on a store with "
              f"human issues, one disk-free dispatch claimed, finished "
              f"through the typed door ({done}), and closed; human issues "
              "byte-identical.")
        return self.fold(layer, "fold", "eval-plain")

    def layer1b_writable_only(self, state: Mapping[str, bytes],
                              issues: object, plain_fold: object) -> object:
        layer = "layer 1b (core + assignments + writable set, no scratch root)"
        # The same declaration layer 2 makes, minus every field that needs a
        # scratch root or a build tree, on the store that still lacks the
        # root. If a writable set secretly depended on the root, this is the
        # walk that would find out.
        config = self.assignment_config(layer, "precondition")
        require("scratch_root" not in config, layer, "precondition",
                f"layer 1b needs a store with no scratch root: {config!r}")
        out = self.work / "walk-out"
        out.mkdir()
        (out / "result.txt").write_text("result\n", encoding="utf-8")
        stray = self.work / "walk-stray.txt"
        stray.write_text("nope\n", encoding="utf-8")
        lane = "eval-worker-writable"
        self.assignment(layer, "dispatch", "assignment", "create",
                        "eval-writable", "--op", "op-writable-create",
                        "--task-ref", "eval-1", "--role", "worker",
                        "--summary", "writable-set-only assignment",
                        "--deliverable", "writable-out",
                        "--writable", "walk-out/", "--byte-bound", "1048576")
        dispatched = self.show_assignment(layer, "show-dispatched",
                                          "eval-writable")
        facts = as_mapping(field(dispatched, "facts", layer, "show-dispatched"),
                           layer, "show-dispatched", "facts")
        writable = as_mapping(field(facts, "writable_set", layer,
                                    "show-dispatched"),
                              layer, "show-dispatched", "writable_set")
        require(writable.get("prefixes") == ["walk-out/"]
                and writable.get("byte_bound") == 1048576
                and facts.get("allocations") == []
                and "build_output" not in facts,
                layer, "show-dispatched",
                f"the dispatch didn't record a writable set and nothing "
                f"else: {facts!r}")
        claim = self.assignment(layer, "claim", "assignment", "claim",
                                "eval-writable", "--op", "op-writable-claim",
                                lane=lane)
        require("generation=1" in claim.stdout, layer, "claim",
                f"claim didn't land at generation 1: {claim.stdout!r}")
        refused = self.assignment(
            layer, "check-writable-refusal", "assignment", "check-writable",
            "eval-writable", "--op", "op-writable-check-refused",
            "--claim-generation", "1", "--root", str(self.work),
            "walk-out/result.txt", "walk-stray.txt", lane=lane, expect=65)
        refusal = (refused.stdout + refused.stderr).strip()
        require("walk-stray.txt" in refusal and "outside" in refusal
                and "result.txt" not in refusal,
                layer, "check-writable-refusal",
                "the refusal should name the out-of-set path and only that "
                f"path: {refusal!r}")
        self.assignment(layer, "check-writable", "assignment",
                        "check-writable", "eval-writable",
                        "--op", "op-writable-check-good",
                        "--claim-generation", "1", "--root", str(self.work),
                        "walk-out/result.txt", lane=lane)
        self.assignment(layer, "harvest", "assignment", "evidence",
                        "eval-writable", "--op", "op-writable-harvest",
                        "--claim-generation", "1", "--kind", "harvest",
                        "--ref", "walk-out/result.txt",
                        "--text", "declared output collected", lane=lane)
        done = self.finish_and_close(layer, "eval-writable", lane,
                                     "writable-out")
        shown = self.show_assignment(layer, "show", "eval-writable")
        require(field(shown, "state", layer, "show") == "closed",
                layer, "show",
                f"eval-writable isn't closed: {shown.get('state')!r}")
        require(guard_status(shown, "writable_set", layer, "show") == "passed",
                layer, "show", "the writable-set finish guard didn't pass")
        build_guard = optional_guard_status(shown, "build_output", layer,
                                            "show")
        require(build_guard in (None, "not-applicable"), layer, "show",
                f"a dispatch with no build tree got a build-output guard "
                f"that says {build_guard!r}")
        plan_proc = self.assignment(layer, "recycle-plan", "--json",
                                    "assignment", "recycle-plan",
                                    "eval-writable")
        plan = as_mapping(parse_json(plan_proc.stdout, layer, "recycle-plan"),
                          layer, "recycle-plan", "recycle plan")
        # Not asserted: the plan's own "safe" verdict. An empty plan reads
        # false because nothing to remove isn't a green light to remove it,
        # and the eval only needs the plan to be empty and to stay that way.
        require(field(plan, "entries", layer, "recycle-plan") == []
                and plan.get("build_output", []) == [],
                layer, "recycle-plan",
                f"a writable-set-only plan should have nothing to remove: "
                f"{plan!r}")
        plan_hash = field(plan, "plan_hash", layer, "recycle-plan")
        require(isinstance(plan_hash, str) and bool(plan_hash), layer,
                "recycle-plan", f"the plan carries no hash: {plan!r}")
        self.assignment(layer, "recycle", "assignment", "recycle",
                        "eval-writable", "--op", "op-writable-recycle",
                        "--plan-hash", plan_hash if isinstance(plan_hash, str) else "")
        survivors = {"walk-out/result.txt": read_text_or_none(out / "result.txt"),
                     "walk-stray.txt": read_text_or_none(stray)}
        require(survivors == {"walk-out/result.txt": "result\n",
                              "walk-stray.txt": "nope\n"},
                layer, "recycle",
                "recycling a writable-set-only assignment touched the "
                f"declared output or the file outside the set: {survivors!r}")
        recycled = self.show_assignment(layer, "show-recycled",
                                        "eval-writable")
        require(field(recycled, "recycled_allocations", layer,
                      "show-recycled") == [], layer, "show-recycled",
                "the record names a recycled allocation that never existed")
        journal = json.dumps(self.fold(layer, "journal", "eval-writable"))
        require("walk-stray.txt" in journal, layer, "journal",
                "the refused writable check isn't in the journal")
        stray_state = scratch_artifacts(
            [path.relative_to(self.root).as_posix()
             for path in self.root.rglob("*")])
        require(not stray_state, layer, "no-scratch-anywhere",
                f"scratch state exists on a store with no scratch root: "
                f"{stray_state}")
        require(self.assignment_config(layer, "config-unchanged") == config,
                layer, "config-unchanged",
                "a writable-set-only walk rewrote the assignment config")
        require(self.fold(layer, "earlier-fold", "eval-plain") == plain_fold,
                layer, "earlier-fold",
                "the layer-1 record folds differently after a writable set")
        self.require_core_unchanged(layer, "core-unchanged", state, issues)
        print(f"{layer}: PASS — a writable set and a byte bound, with no "
              "allocation and no build tree, went through dispatch and "
              f"claim on a store with no scratch root; the writable set "
              f"refused walk-stray.txt (exit 65: {refusal}), accepted "
              f"walk-out/result.txt, finished ({done}) with the "
              "writable-set guard passed, and closed; a recycle with "
              f"plan safe={plan.get('safe')!r} and no entries left the "
              "declared output and the out-of-set file as they were; "
              "nothing scratch-shaped exists, the config is unchanged, and "
              "the layer-1 fold and human issues are unchanged.")
        return self.fold(layer, "fold", "eval-writable")

    def layer2_disk(self, state: Mapping[str, bytes], issues: object,
                    plain_fold: object, writable_fold: object) -> None:
        layer = "layer 2 (core + assignments + disk)"
        # The owner377 upgrade on the same store: disk config arrives after
        # assignments are already in use, so nothing gets rebuilt.
        before = self.assignment_config(layer, "reinit")
        proc = self.assignment(layer, "reinit", "--json", "assignment",
                               "init", "--partition", "eval-partition",
                               "--op", "op-eval-reinit",
                               "--scratch-root", str(self.scratch_root))
        receipt = as_mapping(parse_json(proc.stdout, layer, "reinit"),
                             layer, "reinit", "re-init receipt")
        after = self.assignment_config(layer, "reinit")
        problems = scratch_upgrade_problems(before, receipt, after,
                                            self.scratch_root)
        require(not problems, layer, "reinit", "; ".join(problems))
        config_path = self.store / "assignments/config.json"
        settled = config_path.read_bytes()
        again = self.assignment(layer, "reinit-identical", "--json",
                                "assignment", "init",
                                "--partition", "eval-partition",
                                "--scratch-root", str(self.scratch_root))
        repeat = as_mapping(parse_json(again.stdout, layer,
                                       "reinit-identical"),
                            layer, "reinit-identical", "re-init receipt")
        require(repeat.get("created") is False
                and repeat.get("added") == []
                and config_path.read_bytes() == settled,
                layer, "reinit-identical",
                f"an identical re-init changed something: {repeat!r}")
        other_root = self.root / "other-allocations"
        refused_reinit = self.assignment(
            layer, "reinit-contradiction", "assignment", "init",
            "--partition", "eval-partition",
            "--scratch-root", str(other_root), expect=1)
        require("scratch-root-conflict" in refused_reinit.stderr
                and str(self.scratch_root) in refused_reinit.stderr
                and str(other_root) in refused_reinit.stderr
                and config_path.read_bytes() == settled
                and not other_root.exists(),
                layer, "reinit-contradiction",
                "a different scratch root wasn't refused cleanly: "
                f"stdout {refused_reinit.stdout!r}, "
                f"stderr {refused_reinit.stderr!r}")
        (self.work / "out").mkdir()
        (self.work / "out/result.txt").write_text("result\n", encoding="utf-8")
        (self.work / "elsewhere.txt").write_text("nope\n", encoding="utf-8")
        self.assignment(layer, "dispatch", "assignment", "create",
                        "eval-disk", "--op", "op-disk-create",
                        "--task-ref", "eval-1", "--role", "worker",
                        "--summary", "disk assignment",
                        "--deliverable", "disk-out",
                        "--writable", "out/", "--byte-bound", "1048576",
                        "--build-dir", "target", "--build-byte-bound", "1048576",
                        "--allocation", "eval-scratch-1")
        allocation = self.scratch_root / "eval-scratch-1"
        require((allocation / ".mb-assignment-allocation.json").is_file(),
                layer, "allocation",
                f"the prototype didn't create its allocation at {allocation}")
        (allocation / "scratch.txt").write_text("scratch\n", encoding="utf-8")
        (self.work / "target").mkdir(exist_ok=True)
        (self.work / "target/build.bin").write_bytes(b"x" * 4096)
        self.assignment(layer, "claim", "assignment", "claim", "eval-disk",
                        "--op", "op-disk-claim", lane="eval-worker-2")
        refused = self.assignment(
            layer, "check-writable-refusal", "assignment", "check-writable",
            "eval-disk", "--op", "op-disk-check-refused", "--claim-generation", "1",
            "--root", str(self.work), "out/result.txt", "elsewhere.txt",
            lane="eval-worker-2", expect=65)
        refusal = (refused.stdout + refused.stderr).strip()
        require("elsewhere.txt" in refusal and "outside" in refusal, layer,
                "check-writable-refusal",
                f"the refusal doesn't name the out-of-set path: {refusal!r}")
        self.assignment(layer, "check-writable", "assignment",
                        "check-writable", "eval-disk",
                        "--op", "op-disk-check-good", "--claim-generation", "1",
                        "--root", str(self.work), "out/result.txt",
                        lane="eval-worker-2")
        self.assignment(layer, "harvest", "assignment", "evidence",
                        "eval-disk", "--op", "op-disk-harvest", "--claim-generation", "1",
                        "--kind", "harvest", "--ref", "out/result.txt",
                        "--text", "declared output collected",
                        lane="eval-worker-2")
        done = self.finish_and_close(layer, "eval-disk", "eval-worker-2",
                                     "disk-out")
        shown = self.show_assignment(layer, "show", "eval-disk")
        require(guard_status(shown, "writable_set", layer, "show") == "passed",
                layer, "show", "the writable-set finish guard didn't pass")
        require(guard_status(shown, "build_output", layer, "show") == "passed",
                layer, "show", "the build-output finish guard didn't pass")
        plan_proc = self.assignment(layer, "recycle-plan", "--json",
                                    "assignment", "recycle-plan", "eval-disk")
        plan = as_mapping(parse_json(plan_proc.stdout, layer, "recycle-plan"),
                          layer, "recycle-plan", "recycle plan")
        entries = field(plan, "entries", layer, "recycle-plan")
        require(field(plan, "safe", layer, "recycle-plan") is True
                and isinstance(entries, list) and len(entries) == 1
                and as_mapping(entries[0], layer, "recycle-plan",
                               "plan entry").get("action") == "remove",
                layer, "recycle-plan",
                f"the plan doesn't safely remove one allocation: {plan!r}")
        plan_hash = field(plan, "plan_hash", layer, "recycle-plan")
        require(isinstance(plan_hash, str) and bool(plan_hash), layer,
                "recycle-plan", f"the plan carries no hash: {plan!r}")
        self.assignment(layer, "recycle", "assignment", "recycle",
                        "eval-disk", "--op", "op-disk-recycle",
                        "--plan-hash", plan_hash if isinstance(plan_hash, str) else "")
        require(not allocation.exists(), layer, "recycle",
                f"the allocation survived recycling: {allocation}")
        require(not (self.work / "target").exists(), layer, "recycle",
                "the prepared build tree survived recycling")
        recycled = self.show_assignment(layer, "show-recycled", "eval-disk")
        require(field(recycled, "recycled_allocations", layer, "show-recycled")
                == ["eval-scratch-1"], layer, "show-recycled",
                "the record doesn't name the recycled allocation")
        journal = json.dumps(self.fold(layer, "journal", "eval-disk"))
        require("elsewhere.txt" in journal, layer, "journal",
                "the refused writable check isn't in the journal")
        require(self.fold(layer, "earlier-fold", "eval-plain") == plain_fold,
                layer, "earlier-fold",
                "the layer-1 record folds differently after disk arrived")
        require(self.fold(layer, "earlier-writable-fold", "eval-writable")
                == writable_fold, layer, "earlier-writable-fold",
                "the writable-set-only record folds differently after the "
                "scratch root arrived, so adding the root migrated it")
        self.require_core_unchanged(layer, "core-unchanged", state, issues)
        print(f"{layer}: PASS — re-init added scratch root "
              f"{self.scratch_root} to the same store, an identical "
              "re-init wrote nothing, and a different root refused as "
              "scratch-root-conflict; then the writable set refused "
              f"elsewhere.txt (exit 65: {refusal}), accepted "
              f"out/result.txt, finished ({done}), closed, and recycled "
              "eval-scratch-1 under its plan hash; the layer-1 and layer-1b "
              "folds and the human issues are unchanged.")

    def rollback(self, state: Mapping[str, bytes], issues: object) -> None:
        layer = "rollback (copy without assignments/)"
        copy_work = self.root / "rollback"
        copy_store = copy_work / ".minibeads"
        shutil.copytree(self.store, copy_store)
        shutil.rmtree(copy_store / "assignments")
        require(self.core_list(layer, "list", cwd=copy_work, store=copy_store)
                == issues, layer, "list",
                "core list in the copy doesn't mean what it meant")
        self.core(layer, "show", "show", "eval-1",
                  cwd=copy_work, store=copy_store)
        self.core(layer, "create", "create", "Written after rollback",
                  "--id", "eval-3", cwd=copy_work, store=copy_store)
        self.core(layer, "close", "close", "eval-3", "--reason", "eval done",
                  cwd=copy_work, store=copy_store)
        after = core_state(copy_store)
        for name, data in state.items():
            require(after.get(name) == data, layer, "core-unchanged",
                    f"{name} moved in the rollback copy")
        require(not (copy_store / "assignments").exists(), layer,
                "no-assignments", "core commands recreated assignments/")
        print(f"{layer}: PASS — core list/show/create/close pass in a copy "
              "with assignments/ deleted, and the original issues are "
              "byte-identical. This is prototype rollback for its authors, "
              "not a supported downgrade promise.")

    def run_all(self) -> None:
        prepare_root(self.root)
        state, issues = self.layer0_core()
        plain_fold = self.layer1_assignments(state, issues)
        writable_fold = self.layer1b_writable_only(state, issues, plain_fold)
        self.layer2_disk(state, issues, plain_fold, writable_fold)
        self.rollback(state, issues)
        print("not covered here: agentctl, which scripts/agentctl_core_eval.py "
              "maps on its own.")


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Clean-environment layer evals for typed assignments: "
                    "core alone, then assignments, then disk, then "
                    "prototype rollback on a copy.",
        epilog="Example: python3 scripts/suite10_layer_eval.py "
               "--mb ext/minibeads/target/debug/mb")
    parser.add_argument("--mb", required=True, type=Path,
                        help="path to the mb binary under test")
    parser.add_argument("--root", type=Path,
                        help="temp root to use and keep (default: a fresh "
                             "temp directory, removed on success)")
    args = parser.parse_args(argv)
    mb = args.mb.expanduser().resolve()
    if not mb.is_file():
        print(f"FAIL setup step mb-binary: {mb} isn't a file", file=sys.stderr)
        return 1
    if args.root is not None:
        root = args.root.expanduser().resolve()
        if root.exists() and any(root.iterdir()):
            print(f"FAIL setup step root: {root} isn't empty", file=sys.stderr)
            return 1
        root.mkdir(parents=True, exist_ok=True)
        keep = True
    else:
        root = Path(tempfile.mkdtemp(prefix="suite10-layer-eval-"))
        keep = False
    try:
        LayerEval(mb=mb, root=root).run_all()
    except EvalFailure as exc:
        print(f"FAIL {exc}", file=sys.stderr)
        print(f"eval root kept for inspection: {root}", file=sys.stderr)
        return 1
    if keep:
        print(f"eval root kept: {root}")
    else:
        shutil.rmtree(root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

