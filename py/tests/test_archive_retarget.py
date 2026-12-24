"""Focused tests for the Python archive set-aside mirror (#2028 v2)."""
import json
import os
import time
from pathlib import Path
from types import SimpleNamespace

import pytest

from agentctl import agent as delivery
from agentctl import subagents
from agentctl.client import HerdrClient
from agentctl.subagents import ManagedAgents, _set_aside_archived_queue


def _queue(root: Path) -> Path:
    for lane in ("inbox", "inbox.v2", "inflight", "processed", "failed", "cancelled"):
        (root / lane).mkdir(parents=True, exist_ok=True)
    return root


def _put(queue: Path, lane: str, mid: str, text: str, not_after: float | None = None, **extra: object) -> None:
    doc = {"id": mid, "text": text, "queued_at": time.time(), "delivery_attempts": 0, **extra}
    if not_after is not None:
        doc["not_after"] = not_after
    (queue / lane / f"{mid}.json").write_text(json.dumps(doc))


def test_pending_set_aside_raised_never_processed(tmp_path: Path) -> None:
    queue = _queue(tmp_path / "queue")
    _put(queue, "inbox.v2", "keep-1", "hello world", not_after=4_102_444_800_000)
    items = _set_aside_archived_queue(queue)
    assert [item["id"] for item in items] == ["keep-1"]
    aside = json.loads((queue / "cancelled/keep-1.json").read_text())
    assert aside["cancel_reason"] == "stranded-archived"
    assert aside["delivery_state"] == "cancelled"
    assert not (queue / "processed/keep-1.json").exists()
    assert not (queue / "inbox.v2/keep-1.json").exists()


def test_expired_is_stranded_expired(tmp_path: Path) -> None:
    queue = _queue(tmp_path / "queue")
    _put(queue, "inbox", "old-1", "stale", not_after=1)
    items = _set_aside_archived_queue(queue)
    assert items[0]["outcome"] == "stranded-expired"
    aside = json.loads((queue / "cancelled/old-1.json").read_text())
    assert aside["cancel_reason"] == "stranded-expired"


def test_inflight_maybe_typed_is_possibly_submitted(tmp_path: Path) -> None:
    queue = _queue(tmp_path / "queue")
    _put(queue, "inflight", "half-1", "half typed", paste_started_at=1.0)
    items = _set_aside_archived_queue(queue)
    assert items[0]["outcome"] == "possibly_submitted"
    failed = json.loads((queue / "failed/half-1.json").read_text())
    assert failed["possibly_submitted"] is True
    assert not (queue / "processed/half-1.json").exists()


