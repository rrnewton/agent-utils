"""Differential: finish of a slot declared offline at create (#3493 finish-relay).

`create --offline-reason` records its reason only in the slot-created event's
evidence (#1929). Finish and the removal checks read that declaration, make no
remote probe for such a slot, and judge commits against the checkout's recorded
remote-tracking refs; an online slot keeps the authoritative fetch. Both
editions must agree, and the same declaration lets `recover-unbound-owner`
judge an unbound offline slot the same way. "No network call" is proved structurally: a `git` shim
first on PATH logs every ls-remote/fetch/push/pull/clone it is asked to run, so
an empty log means the probe never happened, not that it failed quietly.
Temporary fixture registries only.
"""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_create_offline import _create
from wrkslots.tests.test_create_text_rust import _fixture, _git

REASON = "proxy 403 on the remote"
SLOT = "slot-off"
AGENT = "agent-off"
LIMITATION = (
    f"slot declared offline at create ({REASON}): finish made no remote probe, "
    "so commit accounting rests on the checkout's recorded remote-tracking refs, "
    "not on a fresh listing of the remote"
)
RECOVERY_LIMITATION = LIMITATION.replace("finish made", "recovery made")
REMEDY_HEAD = (
    "state: REFUSED -- no handoff was recorded. This slot was declared offline "
    f"at create ({REASON}), so finish asked the remote nothing: only the "
    "remote-tracking refs the checkout already holds count as published. "
    "remedy: publish the named commits and refresh those refs where the network "
    "is reachable (for example run `git push` and `git fetch` in the checkout "
    "through the team's network route), or rerun finish with --discard-unaccounted "
    "to keep them in a verified local bundle and record their SHAs"
)


def _shim(directory: Path, log: Path) -> Path:
    """A `git` first on PATH that logs network subcommands, then runs the next git."""

    real = shutil.which("git")
    assert real is not None
    directory.mkdir(parents=True, exist_ok=True)
    script = directory / "git"
    script.write_text(
        "#!/bin/sh\n"
        'for a in "$@"; do\n'
        '  case "$a" in\n'
        f'    ls-remote|fetch|push|pull|clone) printf "%s\\n" "$a" >> "{log}"; break;;\n'
        "  esac\n"
        "done\n"
        f'exec "{real}" "$@"\n'
    )
    script.chmod(0o755)
    return directory


def _slot(base: Path, *, offline: bool, owner: bool = True) -> Path:
    """A project with one slot whose remote is a local bare repository.

    An offline slot is created with the remote already gone, the situation
    that broke: the start ref resolves from the recorded tracking ref.
    An online slot is created while the remote answers and loses it after.
    """

    root = _fixture(base)
    upstream = base / "upstream-repo"
    bare = base / "origin.git"
    _git(base, "clone", "-q", "--bare", str(upstream), str(bare))
    _git(upstream, "remote", "set-url", "origin", str(bare))
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    gone = base / "origin.gone"
    owner_pid = os.getpid() if owner else None
    if offline:
        bare.rename(gone)
        assert (
            _create(
                root, slot=SLOT, agent=AGENT, offline_reason=REASON, owner_pid=owner_pid
            )
            == 0
        )
    else:
        assert _create(root, slot=SLOT, agent=AGENT, owner_pid=owner_pid) == 0
        bare.rename(gone)
    return root


def _pair(tmp_path: Path, *, offline: bool, owner: bool = True) -> tuple[Path, Path]:
    return (
        _slot(tmp_path / "rust", offline=offline, owner=owner),
        _slot(tmp_path / "oracle", offline=offline, owner=owner),
    )


def _checkout(root: Path) -> Path:
    return root / "worktrees" / SLOT / "repo"


def _commit(root: Path, message: str) -> str:
    checkout = _checkout(root)
    (checkout / "work.txt").write_text(f"{message}\n")
    _git(checkout, "add", "work.txt")
    _git(checkout, "commit", "-q", "-m", message)
    return _git(checkout, "rev-parse", "HEAD")


