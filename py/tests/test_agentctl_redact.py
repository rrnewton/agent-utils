"""#1963 agentctl-redact and #3040 redact-false-clean: the Python edition."""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
from pathlib import Path

import pytest

from agentctl import agent
from agentctl.errors import AgentDeliveryError
from agentctl.subagents import ManagedAgents
from .test_herdr_subagents import setup

SECRET = "SECRET-123456"


def _stop(manager: object) -> None:
    record = manager.get("worker")  # type: ignore[attr-defined]
    record.lifecycle = "stopped"
    manager._save(record)  # type: ignore[attr-defined]


def _seed(manager: object) -> Path:
    directory = Path(manager._directory("worker"))  # type: ignore[attr-defined]
    processed = directory / "queue" / "processed"
    processed.mkdir(parents=True, exist_ok=True)
    (processed / "m1.json").write_text(
        json.dumps({"text": f"the {SECRET} and {SECRET} again", "count": 42, SECRET: "key name stays"}),
        encoding="utf-8",
    )
    events = directory / "events"
    events.mkdir(parents=True, exist_ok=True)
    (events / "e.jsonl").write_text(f'{{"note":"a {SECRET} here"}}\nnot json {SECRET}\n', encoding="utf-8")
    return directory


def test_redact_rewrites_only_string_values_with_backups_and_audit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    directory = _seed(manager)
    _stop(manager)
    dry = manager.redact("worker", SECRET, dry_run=True)
    assert dry["total_matches"] == 3
    assert dry["left_behind"] == {"keys": 1, "unparseable_lines": 1, "names": 0, "raw": 0}
    assert not (manager.registry / "backups").exists()
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 3
    assert result["clean"] is False
    document = json.loads((directory / "queue" / "processed" / "m1.json").read_text(encoding="utf-8"))
    assert document == {"text": "the [redacted] and [redacted] again", "count": 42,
                        SECRET: "key name stays"}
    audit_path = manager.registry / "backups" / "redact-audit.jsonl"
    audit = audit_path.read_text(encoding="utf-8")
    assert SECRET not in audit
    assert [json.loads(line)["phase"] for line in audit.splitlines()] == ["started", "completed"]
    assert stat.S_IMODE(audit_path.stat().st_mode) == 0o600
    backups = list((manager.registry / str(result["backup"])).iterdir())
    assert len(backups) == 2
    assert all(stat.S_IMODE(path.stat().st_mode) == 0o600 for path in backups)