def test_archive_quarantines_typed_raw_slash_and_every_inflight_typing_mark(tmp_path: Path) -> None:
    # #2838: the Python stop/archive sweep mirrored neither Rust guard, so a
    # pending slash command typing may have reached was cancelled stranded
    # (expired or not) and inflight read only part of the typing stamps.
    queue = _queue(tmp_path / "queue")
    raw = {"sender": "lead", "proof": "manager", "sender_token": "g"}
    # Pending: flag-only and expired, paste-stamped, repended stranded, untyped.
    _put(queue, "inbox.v2", "raw-flag", "/compact", not_after=1,
         raw_slash=raw, possibly_submitted=True)
    _put(queue, "inbox.v2", "raw-stamped", "/compact", raw_slash=raw, paste_started_at=123.0)
    _put(queue, "inbox.v2", "raw-stranded", "/compact", raw_slash=raw, stranded_at=124.0)
    _put(queue, "inbox.v2", "raw-untyped", "/compact", raw_slash=raw)
    # Inflight: every typing mark alone, plus false flags as the untyped control.
    marks: list[tuple[str, str, object]] = [
        ("inflight-typing-began", "typing_began", True),
        ("inflight-paste-started", "paste_started_at", 1.0),
        ("inflight-paste-written", "paste_written_at", 1.0),
        ("inflight-key-sent", "key_sent_at", 1.0),
        ("inflight-prompt-written", "prompt_written_at", 1.0),
        ("inflight-stranded", "stranded_at", 1.0),
        ("inflight-second-enter", "second_enter_at", 1.0),
        ("inflight-typed-as", "typed_as", "half typed"),
        ("inflight-paste-label", "paste_label", "[Pasted]"),
        ("inflight-flag", "possibly_submitted", True),
    ]
    for mid, key, value in marks:
        _put(queue, "inflight", mid, "half typed", None, **{key: value})
    _put(queue, "inflight", "inflight-untyped", "never typed",
         typing_began=False, possibly_submitted=False)

    items = _set_aside_archived_queue(queue)
    outcomes = {item["id"]: item["outcome"] for item in items}
    quarantined: list[tuple[str, str, object]] = [
        ("raw-flag", "possibly_submitted", True),
        ("raw-stamped", "paste_started_at", 123.0),
        ("raw-stranded", "stranded_at", 124.0),
        *marks,
    ]
    for mid, key, value in quarantined:
        assert outcomes[mid] == "possibly_submitted", mid
        failed = json.loads((queue / f"failed/{mid}.json").read_text())
        assert failed[key] == value, (mid, failed)
        assert failed["possibly_submitted"] is True, (mid, failed)
        assert failed["delivery_state"] == "failed", (mid, failed)
        assert "never replayed" in failed["delivery_error"], (mid, failed)
        assert "cancel_reason" not in failed, (mid, failed)
        assert not (queue / f"cancelled/{mid}.json").exists(), mid
        sidecar = json.loads((queue / f"failed/{mid}.json.error").read_text())
        assert sidecar["outcome"] == "possibly_submitted", (mid, sidecar)
        assert sidecar["artifact"] == f"{mid}.json", (mid, sidecar)
        assert sidecar["error"] == failed["delivery_error"], (mid, sidecar)
    for mid in ("raw-flag", "raw-stamped", "raw-stranded"):
        assert json.loads((queue / f"failed/{mid}.json").read_text())["raw_slash"] == raw
        assert not (queue / f"inbox.v2/{mid}.json").exists()
    assert outcomes["raw-untyped"] == "stranded-archived"
    assert (queue / "cancelled/raw-untyped.json").exists()
    assert outcomes["inflight-untyped"] == "stranded-archived"
    assert (queue / "cancelled/inflight-untyped.json").exists()


def test_archive_notice_names_each_outcome_without_inviting_a_resend(tmp_path: Path) -> None:
    # #2838: one "undelivered, not delivered" verdict for the sweep invited
    # re-sending a possibly-submitted command beside the stranded items.
    registry = tmp_path / "registry"
    lead = registry / "agents" / "lead"
    lead.mkdir(parents=True)
    (lead / "agent.json").write_text("{}")
    (registry / "coordinator.json").write_text(json.dumps({"name": "lead"}))
    queue = _queue(tmp_path / "archived" / "queue")
    _put(queue, "inbox.v2", "raw-flag", "/compact", not_after=1,
         raw_slash={"sender": "lead", "proof": "manager", "sender_token": "g"},
         possibly_submitted=True)
    _put(queue, "inbox", "plain", "never typed")

    manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
    manager._raise_archived_stranded("worker", queue)

    notices = list((lead / "queue" / "inbox").glob("*.json"))
    assert len(notices) == 1
    notice = json.loads(notices[0].read_text())
    assert notice["send_kind"] == "bridge-notice"
    text = notice["text"]
    assert "[possibly_submitted] raw-flag" in text
    assert "[stranded-archived] plain" in text
    assert "possibly_submitted may have been delivered; do not re-send it under a new id" in text
    assert "undelivered" not in text and "not delivered" not in text


