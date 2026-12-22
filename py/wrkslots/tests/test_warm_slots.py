"""The warm-slot timer's first slice (#3343 warm-slot-timer).

Every slot here is real and disposable, the way the output gate tests
build theirs: the lifecycle fixture creates it against a fixture Git
remote, the honest store plugin from ``test_outputs`` collects its
declared report, and a real write-handoff/read-handoff queues it, so
the retirement derivation these tests judge is the production one.
Nothing reaches a real store, a live registry, or a real slot, and
the file spends exactly one real removal, because a removal runs the
host census and the deadline's whole claim is that ordinary remove
does that work unchanged.
"""

from __future__ import annotations

import datetime as dt
import hashlib
import json
import os
import stat
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

import pytest

from wrkslots import cli, warm
from wrkslots.tests.test_lifecycle import (
    active_slots,
    checkout,
    command,
    create,
    finish,
    git,
    make_project,
    mark_owner_dead,
    raw_command,
    raw_command_with_census_authority_stub,
    set_liveness,
    update_configuration,
)
from wrkslots.tests.test_outputs import _PLUGIN

#: The host-census backstop the gate tests use (#2299): a hang limit
#: for real removals, not a budget, because the census cost follows
#: the host's process count rather than the test.
_HOST_CENSUS_BACKSTOP = pytest.mark.timeout(1800)

_BASE = dt.datetime(2026, 12, 20, tzinfo=dt.timezone.utc)


def _at(**offset: int) -> str:
    return warm.format_timestamp(_BASE + dt.timedelta(**offset))


@dataclass
class _Fixture:
    project: Path
    base: Path
    store: Path
    plugin: Path

    def tree(self, slot: str = "slot01") -> Path:
        return checkout(self.project, slot=slot)

    def add_slot(self, slot: str, agent: str) -> None:
        made = create(
            self.project, slot=slot, agent=agent, branch=f"codex/{slot}"
        )
        assert made.returncode == 0, made.stdout + made.stderr

    def collect_report(self, slot: str = "slot01") -> Path:
        tree = self.tree(slot)
        report = tree / "out" / "report.json"
        report.parent.mkdir(parents=True, exist_ok=True)
        report.write_text('{"ok": true}\n', encoding="utf-8")
        declared = command(
            self.project,
            "outputs",
            "declare",
            slot,
            "--output",
            "product=out/report.json",
        )
        assert declared.returncode == 0, declared.stdout + declared.stderr
        collected = command(
            self.project,
            "outputs",
            "collect",
            slot,
            "--store-plugin",
            str(self.plugin),
            "--store-plugin-arg",
            str(self.store),
            "--store-plugin-arg",
            "normal",
        )
        assert collected.returncode == 0, collected.stdout + collected.stderr
        return report

    def hand_off(self, slot: str = "slot01", agent: str = "codex-1") -> None:
        """A real handoff write, finish, and coordinator read.

        This follows ``test_retire_pending_uses_remove_and_cleans_sidecar``
        because a hand-written read event can't prove the queue derives
        this slot the way production does.
        """

        source = self.base / f"handoff-{slot}.md"
        source.write_text(f"{slot} is done\n", encoding="utf-8")
        written = raw_command(
            self.project,
            "write-handoff",
            slot,
            "--agent",
            agent,
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            "--from-file",
            str(source),
        )
        assert written.returncode == 0, written.stdout + written.stderr
        finished = finish(self.project, slot, agent)
        assert finished.returncode == 0, finished.stdout + finished.stderr
        read = raw_command(
            self.project,
            "read-handoff",
            slot,
            "--coordinator-pid",
            str(os.getpid()),
        )
        assert read.returncode == 0, read.stdout + read.stderr

    def ready(self, slot: str = "slot01", agent: str = "codex-1") -> Path:
        report = self.collect_report(slot)
        self.hand_off(slot, agent)
        return report

    def request(
        self,
        slot: str = "slot01",
        *,
        now: str,
        duration: int = 3600,
        reason: str = "likely follow-up lane",
        generation: int = 1,
        authorized: bool = True,
    ) -> subprocess.CompletedProcess[str]:
        args = [
            "warm",
            "request",
            slot,
            "--duration-seconds",
            str(duration),
            "--reason",
            reason,
            "--expected-generation",
            str(generation),
            "--now",
            now,
        ]
        if authorized:
            args += [
                "--coordinator-authorized",
                "--coordinator-pid",
                str(os.getpid()),
            ]
        return command(self.project, *args)

    def requested(
        self,
        slot: str = "slot01",
        *,
        now: str,
        duration: int = 3600,
        reason: str = "likely follow-up lane",
        generation: int = 1,
    ) -> dict[str, object]:
        result = self.request(
            slot,
            now=now,
            duration=duration,
            reason=reason,
            generation=generation,
        )
        assert result.returncode == 0, result.stdout + result.stderr
        document = json.loads(result.stdout)
        assert isinstance(document, dict)
        return document

    def record_path(self, slot: str = "slot01", generation: int = 1) -> Path:
        config = cli._load_config(str(self.project), "testhost")
        return warm.slot_warm(config.control, "testhost", slot, generation).path

    def queue(self) -> list[dict[str, object]]:
        result = command(self.project, "retirement-queue", "--format", "json")
        assert result.returncode == 0, result.stdout + result.stderr
        pending = json.loads(result.stdout)["pending"]
        assert isinstance(pending, list)
        return pending

    def report(self, now: str) -> dict[str, object]:
        result = command(
            self.project, "warm", "report", "--now", now, "--json"
        )
        assert result.returncode == 0, result.stdout + result.stderr
        document = json.loads(result.stdout)
        assert isinstance(document, dict)
        return document

    def dead(self, *slots: str) -> None:
        for slot in slots:
            mark_owner_dead(self.project, slot=slot)
        set_liveness(self.project, "dead")