def _probes(log: Path) -> list[str]:
    return log.read_text().split() if log.exists() else []


def _python_finish(
    root: Path,
    shim: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    discard: bool = False,
    limitation: tuple[str, ...] = (),
) -> tuple[int, str]:
    monkeypatch.setenv("PATH", f"{shim}{os.pathsep}{os.environ['PATH']}")
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot=SLOT, agent=AGENT,
        owner_pid=os.getpid(), expected_generation=1, validation=["checked"],
        limitation=list(limitation), discard_unaccounted=discard,
        archive_ignored=False, discard_ignored=False, wait_lock=0.0,
    )
    stdout = io.StringIO()
    with contextlib.redirect_stdout(stdout):
        code = wrkslots_cli._cmd_finish(args)
    return code, stdout.getvalue()


def _rust_finish(
    root: Path,
    shim: Path,
    *,
    discard: bool = False,
    limitation: tuple[str, ...] = (),
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env["PATH"] = f"{shim}{os.pathsep}{env['PATH']}"
    argv = [
        str(rust_wrkslotsd()), "finish", SLOT, "--agent", AGENT,
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--validation", "checked", "--machine", "node-a", "--root", str(root),
    ]
    for entry in limitation:
        argv.extend(["--limitation", entry])
    if discard:
        argv.append("--discard-unaccounted")
    return subprocess.run(
        argv, capture_output=True, text=True, check=False, timeout=900, env=env
    )


def _handoff(root: Path) -> dict[str, object]:
    document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    (record,) = document["slots"]
    handoff = record["handoff"]
    assert isinstance(handoff, dict), "no handoff was recorded"
    handoff.pop("recorded_at", None)
    return cast(dict[str, object], handoff)


def _blockers_python(root: Path) -> list[str]:
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot=SLOT, json=True
    )
    stdout = io.StringIO()
    with contextlib.redirect_stdout(stdout):
        assert wrkslots_cli._cmd_slot_blockers(args) == 0
    return _kinds(json.loads(stdout.getvalue()))


def _blockers_rust(root: Path, shim: Path) -> list[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env["PATH"] = f"{shim}{os.pathsep}{env['PATH']}"
    result = subprocess.run(
        [str(rust_wrkslotsd()), "slot-blockers", SLOT, "--json",
         "--machine", "node-a", "--root", str(root)],
        capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    return _kinds(json.loads(result.stdout))


def _kinds(document: dict[str, object]) -> list[str]:
    blockers = document["blockers"]
    assert isinstance(blockers, list)
    # The test process is the slot's live owner; that blocker is not the question.
    return sorted(
        str(item["kind"])
        for item in blockers
        if isinstance(item, dict) and item["kind"] != "live-processes"
    )


def test_offline_finish_makes_no_network_call_and_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=True)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    code, output = _python_finish(
        oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch,
        limitation=("known gap",),
    )
    assert code == 0, output
    result = _rust_finish(
        rust_root, _shim(tmp_path / "rust-bin", rust_log), limitation=("known gap",)
    )
    assert result.returncode == 0, result.stderr
    # The structural proof: no ls-remote, fetch, push, pull or clone was even attempted.
    assert _probes(oracle_log) == []
    assert _probes(rust_log) == []
    rust_handoff, oracle_handoff = _handoff(rust_root), _handoff(oracle_root)
    assert rust_handoff == oracle_handoff
    assert rust_handoff["limitations"] == ["known gap", LIMITATION]
    assert rust_handoff["validation"] == ["checked"]


def test_online_slot_with_an_unreachable_remote_still_probes_and_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=False)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_finish(oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch)
    assert "ls-remote" in str(caught.value) or "fetch" in str(caught.value)
    result = _rust_finish(rust_root, _shim(tmp_path / "rust-bin", rust_log))
    assert result.returncode == 1, result.stdout
    # The probe was asked for in both editions, and nothing was recorded.
    assert _probes(oracle_log) and set(_probes(oracle_log)) <= {"ls-remote", "fetch"}
    assert _probes(rust_log) and set(_probes(rust_log)) <= {"ls-remote", "fetch"}
    for root in (rust_root, oracle_root):
        document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
        assert document["slots"][0]["handoff"] is None