def test_archive_sweep_skips_what_the_queue_reader_wont_read(tmp_path: Path) -> None:
    # The sweep runs after the rename has published the archive, so a
    # deeply nested file must get a torn file's answer -- skipped
    # where it stands, in flight included -- rather than raising
    # RecursionError out of an archive that already happened. A stamp
    # no calendar holds isn't worth raising for either.
    queue = _queue(tmp_path / "queue")
    deep = "[" * 10000 + "]" * 10000
    damaged = {
        "inbox/a-deep.json": '{"id":"a-deep","text":"t","queued_at":1,"not_after":' + deep + "}",
        "inbox/b-surrogate.json": r'{"id":"b-surrogate","text":"t","not_after":"bad \ud800"}',
        "inbox/c-torn.json": "{ torn",
        "inbox/d-notext.json": '{"id":"d-notext","queued_at":1}',
        "inbox/e-nan.json": '{"id":"e-nan","text":"t","queued_at":NaN}',
        "inflight/h-deep.json": '{"id":"h-deep","text":"t","paste_started_at":1,"x":' + deep + "}",
    }
    for relative, raw in damaged.items():
        (queue / relative).write_text(raw, encoding="utf-8")
    _put(queue, "inbox", "later", "later work")
    # Readable, but no float or calendar holds the stamp and no float
    # holds the deadline: the sweep still raises it.
    (queue / "inbox/huge.json").write_text(json.dumps(
        {"id": "huge", "text": "huge stamps", "queued_at": 10 ** 400,
         "not_after": 10 ** 400}), encoding="utf-8")
    (queue / "inbox/overflowing.json").write_text(
        '{"id":"overflowing","text":"old","queued_at":1e999,"not_after":1}',
        encoding="utf-8")
    _put(queue, "inflight", "inflight-later", "never typed")

    items = _set_aside_archived_queue(queue)

    outcomes = {item["id"]: item["outcome"] for item in items}
    assert outcomes == {"later": "stranded-archived", "huge": "stranded-archived",
                        "overflowing": "stranded-expired",
                        "inflight-later": "stranded-archived"}
    for relative, raw in damaged.items():
        assert (queue / relative).read_text(encoding="utf-8") == raw, relative
        assert not (queue / "cancelled" / Path(relative).name).exists(), relative
        assert not (queue / "failed" / Path(relative).name).exists(), relative
    assert (queue / "cancelled/later.json").exists()


