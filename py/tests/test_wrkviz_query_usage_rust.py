"""Differential: Rust `wrkviz query usage` against the Python oracle (#2684).

The archive is built once by the Python edition from a synthetic Codex sessions
tree whose turns carry models and normalized token counters (including a
rate-limit-only repeat row that must not double-count). Every query spelling
below must produce byte-identical stdout and stderr and the same exit code in
both editions. Fixtures only; no live sessions tree.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

import pytest

from tests.wrkviz_rust_binary import rust_wrkvizd

AU_ROOT = Path(__file__).resolve().parents[2]
PYTHON_WRKVIZ = AU_ROOT / "py" / "bin" / "wrkviz"
SECRET_TEXT = "SYNTHETIC-SECRET-TRANSCRIPT-TEXT"


def _cli(args: list[str], *, rust: bool) -> subprocess.CompletedProcess[str]:
    if rust:
        command = [str(rust_wrkvizd()), *args]
    else:
        command = [sys.executable, str(PYTHON_WRKVIZ), *args]
    return subprocess.run(
        command, cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=900,
    )


def _check(args: list[str]) -> subprocess.CompletedProcess[str]:
    oracle = _cli(args, rust=False)
    result = _cli(args, rust=True)
    assert result.returncode == oracle.returncode, (result.stderr, oracle.stderr)
    assert result.stdout == oracle.stdout
    assert result.stderr == oracle.stderr
    return oracle


def _iso(seconds: float) -> str:
    return datetime.fromtimestamp(seconds, timezone.utc).isoformat().replace(
        "+00:00", "Z")


def _line(ts: float, kind: str, payload: dict[str, object]) -> bytes:
    record = {"timestamp": _iso(ts), "type": kind, "payload": payload}
    return json.dumps(record, sort_keys=True).encode() + b"\n"


@pytest.fixture(scope="module")
def archive(tmp_path_factory: pytest.TempPathFactory) -> Path:
    base = tmp_path_factory.mktemp("wrkviz-usage")
    sessions = base / "sessions" / "2026" / "08" / "05"
    sessions.mkdir(parents=True)
    root = "root-thread"
    usage_1 = {
        "last_token_usage": {
            "input_tokens": 100, "cached_input_tokens": 40,
            "cache_write_input_tokens": 10, "output_tokens": 25,
            "reasoning_output_tokens": 5, "total_tokens": 125},
        "total_token_usage": {
            "input_tokens": 100, "cached_input_tokens": 40,
            "cache_write_input_tokens": 10, "output_tokens": 25,
            "reasoning_output_tokens": 5, "total_tokens": 125}}
    usage_2 = {
        "last_token_usage": {
            "input_tokens": 50, "cached_input_tokens": 10,
            "cache_write_input_tokens": 0, "output_tokens": 5,
            "reasoning_output_tokens": 1, "total_tokens": 55},
        "total_token_usage": {
            "input_tokens": 150, "cached_input_tokens": 50,
            "cache_write_input_tokens": 10, "output_tokens": 30,
            "reasoning_output_tokens": 6, "total_tokens": 180}}
    lines = [
        _line(1000, "session_meta", {
            "id": root, "session_id": root, "timestamp": _iso(1000),
            "cwd": "/work/project", "source": "cli"}),
        _line(1010, "event_msg", {
            "type": "task_started", "turn_id": "turn-1", "started_at": 1010}),
        _line(1011, "turn_context", {"turn_id": "turn-1", "model": "fixture-a"}),
        _line(1012, "event_msg", {"type": "token_count", "info": usage_1}),
        _line(1013, "event_msg", {"type": "token_count", "info": usage_1}),
        _line(1014, "event_msg", {"type": "token_count", "info": usage_2}),
        _line(1050, "event_msg", {
            "type": "task_complete", "turn_id": "turn-1",
            "started_at": 1010, "completed_at": 1050,
            "last_agent_message": SECRET_TEXT}),
        _line(2010, "event_msg", {
            "type": "task_started", "turn_id": "turn-2", "started_at": 2010}),
        _line(2050, "event_msg", {
            "type": "task_complete", "turn_id": "turn-2",
            "started_at": 2010, "completed_at": 2050}),
    ]
    (sessions / "rollout-root.jsonl").write_bytes(b"".join(lines))
    out = base / "archive"
    result = _cli(
        ["ingest", "--output", str(out), "--team", "usage-team",
         "--sessions-root", str(base / "sessions"), "--root-session", root,
         "--timezone", "UTC"],
        rust=False,
    )
    assert result.returncode == 0, result.stderr
    return out


@pytest.fixture(scope="module")
def archive_eastern(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Same shape, ingested with the DEFAULT zone (America/New_York).

    The turn starts 2026-01-02T02:30:00Z, which is 2026-01-01 21:30 in
    Eastern: day bucketing must use the team zone in both editions, or the
    `--by day` row drifts a day near midnight.
    """
    base = tmp_path_factory.mktemp("wrkviz-usage-et")
    sessions = base / "sessions" / "2026" / "01" / "02"
    sessions.mkdir(parents=True)
    root = "root-thread"
    start = datetime(2026, 1, 2, 2, 30, tzinfo=timezone.utc).timestamp()
    lines = [
        _line(start, "session_meta", {
            "id": root, "session_id": root, "timestamp": _iso(start),
            "cwd": "/work/project", "source": "cli"}),
        _line(start + 10, "event_msg", {
            "type": "task_started", "turn_id": "turn-1",
            "started_at": int(start) + 10}),
        _line(start + 11, "turn_context", {"turn_id": "turn-1", "model": "fixture-a"}),
        _line(start + 12, "event_msg", {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 100, "cached_input_tokens": 40,
                    "cache_write_input_tokens": 10, "output_tokens": 25,
                    "reasoning_output_tokens": 5, "total_tokens": 125},
                "total_token_usage": {
                    "input_tokens": 100, "cached_input_tokens": 40,
                    "cache_write_input_tokens": 10, "output_tokens": 25,
                    "reasoning_output_tokens": 5, "total_tokens": 125}}}),
        _line(start + 50, "event_msg", {
            "type": "task_complete", "turn_id": "turn-1",
            "started_at": int(start) + 10, "completed_at": int(start) + 50}),
    ]
    (sessions / "rollout-root.jsonl").write_bytes(b"".join(lines))
    out = base / "archive"
    result = _cli(
        ["ingest", "--output", str(out), "--team", "usage-et",
         "--sessions-root", str(base / "sessions"), "--root-session", root],
        rust=False,
    )
    assert result.returncode == 0, result.stderr
    return out