def test_redact_refuses_events_while_running_and_short_literals(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _seed(manager)
    with pytest.raises(AgentDeliveryError, match="not stopped"):
        manager.redact("worker", SECRET)
    with pytest.raises(AgentDeliveryError, match="at least 12"):
        manager.redact("worker", "short", dry_run=True)


def test_redact_refuses_mid_delivery_and_archives_opt_in(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    directory = _seed(manager)
    _stop(manager)
    archived = manager.registry / "archive" / "worker-1795-1234" / "queue" / "processed"
    archived.mkdir(parents=True)
    (archived / "a.json").write_text(json.dumps({"text": f"{SECRET} archived"}), encoding="utf-8")
    assert manager.redact("worker", SECRET)["total_matches"] == 3
    assert SECRET in (archived / "a.json").read_text(encoding="utf-8")
    assert manager.redact("worker", SECRET, include_archived=True)["total_matches"] == 1
    inflight = directory / "queue" / "inflight"
    inflight.mkdir(parents=True, exist_ok=True)
    (inflight / "x.json").write_text("{}", encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="mid-delivery"):
        manager.redact("worker", SECRET)


def test_redact_supports_a_retired_agent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _seed(manager)
    _stop(manager)
    archive = manager.registry / "archive" / "worker-1795-1234"
    archive.parent.mkdir(parents=True, exist_ok=True)
    (manager.registry / "agents" / "worker").rename(archive)
    assert manager.redact("worker", SECRET)["total_matches"] == 3


def test_redact_preserves_file_modes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    directory = _seed(manager)
    _stop(manager)
    events = directory / "events" / "e.jsonl"
    processed = directory / "queue" / "processed" / "m1.json"
    events.chmod(0o600)
    processed.chmod(0o640)
    manager.redact("worker", SECRET)
    assert stat.S_IMODE(events.stat().st_mode) == 0o600
    assert stat.S_IMODE(processed.stat().st_mode) == 0o640


ARCHIVES = ("worker-100-1", "worker-200-2", "worker-stale-" + "a" * 64,
            "worker-300-3-adopt-failed")


def _fresh(tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
           tag: str) -> tuple[ManagedAgents, Path]:
    root = tmp_path / tag
    root.mkdir()
    manager, _fake = setup(root, monkeypatch)
    manager.start("worker", cwd=str(root))
    return manager, Path(manager._directory("worker"))


def _put(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path


def _clear_targets(directory: Path) -> None:
    shutil.rmtree(directory / "queue" / "processed", ignore_errors=True)
    shutil.rmtree(directory / "events", ignore_errors=True)


def _archives(manager: ManagedAgents) -> list[Path]:
    return [_put(manager.registry / "archive" / name / "queue" / "processed" / "a.json",
                 json.dumps({"text": SECRET})) for name in ARCHIVES]


def test_redact_retired_scans_every_archive_form(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "retired")
    shutil.rmtree(directory)
    files = _archives(manager)
    stray = _put(manager.registry / "archive" / "worker-100" / "queue" / "processed" / "a.json",
                 json.dumps({"text": SECRET}))
    upper = _put(manager.registry / "archive" / ("worker-stale-" + "A" * 64)
                 / "queue" / "processed" / "a.json", json.dumps({"text": SECRET}))
    for include in (False, True):
        for path in files:
            path.write_text(json.dumps({"text": SECRET}), encoding="utf-8")
        result = manager.redact("worker", SECRET, include_archived=include)
        assert result["total_matches"] == 4 and result["clean"] is True
        assert all(SECRET not in path.read_text(encoding="utf-8") for path in files)
    assert SECRET in stray.read_text(encoding="utf-8")
    assert SECRET in upper.read_text(encoding="utf-8")


def test_redact_live_archives_are_opt_in_and_events_gate_only_the_live_log(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "live")
    files = _archives(manager)
    live = _put(directory / "queue" / "processed" / "m.json", json.dumps({"text": SECRET}))
    assert manager.redact("worker", SECRET)["total_matches"] == 1
    assert all(SECRET in path.read_text(encoding="utf-8") for path in files)
    archived_events = _put(manager.registry / "archive" / ARCHIVES[0] / "events" / "1.jsonl",
                           json.dumps({"note": SECRET}) + "\n")
    # The agent is running: archived events still clean.
    live.write_text(json.dumps({"text": SECRET}), encoding="utf-8")
    assert manager.redact("worker", SECRET, include_archived=True)["total_matches"] == 6
    assert SECRET not in archived_events.read_text(encoding="utf-8")
    # Its own log refuses, and nothing in the run is written.
    events = _put(directory / "events" / "1.jsonl", json.dumps({"note": SECRET}) + "\n")
    live.write_text(json.dumps({"text": SECRET}), encoding="utf-8")
    before = (live.read_bytes(), events.read_bytes())
    with pytest.raises(AgentDeliveryError, match="not stopped"):
        manager.redact("worker", SECRET, include_archived=True)
    assert (live.read_bytes(), events.read_bytes()) == before


def test_redact_corrupt_live_record_never_cleans_an_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "corrupt")
    live = _put(directory / "queue" / "processed" / "m.json", json.dumps({"text": SECRET}))
    archived = _archives(manager)[0]
    (directory / "agent.json").write_text("{", encoding="utf-8")
    with pytest.raises(AgentDeliveryError):
        manager.redact("worker", SECRET, include_archived=True)
    assert SECRET in live.read_text(encoding="utf-8")
    assert SECRET in archived.read_text(encoding="utf-8")
    assert not (manager.registry / "backups").exists()


def test_redact_alias_searches_the_agents_own_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _directory = _fresh(tmp_path, monkeypatch, "alias")
    manager.rename("worker", "renamed", keep_alias="14d")
    _put(manager.registry / "archive" / "renamed-100-1" / "queue" / "processed" / "a.json",
         json.dumps({"text": SECRET}))
    dry = manager.redact("worker", SECRET, include_archived=True, dry_run=True)
    assert dry["name"] == "renamed" and dry["total_matches"] == 1


def test_redact_secret_name_and_identifier_are_left_behind_never_printed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "names")
    _stop(manager)
    monkeypatch.setenv("USER", SECRET)
    original = json.dumps({"id": SECRET, "text": SECRET})
    path = _put(directory / "queue" / "processed" / f"{SECRET}.json", original)
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 1 and result["clean"] is False
    assert result["left_behind"] == {"keys": 0, "unparseable_lines": 0, "names": 2, "raw": 0}
    assert json.loads(path.read_text(encoding="utf-8")) == {"id": SECRET, "text": "[redacted]"}
    assert SECRET not in json.dumps(result["files"])
    audit = (manager.registry / "backups" / "redact-audit.jsonl").read_text(encoding="utf-8")
    assert SECRET not in audit
    backups = list((manager.registry / str(result["backup"])).iterdir())
    assert [backup.read_text(encoding="utf-8") for backup in backups] == [original]


def test_redact_token_archive_and_clean_content_secret_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "token")
    _stop(manager)
    token = "1796397645818201107-3660124"
    _put(manager.registry / "archive" / f"worker-{token}" / "queue" / "processed" / "a.json",
         json.dumps({"text": token}))
    result = manager.redact("worker", token, include_archived=True)
    assert result["total_matches"] == 1 and result["clean"] is False
    assert result["left_behind"] == {"keys": 0, "unparseable_lines": 0, "names": 1, "raw": 0}
    assert token not in json.dumps(result["files"])
    assert token not in (manager.registry / "backups" / "redact-audit.jsonl").read_text(
        encoding="utf-8")
    manager, directory = _fresh(tmp_path, monkeypatch, "clean-name")
    _stop(manager)
    _put(directory / "queue" / "processed" / f"{SECRET}.json", '{"text":"clean"}')
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 0 and result["clean"] is False
    assert result["left_behind"] == {"keys": 0, "unparseable_lines": 0, "names": 1, "raw": 0}
    assert not (manager.registry / "backups").exists()


