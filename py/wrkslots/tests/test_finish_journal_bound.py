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
import os
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import (
    checkout,
    command,
    create,
    git,
    make_project,
    mark_owner_dead,
    set_liveness,
    update_configuration,
)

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
    with pytest.raises(cli.Refusal, match="journal-over-bound") as carried:
        cli._carry_recorded_helpers(path, payload)
    assert "state: nothing was written" in str(carried.value)
    assert "remedy: inspect its x.removal_policy.abandoned entries by hand" in str(carried.value)


def test_the_file_size_alone_chooses_parse_or_scan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """At the bound the file is parsed whole; one byte over it, only the key scan runs."""

    path = tmp_path / "ACTIVE.testhost.journal"
    size = _write(path, _journal(entries=2_000, helpers=[_HELPER]))
    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", size)
    assert cli._journal_file_records_helpers(path) is True  # parsed: the helper is read
    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", size - 1)
    with pytest.raises(cli.Refusal, match=rf"^journal-over-bound: .* is {size} bytes, over the "):
        cli._journal_file_records_helpers(path)


def test_clear_journal_over_the_bound_keeps_only_the_record_and_says_what_stands(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """_clear_journal runs at the END of a finish, remove or recover, after its steps are done.

    A journal over the bound that names a removal policy does not raise out of it (that would
    hide completed work behind an error) and never claims "nothing was changed": it says the
    reported steps stand and that only clearing the record was withheld.
    """

    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    journal_path = cli._journal_path(config)
    journal = _journal(entries=2_000, helpers=[_HELPER])
    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", 64 * 1024)
    assert _write(journal_path, journal) > 64 * 1024
    cli._clear_journal(config, journal)
    assert journal_path.exists()
    err = capsys.readouterr().err
    assert f"wrkslots: WARNING: journal-over-bound: {journal_path.name} is " in err
    assert "the steps this command reported as done stand" in err
    assert f"only clearing the record was withheld, so {journal_path.name} and the slot's hold" in err
    assert "remedy: inspect its x.removal_policy.abandoned entries by hand" in err
    assert "nothing was changed" not in err


def test_the_scan_assumes_an_unescaped_key(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Pinned limit: over the bound, the scan looks for the key as every wrkslots writer emits it.

    Python's json.dumps and Rust's serde_json write ASCII object keys unescaped. A key spelled
    with a JSON escape is the same key to a JSON reader but is not found by the byte scan, so
    such a journal (no wrkslots writer produces one) reads as recording no helper.
    """

    monkeypatch.setattr(cli, "_JOURNAL_BYTES_LIMIT", 64 * 1024)
    path = tmp_path / "ACTIVE.testhost.journal"
    raw = json.dumps(_journal(entries=2_000, helpers=[_HELPER]))
    escaped = raw.replace('"removal_policy"', '"removal\\u005fpolicy"')
    assert escaped != raw
    path.write_text(escaped, encoding="utf-8")
    assert path.stat().st_size > 64 * 1024
    assert json.loads(escaped)["x"]["removal_policy"]["abandoned"] == [_HELPER]
    assert cli._journal_file_records_helpers(path) is False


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


def _ignore(repository: Path, *names: str) -> None:
    (repository / ".gitignore").write_text("".join(f"{name}\n" for name in names))
    git(repository, "add", ".gitignore")
    git(repository, "commit", "-q", "-m", "ignore provisioning output")
    git(repository, "push", "-q", "origin", "main")


#: A hang backstop, not a budget: remove's host-wide process census follows the host's load
#: (see test_finish_provisioned's _HOST_CENSUS_BACKSTOP). No pass or fail depends on it.
@pytest.mark.timeout(1800)
def test_recover_clears_a_completed_finish_journal_over_one_mib(tmp_path: Path) -> None:
    """End to end, through the CLI: the jam forms, and recover clears it.

    Below writer level 3 a remove keeps every discarded ignored file inline in its finish journal
    (and warns "ignored-evidence-inline"); with enough of them the journal passes 1 MiB. The
    remove is stopped just after it records the operation as completed, leaving that completed
    finish journal, with no removal policy, on disk: every registry write now refuses on it. One
    'wrkslots recover' must clear it (it used to keep it as "helper-still-recorded" forever), and
    the write then succeeds. The persisted form is unchanged: the list stays inline, no summary.
    """

    project, repository, _remote = make_project(tmp_path)
    _ignore(repository, "ignored/")
    update_configuration(project, writer_ceiling=2)
    assert create(project).returncode == 0
    bulk = checkout(project) / "ignored" / ("d" * 150)
    bulk.mkdir(parents=True)
    count = 4_500
    for index in range(count):
        (bulk / f"f-{index:04d}.bin").write_text("x\n")
    mark_owner_dead(project)
    set_liveness(project, "dead")
    interrupted = command(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--discard-ignored",
        "--no-lock-budget",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-operation-completed"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    assert (
        f"wrkslots: WARNING: ignored-evidence-inline: {count} ignored files of checkout "
        in interrupted.stderr
    )
    assert "writer_ceiling is 2; level 3 (#1772) keeps 64 inline" in interrupted.stderr
    assert "helper-still-recorded" not in interrupted.stderr
    journal_path = project / "worktrees" / "ACTIVE.testhost.journal"
    raw = journal_path.read_bytes()
    assert len(raw) > 1 << 20
    assert cli._REMOVAL_POLICY_KEY_BYTES not in raw
    journal = json.loads(raw)
    assert journal["kind"] == "finish"
    salvage = [item for item in journal["salvage"] if item.get("ignored_files")]
    assert [len(item["ignored_files"]) for item in salvage] == [count]
    assert "ignored_summary" not in salvage[0]

    jammed = create(project, slot="slot02", branch="codex/other")
    assert jammed.returncode != 0
    refusal = jammed.stdout + jammed.stderr
    assert journal_path.name in refusal and "'wrkslots recover'" in refusal, refusal

    recovered = command(project, "recover", "--coordinator-pid", str(os.getpid()))
    assert recovered.returncode == 0, recovered.stderr
    assert "helper-still-recorded" not in recovered.stderr
    assert not journal_path.exists()
    unjammed = create(project, slot="slot02", branch="codex/other")
    assert unjammed.returncode == 0, unjammed.stderr
