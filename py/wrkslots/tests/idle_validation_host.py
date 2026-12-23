"""Run the wrkslots command on a host where no validation run exists.

A validation row's liveness is answered from this host's live processes and
user-systemd units and from its control groups.  Lifecycle shards run in user namespaces and on hosts with
no user bus, where that evidence is unreadable, and on a busy host the real
unit population changes under the enumeration.  Neither is what the lifecycle
tests examine, so they run against a host with no validation run: in process
through the autouse fixture in ``conftest.py``, and in child processes through
this entry point (``python -m wrkslots.tests.idle_validation_host ARGS``).
Retained run handles are project files and are still read for real. The same
host carries no Eden mount either, since the host cap census reads the real
mount table; ``no_eden_mounts`` is shared the same way.
"""

from __future__ import annotations

import sys
from collections.abc import Mapping, Set as AbstractSet
from pathlib import Path

from wrkslots import cli, slotimage


def no_validation_runs() -> tuple[
    tuple[cli._AbsentProcessObservation, ...], tuple[Mapping[str, str], ...]
]:
    """Host evidence with no live process and no user-systemd unit."""

    return (), ()


def no_retained_cgroup_members(
    units: AbstractSet[str], *, root: Path | None = None
) -> Mapping[str, int]:
    """No retained run unit has a control-group member."""

    return dict.fromkeys(units, 0)


def whole_host_process_view() -> None:
    """Take this process's view of processes as the whole host's.

    Lifecycle shards run in their own PID namespace, where the real check
    refuses every recovery before reaching the behaviour under test.
    """


def no_eden_mounts(timeout: float | None = None) -> tuple[slotimage.MountEntry, ...]:
    """A host mount table with no Eden checkout on it.

    The cap census reads the real table, so a developer host carrying a
    dozen checkouts would refuse every stubbed Eden create and bend
    every cap count. Tests that examine the census supply their own
    table, through ``host_mounts``, by replacing this seam, or with the
    ``eden_host_mounts`` marker when they need the real reader.
    """

    return ()


def main() -> int:
    cli._validation_run_host_evidence = no_validation_runs
    cli._retained_unit_cgroup_members = no_retained_cgroup_members
    cli._assert_host_process_view = whole_host_process_view
    cli._eden_host_mount_table = no_eden_mounts
    return cli.main(sys.argv[1:])


if __name__ == "__main__":
    raise SystemExit(main())