def test_redact_rewrites_tokens_and_keeps_every_other_byte(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "bytes")
    _stop(manager)
    # A shadowed duplicate, an escaped literal, a big number, order,
    # whitespace, an untouched escape and no final newline.
    processed = _put(
        directory / "queue" / "processed" / "m.json",
        '{ "text" : "' + SECRET + '", "text":"clean", "escaped":"\\u0053ECRET-123456",'
        ' "n":123456789012345678901234567890, "f":1.2300e+10, "e":"\\u00e9" }',
    )
    events = _put(directory / "events" / "1.jsonl",
                  '{"a":"' + SECRET + '","a":"x"}\n{"b":1}')
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 3 and result["clean"] is True
    assert processed.read_text(encoding="utf-8") == (
        '{ "text" : "[redacted]", "text":"clean", "escaped":"[redacted]",'
        ' "n":123456789012345678901234567890, "f":1.2300e+10, "e":"\\u00e9" }'
    )
    assert events.read_text(encoding="utf-8") == '{"a":"[redacted]","a":"x"}\n{"b":1}'
    backups = sorted((manager.registry / str(result["backup"])).iterdir())
    assert SECRET in backups[0].read_text(encoding="utf-8")


def test_redact_boundary_ids_keys_and_unparseable_lines(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "boundary")
    _stop(manager)
    path = _put(directory / "queue" / "processed" / "m.json",
                json.dumps({"text": "redacted]abcdabcd"}))
    result = manager.redact("worker", "redacted]abcd")
    assert result["total_matches"] == 2
    assert json.loads(path.read_text(encoding="utf-8"))["text"] == "[[redacted]"

    manager, directory = _fresh(tmp_path, monkeypatch, "ids")
    _stop(manager)
    path = _put(
        directory / "queue" / "processed" / "m.json",
        '{"id":"' + SECRET + '","\\u0069d":"' + SECRET + '",'
        '"nested":{"id":"' + SECRET + '"},"list":[{"id":"' + SECRET + '"}],'
        '"' + SECRET + '":"key"}',
    )
    events = _put(directory / "events" / "1.jsonl",
                  '{"x":NaN,"t":"' + SECRET + '"}\nnot json ' + SECRET + "\n")
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 2 and result["clean"] is False
    assert result["left_behind"] == {"keys": 1, "unparseable_lines": 2, "names": 2, "raw": 0}
    assert path.read_text(encoding="utf-8").count(SECRET) == 3  # Two ids and the key.
    assert events.read_text(encoding="utf-8").count(SECRET) == 2


