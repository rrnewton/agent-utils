"""B2 cold-review fallback wiring: an absent or unreadable slice never
proves emptiness by itself; the ordinary reference census still judges
validation teardown (escaped live members are caught by it)."""

import dataclasses
import functools
import os
import re
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import create, make_project

_SLEEPER = """
import time

while True:
    time.sleep(60)
"""

_HOLDER = """
import os
import sys
import time

os.open(sys.argv[1], os.O_RDONLY)
print("ready", flush=True)
while True:
    time.sleep(60)
"""


def _dead_record(project: Path) -> tuple[cli.Config, cli.ActiveRecord]:
    parent = subprocess.Popen([sys.executable, "-I", "-c", _SLEEPER], cwd="/")
    identity = cli._read_process_identity(parent.pid)
    parent.kill()
    parent.wait(timeout=10)
    config = cli._load_config(str(project), "testhost")
    state = cli._load_active(config)
    record = cli._find_record(state, "validate-x")
    cli._write_active_state(
        config,
        cli._replace_record(state, dataclasses.replace(record, owner=identity)),
        action="test-owner-exited",
        slot="validate-x",
    )
    state = cli._load_active(config)
    return config, cli._find_record(state, "validate-x")


def _setup(tmp_path: Path) -> tuple[Path, cli.Config, cli.ActiveRecord, Path]:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project, slot="validate-x", slot_type="validate").returncode == 0
    config, record = _dead_record(project)
    target = cli._slot_directory(config, "validate-x", "validate")
    fenced = target.parent / ".validate-x.fenced.1.test"
    os.rename(target, fenced)
    return project, config, record, fenced


def _spawn_holder(path: Path) -> subprocess.Popen[str]:
    holder = subprocess.Popen(
        [sys.executable, "-I", "-c", _HOLDER, str(path)],
        stdout=subprocess.PIPE,
        text=True,
        cwd="/",
    )
    assert holder.stdout is not None
    assert holder.stdout.readline() == "ready\n"
    return holder


# The censuses that run find and grep trust them only as root-owned
# executables in the initial identity user namespace; in the repository's
# mapped-root namespace /usr/bin/find is not root-owned and they refuse.
_REAL_CENSUS_COMMANDS = pytest.mark.skipif(
    not cli._has_identity_user_namespace(),
    reason="the census commands are trusted only in the initial identity user namespace",
)


def _pin_census_to_holder(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, holder_pid: int
) -> None:
    """Run the real fallback census over this case's own holder, without sudo.

    The snapshot reads a proc root listing only the holder, the way the
    census-threads cases pin theirs, so every entry the trusted readers
    ask about is this user's.  Sudo, which a test run refuses (#2685),
    therefore has a stand-in that runs the real trusted find and grep
    through ``_run_same_uid_command``: the root-owned-executable check,
    the argv bound and the census's own budget all stay in play, and the
    mountinfo read doesn't go through it at all.  Unpinned, these cases
    passed on whichever refusal came first -- the guard's on a bare host,
    the untrusted-executable one in a mapped namespace -- because the
    old assertion matched any refusal containing "us".
    """
    proc_root = tmp_path / "proc"
    proc_root.mkdir()
    (proc_root / str(holder_pid)).symlink_to(Path("/proc") / str(holder_pid))
    real = cli._absent_validate_process_snapshot
    monkeypatch.setattr(
        cli,
        "_absent_validate_process_snapshot",
        lambda include_owner_cgroups=True: real(
            proc_root, include_owner_cgroups=include_owner_cgroups
        ),
    )

    def privileged_as_same_uid(
        program: Path,
        arguments: Sequence[str],
        *,
        input_data: bytes | None = None,
        input_limit: int = 1024 * 1024,
        budget: cli._ReadOnlyCommandBudget | None = None,
    ) -> tuple[int, bytes, bytes]:
        del input_limit  # this user's command takes the batch budget's bound
        assert budget is not None
        return cli._run_same_uid_command(
            program, arguments, budget=budget, input_data=input_data
        )

    monkeypatch.setattr(cli, "_run_root_owned_command", privileged_as_same_uid)


def _holder_refusal(holder_pid: int, fenced: Path) -> str:
    """The refusal of a census that found the holder's own descriptor."""
    return (
        rf"^live process {holder_pid} uses slot {re.escape(str(fenced))}: "
        rf"link={re.escape(str(fenced))}; stop it and retry$"
    )


