"""#2645: the Rust edition reports an unbound owner in the same words as the Python edition.

The status parity fixture's ``slot-none`` row is an agent slot created long ago whose owner was
never bound, beside rows with live, dead, foreign and init owners. This module adds three rows:
``slot-fresh`` (unbound, created a day in the future, so its age is negative: marked, never
flagged however long the runs take), ``slot-handoff`` (unbound,
old, with a recorded handoff: flagged without any adopt suggestion) and ``slot-val`` (an ownerless
validate row: never marked or flagged). Both editions must agree in ``status`` (JSON and text),
``audit`` JSON and ``doctor`` (full and ``--quick``).
"""

from __future__ import annotations

import datetime as dt
import json
import os
import subprocess
from pathlib import Path
from typing import cast

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_status_state_rust import _fixture, _record, _root

AU_ROOT = Path(__file__).resolve().parents[3]
ADOPT = 'wrkslots adopt slot-none --agent agent-e --owner-pid "$PPID" --expected-generation 1'
HEAD = (
    "owner unbound more than 900s after create (created 2026-10-26T00:00:00Z): the owner process "
    "is unknown (never bound); a null owner is not evidence of death; liveness_state decides"
)
HANDOFF = {
    "recorded_at": "2026-10-27T00:00:00Z",
    "validation": ["checked by hand"],
    "limitations": [],
    "continuation": "remove after review",
}
MARKED = {"slot-none", "slot-fresh", "slot-handoff"}


def _unbound_fixture(root: Path) -> None:
    _fixture(root)
    path = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(path.read_text())
    fresh = _record("slot-fresh", "agent-g", None, heartbeat_age=0)
    # A day in the future, not "now": the 900 s threshold must never be reachable by the
    # length of the six subprocess runs on a hot host (owner rule: no real-time-sensitive tests).
    fresh["created_at"] = (
        dt.datetime.now(dt.timezone.utc) + dt.timedelta(days=1)
    ).strftime("%Y-%m-%dT%H:%M:%SZ")
    validate = {**_record("slot-val", "agent-h", None), "slot_type": "validate"}
    checkouts = cast("list[dict[str, object]]", validate["checkouts"])
    validate["checkouts"] = [{**checkouts[0], "path": "worktrees/validate/slot-val/repo"}]
    handed_off = {**_record("slot-handoff", "agent-i", None), "handoff": HANDOFF}
    document["slots"].extend([fresh, validate, handed_off])
    path.write_text(json.dumps(document))


def _audit_fixture(root: Path) -> None:
    """The unbound fixture with every heartbeat inside a ten-day TTL.

    An expired heartbeat on a dead owner makes the audit run its all-process census,
    which reads every process through sudo (#2685: a test never reaches a wrkslots sudo
    site). The owner-binding marks under test never depend on that census. A long TTL,
    not a fresh heartbeat, so the run's length on a hot host never matters.
    """

    _unbound_fixture(root)
    path = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(path.read_text())
    for row in document["slots"]:
        row["heartbeat_ttl_seconds"] = 10 * 24 * 3600
    path.write_text(json.dumps(document))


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
    _unbound_fixture(root)
    python_out, rust_out = _both(
        root, ["status", "--format", "json"], ["status-text", "--format", "json"]
    )
    for out in (python_out, rust_out):
        rows = _rows(json.loads(out), "active")
        marked = {slot for slot, row in rows.items() if "owner_binding" in row}
        assert marked == MARKED  # never the ownerless validate row
        assert rows["slot-val"]["owner"] is None
        row = rows["slot-none"]
        assert row["owner_binding"] == "unbound"
        assert row["owner_binding_detail"] == (
            "unbound: the owner process is unknown (never bound); a null owner is not "
            'evidence of death; liveness_state reports "alive", "dead" or "unverifiable"'
        )
        assert row["owner"] is None and row["owner_state"] == "indeterminate"
    python_text, rust_text = _both(root, ["status"], ["status-text"])
    for text in (python_text, rust_text):
        lines = text.splitlines()
        for slot in MARKED:
            row_index = next(
                i for i, line in enumerate(lines) if line.startswith(f"node-a/{slot}: ")
            )
            assert lines[row_index + 1].startswith(
                "  owner: unbound: the owner process is unknown (never bound); "
            )
        assert sum(line.startswith("  owner: unbound") for line in lines) == len(MARKED)
    assert [
        line for line in python_text.splitlines() if line.startswith("  owner: unbound")
    ] == [line for line in rust_text.splitlines() if line.startswith("  owner: unbound")]


def _unbound_findings(out: str) -> list[dict[str, object]]:
    findings = cast("list[dict[str, object]]", json.loads(out)["findings"])
    return [item for item in findings if item["kind"] == "unbound-owner"]


def test_doctor_reports_the_same_unbound_owner_finding_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _unbound_fixture(root)
    for extra in ([], ["--quick"]):
        python_out, rust_out = _both(
            root,
            ["doctor", *extra, "--format", "json"],
            ["doctor-text", *extra, "--format", "json"],
        )
        python_findings = _unbound_findings(python_out)
        assert python_findings == _unbound_findings(rust_out), extra
        # Not the fresh row (negative age), never the ownerless validate row.
        by_slot = {str(item["slot"]): item for item in python_findings}
        assert set(by_slot) == {"slot-none", "slot-handoff"}
        none = by_slot["slot-none"]
        assert none["detail"] == (
            f"{HEAD}; if this slot's liveness_state in 'wrkslots status --format json' "
            f'is "alive", bind it from the agent\'s own tool shell with: {ADOPT}'
        )
        assert none["remedy"] == (
            "read this slot's liveness_state in 'wrkslots status --format json' "
            "(the text form does not print it): "
            'if it is "alive", from the agent\'s own tool shell ($PPID is its harness '
            f"process): {ADOPT}; "
            'if it is "dead", never adopt: see '
            "'wrkslots recover-unbound-owner --help'; "
            'if it is "unverifiable", neither adopt nor recover it on this evidence: '
            "see liveness_detail, resolve why the liveness authority could not answer, "
            "then read it again; diagnosis alone authorizes no mutation"
        )
        handed_off = by_slot["slot-handoff"]
        assert str(handed_off["detail"]).endswith(
            "; handoff pending (recorded 2026-10-27T00:00:00Z): the slot awaits removal"
        )
        assert "adopt " not in str(handed_off["detail"])
        assert "wrkslots adopt" not in str(handed_off["remedy"])
        assert "do not adopt it" in str(handed_off["remedy"])
    python_text, rust_text = _both(root, ["doctor"], ["doctor-text"])
    for text in (python_text, rust_text):
        lines = [line for line in text.splitlines() if line.startswith("unbound-owner: ")]
        assert [line.split(": ", 2)[1] for line in lines] == ["slot-none", "slot-handoff"]
        assert lines[0] == f"unbound-owner: slot-none: {none['detail']}"


def test_audit_rows_mark_the_unbound_agent_row_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _audit_fixture(root)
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
    assert {slot for slot, mark in marks[0].items() if mark is not None} == MARKED
    assert marks[0]["slot-none"] == "unbound"
    assert marks[0]["slot-val"] is None  # the ownerless validate row is never marked