def test_archive_sweep_guards_the_notice_and_files_per_item(tmp_path: Path) -> None:
    # The reader isn't the only place a published archive could
    # raise. It accepts an envelope whose "from" isn't an object and
    # a stamp in the first hours of year 1, and the notice raised on
    # both after the sweep had already written the cancelled record,
    # so the item stood in two lanes with later work unswept and no
    # notice at all. A directory planted at a destination did the
    # same. Rust's walk answers nothing for a non-object, its stamp
    # is integer arithmetic, and it keeps a row only where the filing
    # succeeded, a sidecar it can't write not unfiling its item.
    queue = _queue(tmp_path / "queue")
    raw = {"sender": "lead", "proof": "manager", "sender_token": "g"}
    _put(queue, "inbox", "a-envelope", "teach", envelope={"from": "lead"})
    _put(queue, "inbox", "b-envelope-list", "teach", envelope={"from": ["lead"]})
    _put(queue, "inbox", "c-envelope-string", "teach", envelope="lead")
    _put(queue, "inbox", "d-team", "teach", envelope={"from": {"team": "peers"}})
    # Year 1, 01:00 UTC: the calendar holds it there, but not five
    # hours west, so the conversion has to sit inside the guard.
    (queue / "inbox/e-year1.json").write_text(json.dumps(
        {"id": "e-year1", "text": "old work", "queued_at": -62_135_596_800 + 3600}),
        encoding="utf-8")
    (queue / "inbox/f-year1-exact.json").write_text(json.dumps(
        {"id": "f-year1-exact", "text": "older work", "queued_at": -62_135_596_800}),
        encoding="utf-8")
    # Filings this sweep can't make, one per caller: a directory at
    # the cancelled or failed destination leaves that item where it
    # stands, unreported, and costs nothing behind it.
    _put(queue, "inbox", "g-blocked-cancelled", "blocked")
    (queue / "cancelled/g-blocked-cancelled.json").mkdir()
    _put(queue, "inbox.v2", "h-blocked-raw", "/compact", raw_slash=raw,
         possibly_submitted=True)
    (queue / "failed/h-blocked-raw.json").mkdir()
    _put(queue, "inflight", "i-blocked-typed", "half typed", paste_started_at=1.0)
    (queue / "failed/i-blocked-typed.json").mkdir()
    _put(queue, "inflight", "j-blocked-untyped", "never typed")
    (queue / "cancelled/j-blocked-untyped.json").mkdir()
    # A directory under the sidecar's name doesn't unfile its item.
    _put(queue, "inflight", "k-sidecar-dir", "half typed", paste_started_at=1.0)
    (queue / "failed/k-sidecar-dir.json.error").mkdir()
    _put(queue, "inbox", "z-later", "later work")
    _put(queue, "inflight", "z-inflight-later", "never typed")

    items = _set_aside_archived_queue(queue)

    by_id = {item["id"]: item for item in items}
    assert {item["id"]: item["outcome"] for item in items} == {
        "a-envelope": "stranded-archived",
        "b-envelope-list": "stranded-archived",
        "c-envelope-string": "stranded-archived",
        "d-team": "stranded-archived",
        "e-year1": "stranded-archived",
        "f-year1-exact": "stranded-archived",
        "k-sidecar-dir": "possibly_submitted",
        "z-later": "stranded-archived",
        "z-inflight-later": "stranded-archived",
    }
    assert by_id["a-envelope"]["sender"] == "unknown"
    assert by_id["b-envelope-list"]["sender"] == "unknown"
    assert by_id["c-envelope-string"]["sender"] == "unknown"
    assert by_id["d-team"]["sender"] == "peers"
    # The year-1 stamps fall back to now rather than raising. The
    # fallback is today's, so the row can't carry year 1 or a
    # negative year, and the shape stays the notice's own.
    for identifier in ("e-year1", "f-year1-exact"):
        stamp = by_id[identifier]["queued_et"]
        assert stamp.endswith(" ET") and int(stamp[:4]) > 2000, (identifier, stamp)
        assert (queue / f"cancelled/{identifier}.json").exists()
        assert not (queue / f"inbox/{identifier}.json").exists()
    for lane, identifier in (("inbox", "g-blocked-cancelled"),
                             ("inbox.v2", "h-blocked-raw"),
                             ("inflight", "i-blocked-typed"),
                             ("inflight", "j-blocked-untyped")):
        assert (queue / f"{lane}/{identifier}.json").exists(), identifier
    assert json.loads((queue / "failed/k-sidecar-dir.json").read_text())[
        "possibly_submitted"] is True
    assert (queue / "failed/k-sidecar-dir.json.error").is_dir()
    assert not (queue / "inflight/k-sidecar-dir.json").exists()
    assert (queue / "cancelled/z-later.json").exists()
    assert (queue / "cancelled/z-inflight-later.json").exists()


def test_archive_move_still_raises_its_notice_beside_a_bad_row(tmp_path: Path) -> None:
    # The publish-then-raise shape itself, through _move_to_archive:
    # the rename has already published the archive when the sweep
    # meets the envelope and the year-1 stamp, so a raise there lost
    # the notice for work that had already moved.
    registry = tmp_path / "registry"
    lead = registry / "agents" / "lead"
    lead.mkdir(parents=True)
    (lead / "agent.json").write_text("{}")
    (registry / "coordinator.json").write_text(json.dumps({"name": "lead"}))
    queue = _queue(registry / "agents" / "worker" / "queue")
    _put(queue, "inbox", "a-teach", "teach", envelope={"from": "lead"})
    (queue / "inbox/b-year1.json").write_text(json.dumps(
        {"id": "b-year1", "text": "old work", "queued_at": -62_135_596_800 + 3600}),
        encoding="utf-8")
    _put(queue, "inbox", "g-blocked", "blocked")
    (queue / "cancelled/g-blocked.json").mkdir()
    _put(queue, "inbox", "z-later", "later work")
    archive = registry / "archive"
    archive.mkdir()
    destination = archive / "worker-old"

    manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
    manager._move_to_archive("worker", destination, archive)

    assert not (registry / "agents" / "worker").exists()
    assert (destination / "queue/cancelled/a-teach.json").exists()
    assert (destination / "queue/inbox/g-blocked.json").exists()
    notices = list((lead / "queue" / "inbox").glob("*.json"))
    assert len(notices) == 1
    text = json.loads(notices[0].read_text())["text"]
    assert "[stranded-archived] a-teach from unknown" in text
    assert "[stranded-archived] b-year1" in text
    assert "[stranded-archived] z-later" in text
    assert "g-blocked" not in text


