"""Differential: wrkslotsd recycle against the Python recycle mutation.

#3137 slot recycle, the Rust writer and its recovery. Unlike the
handler-level oracles in the finish and transfer differentials, the
Python side here runs the whole CLI in a subprocess
(``test_recycle.recycle``), because recycle's typed refusal JSON,
its remedy lines and its exit codes are part of the contract the
Rust writer has to match, and only ``cli.main`` renders them.

Paired fixtures come from ``test_recycle`` itself, built with fixed
Git author and committer dates, so the two histories -- seed,
ignore, task, merge -- land on identical commit ids. That makes
the comparisons whole rather than field by field: stdout and stderr
byte for byte once each fixture's own root is named ROOT and the
base ref's moving age is masked, and the
ACTIVE document, the standing journal and the full event log equal
apart from wall-clock stamps, the remote URL digest (the remotes
live at different paths), random operation ids, digests that bind
those stamps, and the writer process's own pid.

The census is the one seam the editions don't share. Python mostly
runs through the census-authority stub, as its own recycle tests
do, while Rust runs the real host census, so these fixtures follow
the remove differential: a distinct-device base, so unrelated host
processes on the pytest tmp device can't refuse the census as
indeterminate, and the session's git stand-in, so a detached git
helper can't look like a slot user. The pane-shell case is the
exception that has to be: the stub ignores the exemption it doesn't
understand, so both editions census the host for real there, and
each census keeps its own refusal dialect for a stranger. Gate
tickets are real in every case that names one, and the host's own
admission directory stays out of the rest, because the strict
check refuses a malformed ticket by design.

Recovery is compared three ways: both editions interrupted at the
same point and recovered by themselves, a Python journal recovered
by Rust, and a Rust journal recovered by Python. A fourth pair
holds the clean to admission's recorded set across new work, a
live process, a gate and a crash during the clean. Rust ``recover``
keeps the established wrkslotsd dialect -- a JSON outcome whose
``message`` is Python's line, refusals as ``wrkslotsd: ...`` at
exit 1 -- so the message and the state are compared, not the
wrapper.

Submodules get one loose pair, because ``.gitmodules`` carries each
fixture's own remote path: the refusals for a missing base commit
and for contents in an unpopulated gitlink have to read the same,
apart from the ids that follow those paths.  Not here, to keep the
shard cost sane: multiple checkouts with named bases, Eden, nested
and embedded repositories, a cache collision, a failed hook, open
commits and the containing-refs sidecar. ``test_recycle.py`` pins
that behaviour in Python; the flat layout is the extra shape this
file carries, because its fixture is cheap. Temporary fixture
registries only: writers are never pointed at a live registry
before the edition cutover.
"""

from __future__ import annotations

import dataclasses
import hashlib
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_lifecycle import (
    checkout,
    command,
    commit_local,
    commit_task,
    control_directory,
    create,
    git,
    make_project,
    mark_owner_dead,
)
from wrkslots.tests.test_recycle import (
    STALE_REF_UPDATED_AT,
    allow_shell_flags,
    assert_stale_base,
    dead_slot_with_cruft,
    dead_slot_with_dirty_hook,
    dead_slot_with_moved_submodule,
    dead_slot_with_nested_vendor,
    ignore,
    journal_path,
    row,
    shell_identity,
    simple_dead_slot,
    stale_unreachable_remote,
)
from wrkslots.tests.test_recycle import recycle as python_recycle
from wrkslots.tests.test_recycle import recover as python_recover

AU_ROOT = Path(__file__).resolve().parents[3]

#: A fixture is (project, source repository, slot checkout).
Fixture = tuple[Path, Path, Path]
Pair = tuple[Fixture, Fixture]


@pytest.fixture(autouse=True)
def _deterministic_git_history(monkeypatch: pytest.MonkeyPatch) -> None:
    """Pin Git's dates so paired fixtures build identical histories."""
    monkeypatch.setenv("GIT_AUTHOR_DATE", "978307200 +0000")
    monkeypatch.setenv("GIT_COMMITTER_DATE", "978307200 +0000")


