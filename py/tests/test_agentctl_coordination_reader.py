"""The role-effective tree this edition reads, and the kinds it stamps.

The manager, park, and departure commands are the Rust edition's, but
the cap, the children counts, and the list ordering here derive from
the same tree the Rust edition derives, so a nominal manager can't
relieve a span in one edition and hold it in the other. Queue
documents carry `send_kind` from the producer that queued them.

A lane this edition creates records no edge, so it carries the
deliberate-unowned marker and keeps counting; a lane that holds
reports or carries the rest of the coordination is the Rust
edition's to stop and revive, and cases below pin that refusal.
One residual stands on purpose: real work queued here doesn't clear
a finished stamp.
"""
from __future__ import annotations

import json
import os
import time
from pathlib import Path
from typing import cast

import pytest

from agentctl import agent as agent_module
from agentctl.client import HerdrClient
from agentctl.errors import AgentDeliveryError, AgentRefused
from agentctl.sessions import Sessions
from agentctl.subagents import ManagedAgents
from .test_agentctl_direct_reports import _adopt_new, _designate, _edge, _grant, _record, _settings
from .test_agentctl_lifecycle import prepare_revive
from .test_agentctl_sessions import setup as sessions_setup
from .test_herdr_subagents import setup

NOW = 1_700_000_000.0


def _manager(tmp_path: Path) -> ManagedAgents:
    registry = tmp_path / "registry"
    registry.mkdir(mode=0o700, parents=True, exist_ok=True)
    return ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)


def _doc(name: str, **fields: object) -> dict[str, object]:
    return {"schema": 1, "name": name, "token": f"tok-{name}",
            "lifecycle": "running", **fields}


def _parked(review_at: float, **overrides: object) -> dict[str, object]:
    parked: dict[str, object] = {
        "schema": "agentctl-parked/v1", "parked_at": review_at - 3600.0,
        "parked_by": {"kind": "designated-coordinator", "agent": "coord",
                      "token": "tok-coord"},
        "reason": "finished; awaiting retirement", "review_at": review_at,
    }
    parked.update(overrides)
    return parked


def _finished(**overrides: object) -> dict[str, object]:
    stamp: dict[str, object] = {
        "schema": "agentctl-finished/v1", "kind": "done", "since": NOW - 60,
        "verdict": "DONE: the slice landed",
    }
    stamp.update(overrides)
    return stamp


def _unowned(**overrides: object) -> dict[str, object]:
    marker: dict[str, object] = {
        "schema": "agentctl-unowned/v1", "unowned_at": NOW - 60,
        "proof": {"kind": "stop"}, "reason": "manager-stopped",
    }
    marker.update(overrides)
    return marker


def _departure(registry: Path, name: str, token: str, *,
               nonce: str = "a" * 32, **overrides: object) -> Path:
    directory = registry / "departures"
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    document: dict[str, object] = {
        "schema": "agentctl-departure/v1", "nonce": nonce, "agent": name,
        "token": token, "began_at": NOW - 10,
    }
    document.update(overrides)
    path = directory / f"{nonce}.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    os.chmod(path, 0o600)
    return path


def test_only_real_managers_hold_reports(tmp_path: Path) -> None:
    manager = _manager(tmp_path)
    registry = manager.registry

    def edge(parent: str) -> dict[str, object]:
        return _edge(registry, parent)

    documents = {
        # Designation wins over the coordinator's own finished stamp.
        "coord": _doc("coord", finished=_finished()),
        "nominal": _doc("nominal", managed_by=edge("coord")),
        "nominal-leaf": _doc("nominal-leaf", managed_by=edge("nominal")),
        "sub": _doc("sub", managed_by=edge("coord"), **_grant(registry)),
        "sub-leaf": _doc("sub-leaf", managed_by=edge("sub")),
        # A lane under a nominal lane under a real sub rolls up to the sub.
        "mid": _doc("mid", managed_by=edge("sub")),
        "mid-leaf": _doc("mid-leaf", managed_by=edge("mid")),
        "creator": _doc("creator", managed_by=edge("coord")),
        "helper": _doc("helper",
                       managed_by={**edge("creator"), "proof": "harness-ancestry"},
                       created_by={**edge("creator"), "proof": "harness-ancestry"}),
        # Creation credit is edge-scoped: an assigned lane rolls up.
        "assigned": _doc("assigned", managed_by=edge("creator")),
        "done-mgr": _doc("done-mgr", managed_by=edge("coord"),
                         finished=_finished(), **_grant(registry)),
        "done-leaf": _doc("done-leaf", managed_by=edge("done-mgr")),
        "standing-mgr": _doc("standing-mgr", managed_by=edge("coord"),
                             finished=_finished(), standing=True, **_grant(registry)),
        "standing-leaf": _doc("standing-leaf", managed_by=edge("standing-mgr")),
        "declined": _doc("declined", managed_by=edge("coord"), manager_role={
            "schema": "agentctl-manager-role/v1", "state": "declined",
            "changed_at": 1.0,
            "proof": {"kind": "self", "agent": "declined", "token": "tok-declined"}}),
        "declined-leaf": _doc("declined-leaf", managed_by=edge("declined")),
        "parked-mgr": _doc("parked-mgr", parked=_parked(NOW + 3600), **_grant(registry)),
        "parked-leaf": _doc("parked-leaf", managed_by=edge("parked-mgr")),
        "leaving": _doc("leaving", managed_by=edge("coord"), **_grant(registry)),
        "leaving-leaf": _doc("leaving-leaf", managed_by=edge("leaving")),
    }
    _departure(registry, "leaving", "tok-leaving")
    tree = manager._effective_tree(documents, "coord", now=NOW)
    assert tree.parents["nominal-leaf"] == "coord"
    assert tree.notes["nominal-leaf"] == "unclassified"
    assert tree.raw["nominal-leaf"] == "nominal"
    assert tree.parents["sub-leaf"] == "sub" and tree.authority["sub-leaf"] == "grant"
    assert tree.parents["mid-leaf"] == "sub"
    assert tree.parents["helper"] == "creator"
    assert tree.authority["helper"] == "creation"
    assert tree.parents["assigned"] == "coord"
    for leaf in ("done-leaf", "declined-leaf", "parked-leaf", "leaving-leaf"):
        assert tree.parents[leaf] == "coord", leaf
    assert tree.parents["standing-leaf"] == "standing-mgr"
    assert tree.parents["coord"] is None
    assert tree.departing["leaving"] is True
    assert all(tree.counting[name] for name in documents if name != "coord"
               and name != "parked-mgr")