def _fixture(tmp_path: Path) -> _Fixture:
    project, repository, _remote = make_project(tmp_path)
    (repository / ".gitignore").write_text("out/\n", encoding="utf-8")
    git(repository, "add", ".gitignore")
    git(repository, "commit", "-q", "-m", "ignore outputs")
    git(repository, "push", "-q", "origin", "main")
    update_configuration(
        project, build_cache_root=str(tmp_path / "build-image")
    )
    made = create(project)
    assert made.returncode == 0, made.stdout + made.stderr
    plugin = tmp_path / "store-plugin"
    plugin.write_text(f"#!{sys.executable}\n" + _PLUGIN, encoding="utf-8")
    plugin.chmod(plugin.stat().st_mode | stat.S_IXUSR)
    return _Fixture(
        project=project,
        base=tmp_path,
        store=tmp_path / "store",
        plugin=plugin,
    )


def _entries(document: dict[str, object], key: str) -> list[dict[str, object]]:
    value = document[key]
    assert isinstance(value, list)
    assert all(isinstance(item, dict) for item in value)
    return value


@_HOST_CENSUS_BACKSTOP
def test_warm_deadline_blocks_the_sweep_until_it_passes(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    fixture.add_slot("slot02", "codex-2")
    fixture.ready("slot01", "codex-1")
    fixture.ready("slot02", "codex-2")

    # The coordinator asks while both lanes still count as live, which
    # is when the handoff was just read; dead owners aren't required.
    # slot01's deadline is ahead of the real clock the sweep uses, and
    # slot02 asked far enough in the past that its hour already ran.
    real_now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
    kept = fixture.requested(
        "slot01", now=warm.format_timestamp(real_now), duration=3600
    )
    expired_at = warm.format_timestamp(real_now + dt.timedelta(hours=1))
    assert kept["schema"] == "wrkslots/warm-slot/v1"
    assert kept["expires_at"] == expired_at
    assert kept["last_used_at"] == kept["requested_at"]
    assert kept["renewals"] == [] and kept["renewal"] is False
    assert kept["handoff_sha256"] == hashlib.sha256(b"slot01 is done\n").hexdigest()
    assert isinstance(kept["handoff_read_sequence"], int)
    assert [item["name"] for item in _entries(kept, "checkouts")] == ["product"]
    assert fixture.record_path("slot01").is_file()
    # No registry mutation and no event kind: the sidecar is the record.
    assert all(
        isinstance(row, dict) and "warm" not in row
        for row in active_slots(fixture.project)
    )
    config = cli._load_config(str(fixture.project), "testhost")
    assert not any(
        "warm" in str(event["kind"]) for event in cli._load_events(config)
    )
    fixture.requested(
        "slot02",
        now=warm.format_timestamp(real_now - dt.timedelta(hours=2)),
        duration=3600,
        reason="follow-up already decided against",
    )
    fixture.dead("slot01", "slot02")

    pending = {str(item["slot"]): item for item in fixture.queue()}
    assert pending["slot01"]["blocked_reason"] == (
        f"slot is warm until {expired_at}: likely follow-up lane"
    )
    assert pending["slot02"]["blocked_reason"] is None

    # TTL isn't this timer: a slot at the teardown rung inside its
    # warm deadline refuses by name, before any rescue side effect.
    refused = command(
        fixture.project,
        "ttl-teardown",
        "slot01",
        "--expected-generation",
        "1",
        "--warn-after-seconds",
        "0",
        "--alarm-after-seconds",
        "0",
        "--stop-after-seconds",
        "0",
        "--teardown-after-seconds",
        "0",
    )
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        f"ttl-teardown refused for slot slot01: slot is warm until "
        f"{expired_at}: likely follow-up lane" in refused.stderr
    )
    assert "no checkout was rescued or removed" in refused.stderr
    assert not list((fixture.project / "worktrees").rglob("*.bundle"))

    # A held expired slot reads expired-blocked, then the hold lifts.
    held = command(fixture.project, "hold", "slot02", "--reason", "inspect first")
    assert held.returncode == 0, held.stdout + held.stderr
    document = fixture.report(warm.format_timestamp(real_now))
    rows = {str(item["slot"]): item for item in _entries(document, "slots")}
    assert rows["slot02"]["classification"] == "expired-blocked"
    assert rows["slot02"]["reasons"] == ["slot is held: inspect first"]
    assert rows["slot01"]["classification"] == "warm"
    unheld = command(fixture.project, "unhold", "slot02")
    assert unheld.returncode == 0, unheld.stdout + unheld.stderr

    # The finisher derives from the same candidates, so its dry run
    # skips the warm slot with its deadline and plans the expired one.
    planned = command(fixture.project, "finisher", "--format", "json")
    assert planned.returncode == 0, planned.stdout + planned.stderr
    plan = json.loads(planned.stdout)
    assert [item["slot"] for item in plan["would_retire"]] == ["slot02"]
    skipped = {item["slot"]: item["reason"] for item in plan["skipped"]}
    assert skipped["slot01"] == (
        f"slot is warm until {expired_at}: likely follow-up lane"
    )

    # The one real removal in this file: the expired slot retires
    # through ordinary remove while the warm one isn't attempted.
    swept = command(
        fixture.project,
        "retire-pending",
        "--limit",
        "2",
        "--coordinator-pid",
        str(os.getpid()),
        "--format",
        "json",
    )
    assert swept.returncode == 0, swept.stdout + swept.stderr
    payload = json.loads(swept.stdout)
    assert [item["slot"] for item in payload["removed"]] == ["slot02"]
    assert payload["removed"][0]["reason"] == "ordinary remove completed"
    retained = {item["slot"]: item["reason"] for item in payload["retained"]}
    assert retained == {
        "slot01": f"slot is warm until {expired_at}: likely follow-up lane"
    }
    assert fixture.tree("slot01").is_dir()
    assert not fixture.tree("slot02").exists()

    # A record nobody can parse never exposes the slot it names.
    fixture.record_path("slot01").write_text("{not json", encoding="utf-8")
    pending = {str(item["slot"]): item for item in fixture.queue()}
    assert pending["slot01"]["blocked_reason"] == (
        "slot has an unreadable warm record: the warm record isn't valid JSON"
    )


