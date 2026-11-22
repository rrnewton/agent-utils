"""Typed refusals in recover-absent-validate-rows JSON (#2104).

Every refused row carries ``refusal_class`` and ``retryable``,
classified where the refusal is raised; a whole-command abort carries
them at the top level. An unclassed refusal must never reach the JSON.
"""

from __future__ import annotations

import io
import json
from contextlib import redirect_stdout
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    allow_test_host_for_absent_validate_recovery,
    create,
    make_project,
    make_validate_row_absent,
    mark_recorded_owner_dead,
    run_absent_validate_recovery,
    write_absent_validate_input,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _refused_payload(capsys: pytest.CaptureFixture[str]) -> dict[str, object]:
    payload: dict[str, object] = json.loads(capsys.readouterr().out)
    return payload


def _assert_classed(payload: dict[str, object], expected: str) -> None:
    rows = payload["rows"]
    assert isinstance(rows, list) and rows
    for row in rows:
        if row["outcome"] != "refused":
            continue
        assert row["refusal_class"] == expected
        assert row["retryable"] is (expected != "row")
    assert payload["refusal_class"] == expected
    assert payload["retryable"] is (expected != "row")


def test_row_class_for_changed_digest(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    made = create(
        project, slot="gone", agent="validate-a", branch=None,
        slot_type="validate",
    )
    assert made.returncode == 0, made.stderr
    record = mark_recorded_owner_dead(project, "gone")
    make_validate_row_absent(project, repository, record)
    input_path = write_absent_validate_input(project, [record])
    raw = json.loads(input_path.read_text())
    raw["rows"][0]["record_sha256"] = "0" * 64
    input_path.write_text(json.dumps(raw))
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    capsys.readouterr()
    assert run_absent_validate_recovery(
        project, input_path, apply=False, output_format="json"
    ) == 3
    _assert_classed(_refused_payload(capsys), "row")


def test_owner_class_for_live_recorded_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    made = create(
        project, slot="gone", agent="validate-a", branch=None,
        slot_type="validate",
    )
    assert made.returncode == 0, made.stderr
    config = wrkslots._load_config(str(project), "testhost")
    record = wrkslots._find_record(wrkslots._load_active(config), "gone")
    make_validate_row_absent(project, repository, record)
    input_path = write_absent_validate_input(project, [record])
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    capsys.readouterr()
    assert run_absent_validate_recovery(
        project, input_path, apply=True, output_format="json"
    ) == 3
    _assert_classed(_refused_payload(capsys), "owner")


def test_operator_class_for_partial_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    made = create(
        project, slot="gone", agent="validate-a", branch=None,
        slot_type="validate",
    )
    assert made.returncode == 0, made.stderr
    record = mark_recorded_owner_dead(project, "gone")
    make_validate_row_absent(project, repository, record)
    input_path = write_absent_validate_input(project, [record])
    config = wrkslots._load_config(str(project), "testhost")
    (config.control / "ACTIVE.testhost.json.tmp.1").write_text("partial")
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    capsys.readouterr()
    assert run_absent_validate_recovery(
        project, input_path, apply=False, output_format="json"
    ) == 3
    _assert_classed(_refused_payload(capsys), "operator")


def test_typed_refusal_classes_reach_json() -> None:
    """One typed refusal per remaining class, through the emitter."""

    item = wrkslots.AbsentValidateRow("testhost", "gone", 1, "0" * 64)
    cases: list[tuple[wrkslots.Refusal, str]] = [
        (wrkslots._LockBusy("locked"), "busy"),
        (
            wrkslots._SealInProgress(
                pid=4242, since="2026-11-22T00:00:00Z", journal=Path("seal")
            ),
            "busy",
        ),
        (wrkslots._ProcessEvidenceChanged("changed"), "moment"),
        (wrkslots._MountinfoCensusExceeded("too large"), "moment"),
        (wrkslots.StateError("partial"), "operator"),
    ]
    for refusal, expected in cases:
        buffer = io.StringIO()
        with redirect_stdout(buffer):
            wrkslots._emit_absent_validate_outcomes(
                [(item, "refused", str(refusal))], "json", refusal=refusal
            )
        payload = json.loads(buffer.getvalue())
        _assert_classed(payload, expected)


def test_unclassed_refusal_never_reaches_json() -> None:
    item = wrkslots.AbsentValidateRow("testhost", "gone", 1, "0" * 64)
    with pytest.raises(wrkslots.StateError):
        wrkslots._emit_absent_validate_outcomes(
            [(item, "refused", "plain")], "json"
        )
    refusal = wrkslots.Refusal("plain")
    refusal.refusal_class = None  # type: ignore[assignment]
    with pytest.raises(wrkslots.StateError):
        wrkslots._emit_absent_validate_outcomes(
            [(item, "refused", "plain")], "json", refusal=refusal
        )


def test_whole_command_abort_carries_top_level_class(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    missing = project / "missing.json"
    code = wrkslots.main(
        [
            "--project-root", str(project),
            "recover-absent-validate-rows",
            "--input", str(missing), "--format", "json",
        ]
    )
    assert code == 3
    payload = json.loads(capsys.readouterr().out)
    assert payload["status"] == "refused"
    assert payload["refusal_class"] in wrkslots.REFUSAL_CLASSES
    assert payload["retryable"] is (payload["refusal_class"] != "row")


def test_retryable_is_false_only_for_row() -> None:
    for name in wrkslots.REFUSAL_CLASSES:
        assert wrkslots._retryable_for(name) is (name != "row")