def test_parking_unowning_and_free_lanes_count_differently(tmp_path: Path) -> None:
    manager = _manager(tmp_path)
    registry = manager.registry
    documents = {
        "coord": _doc("coord"),
        "sub": _doc("sub", managed_by=_edge(registry, "coord"), **_grant(registry)),
        # Parking wins over a standing edge; expiry changes only counting.
        "fresh-park": _doc("fresh-park", managed_by=_edge(registry, "sub"),
                           parked=_parked(NOW + 1)),
        "due-park": _doc("due-park", parked=_parked(NOW)),
        "marked": _doc("marked", unowned=_unowned()),
        "free": _doc("free"),
        "stale": _doc("stale", managed_by=_edge(registry, "coord", token="tok-absent")),
    }
    tree = manager._effective_tree(documents, "coord", now=NOW)
    assert tree.parents["fresh-park"] == "coord" and not tree.counting["fresh-park"]
    assert tree.notes["fresh-park"] == "parked"
    assert tree.parents["due-park"] == "coord" and tree.counting["due-park"]
    assert tree.notes["due-park"] == "parked-overdue"
    assert tree.counting["marked"] and tree.notes["marked"] == "unowned"
    assert not tree.counting["free"] and not tree.counting["stale"]
    assert tree.notes["stale"] == "manager-not-here"
    # One snapshot time judges the whole tree: a second earlier, the
    # due park hasn't come due.
    earlier = manager._effective_tree(documents, "coord", now=NOW - 1)
    assert not earlier.counting["due-park"]


def test_long_nominal_chain_and_unauthorized_cycle(tmp_path: Path) -> None:
    manager = _manager(tmp_path)
    registry = manager.registry

    def chain(intermediates: int) -> dict[str, dict[str, object]]:
        documents = {"coord": _doc("coord"),
                     "sub": _doc("sub", managed_by=_edge(registry, "coord"),
                                 **_grant(registry))}
        names = [f"m{index:03d}" for index in range(intermediates)]
        for index, name in enumerate(names):
            parent = names[index + 1] if index + 1 < len(names) else "sub"
            documents[name] = _doc(name, managed_by=_edge(registry, parent))
        documents["leaf"] = _doc("leaf", managed_by=_edge(registry, names[0]))
        return documents

    # A seen set ends the walk, not a depth bound: an 80-edge
    # nominal chain still reaches the granted sub at its end, with
    # the grant as the authority that won the roll-up.
    deep = manager._effective_tree(chain(79), "coord", now=NOW)
    assert deep.parents["leaf"] == "sub" and deep.authority["leaf"] == "grant"
    documents = {
        "coord": _doc("coord"),
        "cycle-a": _doc("cycle-a", managed_by=_edge(registry, "cycle-b")),
        "cycle-b": _doc("cycle-b", managed_by=_edge(registry, "cycle-a")),
    }
    tree = manager._effective_tree(documents, "coord", now=NOW)
    # The repeat finds nobody, so the fallback claims both members
    # for display under the note they already carried.
    assert tree.parents["cycle-a"] == tree.parents["cycle-b"] == "coord"
    assert tree.authority["cycle-a"] is None
    assert tree.notes["cycle-a"] == tree.notes["cycle-b"] == "unclassified"
    assert tree.counting["cycle-a"] and tree.counting["cycle-b"]
    # A cycle the authorized edges themselves form is cut at its
    # first member in name order, under the `cycle` note, and the
    # other member keeps the parent its grant proved.
    documents = {
        "coord": _doc("coord"),
        "granted-a": _doc("granted-a", managed_by=_edge(registry, "granted-b"),
                          **_grant(registry)),
        "granted-b": _doc("granted-b", managed_by=_edge(registry, "granted-a"),
                          **_grant(registry)),
    }
    tree = manager._effective_tree(documents, "coord", now=NOW)
    assert tree.parents["granted-a"] == "coord" and tree.notes["granted-a"] == "cycle"
    assert tree.parents["granted-b"] == "granted-a"
    # No root at all: granted and creation reports still resolve.
    rootless = manager._effective_tree(chain(1), None, now=NOW)
    assert rootless.parents["leaf"] == "sub" and rootless.parents["sub"] is None


