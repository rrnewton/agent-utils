"""Per-turn model + token counters at ingest, and the counts-only usage query (#2684).

All fixtures are synthetic. The numeric relations they encode are the ones verified
against real transcripts (into scratch only): Codex and Muse report an input counter
that includes cache reads (and cache writes), Claude reports cache counters separately
from input, and reasoning is a subset of output everywhere, so no fixture adds it twice.
"""

from __future__ import annotations

import json
from datetime import date, datetime, timezone
from pathlib import Path

import pytest

from wrkviz.build_store import team_build_root
from wrkviz.cli import main as cli_main
from wrkviz.claude import load_claude_team
from wrkviz.model import Turn, TurnUsage
from wrkviz.model_io import team_from_json_obj
from wrkviz.muse import load_muse_team
from wrkviz.pipeline import ingest_claude, ingest_codex, ingest_muse, load_archived_team
from wrkviz.usage_query import archive_usage, format_usage, parse_by


SECRET_TEXT = "SYNTHETIC-SECRET-TRANSCRIPT-TEXT"


def _iso(seconds: float) -> str:
    return datetime.fromtimestamp(seconds, timezone.utc).isoformat().replace("+00:00", "Z")


def _codex_line(timestamp: float, kind: str, payload: dict[str, object]) -> bytes:
    record = {"timestamp": _iso(timestamp), "type": kind, "payload": payload}
    return json.dumps(record, sort_keys=True).encode() + b"\n"


def _ingest_codex_usage(tmp_path: Path) -> Path:
    sessions = tmp_path / "codex-sessions"
    day = sessions / "2026" / "08" / "05"
    day.mkdir(parents=True)
    base = 1_767_312_000  # 2026-01-02, so day-window queries see the turn
    lines = [
        _codex_line(base, "session_meta", {
            "id": "root-thread", "session_id": "root-thread",
            "timestamp": _iso(base), "cwd": "/work/synthetic", "source": "cli",
        }),
        _codex_line(base + 1, "event_msg", {
            "type": "task_started", "turn_id": "turn-1", "started_at": base + 1,
        }),
        _codex_line(base + 2, "turn_context", {
            "turn_id": "turn-1", "model": "synthetic-codex-model",
        }),
        # input 1000 includes cached 300 and cache-write 100 (300+100 <= 1000), so the
        # stored uncached input is 600. A turn's usage sums its model calls: the second
        # call adds (400, 50, 100, 0); the third row repeats the second call's
        # cumulative total unchanged (a rate-limit-only repeat) and must be skipped.
        _codex_line(base + 3, "event_msg", {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 1000, "cached_input_tokens": 300,
                    "cache_write_input_tokens": 100, "output_tokens": 200,
                    "reasoning_output_tokens": 50, "total_tokens": 1200,
                },
                "total_token_usage": {
                    "input_tokens": 1000, "cached_input_tokens": 300,
                    "cache_write_input_tokens": 100, "output_tokens": 200,
                    "reasoning_output_tokens": 50, "total_tokens": 1200,
                },
            },
        }),
        _codex_line(base + 3.5, "event_msg", {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 500, "cached_input_tokens": 100,
                    "cache_write_input_tokens": 0, "output_tokens": 50,
                    "reasoning_output_tokens": 10, "total_tokens": 550,
                },
                "total_token_usage": {
                    "input_tokens": 1500, "cached_input_tokens": 400,
                    "cache_write_input_tokens": 100, "output_tokens": 250,
                    "reasoning_output_tokens": 60, "total_tokens": 1750,
                },
            },
        }),
        _codex_line(base + 3.6, "event_msg", {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 500, "cached_input_tokens": 100,
                    "cache_write_input_tokens": 0, "output_tokens": 50,
                    "reasoning_output_tokens": 10, "total_tokens": 550,
                },
                "total_token_usage": {
                    "input_tokens": 1500, "cached_input_tokens": 400,
                    "cache_write_input_tokens": 100, "output_tokens": 250,
                    "reasoning_output_tokens": 60, "total_tokens": 1750,
                },
            },
        }),
        _codex_line(base + 4, "event_msg", {
            "type": "task_complete", "turn_id": "turn-1",
            "started_at": base + 1, "completed_at": base + 4,
            "last_agent_message": SECRET_TEXT,
        }),
    ]
    (day / "rollout-root.jsonl").write_bytes(b"".join(lines))
    archive = tmp_path / "archive"
    ingest_codex(archive, sessions, "root-thread", "codex-usage", "UTC")
    return archive