def test_usage_day_buckets_use_the_team_zone(archive_eastern: Path) -> None:
    oracle = _check(
        ["query", "--output", str(archive_eastern), "--format", "json",
         "usage", "--by", "day"]
    )
    (group,) = json.loads(oracle.stdout)["groups"]
    assert group["day"] == "2026-01-01"
    windowed = _check(
        ["query", "--output", str(archive_eastern), "--format", "json",
         "usage", "--by", "team,model,day",
         "--since", "2026-01-01", "--until", "2026-01-02"]
    )
    selected = json.loads(windowed.stdout)
    assert selected["groups"], "the Eastern window must select the turn"
    assert selected["coverage"]["turns_with_usage"] == 1
    empty = _check(
        ["query", "--output", str(archive_eastern), "--format", "json",
         "usage", "--by", "day",
         "--since", "2026-01-02", "--until", "2026-01-03"]
    )
    assert json.loads(empty.stdout)["groups"] == []


def test_usage_orc_relabel_matches_python(archive: Path, tmp_path: Path) -> None:
    """An unstamped Orc team reports its provider gap, never pre-usage-archive."""
    sys.path.insert(0, str(AU_ROOT / "py"))
    from wrkviz.build_store import team_build_root

    # Copy the whole fixture parent: the build store lives beside the archive.
    shutil.copytree(archive.parent, tmp_path / "orc")
    copied = tmp_path / "orc" / archive.name
    raw_path = team_build_root(copied, "usage-team") / "raw" / "team.json"
    stored = json.loads(raw_path.read_text(encoding="utf-8"))
    stored["provider"] = "orc"
    stored.pop("usage_counters_recorded", None)
    raw_path.write_text(json.dumps(stored), encoding="utf-8")

    oracle = _check(["query", "--output", str(copied), "--format", "text", "usage"])
    assert "Gap: orc-no-usage-fields (1 turns)" in oracle.stdout
    assert "pre-usage-archive" not in oracle.stdout


def test_usage_text_matches_python(archive: Path) -> None:
    oracle = _check(["query", "--output", str(archive), "--format", "text", "usage"])
    assert SECRET_TEXT not in oracle.stdout
    assert "fixture-a" in oracle.stdout
    assert "Total" in oracle.stdout and "Uncached" in oracle.stdout
    # One mixed session: a counter-less turn is not a session without usage.
    assert "Sessions without usage: 0" in oracle.stdout
    assert "Turns without usage: 1" in oracle.stdout
    coverage = json.loads(
        _check(["query", "--output", str(archive), "--format", "json", "usage"]).stdout
    )["coverage"]
    assert coverage["sessions_read"] == 1
    assert coverage["sessions_without_usage"] == 0
    assert coverage["turns_without_usage"] == 1


