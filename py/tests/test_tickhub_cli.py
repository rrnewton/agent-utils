"""Tests for the tick-hub CLI surface (in-process, stdlib capture)."""

from __future__ import annotations

import contextlib
import io
import re
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

import pytest

from tick_hub import __version__
from tick_hub.cli import PROG, STATE_FILE_ENV, _load_userguide, main

_CONFIG = """
reminders:
  - name: sync
    cadence_secs: 21600
    emit: {kind: action, skill: git-sync, title: sync now}
  - name: backlog
    gate: {cmd: "echo count=7", when: always, capture: true}
    emit:
      kind: action
      skill: triage
      fields: {threshold: "5"}
      title: "{count} ready (> {threshold})"
  - name: bench
    requires_flags: [benchmark_enabled]
    emit: {kind: action, skill: run-benchmark, title: refresh}
health_checks:
  - name: db
    glob: /this/does/not/exist-*.sql
    threshold_secs: 3600
    detail: newest snapshot
"""

_STATE = "enabled: true\ntick_frequency_min: 30\nlabel: h\nflags:\n  benchmark_enabled: true\n"


@pytest.fixture(autouse=True)
def _isolated_fired_state(
    tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch
) -> Iterator[Path]:
    """Point the default fired-state at a throwaway dir so no tick writes into the repo checkout."""
    store = tmp_path_factory.mktemp("fired_state") / "state"
    monkeypatch.setenv(STATE_FILE_ENV, str(store))
    yield store


def _capture(args: list[str]) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = main(args)
    return rc, out.getvalue(), err.getvalue()


def _write(tmp: Path, name: str, text: str) -> str:
    path = tmp / name
    path.write_text(text, encoding="utf-8")
    return str(path)


def test_no_args_prints_help() -> None:
    rc, out, _ = _capture([])
    assert rc == 0
    assert PROG in out and "quickstart" in out


def test_quickstart_is_self_contained() -> None:
    rc, out, _ = _capture(["quickstart"])
    assert rc == 0
    for marker in ("Install", "output contract", "Reminders", "ops-state", "Exit codes"):
        assert marker in out
    assert "python3 -m pip install tick-hub" in out
    assert "agent-utils" not in out and "cargo install" not in out


def test_userguide_prints_embedded_guide() -> None:
    """`--userguide` prints the full embedded guide VERBATIM (byte-for-byte, no coloring)."""
    rc, out, _ = _capture(["--userguide"])
    assert rc == 0
    embedded = _load_userguide()
    assert out == embedded
    assert len(out) > 3000
    assert "tick-hub" in out


