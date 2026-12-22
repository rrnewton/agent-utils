"""Configurable validation root (#2698 wrkslots-configurable-validate-root).

A fixture project sets ``validate_root`` to a temp directory outside
the project root. Most acceptance items run against a real CLI (a
subprocess, or ``main`` in-process where a fixture must double the
host censuses or record parser); items a temp directory cannot
observe -- a second filesystem, a mount, disk pressure, journal
traversal -- are pinned in-process at the deciding function and say
so. With the key absent the legacy paths stay byte-identical.
"""

from __future__ import annotations

import contextlib
import dataclasses
import json
import os
import shutil
import subprocess
from collections.abc import Callable, Iterator, Mapping, Sequence
from pathlib import Path

import pytest
from wrkslots import imagecmd, slotimage
from wrkslots import cli as wrkslots

from wrkslots.tests.test_lifecycle import (
    _fake_home_mount_records,
    _in_process_main,
    active_slots,
    allow_test_host_for_absent_validate_recovery,
    command,
    control_directory,
    create,
    create_journal_path,
    git,
    make_project,
    prepare_absent_validate_row,
    prepare_dead_validate_slots,
    prepare_result_recorded_frozen_checkout,
    prepare_terminal_validation_record,
    raw_command,
    raw_command_with_census_authority_stub,
    run_absent_validate_recovery,
    run_frozen_validation_batch,
    stub_validate_batch_censuses,
    validation_exclusion_command_arguments,
    write_absent_validate_input,
)


def _set_validate_root(project: Path, root: Path) -> None:
    config_path = project / ".wrkslots.yml"
    document = dict(wrkslots._read_config(config_path))
    document["validate_root"] = str(root)
    document["min_wrkslots_version"] = wrkslots.VALIDATE_ROOT_MIN_VERSION
    wrkslots._write_config(config_path, document)


def _scratch_project(tmp_path: Path) -> tuple[Path, Path]:
    project, _repository, _remote = make_project(tmp_path)
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    return project, scratch


def _scratch_cargo(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, home_mode: int = 0o700
) -> tuple[Path, Path, Path, Path]:
    """A consumer cargo home under a 0700 scratch slot (#2597/#2698).

    The only sticky candidate is missing and ``tmp_path`` is declared
    the mount root, so the same-user verdict judges an explicit chain
    rather than the host's temp ancestors.
    """

    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    project, scratch = _scratch_project(tmp_path)
    # Explicit: _scratch_project inherits the umask, and a 0775
    # ancestor would refuse the same-user route for the wrong reason.
    tmp_path.chmod(0o755)
    scratch.chmod(0o755)
    slot = scratch / "val01"
    slot.mkdir()
    slot.chmod(0o700)  # the consumer guarantee
    target = slot / "cargo-home"
    target.mkdir()
    target.chmod(home_mode)
    (target / "registry.bin").write_text("cache\n", encoding="utf-8")
    record = prepare_terminal_validation_record(
        project, target, field="cargo_home", name="validate-scratch"
    )
    monkeypatch.setattr(
        wrkslots, "_OWNERLESS_VALIDATION_EXCLUSION_ROOTS", (tmp_path / "missing",)
    )
    # The common ancestor, not the project: the scratch root must be
    # under the fake mount too.
    _fake_home_mount_records(monkeypatch, tmp_path)
    monkeypatch.setattr(
        wrkslots,
        "_capture_same_uid_process_path_census",
        lambda paths, **_kwargs: wrkslots._ProcessPathCensus((), ()),
    )
    return project, scratch, target, record


def _fork_interrupt_scratch_cargo(
    project: Path, target: Path, record: Path, boundary: str
) -> Path:
    """Fork the flagged cleanup to one crash boundary; return its journal.

    Forking keeps the monkeypatches (missing sticky root, fake mount,
    empty same-UID census) the in-process resume then relies on.
    """

    argv = validation_exclusion_command_arguments(
        project,
        (
            "recover",
            "--coordinator-pid",
            str(os.getpid()),
            "--ownerless-validate-cargo-home",
            str(target),
            "--completed-record",
            record.relative_to(project).as_posix(),
        ),
        add_coordinator_authorization=True,
    )
    child = os.fork()
    if child == 0:
        os.environ["WRKSLOTS_TEST_INTERRUPT"] = boundary
        try:
            wrkslots.main(argv)
        except BaseException:
            os._exit(255)
        os._exit(0)
    _pid, status = os.waitpid(child, 0)
    assert os.waitstatus_to_exitcode(status) == 86
    journal_path = control_directory(project) / "ACTIVE.testhost.journal"
    assert journal_path.is_file()
    return journal_path


