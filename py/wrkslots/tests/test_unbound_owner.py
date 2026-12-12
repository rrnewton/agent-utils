"""#2645 wrkslots-slot-created-with-null-owner: an unbound owner is reported as unbound, not as dead.

``create`` without ``--owner-pid`` leaves the owner unbound by design (the agent binds itself with
``adopt``). A consumer's sweep once read that ``owner: null`` as a dead owner. These tests pin the
explicit, output-only answer: ``status`` and ``audit`` JSON rows carry ``owner_binding: "unbound"``
(bound and validate rows carry no such key, and the existing fields keep their meanings), the words
say the owner PROCESS is unknown and liveness_state decides, and ``doctor`` flags an agent slot
still unbound 15 minutes after create: with the exact ``adopt`` command only when the slot's
liveness_state in ``status --format json`` is "alive" (the text form does not print that field),
never for "dead" or "unverifiable", and with no ``adopt`` at all once a handoff is recorded.
"""

from __future__ import annotations

import dataclasses
import datetime as dt
import json
from pathlib import Path
from typing import cast

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import create, make_project


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _project_with_bound_and_unbound(tmp_path: Path) -> Path:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project, slot="bound1", agent="codex-1", branch="codex/bound1").returncode == 0
    made = create(project, slot="unbound1", agent="codex-2", branch="codex/unbound1", bind_owner=False)
    assert made.returncode == 0, made.stderr
    return project


def _run(project: Path, capsys: pytest.CaptureFixture[str], *args: str) -> tuple[int, str]:
    code = cli.main(["--project-root", str(project), *args])
    return code, capsys.readouterr().out


def _rows(document: dict[str, object], key: str) -> dict[str, dict[str, object]]:
    return {
        str(row["slot"]): row
        for row in cast("list[dict[str, object]]", document[key])
    }