def test_archive_sweep_reports_a_filing_it_cant_unlink(tmp_path: Path) -> None:
    # A read-only lane is the plain case behind the filing guard: the
    # destination write landed and only the unlink failed, so the old
    # single catch returned False with the item in two lanes and no
    # row, notice or log. Nothing sweeps an archive again on its own,
    # so that duplicate wouldn't heal. Rust can't make it, since it
    # rewrites the source in place first and the lane fails there.
    if os.geteuid() == 0:
        pytest.skip("root unlinks from a read-only lane anyway")
    queue = _queue(tmp_path / "queue")
    raw = {"sender": "lead", "proof": "manager", "sender_token": "g"}
    _put(queue, "inbox", "a-plain", "never typed")
    _put(queue, "inbox", "z-later", "later work")
    _put(queue, "inbox.v2", "b-raw", "/compact", raw_slash=raw,
         possibly_submitted=True)
    _put(queue, "inflight", "c-typed", "half typed", paste_started_at=1.0)
    _put(queue, "inflight", "d-untyped", "never typed")
    lanes = [queue / lane for lane in ("inbox", "inbox.v2", "inflight")]
    for lane in lanes:
        lane.chmod(0o555)
    try:
        items = _set_aside_archived_queue(queue)
    finally:
        for lane in lanes:
            lane.chmod(0o700)

    assert {item["id"]: item["outcome"] for item in items} == {
        "a-plain": "stranded-archived",
        "z-later": "stranded-archived",
        "b-raw": "possibly_submitted",
        "c-typed": "possibly_submitted",
        "d-untyped": "stranded-archived",
    }
    # Both copies stand, and the row is what says so: the filing is
    # real, sidecar included, and the source is forensic beside it.
    for lane_name, identifier in (("inbox", "a-plain"), ("inbox", "z-later"),
                                  ("inbox.v2", "b-raw"), ("inflight", "c-typed"),
                                  ("inflight", "d-untyped")):
        assert (queue / lane_name / f"{identifier}.json").exists(), identifier
    assert (queue / "cancelled/a-plain.json").exists()
    assert (queue / "cancelled/z-later.json").exists()
    assert (queue / "cancelled/d-untyped.json").exists()
    for identifier in ("b-raw", "c-typed"):
        assert json.loads((queue / f"failed/{identifier}.json").read_text())[
            "possibly_submitted"] is True
        assert (queue / f"failed/{identifier}.json.error").exists()

    # The same lane through the real move: the notice names the
    # duplicate rather than the coordinator hearing nothing at all.
    registry = tmp_path / "registry"
    lead = registry / "agents" / "lead"
    lead.mkdir(parents=True)
    (lead / "agent.json").write_text("{}")
    (registry / "coordinator.json").write_text(json.dumps({"name": "lead"}))
    worker_queue = _queue(registry / "agents" / "worker" / "queue")
    _put(worker_queue, "inbox", "a-plain", "never typed")
    _put(worker_queue, "inbox", "z-later", "later work")
    (worker_queue / "inbox").chmod(0o555)
    archive = registry / "archive"
    archive.mkdir()
    destination = archive / "worker-old"
    manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
    try:
        manager._move_to_archive("worker", destination, archive)
    finally:
        (destination / "queue/inbox").chmod(0o700)
    assert (destination / "queue/inbox/a-plain.json").exists()
    assert (destination / "queue/cancelled/a-plain.json").exists()
    notices = list((lead / "queue" / "inbox").glob("*.json"))
    assert len(notices) == 1
    text = json.loads(notices[0].read_text())["text"]
    assert "[stranded-archived] a-plain" in text
    assert "[stranded-archived] z-later" in text