def test_codex_turn_keeps_model_and_normalized_usage(tmp_path: Path) -> None:
    team = load_archived_team(_ingest_codex_usage(tmp_path), "codex-usage")

    (turn,) = team.turns
    assert turn.model == "synthetic-codex-model"
    assert turn.usage == TurnUsage(
        input_tokens=1000, output_tokens=250,
        cache_read_tokens=400, cache_creation_tokens=100,
    )
    assert turn.usage.total_tokens == 1750
    assert turn.usage.uncached_tokens == 1250


def _claude_record(uuid: str, at: str, message: dict[str, object]) -> str:
    record = {
        "type": "assistant" if message.get("role") == "assistant" else "user",
        "uuid": uuid, "parentUuid": None,
        "sessionId": "22222222-2222-4222-8222-222222222222",
        "isSidechain": False, "timestamp": at, "message": message,
    }
    return json.dumps(record, sort_keys=True) + "\n"


def _token_row(
    ts: float, *, last: tuple[int, int, int, int], cumulative: int
) -> bytes:
    raw_input, cached, written, output = last
    return _codex_line(ts, "event_msg", {
        "type": "token_count",
        "info": {
            "last_token_usage": {
                "input_tokens": raw_input, "cached_input_tokens": cached,
                "cache_write_input_tokens": written, "output_tokens": output,
                "reasoning_output_tokens": 0,
                "total_tokens": raw_input + output},
            "total_token_usage": {
                "input_tokens": raw_input, "cached_input_tokens": cached,
                "cache_write_input_tokens": written, "output_tokens": output,
                "reasoning_output_tokens": 0, "total_tokens": cumulative}},
    })


def test_codex_restart_and_replayed_totals_in_one_file(tmp_path: Path) -> None:
    # One file whose cumulative totals run 1200, 1750, (repeat 1750 skipped),
    # then RESTART at 125 and REPLAY 1200. Ingest refuses a second rollout for
    # a configured root, so restarts are exercised in-file. The rule skips only
    # a row whose total equals the previous row's: the replayed 1200 (previous
    # 125) counts again. A "skip any total already seen" mutation fails here:
    # turn-2's second call would vanish.
    sessions = tmp_path / "sessions"
    day = sessions / "2026" / "08" / "05"
    day.mkdir(parents=True)
    base = 1_767_312_000

    def turn(
        ts: float, turn_id: str, rows: list[bytes], model: str = "synthetic-codex-model"
    ) -> list[bytes]:
        return [
            _codex_line(ts, "event_msg", {
                "type": "task_started", "turn_id": turn_id, "started_at": int(ts)}),
            _codex_line(ts + 0.1, "turn_context", {
                "turn_id": turn_id, "model": model}),
            *rows,
            _codex_line(ts + 0.9, "event_msg", {
                "type": "task_complete", "turn_id": turn_id,
                "started_at": int(ts), "completed_at": int(ts) + 1}),
        ]

    lines = [
        _codex_line(base, "session_meta", {
            "id": "root-thread", "session_id": "root-thread",
            "timestamp": _iso(base), "cwd": "/work/synthetic", "source": "cli"}),
        *turn(base + 1, "turn-1", [
            _token_row(base + 1.2, last=(1000, 300, 100, 200), cumulative=1200),
            _token_row(base + 1.3, last=(500, 100, 0, 50), cumulative=1750),
            _token_row(base + 1.4, last=(500, 100, 0, 50), cumulative=1750),
        ]),
        *turn(base + 10, "turn-2", [
            _token_row(base + 10.2, last=(100, 40, 10, 25), cumulative=125),
            _token_row(base + 10.3, last=(1000, 300, 100, 200), cumulative=1200),
        ], model=""),
    ]
    (day / "rollout-root.jsonl").write_bytes(b"".join(lines))
    archive = tmp_path / "archive"
    ingest_codex(archive, sessions, "root-thread", "codex-restart", "UTC")

    team = load_archived_team(archive, "codex-restart")
    by_id = {turn.turn_id: turn for turn in team.turns}
    assert by_id["turn-1"].usage == TurnUsage(
        input_tokens=1000, output_tokens=250,
        cache_read_tokens=400, cache_creation_tokens=100,
    )
    # Restart call (50, 25, 40, 10) + replayed call (600, 200, 300, 100).
    assert by_id["turn-2"].usage == TurnUsage(
        input_tokens=650, output_tokens=225,
        cache_read_tokens=340, cache_creation_tokens=110,
    )
    # An empty turn_context model is absent, not an empty-string group.
    assert by_id["turn-2"].model is None
    assert by_id["turn-1"].model == "synthetic-codex-model"