@pytest.fixture(autouse=True)
def _no_host_gates(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Recycle's gate check is strict, so the host's own tickets stay out.

    A malformed ticket from a real gate on this machine refuses by
    design, in whichever edition happens to read it first. The tests
    that judge gates write their own tickets and pass that directory
    explicitly.
    """
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))


@contextmanager
def _own_fs(tmp_path: Path) -> Iterator[Path]:
    """A fixture base on a different filesystem device than tmp_path.

    The remove differential's rule (#651), for the same reason: the
    real census must not share the tmp device with unrelated host
    processes whose unreadable descriptors would refuse it as
    indeterminate. Production slots are separate filesystem images;
    /dev/shm is the test stand-in, and the base is created
    exclusively because /dev/shm is host-wide.
    """
    shm = Path("/dev/shm")
    if not shm.is_dir() or os.stat(shm).st_dev == os.stat(tmp_path).st_dev:
        pytest.skip(
            "no distinct-device fixture filesystem available: census tests "
            "need e.g. /dev/shm on a different device than the pytest tmp dir"
        )
    base = Path(tempfile.mkdtemp(prefix=f"wrkslots-recycle-{tmp_path.name}-", dir=shm))
    try:
        yield base
    finally:
        shutil.rmtree(base, ignore_errors=True)


def _pair(base: Path, builder: Callable[[Path], Fixture]) -> Pair:
    """(oracle, rust): the same fixture built twice."""
    fixtures = []
    for name in ("oracle", "rust"):
        home = base / name
        home.mkdir()
        fixtures.append(builder(home))
    return fixtures[0], fixtures[1]


def _cruft_fixture(home: Path) -> Fixture:
    project, repository, tree, _landed = dead_slot_with_cruft(home)
    return project, repository, tree


def _live_fixture(home: Path) -> Fixture:
    project, repository, _remote = make_project(home)
    assert create(project).returncode == 0
    return project, repository, checkout(project)


def _live_cruft_fixture(home: Path) -> Fixture:
    """The cruft fixture with its owner still live, for a preflight."""
    project, repository, _remote = make_project(home, cache_globs=("rs/target",))
    ignore(repository, "*.log", "rs/target/", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("old lane log\n")
    (tree / "scratch").mkdir()
    (tree / "scratch" / "notes.txt").write_text("scratch notes\n")
    cache = tree / "rs" / "target" / "debug"
    cache.mkdir(parents=True)
    (cache / "artifact").write_bytes(b"warm cache" * 64)
    return project, repository, tree


def _flat_fixture(home: Path) -> Fixture:
    project, repository, _remote = make_project(home, layout="flat")
    ignore(repository, "*.log")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    (tree / "run.log").write_text("flat log\n")
    mark_owner_dead(project)
    return project, repository, tree


def _provisioned_fixture(home: Path) -> Fixture:
    """A dead slot in strict-provision's shape (#3333).

    Provisioning stays with Python and needs real image mounts, so
    the fixture stands up what it leaves: this slot's cargo
    directory under the configured base, with an artifact in it,
    and the exact ``build-out`` link beside the checkout. The base
    is spelled relative to the project, so the paired
    configurations read the same.
    """

    project, repository, _remote = make_project(home)
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8") + 'build_cache_root: "../targets"\n',
        encoding="utf-8",
    )
    ignore(repository, "*.log", "scratch/")
    assert create(project).returncode == 0
    tree = checkout(project)
    commit_task(repository, tree, "codex/task")
    config = wrkslots_cli._load_config(str(project), "testhost")
    cache = wrkslots_cli._slot_build_cache_root(config, "slot01")
    assert cache is not None
    (cache / "cargo").mkdir(parents=True)
    (cache / "cargo" / "artifact").write_bytes(b"built")
    (tree.parent / "build-out").symlink_to(cache)
    mark_owner_dead(project)
    return project, repository, tree


def _rust_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env["WRKSLOTS_MACHINE"] = "testhost"
    env.pop("WRKSLOTS_TEST_INTERRUPT", None)
    env.pop("WRKSLOTS_TEST_INTERRUPT_HIT", None)
    if extra:
        env.update(extra)
    return env


def _rust(
    project: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), *args, "--root", str(project)],
        cwd=AU_ROOT,
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
        env=_rust_env(env),
    )


def _rust_recycle(
    project: Path,
    *extra: str,
    slot: str = "slot01",
    agent: str = "codex-1",
    to_agent: str = "muse-2",
    generation: int = 1,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    """The Rust twin of ``test_recycle.recycle``, argument for argument."""
    return _rust(
        project,
        "recycle",
        slot,
        "--agent",
        agent,
        "--to-agent",
        to_agent,
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        str(generation),
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        *extra,
        env=env,
    )


def _rust_recover(
    project: Path, *extra: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return _rust(
        project,
        "recover",
        "--coordinator-pid",
        str(os.getpid()),
        "--coordinator-authorized",
        "--slot",
        "slot01",
        *extra,
        env=env,
    )


def _norm(text: str, project: Path) -> str:
    """One fixture's output with its root and the moving clock masked.

    The base ref's age counts from a fixed reflog instant to whenever
    each edition happened to run, so the paired runs can't agree on
    the seconds. The instant itself compares byte for byte, and the
    no-network case holds each age to the window its own run fell in.
    """

    text = text.replace(str(project), "ROOT").replace(str(project.parent), "BASE")
    text = re.sub(r'"base_ref_age_seconds": \d+', '"base_ref_age_seconds": "AGE"', text)
    return re.sub(r", age \d+s\)", ", age AGEs)", text)


_STAMPS = frozenset({"created_at", "heartbeat_at", "recorded_at"})
#: Values that differ by construction, not by behaviour: the remote
#: sits at a different path in each fixture, operation ids are
#: random, and a previous-record digest binds the wall-clock
#: heartbeat. Everything each one binds is compared directly.
_UNCOMPARABLE = frozenset({"remote_url_sha256", "operation_id", "previous_record_sha256"})
_IDENTITY = frozenset({"pid", "start_ticks", "boot_id", "host_id", "cgroup_path"})
#: A recorded pane shell. Each fixture runs its own bash, so the pid
#: and start ticks differ by construction; the boot and the shell
#: image's device and inode still compare, because both editions
#: recorded the same binary on the same host.
_SHELL = frozenset(
    {"pid", "start_ticks", "boot_id", "executable_device", "executable_inode"}
)


def _scrub(value: object, project: Path) -> object:
    """A registry document with only the incidental values masked.

    Identities keep their full weight when they name this test
    process -- the coordinator lease, the dead owner, the recorded
    coordinator -- while the writer subprocess's own pid and start
    ticks are the one identity no two runs can share. Its boot,
    host and cgroup still compare.
    """
    if isinstance(value, str):
        return _norm(value, project)
    if isinstance(value, list):
        return [_scrub(item, project) for item in cast(list[object], value)]
    if isinstance(value, dict):
        document = cast(dict[str, object], value)
        writer = _IDENTITY <= set(document) and document.get("pid") != os.getpid()
        writer = writer or set(document) == _SHELL
        result: dict[str, object] = {}
        for key, item in document.items():
            if key in _STAMPS:
                result[key] = "TIME"
            elif key in _UNCOMPARABLE:
                result[key] = key.upper()
            elif writer and key in {"pid", "start_ticks"}:
                result[key] = "WRITER"
            else:
                result[key] = _scrub(item, project)
        return result
    return value


def _active(project: Path) -> object:
    document: object = json.loads(
        (control_directory(project) / "ACTIVE.testhost.json").read_text()
    )
    return _scrub(document, project)


def _events(project: Path) -> list[object]:
    directory = control_directory(project) / "EVENTS.testhost"
    events: list[object] = []
    for path in sorted(directory.glob("*.json")):
        event: dict[str, object] = json.loads(path.read_text())
        # The chain itself is verified, not compared: each digest
        # binds that fixture's own stamps.
        assert event["sha256"] == wrkslots_cli._event_digest(
            {key: item for key, item in event.items() if key != "sha256"}
        )
        event.pop("sha256")
        event.pop("previous_sha256", None)
        events.append(_scrub(event, project))
    return events


def _journal(project: Path) -> object:
    return _scrub(json.loads(journal_path(project).read_text()), project)


def _salvage(project: Path) -> dict[str, bytes]:
    """Every archived file under the control directory, by name."""
    root = control_directory(project) / "wrkslots-salvage"
    if not root.is_dir():
        return {}
    return {
        str(path.relative_to(root)): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def _assert_same_state(pair: Pair) -> None:
    oracle, rust = pair
    assert _active(rust[0]) == _active(oracle[0])
    assert _events(rust[0]) == _events(oracle[0])
    assert _salvage(rust[0]) == _salvage(oracle[0])


def _same_recycle(
    pair: Pair,
    *extra: str,
    slot: str = "slot01",
    agent: str = "codex-1",
    to_agent: str = "muse-2",
    generation: int = 1,
    env: dict[str, str] | None = None,
) -> tuple[subprocess.CompletedProcess[str], subprocess.CompletedProcess[str]]:
    """Recycle both fixtures and require one outcome, byte for byte."""
    oracle, rust = pair
    expected = python_recycle(
        oracle[0], *extra, slot=slot, agent=agent, to_agent=to_agent,
        generation=generation, env=env,
    )
    result = _rust_recycle(
        rust[0], *extra, slot=slot, agent=agent, to_agent=to_agent,
        generation=generation, env=env,
    )
    assert (
        result.returncode,
        _norm(result.stdout, rust[0]),
        _norm(result.stderr, rust[0]),
    ) == (
        expected.returncode,
        _norm(expected.stdout, oracle[0]),
        _norm(expected.stderr, oracle[0]),
    )
    return expected, result


def _same_refusal(
    pair: Pair,
    refusal_class: str,
    needle: str,
    *extra: str,
    slot: str = "slot01",
    agent: str = "codex-1",
    to_agent: str = "muse-2",
    generation: int = 1,
    env: dict[str, str] | None = None,
) -> None:
    """One typed JSON refusal, identical in both editions, nothing written.

    The needle names which refusal this is, so an earlier refusal
    both editions happen to share can't pass for the intended one.
    """
    before = [_active(fixture[0]) for fixture in pair]
    _expected, result = _same_recycle(
        pair,
        "--json",
        *extra,
        slot=slot,
        agent=agent,
        to_agent=to_agent,
        generation=generation,
        env=env,
    )
    assert result.returncode == 3, result.stdout + result.stderr
    payload: dict[str, object] = json.loads(result.stdout)
    assert payload["status"] == "refused"
    assert payload["refusal_class"] == refusal_class
    assert needle in cast(str, payload["message"]), payload
    assert [_active(fixture[0]) for fixture in pair] == before
    for fixture in pair:
        assert not journal_path(fixture[0]).exists()


def _gate_tickets(base: Path, pair: Pair, folder: str = "runs") -> dict[str, str]:
    """One live gate ticket naming each fixture's tree, in one directory.

    Both tickets name this test process, whose live directory is in
    neither slot, so each edition counts only the ticket whose
    recorded directory is its own slot -- and the refusal, pid
    included, reads the same in both.
    """
    admission = base / "gate-admission"
    directory = admission / folder
    directory.mkdir(parents=True, exist_ok=True)
    for index, fixture in enumerate(pair):
        (directory / f"{index}.json").write_text(
            json.dumps({"pid": os.getpid(), "cwd": str(fixture[2])})
        )
    return {"GATE_ADMISSION_DIR": str(admission)}


def _both_recoveries_refuse(
    pair: Pair, needle: str, env: dict[str, str] | None = None, generation: int = 1
) -> None:
    """Both recoveries refuse for the named reason, journal kept.

    The wrappers keep their established dialects -- Python's typed
    refusal at exit 3, Rust's ``wrkslotsd:`` line at exit 1 -- so the
    shared sentence is what's compared, exactly as the success path
    compares the message.
    """
    oracle, rust = pair
    expected = python_recover(oracle[0], env=env)
    result = _rust_recover(rust[0], env=env)
    assert expected.returncode == 3, expected.stdout + expected.stderr
    assert result.returncode == 1, result.stdout + result.stderr
    assert needle in expected.stderr, expected.stderr
    assert needle in result.stderr, result.stderr
    for fixture in pair:
        assert journal_path(fixture[0]).exists()
        assert row(fixture[0])["generation"] == generation


def _assert_recycled(fixture: Fixture, main: str) -> None:
    """What a finished recycle leaves, whichever edition ran it."""
    project, _repository, tree = fixture
    current = row(project)
    assert current["agent"] == "muse-2"
    assert current["generation"] == 2
    assert current["task"] == "task-next"
    assert current["owner"] is None
    assert current["handoff"] is None
    assert "task_scope" not in current
    assert git(tree, "symbolic-ref", "--short", "HEAD").stdout.strip() == "muse-2/slot01-g2"
    assert git(tree, "rev-parse", "HEAD").stdout.strip() == main
    assert not journal_path(project).exists()


@pytest.mark.git_stand_in
def test_recycle_dry_run_then_json_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _cruft_fixture)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        # The premise of every whole comparison below.
        assert git(oracle[1], "rev-parse", "main").stdout.strip() == main
        old_head = git(rust[2], "rev-parse", "HEAD").stdout.strip()
        cache_bytes = (rust[2] / "rs" / "target" / "debug" / "artifact").read_bytes()
        before = [_active(fixture[0]) for fixture in pair]

        _expected, dry = _same_recycle(pair, "--dry-run", "--json")

        assert dry.returncode == 0, dry.stderr
        manifest: dict[str, object] = json.loads(dry.stdout)
        assert manifest["status"] == "dry-run"
        ignored = cast(dict[str, object], manifest["ignored"])
        assert ignored["count"] == 2
        assert {
            cast(dict[str, object], item)["path"]
            for item in cast(list[object], ignored["files"])
        } == {"run.log", "scratch/notes.txt"}
        assert ignored["archives"] == []
        assert manifest["dry_run"] is True
        assert manifest["preflight"] is False
        assert manifest["owner_state"] == "dead"
        assert manifest["skipped_checks"] == []
        # The exact delete set, collapsed and expanded. The whole
        # document already compared byte for byte, so these name what
        # the clean list has to mean rather than that the two agree:
        # the cache and the provisioned symlink aren't in it, and the
        # file inside the collapsed scratch/ is.
        (dry_checkout,) = cast(list[dict[str, object]], manifest["checkouts"])
        (dry_repo,) = cast(list[dict[str, object]], dry_checkout["repositories"])
        assert dry_repo["clean_list"] == [
            {"path": "run.log", "directory": False},
            {"path": "scratch", "directory": True},
        ]
        assert dry_repo["clean_files"] == [
            {
                "path": "run.log",
                "kind": "file",
                "bytes": len(b"old lane log\n"),
                "sha256": hashlib.sha256(b"old lane log\n").hexdigest(),
            },
            {"path": "scratch", "kind": "directory", "bytes": 0, "sha256": None},
            {
                "path": "scratch/notes.txt",
                "kind": "file",
                "bytes": len(b"scratch notes\n"),
                "sha256": hashlib.sha256(b"scratch notes\n").hexdigest(),
            },
        ]
        # A dry run proves the plan and writes none of it.
        assert [_active(fixture[0]) for fixture in pair] == before
        for fixture in pair:
            assert git(fixture[2], "rev-parse", "HEAD").stdout.strip() == old_head
            assert git(fixture[2], "branch", "--list", "muse-2/slot01-g2").stdout.strip() == ""
            assert (fixture[2] / "run.log").exists()
            assert not journal_path(fixture[0]).exists()
            assert _salvage(fixture[0]) == {}

        _expected, done = _same_recycle(pair, "--json")

        assert done.returncode == 0, done.stderr
        payload: dict[str, object] = json.loads(done.stdout)
        assert payload["status"] == "recycled"
        assert payload["owner_process"] == "unbound"
        assert payload["previous"] == {
            "agent": "codex-1",
            "generation": 1,
            "task": "task-slot01",
        }
        (checkout_payload,) = cast(list[dict[str, object]], payload["checkouts"])
        assert checkout_payload["branch"] == "muse-2/slot01-g2"
        assert checkout_payload["base_sha"] == main
        assert checkout_payload["old_head"] == old_head
        (repository_payload,) = cast(
            list[dict[str, object]], checkout_payload["repositories"]
        )
        assert repository_payload["kept_caches"] == ["rs/target"]
        assert repository_payload["kept_symlinks"] == [
            {"path": "provisioned-link", "target": "seed.txt"}
        ]
        for fixture in pair:
            tree = fixture[2]
            # The cache and the provisioned symlink survived exactly,
            # the cruft left, and the old branch still names its work.
            assert (tree / "rs" / "target" / "debug" / "artifact").read_bytes() == cache_bytes
            assert os.readlink(tree / "provisioned-link") == "seed.txt"
            assert not (tree / "run.log").exists()
            assert not (tree / "scratch").exists()
            assert git(tree, "rev-parse", "codex/task").stdout.strip() == old_head
            _assert_recycled(fixture, main)
            current = cast(list[dict[str, object]], row(fixture[0])["checkouts"])[0]
            assert current["head"] == main
            assert current["start_point"] == main
            assert current["containing_remote_refs"] == []
            provisioned = [
                item["path"]
                for item in cast(list[dict[str, object]], current.get("provisioned", []))
            ]
            assert "provisioned-link" in provisioned
            assert not any("target" in cast(str, path) for path in provisioned)
        # The verified tar and its manifest, name for name and byte
        # for byte (the state comparison below covers both files).
        archives = cast(
            list[dict[str, object]],
            cast(dict[str, object], payload["ignored"])["archives"],
        )
        (archive,) = archives
        tar_path = Path(cast(str, archive["archive_root"])) / cast(str, archive["path"])
        with tarfile.open(tar_path) as tar:
            assert tar.getnames() == ["product/run.log", "product/scratch/notes.txt"]
            member = tar.extractfile("product/run.log")
            assert member is not None and member.read() == b"old lane log\n"
        # The clean manifest rides beside the tar under its fixed
        # name, and the state comparison covers its bytes too.
        assert "testhost/slot01/1/recycle-clean-manifest.json" in _salvage(rust[0])
        # The whole registry: progress journals, the recycled row
        # with its evidence, and the completion.
        _assert_same_state(pair)
        recycled = [
            cast(dict[str, object], event)["payload"]
            for event in _events(rust[0])
            if cast(
                dict[str, object], cast(dict[str, object], event)["payload"]
            ).get("action")
            == "slot-recycled"
        ]
        (event_payload,) = cast(list[dict[str, object]], recycled)
        evidence = cast(dict[str, object], event_payload["evidence"])
        assert evidence["previous_agent"] == "codex-1"
        assert evidence["previous_generation"] == 1
        assert evidence["previous_owner_state"] == "dead"
        assert evidence["coordinator_authorized"] is True
        assert cast(dict[str, object], evidence["accounting"])["unaccounted"] == 0
        (evidence_checkout,) = cast(list[dict[str, object]], evidence["checkouts"])
        assert evidence_checkout["new_branch"] == "muse-2/slot01-g2"
        assert evidence_checkout["old_branch"] == "codex/task"
        assert evidence_checkout["kept_caches"] == ["rs/target"]


@pytest.mark.git_stand_in
def test_recycle_human_text_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _cruft_fixture)
        _expected, dry = _same_recycle(pair, "--dry-run")
        assert dry.returncode == 0, dry.stderr
        assert dry.stdout.startswith("dry-run: would recycle slot=slot01 ")
        assert "    product/run.log 13 bytes\n" in dry.stdout
        assert "    clean product/run.log\n" in dry.stdout
        assert "    clean product/scratch/\n" in dry.stdout
        assert dry.stdout.endswith(
            "dry-run: no archive, journal, branch or row was written\n"
        )
        _expected, done = _same_recycle(pair)
        assert done.returncode == 0, done.stderr
        assert done.stdout.startswith(
            "recycled slot=slot01 agent=muse-2 generation=2 owner=unbound "
        )
        assert "keeping rs/target\n" in done.stdout
        # The hook line rides stderr in both editions.
        assert done.stderr == (
            "post-provision hook 1/1 checkout=product: "
            "ln -sfn seed.txt provisioned-link\n"
        )
        _assert_same_state(pair)


@pytest.mark.git_stand_in
def test_recycle_flat_slot_matches_python(tmp_path: Path) -> None:
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _flat_fixture)
        main = git(pair[1][1], "rev-parse", "main").stdout.strip()
        _expected, done = _same_recycle(pair, "--json")
        assert done.returncode == 0, done.stderr
        for fixture in pair:
            assert not (fixture[2] / "run.log").exists()
            _assert_recycled(fixture, main)
        _assert_same_state(pair)


@pytest.mark.git_stand_in
def test_recycle_a_provisioned_slot_matches_python(tmp_path: Path) -> None:
    # #3333: recycle has no storage census in front of it, so the
    # shared contents check was always the whole question here --
    # but nobody had run it over a provisioned slot, and the copies
    # that did run (the census, the fenced checks) refused the link.
    # The slot survives a recycle, and so do the link and its cache.
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _provisioned_fixture)
        main = git(pair[1][1], "rev-parse", "main").stdout.strip()
        _expected, done = _same_recycle(pair, "--json")
        assert done.returncode == 0, done.stderr
        for fixture in pair:
            _assert_recycled(fixture, main)
            slot_dir = fixture[2].parent
            assert (slot_dir / "build-out").is_symlink()
            artifact = slot_dir / "build-out" / "cargo" / "artifact"
            assert artifact.read_bytes() == b"built"
        _assert_same_state(pair)


def test_recycle_live_and_unbound_owners_match_python(tmp_path: Path) -> None:
    # Neither refusal reaches the census, so this pair needs no
    # distinct device: a live owner and a missing one are judged
    # from the row alone.
    pair = _pair(tmp_path, _live_fixture)
    _same_refusal(pair, "owner", "provably dead")
    for fixture in pair:
        made = create(
            fixture[0], slot="slot02", agent="codex-2", branch="codex/two", bind_owner=False
        )
        assert made.returncode == 0, made.stderr
    _same_refusal(pair, "owner", "no bound owner", slot="slot02", agent="codex-2")


@pytest.mark.git_stand_in
def test_recycle_refusals_match_python(tmp_path: Path) -> None:
    """One pair carries the battery, as Python's own refusal test does.

    Every case runs ``--json``, so the typed class, the remedy and
    the stderr lines all compare, and each refusal leaves ACTIVE
    exactly as it found it. The existing-branch, dirty, untracked
    and unpushed cases pass the real Rust census on their way to
    the accounting; the rest refuse from the row or the arguments.
    """
    with _own_fs(tmp_path) as base:
        pair = _pair(base, simple_dead_slot)
        _same_refusal(pair, "operator", "stale generation", generation=7)
        _same_refusal(pair, "operator", "unknown checkout", "--base", "nope=main")
        _same_refusal(
            pair, "operator", "already has a local branch", "--branch", "product=main"
        )
        for fixture in pair:
            (fixture[2] / "seed.txt").write_text("dirty\n")
        _same_refusal(pair, "operator", "dirty")
        for fixture in pair:
            git(fixture[2], "checkout", "--", "seed.txt")
            (fixture[2] / "untracked.txt").write_text("new work\n")
        _same_refusal(pair, "operator", "untracked")
        for fixture in pair:
            (fixture[2] / "untracked.txt").unlink()
            held = command(fixture[0], "hold", "slot01", "--reason", "inspect")
            assert held.returncode == 0, held.stderr
        _same_refusal(pair, "operator", "is held")
        for fixture in pair:
            assert command(fixture[0], "unhold", "slot01").returncode == 0
            made = create(fixture[0], slot="slot02", agent="muse-2", branch="muse/two")
            assert made.returncode == 0, made.stderr
        _same_refusal(pair, "owner", "already owns slot slot02")
        for fixture in pair:
            made = create(fixture[0], slot="val01", slot_type="validate", branch=None)
            assert made.returncode == 0, made.stderr
        validate_agent = str(row(pair[0][0], "val01")["agent"])
        _same_refusal(
            pair,
            "operator",
            "agent slots only",
            slot="val01",
            agent=validate_agent,
            to_agent="muse-3",
        )
        # Last, because the commit can't be unmade; a fresh target
        # agent steps past the taken-agent refusal above.
        for fixture in pair:
            commit_local(fixture[2], "unpushed.txt", "not pushed\n", "unpushed work")
        _same_refusal(pair, "operator", "unaccounted commits", to_agent="muse-9")


def _recovered_message(result: subprocess.CompletedProcess[str]) -> str:
    """Rust recover's JSON outcome, reduced to the line Python prints."""
    assert result.returncode == 0, result.stdout + result.stderr
    payload: dict[str, object] = json.loads(result.stdout)
    assert payload["outcome"] == "recovered"
    return cast(str, payload["message"])


@pytest.mark.git_stand_in
def test_interrupted_recycle_recovery_matches_python(tmp_path: Path) -> None:
    """Both editions crash after the clean, then recover themselves.

    The standing journals compare whole before either recovery
    runs, which is what makes the cross-edition cases below a
    statement about the journal format rather than about luck.
    """
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _cruft_fixture)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        _expected, interrupted = _same_recycle(
            pair, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-clean"}
        )
        assert interrupted.returncode == 86
        for fixture in pair:
            assert journal_path(fixture[0]).exists()
            # The clean already happened; the branch hasn't moved yet.
            assert not (fixture[2] / "run.log").exists()
            assert (fixture[2] / "rs" / "target" / "debug" / "artifact").exists()
        assert _journal(rust[0]) == _journal(oracle[0])
        journal = cast(dict[str, object], _journal(rust[0]))
        assert journal["kind"] == "recycle"
        assert journal["phase"] == "cleaned"

        expected = python_recover(oracle[0])
        result = _rust_recover(rust[0])

        assert expected.returncode == 0, expected.stderr
        assert _recovered_message(result) == expected.stdout.strip()
        assert result.stderr == expected.stderr
        for fixture in pair:
            _assert_recycled(fixture, main)
            assert os.readlink(fixture[2] / "provisioned-link") == "seed.txt"
        _assert_same_state(pair)
        actions = [
            cast(dict[str, object], cast(dict[str, object], event)["payload"]).get("action")
            for event in _events(rust[0])
        ]
        assert "slot-recycled-by-recovery" in actions