def test_archive_sweep_asks_the_destination_when_the_write_raises(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The atomic write can also fail after its replace -- the
    # directory fsync is the plain case -- so a raise doesn't say the
    # item wasn't filed, and treating it as one left the same silent
    # duplicate a read-only lane did. The destination answers, by its
    # exact bytes: a standing collision or a FIFO the failed write
    # left there isn't this filing, while a number that overflowed a
    # float files as a literal the queue reader then refuses.
    queue = _queue(tmp_path / "fsync" / "queue")
    _put(queue, "inbox", "a-plain", "never typed")
    (queue / "inbox/b-overflow.json").write_text(
        '{"id":"b-overflow","text":"old","queued_at":1e999,"not_after":1}',
        encoding="utf-8")
    _put(queue, "inbox", "c-blocked", "blocked")
    (queue / "cancelled/c-blocked.json").mkdir()
    _put(queue, "inflight", "d-typed", "half typed", paste_started_at=1.0)
    _put(queue, "inbox", "z-later", "later work")

    def _no_fsync(path: str) -> None:
        raise OSError(5, "Input/output error")

    with monkeypatch.context() as patch:
        patch.setattr(delivery, "_fsync_dir", _no_fsync)
        items = _set_aside_archived_queue(queue)

    assert {item["id"]: item["outcome"] for item in items} == {
        "a-plain": "stranded-archived",
        "b-overflow": "stranded-expired",
        "d-typed": "possibly_submitted",
        "z-later": "stranded-archived",
    }
    for identifier in ("a-plain", "b-overflow", "z-later"):
        assert (queue / f"cancelled/{identifier}.json").exists(), identifier
        assert not (queue / f"inbox/{identifier}.json").exists(), identifier
    assert "Infinity" in (queue / "cancelled/b-overflow.json").read_text()
    assert (queue / "failed/d-typed.json").exists()
    assert (queue / "failed/d-typed.json.error").exists()
    assert (queue / "inbox/c-blocked.json").exists()

    if os.geteuid() == 0:
        return
    # A write that never reached its replace: the destination lane is
    # read-only, so no temporary file lands there at all. What already
    # stands under each name mustn't answer for the filing.
    standing = _queue(tmp_path / "standing" / "queue")
    _put(standing, "inbox", "a-collision", "never typed")
    (standing / "cancelled/a-collision.json").write_text(
        json.dumps({"id": "a-collision", "text": "an older copy"}))
    _put(standing, "inbox", "b-fifo", "never typed")
    os.mkfifo(standing / "cancelled/b-fifo.json")
    _put(standing, "inbox", "c-link", "never typed")
    elsewhere = tmp_path / "elsewhere.json"
    elsewhere.write_text(json.dumps({"id": "c-link", "text": "somewhere else"}))
    (standing / "cancelled/c-link.json").symlink_to(elsewhere)
    (standing / "cancelled").chmod(0o555)
    try:
        items = _set_aside_archived_queue(standing)
    finally:
        (standing / "cancelled").chmod(0o700)
    assert items == []
    for identifier in ("a-collision", "b-fifo", "c-link"):
        assert (standing / f"inbox/{identifier}.json").exists(), identifier


def test_archive_move_loses_only_the_notice_it_cant_file(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # Guarding the sweep wasn't the end of the chain. Its caller did a
    # bare mkdir and atomic write for the notice, in both branches, so
    # ordinary readable items still raised a raw I/O error out of an
    # archive the rename had published and a stop whose pane had
    # closed -- a directory at the self-notice destination, a file or
    # a read-only directory in the way of the coordinator's inbox,
    # where a full disk takes the same branch. Rust lets every notice
    # error go, and serde refuses a lone surrogate before it sees one.
    stamp = 1_700_000_000
    monkeypatch.setattr(subagents, "time",
                        SimpleNamespace(time=lambda: float(stamp)))
    deep = "[" * 10000 + "]" * 10000
    shapes = ("self-notices-file", "self-notice-dir", "self-notices-readonly",
              "coord-inbox-file", "coord-queue-file", "coord-inbox-readonly",
              "coordinator-surrogate", "coordinator-deep",
              "coordinator-reserved", "coordinator-both-layouts",
              "coordinator-nul", "self-ok")
    for shape in shapes:
        if shape.endswith("readonly") and os.geteuid() == 0:
            continue
        registry = tmp_path / shape / "registry"
        lead = registry / "agents" / "lead"
        lead.mkdir(parents=True)
        (lead / "agent.json").write_text("{}")
        designated = "worker" if shape.startswith("self") else "lead"
        (registry / "coordinator.json").write_text(
            json.dumps({"name": designated}))
        queue = _queue(registry / "agents" / "worker" / "queue")
        _put(queue, "inbox", "a-plain", "never typed")
        _put(queue, "inbox", "z-later", "later work")
        restore: list[Path] = []
        if shape == "self-notices-file":
            (registry / ".stranded-notices").write_text("not a directory")
        elif shape == "self-notice-dir":
            (registry / ".stranded-notices" / f"worker-{stamp}.json").mkdir(parents=True)
        elif shape == "self-notices-readonly":
            notices_dir = registry / ".stranded-notices"
            notices_dir.mkdir()
            notices_dir.chmod(0o555)
            restore.append(notices_dir)
        elif shape == "coord-inbox-file":
            (lead / "queue").mkdir()
            (lead / "queue/inbox").write_text("not a directory")
        elif shape == "coord-queue-file":
            (lead / "queue").write_text("not a directory")
        elif shape == "coord-inbox-readonly":
            inbox = lead / "queue" / "inbox"
            inbox.mkdir(parents=True)
            inbox.chmod(0o555)
            restore.append(inbox)
        elif shape == "coordinator-surrogate":
            (registry / "coordinator.json").write_text(
                r'{"name":"bad \ud800"}', encoding="utf-8")
        elif shape == "coordinator-deep":
            (registry / "coordinator.json").write_text(
                '{"name":"lead","x":' + deep + "}", encoding="utf-8")
        elif shape == "coordinator-reserved":
            (registry / "coordinator.json").write_text(
                json.dumps({"name": "archive"}))
        elif shape == "coordinator-both-layouts":
            (registry / "lead").mkdir()
            (registry / "lead/agent.json").write_text("{}")
        elif shape == "coordinator-nul":
            (registry / "coordinator.json").write_text(
                json.dumps({"name": "bad\x00name"}))
        archive = registry / "archive"
        archive.mkdir()
        destination = archive / "worker-old"
        manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
        try:
            manager._move_to_archive("worker", destination, archive)
        finally:
            for path in restore:
                path.chmod(0o700)
        # The archive and both filings stand whatever the notice did,
        # and the control proves the self-notice still lands normally.
        assert not (registry / "agents" / "worker").exists(), shape
        assert (destination / "queue/cancelled/a-plain.json").exists(), shape
        assert (destination / "queue/cancelled/z-later.json").exists(), shape
        if shape == "self-ok":
            filed = json.loads(
                (registry / ".stranded-notices" / f"worker-{stamp}.json").read_text())
            assert filed["agent"] == "worker"
            assert [item["id"] for item in filed["items"]] == ["a-plain", "z-later"]

    # The other publication path reads the archived record itself, so
    # a deeply nested one answers nothing there rather than raising
    # RecursionError, and a name no path can hold loses its notice
    # after the sweep has filed the work.
    for shape, record, swept in (
            ("deep", '{"name":"worker","x":' + deep + "}", False),
            ("surrogate", r'{"name":"bad \ud800"}', True),
            ("slash", json.dumps({"name": "a/b"}), True)):
        registry = tmp_path / f"at-{shape}" / "registry"
        lead = registry / "agents" / "lead"
        lead.mkdir(parents=True)
        (lead / "agent.json").write_text("{}")
        (registry / "coordinator.json").write_text(json.dumps({"name": "lead"}))
        destination = registry / "archive" / "worker-old"
        queue = _queue(destination / "queue")
        _put(queue, "inbox", "a-plain", "never typed")
        (destination / "agent.json").write_text(record, encoding="utf-8")
        manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
        manager._raise_archived_at(destination)
        assert (queue / "cancelled/a-plain.json").exists() is swept, shape
        assert (queue / "inbox/a-plain.json").exists() is not swept, shape
