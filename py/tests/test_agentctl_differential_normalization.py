"""dead_native_recovery digests compare by shape across edition roots (#3000).

Each edition's status hashes its own record, so the token marker and the
raw-record digest -- standing alone and inside the printed command -- can
never agree. The keys, note and the rest of the command still must.
"""
from __future__ import annotations

import copy
import sys
from collections.abc import Callable
from pathlib import Path
from typing import cast

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "cross"))

from agentctl_differential import _normalize  # noqa: E402


def _status(token: str, digest: str, *, keep_slot: bool = True) -> dict[str, object]:
    command = (
        "agentctl --registry=<ROOT>/registry --herdr-bin=<ROOT>/fake-herdr "
        f"stop worker --retire-dead-native --expected-token=sha256:{token} "
        f"--expected-record-sha256={digest}"
    )
    return {
        "name": "worker", "agent_status": "unknown", "created_at": 1.5,
        "token": f"sha256:{token}",
        "dead_native_recovery": {
            "expected_token": f"sha256:{token}",
            "expected_record_sha256": digest,
            "command": command + (" --keep-slot" if keep_slot else ""),
            "note": "succeeds only when Herdr reports the agent gone",
        },
    }


def _recovery(value: object) -> dict[str, object]:
    assert isinstance(value, dict)
    return cast("dict[str, object]", value["dead_native_recovery"])


def test_run_specific_digests_agree_and_the_shape_is_kept() -> None:
    python = _normalize(_status("b5bb1fa76f9b", "9e7c" * 16))
    rust = _normalize(_status("fe2a608241bc", "9f5f" * 16))
    assert python == rust
    assert _recovery(python) == {
        "expected_token": "sha256:<TOKEN>",
        "expected_record_sha256": "<RECORD_SHA256>",
        "command": (
            "agentctl --registry=<ROOT>/registry --herdr-bin=<ROOT>/fake-herdr "
            "stop worker --retire-dead-native --expected-token=sha256:<TOKEN> "
            "--expected-record-sha256=<RECORD_SHA256> --keep-slot"
        ),
        "note": "succeeds only when Herdr reports the agent gone",
    }
    # The space spelling of the flag canonicalizes the same way, separator kept.
    spaced = _status("b5bb1fa76f9b", "9e7c" * 16)
    recovery = _recovery(spaced)
    recovery["command"] = str(recovery["command"]).replace(
        "--expected-record-sha256=", "--expected-record-sha256 ")
    assert "--expected-record-sha256 <RECORD_SHA256> --keep-slot" in str(
        _recovery(_normalize(spaced))["command"])


def test_a_real_disagreement_still_diverges() -> None:
    base = _status("b5bb1fa76f9b", "9e7c" * 16)
    assert _normalize(base) != _normalize(_status("fe2a608241bc", "9f5f" * 16,
                                                  keep_slot=False))
    mutations: tuple[Callable[[dict[str, object]], object], ...] = (
        lambda recovery: recovery.update(note="closes the pane"),
        lambda recovery: recovery.pop("expected_record_sha256"),
        lambda recovery: recovery.update(
            command=str(recovery["command"]).replace("stop worker", "stop other")),
        # Malformed digests are not shape: 63 hex, uppercase and 65 hex stay exact.
        lambda recovery: recovery.update(expected_record_sha256=("9e7c" * 16)[:63]),
        lambda recovery: recovery.update(expected_record_sha256="A" * 64),
        lambda recovery: recovery.update(
            command=str(recovery["command"]).replace("9e7c" * 16, "9e7c" * 16 + "a")),
    )
    for mutate in mutations:
        changed = copy.deepcopy(base)
        mutate(_recovery(changed))
        assert _normalize(changed) != _normalize(base), changed