def test_claude_turn_sums_messages_and_prefers_final_copy_usage(tmp_path: Path) -> None:
    session = tmp_path / "22222222-2222-4222-8222-222222222222.jsonl"
    usage_a = {
        "input_tokens": 100, "output_tokens": 40,
        "cache_read_input_tokens": 900, "cache_creation_input_tokens": 10,
    }
    usage_b = {
        "input_tokens": 50, "output_tokens": 20,
        "cache_read_input_tokens": 300, "cache_creation_input_tokens": 0,
    }
    lines = [
        _claude_record("u1", "2026-01-01T00:00:00.000Z",
                       {"role": "user", "content": SECRET_TEXT}),
        # Partial-stream copy first (no stop reason, smaller usage), final copy second:
        # the final copy's accounting is the one kept.
        _claude_record("a1", "2026-01-01T00:00:01.000Z", {
            "role": "assistant", "id": "msg-1", "model": "synthetic-claude-model",
            "content": [{"type": "text", "text": "final answer"}],
            "usage": {"input_tokens": 1, "output_tokens": 1,
                      "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
        }),
        _claude_record("a1", "2026-01-01T00:00:01.000Z", {
            "role": "assistant", "id": "msg-1", "model": "synthetic-claude-model",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "final answer"}],
            "usage": usage_a,
        }),
        _claude_record("a2", "2026-01-01T00:00:02.000Z", {
            "role": "assistant", "id": "msg-2", "model": "synthetic-claude-model",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "more"}],
            "usage": usage_b,
        }),
    ]
    session.write_text("".join(lines), encoding="utf-8")

    team = load_claude_team(session, "claude-usage", "UTC")

    (turn,) = team.turns
    assert turn.model == "synthetic-claude-model"
    # Claude counters store as they come (cache separate from input): a + b summed.
    assert turn.usage == TurnUsage(
        input_tokens=150, output_tokens=60,
        cache_read_tokens=1200, cache_creation_tokens=10,
    )


