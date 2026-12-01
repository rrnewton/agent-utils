"""Edition coverage of --prune-own-registration (#2497 A1).

The exact-path registration prune exists in the Python edition only. The
Rust edition routes `recover-absent-validate-rows` in both of its opt-in
modes, and neither may silently ignore the flag (a recovery that never
prunes) or prune differently:

- `WRKSLOTS_ENGINE=rust` execs wrkslotsd with `WRKSLOTS_PYCOMPAT=1`, which
  translates the Python spelling: it refuses, names the flag, and changes
  nothing;
- full soak (`WRKSLOTS_ENGINE=rust-soak`) maps the command to
  `recover-absent-validate-rows-text` only when that command's --help offers
  every caller flag; it does not offer this one, so soak serves Python.
"""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

from wrkslots import cli as wrkslots
from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_absent_registration_prune import (
    active_slot_names,
    admin_snapshot,
    validate_rows,
)
from wrkslots.tests.test_lifecycle import (
    make_project,
    make_validate_row_absent,
    write_absent_validate_input,
)

AU_ROOT = Path(__file__).resolve().parents[3]


def _run(argv: list[str], *, pycompat: bool) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env.pop("WRKSLOTS_PYCOMPAT", None)
    if pycompat:
        env["WRKSLOTS_PYCOMPAT"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd()), *argv],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def test_rust_edition_refuses_the_prune_flag_by_name(tmp_path: Path) -> None:
    """`WRKSLOTS_ENGINE=rust`: wrkslotsd translates the exact Python argv."""

    project, repository, _remote = make_project(tmp_path)
    record = validate_rows(project, ["gone"])["gone"]
    make_validate_row_absent(project, repository, record, unregister=False)
    input_path = write_absent_validate_input(project, [record])
    before = admin_snapshot(repository)

    result = _run(
        [
            "--project-root", str(project), "recover-absent-validate-rows",
            "--input", str(input_path), "--apply", "--coordinator-authorized",
            "--coordinator-pid", str(os.getpid()), "--format", "json",
            "--prune-own-registration",
        ],
        pycompat=True,
    )

    assert result.returncode != 0, result.stdout
    assert "--prune-own-registration" in result.stderr, result.stderr
    assert admin_snapshot(repository) == before
    assert "gone" in active_slot_names(project)
    config = wrkslots._load_config(str(project), "testhost")
    assert wrkslots._find_record(wrkslots._load_active(config), "gone") == record


def test_soak_mapping_does_not_offer_the_flag_so_soak_serves_python() -> None:
    """Full soak hands any flag the Rust command's --help lacks to Python.

    The soak launcher greps the mapped command's real --help for every
    caller flag (common/bin/wrkslots-soak); py/tests/test_wrkslots_soak.py
    pins that a --prune-own-registration call is served by Python. This
    pins the other half: the real binary does not offer the flag.
    """

    result = _run(["recover-absent-validate-rows-text", "--help"], pycompat=False)

    assert result.returncode == 0, result.stderr
    assert "--input" in result.stdout
    assert "--prune-own-registration" not in result.stdout