def test_redact_number_grammar_is_one_plain_ascii_decimal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _directory = _fresh(tmp_path, monkeypatch, "numbers")
    for literal in ("123456789012", "-12345678901", "+12345678901", "12345678901.",
                    ".12345678901", "1.000000000e10", "1234567890e-5", "x[redacted]x"):
        with pytest.raises(AgentDeliveryError, match="plain decimal"):
            manager.redact("worker", literal, dry_run=True)
    for literal in ("1_000_000_000", " 1234567890 ", "１２３４５６７８９０１２",
                    "NaNNaNNaNNaN", "Infinity1234", "0x1234567890", "12345678901a"):
        assert manager.redact("worker", literal, dry_run=True)["total_matches"] == 0


def test_redact_refuses_wrong_shapes_with_bytes_alone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A processed file where its directory belongs.
    manager, directory = _fresh(tmp_path, monkeypatch, "base-file")
    _stop(manager)
    shutil.rmtree(directory / "queue", ignore_errors=True)
    planted = _put(directory / "queue" / "processed", SECRET)
    with pytest.raises(AgentDeliveryError, match="not a real directory"):
        manager.redact("worker", SECRET)
    assert planted.read_text(encoding="utf-8") == SECRET

    # Directory, pipe, link and hard-link targets.
    for tag in ("dir-target", "pipe-target", "link-target", "hard-target"):
        manager, directory = _fresh(tmp_path, monkeypatch, tag)
        _stop(manager)
        outside = _put(tmp_path / f"{tag}-outside.json", json.dumps({"text": SECRET}))
        target = directory / "queue" / "processed" / "x.json"
        target.parent.mkdir(parents=True, exist_ok=True)
        if tag == "dir-target":
            target.mkdir()
        elif tag == "pipe-target":
            os.mkfifo(target, 0o600)
        elif tag == "link-target":
            target.symlink_to(outside)
        else:
            os.link(outside, target)
        with pytest.raises(AgentDeliveryError):
            manager.redact("worker", SECRET)
        assert SECRET in outside.read_text(encoding="utf-8")
        assert not (manager.registry / "backups").exists()

    # A matching archive that is a file, and an archive root that is one.
    manager, _directory = _fresh(tmp_path, monkeypatch, "archive-file")
    _stop(manager)
    _put(manager.registry / "archive" / "worker-100-1", SECRET)
    with pytest.raises(AgentDeliveryError, match="not a real directory"):
        manager.redact("worker", SECRET, include_archived=True)
    manager, _directory = _fresh(tmp_path, monkeypatch, "archive-root")
    _stop(manager)
    _put(manager.registry / "archive", SECRET)
    with pytest.raises(AgentDeliveryError, match="not a real directory"):
        manager.redact("worker", SECRET, include_archived=True)

    if os.geteuid() != 0:
        manager, directory = _fresh(tmp_path, monkeypatch, "unreadable")
        _stop(manager)
        inflight = directory / "queue" / "inflight"
        inflight.mkdir(parents=True, exist_ok=True)
        inflight.chmod(0)
        try:
            with pytest.raises(AgentDeliveryError, match="cannot list"):
                manager.redact("worker", SECRET)
        finally:
            inflight.chmod(0o700)