def test_claude_last_copy_wins_when_no_copy_has_a_stop_reason(tmp_path: Path) -> None:
    session = tmp_path / "22222222-2222-4222-8222-222222222222.jsonl"
    lines = [
        _claude_record("u1", "2026-01-01T00:00:00.000Z",
                       {"role": "user", "content": SECRET_TEXT}),
        _claude_record("a1", "2026-01-01T00:00:01.000Z", {
            "role": "assistant", "id": "msg-1", "model": "synthetic-claude-model",
            "content": [{"type": "text", "text": "answer"}],
            "usage": {"input_tokens": 1, "output_tokens": 1,
                      "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
        }),
        _claude_record("a2", "2026-01-01T00:00:02.000Z", {
            "role": "assistant", "id": "msg-1", "model": "synthetic-claude-model",
            "content": [{"type": "text", "text": "answer"}],
            "usage": {"input_tokens": 40, "output_tokens": 9,
                      "cache_read_input_tokens": 5, "cache_creation_input_tokens": 2},
        }),
    ]
    session.write_text("".join(lines), encoding="utf-8")

    team = load_claude_team(session, "claude-last-copy", "UTC")

    (turn,) = team.turns
    assert turn.usage == TurnUsage(
        input_tokens=40, output_tokens=9,
        cache_read_tokens=5, cache_creation_tokens=2,
    )


def _muse_record(seconds: float, payload_type: str, payload: dict[str, object]) -> str:
    record = {
        "id": f"rec-{seconds}", "recorded_at": int(seconds * 1_000_000),
        "payload_type": payload_type, "payload": payload,
    }
    return json.dumps(record, sort_keys=True) + "\n"


def _run(run_id: str, event: dict[str, object]) -> dict[str, object]:
    return {"kind": "run", "run_id": run_id, "event": event}


def test_muse_turn_sums_model_steps_and_normalizes_input(tmp_path: Path) -> None:
    snapshot = tmp_path / "snapshot"
    snapshot.mkdir()
    lines = [
        _muse_record(1_000, "runtime.session", _run("run-1", {
            "kind": "started", "prompt": SECRET_TEXT,
        })),
        # input 500 includes cache_read 200 + cache_write 50; cached_tokens duplicates
        # cache_read and must not be stored or summed.
        _muse_record(1_001, "runtime.session", _run("run-1", {
            "kind": "model_completed", "model": "synthetic-muse-model",
            "usage": {"input_tokens": 500, "output_tokens": 80,
                      "cache_read_tokens": 200, "cache_write_tokens": 50,
                      "cached_tokens": 200, "reasoning_tokens": 30},
        })),
        _muse_record(1_002, "runtime.session", _run("run-1", {
            "kind": "model_completed", "model_id": "synthetic-muse-model",
            "usage": {"input_tokens": 100, "output_tokens": 20,
                      "cache_read_tokens": 0, "cache_write_tokens": 0,
                      "cached_tokens": 0, "reasoning_tokens": 0},
        })),
        _muse_record(1_003, "runtime.session", _run("run-1", {
            "kind": "terminal", "terminal": "completed",
        })),
    ]
    (snapshot / "session.jsonl").write_text("".join(lines), encoding="utf-8")

    team = load_muse_team(
        snapshot, "33333333-3333-4333-8333-333333333333", "muse-usage", "UTC",
        source_paths=("session.jsonl",),
    )

    (turn,) = team.turns
    assert turn.model == "synthetic-muse-model"
    assert turn.usage == TurnUsage(
        input_tokens=350, output_tokens=100,
        cache_read_tokens=200, cache_creation_tokens=50,
    )


def test_turn_usage_roundtrips_and_old_archives_read_as_gap() -> None:
    turn = Turn(
        turn_id="t1", thread_id="th1", started_at_ms=1, ended_at_ms=2,
        status="completed", first_token_ms=None, error=None,
        last_agent_message=None, model="synthetic-model",
        usage=TurnUsage(1, 2, 3, 4),
    )
    obj = turn.to_json_obj()
    assert obj["model"] == "synthetic-model"
    assert obj["usage"] == {
        "input_tokens": 1, "output_tokens": 2,
        "cache_read_tokens": 3, "cache_creation_tokens": 4,
    }
    bare = Turn(
        turn_id="t1", thread_id="th1", started_at_ms=1, ended_at_ms=2,
        status="completed", first_token_ms=None, error=None, last_agent_message=None,
    )
    bare_obj = bare.to_json_obj()
    assert "model" not in bare_obj and "usage" not in bare_obj

    team_obj = {
        "team_slug": "gap-team", "provider": "codex", "root_thread_id": "th1",
        "display_timezone": "UTC", "sources": [], "agents": [],
        "turns": [bare_obj], "events": [], "tool_calls": [], "edges": [],
        "window_start_ms": None, "window_end_ms": None,
    }
    team = team_from_json_obj(team_obj)
    assert team.turns[0].usage is None and team.turns[0].model is None


def test_usage_query_counts_only_with_named_gaps(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    archive = _ingest_codex_usage(tmp_path)
    live = tmp_path / "claude-live"
    live.mkdir()
    session = live / "22222222-2222-4222-8222-222222222222.jsonl"
    session.write_text(
        _claude_record("u1", "2026-01-01T00:00:00.000Z",
                       {"role": "user", "content": SECRET_TEXT}),
        encoding="utf-8",
    )
    # A Claude team whose only turn has no usage-bearing assistant record.
    ingest_claude(archive, session, "claude-plain", "UTC", None)
    cli_main([
        "query", "--output", str(archive), "--format", "text",
        "usage", "--by", "team,model,day",
        "--since", "2026-01-01", "--until", "2027-01-01",
    ])
    out = capsys.readouterr().out

    assert SECRET_TEXT not in out
    assert str(tmp_path) not in out
    assert "synthetic-codex-model" in out
    assert "1,750" in out  # total = 1000 + 250 + 400 + 100
    assert "Gap: claude-no-usage-fields (1 turns)" in out
    assert "Turns with usage: 1" in out
    assert "Sessions read: 2" in out
    # The Claude session has no usage-bearing turn; the Codex one does.
    assert "Sessions without usage: 1" in out

    report = archive_usage(
        archive, by=parse_by("model"), since=date(2026, 1, 1), until=date(2027, 1, 1)
    )
    (group,) = report.groups
    assert group.key == ("synthetic-codex-model",)
    assert group.usage.total_tokens == 1750
    assert group.usage.uncached_tokens == 1250
    assert "synthetic-codex-model" in format_usage(report, "json")
    assert report.sessions_without_usage == 1
    coverage = json.loads(format_usage(report, "json"))["coverage"]
    assert coverage["sessions_read"] == 2
    assert coverage["sessions_without_usage"] == 1
    assert "- Sessions without usage: 1" in format_usage(report, "markdown")

    # An archive written before usage extraction has no stamp: stripping it from the
    # stored team relabels the same counter-less turns `pre-usage-archive`.
    raw_path = team_build_root(archive, "claude-plain") / "raw" / "team.json"
    stored = json.loads(raw_path.read_text(encoding="utf-8"))
    assert stored.pop("usage_counters_recorded") is True
    raw_path.write_text(json.dumps(stored), encoding="utf-8")
    legacy = archive_usage(archive, teams=("claude-plain",))
    assert [(gap.name, gap.turns) for gap in legacy.gaps] == [("pre-usage-archive", 1)]

    # Orc and claude-history never carry counters: even unstamped, their gap is
    # the provider's, not `pre-usage-archive` (re-ingest would not fix them).
    stored["provider"] = "orc"
    raw_path.write_text(json.dumps(stored), encoding="utf-8")
    orc = archive_usage(archive, teams=("claude-plain",))
    assert [(gap.name, gap.turns) for gap in orc.gaps] == [("orc-no-usage-fields", 1)]


def test_muse_archive_ingest_carries_usage(tmp_path: Path) -> None:
    session_dir = tmp_path / "44444444-4444-4444-8444-444444444444"
    session_dir.mkdir()
    lines = [
        _muse_record(1_000, "runtime.session", _run("run-1", {
            "kind": "started", "prompt": SECRET_TEXT,
        })),
        _muse_record(1_001, "runtime.session", _run("run-1", {
            "kind": "model_completed", "model": "synthetic-muse-model",
            "usage": {"input_tokens": 90, "output_tokens": 10,
                      "cache_read_tokens": 30, "cache_write_tokens": 10,
                      "cached_tokens": 30, "reasoning_tokens": 5},
        })),
        _muse_record(1_002, "runtime.session", _run("run-1", {
            "kind": "terminal", "terminal": "completed",
        })),
    ]
    (session_dir / "session.jsonl").write_text("".join(lines), encoding="utf-8")
    archive = tmp_path / "archive"
    ingest_muse(archive, session_dir, "muse-usage", "UTC")
    team = load_archived_team(archive, "muse-usage")
    (turn,) = team.turns
    assert turn.usage == TurnUsage(
        input_tokens=50, output_tokens=10,
        cache_read_tokens=30, cache_creation_tokens=10,
    )