@pytest.mark.git_stand_in
def test_recycle_journals_recover_across_editions(tmp_path: Path) -> None:
    """A Python journal for Rust, a Rust journal for Python.

    The Python side crashes with a hook recorded as running, so
    Rust recovery also has to refuse it until the coordinator
    authorizes another execution with ``--retry-running-hook``.
    """
    with _own_fs(tmp_path) as base:
        home = base / "python-journal"
        home.mkdir()
        fixture = _cruft_fixture(home)
        project, repository, tree = fixture
        main = git(repository, "rev-parse", "main").stdout.strip()
        interrupted = python_recycle(
            project, env={"WRKSLOTS_TEST_INTERRUPT": "during-post-provision-hook"}
        )
        assert interrupted.returncode == 86, interrupted.stderr
        assert journal_path(project).exists()

        refused = _rust_recover(project)
        assert refused.returncode == 1, refused.stdout + refused.stderr
        assert "--retry-running-hook" in refused.stderr
        assert journal_path(project).exists()

        recovered = _rust_recover(project, "--retry-running-hook")
        assert _recovered_message(recovered) == (
            "recovered recycle: slot=slot01 agent=muse-2 generation=2 owner=unbound"
        )
        _assert_recycled(fixture, main)
        assert (tree / "rs" / "target" / "debug" / "artifact").exists()
        assert os.readlink(tree / "provisioned-link") == "seed.txt"
        assert not (tree / "run.log").exists()

        home = base / "rust-journal"
        home.mkdir()
        fixture = _cruft_fixture(home)
        project, repository, tree = fixture
        main = git(repository, "rev-parse", "main").stdout.strip()
        interrupted = _rust_recycle(
            project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"}
        )
        assert interrupted.returncode == 86, interrupted.stderr
        assert journal_path(project).exists()

        recovered_python = python_recover(project)
        assert recovered_python.returncode == 0, recovered_python.stderr
        assert recovered_python.stdout.strip() == (
            "recovered recycle: slot=slot01 agent=muse-2 generation=2 owner=unbound"
        )
        _assert_recycled(fixture, main)
        assert (tree / "rs" / "target" / "debug" / "artifact").exists()
        assert os.readlink(tree / "provisioned-link") == "seed.txt"
        assert not (tree / "run.log").exists()