@pytest.mark.parametrize("role", [
    {"state": "granted", "charter_attempt": 0},
    {"charter_attempt": 1.5},
    {"charter_attempt": True},
    {"grant_id": "not-a-journal-id"},
    {"grant_id": 7},
    {"brief_sha256": "xyz"},
    {"charter_message_id": ""},
    {"schema": "agentctl-manager-role/v2"},
    {"changed_at": -1.0},
    {"proof": {"kind": "self", "agent": "sub", "token": "tok-sub"}},
    {"proof": {"kind": "manager", "agent": "Bad Name", "token": "x"}},
    {"root": {"name": "coord", "registry": "relative", "token": "tok-coord"}},
    {"unknown_newer_key": {"anything": True}, "state": "pending"},
])
def test_malformed_grants_authorize_nobody(tmp_path: Path, role: dict[str, object]) -> None:
    manager = _manager(tmp_path)
    registry = manager.registry
    granted = _grant(registry)
    cast("dict[str, object]", granted["manager_role"]).update(role)
    documents = {
        "coord": _doc("coord"),
        "sub": _doc("sub", managed_by=_edge(registry, "coord"), **granted),
        "leaf": _doc("leaf", managed_by=_edge(registry, "sub")),
    }
    tree = manager._effective_tree(documents, "coord", now=NOW)
    assert tree.parents["leaf"] == "coord", role


def test_grant_currency_and_field_validators(tmp_path: Path) -> None:
    manager = _manager(tmp_path)
    registry = manager.registry
    base = {
        "coord": _doc("coord"),
        "sub": _doc("sub", managed_by=_edge(registry, "coord"), **_grant(registry)),
        "leaf": _doc("leaf", managed_by=_edge(registry, "sub")),
    }
    # Another registry's grant isn't current here, and neither is one
    # whose root token two records answer to. A newer key alone is fine.
    other = dict(base, sub=_doc("sub", managed_by=_edge(registry, "coord"), **_grant(
        registry, root={"name": "coord", "registry": "/elsewhere",
                        "token": "tok-coord"})))
    assert manager._effective_tree(other, "coord", now=NOW).parents["leaf"] == "coord"
    ambiguous = dict(base, twin=_doc("twin", former_tokens=["tok-coord"]))
    assert manager._effective_tree(ambiguous, "coord", now=NOW).parents["leaf"] == "coord"
    newer = dict(base, sub=_doc("sub", managed_by=_edge(registry, "coord"),
                                **_grant(registry, newer_key=[1, 2])))
    assert manager._effective_tree(newer, "coord", now=NOW).parents["leaf"] == "sub"
    # Malformed parks, stamps, and markers read as absent fields.
    documents = dict(base)
    documents["long-park"] = _doc("long-park", parked=_parked(
        NOW + 8 * 86400, parked_at=NOW))
    documents["loose-reason"] = _doc("loose-reason", parked=_parked(
        NOW + 3600, reason="  untrimmed  "))
    documents["mgr-park"] = _doc("mgr-park", parked=_parked(NOW + 3600, parked_by={
        "kind": "manager", "agent": "sub", "token": "tok-sub"}))
    documents["bad-stamp"] = _doc(
        "bad-stamp", managed_by=_edge(registry, "coord"),
        finished=_finished(verdict="DONE:\ntwo lines"), **_grant(registry))
    documents["bad-stamp-leaf"] = _doc("bad-stamp-leaf",
                                       managed_by=_edge(registry, "bad-stamp"))
    documents["dead-mgr"] = _doc(
        "dead-mgr", managed_by=_edge(registry, "coord"),
        finished=_finished(kind="dead", verdict=None), **_grant(registry))
    documents["dead-leaf"] = _doc("dead-leaf", managed_by=_edge(registry, "dead-mgr"))
    documents["bad-marker"] = _doc("bad-marker", unowned=_unowned(reason="x" * 65))
    tree = manager._effective_tree(documents, "coord", now=NOW)
    for name in ("long-park", "loose-reason", "mgr-park"):
        assert tree.notes[name] == "unmanaged" and not tree.counting[name], name
    assert tree.parents["bad-stamp-leaf"] == "bad-stamp"
    assert tree.parents["dead-leaf"] == "coord"
    assert not tree.counting["bad-marker"]