@pytest.mark.ordinary_environment(reason="teardown falls back to a root-owned sudo and host scopes (#2065)")
@pytest.mark.load_quarantine  # #2065 hot-host-census-tests: teardown falls back to a live host census
def test_teardown_without_a_slice_falls_back_to_the_census(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """No cgroup root at all (no slice exists): state is 'unknown', the
    closure defers to the census, and an unused fenced slot passes."""
    _project, config, record, fenced = _setup(tmp_path)
    monkeypatch.setattr(
        cli,
        "_slice_subtree_state",
        functools.partial(
            cli._slice_subtree_state, cgroup_root=tmp_path / "no-cgroups"
        ),
    )
    cli._assert_validate_teardown_unused(config, record, (fenced,))


@_REAL_CENSUS_COMMANDS
@pytest.mark.ordinary_environment(reason="the census commands are trusted only in the initial identity user namespace (#2065)")
def test_teardown_escaped_member_is_caught_by_the_fallback_census(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A live holder of the fenced tree outside any slice: the census
    refuses even though the slice state is 'unknown'."""
    _project, config, record, fenced = _setup(tmp_path)
    monkeypatch.setattr(
        cli,
        "_slice_subtree_state",
        functools.partial(
            cli._slice_subtree_state, cgroup_root=tmp_path / "no-cgroups"
        ),
    )
    holder = _spawn_holder(fenced)
    _pin_census_to_holder(tmp_path, monkeypatch, holder.pid)
    try:
        with pytest.raises(cli.Refusal, match=_holder_refusal(holder.pid, fenced)):
            cli._assert_validate_teardown_unused(
                config, record, (fenced,)
            )
    finally:
        holder.kill()
        holder.wait(timeout=10)


@_REAL_CENSUS_COMMANDS
@pytest.mark.ordinary_environment(reason="the census commands are trusted only in the initial identity user namespace (#2065)")
def test_teardown_empty_slice_does_not_excuse_a_live_holder(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The recorded slice exists and is empty, but a holder escaped it
    (moved to a sibling scope): the census still refuses."""
    _project, config, record, fenced = _setup(tmp_path)
    proc_root = tmp_path / "cgroupfs"
    slice_dir = proc_root / "user.slice" / "validate-validate-x.slice"
    slice_dir.mkdir(parents=True)
    (slice_dir / "cgroup.events").write_text("populated 0\n", encoding="ascii")
    monkeypatch.setattr(
        cli,
        "_slice_subtree_state",
        functools.partial(cli._slice_subtree_state, cgroup_root=proc_root),
    )
    holder = _spawn_holder(fenced)
    _pin_census_to_holder(tmp_path, monkeypatch, holder.pid)
    try:
        with pytest.raises(cli.Refusal, match=_holder_refusal(holder.pid, fenced)):
            cli._assert_validate_teardown_unused(
                config, record, (fenced,)
            )
    finally:
        holder.kill()
        holder.wait(timeout=10)


@pytest.mark.ordinary_environment(reason="teardown falls back to a root-owned sudo and host scopes (#2065)")
@pytest.mark.load_quarantine(
    issue="#2499",
    reason="#2499: disabled from gating under rule 346 until it is condition-based; the read-only census refuses at its 120 s operation-wide wall-clock bound under host load",
)
def test_sealed_remove_completes_through_the_teardown_closure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Wiring (B): an interrupted sealed validate finish whose recorded
    owner is genuinely dead and whose recorded slice is empty completes
    through recover even when the general following census cannot
    close at all."""
    from wrkslots.tests.test_absent_slot_closure import (
        _interrupt_with_dead_owner,
    )
    from wrkslots.tests.test_lifecycle import recover_scoped_target

    project, _repository, _remote = make_project(tmp_path)
    _interrupt_with_dead_owner(project, monkeypatch)
    monkeypatch.setattr(cli, "_slice_subtree_state", lambda _name: "empty")

    def _never_closes(*_args: object, **_kwargs: object) -> object:
        raise cli.Refusal("same-UID process census did not close (test)")

    monkeypatch.setattr(
        cli, "_capture_same_uid_process_path_census", _never_closes
    )
    # The recovery's own preparation censuses can hit the privileged
    # census stderr bound under unrelated host churn; that refusal
    # names its remedy (retry), so retry it a bounded number of times.
    # The teardown closure itself is what this test judges.
    code = 3
    for _attempt in range(3):
        code = recover_scoped_target(project)
        if code == 0:
            break
    assert code == 0
    config = cli._load_config(str(project), "testhost")
    assert not cli._slot_directory(config, "target", "validate").exists()