def test_offline_unaccounted_commit_refuses_with_the_remedy_then_bundles(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=True)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    oracle_shim = _shim(tmp_path / "oracle-bin", oracle_log)
    rust_shim = _shim(tmp_path / "rust-bin", rust_log)
    for root in (rust_root, oracle_root):
        _commit(root, "unpublished offline work")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_finish(oracle_root, oracle_shim, monkeypatch)
    assert "has unaccounted commits" in str(caught.value)
    assert str(caught.value).endswith("\n" + REMEDY_HEAD)
    refused = _rust_finish(rust_root, rust_shim)
    assert refused.returncode == 1, refused.stdout
    assert "has unaccounted commits" in refused.stderr
    assert refused.stderr.rstrip("\n").endswith("\n" + REMEDY_HEAD)
    # A refusal asks the remote nothing and records nothing.
    assert _probes(oracle_log) == [] and _probes(rust_log) == []
    # --discard-unaccounted keeps the commits in a verified local bundle in both.
    code, output = _python_finish(oracle_root, oracle_shim, monkeypatch, discard=True)
    assert code == 0, output
    discarded = _rust_finish(rust_root, rust_shim, discard=True)
    assert discarded.returncode == 0, discarded.stderr
    for root in (rust_root, oracle_root):
        handoff = _handoff(root)
        shas = cast(list[str], handoff["discarded_unaccounted"])
        assert len(shas) == 1
        assert handoff["limitations"] == [LIMITATION]
        bundle = root / "worktrees" / "wrkslots-salvage" / f"finish-{SLOT}-repo-1.bundle"
        assert bundle.is_file()
    assert _probes(oracle_log) == [] and _probes(rust_log) == []