def test_departures_fail_the_cap_closed_but_not_a_listing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _record(registry, "sub", managed_by=_edge(registry, "coord"), extra=_grant(registry))
    _record(registry, "leaf", managed_by=_edge(registry, "sub"))
    # A marker naming a former token departs nobody; a non-JSON file
    # isn't a marker at all.
    _departure(registry, "sub", "tok-former")
    (registry / "departures" / "notes.txt").write_text("not a marker")
    assert manager._direct_report_assessment().reports["sub"] == ("leaf",)
    # An exact current token does, and the cap counts the roll-up.
    _departure(registry, "sub", "tok-sub", nonce="b" * 32)
    assert manager._direct_report_assessment().reports["coord"] == ("leaf", "sub")
    # A corrupt marker stops the cap even with the cap off, while
    # children counts and ordering stay best-effort.
    (registry / "departures" / ("c" * 32 + ".json")).write_text("{")
    _settings(registry, '{"direct_report_cap": 0}')
    with pytest.raises(AgentDeliveryError, match="malformed departure marker"):
        manager._check_direct_report_cap("new-one")
    assert manager._children_counts()["coord"] == 2
    assert manager._ordered_names(["leaf", "coord", "sub"])[0] == "coord"
    # Adopt's cap warnings stay best-effort, but its record write
    # doesn't: the guarded save every route shares fails closed on
    # a malformed marker, because nobody can say which record the
    # marker pins. Recovery waits for an operator to remove it.
    sessions = Sessions(cast(HerdrClient, fake), registry)
    with pytest.raises(AgentDeliveryError, match="malformed departure marker"):
        _adopt_new(sessions, fake, tmp_path, "recovered")