def test_redact_backups_and_audit_are_private_and_all_first(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # An audit link and pipe refuse before any rewrite.
    for tag in ("audit-link", "audit-pipe", "backups-link"):
        manager, directory = _fresh(tmp_path, monkeypatch, tag)
        _stop(manager)
        path = _put(directory / "queue" / "processed" / "m.json",
                    json.dumps({"text": SECRET}))
        outside = tmp_path / f"{tag}-outside"
        if tag == "backups-link":
            outside.mkdir()
            (manager.registry / "backups").symlink_to(outside)
        else:
            (manager.registry / "backups").mkdir(mode=0o700)
            if tag == "audit-link":
                outside.write_text("old\n", encoding="utf-8")
                (manager.registry / "backups" / "redact-audit.jsonl").symlink_to(outside)
            else:
                os.mkfifo(manager.registry / "backups" / "redact-audit.jsonl", 0o600)
        with pytest.raises(AgentDeliveryError):
            manager.redact("worker", SECRET)
        assert SECRET in path.read_text(encoding="utf-8")
        if tag == "audit-link":
            assert outside.read_text(encoding="utf-8") == "old\n"

    # A loose root and audit tighten; backups are the planned bytes.
    manager, directory = _fresh(tmp_path, monkeypatch, "loose")
    _stop(manager)
    original = '{ "text" : "' + SECRET + '" }'
    _put(directory / "queue" / "processed" / "m.json", original)
    root = manager.registry / "backups"
    root.mkdir()
    root.chmod(0o755)
    audit = _put(root / "redact-audit.jsonl", "old\n")
    audit.chmod(0o644)
    result = manager.redact("worker", SECRET)
    assert stat.S_IMODE(root.stat().st_mode) == 0o700
    assert stat.S_IMODE(audit.stat().st_mode) == 0o600
    backup_dir = manager.registry / str(result["backup"])
    assert stat.S_IMODE(backup_dir.stat().st_mode) == 0o700
    assert (backup_dir / "0000.bak").read_text(encoding="utf-8") == original

    # A second backup failure leaves the first file unrewritten.
    manager, directory = _fresh(tmp_path, monkeypatch, "all-first")
    _stop(manager)
    paths = [_put(directory / "queue" / "processed" / f"{name}.json",
                  json.dumps({"text": SECRET})) for name in ("a", "b")]
    real_open = os.open

    def failing_open(path: str | bytes | os.PathLike[str], flags: int,
                     mode: int = 0o777) -> int:
        if str(path).endswith("0001.bak"):
            raise OSError(28, "No space left on device")
        return real_open(path, flags, mode)

    monkeypatch.setattr(os, "open", failing_open)
    with pytest.raises(AgentDeliveryError, match="cannot create backup"):
        manager.redact("worker", SECRET)
    monkeypatch.setattr(os, "open", real_open)
    assert all(SECRET in path.read_text(encoding="utf-8") for path in paths)


def _sole_target(directory: Path, kind: str, content: str) -> Path:
    _clear_targets(directory)
    if kind == "events":
        return _put(directory / "events" / "1.jsonl", content + "\n")
    return _put(directory / "queue" / "processed" / "m.json", content)


@pytest.mark.parametrize("kind", ["processed", "events"])
@pytest.mark.parametrize("tag,literal,content", [
    ("quoted", '"abcdefghij"', '{"x":"abcdefghij"}'),
    ("number", "12345678901,", '{"x":12345678901,"y":1}'),
    ("spaces", " " * 12, '{"x":' + " " * 12 + "1}"),
    ("key-boundary", 'abcdefghij":', '{"abcdefghij":1}'),
    ("keywords", "true,false,n", "[true,false,null]"),
])
def test_redact_raw_syntax_is_left_behind_never_clean(
    kind: str, tag: str, literal: str, content: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, f"raw-{kind}-{tag}")
    _stop(manager)
    path = _sole_target(directory, kind, content)
    before = path.read_bytes()
    for dry_run in (True, False):
        result = manager.redact("worker", literal, dry_run=dry_run)
        assert result["total_matches"] == 0 and result["clean"] is False
        assert result["left_behind"] == {"keys": 0, "unparseable_lines": 0,
                                         "names": 0, "raw": 1}
    assert path.read_bytes() == before
    assert not (manager.registry / "backups").exists()


@pytest.mark.parametrize("kind", ["processed", "events"])
def test_redact_literal_recreated_across_a_reencoded_boundary_is_raw(
    kind: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, f"recreated-{kind}")
    _stop(manager)
    literal = 'cted]","y":1'
    content = json.dumps({"x": literal, "y": 1}, separators=(",", ":"))
    path = _sole_target(directory, kind, content)
    before = path.read_bytes()
    dry = manager.redact("worker", literal, dry_run=True)
    assert dry["total_matches"] == 1 and dry["clean"] is False
    assert dry["left_behind"] == {"keys": 0, "unparseable_lines": 0,
                                  "names": 0, "raw": 1}
    assert path.read_bytes() == before
    result = manager.redact("worker", literal)
    assert result["total_matches"] == 1 and result["clean"] is False
    assert result["left_behind"] == dry["left_behind"]
    # The rewritten value is "[redacted]", whose tail and the standing
    # syntax after it hold the literal again.
    assert literal.encode("utf-8") in path.read_bytes()


def test_redact_escaped_keys_count_once_and_a_separate_raw_form_counts_raw(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "escaped-key")
    _stop(manager)
    _sole_target(directory, "processed", r'{"\u0061bcdefghijkl":1}')
    result = manager.redact("worker", "abcdefghijkl")
    assert result["total_matches"] == 0 and result["clean"] is False
    assert result["left_behind"] == {"keys": 1, "unparseable_lines": 0,
                                     "names": 0, "raw": 0}

    manager, directory = _fresh(tmp_path, monkeypatch, "escaped-and-raw-key")
    _stop(manager)
    # The literal is a b backslash n c...j. The key's first form decodes
    # to it (an escaped backslash) and its second stands raw while
    # decoding to a newline, so neither count may hide the other.
    _sole_target(directory, "processed", r'{"ab\\ncdefghij ab\ncdefghij":1}')
    result = manager.redact("worker", r"ab\ncdefghij")
    assert result["total_matches"] == 0 and result["clean"] is False
    assert result["left_behind"] == {"keys": 1, "unparseable_lines": 0,
                                     "names": 0, "raw": 1}

    # A surrogate pair is one decoded character before the counted key.
    manager, directory = _fresh(tmp_path, monkeypatch, "surrogate-key")
    _stop(manager)
    _sole_target(directory, "processed", r'{"\ud83d\ude00abcdefghijkl":1}')
    result = manager.redact("worker", "abcdefghijkl")
    assert result["total_matches"] == 0 and result["clean"] is False
    assert result["left_behind"] == {"keys": 1, "unparseable_lines": 0,
                                     "names": 0, "raw": 0}


def test_redact_pending_rename_crash_window_never_cleans_an_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "pending-rename")
    record = manager.get("worker")
    history = _sole_target(directory, "processed", json.dumps({"text": SECRET}))
    archived = _put(manager.registry / "archive" / "worker-100-1" / "queue"
                    / "processed" / "a.json", json.dumps({"text": "clean"}))
    # The crash window: the record already names the new agent and its
    # directory has moved, but the journal still stands and no alias
    # was written, so the old name is simply absent.
    document = json.loads((directory / "agent.json").read_text(encoding="utf-8"))
    document["name"] = "renamed"
    (directory / "agent.json").write_text(json.dumps(document), encoding="utf-8")
    moved = manager.registry / "agents" / "renamed"
    directory.rename(moved)
    history = moved / history.relative_to(directory)
    manager._write_rename_journal({
        "schema": "agentctl-rename/v1", "token": record.token, "old": "worker",
        "new": "renamed", "adapter": record.adapter, "pane_id": record.pane_id,
        "tab_id": record.tab_id, "terminal_id": record.terminal_id,
        "workspace_id": record.workspace_id, "journal_id": "0" * 32,
        "started_at": 0.0,
    })
    before = (history.read_bytes(), archived.read_bytes())
    with pytest.raises(AgentDeliveryError, match="incomplete") as refused:
        manager.redact("worker", SECRET)
    # The journal's names and token do not ride the error unscrubbed.
    assert refused.value.recovery_action is None
    assert refused.value.stop_reason is None
    assert (history.read_bytes(), archived.read_bytes()) == before
    assert not (manager.registry / "backups").exists()