@pytest.mark.git_stand_in
def test_preflight_live_owner_matches_python(tmp_path: Path) -> None:
    """Everything except owner death and slot use, while the lane lives.

    This test process is the bound owner in both fixtures and a
    sleeper sits in each tree, so a preflight that quietly kept
    either check would refuse. The refusals that remain -- a dirty
    tree, a gate, the flag shapes -- compare byte for byte, gate pid
    included, because both tickets name this process.
    """
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _live_cruft_fixture)
        before = [_active(fixture[0]) for fixture in pair]
        sleepers = [
            subprocess.Popen(["sleep", "3600"], cwd=fixture[2]) for fixture in pair
        ]
        try:
            _expected, done = _same_recycle(pair, "--preflight", "--json")

            assert done.returncode == 0, done.stderr
            payload: dict[str, object] = json.loads(done.stdout)
            assert payload["status"] == "preflight"
            assert payload["dry_run"] is True
            assert payload["preflight"] is True
            assert payload["owner_state"] == "live"
            assert payload["skipped_checks"] == ["owner-death", "slot-use"]
            (checkout_payload,) = cast(list[dict[str, object]], payload["checkouts"])
            (repo,) = cast(list[dict[str, object]], checkout_payload["repositories"])
            assert repo["clean_list"] == [
                {"path": "run.log", "directory": False},
                {"path": "scratch", "directory": True},
            ]
            assert [_active(fixture[0]) for fixture in pair] == before
            for fixture in pair:
                assert not journal_path(fixture[0]).exists()
                assert _salvage(fixture[0]) == {}
                assert (
                    git(fixture[2], "branch", "--list", "muse-2/slot01-g2").stdout.strip()
                    == ""
                )
                assert (fixture[2] / "run.log").exists()

            _expected, human = _same_recycle(pair, "--preflight")
            assert human.returncode == 0, human.stderr
            lines = human.stdout.splitlines()
            assert lines[0].startswith("preflight: would recycle slot=slot01 ")
            assert "    clean product/run.log" in lines
            assert "    clean product/scratch/" in lines
            assert lines[-1] == (
                "preflight: owner death and slot use were not judged; no archive, "
                "journal, branch or row was written"
            )

            # A dry run still wants a dead owner, which is why this mode
            # exists, and the flag shapes refuse before any registry.
            _same_refusal(pair, "owner", "provably dead", "--dry-run")
            _same_refusal(
                pair, "operator", "cannot be combined", "--preflight", "--dry-run"
            )
            _same_refusal(pair, "operator", "must be given together", "--allow-shell-pid", "7")
            _same_refusal(
                pair,
                "operator",
                "does not name one process generation",
                "--allow-shell-pid",
                "7",
                "--allow-shell-start-ticks",
                "11",
                "--allow-shell-boot-id",
                "123E4567-E89B-12D3-A456-426614174000",
                "--allow-shell-executable-device",
                "3",
                "--allow-shell-executable-inode",
                "5",
            )

            # What a coordinator needs to hear now, not after the exit.
            for fixture in pair:
                (fixture[2] / "seed.txt").write_text("dirty\n")
            _same_refusal(pair, "operator", "dirty", "--preflight")
            for fixture in pair:
                git(fixture[2], "checkout", "--", "seed.txt")
            _same_refusal(
                pair,
                "busy",
                f"slot slot01 has a gate running (pid {os.getpid()})",
                "--preflight",
                env=_gate_tickets(base, pair),
            )
        finally:
            for sleeper in sleepers:
                sleeper.kill()
                sleeper.wait()