def test_status_says_an_unbound_owner_is_unbound_not_dead(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_bound_and_unbound(tmp_path)
    code, out = _run(project, capsys, "status", "--format", "json")
    assert code == 0
    rows = _rows(json.loads(out), "active")
    unbound, bound = rows["unbound1"], rows["bound1"]
    # The existing fields keep their types and meanings.
    assert unbound["owner"] is None
    assert unbound["owner_state"] == "indeterminate"
    assert unbound["owner_detail"] == "no owner process generation is recorded"
    # The new, explicit answer.
    assert unbound["owner_binding"] == "unbound"
    assert unbound["owner_binding_detail"] == cli.UNBOUND_OWNER_TEXT == (
        "unbound: the owner process is unknown (never bound); a null owner is not "
        'evidence of death; liveness_state reports "alive", "dead" or "unverifiable"'
    )
    # A bound row carries no owner_binding, as rows from older wrkslots do not.
    assert "owner_binding" not in bound and "owner_binding_detail" not in bound
    code, text = _run(project, capsys, "status")
    assert code == 0
    lines = text.splitlines()
    row_index = next(i for i, line in enumerate(lines) if line.startswith("testhost/unbound1: "))
    assert "owner=indeterminate" in lines[row_index]  # the row line itself is unchanged
    assert lines[row_index + 1] == f"  owner: {cli.UNBOUND_OWNER_TEXT}"
    bound_index = next(i for i, line in enumerate(lines) if line.startswith("testhost/bound1: "))
    assert not lines[bound_index + 1].startswith("  owner: unbound")


def test_audit_rows_say_an_unbound_owner_explicitly(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_bound_and_unbound(tmp_path)
    code, out = _run(project, capsys, "audit", "--format", "json")
    assert code in (0, 1), out
    document = json.loads(out)
    rows = _rows(document, "slots" if "slots" in document else "rows")
    assert rows["unbound1"]["owner_binding"] == "unbound"
    assert "owner_binding" not in rows["bound1"]


def _record(project: Path, slot: str) -> cli.ActiveRecord:
    config = cli._load_config(str(project), "testhost")
    return cli._find_record(cli._load_active(config), slot)


def test_the_unbound_owner_threshold_and_message_are_pinned(tmp_path: Path) -> None:
    project = _project_with_bound_and_unbound(tmp_path)
    assert cli._UNBOUND_OWNER_FINDING_SECONDS == 15 * 60
    unbound = _record(project, "unbound1")
    created = cli._parse_timestamp(unbound.created_at, "created_at")
    at_threshold = created + dt.timedelta(seconds=15 * 60)
    assert cli._unbound_owner_finding(unbound, "testhost", now=at_threshold) is None
    finding = cli._unbound_owner_finding(
        unbound, "testhost", now=at_threshold + dt.timedelta(seconds=1)
    )
    assert finding is not None
    assert finding["kind"] == "unbound-owner"
    assert finding["slot"] == "unbound1"
    detail = str(finding["detail"])
    adopt = 'wrkslots adopt unbound1 --agent codex-2 --owner-pid "$PPID" --expected-generation 1'
    assert detail == (
        f"owner unbound more than 900s after create (created {unbound.created_at}): the owner "
        "process is unknown (never bound); a null owner is not evidence of death; liveness_state "
        "decides; if this slot's liveness_state in 'wrkslots status --format json' "
        f'is "alive", bind it from the agent\'s own tool shell with: {adopt}'
    )
    assert finding["remedy"] == (
        "read this slot's liveness_state in 'wrkslots status --format json' "
        "(the text form does not print it): "
        'if it is "alive", from the agent\'s own tool shell ($PPID is its harness '
        f"process): {adopt}; "
        'if it is "dead", never adopt: see '
        "'wrkslots recover-unbound-owner --help'; "
        'if it is "unverifiable", neither adopt nor recover it on this evidence: '
        "see liveness_detail, resolve why the liveness authority could not answer, "
        "then read it again; diagnosis alone authorizes no mutation"
    )
    # No live age in the words: the detail is the same at any later time.
    later = cli._unbound_owner_finding(
        unbound, "testhost", now=at_threshold + dt.timedelta(days=3)
    )
    assert later is not None and later["detail"] == finding["detail"]
    # Once a handoff is recorded (recover-unbound-owner keeps the owner null),
    # the finding offers no adopt: that would bind a live owner and block the removal.
    handed_off = dataclasses.replace(
        unbound,
        handoff=cli.Handoff(
            recorded_at="2026-11-30T12:00:00Z",
            validation=("checked by hand",),
            limitations=(),
            continuation="remove after review",
        ),
    )
    pending = cli._unbound_owner_finding(handed_off, "testhost", now=at_threshold + dt.timedelta(seconds=1))
    assert pending is not None
    assert str(pending["detail"]) == (
        f"owner unbound more than 900s after create (created {unbound.created_at}): the owner "
        "process is unknown (never bound); a null owner is not evidence of death; liveness_state "
        "decides; handoff pending (recorded 2026-11-30T12:00:00Z): the slot awaits removal"
    )
    assert "wrkslots adopt" not in str(pending["remedy"])
    assert "do not adopt it" in str(pending["remedy"])
    # A bound owner is never flagged, however old.
    bound = _record(project, "bound1")
    assert cli._unbound_owner_finding(
        bound, "testhost", now=at_threshold + dt.timedelta(days=30)
    ) is None


def test_an_ownerless_validate_row_is_not_flagged(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="val1", slot_type="validate", branch=None, bind_owner=False)
    assert made.returncode == 0, made.stderr
    record = _record(project, "val1")
    assert record.owner is None  # an ownerless validate row: its run is its liveness authority
    created = cli._parse_timestamp(record.created_at, "created_at")
    assert cli._unbound_owner_finding(
        record, "testhost", now=created + dt.timedelta(days=1)
    ) is None
    code, out = _run(project, capsys, "status", "--format", "json")
    assert code == 0
    row = _rows(json.loads(out), "active")["val1"]
    assert row["owner"] is None and "owner_binding" not in row
    # Absent from audit JSON and from the doctor CLI too, however old the row.
    code, out = _run(project, capsys, "audit", "--format", "json")
    assert code in (0, 1), out
    document = json.loads(out)
    audit_rows = _rows(document, "slots" if "slots" in document else "rows")
    assert "owner_binding" not in audit_rows["val1"]
    monkeypatch.setattr(cli, "_UNBOUND_OWNER_FINDING_SECONDS", -1)
    for extra in ([], ["--quick"]):
        code, out = _run(project, capsys, "doctor", *extra, "--format", "json")
        assert code == 0
        findings = cast("list[dict[str, object]]", json.loads(out)["findings"])
        assert not [item for item in findings if item["kind"] == "unbound-owner"], extra


@pytest.mark.parametrize("quick", (False, True))
def test_doctor_reports_an_unbound_owner_past_the_threshold(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    quick: bool,
) -> None:
    project = _project_with_bound_and_unbound(tmp_path)
    extra = ["--quick"] if quick else []
    code, out = _run(project, capsys, "doctor", *extra, "--format", "json")
    assert code == 0
    kinds = [str(item["kind"]) for item in cast("list[dict[str, object]]", json.loads(out)["findings"])]
    assert "unbound-owner" not in kinds  # just created: under the 15-minute threshold
    monkeypatch.setattr(cli, "_UNBOUND_OWNER_FINDING_SECONDS", -1)
    code, out = _run(project, capsys, "doctor", *extra, "--format", "json")
    assert code == 0
    findings = [
        item
        for item in cast("list[dict[str, object]]", json.loads(out)["findings"])
        if item["kind"] == "unbound-owner"
    ]
    assert [item["slot"] for item in findings] == ["unbound1"]
    code, text = _run(project, capsys, "doctor", *extra)
    assert code == 0
    if quick:
        # The quick form prints counts per kind only.
        assert any(line.split() == ["1", "unbound-owner"] for line in text.splitlines()), text
    else:
        assert any(
            line.startswith("unbound-owner: unbound1: owner unbound more than ")
            for line in text.splitlines()
        ), text