def test_a_plain_record_sha256_stays_exact() -> None:
    # The retirement cases assert record_sha256 against their own digest
    # after _json, so only expected_record_sha256 is canonicalized.
    assert _normalize({"record_sha256": "9e7c" * 16, "other": "9e7c" * 16}) == {
        "record_sha256": "9e7c" * 16, "other": "9e7c" * 16}


def test_probe_error_quote_style_is_not_a_semantic_blanket() -> None:
    # Pre-existing, not #3000: the editions quote a name in a native
    # identity diagnostic differently ('muse' vs "muse"), and the raw
    # DIVERGENCE print showed it beside the digest. Only that quote
    # style canonicalizes; the message itself is compared exactly.
    python = {"probe_error": "custom harness 'muse' is not the foreground process"}
    rust = {"probe_error": 'custom harness "muse" is not the foreground process'}
    assert _normalize(python) == _normalize(rust)
    other = {"probe_error": 'custom harness "codex" is not the foreground process'}
    assert _normalize(other) != _normalize(python)
    gone = {"probe_error": 'custom harness "muse" is gone'}
    assert _normalize(gone) != _normalize(python)


def _row(**overrides: object) -> dict[str, object]:
    row: dict[str, object] = {
        "name": "worker", "token": "worker-generation", "created_at": 12.5,
        "lifecycle": "running", "children_count": 0, "adapter": "herdr",
    }
    row.update(overrides)
    return row


def _marker(**overrides: object) -> dict[str, object]:
    marker: dict[str, object] = {
        "schema": "agentctl-unowned/v1", "unowned_at": 12.5,
        "proof": {"kind": "unproved"}, "reason": "no-edges",
    }
    marker.update(overrides)
    return marker


def test_the_unproved_start_marker_is_the_one_intended_difference() -> None:
    from agentctl_differential import _paired_agree

    # Python stamps its own start and an unproved Rust caller stamps
    # nothing, in a bare row and in every shape that nests one.
    assert _paired_agree(_row(unowned=_marker()), _row())
    assert _paired_agree(
        {"agents": [_row(unowned=_marker()), _row(name="adopted")]},
        {"agents": [_row(), _row(name="adopted")]})
    # A revived lane copied an older marker, which still stands.
    assert _paired_agree(_row(unowned=_marker(unowned_at=3.0)), _row())
    # A marker Rust shouldn't have written diverges, whether or not
    # Python carries its own beside it. Normalising the key away
    # would have hidden exactly this.
    assert not _paired_agree(_row(unowned=_marker()), _row(unowned=_marker()))
    assert not _paired_agree(_row(), _row(unowned=_marker()))
    # So does every Python marker this harness never arranged: a
    # proved caller, another reason, a stamp after creation, and a
    # key a newer shape added all want their own stated difference.
    for marker in (
            _marker(proof={"kind": "agent", "agent": "coord", "token": "t"}),
            _marker(reason="manager-stopped"),
            _marker(unowned_at=99.0),
            _marker(newer=True),
            _marker(schema="agentctl-unowned/v2"),
            "unowned"):
        assert not _paired_agree(_row(unowned=marker), _row()), marker
    # The rest of the row still compares exactly, counts included,
    # and a boolean `unowned` outside a record row is ordinary
    # content rather than this rule's business.
    assert not _paired_agree(
        _row(unowned=_marker(), children_count=1), _row())
    assert _paired_agree({"coordination": {"unowned": True}},
                         {"coordination": {"unowned": True}})
    assert not _paired_agree({"coordination": {"unowned": True}},
                             {"coordination": {"unowned": False}})

    # One edition on both sides (the hermetic tests) allows no
    # intended difference: both rows carry the marker their start
    # stamped, stamps aside, or the pair diverges. The cross-edition
    # allowance above would have called the right side Rust and
    # refused its marker, and simply dropping both markers would
    # hide a start that stamped only one side or stamped it wrong.
    assert _paired_agree(_row(unowned=_marker(unowned_at=3.0)),
                         _row(unowned=_marker(unowned_at=9.0)), True)
    assert _paired_agree(_row(), _row(), True)
    assert not _paired_agree(_row(unowned=_marker()), _row(), True)
    assert not _paired_agree(_row(), _row(unowned=_marker()), True)
    assert not _paired_agree(_row(unowned=_marker()),
                             _row(unowned=_marker(reason="manager-stopped")), True)
    assert not _paired_agree(_row(adapter="herdr-foreign", unowned=_marker()),
                             _row(adapter="herdr-foreign", unowned=_marker()), True)