def test_warm_eligibility_refuses_by_name(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)

    # Keeping a slot is coordinator-owned before anything else is judged.
    refused = fixture.request("slot01", now=_at(), authorized=False)
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "keeping a slot warm is coordinator-owned" in refused.stderr

    # No finish handoff: the commits aren't accounted for, so there's
    # no cache entry to keep however clean the checkout looks.
    refused = fixture.request("slot01", now=_at())
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "slot slot01 has no finish handoff, so it isn't a cache entry"
        in refused.stderr
    )
    assert not fixture.record_path("slot01").exists()

    # A finished, read, but undeclared slot keeps the existing removal
    # rules and still isn't a cache entry. That difference is the point.
    fixture.add_slot("slot02", "codex-2")
    fixture.hand_off("slot02", "codex-2")
    refused = fixture.request("slot02", now=_at())
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "slot slot02 hasn't declared its outputs, so it isn't a cache "
        "entry; an undeclared slot keeps the existing removal rules, but "
        "warmth is stricter on purpose" in refused.stderr
    )
    assert not fixture.record_path("slot02").exists()

    # Validate slots are out by name, not by an accident of later checks.
    made = create(
        fixture.project,
        slot="val01",
        agent="codex-v",
        slot_type="validate",
        branch=None,
    )
    assert made.returncode == 0, made.stdout + made.stderr
    refused = fixture.request("val01", now=_at())
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert (
        "slot val01 has type validate, and warm slots cover agent slots only"
        in refused.stderr
    )

    # The duration has no default and a week is the ceiling, and the
    # reason is one non-empty line. Both refuse before eligibility.
    refused = fixture.request(
        "slot02", now=_at(), duration=warm.MAX_DURATION_SECONDS + 1
    )
    assert refused.returncode == 3
    assert "a warm duration runs between 1 and 604800 seconds" in refused.stderr
    refused = fixture.request("slot02", now=_at(), reason="two\nlines")
    assert refused.returncode == 3
    assert "a warm reason is one non-empty line" in refused.stderr


    # The human report says the same limits out loud with no records.
    listed = command(fixture.project, "warm", "report", "--now", _at())
    assert listed.returncode == 0, listed.stdout + listed.stderr
    assert "0 record(s), 0 initial request(s), 0 renewal(s)" in listed.stdout
    assert "nothing evicts a warm slot under disk pressure yet" in listed.stdout
    assert "direct remove stays ungated" in listed.stdout