@pytest.mark.git_stand_in
def test_recycle_does_no_network_and_matches_python(tmp_path: Path) -> None:
    """#3137: a stale local base, a missing remote, and one manifest.

    Each remote moves past its slot and then disappears, so an
    edition that still fetched would fail outright and one that
    reached the remote would take the newer base. Preflight, a dry
    run and the real recycle compare byte for byte apart from the
    moving age, and finish afterwards still tries its fetch in both
    editions and refuses on the same missing remote.
    """

    with _own_fs(tmp_path) as base:
        pair = _pair(base, _live_cruft_fixture)
        bases = [
            stale_unreachable_remote(fixture[0].parent, fixture[2], fixture[0].parent / "remote.git")
            for fixture in pair
        ]
        assert bases[0] == bases[1]
        local, remote_only = bases[0]
        assert local != remote_only

        before = time.time()
        _expected, preflight = _same_recycle(pair, "--preflight", "--json")
        after = time.time()
        assert preflight.returncode == 0, preflight.stderr
        payload: dict[str, object] = json.loads(preflight.stdout)
        assert payload["status"] == "preflight"
        assert cast(dict[str, object], payload["accounting"])["unaccounted"] == 0
        (entry,) = cast(list[dict[str, object]], payload["checkouts"])
        assert_stale_base(entry, local, before, after)

        _expected, human = _same_recycle(pair, "--preflight")
        assert human.returncode == 0, human.stderr
        assert (
            f"muse-2/slot01-g2@{local} (refs/remotes/origin/main, "
            f"ref updated {STALE_REF_UPDATED_AT}, age " in human.stdout
        ), human.stdout

        for fixture in pair:
            mark_owner_dead(fixture[0])
        before = time.time()
        _expected, dry = _same_recycle(pair, "--dry-run", "--json")
        after = time.time()
        assert dry.returncode == 0, dry.stderr
        (entry,) = cast(list[dict[str, object]], json.loads(dry.stdout)["checkouts"])
        assert_stale_base(entry, local, before, after)
        # A bare commit has no ref to age in either edition.
        _expected, bare = _same_recycle(
            pair, "--dry-run", "--json", "--base", f"product={local}"
        )
        assert bare.returncode == 0, bare.stderr
        (entry,) = cast(list[dict[str, object]], json.loads(bare.stdout)["checkouts"])
        assert entry["base_ref_updated_at"] is None
        assert entry["base_ref_age_seconds"] is None

        _expected, done = _same_recycle(pair, "--json")
        assert done.returncode == 0, done.stderr
        for fixture in pair:
            _assert_recycled(fixture, local)
            assert not (fixture[2] / "remote-only.txt").exists()
        _assert_same_state(pair)

        # Finish keeps its fetch, whichever edition runs it.
        for fixture in pair:
            adopted = command(
                fixture[0],
                "adopt",
                "slot01",
                "--agent",
                "muse-2",
                "--owner-pid",
                str(os.getpid()),
                "--expected-generation",
                "2",
            )
            assert adopted.returncode == 0, adopted.stderr
        finish_args = (
            "finish",
            "slot01",
            "--agent",
            "muse-2",
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "2",
            "--validation",
            "pytest",
            "--archive-ignored",
        )
        finished = [command(pair[0][0], *finish_args), _rust(pair[1][0], *finish_args)]
        for result in finished:
            assert result.returncode != 0, result.stdout + result.stderr
            assert "ls-remote" in result.stdout + result.stderr, (
                result.stdout + result.stderr
            )

