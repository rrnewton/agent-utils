"""#2676 wrkslots-finish-journal-size-bound-reads-as-helper: size never means "a helper is recorded".

The #2392 barrier keeps a finish journal while its file records a mutating helper
(``x.removal_policy.abandoned``), and unreadable content counts as "recorded" (fail closed). The
file used to be read with a 1 MiB bound, so a completed finish journal over 1 MiB (one held a
3.9 MB salvage list of 14,307 discarded ignored files, and no removal policy at all) read as
"records a helper": every recover kept it, and every registry write then refused on it.

Now the file is read at the general journal bound. A journal over that bound is scanned for the
removal-policy key: absent, it records no helper; present, it is refused by name, never silently
kept. Unparsable content still counts as recorded. A helper recorded in a large journal still counts.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import make_project

_TOKEN = "0123456789abcdef0123456789abcdef"
_HELPER = {
    "op": "delete",
    "argv": ["btrfs", "subvolume", "delete", "/x"],
    "boot_id": "boot",
    "at": "2026-12-01T00:00:00Z",
    "state": "abandoned",
    "token": _TOKEN,
    "pid": 4242,
    "start": 7,
}


def _salvage(entries: int) -> list[dict[str, object]]:
    return [
        {
            "checkout": "repo",
            "ignored_files": [
                {
                    "bytes": 763,
                    "disposition": "discarded",
                    "path": f"third-party/rust/vendor/crate-{index:05d}/src/lib.rs",
                    "sha256": "ab" * 32,
                }
                for index in range(entries)
            ],
        }
    ]


def _journal(*, entries: int, helpers: list[dict[str, object]] | None = None) -> dict[str, object]:
    journal: dict[str, object] = {
        "schema": 1,
        "kind": "finish",
        "slot": "s1",
        "machine": "testhost",
        "phase": "removed",
        "salvage": _salvage(entries),
    }
    if helpers is not None:
        journal["x"] = {
            "removal_policy": {
                "policy": cli.REMOVAL_POLICY_UNIT_PROOF,
                "accept_unreadable": [],
                **({"abandoned": helpers} if helpers else {}),
            }
        }
    return journal


def _write(path: Path, journal: dict[str, object]) -> int:
    path.write_text(json.dumps(journal), encoding="utf-8")
    return path.stat().st_size


def test_a_completed_journal_over_one_mib_records_no_helper(tmp_path: Path) -> None:
    path = tmp_path / "ACTIVE.testhost.journal"
    size = _write(path, _journal(entries=12_000))
    assert 1 << 20 < size < cli._JOURNAL_BYTES_LIMIT  # over the old bound, under the journal bound
    assert cli._journal_file_records_helpers(path) is False
    # A write of the same journal carries nothing and refuses nothing.
    payload = _journal(entries=1, helpers=[])
    assert cli._carry_recorded_helpers(path, payload) == payload


def test_a_helper_recorded_in_a_large_journal_still_counts(tmp_path: Path) -> None:
    path = tmp_path / "ACTIVE.testhost.journal"
    size = _write(path, _journal(entries=12_000, helpers=[_HELPER]))
    assert size > 1 << 20
    assert cli._journal_file_records_helpers(path) is True
    carried = cli._carry_recorded_helpers(path, _journal(entries=1, helpers=[]))
    policy = cli._journal_removal_policy(path, carried)
    assert policy is not None and policy["abandoned"] == [_HELPER]


def test_unparsable_content_still_counts_as_recorded(tmp_path: Path) -> None:
    path = tmp_path / "ACTIVE.testhost.journal"
    path.write_text('{"kind": "finish", "salvage": [', encoding="utf-8")
    assert cli._journal_file_records_helpers(path) is True


def test_over_the_journal_bound_only_the_policy_key_decides(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", 64 * 1024)
    path = tmp_path / "ACTIVE.testhost.journal"
    assert _write(path, _journal(entries=2_000)) > 64 * 1024
    assert cli._journal_file_records_helpers(path) is False
    payload = _journal(entries=1, helpers=[])
    assert cli._carry_recorded_helpers(path, payload) == payload
    # Naming a removal policy, it is refused by name: never read as "recorded", never kept silently.
    _write(path, _journal(entries=2_000, helpers=[_HELPER]))
    with pytest.raises(cli.Refusal, match=r"^journal-over-bound: ACTIVE\.testhost\.journal is "):
        cli._journal_file_records_helpers(path)
    with pytest.raises(cli.Refusal, match="journal-over-bound"):
        cli._carry_recorded_helpers(path, payload)


def test_the_policy_key_is_found_across_a_read_boundary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", 64 * 1024)
    path = tmp_path / "ACTIVE.testhost.journal"
    key = cli._REMOVAL_POLICY_KEY_BYTES
    prefix = b'{"pad": "' + b"x" * ((1 << 20) - 5 - len(b'{"pad": "') - 3) + b'", '
    raw = prefix + key + b': {}, "end": "' + b"y" * 4096 + b'"}'
    assert len(prefix) < 1 << 20 < len(prefix) + len(key)  # the key straddles the first read
    path.write_bytes(raw)
    with pytest.raises(cli.Refusal, match="journal-over-bound"):
        cli._journal_file_records_helpers(path)


def test_clear_journal_clears_a_large_completed_finish_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The jam itself: completing a finish whose journal is over 1 MiB removes the journal."""

    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    journal_path = cli._journal_path(config)
    journal = _journal(entries=12_000)
    assert _write(journal_path, journal) > 1 << 20
    cli._clear_journal(config, journal)
    assert not journal_path.exists()
    assert "helper-still-recorded" not in capsys.readouterr().err
    # With a helper recorded, the same large journal is still the barrier.
    with_helper = _journal(entries=12_000, helpers=[_HELPER])
    _write(journal_path, with_helper)
    cli._clear_journal(config, with_helper)
    assert journal_path.exists()
    assert "helper-still-recorded" in capsys.readouterr().err