def test_cap_counts_the_role_effective_span(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _record(registry, "nominal", managed_by=_edge(registry, "coord"))
    for name in ("lane-a", "lane-b", "lane-c"):
        _record(registry, name, managed_by=_edge(registry, "nominal"))
    _record(registry, "marked", extra={"unowned": _unowned()})
    _record(registry, "parked", extra={"parked": _parked(time.time() + 3600)})
    _record(registry, "overdue", extra={"parked": _parked(time.time() - 60)})
    _record(registry, "free")
    assessment = manager._direct_report_assessment()
    assert assessment.reports["coord"] == (
        "lane-a", "lane-b", "lane-c", "marked", "nominal", "overdue")
    assert assessment.reports["nominal"] == ()
    assert "parked" in assessment.tree_children["coord"]


def test_python_start_stamps_the_marker_and_work_clears_no_stamp(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # This edition records no edge, so its start stamps the Rust
    # no-edges marker before the first save: a cap of 1 admits the
    # first lane and refuses the second by name, where a free-floating
    # first lane admitted starts without limit. Real work queued here
    # still leaves a finished stamp standing for the Rust watcher.
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _settings(registry, '{"direct_report_cap": 1}')
    manager.start("first", cwd=str(tmp_path), harness="codex", brief="work")
    path = registry / "agents" / "first" / "agent.json"
    record = json.loads(path.read_text())
    assert "managed_by" not in record and "created_by" not in record
    assert record["unowned"] == {
        "schema": "agentctl-unowned/v1", "unowned_at": record["created_at"],
        "proof": {"kind": "unproved"}, "reason": "no-edges"}
    assert manager._direct_report_assessment().reports["coord"] == ("first",)
    with pytest.raises(AgentRefused, match="would make 2, over direct_report_cap 1") as raised:
        manager.start("second", cwd=str(tmp_path), harness="codex", brief="more")
    assert "park finished reports first" in str(raised.value)
    assert not (registry / "agents" / "second").exists()
    record["finished"] = _finished()
    path.write_text(json.dumps(record))
    os.chmod(path, 0o600)
    manager.send("first", "real work again")
    assert json.loads(path.read_text())["finished"] == _finished()

def _queue_documents(queue: Path) -> list[dict[str, object]]:
    return [json.loads(path.read_text())
            for phase in ("inbox", "inflight", "processed", "failed")
            for path in sorted((queue / phase).glob("*.json"))]


def test_enqueue_stamps_validated_kinds_and_public_wrappers_stay_ordinary(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue = tmp_path / "queue"
    agent_module.enqueue(str(queue), "plain", message_id="plain")
    for kind in agent_module.SEND_KINDS:
        agent_module._enqueue_kind(str(queue), kind, send_kind=kind,
                                   message_id=f"kind-{kind}")
    stamped = {str(doc["id"]): doc["send_kind"] for doc in _queue_documents(queue)}
    assert stamped["plain"] == "ordinary"
    assert all(stamped[f"kind-{kind}"] == kind for kind in agent_module.SEND_KINDS)
    # Cloud is a transport, never a kind, and an unknown kind creates
    # nothing at all.
    for bad in ("cloud", "watcher_notice", "", "from-the-future"):
        with pytest.raises(AgentDeliveryError, match="unknown send_kind"):
            agent_module._enqueue_kind(str(tmp_path / "other"), "x",
                                       send_kind=bad, message_id="bad")
    assert not (tmp_path / "other").exists()
    # A kind smuggled through a public wrapper's options collides
    # with the explicit ordinary one rather than forging a brief.
    manager, _fake = setup(tmp_path / "managed", monkeypatch)
    (tmp_path / "managed").mkdir(exist_ok=True)
    with pytest.raises(TypeError):
        agent_module.send(manager.client, agent_module.Target(pane_id="w1:p1"),
                          str(queue), "x", send_kind="brief")
    with pytest.raises(TypeError):
        manager.send("worker", "x", send_kind="brief")


def test_reservation_covers_the_longest_stamp(tmp_path: Path) -> None:
    text = "bounded prompt with \"escapes\" and \x00 controls"
    limit = agent_module.queue_artifact_reservation_bytes(text, message_id="bounded")
    for kind in agent_module.SEND_KINDS:
        queue = tmp_path / kind
        agent_module._enqueue_kind(str(queue), text, send_kind=kind,
                                   message_id="bounded",
                                   max_artifact_bytes=limit)
        artifact = queue / "inbox" / "bounded.json"
        assert json.loads(artifact.read_text())["send_kind"] == kind
        # The initial write plus every delivery update stays inside
        # the reservation, whichever kind the producer named.
        assert artifact.stat().st_size + agent_module.QUEUE_UPDATE_MAX_BYTES <= limit


def test_brief_goal_and_ordinary_send_stamp_their_kinds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex", brief="the brief")
    manager.goal("worker", "finish the task")
    manager.send("worker", "an ordinary follow-up")
    manager.queue_only("worker", "queued ordinary", message_id="queued-one")
    by_text = {str(doc["text"]): doc["send_kind"]
               for doc in _queue_documents(manager.registry / "agents" / "worker" / "queue")}
    # The teaching rides above the brief, and the combined item
    # keeps the brief's kind.
    briefs = [kind for text, kind in by_text.items() if text.endswith("the brief")]
    assert briefs == ["brief"]
    assert by_text["/goal finish the task"] == "goal"
    assert by_text["an ordinary follow-up"] == "ordinary"
    assert by_text["queued ordinary"] == "ordinary"


def test_restart_notice_stamps_its_kind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    result = manager.restart("worker")
    assert result["action"] == "restarted", result
    notices = [doc for doc in _queue_documents(
        manager.registry / "agents" / "worker" / "queue")
        if str(doc["text"]).startswith("You were restarted in place")]
    assert len(notices) == 1
    assert notices[0]["send_kind"] == "restart-notice"


def _rewrite(registry: Path, name: str, **fields: object) -> dict[str, object]:
    path = registry / "agents" / name / "agent.json"
    record = cast("dict[str, object]", json.loads(path.read_text()))
    record.update(fields)
    path.write_text(json.dumps(record))
    os.chmod(path, 0o600)
    return record


@pytest.mark.parametrize("case", [
    "reports", "remembered-report", "managed_by", "created_by",
    "manager_role", "parked", "finished", "standing", "former_tokens",
    "malformed-marker", "departure", "malformed-departure", "debt",
    "designated",
])
def test_stop_of_a_coordinated_lane_is_the_rust_editions(
    case: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Every shape the Rust departure settles refuses here, before the
    # slot or runtime guards, with the Rust command to repeat and
    # nothing changed. The lane keeps its own valid marker throughout,
    # since the marker alone isn't what refuses it.
    manager, fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    manager.start("lane", cwd=str(tmp_path), harness="codex", brief="work")
    token = str(manager.get("lane").token)
    if case == "reports":
        _record(registry, "leaf", managed_by=_edge(registry, "lane", token=token))
    elif case == "remembered-report":
        _record(registry, "leaf", extra={"parked": _parked(
            time.time() + 3600,
            previous_managed_by=_edge(registry, "lane", token=token))})
    elif case in ("managed_by", "created_by"):
        _record(registry, "coord")
        _rewrite(registry, "lane", **{case: _edge(registry, "coord")})
    elif case == "manager_role":
        _record(registry, "coord")
        _rewrite(registry, "lane", **_grant(registry))
    elif case == "parked":
        _rewrite(registry, "lane", parked=_parked(time.time() + 3600))
    elif case == "finished":
        _rewrite(registry, "lane", finished=_finished())
    elif case == "standing":
        _rewrite(registry, "lane", standing=True)
    elif case == "former_tokens":
        _rewrite(registry, "lane", former_tokens=["tok-earlier"])
    elif case == "malformed-marker":
        _rewrite(registry, "lane", unowned=_unowned(reason="x" * 65))
    elif case == "departure":
        _departure(registry, "lane", token)
    elif case == "malformed-departure":
        directory = registry / "departures"
        directory.mkdir(mode=0o700)
        (directory / ("c" * 32 + ".json")).write_text("{")
    elif case == "debt":
        directory = registry / ".revive-debts"
        directory.mkdir(mode=0o700)
        path = directory / f"{token}.json"
        path.write_text(json.dumps({
            "schema": "agentctl-revive-debt/v1", "name": "lane",
            "journal": "old-token.json", "published_token": token,
            "archive_identity": "old-token", "old_tokens": ["old-token"],
            "owed_at": NOW}))
        os.chmod(path, 0o600)
    else:
        _designate(registry, "lane", token=token)
    before = (registry / "agents" / "lane" / "agent.json").read_bytes()
    with pytest.raises(AgentRefused) as raised:
        manager.stop("lane", keep_slot=False)
    message = str(raised.value)
    assert raised.value.exit_code == 1
    assert "nothing was changed" in message
    assert f"DAGRUN_ENGINE=rust agentctl --registry {registry} stop lane" in message
    assert (registry / "agents" / "lane" / "agent.json").read_bytes() == before
    assert fake.closed == []


def test_turn_runner_stop_of_a_granted_lane_refuses_before_the_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, calls = sessions_setup(tmp_path, monkeypatch)
    _record(sessions.registry, "coord")
    sessions.start_session("lane", cwd=str(tmp_path), mode="headless", brief="work")
    _rewrite(sessions.registry, "lane", **_grant(sessions.registry))
    before = list(calls)
    with pytest.raises(AgentRefused, match="manager_role"):
        sessions.stop("lane")
    assert calls == before
    assert (sessions.registry / "agents" / "lane" / "agent.json").exists()


def test_revive_restart_and_all_leave_a_coordinated_lane_to_rust(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _rewrite(registry, "worker", managed_by=_edge(registry, "coord"),
             finished=_finished())
    # The dry plan blocks rather than promising a revive, `--all`
    # carries that row without touching the lane, and neither creates
    # a journal or launches anything.
    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked"
    assert "DAGRUN_ENGINE=rust" in str(plan["reason"])
    assert "managed_by, finished" in str(plan["reason"])
    every = manager.revive_all()
    rows = {str(row["name"]): row for row in cast("list[dict[str, object]]", every["agents"])}
    assert rows["worker"]["action"] == "blocked" and every["revived"] == 0
    with pytest.raises(AgentRefused, match="revive refused"):
        manager.revive("worker", expected_token=old.token)
    with pytest.raises(AgentRefused, match="restart refused"):
        manager.restart("worker")
    assert not (registry / ".revives").exists()
    assert fake.closed == []


def test_a_journal_doesnt_make_the_tree_this_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A real failed revive leaves its journal; a report recorded
    # afterwards means completing it here would publish a candidate
    # whose span nobody rejudged, so both the plan and the repeat
    # name Rust and launch no second harness.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError, match="revive launch failed"):
        manager.revive("worker")
    fake.fail_start = False
    _record(manager.registry, "leaf",
            managed_by=_edge(manager.registry, "worker", token=old.token))
    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked" and "transaction_phase" in plan
    assert "recorded reports (leaf)" in str(plan["reason"])
    launched = len(fake.launched)
    with pytest.raises(AgentRefused, match="recorded reports"):
        manager.revive("worker", expected_token=old.token)
    assert len(fake.launched) == launched


def test_the_marker_alone_revives_and_stops_here(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The lane this edition created stays its own to retire: the
    # candidate copies the marker, so the revived lane keeps counting
    # at the coordinator, and archiving it then spends no span.
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    _record(manager.registry, "coord")
    _designate(manager.registry, "coord")
    assert manager._direct_report_assessment().reports["coord"] == ("worker",)
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True
    record = json.loads((manager.registry / "agents" / "worker" / "agent.json").read_text())
    assert record["unowned"]["reason"] == "no-edges"
    assert manager._direct_report_assessment().reports["coord"] == ("worker",)
    stopped = manager.stop("worker")
    assert Path(str(stopped["archive"])).exists()


def test_marker_proof_and_park_first_guidance_corners(tmp_path: Path) -> None:
    manager = _manager(tmp_path)
    from agentctl.subagents import AgentRecord
    record = AgentRecord("lane", "tok-lane", "codex", str(tmp_path), 12.0)
    manager._agent_token_for_links = lambda links: ("coord", "tok-coord")  # type: ignore[method-assign]
    manager._stamp_unowned_start(record)
    assert record._unknown["unowned"] == {
        "schema": "agentctl-unowned/v1", "unowned_at": 12.0,
        "proof": {"kind": "agent", "agent": "coord", "token": "tok-coord"},
        "reason": "no-edges"}
    # No counted report can move yet, and a span far past the cap
    # needs several moves or parks; parking leads both. The lanes
    # are real records, since guidance built from names alone
    # can't prove any of them movable.
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    assessment = manager._direct_report_assessment()
    empty = manager._direct_report_split_guidance(assessment, "coord", ())
    assert empty.startswith("park finished reports first ('agentctl --registry ")
    assert "park NAME --reason" in empty and "stop " not in empty
    assert "no counted report can move yet" in empty
    many = tuple(f"lane-{index:02d}" for index in range(17))
    for name in many:
        _record(registry, name, managed_by=_edge(registry, "coord"))
    assessment = manager._direct_report_assessment()
    far = manager._direct_report_split_guidance(assessment, "coord", many)
    assert far.startswith("park finished reports first")
    assert "far past the cap, so several moves or parks will be needed" in far


@pytest.mark.parametrize("state,proof", [
    ("declined", {"kind": "self", "agent": "coord", "token": "tok-coord"}),
    ("revoked", {"kind": "owner-console", "user": "owner"}),
])
def test_a_declined_or_revoked_root_still_holds_its_span(
    tmp_path: Path, state: str, proof: dict[str, object],
) -> None:
    # Designation wins over the role as it wins over a stamp. The
    # root's own edge to a granted manager is what makes this a
    # real test: without the exemption the leaf's walk passes the
    # root by and lands on that manager, exactly as Rust once did.
    manager = _manager(tmp_path)
    registry = manager.registry
    documents = {
        "coord": _doc("coord", managed_by=_edge(registry, "sub"),
                      manager_role={"schema": "agentctl-manager-role/v1",
                                    "state": state, "changed_at": 1.0,
                                    "proof": proof}),
        "sub": _doc("sub", managed_by=_edge(registry, "coord"), **_grant(registry)),
        "leaf": _doc("leaf", managed_by=_edge(registry, "coord")),
        # A declined lane that isn't the root still holds nothing.
        "declined": _doc("declined", managed_by=_edge(registry, "coord"),
                         manager_role={
                             "schema": "agentctl-manager-role/v1",
                             "state": "declined", "changed_at": 1.0,
                             "proof": {"kind": "self", "agent": "declined",
                                       "token": "tok-declined"}}),
        "declined-leaf": _doc("declined-leaf", managed_by=_edge(registry, "declined")),
    }
    tree = manager._effective_tree(documents, "coord", now=NOW)
    assert tree.parents["leaf"] == "coord" and tree.authority["leaf"] == "coordinator"
    assert tree.notes["leaf"] == "managed" and tree.parents["coord"] is None
    assert tree.parents["declined-leaf"] == "coord"
    assert tree.notes["declined-leaf"] == "unclassified"


def test_guidance_reads_the_nodes_it_names(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    names = [f"report-{chr(ord('a') + index)}" for index in range(8)]
    for name in names:
        extra: dict[str, object] | None = (
            {"finished": _finished()} if name in ("report-c", "report-d")
            else None)
        _record(registry, name, managed_by=_edge(registry, "coord"), extra=extra)
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    # The finished lanes are named in the park command itself, with
    # a stop command for one of them, and the split subset comes
    # from the lanes that can still move.
    assert ("park finished reports first (report-c, report-d) with "
            f"'agentctl --registry {registry} park report-c report-d "
            "--reason 'finished; awaiting retirement' --review-in 2' or "
            f"retire them ('agentctl --registry {registry} stop report-c')") in message
    assert "--takes-reports report-a,report-b" in message
    # A root full of overdue parks gets the re-park that relieves
    # it, never a subset both writers would refuse by name.
    for name in names:
        _record(registry, name,
                extra={"parked": _parked(time.time() - 60)})
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    assert (f"park the overdue parked lanes again ({', '.join(names)}) with "
            f"'agentctl --registry {registry} park {' '.join(names)} ") in message
    assert "no counted report can move yet" in message
    assert "--takes-reports" not in message and "delegate --to" not in message
    # Journalled reports carry the conditional remedy every
    # journal refusal carries, worded for the list and naming the
    # journal's own lane, because guidance hands over no sources.
    # Guidance can't say whether either journal is a superseded
    # copy, so saying only that completion rejudges the carried
    # record would leave the operator waiting for a completion
    # such a copy never has. Two lanes, because the singular
    # wording can't prove the sentence survives a list of names.
    for name in names:
        _record(registry, name, managed_by=_edge(registry, "coord"))
    restarts = registry / ".restarts"
    restarts.mkdir(mode=0o700, exist_ok=True)
    os.chmod(restarts, 0o700)
    planted = []
    for name in ("report-a", "report-b"):
        path = restarts / f"tok-{name}.json"
        path.write_text(json.dumps({
            "schema": "agentctl-restart/v1", "name": name,
            "token": f"tok-{name}", "session": "session-1",
            "started_at": 1.0, "phase": "exited",
            "harness_switch": {"from_harness": "claude",
                               "harness": "muse", "arguments": [],
                               "brief": None, "old_record": {}},
            "replace": {"new_name": f"{name}-next", "profile": None,
                        "cwd": None, "model": None, "purpose": "the span",
                        "managed_by": None, "takes_reports": False},
        }), encoding="utf-8")
        os.chmod(path, 0o600)
        planted.append(path)
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    assert ("report-a, report-b carry a pending revive, rename, or "
            "restart journal and can't move or park until completion "
            "rejudges the carried record; for each such journal, if "
            "it's a superseded switch or replace copy no operation "
            "can finish, a Rust revive, restart, or switch rerun of "
            "its own lane retires it into `.restarts/custody/retired/` "
            "and reports it, and if it's an exited restart journal whose lane no longer stands, the Rust edition's `agentctl doctor` names it and `doctor --repair-orphan-restart-journals` retires it on the same terms; this edition won't retire it") in message
    for path in planted:
        path.unlink()
    # An unreadable journal pins every name guidance might print,
    # since nobody can say which record it pins.
    for name in names:
        _record(registry, name, managed_by=_edge(registry, "coord"))
    renames = registry / ".renames"
    renames.mkdir(mode=0o700, exist_ok=True)
    (renames / ("a" * 32 + ".json")).write_text("{")
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    assert "carry a pending revive, rename, or restart journal" in message
    assert "no counted report can move yet" in message
    assert "--takes-reports" not in message


def test_guidance_parks_in_the_callers_voice_only_when_it_may(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import sender_header as sh

    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    manager.start("worker", cwd=str(tmp_path), harness="claude", brief="work")
    identity = manager.get("worker").harness_identity
    assert identity is not None
    _record(registry, "coord")
    _designate(registry, "coord")
    for index in range(7):
        name = f"report-{chr(ord('a') + index)}"
        _record(registry, name, managed_by=_edge(registry, "coord"),
                extra={"finished": _finished()} if name == "report-c" else None)
    # Nobody proved a lane is reading, so the direct voice stands.
    monkeypatch.setattr(sh, "ancestry", list)
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    assert "park finished reports first (report-c)" in str(raised.value)
    assert "have the coordinator" not in str(raised.value)
    # The same span read by a proved plain worker attributes the
    # command to who can run it, whoever holds the span.
    monkeypatch.setattr(sh, "boot_id", lambda: identity.boot_id)
    monkeypatch.setattr(sh, "ancestry", lambda: [
        (1000, 1000), (identity.pid, identity.starttime_ticks)])
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    assert ("have the coordinator or the owner park finished reports "
            "first (report-c)") in message
    assert f"park report-c --reason" in message


def test_an_unreadable_departures_directory_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    # Absent is still no departures, in the cap and everywhere else.
    assert manager._read_departures().malformed == ()
    assert manager._direct_report_assessment().reports["coord"] == ()
    # A file where the directory belongs can't be scanned, and
    # neither can a directory nobody may open. Both are the
    # malformed finding Rust returns, never an empty registry.
    departures = registry / "departures"
    departures.write_text("not a directory")
    assert manager._read_departures().malformed == (str(departures),)
    _settings(registry, '{"direct_report_cap": 0}')
    with pytest.raises(AgentDeliveryError, match="malformed departure marker"):
        manager._check_direct_report_cap("new-one")
    # Children counts stay best-effort, as they do beside a
    # malformed marker.
    assert manager._children_counts()["coord"] == 0
    # A stop refuses for the same reason, before it touches a pane.
    departures.unlink()
    manager.start("lane", cwd=str(tmp_path), harness="codex", brief="work")
    departures.write_text("not a directory")
    before = (registry / "agents" / "lane" / "agent.json").read_bytes()
    with pytest.raises(AgentRefused, match="malformed departure marker"):
        manager.stop("lane", keep_slot=False)
    assert (registry / "agents" / "lane" / "agent.json").read_bytes() == before
    assert fake.closed == []
    departures.unlink()
    if os.geteuid() != 0:
        departures.mkdir(mode=0o700)
        os.chmod(departures, 0)
        try:
            assert manager._read_departures().malformed == (str(departures),)
        finally:
            os.chmod(departures, 0o700)


def test_an_unreadable_revive_debt_probe_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    manager.start("lane", cwd=str(tmp_path), harness="codex", brief="work")
    # Absent is still no debts.
    assert manager._revive_debt_reason({"tok-lane"}) is None
    debts = registry / ".revive-debts"
    debts.write_text("not a directory")
    before = (registry / "agents" / "lane" / "agent.json").read_bytes()
    with pytest.raises(AgentRefused, match="revive debts can't be judged"):
        manager.stop("lane", keep_slot=False)
    assert (registry / "agents" / "lane" / "agent.json").read_bytes() == before
    assert fake.closed == []
    # A malformed entry beside no debt at all refuses too, and so
    # does a directory nobody may open.
    debts.unlink()
    debts.mkdir(mode=0o700)
    entry = debts / "some-token.json"
    entry.write_text("{")
    os.chmod(entry, 0o600)
    assert "can't be judged" in str(manager._revive_debt_reason({"tok-lane"}))
    entry.write_text(json.dumps({"published_token": "some-token"}))
    assert "malformed revive debt" in str(manager._revive_debt_reason({"tok-lane"}))
    entry.unlink()
    if os.geteuid() != 0:
        os.chmod(debts, 0)
        try:
            assert "can't be judged" in str(
                manager._revive_debt_reason({"tok-lane"}))
        finally:
            os.chmod(debts, 0o700)


def test_departures_is_a_reserved_registry_name(tmp_path: Path) -> None:
    from agentctl import registry_layout, sender_header

    assert not registry_layout.is_agent_name("departures")
    (tmp_path / "departures").mkdir()
    with pytest.raises(AgentDeliveryError, match="reserved"):
        registry_layout.locate(tmp_path, "departures")
    assert registry_layout.names(tmp_path) == []
    # The sender header's copy is the same list, so an environment
    # name the registry reserves answers for nobody there either.
    assert sender_header._RESERVED == registry_layout.RESERVED_NAMES
    sender = sender_header.resolve(
        registered=None, environment="departures", harness=None,
        interactive=False, host="host-a")
    assert sender == sender_header.Sender("unknown@host-a", False)


def test_a_parked_root_gets_no_grant_guidance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord", extra={"parked": _parked(time.time() + 86400)})
    _designate(registry, "coord")
    for index in range(8):
        name = f"report-{chr(ord('a') + index)}"
        _record(registry, name, managed_by=_edge(registry, "coord"))
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    message = str(raised.value)
    assert "can't take a grant while it's parked" in message
    assert "manager grant coord" not in message
    assert "--managed-by coord" not in message
