"""#2645: the Rust edition says "unbound (not dead)" in the same words as the Python edition.

The status parity fixture's ``slot-none`` row is an agent slot created long ago whose owner was
never bound, beside rows with live, dead, foreign and init owners. Both editions must mark only
that row, in ``status`` (JSON and text), ``audit`` JSON and ``doctor`` (full and ``--quick``).
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import cast

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_status_state_rust import _fixture, _root

AU_ROOT = Path(__file__).resolve().parents[3]
ADOPT = 'wrkslots adopt slot-none --agent agent-e --owner-pid "$PPID" --expected-generation 1'


def _python(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _rust(root: Path, command: str, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), command, "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


def _both(root: Path, python_args: list[str], rust_args: list[str]) -> tuple[str, str]:
    python_result = _python(root, *python_args)
    rust_result = _rust(root, *rust_args)
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    return python_result.stdout, rust_result.stdout


def _rows(document: dict[str, object], key: str) -> dict[str, dict[str, object]]:
    return {str(row["slot"]): row for row in cast("list[dict[str, object]]", document[key])}


def test_status_marks_only_the_unbound_agent_row_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_out, rust_out = _both(
        root, ["status", "--format", "json"], ["status-text", "--format", "json"]
    )
    for out in (python_out, rust_out):
        rows = _rows(json.loads(out), "active")
        marked = {slot for slot, row in rows.items() if "owner_binding" in row}
        assert marked == {"slot-none"}
        row = rows["slot-none"]
        assert row["owner_binding"] == "unbound"
        assert str(row["owner_binding_detail"]).startswith("unbound (not dead): ")
        assert row["owner"] is None and row["owner_state"] == "indeterminate"
    python_text, rust_text = _both(root, ["status"], ["status-text"])
    for text in (python_text, rust_text):
        lines = text.splitlines()
        row_index = next(i for i, line in enumerate(lines) if line.startswith("node-a/slot-none: "))
        assert lines[row_index + 1].startswith("  owner: unbound (not dead): ")
        assert sum(line.startswith("  owner: unbound") for line in lines) == 1


def _unbound_findings(out: str) -> list[dict[str, object]]:
    findings = cast("list[dict[str, object]]", json.loads(out)["findings"])
    return [item for item in findings if item["kind"] == "unbound-owner"]


def test_doctor_reports_the_same_unbound_owner_finding_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    for extra in ([], ["--quick"]):
        python_out, rust_out = _both(
            root,
            ["doctor", *extra, "--format", "json"],
            ["doctor-text", *extra, "--format", "json"],
        )
        python_findings = _unbound_findings(python_out)
        assert python_findings == _unbound_findings(rust_out), extra
        assert [item["slot"] for item in python_findings] == ["slot-none"]
        detail = str(python_findings[0]["detail"])
        assert detail.startswith(
            "owner unbound (not dead) more than 900s after create (created 2026-10-26T00:00:00Z): "
        )
        assert detail.endswith(ADOPT)
        assert str(python_findings[0]["remedy"]).startswith(
            f"from the agent's own tool shell ($PPID is its harness process): {ADOPT}; "
        )
    python_text, rust_text = _both(root, ["doctor"], ["doctor-text"])
    for text in (python_text, rust_text):
        assert [line for line in text.splitlines() if line.startswith("unbound-owner: ")] == [
            f"unbound-owner: slot-none: {detail}"
        ]


def test_audit_rows_mark_the_unbound_agent_row_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    # The records name ../upstream-repo as their source repository; give the audit one.
    upstream = tmp_path / "upstream-repo"
    upstream.mkdir()
    subprocess.run(["git", "init", "-q", str(upstream)], check=True, timeout=60)
    subprocess.run(
        ["git", "-C", str(upstream), "commit", "-q", "--allow-empty", "-m", "seed"],
        check=True, timeout=60,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"},
    )
    python_result = _python(root, "audit", "--format", "json")
    rust_result = _rust(root, "audit-text", "--format", "json")
    assert rust_result.returncode == python_result.returncode, (
        rust_result.stderr, python_result.stderr,
    )
    marks: list[dict[str, object]] = []
    for out in (python_result.stdout, rust_result.stdout):
        document = json.loads(out)
        rows = _rows(document, "slots")
        marks.append({slot: row.get("owner_binding") for slot, row in rows.items()})
    assert marks[0] == marks[1]
    assert {slot for slot, mark in marks[0].items() if mark is not None} == {"slot-none"}
    assert marks[0]["slot-none"] == "unbound"