def test_redact_pending_revive_absent_record_never_cleans_an_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "pending-revive")
    record = manager.get("worker")
    archived = _put(manager.registry / "archive" / "worker-100-1" / "queue"
                    / "processed" / "a.json", json.dumps({"text": "clean"}))
    journals = manager.registry / ".revives"
    journals.mkdir(mode=0o700)
    metadata = directory.stat()
    agent._atomic_json(str(journals / f"{record.token}.json"), {
        "schema": "agentctl-revive/v1", "name": "worker",
        "old_token": record.token, "new_token": "new-generation",
        "phase": "launching", "started_at": 0.0,
        "old_directory_device": metadata.st_dev,
        "old_directory_inode": metadata.st_ino,
        "new_directory_device": metadata.st_dev,
        "new_directory_inode": metadata.st_ino + 1,
        "old_record_sha256": hashlib.sha256(
            (directory / "agent.json").read_bytes()).hexdigest(),
        "stopped_record_sha256": "0" * 64, "ready_record_sha256": None,
        "proof": {
            "kind": "missing", "pane_id": record.pane_id, "tab_id": record.tab_id,
            "workspace_id": record.workspace_id, "cwd": record.cwd,
            "terminal_id": None, "reported_agent": None,
            "reported_session_agent": None, "reported_session_value": None,
            "shell": None, "shell_executable": None,
        },
    })
    shutil.rmtree(directory)
    before = archived.read_bytes()
    with pytest.raises(AgentDeliveryError, match="incomplete") as refused:
        manager.redact("worker", SECRET)
    assert refused.value.recovery_action is None
    assert refused.value.stop_reason is None
    assert archived.read_bytes() == before
    assert not (manager.registry / "backups").exists()