@pytest.mark.git_stand_in
def test_recovery_refuses_what_arrived_after_admission(tmp_path: Path) -> None:
    """The journal holds the clean to admission's set, in both editions.

    One pair carries the sequence: new work, an edited archive and a
    dirty tracked file at ``prepared``, a live process and a queued
    gate, a crash during the clean itself, where the missing cruft is
    the clean's own work and new work still refuses, a crash after
    the switch, a crash after every hook completed, and a crash after
    ACTIVE itself landed, where work left in the tree refuses against
    the journaled snapshot instead of becoming provisioning output.
    A second pair fails its hook, whose automatic retry gets exactly
    the tree the failed step left and nothing else. Python
    runs its census stub here and Rust the real census, so the live
    process case names each fixture's own sleeper; every other
    sentence is shared exactly.
    """
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _cruft_fixture)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        _expected, interrupted = _same_recycle(
            pair, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"}
        )
        assert interrupted.returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        journal = cast(dict[str, object], _journal(rust[0]))
        assert journal["phase"] == "prepared"
        assert journal["allowed_shell"] is None
        receipt = cast(dict[str, object], journal["clean_manifest"])
        assert set(receipt) == {"archive_root", "path", "bytes", "sha256", "count"}
        assert receipt["count"] == 3
        assert _salvage(rust[0]) == _salvage(oracle[0])

        preserved = (
            "; the recycle journal is preserved and nothing was cleaned by this run. "
            "remedy: preserve or remove the named path, then run 'wrkslots recover'"
        )
        # A file inside the collapsed scratch/ doesn't move the
        # collapsed list; the expanded records are what catch it.
        for fixture in pair:
            (fixture[2] / "scratch" / "new.txt").write_text("late work\n")
        _both_recoveries_refuse(
            pair,
            "checkout product changed after recycle admission: "
            f"scratch/new.txt appeared{preserved}",
        )
        for fixture in pair:
            (fixture[2] / "scratch" / "new.txt").unlink()
            with (fixture[2] / "run.log").open("a") as handle:
                handle.write("a tail no tar holds\n")
        _both_recoveries_refuse(
            pair,
            "checkout product changed after recycle admission: "
            f"run.log changed{preserved}",
        )
        for fixture in pair:
            (fixture[2] / "run.log").write_text("old lane log\n")
            (fixture[2] / "seed.txt").write_text("dirty after admission\n")
        _both_recoveries_refuse(
            pair,
            "the recycle journal is preserved and nothing was cleaned by this run. "
            "remedy: restore the checkout, then run 'wrkslots recover'",
        )
        for fixture in pair:
            git(fixture[2], "checkout", "--", "seed.txt")
            # Nothing was cleaned by any of those runs.
            assert (fixture[2] / "scratch" / "notes.txt").exists()
            assert (fixture[2] / "run.log").read_text() == "old lane log\n"

        sleepers = [
            subprocess.Popen(["sleep", "3600"], cwd=fixture[2]) for fixture in pair
        ]
        try:
            expected = python_recover(oracle[0])
            result = _rust_recover(rust[0])
            assert expected.returncode == 3, expected.stdout + expected.stderr
            assert result.returncode == 1, result.stdout + result.stderr
            assert f"live process {sleepers[0].pid}" in expected.stderr
            assert f"live process {sleepers[1].pid}" in result.stderr
        finally:
            for sleeper in sleepers:
                sleeper.kill()
                sleeper.wait()
        _both_recoveries_refuse(
            pair,
            f"slot slot01 has a gate queued (pid {os.getpid()}); the recycle journal "
            "is preserved and nothing was cleaned by this run. remedy: wait for "
            "the gate to finish, then run 'wrkslots recover'",
            env=_gate_tickets(base, pair, folder="queue"),
        )

        # The clean starts and the run dies inside it. From here the
        # recorded cruft may be missing, because the clean removed it.
        interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-clean-one"}
        assert python_recover(oracle[0], env=interrupt).returncode == 86
        assert _rust_recover(rust[0], env=interrupt).returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        assert cast(dict[str, object], _journal(rust[0]))["phase"] == "cleaning"
        for fixture in pair:
            assert not (fixture[2] / "run.log").exists()
            (fixture[2] / "late.txt").write_text("appeared during the clean\n")
        _both_recoveries_refuse(
            pair,
            "checkout product changed after recycle admission: "
            f"late.txt appeared{preserved}",
        )
        for fixture in pair:
            (fixture[2] / "late.txt").unlink()

        # The switch lands and the run dies before any hook.  Work left
        # in the switched tree isn't provisioning output, whichever
        # shape it takes, and the journal stays for the clean tree.
        interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-switch"}
        assert python_recover(oracle[0], env=interrupt).returncode == 86
        assert _rust_recover(rust[0], env=interrupt).returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        assert cast(dict[str, object], _journal(rust[0]))["phase"] == "switched"
        switched = (
            "; the recycle journal is preserved and nothing was cleaned or "
            "provisioned by this run. remedy: preserve or remove the named "
            "path, then run 'wrkslots recover'"
        )
        for name in ("untracked.txt", "late.log"):
            for fixture in pair:
                (fixture[2] / name).write_text("left after the crash\n")
            _both_recoveries_refuse(
                pair,
                f"checkout product holds {name} after the recycle switch, "
                "before any post-provision hook ran for it; recovery won't "
                f"snapshot work it didn't provision{switched}",
            )
            for fixture in pair:
                (fixture[2] / name).unlink()
        for fixture in pair:
            (fixture[2] / "empty").mkdir()
        _both_recoveries_refuse(
            pair, "checkout product holds empty after the recycle switch"
        )
        for fixture in pair:
            (fixture[2] / "empty").rmdir()
            (fixture[2] / "seed.txt").write_text("dirty after the switch\n")
        _both_recoveries_refuse(
            pair, "checkout product has a tracked change after the recycle switch"
        )
        for fixture in pair:
            git(fixture[2], "checkout", "--", "seed.txt")

        # Every hook completes and the run dies there, where no
        # inspection flag is needed.  The journals comparing whole is
        # the snapshot format agreeing across editions, and work that
        # arrives now refuses against it in the same words.
        interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-hooks"}
        assert python_recover(oracle[0], env=interrupt).returncode == 86
        assert _rust_recover(rust[0], env=interrupt).returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        journal = cast(dict[str, object], _journal(rust[0]))
        assert journal["hook_failure"] is None
        assert [
            cast(dict[str, object], item)["checkout"]
            for item in cast(list[object], journal["provisioning_snapshots"])
        ] == ["product"]
        snapshot_refusal = (
            "checkout product changed after its provisioning was journaled: "
            "{detail}; recovery won't snapshot or publish work it didn't "
            "provision; the recycle journal is preserved and nothing was cleaned "
            "or provisioned by this run. remedy: preserve or remove the named "
            "path, or restore it exactly, then run 'wrkslots recover'"
        )
        for name in ("late.txt", "late.log"):
            for fixture in pair:
                (fixture[2] / name).write_text("left after the hooks\n")
            _both_recoveries_refuse(
                pair, snapshot_refusal.format(detail=f"{name} appeared")
            )
            for fixture in pair:
                (fixture[2] / name).unlink()
        for fixture in pair:
            (fixture[2] / "empty").mkdir()
        _both_recoveries_refuse(pair, snapshot_refusal.format(detail="empty appeared"))
        for fixture in pair:
            (fixture[2] / "empty").rmdir()
            (fixture[2] / "seed.txt").write_text("dirty after the hooks\n")
        _both_recoveries_refuse(
            pair, snapshot_refusal.format(detail="seed.txt has a tracked change")
        )
        for fixture in pair:
            git(fixture[2], "checkout", "--", "seed.txt")

        # ACTIVE lands and the run dies before the journal clears.
        # Final verification still runs, so the durable row publishes
        # only the tree its snapshot records.
        interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-active-write"}
        assert python_recover(oracle[0], env=interrupt).returncode == 86
        assert _rust_recover(rust[0], env=interrupt).returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        for fixture in pair:
            assert row(fixture[0])["generation"] == 2
            (fixture[2] / "late.txt").write_text("left after ACTIVE\n")
        _both_recoveries_refuse(
            pair, snapshot_refusal.format(detail="late.txt appeared"), generation=2
        )
        for fixture in pair:
            (fixture[2] / "late.txt").unlink()

        expected = python_recover(oracle[0])
        result = _rust_recover(rust[0])
        assert expected.returncode == 0, expected.stderr
        assert _recovered_message(result) == expected.stdout.strip()
        for fixture in pair:
            _assert_recycled(fixture, main)
            assert os.readlink(fixture[2] / "provisioned-link") == "seed.txt"
            assert (fixture[2] / "rs" / "target" / "debug" / "artifact").exists()
        _assert_same_state(pair)

        # A failed hook retries on its own, so its journaled tree is
        # the only inspection there is.
        def armed_fixture(home: Path) -> Fixture:
            project, repository, _remote = make_project(
                home,
                post_provision_hooks=(
                    "printf 'hook output\\n' > hook-output.txt; "
                    'test ! -f "$WRKSLOTS_PROJECT_ROOT/hook-armed"',
                ),
            )
            assert create(project).returncode == 0
            tree = checkout(project)
            commit_task(repository, tree, "codex/task")
            mark_owner_dead(project)
            (project / "hook-armed").write_text("fail the recycle hook\n")
            return project, repository, tree

        failed_base = base / "failed-hook"
        failed_base.mkdir()
        pair = _pair(failed_base, armed_fixture)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        _expected, refused = _same_recycle(pair)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert _journal(rust[0]) == _journal(oracle[0])
        journal = cast(dict[str, object], _journal(rust[0]))
        assert cast(dict[str, object], journal["hook_failure"])["status"] == "failed"
        for fixture in pair:
            (fixture[0] / "hook-armed").unlink()
            (fixture[2] / "late.txt").write_text("left beside the failed hook\n")
        _both_recoveries_refuse(
            pair, snapshot_refusal.format(detail="late.txt appeared")
        )
        for fixture in pair:
            (fixture[2] / "late.txt").unlink()
            (fixture[2] / "hook-output.txt").write_text("edited by somebody else\n")
        _both_recoveries_refuse(
            pair, snapshot_refusal.format(detail="hook-output.txt changed")
        )
        for fixture in pair:
            (fixture[2] / "hook-output.txt").write_text("hook output\n")
        expected = python_recover(oracle[0])
        result = _rust_recover(rust[0])
        assert expected.returncode == 0, expected.stderr
        assert _recovered_message(result) == expected.stdout.strip()
        for fixture in pair:
            _assert_recycled(fixture, main)
        _assert_same_state(pair)