@_HOST_CENSUS_BACKSTOP
def test_warm_report_renewal_and_classifications(tmp_path: Path) -> None:
    fixture = _fixture(tmp_path)
    slots = [
        ("slot01", "codex-1"),
        ("slot02", "codex-2"),
        ("slot03", "codex-3"),
        ("slot04", "codex-4"),
    ]
    for slot, agent in slots[1:]:
        fixture.add_slot(slot, agent)
    reports = {slot: fixture.ready(slot, agent) for slot, agent in slots}

    first = fixture.requested("slot01", now=_at(), duration=3600)
    renewed = fixture.requested(
        "slot01",
        now=_at(days=1),
        duration=2 * 86_400,
        reason="the follow-up is scheduled",
    )
    # Renewal is another explicit request: the history grows and the
    # deadline moves, while the first request and the seeded use stay.
    assert renewed["renewal"] is True
    assert renewed["requested_at"] == first["requested_at"] == _at()
    assert renewed["last_used_at"] == _at()
    assert renewed["expires_at"] == _at(days=3)
    assert renewed["reason"] == "the follow-up is scheduled"
    assert _entries(renewed, "renewals") == [
        {
            "requested_at": _at(days=1),
            "expires_at": _at(days=3),
            "duration_seconds": 2 * 86_400,
            "reason": "the follow-up is scheduled",
        }
    ]
    fixture.requested("slot02", now=_at(hours=12), duration=3600)
    fixture.requested("slot03", now=_at(hours=6), duration=3600)
    fixture.requested("slot04", now=_at(hours=1), duration=3600)
    fixture.dead(*(slot for slot, _agent in slots))

    # Recycle really moves slot04 to a new generation. Its census
    # runs through the recycle tests' stub, because this test is
    # about the orphaned record rather than the host's process count.
    recycled = raw_command_with_census_authority_stub(
        fixture.project,
        "recycle",
        "slot04",
        "--agent",
        "codex-4",
        "--to-agent",
        "muse-2",
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        "1",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        env={"GATE_ADMISSION_DIR": str(tmp_path / "gate-admission")},
    )
    assert recycled.returncode == 0, recycled.stdout + recycled.stderr

    # Somebody wrote into slot03 after asking, so it isn't warmth now.
    reports["slot03"].write_text('{"changed": true}\n', encoding="utf-8")

    document = fixture.report(_at(days=2))
    rows = _entries(document, "slots")
    # Expired first, least-recently-used inside the group, then warm,
    # and the stale record last because it isn't a candidate.
    assert [(item["slot"], item["classification"]) for item in rows] == [
        ("slot03", "invalidated"),
        ("slot02", "expired-ready"),
        ("slot01", "warm"),
        ("slot04", "stale"),
    ]
    by_slot = {str(item["slot"]): item for item in rows}
    invalidated = by_slot["slot03"]["reasons"]
    assert isinstance(invalidated, list)
    assert any(
        str(reason).startswith("outputs-changed-since-collection:")
        for reason in invalidated
    )
    assert by_slot["slot02"]["blockers"] == []
    assert by_slot["slot01"]["renewals_count"] == 1
    stale = by_slot["slot04"]["reasons"]
    assert isinstance(stale, list) and len(stale) == 1
    assert "moved to generation 2" in str(stale[0])
    assert "recycle orphaned" in str(stale[0])

    counts = document["counts"]
    assert isinstance(counts, dict)
    assert counts["records"] == 4
    assert counts["initial_requests"] == 4
    assert counts["renewals"] == 1
    disk = document["disk"]
    assert isinstance(disk, dict)
    assert isinstance(disk["free_bytes"], int) and disk["free_bytes"] > 0
    assert disk["state"] in {
        "unconfigured",
        "healthy",
        "advisory",
        "provisioning-blocked",
        "emergency",
    }
    # These fixture slots have no image record, so the honest answer
    # is None rather than a confident zero or a tree walk.
    assert by_slot["slot01"]["allocated_image_bytes"] is None
    raw_notes = document["notes"]
    assert isinstance(raw_notes, list)
    notes = " ".join(str(note) for note in raw_notes)
    assert "nothing evicts a warm slot under disk pressure yet" in notes
    assert "nothing matches a warm slot to a new lane yet" in notes
    assert "nothing deletes a warm slot unattended" in notes
    assert "direct remove stays ungated" in notes
    assert "requests and renewals are countable now" in notes
    assert "no default duration worth guessing" in notes

    # A read never renews: the record on disk is byte for byte the
    # one the renewal wrote, however often the report ran.
    stored = json.loads(fixture.record_path("slot01").read_text(encoding="utf-8"))
    assert stored["expires_at"] == _at(days=3)
    assert len(stored["renewals"]) == 1