def test_offline_finish_counts_a_recorded_remote_tracking_ref_as_open(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The stand-in proof: a ref the checkout already holds, never a listing."""

    rust_root, oracle_root = _pair(tmp_path, offline=True)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    for root in (rust_root, oracle_root):
        sha = _commit(root, "recorded as pushed")
        _git(_checkout(root), "update-ref", "refs/remotes/origin/pr/recorded", sha)
    code, output = _python_finish(
        oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch
    )
    assert code == 0, output
    assert "accounting landed=0 open=1 unaccounted=0" in output
    result = _rust_finish(rust_root, _shim(tmp_path / "rust-bin", rust_log))
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["accounting"]["open"] == 1
    assert _probes(oracle_log) == [] and _probes(rust_log) == []
    assert _handoff(rust_root)["limitations"] == [LIMITATION]
    assert _handoff(oracle_root)["limitations"] == [LIMITATION]


def test_slot_blockers_judges_an_offline_slot_without_asking_the_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=True)
    rust_shim = _shim(tmp_path / "rust-bin", tmp_path / "rust.net")
    oracle_shim = _shim(tmp_path / "oracle-bin", tmp_path / "oracle.net")
    monkeypatch.setenv("PATH", f"{oracle_shim}{os.pathsep}{os.environ['PATH']}")
    python_kinds = _blockers_python(oracle_root)
    rust_kinds = _blockers_rust(rust_root, rust_shim)
    assert python_kinds == rust_kinds == ["no-handoff"]
    assert _probes(tmp_path / "oracle.net") == []
    assert _probes(tmp_path / "rust.net") == []


def test_slot_blockers_still_asks_the_remote_of_an_online_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=False)
    rust_shim = _shim(tmp_path / "rust-bin", tmp_path / "rust.net")
    oracle_shim = _shim(tmp_path / "oracle-bin", tmp_path / "oracle.net")
    monkeypatch.setenv("PATH", f"{oracle_shim}{os.pathsep}{os.environ['PATH']}")
    python_kinds = _blockers_python(oracle_root)
    rust_kinds = _blockers_rust(rust_root, rust_shim)
    assert python_kinds == rust_kinds == ["checkout-unsafe", "no-handoff"]
    assert _probes(tmp_path / "oracle.net") and _probes(tmp_path / "rust.net")


def _python_recover(
    root: Path,
    shim: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    limitation: tuple[str, ...] = (),
) -> int:
    monkeypatch.setenv("PATH", f"{shim}{os.pathsep}{os.environ['PATH']}")
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot=SLOT,
        coordinator_pid=os.getpid(), expected_generation=1,
        recovery_note="coordinator inspected the slot", validation=["checked"],
        limitation=list(limitation), wait_lock=0.0,
    )
    with contextlib.redirect_stdout(io.StringIO()):
        return wrkslots_cli._cmd_recover_unbound_owner(args)


def _rust_recover(
    root: Path, shim: Path, *, limitation: tuple[str, ...] = ()
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env["PATH"] = f"{shim}{os.pathsep}{env['PATH']}"
    argv = [
        str(rust_wrkslotsd()), "recover-unbound-owner", SLOT,
        "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
        "--recovery-note", "coordinator inspected the slot",
        "--validation", "checked", "--machine", "node-a", "--root", str(root),
    ]
    for entry in limitation:
        argv.extend(["--limitation", entry])
    return subprocess.run(
        argv, capture_output=True, text=True, check=False, timeout=900, env=env
    )


def test_offline_recovery_of_an_unbound_slot_makes_no_network_call_and_says_so(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`recover-unbound-owner` reads the same declaration, in both editions."""

    rust_root, oracle_root = _pair(tmp_path, offline=True, owner=False)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    code = _python_recover(
        oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch,
        limitation=("known gap",),
    )
    assert code == 0
    result = _rust_recover(
        rust_root, _shim(tmp_path / "rust-bin", rust_log), limitation=("known gap",)
    )
    assert result.returncode == 0, result.stderr
    assert _probes(oracle_log) == [] and _probes(rust_log) == []
    rust_handoff, oracle_handoff = _handoff(rust_root), _handoff(oracle_root)
    assert rust_handoff == oracle_handoff
    assert rust_handoff["limitations"] == ["known gap", RECOVERY_LIMITATION]
    assert rust_handoff["validation"] == ["checked"]


def test_online_unbound_slot_recovery_still_asks_the_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, offline=False, owner=False)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_recover(oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch)
    assert "ls-remote" in str(caught.value) or "fetch" in str(caught.value)
    result = _rust_recover(rust_root, _shim(tmp_path / "rust-bin", rust_log))
    assert result.returncode == 1, result.stdout
    assert _probes(oracle_log) and set(_probes(oracle_log)) <= {"ls-remote", "fetch"}
    assert _probes(rust_log) and set(_probes(rust_log)) <= {"ls-remote", "fetch"}
    for root in (rust_root, oracle_root):
        document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
        assert document["slots"][0]["handoff"] is None


def test_offline_recovery_still_refuses_a_commit_no_recorded_ref_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The relaxed probe never reads "could not ask" as "published"."""

    rust_root, oracle_root = _pair(tmp_path, offline=True, owner=False)
    rust_log, oracle_log = tmp_path / "rust.net", tmp_path / "oracle.net"
    for root in (rust_root, oracle_root):
        _commit(root, "unpublished offline work")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_recover(oracle_root, _shim(tmp_path / "oracle-bin", oracle_log), monkeypatch)
    result = _rust_recover(rust_root, _shim(tmp_path / "rust-bin", rust_log))
    assert result.returncode == 1, result.stdout
    # Recovery judges the checkout as removal does: the commit is named as
    # unreachable from any remote-tracking ref, in both editions.
    unreachable = "is not reachable from any refs/remotes/origin/* ref"
    assert unreachable in str(caught.value) and unreachable in result.stderr
    assert _probes(oracle_log) == [] and _probes(rust_log) == []
    for root in (rust_root, oracle_root):
        document = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
        assert document["slots"][0]["handoff"] is None