@pytest.mark.git_stand_in
def test_pane_shell_exemption_with_the_real_census(tmp_path: Path) -> None:
    """A real bash sits in each slot, and neither census is stubbed.

    This is the ordinary replace the review found unproved: the
    harness died and its boxed pane shell didn't. A stale generation
    refuses at admission in the same words, a stranger behind the
    exemption still refuses in each edition's census dialect, and
    then the recorded shell carries both runs through the journal
    into recovery, which needs no flag of its own.
    """
    with _own_fs(tmp_path) as base:
        pair = _pair(base, _cruft_fixture)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        shells = [
            subprocess.Popen(
                ["/bin/bash"],
                cwd=fixture[2],
                stdin=subprocess.PIPE,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for fixture in pair
        ]
        try:
            identities = [shell_identity(shell.pid) for shell in shells]
            flags = [allow_shell_flags(identity) for identity in identities]

            # The same shell, one tick later, is another generation.
            stale = [
                allow_shell_flags(
                    dataclasses.replace(
                        identity, start_ticks=identity.start_ticks + 1
                    )
                )
                for identity in identities
            ]
            expected = python_recycle(oracle[0], *stale[0], real_census=True)
            result = _rust_recycle(rust[0], *stale[1])
            assert expected.returncode == result.returncode == 3
            for done, shell in ((expected, shells[0]), (result, shells[1])):
                assert (
                    f"the allowed pane shell (pid {shell.pid}) is not the live shell "
                    "generation the caller recorded; state: REFUSED -- nothing "
                    "changed. remedy: capture the pane shell identity again, then "
                    "rerun recycle" in done.stderr
                ), done.stderr

            strangers = [
                subprocess.Popen(["sleep", "3600"], cwd=fixture[2]) for fixture in pair
            ]
            try:
                expected = python_recycle(oracle[0], *flags[0], real_census=True)
                result = _rust_recycle(rust[0], *flags[1])
                assert expected.returncode == 3, expected.stdout + expected.stderr
                assert result.returncode == 3, result.stdout + result.stderr
                assert f"live process {strangers[0].pid}" in expected.stderr
                assert f"live process {strangers[1].pid}" in result.stderr
            finally:
                for stranger in strangers:
                    stranger.kill()
                    stranger.wait()
            for fixture in pair:
                assert not journal_path(fixture[0]).exists()
                assert (fixture[2] / "run.log").exists()

            interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-journal"}
            expected = python_recycle(
                oracle[0], *flags[0], real_census=True, env=interrupt
            )
            result = _rust_recycle(rust[0], *flags[1], env=interrupt)
            assert expected.returncode == result.returncode == 86
            # Each journal records its own shell whole, and the two
            # journals otherwise match.
            for fixture, identity in zip(pair, identities, strict=True):
                journal = json.loads(journal_path(fixture[0]).read_text())
                assert journal["allowed_shell"] == identity.to_obj()
            assert _journal(rust[0]) == _journal(oracle[0])

            expected = python_recover(oracle[0], real_census=True)
            result = _rust_recover(rust[0])
            assert expected.returncode == 0, expected.stdout + expected.stderr
            assert _recovered_message(result) == expected.stdout.strip()
            for fixture, shell in zip(pair, shells, strict=True):
                _assert_recycled(fixture, main)
                assert not (fixture[2] / "run.log").exists()
                assert (fixture[2] / "rs" / "target" / "debug" / "artifact").exists()
                # The shell sat through the clean, as a pane does.
                assert shell.poll() is None
            _assert_same_state(pair)
        finally:
            for shell in shells:
                shell.kill()
                shell.wait()


@pytest.mark.git_stand_in
def test_submodule_objects_and_unpopulated_gitlinks_match_python(
    tmp_path: Path,
) -> None:
    """A preflight predicts a missing submodule commit in both editions.

    The paired histories can't compare byte for byte here, because
    ``.gitmodules`` carries each fixture's own remote path and the
    commit ids follow it.  Each edition therefore runs the same
    sequence and has to refuse in the same words, apart from those
    ids: contents in an unpopulated gitlink, a base gitlink whose
    commit isn't local, and contents left in that gitlink after the
    switch.  Fetching the submodule is the caller's job, and the
    recycle then finishes with the submodule populated again.
    """

    from wrkslots.tests.test_lifecycle import add_recursive_submodules

    with _own_fs(tmp_path) as base:
        for edition in ("oracle", "rust"):
            home = base / edition
            home.mkdir()
            project, repository, _remote = make_project(home)
            add_recursive_submodules(home, project, repository)
            assert create(project).returncode == 0
            tree = checkout(project)
            commit_task(repository, tree, "codex/task")
            component = tree / "component"
            git(component, "submodule", "deinit", "-q", "-f", "leaf")
            leaf = component / "leaf"
            (leaf / "hidden.txt").write_text("invisible to status\n")
            recycle = python_recycle if edition == "oracle" else _rust_recycle
            recover = python_recover if edition == "oracle" else _rust_recover

            refused = recycle(project, "--preflight")
            assert refused.returncode == 3, refused.stdout + refused.stderr
            assert "submodule product/component/leaf is unpopulated" in refused.stderr
            assert "leaf/hidden.txt" in refused.stderr
            assert not journal_path(project).exists()
            (leaf / "hidden.txt").unlink()

            source = repository / "component"
            git(source, "checkout", "-q", "main")
            (source / "fresh.txt").write_text("fresh component\n")
            git(source, "add", "fresh.txt")
            git(source, "commit", "-q", "-m", "fresh component")
            git(source, "push", "-q", "origin", "main")
            git(repository, "add", "component")
            git(repository, "commit", "-q", "-m", "move component")
            git(repository, "push", "-q", "origin", "main")
            refused = recycle(project, "--preflight")
            assert refused.returncode == 3, refused.stdout + refused.stderr
            assert (
                "the recycle base of product/component names submodule commit "
                in refused.stderr
            )
            assert "isn't in that submodule's local object store" in refused.stderr
            assert "fetch the submodules first" in refused.stderr
            assert not journal_path(project).exists()
            git(component, "fetch", "-q", "--all")
            mark_owner_dead(project)

            interrupted = recycle(
                project, env={"WRKSLOTS_TEST_INTERRUPT": "after-recycle-switch"}
            )
            assert interrupted.returncode == 86, interrupted.stderr
            (leaf / "hidden.txt").write_text("left after the crash\n")
            refused = recover(project)
            assert refused.returncode != 0, refused.stdout + refused.stderr
            assert "submodule product/component/leaf is unpopulated" in refused.stderr
            assert journal_path(project).exists()
            (leaf / "hidden.txt").unlink()
            recovered = recover(project)
            assert recovered.returncode == 0, recovered.stdout + recovered.stderr
            assert row(project)["generation"] == 2
            assert (component / "fresh.txt").exists()
            assert (leaf / "leaf.txt").exists()


def test_rust_recycle_refuses_a_worktrees_image(tmp_path: Path) -> None:
    """A project image counts in Rust, not just a per-slot IMAGE.json."""

    from wrkslots.tests.test_lifecycle import update_configuration

    with _own_fs(tmp_path) as base:
        home = base / "rust"
        home.mkdir()
        project, _repository, tree = simple_dead_slot(home)
        update_configuration(
            project,
            worktrees_image={
                "path": "worktrees.img",
                "size_bytes": 2147483648,
                "machines": ["testhost"],
            },
        )
        refused = _rust_recycle(project, "--preflight")
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert "image-backed; recycle stays with the Python edition" in refused.stderr
        assert not journal_path(project).exists()
        assert tree.is_dir()


def test_rust_recycle_refuses_sharing_at_preflight(tmp_path: Path) -> None:
    """Sharing refuses before any write, so a pinned commit can't be late.

    Python proves an unpopulated gitlink's base commit local at
    admission.  Rust doesn't share at all, and this is the whole of
    its equivalent: the preflight refuses while the tree is untouched,
    rather than promising a recycle the real run would turn down.
    """

    from wrkslots.tests.test_lifecycle import update_configuration

    with _own_fs(tmp_path) as base:
        home = base / "rust"
        home.mkdir()
        project, _repository, tree = simple_dead_slot(home)
        (tree / "run.log").write_text("old lane log\n")
        update_configuration(project, share_submodules=True)
        for extra in (("--preflight",), ()):
            refused = _rust_recycle(project, *extra)
            assert refused.returncode == 3, refused.stdout + refused.stderr
            assert "share_submodules is configured" in refused.stderr
            assert "nothing changed" in refused.stderr
        assert not journal_path(project).exists()
        assert row(project)["generation"] == 1
        assert (tree / "run.log").exists()


@pytest.mark.git_stand_in
def test_nested_vendor_journals_recover_across_editions(tmp_path: Path) -> None:
    """`vendor/a/b` beside `vendor/c`, hashed one way in both editions.

    Python's `os.walk` is depth-first and Rust queued directories
    breadth-first, so the same hook output hashed differently and a
    journal one edition wrote stranded in the other, with a remedy
    that told the operator to remove the hook's own tree.  The paired
    journals compare whole at the crash, and then each edition
    recovers the other's journal.
    """

    with _own_fs(tmp_path) as base:
        pair = _pair(base, dead_slot_with_nested_vendor)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        # Not `_same_recycle`: Rust holds its hook notes for the
        # result, so a crash loses a line Python already printed.
        # The journals below are the whole comparison.
        interrupt = {"WRKSLOTS_TEST_INTERRUPT": "after-recycle-hooks"}
        assert python_recycle(oracle[0], env=interrupt).returncode == 86
        assert _rust_recycle(rust[0], env=interrupt).returncode == 86
        assert _journal(rust[0]) == _journal(oracle[0])
        journal = cast(dict[str, object], _journal(rust[0]))
        (snapshot,) = cast(list[dict[str, object]], journal["provisioning_snapshots"])
        (repository,) = cast(list[dict[str, object]], snapshot["repositories"])
        assert "vendor" in [
            cast(dict[str, object], item)["path"]
            for item in cast(list[object], repository["untracked"])
        ]

        # Each edition recovers the journal the other one wrote.
        recovered_rust = _rust_recover(oracle[0])
        recovered_python = python_recover(rust[0])
        assert recovered_python.returncode == 0, recovered_python.stderr
        assert _recovered_message(recovered_rust) == recovered_python.stdout.strip()
        for fixture in pair:
            _assert_recycled(fixture, main)
            assert (fixture[2] / "vendor" / "a" / "b" / "y.txt").read_text() == "y\n"
            assert (fixture[2] / "vendor" / "c" / "z.txt").read_text() == "z\n"
        _assert_same_state(pair)


@pytest.mark.git_stand_in
def test_hook_tracked_change_recovery_matches_python(tmp_path: Path) -> None:
    """A hook rewrites a tracked file; the operator's restore recovers.

    Both editions refuse the dirty tree in the same words, refuse it
    again in recovery rather than resetting it, and still refuse
    work that arrives beside the fix.  The restored file itself is
    the clean state provisioning may publish, so the recycle then
    finishes with the hook still armed.
    """

    with _own_fs(tmp_path) as base:
        pair = _pair(base, dead_slot_with_dirty_hook)
        oracle, rust = pair
        main = git(rust[1], "rev-parse", "main").stdout.strip()
        _expected, refused = _same_recycle(pair)
        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert "is not clean after recycling" in refused.stderr, refused.stderr
        assert "restore the tracked change" in refused.stderr, refused.stderr
        assert _journal(rust[0]) == _journal(oracle[0])

        _both_recoveries_refuse(pair, "is not clean after recycling")
        for fixture in pair:
            assert (fixture[2] / "seed.txt").read_text() == "rewritten by the hook\n"
            git(fixture[2], "checkout", "--", "seed.txt")
            (fixture[2] / "late.txt").write_text("left beside the fix\n")
        _both_recoveries_refuse(pair, "late.txt appeared")
        for fixture in pair:
            (fixture[2] / "late.txt").unlink()

        expected = python_recover(oracle[0])
        result = _rust_recover(rust[0])
        assert expected.returncode == 0, expected.stderr
        assert _recovered_message(result) == expected.stdout.strip()
        for fixture in pair:
            _assert_recycled(fixture, main)
            assert (fixture[2] / "seed.txt").read_text() == "seed\n"
        _assert_same_state(pair)


@pytest.mark.git_stand_in
def test_final_submodule_update_crash_matches_python(tmp_path: Path) -> None:
    """A crash inside the final update resumes in both editions.

    The paired histories can't compare byte for byte, because
    `.gitmodules` carries each fixture's own remote path, so each
    edition runs the same sequence: the hook parks the component at
    its old commit, the crash lands with the final update's move
    done and its snapshot not yet written, work that arrives in the
    window refuses by path, and a plain recovery reruns the update
    and finishes.
    """

    with _own_fs(tmp_path) as base:
        for edition in ("oracle", "rust"):
            home = base / edition
            home.mkdir()
            project, _repository, tree, old, fresh = dead_slot_with_moved_submodule(home)
            recycle = python_recycle if edition == "oracle" else _rust_recycle
            recover = python_recover if edition == "oracle" else _rust_recover

            interrupted = recycle(
                project,
                env={"WRKSLOTS_TEST_INTERRUPT": "during-recycle-submodule-update"},
            )
            assert interrupted.returncode == 86, interrupted.stdout + interrupted.stderr
            journal = json.loads(journal_path(project).read_text())
            assert journal["submodule_update_running"] == "product"
            (snapshot,) = journal["provisioning_snapshots"]
            heads = {item["relative"]: item["head"] for item in snapshot["repositories"]}
            assert heads["component"] == old
            assert git(tree / "component", "rev-parse", "HEAD").stdout.strip() == fresh

            (tree / "component" / "late.txt").write_text("left during the update\n")
            refused = recover(project)
            assert refused.returncode != 0, refused.stdout + refused.stderr
            assert "component/late.txt appeared" in refused.stderr, refused.stderr
            assert journal_path(project).exists() and row(project)["generation"] == 1
            (tree / "component" / "late.txt").unlink()

            recovered = recover(project)
            assert recovered.returncode == 0, recovered.stdout + recovered.stderr
            assert row(project)["generation"] == 2
            assert not journal_path(project).exists()
            assert git(tree / "component", "rev-parse", "HEAD").stdout.strip() == fresh
            assert (tree / "component" / "fresh.txt").read_text() == "fresh component\n"
            assert (tree / "component" / "hook-output.txt").read_text() == "hook output\n"
            assert (tree / "component" / "leaf" / "leaf.txt").exists()
