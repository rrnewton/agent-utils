"""Unit tests for the #3402 suite10-typed-assignments layer eval.

The helpers get tested directly, because they're where the eval could lie:
an environment that quietly inherits a token, a filesystem check that waves
hidden state through, or a failure that doesn't name its layer and step.
CI runs the live walk itself, in ``repository.minibeads.layer-eval``
against the pinned binary that graph builds, so there's no skip in the
receipt. The live case here still needs ``SUITE10_LAYER_EVAL_MB`` to name
a built binary, because this file also runs in a component suite that
builds nothing; a wiring test below pins the graph step instead.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

import suite10_layer_eval as ev  # noqa: E402

SCRIPT = SCRIPTS / "suite10_layer_eval.py"
CORE_FILES: dict[str, bytes] = {
    "work/.minibeads/.gitignore": b"minibeads.lock\n",
    "work/.minibeads/command_history.log": b"log\n",
    "work/.minibeads/config-minibeads.yaml": b"mb-hash-ids: false\n",
    "work/.minibeads/config.yaml": b"issue-prefix: eval\n",
    "work/.minibeads/issues/eval-1.md": "ü\n".encode(),
    "work/.minibeads/issues/eval-2.md": b"closed\n",
}


def _fake_mb(tmp_path: Path, body: str) -> Path:
    path = tmp_path / "mb"
    path.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
    path.chmod(0o755)
    return path


def test_clean_environment_inherits_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    for name in ("GITHUB_TOKEN", "HTTPS_PROXY", "MB_ASSIGNMENT_LANE",
                 "AWS_SECRET_ACCESS_KEY", "SOMETHING_NOBODY_LISTED"):
        monkeypatch.setenv(name, "must-not-leak")
    env = ev.clean_environment(tmp_path)
    assert set(env) == {"HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME",
                        "XDG_DATA_HOME", "XDG_STATE_HOME", "TMPDIR",
                        "PATH", "LANG", "TZ"}
    assert "must-not-leak" not in env.values()
    assert env["PATH"] == "/usr/bin:/bin"
    for name in ("HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME",
                 "XDG_STATE_HOME", "TMPDIR"):
        assert Path(env[name]).is_relative_to(tmp_path), name


def test_assignment_environment_adds_one_lane_only(tmp_path: Path) -> None:
    base = ev.clean_environment(tmp_path)
    one = ev.assignment_environment(base, "eval-worker-1")
    two = ev.assignment_environment(base, "eval-worker-2")
    assert "MB_ASSIGNMENT_LANE" not in base  # the base stays clean for core
    assert set(one) - set(base) == {"MB_ASSIGNMENT_REGISTRY",
                                    "MB_ASSIGNMENT_LANE",
                                    "MB_ASSIGNMENT_GENERATION_DIGEST"}
    assert one["MB_ASSIGNMENT_LANE"] == "eval-worker-1"
    assert one["MB_ASSIGNMENT_GENERATION_DIGEST"] != \
        two["MB_ASSIGNMENT_GENERATION_DIGEST"]


def test_core_only_accepts_the_real_core_shape() -> None:
    assert ev.core_only_problems(CORE_FILES) == []
    with_comments = {**CORE_FILES,
                     "work/.minibeads/comments/eval-1/1.md": b"hi\n"}
    assert ev.core_only_problems(with_comments) == []


@pytest.mark.parametrize(("extra", "needle"), [
    ("work/.minibeads/assignments/config.json", "not a core store file"),
    ("work/.minibeads/secret-state.json", "not a core store file"),
    ("home/.config/mb/state.json", "state outside the store"),
    ("xdg-cache/mb/cache", "state outside the store"),
    ("tmp/mb-123", "state outside the store"),
    ("allocations/eval-scratch-1/scratch.txt", "state outside the store"),
])
def test_core_only_names_hidden_state(extra: str, needle: str) -> None:
    problems = ev.core_only_problems({**CORE_FILES, extra: b"x"})
    assert problems == [f"{needle}: {extra}"]


def test_core_only_refuses_an_eval_that_wrote_no_issues() -> None:
    files = {name: data for name, data in CORE_FILES.items()
             if "/issues/" not in name}
    assert ev.core_only_problems(files) == [
        "no human issue files were written at all"]


def test_core_state_excludes_the_log_and_the_new_layer(tmp_path: Path) -> None:
    store = tmp_path / ".minibeads"
    (store / "issues").mkdir(parents=True)
    (store / "assignments" / "records").mkdir(parents=True)
    (store / "issues" / "eval-1.md").write_bytes(b"prose\n")
    (store / "config.yaml").write_bytes(b"issue-prefix: eval\n")
    (store / "command_history.log").write_bytes(b"changes every command\n")
    (store / "assignments" / "config.json").write_bytes(b"{}\n")
    assert ev.core_state(store) == {
        "config.yaml": b"issue-prefix: eval\n",
        "issues/eval-1.md": b"prose\n",
    }
    # A new file core didn't own before must show up, not get filtered away.
    (store / "surprise.json").write_bytes(b"{}\n")
    assert "surprise.json" in ev.core_state(store)


def test_snapshot_and_diff_describe_byte_changes(tmp_path: Path) -> None:
    (tmp_path / "a").mkdir()
    (tmp_path / "a" / "x.md").write_bytes(b"one")
    before = ev.snapshot_files(tmp_path)
    assert before == {"a/x.md": b"one"}
    after = {"a/x.md": b"two", "b.md": b"new"}
    assert ev.describe_diff(before, after) == "added b.md; changed a/x.md"
    assert ev.describe_diff(after, before) == "removed b.md; changed a/x.md"
    assert ev.describe_diff(before, before) == "no file difference"
    assert ev.snapshot_files(tmp_path / "missing") == {}


def test_assignment_mention_is_case_insensitive() -> None:
    assert ev.mentions_assignments("warning: Assignments aren't configured")
    assert ev.mentions_assignments("ASSIGNMENT")
    assert not ev.mentions_assignments("eval-1: Human issue [open]")


def test_failures_name_their_layer_and_step() -> None:
    with pytest.raises(ev.EvalFailure) as caught:
        ev.require(False, "layer 2 (core + assignments + disk)",
                   "recycle", "the allocation survived")
    assert str(caught.value) == ("layer 2 (core + assignments + disk) "
                                 "step recycle: the allocation survived")
    ev.require(True, "layer", "step", "unused")
    with pytest.raises(ev.EvalFailure, match="expected JSON"):
        ev.parse_json("not json", "layer 1", "show")
    with pytest.raises(ev.EvalFailure, match="isn't a JSON object"):
        ev.as_mapping([1], "layer 1", "show", "assignment")
    with pytest.raises(ev.EvalFailure, match="missing 'state'"):
        ev.field({"epoch": 1}, "state", "layer 1", "show")


def test_guard_status_reads_the_finish_record() -> None:
    assignment: dict[str, object] = {"finish": {"guards": [
        {"name": "writable_set", "status": "passed"},
        {"name": "slot_audit", "status": "unverified"},
    ]}}
    assert ev.guard_status(assignment, "writable_set", "l", "s") == "passed"
    assert ev.guard_status(assignment, "slot_audit", "l", "s") == "unverified"
    with pytest.raises(ev.EvalFailure, match="no 'pushed_head' guard"):
        ev.guard_status(assignment, "pushed_head", "l", "s")


def test_optional_guard_status_tells_absent_from_malformed() -> None:
    # A dispatch that never declared a build tree may carry no build-output
    # guard at all, and that is an answer. A broken finish record isn't.
    assignment: dict[str, object] = {"finish": {"guards": [
        {"name": "writable_set", "status": "passed"},
        {"name": "build_output", "status": "not-applicable"},
    ]}}
    assert ev.optional_guard_status(assignment, "writable_set", "l", "s") \
        == "passed"
    assert ev.optional_guard_status(assignment, "build_output", "l", "s") \
        == "not-applicable"
    assert ev.optional_guard_status(assignment, "pushed_head", "l", "s") \
        is None
    with pytest.raises(ev.EvalFailure, match="missing 'finish'"):
        ev.optional_guard_status({}, "writable_set", "l", "s")
    with pytest.raises(ev.EvalFailure, match="guards isn't a list"):
        ev.optional_guard_status({"finish": {"guards": {}}}, "x", "l", "s")


@pytest.mark.parametrize("path", [
    "allocations/eval-scratch-1/scratch.txt",
    "allocations",
    "work/.minibeads/assignments/scratch/walk-1/note.md",
    "xdg-data/scratch",
    "work/anywhere/at/all/.mb-assignment-allocation.json",
])
def test_scratch_artifacts_flags_allocation_shaped_state(path: str) -> None:
    assert ev.scratch_artifacts(["work/.minibeads/issues/eval-1.md", path]) \
        == [path]


def test_scratch_artifacts_leaves_ordinary_paths_alone() -> None:
    # Component equality, not substring: a file that merely mentions the
    # word doesn't count, and neither do the walk's own outputs.
    assert ev.scratch_artifacts([
        "work/.minibeads/assignments/config.json",
        "work/walk-out/result.txt",
        "work/walk-stray.txt",
        "work/notes-on-scratchpads.txt",
        "tmp/preallocations/x",
    ]) == []
    assert ev.scratch_artifacts([]) == []


def test_read_text_or_none_reads_a_deletion_as_none(tmp_path: Path) -> None:
    kept = tmp_path / "kept.txt"
    kept.write_text("ü\n", encoding="utf-8")
    assert ev.read_text_or_none(kept) == "ü\n"
    kept.unlink()
    assert ev.read_text_or_none(kept) is None


def test_scratch_upgrade_requires_a_real_merge(tmp_path: Path) -> None:
    root = tmp_path / "allocations"
    before: dict[str, object] = {
        "schema": "mb-assignment-config/1", "partition": "eval-partition",
        "created_at": "2026-12-23T12:00:00Z", "created_op": "op-eval-init",
        "retention": {"closed": "explicit-prune", "prune": "report-only"},
        "transition_table_hash": "abc", "lane_exemptions": [],
    }
    after = {**before, "scratch_root": str(root)}
    receipt = {**after, "created": False,
               "added": [f"scratch root {root}"]}
    assert ev.scratch_upgrade_problems(before, receipt, after, root) == []
    # The old behaviour: exit 0, a cheerful receipt, and no config change.
    problems = ev.scratch_upgrade_problems(
        before, {**before, "created": False, "added": []}, before, root)
    assert any("receipt doesn't name" in problem for problem in problems)
    assert any("config on disk" in problem for problem in problems)
    # A merge that rebuilds the store instead of adding to it doesn't pass.
    rebuilt = {**after, "created_at": "2026-12-24T12:00:00Z",
               "created_op": "op-eval-reinit"}
    problems = ev.scratch_upgrade_problems(before, receipt, rebuilt, root)
    assert problems == ["adding disk config moved created_at",
                        "adding disk config moved created_op"]
    problems = ev.scratch_upgrade_problems(after, receipt, after, root)
    assert problems == ["the layer-1 store already had a scratch root"]


def test_core_command_that_warns_about_assignments_fails(tmp_path: Path) -> None:
    ev.prepare_root(tmp_path)
    runner = ev.LayerEval(
        mb=_fake_mb(tmp_path, "print('warning: no assignments configured')\n"),
        root=tmp_path)
    with pytest.raises(ev.EvalFailure) as caught:
        runner.core("layer 0 (core alone)", "list", "list")
    assert caught.value.layer == "layer 0 (core alone)"
    assert caught.value.step == "list"
    assert "mentions assignments" in str(caught.value)


def test_unexpected_exit_names_the_command_and_both_codes(tmp_path: Path) -> None:
    ev.prepare_root(tmp_path)
    runner = ev.LayerEval(
        mb=_fake_mb(tmp_path,
                    "import sys\nprint('refused, loudly')\nsys.exit(3)\n"),
        root=tmp_path)
    with pytest.raises(ev.EvalFailure) as caught:
        runner.assignment("layer 1", "claim", "assignment", "claim", "x")
    message = str(caught.value)
    assert "exited 3, expected 0" in message
    assert "refused, loudly" in message
    # The expected refusal is the same door with the code declared.
    proc = runner.assignment("layer 2", "check-writable-refusal",
                             "assignment", "check-writable", "x", expect=3)
    assert proc.returncode == 3


def test_main_refuses_a_missing_binary_and_a_used_root(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    assert ev.main(["--mb", str(tmp_path / "nope")]) == 1
    assert "setup step mb-binary" in capsys.readouterr().err
    used = tmp_path / "used"
    used.mkdir()
    (used / "leftover").write_text("x", encoding="utf-8")
    assert ev.main(["--mb", SCRIPT.as_posix(), "--root", str(used)]) == 1
    assert "isn't empty" in capsys.readouterr().err


def test_live_layer_eval_against_a_real_mb(tmp_path: Path) -> None:
    mb = os.environ.get("SUITE10_LAYER_EVAL_MB")
    if not mb:
        pytest.skip("SUITE10_LAYER_EVAL_MB doesn't name a built mb; "
                    "the live eval didn't run")
    proc = subprocess.run(
        [sys.executable, str(SCRIPT), "--mb", mb, "--root",
         str(tmp_path / "eval-root")],
        capture_output=True, text=True, check=False, timeout=600)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    for needle in ("layer 0 (core alone): PASS",
                   "layer 1 (core + assignments): PASS — init with no "
                   "scratch root",
                   "layer 1b (core + assignments + writable set, no "
                   "scratch root): PASS — a writable set and a byte "
                   "bound, with no allocation and no build tree",
                   "nothing scratch-shaped exists",
                   "layer 2 (core + assignments + disk): PASS — re-init "
                   "added scratch root",
                   "an identical re-init wrote nothing",
                   "scratch-root-conflict",
                   "exit 65",
                   "prototype rollback for its authors, "
                   "not a supported downgrade promise",
                   "scripts/agentctl_core_eval.py"):
        assert needle in proc.stdout, needle
    assert not (tmp_path / "eval-root" / "allocations"
                / "eval-scratch-1").exists()
    # The writable-set-only walk has to run on the root-less store, so it
    # reports before the layer that adds the root.
    assert proc.stdout.index("layer 1b (") < proc.stdout.index("layer 2 (")


# Each fault wraps the real binary and breaks one thing the layer-1b walk (or
# the layer-2 re-fold of its record) claims to check. The expectation is the
# layer and step that must name it, so a check that quietly stopped biting
# shows up here instead of as a green eval.
FAULTY_MB = '''\
import json, os, subprocess, sys
args = sys.argv[1:]
beads = args[args.index("--mb-beads-dir") + 1] if "--mb-beads-dir" in args else ""
flag = os.path.join(os.path.dirname(beads), "root-arrived.flag")
proc = subprocess.run([REAL] + args, capture_output=True, text=True)
out, ok = proc.stdout, proc.returncode == 0
writable = "eval-writable" in args
if FAULT == "scratch-appears" and ok and "create" in args and writable:
    os.makedirs(os.path.join(beads, "assignments", "scratch"), exist_ok=True)
elif FAULT == "recycle-eats-output" and ok and "recycle" in args and writable:
    os.remove(os.path.join(os.getcwd(), "walk-out", "result.txt"))
elif FAULT == "check-accepts-all" and "check-writable" in args and writable:
    out, proc.stderr, proc.returncode = "eval-writable: fine\\n", "", 0
elif FAULT == "root-migrates-record":
    if ok and "--scratch-root" in args:
        open(flag, "w").close()
    if "show" in args and "--json" in args and writable \\
            and os.path.exists(flag):
        doc = json.loads(out)
        doc["migrated_by_scratch_root"] = True
        out = json.dumps(doc, indent=2)
sys.stdout.write(out)
sys.stderr.write(proc.stderr)
sys.exit(proc.returncode)
'''


def _faulty_mb(tmp_path: Path, real: Path, fault: str) -> Path:
    path = tmp_path / f"mb-{fault}"
    path.write_text(
        f"#!{sys.executable}\nREAL = {str(real)!r}\nFAULT = {fault!r}\n"
        + FAULTY_MB, encoding="utf-8")
    path.chmod(0o755)
    return path


@pytest.mark.parametrize(("fault", "failure"), [
    ("scratch-appears", "layer 1b (core + assignments + writable set, no "
                        "scratch root) step no-scratch-anywhere"),
    ("recycle-eats-output", "layer 1b (core + assignments + writable set, "
                            "no scratch root) step recycle"),
    ("check-accepts-all", "layer 1b (core + assignments + writable set, no "
                          "scratch root) step check-writable-refusal"),
    ("root-migrates-record", "layer 2 (core + assignments + disk) step "
                             "earlier-writable-fold"),
])
def test_the_writable_only_walk_fails_by_name(
        tmp_path: Path, fault: str, failure: str) -> None:
    mb = os.environ.get("SUITE10_LAYER_EVAL_MB")
    if not mb:
        pytest.skip("SUITE10_LAYER_EVAL_MB doesn't name a built mb; "
                    "the faulty-binary eval didn't run")
    wrapper = _faulty_mb(tmp_path, Path(mb).resolve(), fault)
    proc = subprocess.run(
        [sys.executable, str(SCRIPT), "--mb", str(wrapper), "--root",
         str(tmp_path / "eval-root")],
        capture_output=True, text=True, check=False, timeout=600)
    assert proc.returncode == 1, proc.stdout + proc.stderr
    assert f"FAIL {failure}:" in proc.stderr, proc.stderr
    assert "Traceback" not in proc.stderr, proc.stderr
    assert "eval root kept for inspection" in proc.stderr


def test_the_graph_builds_the_pinned_mb_and_runs_this_walk() -> None:
    # The wiring is what was missing (#3402), so it gets a test of its own:
    # selection judged against the real graph, not a table read back.
    import validate
    from dagrun.io import dag_from_path

    steps = dag_from_path(REPO_ROOT / "validation.dag.yaml").by_tag()
    build = steps["repository.minibeads.build-mb"]
    walk = steps["repository.minibeads.layer-eval"]
    assert "cargo build --release --locked --offline" in build.cmd
    assert "ext/minibeads/Cargo.toml" in build.cmd
    assert "rs/target/validation-adapters/minibeads" in build.cmd
    assert "DAGRUN_ARTIFACT_READY_DIR" in build.cmd  # it signals what it publishes
    assert build.deps == ["repository.hygiene.issue-parse"]
    assert [(a.name, a.path) for a in build.publishes] == [
        ("minibeads-mb", "rs/target/validation-adapters/minibeads/release/mb")]
    assert build.publishes[0].measured_bytes
    assert walk.cmd == ("python3 scripts/suite10_layer_eval.py --mb "
                        "rs/target/validation-adapters/minibeads/release/mb")
    assert walk.deps == ["repository.minibeads.build-mb"]
    assert [(d.step, d.artifact) for d in walk.artifact_deps] == [
        ("repository.minibeads.build-mb", "minibeads-mb")]
    graph: dict[str, dict[str, object]] = {
        tag: {"cmd": step.cmd, "deps": step.deps,
              "artifact_deps": [{"step": d.step, "artifact": d.artifact}
                                  for d in step.artifact_deps]}
        for tag, step in steps.items()}
    walks = {"repository.hygiene.issue-parse", "repository.minibeads.build-mb",
             "repository.minibeads.layer-eval", "repository.minibeads.drills"}
    for path in ("ext/minibeads", ".gitmodules",
                 "scripts/suite10_layer_eval.py", "scripts/suite10_drills.py",
                 "py/tests/test_suite10_layer_eval.py",
                 "py/tests/test_suite10_drills.py"):
        chosen = validate.path_steps(graph, [path], set())
        assert walks <= chosen, (path, sorted(chosen))
        assert not any(tag.startswith("vibe-talk.") for tag in chosen), path