def test_list(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    rc, out, _ = _capture(["list", "--config", cfg])
    assert rc == 0
    assert "sync" in out and "backlog" in out and "db" in out


def test_json_and_yaml_render(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    rc, out, _ = _capture(["json", "--config", cfg])
    assert rc == 0 and '"reminders"' in out
    rc, out, _ = _capture(["yaml", "--config", cfg])
    assert rc == 0 and "reminders:" in out


def test_tick_dry_run_emits_expected_lines(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    state = _write(tmp_path, "s.yaml", _STATE)
    rc, out, err = _capture(
        ["tick", "--config", cfg, "--state", state, "--now", "0", "--no-header"]
    )
    assert rc == 0
    assert "HEALTH: db missing age_secs=NA" in out
    assert "NOTE: ops-state enabled=true tick_frequency_min=30 label=h" in out
    assert "ACTION: git-sync" in out
    assert 'ACTION: triage threshold=5 count=7 title="7 ready (> 5)"' in out
    assert "ACTION: run-benchmark" in out
    assert out.strip().splitlines()[-1] == "NOTE: emitted 3 instruction(s) this tick"
    assert "dry-run" in err  # dry-run notice on stderr


def test_tick_dry_run_does_not_persist(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    fired = tmp_path / "fired"
    rc, _, _ = _capture(["tick", "--config", cfg, "--now", "0", "--fired-state", str(fired)])
    assert rc == 0
    assert not fired.exists()  # dry-run writes nothing


def test_tick_flush_persists(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    fired = tmp_path / "fired"
    rc, _, err = _capture(
        ["tick", "--config", cfg, "--now", "1000", "--fired-state", str(fired), "--flush"]
    )
    assert rc == 0
    assert fired.exists()
    body = fired.read_text(encoding="utf-8")
    assert "sync=1000" in body and "backlog=1000" in body
    assert "persisted" in err


def test_tick_report_pending_is_compatible_with_flush_and_cadence(tmp_path: Path) -> None:
    cfg = _write(
        tmp_path,
        "quiet.yaml",
        """
reminders:
  - name: quiet
    cadence_secs: 3600
    gate: {cmd: "true", when: failure}
    emit: {kind: action, skill: warn, title: problem}
""",
    )
    fired = tmp_path / "fired"
    rc, out, err = _capture(
        [
            "tick",
            "--config",
            cfg,
            "--now",
            "1000",
            "--fired-state",
            str(fired),
            "--flush",
            "--report-pending",
            "--no-header",
        ]
    )
    assert rc == 0
    assert "CLEAN: quiet ran and found nothing to report" in out
    assert "quiet=1000" in fired.read_text(encoding="utf-8")
    assert "persisted" in err

    rc, out, _ = _capture(
        [
            "tick",
            "--config",
            cfg,
            "--now",
            "1001",
            "--fired-state",
            str(fired),
            "--report-pending",
            "--no-header",
        ]
    )
    assert rc == 0
    assert "CLEAN: quiet" not in out, "reporting must not bypass cadence"


def test_tick_flush_failure_is_a_controlled_usage_error(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    fired = tmp_path / "fired-dir"
    fired.mkdir()
    rc, _, err = _capture(
        ["tick", "--config", cfg, "--now", "1000", "--fired-state", str(fired), "--flush"]
    )
    assert rc == 2
    assert "cannot persist fired-state" in err
    assert not (tmp_path / "fired-dir.tmp").exists()


def test_tick_actualize_tick_frequency(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    state = _write(tmp_path, "s.yaml", _STATE)
    rc, out, _ = _capture(
        ["tick", "--config", cfg, "--state", state, "--now", "0",
         "--current-tick-min", "15", "--no-header"]
    )
    assert rc == 0
    assert "ACTION: actualize-tick-frequency desired=30 current=15" in out


def test_tick_flag_off_suppresses_reminder(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    state = _write(tmp_path, "s.yaml", "enabled: true\ntick_frequency_min: 30\nflags:\n  benchmark_enabled: false\n")
    rc, out, _ = _capture(["tick", "--config", cfg, "--state", state, "--now", "0", "--no-header"])
    assert rc == 0
    assert "run-benchmark" not in out


def test_tick_missing_state_uses_default(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    rc, out, err = _capture(["tick", "--config", cfg, "--state", str(tmp_path / "nope.yaml"), "--now", "0"])
    assert rc == 0
    assert "not found" in err  # loud fallback notice
    assert "NOTE: ops-state enabled=true" in out


def test_tick_bad_config_exits_2(tmp_path: Path) -> None:
    bad = _write(tmp_path, "bad.json", "not json")
    rc, _, err = _capture(["tick", "--config", bad, "--now", "0"])
    assert rc == 2
    assert "invalid JSON" in err


def test_tick_malformed_state_exits_2(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    bad_state = _write(tmp_path, "bad.yaml", "enabled: notabool\ntick_frequency_min: 30\n")
    rc, _, err = _capture(["tick", "--config", cfg, "--state", bad_state, "--now", "0"])
    assert rc == 2
    assert "invalid ops-state" in err


def test_state_subcommand(tmp_path: Path) -> None:
    state = _write(tmp_path, "s.yaml", _STATE)
    rc, out, _ = _capture(["state", "--state", state, "--current-tick-min", "60"])
    assert rc == 0
    assert "NOTE: ops-state enabled=true" in out
    assert "ACTION: actualize-tick-frequency desired=30 current=60" in out


def test_missing_config_file_exits_2() -> None:
    rc, _, err = _capture(["list", "--config", "/nonexistent/nope.yaml"])
    assert rc == 2
    assert PROG in err


@pytest.mark.parametrize("flag", ["--now", "--current-tick-min"])
def test_tick_numeric_flags_are_signed_i64(flag: str, tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    with pytest.raises(SystemExit) as raised:
        main(["tick", "--config", cfg, flag, "9223372036854775808"])
    assert raised.value.code == 2


def test_state_current_tick_numeric_flag_is_signed_i64(tmp_path: Path) -> None:
    state = _write(tmp_path, "s.yaml", _STATE)
    with pytest.raises(SystemExit) as raised:
        main(["state", "--state", state, "--current-tick-min", "-9223372036854775809"])
    assert raised.value.code == 2


@pytest.mark.parametrize(
    ("command", "flag", "value"),
    [
        ("tick", "--now", "-1"),
        ("tick", "--current-tick-min", "0"),
        ("state", "--current-tick-min", "0"),
    ],
)
def test_cli_numeric_flags_respect_domain(
    command: str, flag: str, value: str, tmp_path: Path
) -> None:
    first_flag = "--config" if command == "tick" else "--state"
    document = _CONFIG if command == "tick" else _STATE
    path = _write(tmp_path, f"{command}.yaml", document)
    with pytest.raises(SystemExit) as raised:
        main([command, first_flag, path, flag, value])
    assert raised.value.code == 2


def test_long_option_abbreviations_are_rejected(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    with pytest.raises(SystemExit) as raised:
        main(["tick", "--conf", cfg, "--now", "0"])
    assert raised.value.code == 2


@pytest.mark.parametrize("value", ["1_0", " 10", "١٠"])
def test_cli_integer_syntax_is_ascii_decimal(value: str, tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    with pytest.raises(SystemExit) as raised:
        main(["tick", "--config", cfg, "--now", value])
    assert raised.value.code == 2


def test_version_via_module() -> None:
    # Run in the py/ package root so `-m tick_hub` resolves regardless of pytest's invocation cwd.
    py_root = Path(__file__).resolve().parent.parent
    result = subprocess.run(
        [sys.executable, "-m", "tick_hub", "--version"],
        capture_output=True,
        text=True,
        check=True,
        cwd=str(py_root),
    )
    assert re.fullmatch(
        rf"{re.escape(PROG)} {re.escape(__version__)}\n"
        r"commit (?:[0-9a-f]{40}|unknown)\n", result.stdout)


def _json_doc(out: str) -> dict[str, object]:
    import json as _json

    doc = _json.loads(out)
    assert isinstance(doc, dict)
    return doc


def _error_doc(out: str, command: str | None, needle: str) -> None:
    doc = _json_doc(out)
    assert set(doc) == {"schema", "command", "error", "exit_code"}
    assert doc["schema"] == "tick-hub-error/v1"
    assert doc["command"] == command
    assert doc["exit_code"] == 2
    assert needle in str(doc["error"])


def _capture_refusal(args: list[str]) -> tuple[int, str, str]:
    out_io, err_io = io.StringIO(), io.StringIO()
    try:
        with contextlib.redirect_stdout(out_io), contextlib.redirect_stderr(err_io):
            rc = main(args)
    except SystemExit as exc:  # argparse refusals exit through SystemExit
        rc = int(exc.code or 0)
    return rc, out_io.getvalue(), err_io.getvalue()


def test_userguide_is_a_command_and_the_flag_still_works() -> None:
    for args in (["userguide"], ["--userguide"]):
        rc, out, err = _capture(args)
        assert rc == 0 and out == _load_userguide() and err == ""
    _, help_out, _ = _capture([])
    assert "userguide" in help_out and "--userguide" not in help_out
    assert "Nothing is discovered" in help_out and "Exit 0" in help_out


@pytest.mark.parametrize(
    "args",
    [
        ["--version", "tick"],
        ["-h", "tick"],
        ["-hx"],
        ["--help=tick"],
        ["--userguide", "tick", "--config", "ops.yaml"],
        ["tick", "--help", "--bogus"],
        ["tick", "--config", "x.yaml", "--help"],
        ["list", "--version"],
    ],
)
def test_help_version_and_the_alias_stand_alone(args: list[str]) -> None:
    rc, out, err = _capture(args)
    assert rc == 2 and out == "" and "stands alone" in err


@pytest.mark.parametrize(
    ("args", "flag"),
    [
        (["--config", "--help"], "--help"),
        (["--config", "--version"], "--version"),
        (["--now", "--userguide"], "--userguide"),
        (["list", "--state", "--help"], "--help"),
        (["list", "--state", "--version"], "--version"),
        (["list", "--now", "--userguide"], "--userguide"),
        (["list", "--state", "-hx"], "-h"),
        (["list", "--state", "--help=tick"], "--help"),
        (["state", "--config", "--help"], "--help"),
        (["catalog", "--config", "--help"], "--help"),
        (["json", "--state", "--help"], "--help"),
        (["yaml", "--fired-state", "--version"], "--version"),
        (["quickstart", "--current-tick-min", "--help"], "--help"),
        (["userguide", "--now", "--version"], "--version"),
        (["bogus", "--config", "--help"], "--help"),
        (["bogus", "--config", "--version"], "--version"),
        (["history", "--config", "--help"], "--help"),
    ],
)
def test_a_value_flag_from_another_command_cannot_hide_a_standalone_flag(
    args: list[str], flag: str
) -> None:
    # Argparse defers a flag the command doesn't take, so it would fire the
    # help or version action behind one; the scan has to agree with it.
    rc, out, err = _capture(args)
    assert rc == 2 and out == "" and f"{flag} stands alone" in err


@pytest.mark.parametrize(
    ("args", "command", "needle"),
    [
        (["--config", "--json"], None, "unrecognized arguments: --config"),
        (["bogus", "--config", "--json"], None, "invalid choice: 'bogus'"),
        (["history", "--config", "--json"], None, "invalid choice: 'history'"),
        (["list", "--state", "--json"], "list", "required: --config"),
        (["list", "--config", "x", "--state", "--json"], "list", "unrecognized arguments: --state"),
        (["state", "--config", "--json"], "state", "required: --state"),
        (["catalog", "--config", "--json"], "catalog", "unrecognized arguments: --config"),
        (["json", "--state", "--json"], "json", "required: --config"),
        (["yaml", "--fired-state", "--json"], "yaml", "required: --config"),
        (["quickstart", "--now", "--json"], "quickstart", "unrecognized arguments: --now"),
        (["userguide", "--now", "--json"], "userguide", "unrecognized arguments: --now"),
    ],
)
def test_a_value_flag_from_another_command_cannot_hide_a_json_request(
    args: list[str], command: str | None, needle: str
) -> None:
    rc, out, err = _capture_refusal(args)
    assert rc == 2
    _error_doc(out, command, needle)
    assert needle in err


@pytest.mark.parametrize(
    "args",
    [
        ["tick", "--config", "--json"],
        ["tick", "--config", "--help"],
        ["tick", "--config", "x", "--now", "--version"],
        ["tick", "--config", "x", "--current-tick-min", "--help"],
        ["state", "--current-tick-min", "--json"],
        ["state", "--state", "--help"],
        ["list", "--config", "--version"],
        ["catalog", "--config=--json"],
        ["catalog", "--config=--help"],
    ],
)
def test_a_commands_own_value_position_still_stays_text(args: list[str]) -> None:
    # The parser itself refuses a missing value at 2; the scan doesn't turn
    # that position into a document or a standalone flag, and a value
    # attached to a foreign flag isn't a word of its own either.
    rc, out, err = _capture_refusal(args)
    assert rc == 2 and out == "" and "stands alone" not in err


@pytest.mark.parametrize(
    ("command", "needle"),
    [("catalog", "copy-paste"), ("quickstart", "a guide is text"),
     ("userguide", "a guide is text")],
)
def test_a_repeated_json_flag_still_names_the_text_refusal(
    command: str, needle: str
) -> None:
    rc, out, err = _capture_refusal([command, "--json", "--json"])
    assert rc == 2
    _error_doc(out, command, needle)
    assert needle in err
    # Anything else beside the flag stays an unrecognized argument.
    rc, out, _ = _capture_refusal([command, "--json", "bogus"])
    assert rc == 2
    _error_doc(out, command, "unrecognized arguments: bogus")


def test_list_and_state_answer_one_json_document(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    rc, out, err = _capture(["list", "--config", cfg, "--json"])
    assert rc == 0 and err == ""
    doc = _json_doc(out)
    assert set(doc) == {"schema", "config_path", "config"}
    assert doc["schema"] == "tick-hub-list/v1" and doc["config_path"] == cfg
    # The config is the json command's canonical document, not a re-description.
    _, canonical, _ = _capture(["json", "--config", cfg])
    assert doc["config"] == _json_doc(canonical)

    state = _write(tmp_path, "s.yaml", _STATE)
    rc, out, err = _capture(["state", "--state", state, "--current-tick-min", "60", "--json"])
    assert rc == 0 and err == ""
    doc = _json_doc(out)
    assert set(doc) == {"schema", "state_path", "state", "current_tick_min", "lines"}
    assert doc["schema"] == "tick-hub-state/v1" and doc["current_tick_min"] == 60
    assert doc["state"] == {
        "enabled": True,
        "tick_frequency_min": 30,
        "label": "h",
        "flags": {"benchmark_enabled": True},
    }
    _, text, _ = _capture(["state", "--state", state, "--current-tick-min", "60"])
    assert doc["lines"] == text.splitlines()


def test_tick_json_refuses_before_any_gate_or_state(tmp_path: Path) -> None:
    marker = tmp_path / "gate-ran"
    cfg = _write(
        tmp_path,
        "c.yaml",
        "reminders:\n"
        "  - name: r\n"
        f'    gate: {{cmd: "touch {marker}", when: always}}\n'
        "    emit: {kind: note, title: hi}\n",
    )
    fired = tmp_path / "fired"
    rc, out, err = _capture(
        ["tick", "--config", cfg, "--fired-state", str(fired), "--flush", "--json"]
    )
    assert rc == 2
    _error_doc(out, "tick", "streams its line protocol")
    assert "streams its line protocol" in err
    assert not marker.exists() and not fired.exists()


@pytest.mark.parametrize(
    ("args", "command", "needle"),
    [
        (["bogus", "--json"], None, "invalid choice"),
        (["--json", "list", "--config", "x.yaml"], None, "unrecognized arguments: --json"),
        (["list", "--json"], "list", "required: --config"),
        (["list", "--config", "/nonexistent/nope.yaml", "--json"], "list", "nope.yaml"),
        (["state", "--state", "/nonexistent/nope.yaml", "--json"], "state", "invalid ops-state"),
        (["catalog", "--json"], "catalog", "copy-paste"),
        (["quickstart", "--json"], "quickstart", "a guide is text"),
        (["userguide", "--json"], "userguide", "a guide is text"),
        (["tick", "--config=", "--json"], "tick", "a path must not be empty"),
    ],
)
def test_refused_json_lines_answer_the_error_document(
    args: list[str], command: str | None, needle: str
) -> None:
    out_io, err_io = io.StringIO(), io.StringIO()
    try:
        with contextlib.redirect_stdout(out_io), contextlib.redirect_stderr(err_io):
            rc = main(args)
    except SystemExit as exc:  # argparse refusals exit through SystemExit
        rc = int(exc.code or 0)
    assert rc == 2
    _error_doc(out_io.getvalue(), command, needle)
    assert needle.split(":")[0] in err_io.getvalue() or "error" in err_io.getvalue()


def test_only_an_exact_json_flag_earns_a_document(tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    for args in (
        ["list", "--config", cfg, "--json=true"],
        ["list", "--config", "--json"],
        ["list", "--config", cfg, "--", "--json"],
        ["bogus"],
    ):
        out_io, err_io = io.StringIO(), io.StringIO()
        try:
            with contextlib.redirect_stdout(out_io), contextlib.redirect_stderr(err_io):
                rc = main(args)
        except SystemExit as exc:
            rc = int(exc.code or 0)
        assert rc == 2 and out_io.getvalue() == "", args


@pytest.mark.parametrize("flag", ["--config", "--state", "--fired-state"])
def test_an_empty_path_never_means_the_default(flag: str, tmp_path: Path) -> None:
    cfg = _write(tmp_path, "c.yaml", _CONFIG)
    args = ["tick", "--config", cfg, "--now", "0", f"{flag}="]
    if flag == "--config":
        args = ["tick", "--config=", "--now", "0"]
    with pytest.raises(SystemExit) as raised:
        main(args)
    assert raised.value.code == 2