@pytest.mark.parametrize("fmt", ["json", "jsonl", "markdown"])
def test_usage_formats_match_python(archive: Path, fmt: str) -> None:
    _check(["query", "--output", str(archive), "--format", fmt, "usage"])


def test_usage_groupings_and_windows_match_python(archive: Path) -> None:
    _check(["query", "--output", str(archive), "--format", "text",
            "usage", "--by", "team,model,day"])
    _check(["query", "--output", str(archive), "--format", "text",
            "usage", "--by", "model"])
    # The fixture turns sit at epoch ~1010s: in the archive's UTC team timezone
    # that is 1970-01-01; the window must actually select them.
    _check(["query", "--output", str(archive), "--format", "text",
            "usage", "--since", "1970-01-01", "--until", "1970-01-02"])
    selected = _check(["query", "--output", str(archive), "--format", "json",
                       "usage", "--since", "1970-01-01", "--until", "1970-01-02"])
    assert json.loads(selected.stdout)["groups"]
    _check(["query", "--output", str(archive), "--format", "text",
            "usage", "--team", "usage-team"])
    _check(["query", "--output", str(archive), "--format", "json",
            "usage", "--by", "day"])


def test_usage_help_and_errors_match_python(archive: Path) -> None:
    _check(["query", "--help"])
    _check(["query", "usage", "--help"])
    bad = _check(["query", "--output", str(archive), "usage", "--by", "bogus"])
    assert bad.returncode == 2


@pytest.mark.parametrize(
    "spelling", ["26-01-05", "2026-1-5", "20260101", "0000-01-01"]
)
def test_usage_rejects_non_iso_dates_in_both_editions(
    archive: Path, spelling: str
) -> None:
    bad = _check(
        ["query", "--output", str(archive), "usage", "--since", spelling]
    )
    assert bad.returncode == 2


def test_usage_rejects_a_repeated_team_in_both_editions(archive: Path) -> None:
    """`--team a --team a` must refuse, not silently double every counter."""
    args = ["query", "--output", str(archive), "usage",
            "--team", "usage-team", "--team", "usage-team"]
    oracle = _cli(args, rust=False)
    result = _cli(args, rust=True)
    assert oracle.returncode == result.returncode == 2
    assert oracle.stdout == result.stdout == ""
    assert oracle.stderr == result.stderr
    assert "usage query team selection contains duplicates" in oracle.stderr


def test_usage_jsonl_is_one_compact_line(archive: Path) -> None:
    """`--format jsonl` is one JSON object per line, not pretty JSON."""
    oracle = _check(["query", "--output", str(archive), "--format", "jsonl", "usage"])
    assert oracle.stdout.count("\n") == 1
    assert json.loads(oracle.stdout)["groups"]
    pretty = _check(["query", "--output", str(archive), "--format", "json", "usage"])
    assert json.loads(oracle.stdout) == json.loads(pretty.stdout)
    assert pretty.stdout.count("\n") > 1


def test_usage_error_order_matches_python(archive: Path) -> None:
    """Argparse names the missing --output before unknown args; --by before dates."""
    missing = _check(["query", "usage", "--bogus"])
    assert missing.returncode == 2
    assert "the following arguments are required: --output" in missing.stderr
    bad_by = _check(["query", "--output", str(archive), "usage",
                     "--by", "bogus", "--since", "26-01-05"])
    assert bad_by.returncode == 2
    assert "--by names unknown field(s): bogus" in bad_by.stderr


def test_usage_rejects_negative_stored_counters(archive: Path, tmp_path: Path) -> None:
    """A crafted negative counter refuses in both editions, never totals negative."""
    sys.path.insert(0, str(AU_ROOT / "py"))
    from wrkviz.build_store import team_build_root

    shutil.copytree(archive.parent, tmp_path / "negative")
    copied = tmp_path / "negative" / archive.name
    raw_path = team_build_root(copied, "usage-team") / "raw" / "team.json"
    stored = json.loads(raw_path.read_text(encoding="utf-8"))
    (held,) = [turn for turn in stored["turns"] if "usage" in turn]
    held["usage"]["input_tokens"] = -1
    raw_path.write_text(json.dumps(stored), encoding="utf-8")

    bad = _check(["query", "--output", str(copied), "--format", "text", "usage"])
    assert bad.returncode == 2
    assert "token counts must be non-negative" in bad.stderr
