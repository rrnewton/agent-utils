"""Differential: wrkslotsd status-text against the Python status command.

#562 rust-primary-wrkslots soak slice: the Python `status` envelope
(schema/project/worktrees/control/layout/journals/registry_storage)
and its human form, at parity, so the soak launcher can run status
in Rust in both formats. Storage inconsistencies come from the real
filesystem/Git censuses on this fixture (missing slot directories).
"""

from __future__ import annotations

import json
import os
import shlex
import shutil
import subprocess
import sys
from pathlib import Path
from typing import cast

import pytest

from wrkslots.tests.test_status_state_rust import _fixture, _root

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]


def _python(
    root: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    environment = dict(os.environ)
    environment.update(env or {})
    environment["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), "status", *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=environment,
    )


def _rust(
    root: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    environment = dict(os.environ)
    environment.update(env or {})
    return subprocess.run(
        [str(rust_wrkslotsd()), "status-text", "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=environment,
    )


def _recording_git(base: Path) -> tuple[dict[str, str], Path]:
    """A PATH git that logs GIT_NO_LAZY_FETCH beside every call (#3137)."""

    real = shutil.which("git")
    assert real is not None
    fake_bin = base / "recording-git"
    fake_bin.mkdir(parents=True)
    log = base / "git-calls.log"
    script = fake_bin / "git"
    script.write_text(
        "#!/bin/bash\n"
        f"printf '%s\\t%s\\n' \"${{GIT_NO_LAZY_FETCH-<unset>}}\" \"$*\" "
        f">> {shlex.quote(str(log))}\n"
        f"exec {shlex.quote(real)} \"$@\"\n"
    )
    script.chmod(0o755)
    return {"PATH": f"{fake_bin}{os.pathsep}{os.environ['PATH']}"}, log


def _normalized(document: dict[str, object]) -> dict[str, object]:
    active = cast(list[dict[str, object]], document["active"])
    for record in active:
        age = cast(int, record.pop("heartbeat_age_seconds"))
        assert age >= 0
    return document


def test_status_json_envelope_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "--format", "json")
    rust_result = _rust(root, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    # The fixture's slot directories do not exist: both editions must
    # report the storage drift, not an empty list.
    assert python_document["registry_storage_state"] == "inconsistent"
    assert rust_document["registry_storage_inconsistencies"]


def test_status_human_form_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root)
    rust_result = _rust(root)
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    # Heartbeat ages move with the clock; compare everything else.
    def scrub(text: str) -> list[str]:
        lines = []
        for line in text.splitlines():
            if "heartbeat_age=" in line:
                head, _, rest = line.partition("heartbeat_age=")
                _, _, tail = rest.partition("s ")
                line = f"{head}heartbeat_age=<age>s {tail}"
            lines.append(line)
        return lines

    assert scrub(rust_result.stdout) == scrub(python_result.stdout)


#: Rewrites the first registered row's task, as a writer landing mid-read would (#1200).
CHANGE_FIRST_TASK = """
import json, sys
from pathlib import Path
shard = Path(sys.argv[1])
document = json.loads(shard.read_text())
document["slots"][0]["task"] = "changed while measuring"
document["revision"] += 1
shard.write_text(json.dumps(document))
"""


def change_mid_read_env(root: Path, tmp_path: Path) -> dict[str, str]:
    """The environment that lands CHANGE_FIRST_TASK after a Rust reader's first measurement."""
    script = tmp_path / "change-first-task.py"
    script.write_text(CHANGE_FIRST_TASK)
    shard = root / "worktrees" / "ACTIVE.node-a.json"
    return {
        **os.environ,
        "WRKSLOTS_TEST_REGISTRY_CHANGE": f"{sys.executable} {script} {shard}",
    }


def test_status_publishes_the_registry_after_a_change_mid_read_like_python(
    tmp_path: Path,
) -> None:
    """#1200 rust-status-consistency: a report never mixes two instants of the registry."""
    root = _root(tmp_path)
    _fixture(root)
    rust_result = subprocess.run(
        [str(rust_wrkslotsd()), "status-text", "--root", str(root), "--format", "json"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=change_mid_read_env(root, tmp_path),
    )
    assert rust_result.returncode == 0, rust_result.stderr
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    first = cast(list[dict[str, object]], rust_document["active"])[0]
    assert first["task"] == "changed while measuring", first
    # Re-measured from the registry as it is now: the report Python makes of it.
    python_result = _python(root, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)


def test_status_interrupted_journal_matches_python(tmp_path: Path) -> None:
    """#1700: a dead actor's finish reads INTERRUPTED in both editions."""
    from wrkslots.tests.test_lifecycle import (
        create,
        make_project,
        prepare_removal_journal,
    )

    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    journal = prepare_removal_journal(project)
    raw = json.loads(journal.read_text(encoding="utf-8"))

    python_result = _python(project, "--format", "json")
    rust_result = _rust(project, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    fields = ("slot", "kind", "schema", "actor_pid", "alive", "state", "recover_command", "recycle_target")
    python_reports = cast(list[dict[str, object]], python_document["interrupted_journals"])
    rust_reports = cast(list[dict[str, object]], rust_document["interrupted_journals"])
    assert [
        {key: report[key] for key in fields} for report in python_reports
    ] == [{key: report[key] for key in fields} for report in rust_reports]
    (report,) = python_reports
    assert report["slot"] == "slot01"
    assert report["kind"] == "finish"
    assert report["alive"] is False
    assert report["actor_pid"] == raw["owner"]["pid"]
    # Every report carries the key; only a recycle earns a target.
    assert report["recycle_target"] is None

    python_human = _python(project)
    rust_human = _rust(project)
    assert python_human.returncode == 0, python_human.stderr
    assert rust_human.returncode == 0, rust_human.stderr
    for line in python_human.stdout.splitlines():
        if line.startswith("INTERRUPTED"):
            assert "alive=false" in line
            assert any(
                candidate.startswith("INTERRUPTED slot=slot01 kind=finish")
                and "alive=false" in candidate
                for candidate in rust_human.stdout.splitlines()
            )


def live_nested_host(tmp_path: Path) -> tuple[Path, dict[str, Path]]:
    """#2790: slot01 with a live owner and liveness alive, hosting nested worktrees."""

    import shutil

    from wrkslots import cli as wrkslots_cli
    from wrkslots.tests.test_lifecycle import create, git, make_project

    project, repository, _remote = make_project(tmp_path)
    made = create(project)
    assert made.returncode == 0, made.stderr
    config = wrkslots_cli._load_config(str(project), "testhost")
    record = wrkslots_cli._find_record(wrkslots_cli._load_active(config), "slot01")
    base = config.root / record.checkouts[0].path / ".muse" / "worktrees"
    trees = {"x": base / "lane-x", "y": base / "lane-y"}
    trees["z"] = trees["y"] / ".muse" / "worktrees" / "land-check"
    trees["gone"] = trees["y"] / ".muse" / "worktrees" / "gone"
    base.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "-b", "lane/x", str(trees["x"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["y"]), "HEAD")
    trees["z"].parent.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "--detach", str(trees["z"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["gone"]), "HEAD")
    shutil.rmtree(trees["gone"])
    return project, trees


def _scrub_ages(text: str) -> list[str]:
    lines = []
    for line in text.splitlines():
        if "heartbeat_age=" in line:
            head, _, rest = line.partition("heartbeat_age=")
            _, _, tail = rest.partition("s ")
            line = f"{head}heartbeat_age=<age>s {tail}"
        lines.append(line)
    return lines


def test_status_nested_rows_match_python(tmp_path: Path) -> None:
    """#2790: a live-owned slot's nested worktrees are rows in both editions."""

    project, trees = live_nested_host(tmp_path)
    python_result = _python(project, "--format", "json")
    rust_result = _rust(project, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    (row,) = [
        item
        for item in cast(list[dict[str, object]], rust_document["active"])
        if item["slot"] == "slot01"
    ]
    assert [item["path"] for item in cast(list[dict[str, object]], row["nested_worktrees"])] == [
        str(trees["x"]), str(trees["y"]), str(trees["z"]),
    ]
    kinds = [
        item["kind"]
        for item in cast(list[dict[str, object]], rust_document["registry_storage_inconsistencies"])
        if item["slot"] == "slot01"
    ]
    assert kinds == ["nested-registration-absent"]
    python_human = _python(project)
    rust_human = _rust(project)
    assert python_human.returncode == 0, python_human.stderr
    assert rust_human.returncode == 0, rust_human.stderr
    assert _scrub_ages(rust_human.stdout) == _scrub_ages(python_human.stdout)
    assert f"  NESTED path={trees['x']} branch=lane/x depth=1" in rust_human.stdout


def test_status_recycle_journal_target_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3137 review: both editions name whose recycle a journal is.

    A caller that recorded its plan holds the journal to the whole
    target -- the old row, the new agent and task, and every
    checkout's branch and exact base commit -- before it recovers
    anything, because a slot still at its starting generation looks
    the same whoever recycled it during the downtime. The same
    fixture walks the shapes that must earn no target, and the one
    a crash between the event append and the journal write leaves.
    """

    from wrkslots.tests.test_lifecycle import (
        checkout,
        command,
        git,
        make_project,
        mark_owner_dead,
    )
    from wrkslots.tests.test_recycle import journal_path, recycle

    # Recycle's gate check is strict, so the host's tickets stay out.
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))
    project, repository, remote = make_project(tmp_path)
    second_repository = project / "repo-two"
    subprocess.run(
        ["git", "clone", str(remote), str(second_repository)],
        check=True, capture_output=True, text=True,
    )
    remote_url = git(repository, "remote", "get-url", "origin").stdout.strip()
    made = command(
        project, "create", "slot01",
        "--agent", "codex-1", "--task", "task-slot01",
        "--purpose", "two checkouts",
        "--owner-pid", str(os.getpid()), "--coordinator-pid", str(os.getpid()),
        "--repo", "first=repo", "--remote-url", f"first={remote_url}",
        "--branch", "first=codex/first",
        "--repo", "second=repo-two", "--remote-url", f"second={remote_url}",
        "--branch", "second=codex/second",
    )
    assert made.returncode == 0, made.stderr
    trees = {name: checkout(project, name=name) for name in ("first", "second")}
    for name, tree in trees.items():
        (tree / f"{name}.txt").write_text(f"{name}\n")
        git(tree, "add", f"{name}.txt")
        git(tree, "commit", "-q", "-m", f"publish {name}")
        git(tree, "push", "-q", "-u", "origin", f"codex/{name}")
    git(repository, "fetch", "-q", "origin")
    git(repository, "merge", "-q", "--no-ff", "origin/codex/first", "-m", "land first")
    git(repository, "merge", "-q", "--no-ff", "origin/codex/second", "-m", "land second")
    git(repository, "push", "-q", "origin", "main")
    main = git(repository, "rev-parse", "main").stdout.strip()
    git(trees["second"], "fetch", "-q", "origin")
    old_heads = {
        name: git(tree, "rev-parse", "HEAD").stdout.strip()
        for name, tree in trees.items()
    }
    mark_owner_dead(project)
    interrupted = recycle(
        project,
        # Pinned the way a caller that journaled its plan pins them,
        # so each journaled base ref is the commit itself.
        "--base", f"first={main}", "--base", f"second={main}",
        "--branch", "first=muse-2/first-next",
        "--branch", "second=muse-2/second-next",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    target = {
        "machine": "testhost",
        "previous": {"agent": "codex-1", "generation": 1, "task": "task-slot01"},
        "new_agent": "muse-2",
        "task": "task-next",
        "purpose": "the next lane's work",
        "checkouts": [
            {
                "name": name,
                "old_branch": f"codex/{name}",
                "old_head": old_heads[name],
                "new_branch": f"muse-2/{name}-next",
                "base_ref": main,
                "base_sha": main,
            }
            for name in ("first", "second")
        ],
    }
    fields = (
        "journal", "slot", "kind", "schema", "actor_pid", "alive",
        "state", "recover_command", "recycle_target",
    )

    def reports(
        python_env: dict[str, str] | None = None,
        rust_env: dict[str, str] | None = None,
    ) -> dict[str, object]:
        found = []
        for run, env in ((_python, python_env), (_rust, rust_env)):
            result = run(project, "--slot", "slot01", "--format", "json", env=env)
            assert result.returncode == 0, result.stdout + result.stderr
            document = cast(dict[str, object], json.loads(result.stdout))
            rows = cast(list[dict[str, object]], document["interrupted_journals"])
            assert len(rows) == 1, rows
            found.append({key: rows[0][key] for key in fields})
        assert found[0] == found[1]
        return found[0]

    # The scoped read keeps recycle's boundary in both editions:
    # every Git call it makes, census included, loses its lazy fetch.
    python_env, python_log = _recording_git(tmp_path / "python-git")
    rust_env, rust_log = _recording_git(tmp_path / "rust-git")
    standing = reports(python_env, rust_env)
    assert standing["slot"] == "slot01"
    assert standing["kind"] == "recycle"
    assert standing["state"] == "interrupted"
    assert standing["recycle_target"] == target
    for log in (python_log, rust_log):
        calls = log.read_text(encoding="utf-8").splitlines()
        assert calls, f"the scoped status ran no Git through {log}"
        assert all(call.startswith("1\t") for call in calls), calls

    journal = journal_path(project)
    valid = journal.read_bytes()
    # A crash between the event append and the journal write leaves
    # no file. Both editions read the append-only copy instead of
    # calling the operation unreadable.
    journal.unlink()
    assert reports()["recycle_target"] == target
    # A symlinked journal is unreadable rather than a pointer status
    # follows, and its filename names no slot.
    saved = tmp_path / "valid.journal"
    saved.write_bytes(valid)
    journal.symlink_to(saved)
    linked = reports()
    assert (linked["slot"], linked["kind"], linked["recycle_target"]) == (
        None, None, None,
    )
    journal.unlink()
    # A recycle that fails the shape check recovery trusts earns no
    # target, though the best-effort fields still name it.
    raw = json.loads(valid)
    raw["checkouts"][1]["new_branch"] = raw["checkouts"][1]["old_branch"]
    journal.write_text(json.dumps(raw), encoding="utf-8")
    malformed = reports()
    assert (malformed["slot"], malformed["kind"]) == ("slot01", "recycle")
    assert malformed["recycle_target"] is None
    # An unreadable journal stays unnamed, so a caller sees the
    # nulls and refuses rather than filtering the report away.
    journal.write_text("not json\n", encoding="utf-8")
    unreadable = reports()
    assert (unreadable["slot"], unreadable["kind"]) == (None, None)
    assert unreadable["recycle_target"] is None
    assert unreadable["state"] == "interrupted"