def _valid_record() -> warm.WarmRecord:
    term = warm.make_term(_BASE, 3600, "likely follow-up lane")
    return warm.WarmRecord(
        machine="testhost",
        slot="slot01",
        generation=1,
        agent="codex-1",
        requested_at=term.requested_at,
        expires_at=term.expires_at,
        duration_seconds=term.duration_seconds,
        reason=term.reason,
        last_used_at=term.requested_at,
        renewals=(),
        declaration_sha256="a" * 64,
        handoff_sha256="b" * 64,
        handoff_read_sequence=7,
        checkouts=(
            warm.WarmCheckout(
                name="product",
                head="c" * 40,
                landed_ref="refs/remotes/origin/main",
                start_point="d" * 40,
            ),
        ),
    )


def test_warm_record_reader_is_strict(tmp_path: Path) -> None:
    location = warm.slot_warm(tmp_path, "testhost", "slot01", 1)
    assert warm.load(location) is None
    record = _valid_record()
    warm.write(location, record)
    assert warm.load(location, expected_agent="codex-1") == record
    assert warm.blocked_reason(record) == (
        f"slot is warm until {_at(hours=1)}: likely follow-up lane"
    )
    # The deadline itself expires, so both clocks agree at the edge.
    assert not record.expired(_BASE + dt.timedelta(minutes=59, seconds=59))
    assert record.expired(_BASE + dt.timedelta(hours=1))
    assert warm.discover(tmp_path, "testhost") == (location,)

    valid = record.to_obj()

    def refused(change: dict[str, object], *, drop: str | None = None) -> str:
        document = dict(valid)
        document.update(change)
        if drop is not None:
            del document[drop]
        location.path.write_text(json.dumps(document), encoding="utf-8")
        with pytest.raises(warm.WarmError) as caught:
            warm.load(location, expected_agent="codex-1")
        return str(caught.value)

    assert "names slot 'slot02', not 'slot01'" in refused({"slot": "slot02"})
    assert "names agent 'codex-2', not 'codex-1'" in refused({"agent": "codex-2"})
    assert "names generation 2, not 1" in refused({"generation": 2})
    assert "exactly the wrkslots/warm-slot/v1 fields" in refused({"extra": 1})
    assert "exactly the wrkslots/warm-slot/v1 fields" in refused({}, drop="reason")
    assert "deadline isn't its request plus its duration" in refused(
        {"expires_at": _at(hours=2)}
    )
    assert "isn't seeded at its first request" in refused(
        {"last_used_at": _at(minutes=5)}
    )
    assert "isn't a UTC timestamp in the writer's spelling" in refused(
        {"requested_at": "2026-12-20T00:00:00Z"}
    )
    assert "a warm duration runs between" in refused({"duration_seconds": True})
    assert "names no declaration and handoff digests" in refused(
        {"declaration_sha256": "xyz"}
    )
    assert "deadline isn't the one its last renewal set" in refused(
        {
            "renewals": [
                {
                    "requested_at": _at(hours=1),
                    "expires_at": _at(hours=2),
                    "duration_seconds": 3600,
                    "reason": "again",
                }
            ]
        }
    )
    location.path.write_text("{not json", encoding="utf-8")
    with pytest.raises(warm.WarmError, match="isn't valid JSON"):
        warm.load(location)