def test_redact_alias_name_holding_the_literal_is_never_noted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    root = tmp_path / "alias-literal"
    root.mkdir()
    manager, _fake = setup(root, monkeypatch)
    literal = "secret-123456"
    manager.start(literal, cwd=str(root))
    manager.rename(literal, "renamed", keep_alias="14d")
    directory = Path(manager._directory("renamed"))
    path = _sole_target(directory, "processed", json.dumps({"text": literal}))
    capsys.readouterr()
    result = manager.redact(literal, literal)
    captured = capsys.readouterr()
    assert captured.err == ""
    assert manager.alias_used is None
    assert result["name"] == "renamed"
    assert result["total_matches"] == 1 and result["clean"] is True
    assert result["left_behind"] == {"keys": 0, "unparseable_lines": 0,
                                     "names": 0, "raw": 0}
    assert literal not in json.dumps(result)
    assert json.loads(path.read_text(encoding="utf-8")) == {"text": "[redacted]"}


def test_redact_non_utf8_target_filename_is_lossy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, directory = _fresh(tmp_path, monkeypatch, "non-utf8")
    _stop(manager)
    _clear_targets(directory)
    processed = directory / "queue" / "processed"
    processed.mkdir(parents=True)
    target = os.fsencode(processed) + b"/bad-\xff.json"
    with open(target, "wb") as stream:
        stream.write(json.dumps({"text": SECRET}).encode("utf-8"))
    result = manager.redact("worker", SECRET)
    assert result["total_matches"] == 1 and result["clean"] is True
    with open(target, "rb") as stream:
        rewritten = stream.read()
    assert SECRET.encode("utf-8") not in rewritten
    assert b"[redacted]" in rewritten
    audit = (manager.registry / "backups" / "redact-audit.jsonl").read_text(
        encoding="utf-8")
    assert [json.loads(line)["phase"] for line in audit.splitlines()] == [
        "started", "completed"]