def test_an_adopted_lane_may_not_carry_the_start_marker() -> None:
    from agentctl_differential import _paired_agree

    # Exactly the shape a Python start stamps, on the one kind of
    # lane Python must never stamp it on. Shape alone let this
    # through, and the marker is what would count an adopted lane
    # at the coordinator that nobody chose.
    for adapter in ("herdr-foreign", "tmux-foreign", "headless", "agentcloud",
                    "turn-runner", "tmux", None):
        row = _row(adapter=adapter)
        if adapter is None:
            del row["adapter"]
        assert not _paired_agree({**row, "unowned": _marker()}, row), adapter
    # The adapters a start does create still pass, nested launch
    # included, and only while both rows name the same one.
    for adapter in ("herdr", "herdr-pane", "herdr-relay"):
        assert _paired_agree(_row(adapter=adapter, unowned=_marker()),
                             _row(adapter=adapter)), adapter
    nested = _row(launch={"adapter": "herdr"})
    del nested["adapter"]
    assert _paired_agree({**nested, "unowned": _marker()}, nested)
    nested_adopted = _row(launch={"adapter": "herdr-foreign"})
    del nested_adopted["adapter"]
    assert not _paired_agree({**nested_adopted, "unowned": _marker()}, nested_adopted)
    assert not _paired_agree(_row(unowned=_marker()), _row(adapter="herdr-pane"))


def test_a_debt_amendment_may_touch_only_its_own_fields() -> None:
    from herdr_agent_differential import _amendment_drift

    candidate: dict[str, object] = {
        "name": "worker", "token": "new-generation", "created_at": 12.5,
        "lifecycle": "running", "paused": True, "children_count": 0,
        "created_by": {"agent": "gone", "token": "gone-generation"},
        "managed_by": {"agent": "gone", "token": "gone-generation"},
        "finished": {"schema": "agentctl-finished/v1"},
        "launch_spec": {"schema": "agentctl-launch-spec/v1", "argv": ["codex"]},
        "recovery_note": {"precise": 1791594983.6648757, "values": [1, 1.0]},
    }
    amended = copy.deepcopy(candidate)
    del amended["managed_by"], amended["finished"]
    amended["unowned"] = _marker(reason="manager-stopped")
    cast("dict[str, object]", amended["launch_spec"])["schema"] = "agentctl-launch-spec/v2-set"
    assert _amendment_drift(candidate, amended) == []

    # Provenance, identity, policy and unknown metadata aren't the
    # amendment's to move, and an int that came back a float isn't
    # the same record however equal Python calls them.
    for path, mutate in (
            ("created_by.agent",
             lambda row: cast("dict[str, object]", row["created_by"]).update(agent="coord")),
            ("token", lambda row: row.update(token="somebody-else")),
            ("launch_spec.argv[0]",
             lambda row: cast("list[object]",
                              cast("dict[str, object]", row["launch_spec"])["argv"])
             .__setitem__(0, "claude")),
            ("recovery_note.values[0]",
             lambda row: cast("list[object]",
                              cast("dict[str, object]", row["recovery_note"])["values"])
             .__setitem__(0, 1.0)),
            ("paused", lambda row: row.pop("paused")),
            ("invented", lambda row: row.update(invented=True)),
    ):
        changed = copy.deepcopy(amended)
        mutate(changed)
        assert _amendment_drift(candidate, changed) == [path], path
