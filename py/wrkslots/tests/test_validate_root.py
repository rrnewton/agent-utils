"""Configurable validation root (#2698 wrkslots-configurable-validate-root).

A fixture project sets ``validate_root`` to a temp directory outside
the project root; every acceptance item of the issue is exercised
against the real CLI and the in-process loaders. With the key absent
the legacy paths stay byte-identical.
"""

from __future__ import annotations

import contextlib
import json
import os
import subprocess
from collections.abc import Iterator, Sequence
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots

from wrkslots.tests.test_lifecycle import (
    _fake_home_mount_records,
    _in_process_main,
    active_slots,
    allow_test_host_for_absent_validate_recovery,
    command,
    control_directory,
    create,
    make_project,
    prepare_terminal_validation_record,
    raw_command,
    raw_command_with_census_authority_stub,
    run_absent_validate_recovery,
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