def test_validate_root_config_refusals_are_by_name(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config_path = project / ".wrkslots.yml"

    for bad, fragment in (
        ("relative/root", "configuration.validate_root must be a canonical absolute path"),
        (str(project / "inside"), "configuration.validate_root must live outside the project"),
    ):
        document = dict(wrkslots._read_config(config_path))
        document["validate_root"] = bad
        document["min_wrkslots_version"] = wrkslots.VALIDATE_ROOT_MIN_VERSION
        wrkslots._write_config(config_path, document)
        with pytest.raises(wrkslots.StateError, match="validate_root"):
            wrkslots._load_config(str(project), "testhost")

    # No version floor: refused by name before any scratch row exists.
    document = dict(wrkslots._read_config(config_path))
    document["validate_root"] = str(tmp_path / "scratch-root")
    document.pop("min_wrkslots_version", None)
    wrkslots._write_config(config_path, document)
    with pytest.raises(wrkslots.StateError, match="min_wrkslots_version"):
        wrkslots._load_config(str(project), "testhost")

    # Combined with a worktrees image: refused by name, no precedence.
    document["min_wrkslots_version"] = wrkslots.VALIDATE_ROOT_MIN_VERSION
    document["worktrees_image"] = {"path": "image.img", "size_bytes": 1 << 30}
    wrkslots._write_config(config_path, document)
    with pytest.raises(wrkslots.StateError, match="cannot combine"):
        wrkslots._load_config(str(project), "testhost")


def test_validate_root_paths_and_recovery_targets(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    assert config.validate_root == scratch
    assert wrkslots._validate_slots_directory(config) == scratch
    assert wrkslots._slot_directory(config, "v1", "validate") == scratch / "v1"
    assert wrkslots._slot_directory(config, "a1", "agent") == (
        project / "worktrees" / "a1"
    )
    stored, absolute = wrkslots._checkout_path(config, "v1", "checkout", "validate")
    assert stored == str(scratch / "v1" / "checkout")
    assert absolute == scratch / "v1" / "checkout"
    assert wrkslots._stored_path(config, stored, "checkout path") == absolute
    # Legacy candidates keep resolving beside the configured root.
    candidates = wrkslots._historical_slot_candidates(config, "v1", "validate")
    assert candidates[0] == scratch / "v1"
    assert project / "worktrees" / "validate" / "v1" in candidates

    spelling, target, slot = wrkslots._validation_recovery_target(
        config, str(scratch / "v1" / "checkout"), "checkout"
    )
    assert (spelling, target, slot) == (
        str(scratch / "v1" / "checkout"),
        scratch / "v1" / "checkout",
        ("validate", "v1"),
    )
    spelling, target, slot = wrkslots._validation_recovery_target(
        config, str(scratch / "v1" / "cargo-home"), "cargo-home"
    )
    assert target == scratch / "v1" / "cargo-home"
    assert slot == ("validate", "v1")
    spelling, target, _slot = wrkslots._validation_recovery_target(
        config, str(scratch / "v1" / "checkout"), "frozen-checkout"
    )
    assert target == scratch / "v1" / "checkout"
    with pytest.raises(wrkslots.Refusal, match="outside both validation roots"):
        wrkslots._validation_recovery_target(
            config, str(tmp_path / "elsewhere" / "checkout"), "checkout"
        )
    with pytest.raises(wrkslots.Refusal, match="outside both frozen validation roots"):
        wrkslots._validation_recovery_target(
            config, str(tmp_path / "elsewhere" / "checkout"), "frozen-checkout"
        )


def test_default_paths_stay_byte_identical(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    assert config.validate_root is None
    assert wrkslots._validate_slots_directory(config) == (
        project / "worktrees" / "validate"
    )
    stored, absolute = wrkslots._checkout_path(config, "v1", "product", "validate")
    assert stored == "worktrees/validate/v1/product"
    assert absolute == project / "worktrees" / "validate" / "v1" / "product"


def test_create_status_remove_under_validate_root(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    slot_root = scratch / "slot01"
    slot_root.mkdir(mode=0o700)
    assert oct(slot_root.stat().st_mode & 0o777) == "0o700"
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    tree = scratch / "slot01" / "checkout"
    assert tree.is_dir()
    assert (tree / "seed.txt").is_file()
    rows = active_slots(project)
    assert len(rows) == 1
    row = rows[0]
    assert isinstance(row, dict)
    checkouts = row["checkouts"]
    assert isinstance(checkouts, list)
    assert checkouts[0]["path"] == str(tree)

    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr
    assert str(tree) in status.stdout

    # Consumer-owned cargo home: no finding, no barrier to removal.
    (slot_root / "cargo-home").mkdir()
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr
    assert "cargo-home" not in status.stdout
    config = wrkslots._load_config(str(project), "testhost")
    states, _archives = wrkslots._validate_global_state(config)
    findings = wrkslots._registry_storage_inconsistencies(config, states)
    assert not [item for item in findings if "cargo-home" in item.detail]

    removed = raw_command_with_census_authority_stub(
        project,
        "remove",
        "slot01",
        "--validate-complete",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
    )
    assert removed.returncode == 0, removed.stderr
    assert not slot_root.exists()


def test_ownerless_scratch_cargo_home_journal_replays(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """An interrupted scratch cargo journal decodes and resumes (#2698).

    The journal stores its fenced path absolute; its own reader must
    accept that spelling, or every later mutation wedges. A private
    (0700) scratch home needs no sticky parent (#2597): with the only
    sticky candidate missing, success here is the same-user route,
    and the old guard stop is gone.
    """

    project, scratch, target, record = _scratch_cargo(tmp_path, monkeypatch)
    journal_path = _fork_interrupt_scratch_cargo(
        project, target, record, "after-ownerless-validate-journal"
    )
    journal = json.loads(journal_path.read_text(encoding="utf-8"))
    assert journal["fenced"].startswith(str(scratch))

    # The reader that wedged now decodes its own journal.
    config = wrkslots._load_config(str(project), "testhost")
    _authorization, decoded_target, decoded_fenced, _phase = (
        wrkslots._ownerless_validation_paths(config, journal)
    )
    assert decoded_target == target
    assert decoded_fenced.parent == target.parent

    real_route = wrkslots._validation_exclusion_route
    routes: list[str] = []

    def recording_route(
        config: wrkslots.Config | None,
        fenced: Path,
        active: Path,
        *,
        target_kind: str,
        roots: Sequence[Path] | None = None,
    ) -> str:
        route = real_route(
            config, fenced, active, target_kind=target_kind, roots=roots
        )
        routes.append(route)
        return route

    monkeypatch.setattr(wrkslots, "_validation_exclusion_route", recording_route)
    resumed = _in_process_main(
        project,
        ("recover", "--coordinator-pid", str(os.getpid())),
        coordinator_authorized=False,
    )
    assert resumed.returncode == 0, resumed.stderr
    assert not target.exists()
    assert not journal_path.exists()
    # Prepared scratch journals reach the pre-lock verdict, then the
    # locked path re-judges at the fence; both choose same-user.
    assert routes == ["same-user", "same-user"]


def test_scratch_non_private_cargo_home_refuses_before_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A 0755 scratch home refuses pre-lock, sticky wording intact.

    The slot stays 0700, isolating the consumer guarantee: it
    satisfies one ancestor and nothing else, because the home itself
    must be private. The refusal is the sticky one unchanged, with
    no mention of same-user or 0700.
    """

    project, _scratch, target, record = _scratch_cargo(
        tmp_path, monkeypatch, home_mode=0o755
    )
    journal_path = _fork_interrupt_scratch_cargo(
        project, target, record, "after-ownerless-validate-journal"
    )
    fenced = json.loads(journal_path.read_text(encoding="utf-8"))["fenced"]
    assert isinstance(fenced, str)

    def forbidden_census(*args: object, **kwargs: object) -> object:
        raise AssertionError("census ran before the exclusion verdict")

    monkeypatch.setattr(
        wrkslots, "_capture_same_uid_process_path_census", forbidden_census
    )
    real_locks = wrkslots._mutation_locks
    real_route = wrkslots._validation_exclusion_route
    real_eden_salvage = wrkslots._recover_eden_salvage_before_locks
    events: list[str] = []

    @contextlib.contextmanager
    def tracking_locks(
        config: wrkslots.Config,
        wait_seconds: float,
        *,
        deadline: float | None = None,
        shared: bool = False,
    ) -> Iterator[None]:
        events.append("lock")
        with real_locks(config, wait_seconds, deadline=deadline, shared=shared):
            yield

    def tracking_route(
        config: wrkslots.Config | None,
        fenced_path: Path,
        active: Path,
        *,
        target_kind: str,
        roots: Sequence[Path] | None = None,
    ) -> str:
        events.append("verdict")
        return real_route(
            config, fenced_path, active, target_kind=target_kind, roots=roots
        )

    def tracking_eden_salvage(
        config: wrkslots.Config, *, coordinator: wrkslots.ProcessIdentity
    ) -> None:
        events.append("eden")
        real_eden_salvage(config, coordinator=coordinator)

    monkeypatch.setattr(
        wrkslots, "_recover_eden_salvage_before_locks", tracking_eden_salvage
    )
    monkeypatch.setattr(wrkslots, "_mutation_locks", tracking_locks)
    monkeypatch.setattr(wrkslots, "_validation_exclusion_route", tracking_route)
    refused = _in_process_main(
        project,
        ("recover", "--coordinator-pid", str(os.getpid())),
        coordinator_authorized=False,
    )
    assert refused.returncode == 3, refused.stderr
    # Eden salvage and the verdict both precede any lock (a later
    # lock entry is the post-refusal hold release).
    assert events[:2] == ["eden", "verdict"]
    assert (
        "validation exclusion found no trusted root-owned, same-filesystem "
        f"sticky parent for {fenced} (filesystem device 0:99 (btrfs) "
        f"mounted at {tmp_path}): found 0 qualifying candidates: "
        f"{tmp_path / 'missing'}: not found (no such directory)"
        in refused.stderr
    ), refused.stderr
    # The remedy is rendered separately by main, so a fragment.
    assert (
        f"provision a root-owned 01777 directory on the same filesystem as {fenced}"
        in refused.stderr
    )
    assert target.is_dir()
    assert journal_path.is_file()


def test_scratch_fenced_cargo_home_resumes_same_user(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A fenced scratch journal resumes on the locked path (#2698).

    The scratch-specific bit legacy lacks: absolute fence decode,
    then rename/removal under the configured root. Fenced
    refusal/rollback stays covered in test_lifecycle.
    """

    project, _scratch, target, record = _scratch_cargo(tmp_path, monkeypatch)
    journal_path = _fork_interrupt_scratch_cargo(
        project, target, record, "after-ownerless-validate-path-fence"
    )
    journal = json.loads(journal_path.read_text(encoding="utf-8"))
    assert journal["phase"] == "fenced"
    fenced = Path(journal["fenced"])
    assert fenced.is_absolute()
    assert fenced.is_dir()
    assert not target.exists()
    resumed = _in_process_main(
        project,
        ("recover", "--coordinator-pid", str(os.getpid())),
        coordinator_authorized=False,
    )
    assert resumed.returncode == 0, resumed.stderr
    assert not target.exists()
    assert not fenced.exists()
    assert not journal_path.exists()
    config = wrkslots._load_config(str(project), "testhost")
    removed = [
        event
        for event in wrkslots._load_events(config, "testhost")
        if event.get("kind") == "ownerless-validate-path-removed"
    ]
    assert len(removed) == 1


def test_scratch_sticky_root_is_tried_before_same_user(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Sticky first (#2597): a qualifying parent wins, even non-private.

    Cheaply, without a real sticky e2e: the trusted-root seam returns
    a sentinel and the same-user verdict must never be consulted.
    """

    slot = tmp_path / "scratch-root" / "val01"
    target = slot / "cargo-home"
    target.mkdir(parents=True)
    target.chmod(0o755)
    fenced = slot / (".cargo-home.ownerless-validate." + "a" * 32)

    def sentinel_root(
        _fenced: Path, _roots: Sequence[Path] | None = None
    ) -> tuple[Path, tuple[int, int, int], Path]:
        return tmp_path / "sticky", (1, 2, 3), fenced

    def forbidden_verdict(*args: object, **kwargs: object) -> object:
        raise AssertionError("same-user verdict ran despite a sticky root")

    monkeypatch.setattr(wrkslots, "_trusted_validation_exclusion_root", sentinel_root)
    monkeypatch.setattr(
        wrkslots, "_same_user_private_home_verdict", forbidden_verdict
    )
    assert (
        wrkslots._validation_exclusion_route(
            None, fenced, target, target_kind="cargo-home", roots=(tmp_path / "x",)
        )
        == "root-sticky"
    )


def test_legacy_row_keeps_working_after_key_is_set(tmp_path: Path) -> None:
    """Rollout: a legacy validate row resolves under the legacy root."""

    project, _repository, _remote = make_project(tmp_path)
    legacy = create(project, slot="leg01", slot_type="validate", branch=None)
    assert legacy.returncode == 0, legacy.stderr
    rows = active_slots(project)
    assert isinstance(rows[0], dict)
    assert "validate_root" not in rows[0]
    legacy_tree = project / "worktrees" / "validate" / "leg01" / "product"
    assert legacy_tree.is_dir()

    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr
    assert "worktrees/validate/leg01/product" in status.stdout
    made = create(
        project, slot="val02", slot_type="validate", branch=None,
        checkout_name="checkout",
    )
    assert made.returncode == 0, made.stderr
    assert (scratch / "val02" / "checkout").is_dir()
    removed = raw_command_with_census_authority_stub(
        project,
        "remove",
        "leg01",
        "--validate-complete",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
    )
    assert removed.returncode == 0, removed.stderr
    assert not legacy_tree.exists()


def test_ttl_teardown_and_validate_complete_name_the_guard(tmp_path: Path) -> None:
    """Destructive paths refuse by name after a root change (#2698).

    Validate rows refuse ``--retire-absent-row`` outright, so the
    present-tree removal surface here is ``--validate-complete``;
    slot-blockers carries the same named refusal rather than
    reporting blockers under an incoherent root.
    """

    project, scratch = _scratch_project(tmp_path)
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    tree = scratch / "slot01" / "checkout"
    assert tree.is_dir()
    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)

    refused = command(project, "ttl-teardown", "slot01")
    assert refused.returncode == 3, refused.stderr
    assert "references validation root" in refused.stderr
    assert tree.is_dir()

    blocked = command(project, "slot-blockers", "slot01", "--json")
    assert blocked.returncode == 3, blocked.stderr
    assert "references validation root" in blocked.stderr

    retired = command(
        project,
        "remove",
        "slot01",
        "--validate-complete",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
    )
    assert retired.returncode == 3, retired.stderr
    assert "references validation root" in retired.stderr
    assert tree.is_dir()
    assert [row["slot"] for row in active_slots(project) if isinstance(row, dict)] == [
        "slot01"
    ]


def test_legacy_absent_recovery_sees_the_legacy_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Absent-validate recovery checks the legacy directory, not the new root.

    Dry-run and in-process: the command refuses a machine other than
    the local one, so the test host is doubled as in test_lifecycle.
    """

    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")

    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    legacy_dir = project / "worktrees" / "validate" / "leg01"
    assert legacy_dir.is_dir()
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    config = wrkslots._load_config(str(project), "testhost")
    record = wrkslots._find_record(wrkslots._load_active(config), "leg01")
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    assert (
        run_absent_validate_recovery(
            project, write_absent_validate_input(project, [record]), apply=False
        )
        == 3
    )
    err = capsys.readouterr().err
    assert "still has physical storage" in err, err
    assert str(legacy_dir) in err
    assert legacy_dir.is_dir()


def test_unset_or_change_refuses_while_rows_reference_root(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)
    config = wrkslots._load_config(str(project), "testhost")
    with pytest.raises(wrkslots.Refusal, match="references validation root"):
        wrkslots._validate_global_state(config)


def test_rust_parses_python_scratch_archive_entry(tmp_path: Path) -> None:
    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project, scratch = _scratch_project(tmp_path)
    record: dict[str, object] = {
        "archive_id": "testhost:gone1:1:2026-10-26T02:00:00Z",
        "slot": "gone1",
        "agent": "agent-a",
        "task": "do work",
        "purpose": "testing",
        "slot_type": "validate",
        "machine": "testhost",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "finished_at": "2026-10-26T02:00:00Z",
        "mode": "remove",
        "actor": "coordinator",
        "physical_storage": "removed",
        "validation": ["gate ok"],
        "limitations": [],
        "continuation": "none needed",
        "validate_root": str(scratch),
        "checkouts": [
            {
                "name": "checkout",
                "path": str(scratch / "gone1" / "checkout"),
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": "a" * 40,
                "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main",
                "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }
    archive = {"schema": 2, "machine": "testhost", "revision": 3, "records": [record]}
    (project / "worktrees" / "ARCHIVED.testhost.json").write_text(json.dumps(archive))
    config = wrkslots._load_config(str(project), "testhost")
    expected = wrkslots._archive_to_obj(wrkslots._load_archive_snapshot(config))
    result = subprocess.run(
        [str(rust_wrkslotsd()), "parse-archive", "--root", str(project)],
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
    )
    assert result.returncode == 0, result.stderr
    rust_records = json.loads(result.stdout)["records"]
    assert rust_records[0]["validate_root"] == str(scratch)

    # Recorded under A, read with config B and with the key unset:
    # the entry decodes under its recorded root in both editions.
    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)
    changed = subprocess.run(
        [str(rust_wrkslotsd()), "parse-archive", "--root", str(project)],
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
    )
    assert changed.returncode == 0, changed.stderr
    assert json.loads(changed.stdout) == json.loads(result.stdout)
    assert changed.stderr == ""
    config_path = project / ".wrkslots.yml"
    document = dict(wrkslots._read_config(config_path))
    del document["validate_root"]
    wrkslots._write_config(config_path, document)
    unset = subprocess.run(
        [str(rust_wrkslotsd()), "parse-archive", "--root", str(project)],
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
    )
    assert unset.returncode == 0, unset.stderr
    assert json.loads(unset.stdout) == json.loads(result.stdout)
    assert unset.stderr == ""
    # Reads under B and unset mutated neither archive nor registry.
    assert json.loads(
        (project / "worktrees" / "ARCHIVED.testhost.json").read_text()
    ) == archive
    assert active_slots(project) == []
    expected_records = expected["records"]
    assert isinstance(expected_records, list)
    first = expected_records[0]
    assert isinstance(first, dict)
    first_checkouts = first["checkouts"]
    assert isinstance(first_checkouts, list)
    assert first_checkouts[0]["path"] == str(scratch / "gone1" / "checkout")


def test_classify_reports_scratch_slot_path(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    interrupted = create(
        project,
        slot="val01",
        slot_type="validate",
        branch=None,
        checkout_name="checkout",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-create-worktree"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    classified = raw_command(
        project,
        "classify-create-journals",
        "val02",
        "--slot-type",
        "validate",
        "--agent",
        "validate-2",
        "--format",
        "json",
    )
    assert classified.returncode == 0, classified.stderr
    payload = json.loads(classified.stdout)
    assert payload["requested"]["slot_path"] == str(scratch / "val02")
    journals = payload["journals"]
    assert len(journals) == 1
    assert journals[0]["slot_path"] == str(scratch / "val01")
    paths = [item["path"] for item in journals[0]["checkouts"]]
    assert paths == [str(scratch / "val01" / "checkout")]


def _foreign_record(
    slot: str, slot_type: str, checkout_path: str, validate_root: str | None = None
) -> wrkslots.ActiveRecord:
    identity = wrkslots.ProcessIdentity(
        pid=123,
        start_ticks=456,
        boot_id="aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        host_id="testhost",
        cgroup_path="/user.slice/test.scope",
    )
    return wrkslots.ActiveRecord(
        slot=slot,
        agent="worker",
        task="task",
        purpose="test foreign common",
        slot_type=slot_type,
        machine="testhost",
        generation=1,
        created_at="2026-09-22T00:00:00+00:00",
        heartbeat_at="2026-09-22T00:00:00+00:00",
        heartbeat_ttl_seconds=600,
        owner=identity,
        coordinator_lease=identity,
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots.Checkout(
                name="checkout",
                path=checkout_path,
                repository="repo",
                branch="topic",
                start_point="1" * 40,
                remote="origin",
                remote_url_sha256="2" * 64,
                landed_ref="refs/remotes/origin/main",
                head="3" * 40,
            ),
        ),
        validate_root=validate_root,
    )


def test_common_is_foreign_across_validation_roots(tmp_path: Path) -> None:
    """#2948 containment covers scratch and legacy roots (#2698).

    A configured root is outside ``config.worktrees``, so judging
    only there missed another slot's direct scratch clone; resolving
    the own slot from the configuration likewise made a legacy row's
    own common foreign after the key was set. Real dirs, because the
    verdict realpaths; only the ``.git`` dirs themselves exist, with
    no ``.git`` in an ancestor to answer instead.
    """

    project, scratch = _scratch_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    legacy = project / "worktrees" / "validate"
    commons = {
        "scratch_own": scratch / "val01" / "checkout" / ".git",
        "scratch_other": scratch / "val02" / "checkout" / ".git",
        "legacy_own": legacy / "leg01" / "product" / ".git",
        "legacy_other": legacy / "leg02" / "product" / ".git",
        "upstream": tmp_path / "upstream" / ".git",
    }
    for common in commons.values():
        common.mkdir(parents=True)
    (project / "worktrees" / "agent01" / "product").mkdir(parents=True)
    recorded = _foreign_record(
        "val01", "validate", str(scratch / "val01" / "checkout"), str(scratch)
    )
    legacy_row = _foreign_record(
        "leg01", "validate", "worktrees/validate/leg01/product"
    )
    agent = _foreign_record("agent01", "agent", "worktrees/agent01/product")
    assert wrkslots._common_is_foreign(config, recorded, commons["scratch_other"])
    assert not wrkslots._common_is_foreign(config, recorded, commons["scratch_own"])
    assert wrkslots._common_is_foreign(config, legacy_row, commons["legacy_other"])
    assert not wrkslots._common_is_foreign(config, legacy_row, commons["legacy_own"])
    assert wrkslots._common_is_foreign(config, agent, commons["scratch_other"])
    assert not wrkslots._common_is_foreign(config, recorded, commons["upstream"])


def test_snapshot_config_digest_names_the_validate_root(tmp_path: Path) -> None:
    """The digest key is load-bearing: unset, set, and changed differ."""

    project, _repository, _remote = make_project(tmp_path)
    unset = wrkslots._snapshot_config_digest(
        wrkslots._load_config(str(project), "testhost"), "testhost"
    )
    digests = [unset]
    for name in ("scratch-root", "other-root"):
        root = tmp_path / name
        root.mkdir()
        _set_validate_root(project, root)
        digests.append(
            wrkslots._snapshot_config_digest(
                wrkslots._load_config(str(project), "testhost"), "testhost"
            )
        )
    assert len(set(digests)) == 3


def _rust_env(**extra: str) -> dict[str, str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env["WRKSLOTS_MACHINE"] = "testhost"
    env.update(extra)
    return env


def test_rust_refuses_python_scratch_cargo_journal_like_python(
    tmp_path: Path,
) -> None:
    """Rust decodes a Python scratch journal and refuses it alike.

    Rust once wrote an absolute fenced path its own journal reader
    rejected as non-relative, so a Python scratch journal was
    unresumable there. The home is non-private, so the refusal is
    deterministic whatever the real ancestors are. This does not
    distinguish Rust pre-lock from locked (same wording either way;
    the census is real ``/proc``), and there is deliberately no Rust
    0700 binary success: the binary cannot fake mountinfo, and gate
    temp ancestors make the real same-user verdict
    environment-dependent. Rust same-user acceptance stays pinned by
    its ``same_user_verdict_from_mount`` units, which are
    path-spelling-agnostic.
    """

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project, scratch = _scratch_project(tmp_path)
    slot = scratch / "val01"
    slot.mkdir()
    slot.chmod(0o700)
    target = slot / "cargo-home"
    target.mkdir()
    target.chmod(0o755)
    (target / "registry.bin").write_text("cache\n", encoding="utf-8")
    record = prepare_terminal_validation_record(
        project, target, field="cargo_home", name="validate-scratch"
    )
    interrupted = command(
        project,
        "recover",
        "--coordinator-pid",
        str(os.getpid()),
        "--ownerless-validate-cargo-home",
        str(target),
        "--completed-record",
        record.relative_to(project).as_posix(),
        env={"WRKSLOTS_TEST_INTERRUPT": "after-ownerless-validate-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    journal_path = control_directory(project) / "ACTIVE.testhost.journal"
    fenced = json.loads(journal_path.read_text(encoding="utf-8"))["fenced"]
    missing = tmp_path / "missing"
    result = subprocess.run(
        [
            str(rust_wrkslotsd()),
            "recover",
            "--coordinator-pid",
            str(os.getpid()),
            "--root",
            str(project),
        ],
        cwd=project,
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
        env=_rust_env(WRKSLOTS_TEST_EXCLUSION_ROOTS=str(missing)),
    )
    # Rust refusals exit 1, not Python's 3; the remedy is inlined.
    assert result.returncode == 1, result.stdout + result.stderr
    assert "must be a relative path" not in result.stderr
    assert (
        "validation exclusion found no trusted root-owned, same-filesystem "
        f"sticky parent for {fenced}" in result.stderr
    ), result.stderr
    assert (
        f"found 0 qualifying candidates: {missing}: "
        "not found (no such directory)" in result.stderr
    )
    assert ". remedy: provision a root-owned 01777 directory" in result.stderr
    assert target.is_dir()
    assert journal_path.is_file()


def test_rust_derived_slot_blockers_name_the_guard(tmp_path: Path) -> None:
    """Rust slot-blockers refuses a derived row after a root change.

    Derived, or vacuous: a snapshot-only fixture was already refused
    while parsing, but a validate row created after import is spliced
    raw from the event log and bypassed the guard entirely.
    """

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project, scratch = _scratch_project(tmp_path)
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    assert (scratch / "slot01" / "checkout").is_dir()
    assert (control_directory(project) / "EVENTS.testhost").is_dir()
    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)
    result = subprocess.run(
        [
            str(rust_wrkslotsd()),
            "slot-blockers",
            "slot01",
            "--json",
            "--root",
            str(project),
        ],
        cwd=project,
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
        env=_rust_env(),
    )
    assert result.returncode != 0, result.stdout + result.stderr
    assert "references validation root" in result.stderr, result.stderr


def test_census_sees_both_validation_roots(tmp_path: Path) -> None:
    """Legacy storage stays censused after the key is set (#2698).

    One fixture for all three Python censuses: same-name orphans and
    impostors in each root, a stale legacy Git registration, a direct
    legacy cargo home, and a fenced dot directory, while a claimed
    slot's nested cargo home stays quiet.
    """

    project, repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    made = create(
        project,
        slot="val02",
        slot_type="validate",
        branch=None,
        checkout_name="checkout",
    )
    assert made.returncode == 0, made.stderr
    legacy = project / "worktrees" / "validate"
    (legacy / "leg01" / "cargo-home").mkdir()

    def add(path: Path) -> None:
        subprocess.run(
            ["git", "-C", str(repository), "worktree", "add", "--detach", str(path)],
            check=True,
            capture_output=True,
            text=True,
        )

    add(legacy / "orphan1")
    (scratch / "orphan1").mkdir()
    (scratch / "leg01").mkdir()
    add(scratch / "leg01" / "checkout")
    (legacy / "val02").mkdir()
    (legacy / "validate-cargo-old").mkdir()
    (legacy / ".leg01.fenced.1.abc").mkdir()
    add(legacy / "gone1")
    shutil.rmtree(legacy / "gone1")

    config = wrkslots._load_config(str(project), "testhost")
    states, _archives = wrkslots._validate_global_state(config)
    findings = wrkslots._registry_storage_inconsistencies(config, states)
    directories = {
        finding.detail.split(" exists")[0]
        for finding in findings
        if finding.kind == "directory-without-row"
    }
    assert directories == {
        str(path)
        for path in (
            legacy / "orphan1",
            scratch / "orphan1",
            scratch / "leg01",
            legacy / "val02",
            legacy / "validate-cargo-old",
            legacy / ".leg01.fenced.1.abc",
        )
    }
    registrations = [
        finding
        for finding in findings
        if finding.kind == "git-registration-without-row"
    ]
    for path in (legacy / "orphan1", legacy / "gone1", scratch / "leg01" / "checkout"):
        assert any(str(path) in finding.detail for finding in registrations), path
    impostor = next(
        finding
        for finding in registrations
        if str(scratch / "leg01" / "checkout") in finding.detail
    )
    assert (impostor.scope, impostor.machine) == ("directory", None)

    asserted = wrkslots._assert_registry_storage_consistent(
        config, states, scope_to_target=True
    )
    assert asserted.unexpected.count("validate:orphan1") == 2
    on_disk, others = wrkslots._audit_slot_root_listing(config)
    assert {
        ("validate", legacy / "leg01"),
        ("validate", scratch / "leg01"),
        ("validate", legacy / "orphan1"),
        ("validate", scratch / "orphan1"),
    } <= on_disk
    assert ("validate", legacy / ".leg01.fenced.1.abc") in others

    audited = command(project, "audit", "--format", "json")
    assert audited.returncode == 0, audited.stderr
    payload = json.loads(audited.stdout)
    assert sum(row["slot"] == "orphan1" for row in payload["slots"]) == 2
    # The legacy row plus its scratch impostor.
    assert sum(row["slot"] == "leg01" for row in payload["slots"]) == 2
    registered = next(
        row
        for row in payload["slots"]
        if row["slot"] == "leg01" and row["record_sha256"] is not None
    )
    # Directory-scope strays never extend the row's reasons.
    assert str(scratch / "leg01" / "checkout") not in " ".join(registered["reasons"])
    assert all("_on_disk_path" not in row for row in payload["slots"])


def test_absent_fenced_sibling_uses_the_record_root(tmp_path: Path) -> None:
    """A fence blocks only beside its recorded slot (#2698)."""

    project, repository, _remote = make_project(tmp_path)
    record = prepare_absent_validate_row(
        project, repository, slot="gone", agent="validate-a"
    )
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    config = wrkslots._load_config(str(project), "testhost")
    fence = (
        project
        / "worktrees"
        / "validate"
        / f".gone.fenced.{record.generation}.abc"
    )
    fence.mkdir()
    assert wrkslots._absent_validate_fenced_sibling(config, record) == fence
    with pytest.raises(wrkslots.Refusal, match="possible fenced path"):
        wrkslots._assert_absent_validate_rows_storage(config, (record,))
    fence.rmdir()
    # The other root's same name is a census finding, not this row.
    (scratch / fence.name).mkdir()
    assert wrkslots._absent_validate_fenced_sibling(config, record) is None
    wrkslots._assert_absent_validate_rows_storage(config, (record,))
    scratch_row = _foreign_record(
        "val01", "validate", str(scratch / "val01" / "checkout"), str(scratch)
    )
    (scratch / ".val01.ownerless-validate.abc").mkdir()
    assert wrkslots._absent_validate_fenced_sibling(config, scratch_row) is not None


def test_legacy_ownerless_targets_and_journal_survive_the_key(
    tmp_path: Path,
) -> None:
    """Legacy shapes and a relative journal decode after the key (#2698)."""

    project, _repository, _remote = make_project(tmp_path)
    unset = wrkslots._load_config(str(project), "testhost")
    with pytest.raises(wrkslots.Refusal, match="and unset"):
        wrkslots._validation_recovery_target(
            unset, str(tmp_path / "elsewhere" / "checkout"), "checkout"
        )
    target = project / "worktrees" / "validate" / "validate-cargo-old"
    target.mkdir(parents=True)
    (target / "cache-entry").write_text("x\n", encoding="utf-8")
    record = prepare_terminal_validation_record(project, target, field="cargo_home")
    interrupted = command(
        project,
        "recover",
        "--coordinator-pid",
        str(os.getpid()),
        "--ownerless-validate-cargo-home",
        target.relative_to(project).as_posix(),
        "--completed-record",
        record.relative_to(project).as_posix(),
        env={"WRKSLOTS_TEST_INTERRUPT": "after-ownerless-validate-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    journal = json.loads(
        (control_directory(project) / "ACTIVE.testhost.journal").read_text(
            encoding="utf-8"
        )
    )
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    config = wrkslots._load_config(str(project), "testhost")
    _authorization, decoded, fenced, _phase = wrkslots._ownerless_validation_paths(
        config, journal
    )
    assert decoded == target
    assert fenced.parent == target.parent

    legacy = project / "worktrees" / "validate"
    for raw, kind, slot in (
        ("worktrees/validate/orphan1", "checkout", ("validate", "orphan1")),
        (str(legacy / "orphan1"), "checkout", ("validate", "orphan1")),
        (str(target), "cargo-home", ("validate", "validate-cargo-old")),
        ("ignored/validate/cargo-homes/validate-cargo-x", "cargo-home", None),
        (str(scratch / "v1" / "cargo-home"), "cargo-home", ("validate", "v1")),
    ):
        spelling, path, allowed = wrkslots._validation_recovery_target(
            config, raw, kind
        )
        assert allowed == slot
        if path.is_relative_to(project):
            assert not Path(spelling).is_absolute()
    # Nested shapes were never legacy.
    for raw, kind in (
        ("worktrees/validate/leg01/checkout", "checkout"),
        ("worktrees/validate/leg01/cargo-home", "cargo-home"),
        (str(legacy / "leg01" / "checkout"), "checkout"),
    ):
        with pytest.raises(wrkslots.Refusal):
            wrkslots._validation_recovery_target(config, raw, kind)


def _recover(project: Path, slot: str, *extra: str) -> subprocess.CompletedProcess[str]:
    return command(
        project, "recover", "--coordinator-pid", str(os.getpid()),
        "--slot", slot, *extra,
    )


def _unset_validate_root(project: Path) -> None:
    path = project / ".wrkslots.yml"
    document = dict(wrkslots._read_config(path))
    del document["validate_root"]
    wrkslots._write_config(path, document)


def _interrupt_validate(project: Path, slot: str, boundary: str) -> None:
    result = create(
        project, slot=slot, slot_type="validate", branch=None,
        env={"WRKSLOTS_TEST_INTERRUPT": boundary},
    )
    assert result.returncode == 86, result.stderr


def test_legacy_create_journal_classifies_and_resumes_after_the_key(
    tmp_path: Path,
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    _interrupt_validate(project, "leg01", "after-create-worktree")
    legacy = project / "worktrees" / "validate" / "leg01"
    (legacy / "cargo-home").mkdir()
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    classified = raw_command(
        project, "classify-create-journals", "val02", "--slot-type", "validate",
        "--agent", "validate-2", "--format", "json",
    )
    assert classified.returncode == 0, classified.stderr
    journals = json.loads(classified.stdout)["journals"]
    assert [item["slot_path"] for item in journals] == [str(legacy)]
    # Cache, confinement, dead-mount and quarantine read the same root.
    config = wrkslots._load_config(str(project), "testhost")
    journal = create_journal_path(project, "leg01")
    raw = wrkslots._as_mapping(json.loads(journal.read_text()), "journal")
    cache = wrkslots._cache_slot_for_validated_journal(
        config, wrkslots._ValidatedCacheJournal(journal, raw, "testhost", "leg01")
    )
    assert cache.slot_path == legacy
    assert [item.name for item in cache.checkouts] == ["product"]
    assert wrkslots._create_plan_confined_to_slot(config, raw, "leg01")
    wrkslots._reset_dead_mount_findings()
    wrkslots._record_dead_mount(legacy / "product")
    try:
        assert wrkslots._journal_dead_mount(config, raw) == legacy / "product"
    finally:
        wrkslots._reset_dead_mount_findings()
    artifacts = wrkslots._quarantine_artifacts(
        config, raw, "leg01", "validate", (), ()
    )
    assert artifacts[0]["path"] == str(legacy)

    recovered = _recover(project, "leg01")
    assert recovered.returncode == 0, recovered.stderr
    rows = active_slots(project)
    assert isinstance(rows[0], dict) and "validate_root" not in rows[0]
    assert (legacy / "product").is_dir() and (legacy / "cargo-home").is_dir()
    assert not (scratch / "leg01").exists()


def test_legacy_create_journal_abort_removes_only_legacy(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    _interrupt_validate(project, "leg01", "after-create-worktree")
    legacy = project / "worktrees" / "validate" / "leg01"
    scratch = tmp_path / "scratch-root"
    (scratch / "leg01").mkdir(parents=True)
    marker = scratch / "leg01" / "keep"
    marker.write_text("keep\n", encoding="utf-8")
    _set_validate_root(project, scratch)
    aborted = _recover(project, "leg01", "--abort-create")
    assert aborted.returncode == 0, aborted.stderr
    assert not legacy.exists()
    assert marker.read_text(encoding="utf-8") == "keep\n"


def test_scratch_create_journal_stamps_and_discharges_its_root(
    tmp_path: Path,
) -> None:
    project, scratch = _scratch_project(tmp_path)
    _interrupt_validate(project, "val01", "after-create-worktree")
    recovered = _recover(project, "val01")
    assert recovered.returncode == 0, recovered.stderr
    rows = active_slots(project)
    assert isinstance(rows[0], dict)
    assert rows[0]["validate_root"] == str(scratch)

    durable = tmp_path / "durable"
    durable.mkdir()
    project2, scratch2 = _scratch_project(durable)
    _interrupt_validate(project2, "val01", "after-active-write")
    journal = create_journal_path(project2, "val01")
    assert journal.is_file() and active_slots(project2)
    config2 = wrkslots._load_config(str(project2), "testhost")
    raw = wrkslots._as_mapping(json.loads(journal.read_text()), "journal")
    assert wrkslots._completed_create_record(config2, raw).validate_root == str(
        scratch2
    )
    recovered = _recover(project2, "val01")
    assert recovered.returncode == 0, recovered.stderr
    assert not journal.exists()
    rows = active_slots(project2)
    assert isinstance(rows[0], dict) and rows[0]["validate_root"] == str(scratch2)


def test_scratch_journal_refuses_by_name_after_unset_or_change(
    tmp_path: Path,
) -> None:
    project, scratch = _scratch_project(tmp_path)
    _interrupt_validate(project, "val01", "after-create-worktree")
    tree = scratch / "val01" / "product"
    _unset_validate_root(project)
    for current in (None, tmp_path / "other-root"):
        if current is not None:
            current.mkdir()
            _set_validate_root(project, current)
        refused = _recover(project, "val01")
        assert refused.returncode == 3, refused.stderr
        expected = (
            "create journal destination for product does not match slot val01 "
            f"under legacy {project / 'worktrees' / 'validate'} or configured "
            f"validate_root {current or 'unset'}: {str(tree)!r}; restore the "
            "validate_root the journal was created under, or repair the journal"
        )
        assert expected in refused.stderr, refused.stderr
        assert tree.is_dir()
        assert create_journal_path(project, "val01").is_file()


def _planned(name: str, destination: str) -> wrkslots.PlannedCheckout:
    return wrkslots.PlannedCheckout(
        name=name, destination=destination, repository="repo", branch="topic",
        start_point="1" * 40, remote="origin", remote_url_sha256="2" * 64,
        landed_ref="refs/remotes/origin/main",
    )


def test_create_journal_derivation_is_exact(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    legacy = project / "worktrees" / "validate"
    assert wrkslots._validate_bases(config) == (legacy, scratch)
    mixed = (
        _planned("a", "worktrees/validate/val01/a"),
        _planned("b", str(scratch / "val01" / "b")),
    )
    assert wrkslots._create_journal_slot(config, "val01", "validate", mixed) is None
    assert wrkslots._create_journal_slot(config, "val01", "validate", ()) is None
    flat = (_planned("a", "worktrees/validate/val01"),)
    assert wrkslots._create_journal_slot(
        config, "val01", "validate", flat, layout="flat"
    ) == (legacy / "val01", None)
    assert wrkslots._create_journal_slot(
        config, "val01", "validate", (_planned("a", str(scratch / "val01")),),
        layout="flat",
    ) == (scratch / "val01", str(scratch))


def test_legacy_flat_validate_row_after_the_key(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path, layout="flat")
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    config = wrkslots._load_config(str(project), "testhost")
    record = wrkslots._find_record(wrkslots._load_active(config), "leg01")
    assert wrkslots._assert_slot_contents(config, record) == (
        project / "worktrees" / "validate" / "leg01"
    )
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr


def test_legacy_eden_paths_and_journal_after_the_key(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)
    mounts = tmp_path / "eden-mounts"
    config = dataclasses.replace(
        wrkslots._load_config(str(project), "testhost"), eden_mount_root=mounts
    )
    legacy = project / "worktrees" / "validate" / "leg01"
    mount = mounts / "validate" / "leg01"
    checkout = dataclasses.replace(
        _foreign_record("leg01", "validate", str(mount)).checkouts[0],
        name="main", repository="/backing/repo", vcs="eden",
    )
    record = dataclasses.replace(
        _foreign_record("leg01", "validate", str(mount)), checkouts=(checkout,)
    )
    slot_path = wrkslots._record_slot_directory(config, record)
    assert slot_path == legacy
    assert wrkslots._eden_draft_ledger_path(config, checkout, slot_path) == (
        legacy / ".eden-state" / "wrkslots-drafts" / "main.json"
    )
    calls: list[list[str]] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(list(argv))
        if argv[0] == "eden":
            return 0, json.dumps({
                "mount": str(mount), "state_dir": str(legacy / ".eden-state"),
                "backing_repo": "/backing/repo",
                "checked_out_revision": "1" * 40,
            }), ""
        return 0, "", ""

    wrkslots._assert_eden_checkout_safe(
        config, checkout, runner=runner, slot_path=slot_path
    )
    assert calls[0][2] == str(legacy / ".eden-state")
    (legacy / ".eden-state").mkdir(parents=True)
    (scratch / "val02" / ".eden-state").mkdir(parents=True)
    known = wrkslots._eden_known_config_dirs(config)
    assert str(legacy / ".eden-state") in known
    assert str(scratch / "val02" / ".eden-state") in known
    # Slots layout, where legacy is no part of the agent root.
    assert wrkslots._eden_backing_doctor_findings(
        dataclasses.replace(config, worktrees=project / "worktrees" / "slots"),
        (wrkslots.ActiveState("testhost", 1, (dataclasses.replace(
            record,
            checkouts=(dataclasses.replace(
                checkout, repository=str(legacy.parent / "backing")
            ),),
        ),)),),
    ) == [{
        "kind": "eden-backing", "scope": "operational", "slot": "leg01",
        "slot_type": None, "machine": "testhost", "checkout": "main",
        "detail": (
            f"Eden backing repository {legacy.parent / 'backing'} lives "
            "inside slot storage; backings belong outside slots (host "
            "store or the in-image .eden-backing root)"
        ),
        "remedy": "inspect the named condition; diagnosis alone "
        "authorizes no mutation",
    }]

    def payload(path: Path) -> dict[str, object]:
        config_dir = str(path / ".eden-state")
        return {
            "schema": wrkslots.SCHEMA, "kind": "create-eden",
            "machine": "testhost", "slot": "leg01", "agent": "worker",
            "task": "task", "purpose": "test", "slot_type": "validate",
            "created_at": "2026-09-22T00:00:00+00:00",
            "heartbeat_at": "2026-09-22T00:00:00+00:00",
            "heartbeat_ttl_seconds": config.heartbeat_ttl_seconds,
            "owner": wrkslots._identity_to_obj(record.owner),
            "coordinator_lease": wrkslots._identity_to_obj(record.coordinator_lease),
            "operation_id": "a" * 32,
            "eden": {
                "checkout_name": "main", "backing": "/backing/repo",
                "requested_rev": None, "slot_path": str(path),
                "config_dir": config_dir, "mount": str(mount),
                "unit": wrkslots._edenfs_unit_name(config_dir),
                "phase": "provisioning", "detail": None,
                "in_slot_targets": [], "derived_targets": [],
            },
        }

    fields = wrkslots._parse_eden_create_journal(config, payload(legacy))
    assert fields.slot_path == legacy
    assert wrkslots._eden_record_matches_journal(config, record, fields)
    other_root = dataclasses.replace(record, validate_root=str(scratch))
    assert not wrkslots._eden_record_matches_journal(config, other_root, fields)
    changed = dataclasses.replace(config, validate_root=tmp_path / "other")
    with pytest.raises(wrkslots.StateError, match="restore the validate_root"):
        wrkslots._parse_eden_create_journal(changed, payload(scratch / "leg01"))


def test_legacy_cache_dead_anchor_and_image_helpers(tmp_path: Path) -> None:
    """Exact paths beside a same-name scratch impostor (#2698).

    The anchor is unit-only: both tmp roots share a filesystem, so a
    cross-boot end-to-end run could not observe the bug.
    """

    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    legacy = project / "worktrees" / "validate"
    scratch = tmp_path / "scratch-root"
    (scratch / "leg01").mkdir(parents=True)
    _set_validate_root(project, scratch)
    config = wrkslots._load_config(str(project), "testhost")
    record = wrkslots._find_record(wrkslots._load_active(config), "leg01")

    finish = wrkslots._cache_slot_for_validated_journal(
        config,
        wrkslots._ValidatedCacheJournal(
            tmp_path / "finish.journal",
            {"kind": "finish", "record": wrkslots._record_to_obj(record),
             "removed": []},
            "testhost", "leg01",
        ),
    )
    assert finish.slot_path == legacy / "leg01"
    # Root of the journal-derived slot, not a hand-supplied path.
    assert wrkslots._cache_slot_root(config, finish) == legacy / "leg01"
    assert [item.name for item in finish.checkouts] == ["product"]
    assert wrkslots._dead_mount_owner(config, (), legacy / "leg01" / "product") == "leg01"
    assert wrkslots._cleanup_fs_anchor(
        config, legacy / ".leg01.fenced.1.x"
    ) == legacy
    assert wrkslots._cleanup_fs_anchor(
        config, scratch / ".val01.fenced.1.x"
    ) == scratch

    directory = config.control / "slot-images" / "validate" / "leg01"
    slotimage._check_location(directory, "validate", "leg01", legacy / "leg01")
    slotimage._check_location(
        directory, "validate", "leg01", legacy / ".leg01.fenced.1.x"
    )
    slotimage._check_location(directory, "validate", "leg01", scratch / "leg01")
    with pytest.raises(slotimage.ImageError, match="not at"):
        slotimage._check_location(
            directory, "validate", "leg01", tmp_path / "elsewhere" / "leg01"
        )
    assert imagecmd.slot_view(config, "leg01", "validate").slot_path == legacy / "leg01"
    (legacy / "other" / ".eden-state").mkdir(parents=True)
    assert legacy / "other" / ".eden-state" in imagecmd._other_eden_state_dirs(
        config, legacy / "leg01"
    )
    assert legacy in imagecmd.box_view(config, "box1", "worktrees").propagate
    # Slots layout: a legacy local remote is forbidden in its own right.
    slots = dataclasses.replace(config, worktrees=project / "worktrees" / "slots")
    with pytest.raises(wrkslots.Refusal, match="not durable"):
        wrkslots._assert_ownerless_clone_url(
            slots, scratch / "val01", "main", str(legacy / "remote.git")
        )


def test_archive_validate_root_must_be_canonical_absolute(tmp_path: Path) -> None:
    project, scratch = _scratch_project(tmp_path)

    def write(root: str) -> None:
        record: dict[str, object] = {
            "archive_id": "testhost:gone1:1:2026-10-26T02:00:00Z",
            "slot": "gone1", "agent": "agent-a", "task": "do work",
            "purpose": "testing", "slot_type": "validate",
            "machine": "testhost", "generation": 1,
            "created_at": "2026-10-26T00:00:00Z",
            "finished_at": "2026-10-26T02:00:00Z", "mode": "remove",
            "actor": "coordinator", "physical_storage": "removed",
            "validation": ["gate ok"], "limitations": [],
            "continuation": "none needed", "validate_root": root,
            "checkouts": [{
                "name": "checkout",
                "path": f"{root.rstrip('/')}/gone1/checkout",
                "repository": "../upstream-repo", "branch": "suite/work",
                "start_point": "a" * 40, "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main", "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }],
        }
        (project / "worktrees" / "ARCHIVED.testhost.json").write_text(json.dumps(
            {"schema": 2, "machine": "testhost", "revision": 3, "records": [record]}
        ))

    for bad in (
        "scratch-root", f"{scratch}/../scratch-root", f"{scratch}/", "/",
    ):
        write(bad)
        config = wrkslots._load_config(str(project), "testhost")
        with pytest.raises(wrkslots.StateError, match="canonical absolute"):
            wrkslots._load_archive_snapshot(config)
    # Canonical archives still decode after a change and an unset.
    write(str(scratch))
    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)
    assert wrkslots._load_archive_snapshot(
        wrkslots._load_config(str(project), "testhost")
    ).records
    _unset_validate_root(project)
    assert wrkslots._load_archive_snapshot(
        wrkslots._load_config(str(project), "testhost")
    ).records


def _rust_ok(project: Path, *args: str) -> subprocess.CompletedProcess[str]:
    from wrkslots.tests.rust_binary import rust_wrkslotsd

    return subprocess.run(
        [str(rust_wrkslotsd()), *args, "--root", str(project)],
        capture_output=True, text=True, check=False, timeout=900,
        env=_rust_env(),
    )


def test_storage_and_git_census_match_rust_across_both_roots(
    tmp_path: Path,
) -> None:
    """Exact findings (and order) in both editions (#2698).

    The scratch root sorts before the project, so a same-name orphan
    in both roots proves the detail tiebreaker, not census order;
    a scratch impostor's registration is directory-scope while a
    helper inside the legacy row stays row-scope.
    """

    from wrkslots.tests.test_git_storage_state_rust import KINDS as GIT_KINDS
    from wrkslots.tests.test_storage_state_rust import KINDS as FS_KINDS

    project, repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "aaa-root"
    scratch.mkdir()
    assert str(scratch) < str(project)
    _set_validate_root(project, scratch)
    made = create(
        project, slot="val02", slot_type="validate", branch=None,
        checkout_name="checkout",
    )
    assert made.returncode == 0, made.stderr
    legacy = project / "worktrees" / "validate"
    (legacy / "leg01" / "cargo-home").mkdir()

    def add(path: Path) -> None:
        subprocess.run(
            ["git", "-C", str(repository), "worktree", "add", "--detach", str(path)],
            check=True, capture_output=True, text=True,
        )

    add(legacy / "orphan1")
    (scratch / "orphan1").mkdir()
    (scratch / "leg01").mkdir()
    add(scratch / "leg01" / "checkout")
    add(legacy / "leg01" / "helper")
    (legacy / "val02").mkdir()
    (legacy / "validate-cargo-old").mkdir()
    (legacy / ".leg01.fenced.1.abc").mkdir()
    add(legacy / "gone1")
    shutil.rmtree(legacy / "gone1")

    config = wrkslots._load_config(str(project), "testhost")
    states = [
        wrkslots._load_active_snapshot(config, machine, require_repository=False)
        for machine in wrkslots._state_machines(config)
    ]
    for reader, kinds, tolerate in (
        ("parse-storage", FS_KINDS, True),
        ("parse-storage-git", GIT_KINDS, False),
    ):
        expected = {
            "machines": [state.machine for state in states],
            "findings": [
                item.to_obj()
                for item in wrkslots._registry_storage_inconsistencies(
                    config, states, tolerate_unavailable_repositories=tolerate
                )
                if item.kind in kinds
            ],
        }
        result = _rust_ok(project, reader)
        assert result.returncode == 0, result.stderr
        assert json.loads(result.stdout) == expected, reader
        if reader == "parse-storage":
            findings = expected["findings"]
            assert isinstance(findings, list)
            orphans = [
                str(item["detail"]) for item in findings
                if isinstance(item, dict)
                and item["kind"] == "directory-without-row"
                and item["slot"] == "orphan1"
            ]
            assert orphans == [
                f"{root / 'orphan1'} exists but no active validate row claims it"
                for root in (scratch, legacy)
            ]
            assert not any(
                isinstance(item, dict) and item["slot"] == "validate"
                for item in findings
            )
        else:
            findings = expected["findings"]
            assert isinstance(findings, list)
            by_path = {
                path: next(
                    item for item in findings
                    if isinstance(item, dict) and str(path) in str(item["detail"])
                )
                for path in (scratch / "leg01" / "checkout", legacy / "leg01" / "helper")
            }
            impostor = by_path[scratch / "leg01" / "checkout"]
            helper = by_path[legacy / "leg01" / "helper"]
            assert (impostor["scope"], impostor["machine"]) == ("directory", None)
            assert (helper["scope"], helper["machine"]) == ("row", "testhost")


def test_archive_and_config_validate_root_refusals_match_rust(
    tmp_path: Path,
) -> None:
    """Bad/agent archive roots and a ``//`` config root (#2698)."""

    from wrkslots.tests.test_archive_state_rust import _expected

    project, scratch = _scratch_project(tmp_path)
    # "//" config: normpath preserves it in Python, Rust collapses
    # it; both refuse (the quoting of the value still differs).
    config_path = project / ".wrkslots.yml"
    document = dict(wrkslots._read_config(config_path))
    document["validate_root"] = f"/{scratch}"
    wrkslots._write_config(config_path, document)
    with pytest.raises(wrkslots.StateError, match="canonical absolute"):
        wrkslots._load_config(str(project), "testhost")
    refused = _rust_ok(project, "parse-archive")
    assert refused.returncode != 0
    assert (
        "configuration.validate_root must be a canonical absolute path"
        in refused.stderr
    ), refused.stderr
    _set_validate_root(project, scratch)

    def write(
        root: object, *, slot_type: str = "validate",
        path: str | None = None, vcs: str = "git",
    ) -> None:
        record: dict[str, object] = {
            "archive_id": "testhost:gone1:1:2026-10-26T02:00:00Z",
            "slot": "gone1", "agent": "agent-a", "task": "do work",
            "purpose": "testing", "slot_type": slot_type,
            "machine": "testhost", "generation": 1,
            "created_at": "2026-10-26T00:00:00Z",
            "finished_at": "2026-10-26T02:00:00Z", "mode": "remove",
            "actor": "coordinator", "physical_storage": "removed",
            "validation": ["gate ok"], "limitations": [],
            "continuation": "none needed",
            "checkouts": [{
                "name": "checkout",
                "path": path or f"{scratch}/gone1/checkout",
                "repository": "../upstream-repo", "branch": "suite/work",
                "start_point": "a" * 40, "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main", "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": vcs,
            }],
        }
        if root is not ...:
            record["validate_root"] = root
        (project / "worktrees" / "ARCHIVED.testhost.json").write_text(json.dumps(
            {"schema": 2, "machine": "testhost", "revision": 3, "records": [record]}
        ))

    cases: list[tuple[dict[str, object], str]] = [
        ({"root": f"/{scratch}"}, "canonical absolute"),
        ({"root": f"{scratch}//sub"}, "canonical absolute"),
        ({"root": f"{scratch}/./sub"}, "canonical absolute"),
        ({"root": ""}, "canonical absolute"),
        ({"root": 5}, "must be a string"),
        ({"root": str(scratch), "slot_type": "agent"}, "belongs only on a validate row"),
        # Early decode: an unknown VCS is no quarantine escape.
        ({"root": "relative", "vcs": "hg"}, "canonical absolute"),
        # Agent candidates never include the legacy validate root.
        (
            {"root": ..., "slot_type": "agent",
             "path": "worktrees/validate/gone1/checkout"},
            "path escaped its archived slot",
        ),
    ]
    for kwargs, fragment in cases:
        write(**kwargs)  # type: ignore[arg-type]
        with pytest.raises(Exception) as caught:
            _expected(project)
        assert fragment in str(caught.value), kwargs
        result = _rust_ok(project, "parse-archive")
        assert result.returncode != 0, (kwargs, result.stdout)
        # The exact Python message, not merely the same fragment.
        assert str(caught.value) in result.stderr, (kwargs, result.stderr)

    # Null decodes as absent in both editions (exact payload).
    for slot_type, path in (
        ("validate", "worktrees/validate/gone1/checkout"),
        ("agent", "worktrees/gone1/checkout"),
    ):
        write(None, slot_type=slot_type, path=path)
        result = _rust_ok(project, "parse-archive")
        assert result.returncode == 0, result.stderr
        assert json.loads(result.stdout) == _expected(project)
        assert json.loads(result.stdout)["records"][0]["validate_root"] is None


def test_legacy_interrupted_journal_classifies_like_rust_after_the_key(
    tmp_path: Path,
) -> None:
    """Same fixture, exact classify JSON in both editions (#2698)."""

    project, _repository, _remote = make_project(tmp_path)
    _interrupt_validate(project, "leg01", "after-create-worktree")
    legacy = project / "worktrees" / "validate" / "leg01"
    scratch = tmp_path / "aaa-root"
    (scratch / "leg01").mkdir(parents=True)  # impostor, not the journal's slot
    _set_validate_root(project, scratch)
    args = (
        "classify-create-journals", "val02", "--slot-type", "validate",
        "--agent", "validate-2", "--format", "json",
    )
    classified = raw_command(project, *args)
    assert classified.returncode == 0, classified.stderr
    result = _rust_ok(project, *args, "--machine", "testhost")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == json.loads(classified.stdout)
    journals = json.loads(classified.stdout)["journals"]
    assert [item["slot_path"] for item in journals] == [str(legacy)]


@pytest.mark.usefixtures("pinned_process_evidence")
@pytest.mark.ordinary_environment(reason="validation-run handles are judged against host PIDs and the host's user-systemd units (#2065)")
def test_audit_both_validation_roots_matches_rust(tmp_path: Path) -> None:
    """Exact scrubbed audit payload across both roots (#2698).

    A registered legacy row, its scratch impostor worktree, the same
    orphan and the same non-slot entry in each root. Metrics are
    scrubbed by the audit driver (Rust emits none), so the empty
    validate census subjects are not observable here; only an
    exhausted census budget's ``next_subject`` rotation could show
    them.
    """

    from wrkslots.tests.test_audit_state_rust import (
        _check,
        _git,
        _rows,
        _validate_fixture,
    )

    root = _validate_fixture(tmp_path)
    scratch = tmp_path / "aaa-root"
    scratch.mkdir()
    _set_validate_root(root, scratch)
    legacy = root / "worktrees" / "validate"
    _git(
        tmp_path / "upstream-repo", "worktree", "add", "-q", "-b",
        "suite/impostor", str(scratch / "slot-a" / "repo"), "HEAD",
    )
    for base in (legacy, scratch):
        (base / "orphan1").mkdir()
        (base / ".slot-a.fenced.1.abc").mkdir()
    actual = _check(root, tmp_path)
    assert actual["worktree_count"] == 4
    rows = _rows(actual)
    assert sum(row["slot"] == "slot-a" for row in rows) == 2
    assert sum(row["slot"] == "orphan1" for row in rows) == 2
    registered = next(
        row for row in rows
        if row["slot"] == "slot-a" and row["record_sha256"] is not None
    )
    reasons = registered["reasons"]
    assert isinstance(reasons, list)
    assert str(scratch / "slot-a" / "repo") not in " ".join(
        str(reason) for reason in reasons
    )
    entries = actual["non_slot_entries"]
    assert isinstance(entries, list)
    assert [entry["path"] for entry in entries] == [
        str(base / ".slot-a.fenced.1.abc") for base in (scratch, legacy)
    ]


def test_legacy_row_without_scratch_namesake_is_git_inspected_like_rust(
    tmp_path: Path,
) -> None:
    """No scratch namesake must not make a legacy row uninspectable."""

    from wrkslots.tests.test_git_storage_state_rust import KINDS as GIT_KINDS

    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "aaa-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    checkout = project / "worktrees" / "validate" / "leg01" / "product"
    shutil.rmtree(checkout)
    checkout.mkdir()
    config = wrkslots._load_config(str(project), "testhost")
    states = [
        wrkslots._load_active_snapshot(config, machine, require_repository=False)
        for machine in wrkslots._state_machines(config)
    ]
    expected = {
        "machines": [state.machine for state in states],
        "findings": [
            item.to_obj()
            for item in wrkslots._registry_storage_inconsistencies(config, states)
            if item.kind in GIT_KINDS
        ],
    }
    result = _rust_ok(project, "parse-storage-git")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == expected
    findings = expected["findings"]
    assert isinstance(findings, list)
    assert any(
        isinstance(item, dict)
        and item["slot"] == "leg01"
        and str(checkout) in str(item["detail"])
        for item in findings
    ), findings


def test_reap_stray_reads_fenced_siblings_from_the_records_root(
    tmp_path: Path,
) -> None:
    """Reap (#2497 fenced siblings x #2698): each row's own root, both editions.

    A legacy validate row and a scratch row each own the fenced
    (and, for the legacy row, ownerless) sibling trees beside their
    own directory; a same-named fenced tree in the other root is
    not the row's and stays a reapable stray. A changed
    ``validate_root`` then refuses the reap by name in both
    editions, before any ownership is judged.
    """

    project, repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    made = create(
        project, slot="val02", slot_type="validate", branch=None,
        checkout_name="checkout",
    )
    assert made.returncode == 0, made.stderr
    legacy = project / "worktrees" / "validate"
    fenced_legacy = legacy / ".leg01.fenced.1.deadbeef" / "product"
    ownerless = legacy / ".leg01.ownerless-validate.cafef00d" / "product"
    fenced_scratch = scratch / ".val02.fenced.1.deadbeef" / "checkout"
    impostor = scratch / ".leg01.fenced.1.impostor" / "product"
    nested = legacy / "leg01" / "nested-stray"
    for tree in (fenced_legacy, ownerless, fenced_scratch, impostor, nested):
        tree.parent.mkdir(parents=True, exist_ok=True)
        added = subprocess.run(
            ["git", "-C", str(repository), "worktree", "add", "-q",
             "--detach", str(tree), "HEAD"],
            capture_output=True, text=True, check=False,
        )
        assert added.returncode == 0, added.stderr

    # Report mode in both editions: only the other-root namesake.
    for result in (
        command(project, "reap-stray-worktrees", "--format", "json"),
        _rust_ok(project, "reap-stray-worktrees", "--format", "json"),
    ):
        assert result.returncode == 0, result.stderr
        payload = json.loads(result.stdout)
        assert [row["path"] for row in payload["stray"]] == [str(impostor)]
        assert payload["retained"] == [], payload
    # Python --apply reaps exactly the impostor; Rust --apply then
    # finds nothing and keeps every record-owned tree.
    applied = command(
        project, "reap-stray-worktrees", "--format", "json", "--apply"
    )
    assert applied.returncode == 0, applied.stderr
    assert [row["path"] for row in json.loads(applied.stdout)["stray"]] == [
        str(impostor)
    ]
    assert not impostor.exists()
    rust_applied = _rust_ok(
        project, "reap-stray-worktrees", "--format", "json", "--apply"
    )
    assert rust_applied.returncode == 0, rust_applied.stderr
    payload = json.loads(rust_applied.stdout)
    assert payload["stray"] == [] and payload["retained"] == [], payload
    assert fenced_legacy.is_dir() and ownerless.is_dir()
    assert fenced_scratch.is_dir()

    # The doctor census names the legacy slot for a nested tree in
    # both editions, not the configured root's namesake directory.
    for result in (
        command(project, "doctor", "--stray-worktrees", "--format", "json"),
        _rust_ok(project, "doctor-text", "--stray-worktrees", "--format", "json"),
    ):
        assert result.returncode == 0, result.stderr
        rows = {
            row["path"]: row
            for row in json.loads(result.stdout)["stray_worktrees"]
        }
        assert rows[str(nested)]["kind"] == "nested-in-slot", rows
        assert rows[str(nested)]["slot"] == "leg01"

    other = tmp_path / "other-root"
    other.mkdir()
    _set_validate_root(project, other)
    refused = command(project, "reap-stray-worktrees", "--format", "json")
    assert refused.returncode != 0
    assert "references validation root" in refused.stderr
    rust_refused = _rust_ok(project, "reap-stray-worktrees", "--format", "json")
    assert rust_refused.returncode != 0
    assert "references validation root" in rust_refused.stderr


_IMAGE_REFUSAL = (
    "validate_root cannot combine with a per-slot image; "
    "no composition is defined"
)


def _create_args(slot: str, *extra: str) -> tuple[str, ...]:
    return (
        "create", slot, "--slot-type", "validate",
        "--coordinator-authorized", "--agent", f"agent-{slot}",
        "--task", "t", "--purpose", "p", "--owner-pid", str(os.getpid()),
        "--coordinator-pid", str(os.getpid()), "--repo", "checkout=repo",
        *extra,
    )


@pytest.mark.ordinary_environment
def test_scratch_frozen_checkout_classifies_and_fences(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Acceptance 4, frozen: a real scratch clone, to the fence (#2698).

    ``main`` in-process, as in test_lifecycle, because the frozen
    record parser and host censuses are fixture doubles. Full removal
    crosses the root-owned exclusion guard, which tests may not sudo
    to (#2685), so this pins the closest real path: exact classify,
    then the batch interrupted after fencing -- journal creation,
    parent-identity recheck and fence all under the scratch slot.
    (That exposed every frozen caller still naming the sibling
    directory; ``_frozen_parent`` is the fix.) The lifecycle fixture
    clones to the legacy sibling directory, so the checkout is moved
    under the root and its two evidence files repointed first.
    """

    project, repository, _remote = make_project(tmp_path)
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    legacy_checkout, record, frozen, _sha = (
        prepare_result_recorded_frozen_checkout(
            project, repository, monkeypatch=monkeypatch
        )
    )
    checkout = scratch / "val01" / "checkout"
    checkout.parent.mkdir()
    legacy_checkout.rename(checkout)
    value = json.loads(record.read_text(encoding="utf-8"))
    value["checkout"] = str(checkout)
    record.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    row = json.loads(frozen.read_text(encoding="utf-8"))
    row["cwd"] = str(checkout)
    frozen.write_text(json.dumps(row, sort_keys=True) + "\n")

    # Outside both roots refuses by name, before any journal.
    elsewhere = tmp_path / "elsewhere" / "checkout"
    elsewhere.mkdir(parents=True)
    refused = wrkslots.main([
        "--project-root", str(project), "recover",
        "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        "--frozen-validate-checkout", str(elsewhere),
        "--completed-record", record.relative_to(project).as_posix(),
        "--repository", repository.relative_to(project).as_posix(),
    ])
    assert refused == 3
    assert "outside both frozen validation roots" in capsys.readouterr().err
    assert checkout.is_dir() and elsewhere.is_dir()

    assert wrkslots.main([
        "--project-root", str(project), "classify-ownerless-validate-batch",
        "--frozen-validate-checkout", str(checkout),
        "--completed-record", record.relative_to(project).as_posix(),
        "--repository", repository.relative_to(project).as_posix(),
        "--format", "json",
    ]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["classifications"] == [{
        "blocks_entry": False,
        "checkout": str(checkout),
        "reason": "terminal validation is exact and unused; read-only "
        "classification left it retained",
        "state": "terminal-retained",
    }], report

    class Interrupted(RuntimeError):
        pass

    def interrupt(point: str) -> None:
        if point == "after-ownerless-validate-path-fence":
            raise Interrupted

    monkeypatch.setattr(wrkslots, "_interrupt_for_test", interrupt)
    with pytest.raises(Interrupted):
        run_frozen_validation_batch(project, repository, checkout, record)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", lambda _point: None)
    config = wrkslots._load_config(str(project), "testhost")
    journal = json.loads(
        wrkslots._journal_path(config).read_text(encoding="utf-8")
    )
    assert journal["phase"] == "fenced"
    assert journal["authorization"]["path"] == str(checkout)
    fenced = Path(journal["fenced"])
    assert fenced.parent == checkout.parent
    assert fenced.is_dir() and not checkout.exists()
    # The journal reader rechecks the scratch parent, not the sibling.
    _auth, target, decoded, phase = wrkslots._ownerless_validation_paths(
        config, journal
    )
    assert (target, decoded, phase) == (checkout, fenced, "fenced")


def test_scratch_ownerless_checkout_cli_and_outside_refusal(
    tmp_path: Path,
) -> None:
    """Acceptance 4, ownerless checkout: real CLI (#2698).

    Linked ownerless recovery is disabled product-wide, so success
    here is reaching that named refusal with a clean terminal scratch
    worktree -- the path was accepted and judged, not rejected as
    outside a root. A target outside both roots refuses by name.
    There is no ownerless checkout/cargo batch flag to pin; cargo
    homes are covered by the journal tests above.
    """

    project, repository, _remote = make_project(tmp_path)
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    target = scratch / "val01" / "checkout"
    target.parent.mkdir(parents=True)
    git(repository, "worktree", "add", "--detach", str(target), "origin/main")
    record = prepare_terminal_validation_record(
        project, target, field="checkout"
    )

    def recover(path: Path) -> subprocess.CompletedProcess[str]:
        return command(
            project, "recover", "--coordinator-pid", str(os.getpid()),
            "--ownerless-validate-checkout", str(path),
            "--completed-record", record.relative_to(project).as_posix(),
            "--repository", repository.relative_to(project).as_posix(),
        )

    elsewhere = tmp_path / "elsewhere" / "checkout"
    elsewhere.mkdir(parents=True)
    refused = recover(elsewhere)
    assert refused.returncode == 3, refused.stderr
    assert "outside both validation roots" in refused.stderr
    assert str(scratch) in refused.stderr

    refused = recover(target)
    assert refused.returncode == 3, refused.stderr
    assert "ownerless linked validation checkout recovery is disabled" in (
        refused.stderr
    )
    assert target.is_dir()
    assert not (control_directory(project) / "ACTIVE.testhost.journal").exists()


def test_create_result_spelling_precreated_and_image_refusals(
    tmp_path: Path,
) -> None:
    """Acceptance 1 + image blocker, both editions (#2698).

    The create *result* names the absolute checkout (the consumer
    bind-failure class), a pre-created directory is adopted only when
    own/empty/private/real, and a per-slot image refuses by name on
    create (flagged and configured) and convert (both directions),
    before any journal or image state.
    """

    project, scratch = _scratch_project(tmp_path)
    (scratch / "nonempty").mkdir()
    (scratch / "nonempty" / "x").write_text("x\n", encoding="utf-8")
    (scratch / "badmode").mkdir()
    (scratch / "badmode").chmod(0o777)
    (scratch / "linkslot").symlink_to(tmp_path)
    for slot in ("nonempty", "badmode", "linkslot"):
        refused = command(project, *_create_args(slot))
        assert refused.returncode == 3, (slot, refused.stderr)
        assert f"slot path already exists: {scratch / slot}" in refused.stderr
        assert not create_journal_path(project, slot).exists()
    refused = _rust_ok(project, *_create_args("nonempty"), "--machine", "testhost")
    assert refused.returncode != 0
    assert f"slot path already exists: {scratch / 'nonempty'}" in refused.stderr
    assert (scratch / "nonempty" / "x").is_file()

    slot_dir = scratch / "slot01"
    slot_dir.mkdir(mode=0o700)
    for extra in (("--representation", "image"), ()):
        if not extra:  # configured default, not the flag
            path = project / ".wrkslots.yml"
            document = dict(wrkslots._read_config(path))
            document["slot_representation"] = "image"
            wrkslots._write_config(path, document)
        refused = command(project, *_create_args("slot01", *extra))
        assert refused.returncode == 3, refused.stderr
        assert (
            f"{_IMAGE_REFUSAL}: validate slot 'slot01' under {scratch}"
            in refused.stderr
        )
        assert not list(slot_dir.iterdir())
        assert not create_journal_path(project, "slot01").exists()
        assert not (control_directory(project) / "slot-images").exists()
    path = project / ".wrkslots.yml"
    document = dict(wrkslots._read_config(path))
    del document["slot_representation"]
    wrkslots._write_config(path, document)
    refused = _rust_ok(
        project, *_create_args("slot01", "--representation", "image"),
        "--machine", "testhost",
    )
    assert refused.returncode != 0
    assert f"{_IMAGE_REFUSAL}: validate slot 'slot01' under {scratch}" in (
        refused.stderr
    )
    assert not list(slot_dir.iterdir())

    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    rows = {row["slot"]: row for row in active_slots(project)
            if isinstance(row, dict)}
    head = rows["slot01"]["checkouts"][0]["head"]
    assert (
        f"checkout=checkout path={scratch / 'slot01' / 'checkout'} "
        f"head={head}\n" in made.stdout
    ), made.stdout

    # Rust create, also into a consumer pre-created empty directory.
    (scratch / "val08").mkdir(mode=0o700)
    made = _rust_ok(project, *_create_args("val08"), "--machine", "testhost")
    assert made.returncode == 0, made.stderr
    payload = json.loads(made.stdout)
    rows = {row["slot"]: row for row in active_slots(project)
            if isinstance(row, dict)}
    assert rows["val08"]["validate_root"] == str(scratch)
    assert payload["checkouts"][0]["path"] == str(
        scratch / "val08" / "checkout"
    )
    assert (scratch / "val08" / "checkout" / "seed.txt").is_file()

    for target in ("image", "worktree"):
        for refused in (
            command(project, "image", "convert", "slot01",
                    "--slot-type", "validate", "--to", target),
            _rust_ok(project, "image-convert", "slot01",
                     "--slot-type", "validate", "--to", target),
        ):
            assert refused.returncode != 0, (target, refused.stdout)
            assert (
                f"{_IMAGE_REFUSAL}: validate slot 'slot01' under {scratch}"
                in refused.stderr
            ), refused.stderr
        assert (slot_dir / "checkout" / "seed.txt").is_file()
        assert not (control_directory(project) / "slot-images").exists()


def test_register_scratch_stamps_root_in_both_editions(tmp_path: Path) -> None:
    """Register stamping (#2698): absolute path, root, cargo home.

    Rust once stored ``path=""`` and rejected ``cargo-home``; Python
    and Rust each register a nested scratch slot carrying one, and
    Rust a flat scratch slot (whose checkout is the slot itself).
    """

    for edition, layout in (("py", None), ("rust", None), ("rust-flat", "flat")):
        base = tmp_path / edition
        base.mkdir()
        project, repository, _remote = make_project(base, layout=layout)
        scratch = base / "scratch-root"
        scratch.mkdir()
        _set_validate_root(project, scratch)
        target = scratch / "val01" if layout else scratch / "val01" / "checkout"
        target.parent.mkdir(parents=True, exist_ok=True)
        git(repository, "worktree", "add", "-b", "suite/val01", str(target))
        if not layout:
            (scratch / "val01" / "cargo-home").mkdir()
        args = (
            "register", "val01", "--slot-type", "validate",
            "--coordinator-authorized", "--agent", "codex-1", "--task", "t",
            "--purpose", "p", "--owner-pid", str(os.getpid()),
            "--coordinator-pid", str(os.getpid()), "--verified-live",
            "--repo", "checkout=repo",
        )
        result = (
            command(project, *args) if edition == "py"
            else _rust_ok(project, *args, "--machine", "testhost")
        )
        assert result.returncode == 0, (edition, result.stderr)
        rows = active_slots(project)
        assert len(rows) == 1 and isinstance(rows[0], dict), edition
        assert rows[0]["validate_root"] == str(scratch), edition
        assert rows[0]["checkouts"][0]["path"] == str(target), edition


def test_classify_scratch_and_legacy_same_run_like_rust(
    tmp_path: Path,
) -> None:
    """Interrupted creates in both roots, one exact answer (#2698)."""

    project, _repository, _remote = make_project(tmp_path)
    _interrupt_validate(project, "leg01", "after-create-worktree")
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    interrupted = create(
        project, slot="val02", slot_type="validate", branch=None,
        checkout_name="checkout",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-create-worktree"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    args = (
        "classify-create-journals", "val03", "--slot-type", "validate",
        "--agent", "validate-3", "--format", "json",
    )
    classified = raw_command(project, *args)
    assert classified.returncode == 0, classified.stderr
    result = _rust_ok(project, *args, "--machine", "testhost")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == json.loads(classified.stdout)
    payload = json.loads(classified.stdout)
    assert payload["requested"]["slot_path"] == str(scratch / "val03")
    assert {
        item["slot"]: (
            item["slot_path"],
            tuple(co["path"] for co in item["checkouts"]),
        )
        for item in payload["journals"]
    } == {
        "leg01": (
            str(project / "worktrees" / "validate" / "leg01"),
            ("worktrees/validate/leg01/product",),
        ),
        "val02": (
            str(scratch / "val02"),
            (str(scratch / "val02" / "checkout"),),
        ),
    }


def test_mixed_root_validate_batch_seal_and_removal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Mixed-root ``remove-validate-batch`` + scratch seal (#2698).

    ``main`` in-process with the lifecycle census doubles; slots,
    seal, fence and removal are real. Killed after the grouped
    census, both editions must read a seal whose scratch target is
    absolute and whose legacy target is project-relative (the Rust
    scratch-seal fix had no fixture), then recover removes both.
    """

    project, _repository, _remote = make_project(tmp_path)
    prepare_dead_validate_slots(project, ("leg01",))
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    prepare_dead_validate_slots(project, ("val02",))
    legacy = project / "worktrees" / "validate" / "leg01"
    stub_validate_batch_censuses(monkeypatch)

    class Interrupted(RuntimeError):
        pass

    def interrupt(point: str) -> None:
        if point == "after-validate-batch-grouped-census":
            raise Interrupted

    monkeypatch.setattr(wrkslots, "_interrupt_for_test", interrupt)
    arguments = [
        "--project-root", str(project), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot", "leg01=1", "--slot", "val02=1", "--format", "json",
    ]
    with pytest.raises(Interrupted):
        wrkslots.main(arguments)
    monkeypatch.setattr(wrkslots, "_interrupt_for_test", lambda _point: None)
    capsys.readouterr()
    config = wrkslots._load_config(str(project), "testhost")
    seal = wrkslots._validate_batch_seal_journal_path(config)
    assert seal.is_file()
    assert {
        item["slot"]: item["path"]
        for item in json.loads(seal.read_text(encoding="utf-8"))["targets"]
    } == {
        "leg01": "worktrees/validate/leg01",
        "val02": str(scratch / "val02"),
    }
    # Rust reads the same seal (not "does not match validation slot").
    result = _rust_ok(
        project, "classify-create-journals", "--all-kinds",
        "--machine", "testhost", "--format", "json",
    )
    assert "does not match validation slot" not in result.stderr, result.stderr
    assert "val02" in result.stdout + result.stderr, (
        result.stdout, result.stderr
    )

    assert wrkslots.main([
        "--project-root", str(project), "recover",
        "--coordinator-pid", str(os.getpid()),
    ]) == 0, capsys.readouterr().err
    assert not legacy.exists()
    assert not (scratch / "val02").exists()
    assert not seal.exists()
    assert active_slots(project) == []
    capsys.readouterr()

    # And one uninterrupted mixed batch, start to finish.
    _unset_validate_root(project)
    prepare_dead_validate_slots(project, ("leg03",))
    _set_validate_root(project, scratch)
    prepare_dead_validate_slots(project, ("val04",))
    assert wrkslots.main([
        "--project-root", str(project), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot", "leg03=1", "--slot", "val04=1", "--format", "json",
    ]) == 0
    report = json.loads(capsys.readouterr().out)
    assert {row["slot"] for row in report["removed"]} == {"leg03", "val04"}
    assert report["retained"] == [], report
    assert not (project / "worktrees" / "validate" / "leg03").exists()
    assert not (scratch / "val04").exists()
    assert active_slots(project) == []


def test_flat_scratch_contents_and_cargo_home_without_the_key(
    tmp_path: Path,
) -> None:
    """Flat scratch contents in Rust; cargo home unset (#2698).

    Flat once failed every Rust contents reader (``strip_prefix``
    to ``""``): slot-blockers and storage must judge the slot, with
    no contents finding. With the key absent a ``cargo-home`` is
    allowed in both editions, exactly as Python always allowed it.
    """

    flat = tmp_path / "flat"
    flat.mkdir()
    project, _repository, _remote = make_project(flat, layout="flat")
    scratch = flat / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    made = create(
        project, slot="val01", slot_type="validate", branch=None,
        checkout_name="checkout",
    )
    assert made.returncode == 0, made.stderr
    assert (scratch / "val01" / "seed.txt").is_file()
    result = _rust_ok(project, "slot-blockers", "val01", "--json")
    assert result.returncode == 0, result.stderr
    assert [item["kind"] for item in json.loads(result.stdout)["blockers"]] == [
        "no-handoff"
    ]
    result = _rust_ok(project, "parse-storage")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["findings"] == []

    plain = tmp_path / "plain"
    plain.mkdir()
    project, _repository, _remote = make_project(plain)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    (project / "worktrees" / "validate" / "leg01" / "cargo-home").mkdir()
    config = wrkslots._load_config(str(project), "testhost")
    assert config.validate_root is None
    states, _archives = wrkslots._validate_global_state(config)
    assert wrkslots._registry_storage_inconsistencies(config, states) == ()
    result = _rust_ok(project, "parse-storage")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["findings"] == []
    result = _rust_ok(project, "slot-blockers", "leg01", "--json")
    assert result.returncode == 0, result.stderr
    assert "cargo-home" not in result.stdout


@pytest.mark.usefixtures("controlled_user_bus")
def test_legacy_image_storage_shell_and_convert_after_the_key(
    tmp_path: Path,
) -> None:
    """Legacy per-slot image + shell path, both editions (#2698).

    An image record at the legacy directory (unmounted: no mount is
    available here) must load and be judged there in both editions,
    not refused as misplaced; without it the legacy row converts
    past the image guard, and shell-command JSON lands in the legacy
    directory in both editions. The controlled bus is what lets
    this case say so on every host (#3253 hosted-flake-conditions):
    it used to probe the runner's real bus once per edition and
    treat Python's answer as settled, so a bus that dropped the
    first probe and answered the second reddened a case that has
    nothing to do with D-Bus.
    """

    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    _set_validate_root(project, scratch)
    legacy = project / "worktrees" / "validate" / "leg01"

    for result in (
        command(project, "image", "convert", "leg01",
                "--slot-type", "validate", "--to", "worktree"),
        _rust_ok(project, "image-convert", "leg01",
                 "--slot-type", "validate", "--to", "worktree"),
    ):
        assert result.returncode == 0, result.stderr
        assert result.stdout == "validate/leg01 is already worktree-backed\n"

    shell = command(
        project, "shell-command", "leg01", "--slot-type", "validate",
        "--format", "json",
    )
    rust_shell = _rust_ok(
        project, "shell-command", "leg01", "--slot-type", "validate",
        "--format", "json",
    )
    assert shell.returncode == 0, shell.stderr
    assert rust_shell.returncode == 0, rust_shell.stderr
    assert json.loads(shell.stdout)["slot_path"] == str(legacy)
    assert json.loads(rust_shell.stdout)["slot_path"] == str(legacy)

    config = wrkslots._load_config(str(project), "testhost")
    directory = slotimage.image_directory(config.control, "validate", "leg01")
    directory.mkdir(parents=True)
    (directory / slotimage.RECORD_NAME).write_text(json.dumps({
        "schema": slotimage.SCHEMA, "slot": "leg01",
        "slot_type": "validate", "location": str(legacy),
        "ceiling_bytes": 1 << 30, "state_ceiling_bytes": 1 << 28,
        "backend": "fuse", "created_at": "2026-01-01T00:00:00Z",
        "phase": "ready",
    }), encoding="utf-8")
    states, _archives = wrkslots._validate_global_state(config)
    expected = [
        item.to_obj()
        for item in wrkslots._registry_storage_inconsistencies(config, states)
    ]
    assert [item["kind"] for item in expected] == ["image-not-mounted"]
    assert f"not mounted at {legacy}" in str(expected[0]["detail"])
    result = _rust_ok(project, "parse-storage")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["findings"] == expected


def test_journal_traversal_alternates_disk_floors_and_box(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Deciding functions a temp tree cannot reach by CLI (#2698).

    In-process, not e2e: a hand-written journal is the traversal
    input itself, disk pressure is a ``_free_bytes`` double (both
    directions, plus the missing-root ancestor), and no box runs.
    Rust pins traversal and its disk floor in its own units.
    """

    project, scratch = _scratch_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")

    def disjoint(record: Mapping[str, object]) -> bool:
        return wrkslots._journal_disjoint_from_create(
            config, {"kind": "finish", "record": dict(record)},
            requested_slot="wanted", requested_slot_type="validate",
        )

    for record in (
        {"slot": "x/../../val/wanted", "slot_type": "validate",
         "validate_root": str(scratch)},
        {"slot": "../val/wanted", "slot_type": "validate"},
        {"slot": "other", "slot_type": "validate",
         "validate_root": f"{scratch}/../scratch-root"},
        {"slot": "other", "slot_type": "validate",
         "validate_root": "scratch"},
        {"slot": "other", "slot_type": "validate",
         "validate_root": f"/{scratch}"},
        {"slot": "other", "slot_type": "validate", "validate_root": 3},
        {"slot": "other", "slot_type": "bogus"},
        {"slot": "wanted", "slot_type": "validate",
         "validate_root": str(scratch)},
    ):
        assert disjoint(record) is False, record
    assert disjoint({"slot": "other", "slot_type": "validate",
                     "validate_root": str(scratch)}) is True
    assert disjoint({"slot": "other", "slot_type": "validate"}) is True

    # A legacy submodule alternates file still lends objects.
    lender = project / "worktrees" / "clone1"
    (lender / ".git" / "objects").mkdir(parents=True)
    alternates = (
        project / "worktrees" / "validate" / "old" / "co" / ".git"
        / "modules" / "sub" / "objects" / "info" / "alternates"
    )
    alternates.parent.mkdir(parents=True)
    alternates.write_text(f"{lender / '.git' / 'objects'}\n", encoding="utf-8")
    with pytest.raises(wrkslots.Refusal) as caught:
        wrkslots._assert_ownerless_clone_not_an_alternate(config, lender)
    assert str(alternates) in str(caught.value)

    view = imagecmd.box_view(config, "coord", "project")
    assert scratch in view.writable and scratch in view.propagate
    with pytest.raises(wrkslots.Refusal, match="separate from the managed"):
        wrkslots._local_salvage_archive_root(config, str(scratch))

    floored = dataclasses.replace(
        config, disk_advisory_bytes=300,
        disk_provisioning_floor_bytes=200, disk_emergency_bytes=100,
    )
    seen: list[Path] = []

    def free(full: Path) -> Callable[[Path], int]:
        def measure(path: Path) -> int:
            seen.append(path)
            return 50 if path == full else 10**9

        return measure

    monkeypatch.setattr(wrkslots, "_free_bytes", free(scratch))
    with pytest.raises(wrkslots.Refusal, match="emergency floor"):
        wrkslots._assert_create_disk_space(floored, False, "validate")
    assert seen[-1] == scratch
    wrkslots._assert_create_disk_space(floored, False, "agent")
    assert seen[-1] == wrkslots._managed_worktrees_root(config)
    # Project full, scratch healthy: the validate create is admitted.
    monkeypatch.setattr(
        wrkslots, "_free_bytes",
        free(wrkslots._managed_worktrees_root(config)),
    )
    wrkslots._assert_create_disk_space(floored, False, "validate")
    deep = dataclasses.replace(
        floored, validate_root=scratch / "missing" / "deep"
    )
    wrkslots._assert_create_disk_space(deep, False, "validate")
    assert seen[-1] == scratch  # nearest existing ancestor
    monkeypatch.setattr(wrkslots, "_free_bytes", free(tmp_path / "nowhere"))
    wrkslots._assert_create_disk_space(
        dataclasses.replace(floored, validate_root=None), False, "validate"
    )
    assert seen[-1] == wrkslots._managed_worktrees_root(config)


def test_root_guard_judges_the_derived_final_row_like_rust(tmp_path: Path) -> None:
    """History never bricks, and a spliced final row never escapes (#2698).

    A row created after the import is only in the splice: ordinary
    Rust ``active_document`` readers must refuse it once the key goes.
    The same row at import and removed by a later event is history,
    so both editions load the empty final state with the key unset.
    """

    project, scratch = _scratch_project(tmp_path)
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    control = control_directory(project)
    assert (control / "EVENTS.testhost").is_dir()
    _unset_validate_root(project)
    for args in (("parse-states",), ("parse-global",)):
        refused = _rust_ok(project, *args)
        assert refused.returncode != 0, refused.stdout + refused.stderr
        assert (
            f"slot 'slot01' references validation root {scratch}"
            in refused.stderr
        ), refused.stderr

    # Re-import with the row present, then record its removal through
    # the Python writer: the import is history from here on.
    _set_validate_root(project, scratch)
    shutil.rmtree(control / "EVENTS.testhost")
    config = wrkslots._load_config(str(project), "testhost")
    wrkslots._ensure_event_log(config, "testhost")
    state = wrkslots._load_active(config)
    assert [record.slot for record in state.slots] == ["slot01"]
    wrkslots._write_active_state(
        config,
        dataclasses.replace(state, revision=state.revision + 1, slots=()),
        action="removed",
        slot="slot01",
    )
    _unset_validate_root(project)
    config = wrkslots._load_config(str(project), "testhost")
    states, _archives = wrkslots._validate_global_state(config)
    assert [record.slot for item in states for record in item.slots] == []
    for args in (("parse-states",), ("parse-global",)):
        loaded = _rust_ok(project, *args)
        assert loaded.returncode == 0, loaded.stdout + loaded.stderr


def test_root_guard_cross_shard_archive_order_like_rust(tmp_path: Path) -> None:
    """The root refusal runs where Python's global loader runs it (#2698).

    Every active shard, the cross-shard duplicates, every archive and
    the archived duplicates are judged first; only then the sorted
    root (its sorted-first slot), before active/archived overlap.
    Pinned on both Rust global paths: ``parse-global`` and the writer
    validator a ``hold`` runs first.
    """

    project, _scratch = _scratch_project(tmp_path)
    made = create(
        project, slot_type="validate", branch=None, checkout_name="checkout"
    )
    assert made.returncode == 0, made.stderr
    control = control_directory(project)
    shutil.rmtree(control / "EVENTS.testhost")
    base = json.loads((control / "ACTIVE.testhost.json").read_text())["slots"][0]
    a_root, z_root = tmp_path / "a-scratch", tmp_path / "z-scratch"
    a_root.mkdir()
    z_root.mkdir()
    _unset_validate_root(project)

    def row(machine: str, slot: str, root: Path) -> dict[str, object]:
        record = json.loads(json.dumps(base))
        record.update(machine=machine, slot=slot, validate_root=str(root))
        record["checkouts"][0]["path"] = str(root / slot / "checkout")
        return dict(record)

    def archived(machine: str, slot: str) -> dict[str, object]:
        return {
            "archive_id": f"{machine}:{slot}:1:2026-10-26T02:00:00Z",
            "slot": slot, "agent": "agent-a", "task": "do work",
            "purpose": "testing", "slot_type": "validate",
            "machine": machine, "generation": 1,
            "created_at": "2026-10-26T00:00:00Z",
            "finished_at": "2026-10-26T02:00:00Z", "mode": "remove",
            "actor": "coordinator", "physical_storage": "removed",
            "validation": ["gate ok"], "limitations": [],
            "continuation": "none needed", "validate_root": str(z_root),
            "checkouts": [{
                "name": "checkout", "path": str(z_root / slot / "checkout"),
                "repository": "../upstream-repo", "branch": "suite/work",
                "start_point": "a" * 40, "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main", "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }],
        }

    def shard(
        machine: str, slots: list[dict[str, object]],
        records: list[dict[str, object]] | None = None,
        *, active_schema: int = 2, archive_schema: int = 2,
    ) -> None:
        (control / f"ACTIVE.{machine}.json").write_text(json.dumps({
            "schema": active_schema, "machine": machine,
            "revision": 1, "slots": slots,
        }))
        (control / f"ARCHIVED.{machine}.json").write_text(json.dumps({
            "schema": archive_schema, "machine": machine,
            "revision": 1, "records": records or [],
        }))

    def both_refuse(fragment: str) -> None:
        config = wrkslots._load_config(str(project), "testhost")
        with pytest.raises((wrkslots.Refusal, wrkslots.StateError)) as caught:
            wrkslots._validate_global_state(config)
        assert fragment in str(caught.value), str(caught.value)
        for args in (
            ("parse-global",), ("hold", "zslot", "--reason", "probe"),
        ):
            refused = _rust_ok(project, *args)
            assert refused.returncode != 0, refused.stdout + refused.stderr
            assert fragment in refused.stderr, refused.stderr

    # The early shard's z root never preempts the later a root, and
    # the root names its sorted-first slot, not its first in file.
    shard("aaa", [row("aaa", "zslot", z_root)])
    shard("testhost", [row("testhost", "yslot", a_root),
                       row("testhost", "bslot", a_root)])
    both_refuse(f"slot 'bslot' references validation root {a_root}")
    # A later shard's own error, a cross-shard duplicate, an archive
    # error and an archived duplicate all outrank the root refusal.
    shard("testhost", [], active_schema=99)
    both_refuse("unsupported active state schema")
    shard("testhost", [row("testhost", "zslot", a_root)])
    both_refuse("slot 'zslot' is active in both aaa and testhost")
    shard("testhost", [], archive_schema=99)
    both_refuse("unsupported archive state schema")
    shard("aaa", [row("aaa", "zslot", z_root)], [archived("aaa", "gone1")])
    shard("testhost", [], [archived("testhost", "gone1")])
    both_refuse("slot 'gone1' is archived in both aaa and testhost")
    # But the guard still runs before active/archived overlap.
    shard("aaa", [row("aaa", "zslot", z_root)], [archived("aaa", "zslot")])
    shard("testhost", [])
    both_refuse(f"slot 'zslot' references validation root {z_root}")


def test_eden_mount_root_ignores_empty_or_relative_home(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Live Eden and the overlap check share one home (#2698).

    ``Path.home()`` answers ``/`` for an empty ``HOME`` and a relative
    path for a relative one, while the config guard and Rust use the
    password database: a validation root could pass the guard and
    still sit on Python's live Eden root.
    """

    import pwd
    import types

    project, _scratch = _scratch_project(tmp_path)
    fake_home = tmp_path / "home"
    fake_home.mkdir()
    monkeypatch.setattr(
        pwd, "getpwuid",
        lambda _uid: types.SimpleNamespace(pw_dir=str(fake_home)),
    )
    for raw in ("", "relative-home"):
        monkeypatch.setenv("HOME", raw)
        config = wrkslots._load_config(str(project), "testhost")
        eden_root = wrkslots._eden_mount_root(config)
        assert eden_root.parent == fake_home / "local" / "wrkslots-eden-mounts"
        eden_root.mkdir(parents=True, exist_ok=True)
        _set_validate_root(project, eden_root)
        with pytest.raises(wrkslots.StateError, match="overlap the Eden"):
            wrkslots._load_config(str(project), "testhost")
        _set_validate_root(project, tmp_path / "scratch-root")
    monkeypatch.setenv("HOME", str(tmp_path / "elsewhere"))
    config = wrkslots._load_config(str(project), "testhost")
    assert wrkslots._eden_mount_root(config).is_relative_to(tmp_path / "elsewhere")
