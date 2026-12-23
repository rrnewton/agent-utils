"""The direct-report cap (#3015 agentctl-direct-report-cap), Python half.

Synthetic registries carry the tree cases; fake Herdr and worker
fixtures carry the create, adopt, and exempt paths. This edition
records no manager edge, so every start counts at the designated
coordinator, and delegate, --takes-reports, manage, and org (#3135) refuse by name.
"""
from __future__ import annotations

import json
import os
import threading
from pathlib import Path
from typing import cast

import pytest

from agentctl import cli, legacy_cli
from agentctl.client import AgentPaneInfo, HerdrClient
from agentctl.errors import AgentCtlError, AgentDeliveryError, AgentRefused
from agentctl.profiles import direct_report_cap
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord, ManagedAgents
from .test_agentctl_lifecycle import prepare_revive
from .test_agentctl_list_fast import _nested_v2_record
from .test_agentctl_sessions import setup as sessions_setup
from .test_herdr_subagents import FakeManagedClient, oriented, setup


def _edge(
    registry: Path, parent: str, *, token: str | None = None,
    registry_text: str | None = None,
) -> dict[str, object]:
    return {
        "agent": parent,
        "token": token if token is not None else f"tok-{parent}",
        "registry": registry_text if registry_text is not None
        else os.path.realpath(registry),
        "proof": "assigned",
    }


def _record(
    registry: Path, name: str, *, lifecycle: str = "running",
    adapter: str = "herdr", backend: str = "herdr", mode: str = "interactive",
    managed_by: dict[str, object] | None = None,
    extra: dict[str, object] | None = None,
) -> dict[str, object]:
    registry.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory = registry / "agents" / name
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(registry, 0o700)
    os.chmod(registry / "agents", 0o700)
    os.chmod(directory, 0o700)
    document = AgentRecord(
        name, f"tok-{name}", "codex", str(registry.parent), 1.0,
        lifecycle=lifecycle, adapter=adapter, backend=backend, mode=mode,
    ).to_document()
    if managed_by is not None:
        document["managed_by"] = managed_by
    if extra:
        document.update(extra)
    path = directory / "agent.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    os.chmod(path, 0o600)
    return document


def _designate(registry: Path, name: str, *, token: str | None = None) -> None:
    path = registry / "coordinator.json"
    path.write_text(json.dumps({
        "schema": "agentctl-coordinator/v1", "name": name,
        "token": token if token is not None else f"tok-{name}", "set_at": 0,
    }), encoding="utf-8")
    os.chmod(path, 0o600)


def _grant(registry: Path, coordinator: str = "coord", **overrides: object) -> dict[str, object]:
    """A current explicit manager grant, as the Rust writer stamps it."""
    role: dict[str, object] = {
        "schema": "agentctl-manager-role/v1", "state": "granted",
        "grant_id": "0123456789abcdef0123456789abcdef",
        "root": {"name": coordinator, "registry": os.path.realpath(registry),
                 "token": f"tok-{coordinator}"},
        "changed_at": 1.0,
        "proof": {"kind": "designated-coordinator", "agent": coordinator,
                  "token": f"tok-{coordinator}"},
        "charter_attempt": 1,
    }
    role.update(overrides)
    return {"manager_role": role}


def _settings(registry: Path, text: str) -> None:
    registry.mkdir(mode=0o700, parents=True, exist_ok=True)
    (registry / "settings.json").write_text(text, encoding="utf-8")


def _reports(registry: Path, count: int) -> list[str]:
    """A designated coordinator with `count` recorded reports (#3103)."""
    _record(registry, "coord")
    _designate(registry, "coord")
    names = [f"report-{chr(ord('a') + index)}" for index in range(count)]
    for name in names:
        _record(registry, name, managed_by=_edge(registry, "coord"))
    return names


def _split(registry: Path, names: list[str]) -> str:
    """The fitted guidance (#3129), spelled whole, parking first. No
    lane in these fixtures is finished, so the park command keeps its
    NAME placeholder and no stop command names a live lane."""
    return (
        "park finished reports first "
        f"('agentctl --registry {registry} park NAME --reason "
        "'finished; awaiting retirement' --review-in 2', swapping in the "
        "finished names) or retire them, because finished work needs no "
        "sub-coordinator; if live work still fills the span, "
        "create a sub-coordinator that takes a subset in one start "
        f"('agentctl --registry {registry} start SUB --cwd DIR --profile PROFILE "
        f"--managed-by coord --file BRIEF_FILE --takes-reports {','.join(names)}', "
        "choosing SUB, DIR, an existing PROFILE and a nonempty BRIEF_FILE), or "
        "delegate that subset to an existing live sub-coordinator with room "
        f"('agentctl --registry {registry} delegate --to SUB {' '.join(names)} "
        "--brief-file BRIEF_FILE'); the names are a counted subset that fits, "
        "so swap in one area's reports at the same count"
        "; or widen an existing lane (LANE) where its context matches, "
        "rather than adding load to this span, with "
        f"('agentctl --registry {registry} set-effort LANE ultra') for a "
        "Muse or Codex lane (Claude Code has no agentctl ultra or "
        "ultracode switch yet, and the change is recorded, not forced "
        "mid-turn), then "
        f"('agentctl --registry {registry} send LANE --file "
        "LANE_BRIEF_FILE') bundling the related work and telling it to "
        "use its own internal subagents or dynamic workflows and report "
        "one summary")


@pytest.mark.parametrize("text,expected", [
    (None, (8, None)),
    ("{}", (8, None)),
    ('{"direct_report_cap": null}', (8, None)),
    ('{"direct_report_cap": 0}', (0, None)),
    ('{"direct_report_cap": 1000000, "unknown": [1]}', (1000000, None)),
    ('{"direct_report_cap": 3}', (3, None)),
])
def test_direct_report_cap_silent_settings(
    tmp_path: Path, text: str | None, expected: tuple[int, str | None],
) -> None:
    registry = tmp_path / "registry"
    registry.mkdir()
    if text is not None:
        _settings(registry, text)
    assert direct_report_cap(registry) == expected


@pytest.mark.parametrize("text,needle", [
    ('{"direct_report_cap": 8.0}', "got 8.0"),
    ('{"direct_report_cap": true}', "got true"),
    ('{"direct_report_cap": 1000001}', "got 1000001"),
    ('{"direct_report_cap": -1}', "got -1"),
    ('{"direct_report_cap": "8"}', 'got "8"'),
    ('{"direct_report_cap": [8]}', "got [8]"),
    ("[]", "is not a JSON object"),
    ('"x"', "is not a JSON object"),
    ("{", "is not JSON"),
    ('{"direct_report_cap": NaN}', "is not JSON"),
])
def test_direct_report_cap_unusable_settings_warn_and_use_eight(
    tmp_path: Path, text: str, needle: str,
) -> None:
    registry = tmp_path / "registry"
    _settings(registry, text)
    cap, warning = direct_report_cap(registry)
    assert cap == 8
    assert warning is not None and needle in warning
    assert warning.endswith("; using the default direct-report cap of 8")
    if "got" in needle:
        assert "must be an integer from 0 to 1000000 (0 turns the cap off)" in warning
        assert str(registry / "settings.json") in warning


def test_direct_report_cap_oversized_and_unreadable_settings(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _settings(registry, '{"direct_report_cap": 3, "pad": "' + "x" * (64 * 1024) + '"}')
    cap, warning = direct_report_cap(registry)
    assert cap == 8 and warning is not None
    assert "larger than 65536 bytes" in warning
    (registry / "settings.json").unlink()
    (registry / "settings.json").mkdir()
    cap, warning = direct_report_cap(registry)
    assert cap == 8 and warning is not None and "cannot read" in warning


def test_direct_report_cap_deeply_nested_settings_warn_and_use_eight(
    tmp_path: Path,
) -> None:
    registry = tmp_path / "registry"
    # Within 64 KiB, but deep enough to exhaust some interpreters'
    # JSON decoder or encoder; where neither recurses, the value is
    # still no integer. Every path warns and uses 8, never crashes.
    text = '{"direct_report_cap": ' + "[" * 20000 + "]" * 20000 + "}"
    assert len(text.encode()) < 64 * 1024
    _settings(registry, text)
    cap, warning = direct_report_cap(registry)
    assert cap == 8 and warning is not None
    assert "nesting is too deep" in warning or "must be an integer" in warning
    assert warning.endswith("; using the default direct-report cap of 8")


def test_direct_report_cap_settings_parse_as_the_rust_edition(
    tmp_path: Path,
) -> None:
    """#3015 review probes, pinned in both editions: serde_json refuses
    the 128th nested container, a lone surrogate, and a number out of
    range anywhere in the file, so a valid cap beside one falls back
    to 8 here too, while the boundary itself is honoured."""
    registry = tmp_path / "registry"
    def nested(count: int) -> str:
        return ('{"direct_report_cap": 2, "x": ' + "[" * count + "1"
                + "]" * count + "}")
    for text, expected in [
        (nested(126), 2),  # the top object is the 127th container
        (nested(127), 8),
        (nested(200), 8),
        (r'{"direct_report_cap": 2, "x": "\ud800"}', 8),
        (r'{"direct_report_cap": 2, "\udc00": 1}', 8),
        (r'{"direct_report_cap": 2, "x": "\ud83d\ude00"}', 2),
        ('{"direct_report_cap": 2, "x": 1e999}', 8),
        ('{"direct_report_cap": 2, "x": ' + "9" * 400 + "}", 8),
        ('{"direct_report_cap": -0}', 8),
        # A discarded duplicate is read before it is lost, in both.
        ('{"x": ' + "[" * 127 + "1" + "]" * 127
         + ', "x": 1, "direct_report_cap": 2}', 8),
        (r'{"x": "\ud800", "x": 1, "direct_report_cap": 2}', 8),
        ('{"direct_report_cap": 2, "x": "' + "[" * 200 + '"}', 2),
    ]:
        _settings(registry, text)
        cap, warning = direct_report_cap(registry)
        assert cap == expected, text
        assert (warning is None) == (expected == 2), text
        if warning is not None:
            assert warning.endswith(
                "; using the default direct-report cap of 8"), text


def test_effective_tree_counts_owned_cycle_and_live_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _record(registry, "free")
    _record(registry, "starting-one", lifecycle="starting")
    _record(registry, "sub", managed_by=_edge(registry, "coord"), extra=_grant(registry))
    _record(registry, "leaf", managed_by=_edge(registry, "sub"))
    _record(registry, "stale", managed_by=_edge(registry, "sub", token="tok-absent"))
    _record(registry, "foreign", managed_by=_edge(
        registry, "sub", registry_text=str(tmp_path / "elsewhere")))
    _record(registry, "selfy", managed_by=_edge(registry, "selfy"))
    # A cycle the authorized edges themselves form (both members
    # hold grants): cycle-a is on it and is cut to the root;
    # cycle-b keeps cycle-a, and cycle-c merely leads in and keeps it too.
    _record(registry, "cycle-a", managed_by=_edge(registry, "cycle-b"), extra=_grant(registry))
    _record(registry, "cycle-b", managed_by=_edge(registry, "cycle-a"), extra=_grant(registry))
    _record(registry, "cycle-c", managed_by=_edge(registry, "cycle-a"))
    _record(registry, "stopped-sub", lifecycle="stopped",
            managed_by=_edge(registry, "coord"))
    _record(registry, "kept-child", managed_by=_edge(registry, "stopped-sub"))
    for name, lifecycle in (("gone", "stopped"), ("going", "stopping"),
                            ("failed", "launch_failed")):
        _record(registry, name, lifecycle=lifecycle)
    # Corrupt only where a record file exists: invalid JSON and a
    # both-layout conflict, never a queue-only directory.
    corrupt = registry / "agents" / "corrupt"
    corrupt.mkdir(mode=0o700)
    (corrupt / "agent.json").write_text("{", encoding="utf-8")
    os.chmod(corrupt / "agent.json", 0o600)
    _record(registry, "both")
    legacy = registry / "both"
    legacy.mkdir(mode=0o700)
    (legacy / "agent.json").write_text(
        (registry / "agents" / "both" / "agent.json").read_text(), encoding="utf-8")
    os.chmod(legacy / "agent.json", 0o600)
    (registry / "agents" / "queue-only" / "queue").mkdir(mode=0o700, parents=True)

    assessment = manager._direct_report_assessment()
    assert assessment.root == "coord" and assessment.cap == 8
    assert assessment.corrupt == ("both", "corrupt")
    # #3103: free, stale, foreign, self-edge and starting-unowned lanes
    # count for nobody; the cycle cut and granted sub count, and a
    # stopped manager holds nothing, so its child rolls up to the root.
    assert assessment.reports["coord"] == ("cycle-a", "kept-child", "sub")
    assert assessment.reports["sub"] == ("leaf",)
    assert assessment.reports["cycle-a"] == ("cycle-b", "cycle-c")
    assert assessment.reports["stopped-sub"] == ()
    counted = {child for reports in assessment.reports.values() for child in reports}
    assert not counted & {"gone", "going", "failed", "corrupt", "both", "coord"}
    warnings = manager._check_direct_report_cap("new-one")
    assert ("direct reports: unreadable records count for nobody and were "
            "not guessed: both, corrupt") in warnings


def test_layout_conflicts_match_the_rust_snapshot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Rust ``registry::names`` plus ``directory``, case by case."""
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    # A layout-1 stray beside a layout-2 record reads that record.
    _record(registry, "stray", managed_by=_edge(registry, "coord"))
    (registry / "stray" / "queue").mkdir(mode=0o700, parents=True)
    # The mirror is no stray: a layout-1 record beside a layout-2
    # queue-only directory is a both-layout conflict, unreadable.
    _record(registry, "conflict-queue")
    (registry / "agents" / "conflict-queue").rename(registry / "conflict-queue")
    (registry / "agents" / "conflict-queue" / "queue").mkdir(mode=0o700, parents=True)
    # A file where the other layout's agent directory should be
    # obstructs either record the same way, with no ENOTDIR crash.
    _record(registry, "conflict-file-a")
    (registry / "conflict-file-a").write_text("not a directory", encoding="utf-8")
    _record(registry, "conflict-file-b")
    (registry / "agents" / "conflict-file-b").rename(registry / "conflict-file-b")
    (registry / "agents" / "conflict-file-b").write_text(
        "not a directory", encoding="utf-8")
    # No record in either layout is no agent, file or directory alike.
    (registry / "agents" / "lone-current").write_text("x", encoding="utf-8")
    (registry / "lone-legacy").write_text("x", encoding="utf-8")
    (registry / "agents" / "queue-only" / "queue").mkdir(mode=0o700, parents=True)

    assessment = manager._direct_report_assessment()
    assert assessment.corrupt == (
        "conflict-file-a", "conflict-file-b", "conflict-queue")
    assert assessment.reports["coord"] == ("stray",)
    warnings = manager._check_direct_report_cap("new-one")
    assert ("direct reports: unreadable records count for nobody and were "
            "not guessed: conflict-file-a, conflict-file-b, "
            "conflict-queue") in warnings


def test_start_on_a_loose_registry_tightens_it_as_before(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The unlocked cap preflight must not refuse what the lifecycle
    lock has always tightened: an existing 0755 registry."""
    manager, _fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 2)
    os.chmod(manager.registry, 0o755)
    result = manager.start("new-one", cwd=str(tmp_path), harness="codex",
                           brief="work")
    assert result["lifecycle"] == "running"
    assert os.stat(manager.registry).st_mode & 0o777 == 0o700


def test_designated_root_parent_is_cleared(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "top", managed_by=_edge(registry, "other"))
    _record(registry, "other")
    _designate(registry, "top")
    assessment = manager._direct_report_assessment()
    assert assessment.reports["top"] == ()  # other is unowned (#3103)
    assert assessment.reports["other"] == ()


def test_nested_and_scan_only_records_count(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _record(registry, "sub", managed_by=_edge(registry, "coord"), extra=_grant(registry))
    template = _record(registry, "leaf", managed_by=_edge(registry, "sub"))
    nested = _nested_v2_record(
        template, "nested-leaf", "tok-nested-leaf",
        {"managed_by": _edge(registry, "sub")})
    directory = registry / "agents" / "nested-leaf"
    directory.mkdir(mode=0o700)
    (directory / "agent.json").write_text(json.dumps(nested), encoding="utf-8")
    os.chmod(directory / "agent.json", 0o600)
    _record(registry, "cloud-one", managed_by=_edge(registry, "coord"), adapter="agentcloud", backend="none")
    _record(registry, "wrapper-one", managed_by=_edge(registry, "coord"), adapter="harness-wrapper", mode="headless")
    _record(registry, "tmux-one", managed_by=_edge(registry, "coord"), adapter="tmux", backend="tmux")
    _record(registry, "tmux-foreign", managed_by=_edge(registry, "coord"), adapter="tmux-foreign", backend="tmux")
    assessment = manager._direct_report_assessment()
    assert assessment.corrupt == ()
    assert assessment.reports["sub"] == ("leaf", "nested-leaf")
    assert assessment.reports["coord"] == (
        "cloud-one", "sub", "tmux-foreign", "tmux-one", "wrapper-one")
    # The listing reads the cap's scan, so a lane this edition
    # can't drive still nests where Rust hangs it.
    assert manager._children_counts()["coord"] == 5
    assert manager._children_count("sub") == 2


def test_no_root_and_unresolved_designation_cap_nobody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    for index in range(10):
        _record(registry, f"free-{index}")
    assert manager._check_direct_report_cap("new-one") == []
    corrupt = registry / "agents" / "corrupt"
    corrupt.mkdir(mode=0o700)
    (corrupt / "agent.json").write_text("{", encoding="utf-8")
    os.chmod(corrupt / "agent.json", 0o600)
    _designate(registry, "coord", token="tok-absent")
    warnings = manager._check_direct_report_cap("new-one")
    assert warnings == [
        "direct reports: unreadable records count for nobody and were not guessed: corrupt",
        "direct reports: the designated coordinator does not resolve to a readable "
        "record, so free-floating agents have no root to count under",
    ]
    _settings(registry, '{"direct_report_cap": 0}')
    assert manager._check_direct_report_cap("new-one") == []


def test_fixed_warning_at_six_and_custom_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _reports(registry, 5)
    _settings(registry, '{"direct_report_cap": 20}')
    assert manager._check_direct_report_cap("new-one") == [
        'direct reports: manager "coord" now has 6 effective direct reports '
        "(direct_report_cap 20); plan a sub-coordinator split before the cap "
        f"forces one: {_split(registry, ['report-a', 'report-b'])}"]
    _settings(registry, '{"direct_report_cap": 5}')
    with pytest.raises(AgentRefused, match="would make 6, over direct_report_cap 5"):
        manager._check_direct_report_cap("new-one")


def test_eighth_report_starts_with_warning_in_result_and_stderr(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 7)
    result = manager.start("eighth", cwd=str(tmp_path), harness="codex", brief="work")
    # The fitted subset names the reports counted before the start, so
    # the guidance never suggests parking the lane just created.
    warning = ('direct reports: manager "coord" now has 8 effective direct reports '
               "(direct_report_cap 8); plan a sub-coordinator split before the cap "
               f"forces one: {_split(manager.registry, ['report-a', 'report-b'])}")
    assert result["direct_report_warnings"] == [warning]
    assert f"agentctl: warning: {warning}" in capsys.readouterr().err
    assert fake.submitted == [oriented("eighth", "work", "coord")]


def test_ninth_refuses_before_slot_pane_record_or_brief(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    names = _reports(registry, 8)
    _settings(registry, '{"direct_report_cap": 8.0}')
    log = tmp_path / "wrkslots.log"
    script = tmp_path / "fake-wrkslots"
    script.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> {log}\n", encoding="utf-8")
    script.chmod(0o755)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(script))
    with pytest.raises(AgentRefused) as raised:
        manager.start("ninth", cwd=str(tmp_path), harness="codex",
                      brief="never sent", slot="s1")
    message = str(raised.value)
    assert raised.value.exit_code == 1
    assert 'direct-report cap refused start of "ninth": manager "coord" has 8' in message
    assert f"({', '.join(names)}); this start would make 9, over direct_report_cap 8" in message
    assert str(registry / "settings.json") in message
    assert f"Split the span: {_split(registry, names[:2])}." in message
    assert f"'agentctl --registry {registry} stop report-a'" in message
    assert "deliberately change direct_report_cap" in message
    assert "Python records no manager edge, so this start counts at the designated" in message
    assert f"agentctl --registry {registry} manage ninth --by MANAGER" in message
    assert "got 8.0" in message and "using the default direct-report cap of 8" in message
    # Park-first guidance names finished work without claiming any
    # lane here is finished; idle still isn't claimed at all.
    assert "swapping in the finished names" in message and "idle" not in message
    assert not log.exists(), "the slot shell-command query ran"
    assert fake.presentations == [] and fake.launched == [] and fake.submitted == []
    assert not (registry / "agents" / "ninth").exists()


@pytest.mark.parametrize("count,cap,takes", [
    # Twelve at a cap of 8: taking two leaves the source over, so the
    # refusal names six, which leaves a slot for the refused start.
    (12, 8, 6),
    # Sixteen plus the sub-coordinator cannot fit two caps of 8, and a
    # cap of 1 cannot take the two reports a split start requires.
    (16, 8, None),
    (1, 1, None),
])
def test_refusal_split_fits_or_says_no_single_start_can(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    count: int, cap: int, takes: int | None,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    names = _reports(manager.registry, count)
    _settings(manager.registry, f'{{"direct_report_cap": {cap}}}')
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("new-one")
    message = str(raised.value)
    if takes is not None:
        assert _split(manager.registry, names[:takes]) in message
    else:
        assert "start SUB" not in message
        subset = names[:cap]
        assert (
            "no single sub-coordinator start can leave both managers inside "
            f"direct_report_cap {cap}, so delegate a subset to an existing live "
            "sub-coordinator with room "
            f"('agentctl --registry {manager.registry} delegate --to SUB "
            f"{' '.join(subset)} --brief-file BRIEF_FILE') first") in message


def test_existing_and_unreadable_names_keep_already_registered_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 9)
    with pytest.raises(AgentDeliveryError, match="already registered") as raised:
        manager.start("report-a", cwd=str(tmp_path), harness="codex")
    assert not isinstance(raised.value, AgentRefused)
    corrupt = manager.registry / "agents" / "corrupt"
    corrupt.mkdir(mode=0o700)
    (corrupt / "agent.json").write_text("{", encoding="utf-8")
    os.chmod(corrupt / "agent.json", 0o600)
    with pytest.raises(AgentDeliveryError, match="already registered"):
        manager.start("corrupt", cwd=str(tmp_path), harness="codex")


def test_zero_cap_and_no_root_starts_are_not_capped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 9)
    _settings(manager.registry, '{"direct_report_cap": 0}')
    result = manager.start("uncapped", cwd=str(tmp_path), harness="codex")
    assert "direct_report_warnings" not in result
    plain, _plain_fake = setup(tmp_path / "plain", monkeypatch)
    (tmp_path / "plain").mkdir(exist_ok=True)
    for index in range(10):
        _record(plain.registry, f"free-{index}")
    assert plain.start("rootless", cwd=str(tmp_path), harness="codex")["lifecycle"] == "running"


def test_headless_eighth_warns_and_ninth_refuses_before_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, _fake, calls = sessions_setup(tmp_path, monkeypatch)
    _reports(sessions.registry, 7)
    result = sessions.start_session(
        "eighth", cwd=str(tmp_path), mode="headless", brief="work")
    warnings = cast(list[str], result["direct_report_warnings"])
    assert len(warnings) == 1 and "now has 8 effective direct reports" in warnings[0]
    assert warnings[0] in capsys.readouterr().err
    # The eighth carries the deliberate-unowned marker, so it counts
    # at the root itself and the next start is the one refused.
    eighth = json.loads((sessions.registry / "agents" / "eighth" / "agent.json").read_text())
    assert eighth["unowned"]["schema"] == "agentctl-unowned/v1"
    assert eighth["unowned"]["reason"] == "no-edges" and "managed_by" not in eighth
    before = list(calls)
    with pytest.raises(AgentRefused, match="would make 9"):
        sessions.start_session("ninth", cwd=str(tmp_path), mode="headless", brief="no")
    assert calls == before
    assert not (sessions.registry / "agents" / "ninth").exists()


def _adopt_new(
    sessions: Sessions, fake: FakeManagedClient, tmp_path: Path, name: str,
    *, live: bool = True,
) -> dict[str, object]:
    fake.workspace = "w1"
    fake.create_tab(workspace_id="w1", label=name, cwd=str(tmp_path))
    pane = fake.presentations[-1].pane_id
    fake.infos[pane] = AgentPaneInfo(
        pane, "w1", str(tmp_path), "codex" if live else None, "idle",
        "codex" if live else None, f"native-{name}" if live else None,
        terminal_id=f"term-{name}", tab_id=fake.presentations[-1].tab_id)
    return sessions.adopt(name, pane_id=pane, expected_workspace="subagents",
                          expected_cwd=str(tmp_path), harness="codex")


def test_adopt_warns_only_on_success_and_never_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    sessions = Sessions(cast(HerdrClient, fake), manager.registry)
    _reports(sessions.registry, 8)
    with pytest.raises(AgentCtlError):
        _adopt_new(sessions, fake, tmp_path, "dead-pane", live=False)
    assert "direct reports:" not in capsys.readouterr().err
    result = _adopt_new(sessions, fake, tmp_path, "recovered")
    warnings = cast(list[str], result["direct_report_warnings"])
    assert warnings == [
        'direct reports: adopt leaves manager "coord" with 9 effective direct '
        "reports, over direct_report_cap 8; split the span now: "
        f"{_split(sessions.registry, ['report-a', 'report-b'])}"]
    assert warnings[0] in capsys.readouterr().err
    # A smaller cap warns even below the fixed six.
    small, small_fake = setup(tmp_path / "small", monkeypatch)
    (tmp_path / "small").mkdir(exist_ok=True)
    small_sessions = Sessions(cast(HerdrClient, small_fake), small.registry)
    _reports(small.registry, 2)
    _settings(small.registry, '{"direct_report_cap": 2}')
    result = _adopt_new(small_sessions, small_fake, tmp_path, "third")
    assert "with 3 effective direct reports, over direct_report_cap 2" in str(
        result["direct_report_warnings"])


def test_rename_is_exempt_over_the_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    _reports(manager.registry, 9)
    assert manager.rename("worker", "renamed")["herdr_steps"] == "done"
    assert manager.get("renamed").lifecycle == "running"


def test_revive_is_exempt_over_the_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    _reports(manager.registry, 9)
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True


def test_concurrent_starts_count_each_other_through_the_marker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 7)
    managers = [ManagedAgents(cast(HerdrClient, fake), manager.registry)
                for _ in range(2)]
    barrier = threading.Barrier(2)
    outcomes: list[str] = []
    guard = threading.Lock()

    def start(one: ManagedAgents, name: str) -> None:
        barrier.wait(timeout=10)
        try:
            one.start(name, cwd=str(tmp_path), harness="codex")
        except AgentRefused:
            outcome = "refused"
        else:
            outcome = "started"
        with guard:
            outcomes.append(outcome)

    threads = [threading.Thread(target=start, args=(one, name))
               for one, name in zip(managers, ("racer-a", "racer-b"))]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
    assert not any(thread.is_alive() for thread in threads)
    # The marker rides the first save under the cap leaf, so whichever
    # start loses the race reads a span the winner already spends:
    # one starts, one refuses, and the counted span is eight.
    assert sorted(outcomes) == ["refused", "started"]
    assert len(fake.launched) == 1
    assert len(manager._direct_report_assessment().reports["coord"]) == 8
    assert (manager.registry / ".direct_reports.lock").exists()


def test_rust_only_delegate_manage_and_takes_reports_by_name(
    tmp_path: Path, capsys: pytest.CaptureFixture[str],
) -> None:
    registry = tmp_path / "registry"
    legacy = registry / "old"
    legacy.mkdir(mode=0o700, parents=True)
    os.chmod(registry, 0o700)
    document = AgentRecord(
        "old", "tok-old", "codex", str(tmp_path), 1.0, lifecycle="running",
    ).to_document()
    (legacy / "agent.json").write_text(json.dumps(document), encoding="utf-8")
    os.chmod(legacy / "agent.json", 0o600)
    cases = [
        (["--registry", str(registry), "delegate", "--to", "sub", "a", "b",
          "--brief-file", "brief.md"], "delegate is implemented only by the Rust"),
        (["--registry", str(registry), "manage", "a", "--by", "sub"],
         "manage is implemented only by the Rust"),
        (["--registry", str(registry), "org", "move", "--root", "liaison", "--dry-run"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "org", "move", "a", "--under", "sub"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "org", "speaker", "grant", "sub"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "org", "speaker", "list"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "manager", "grant", "sub"],
         "manager is implemented only by the Rust"),
        (["--registry", str(registry), "manager", "decline"],
         "manager is implemented only by the Rust"),
        (["--registry", str(registry), "manager", "list"],
         "manager is implemented only by the Rust"),
        (["--registry", str(registry), "park", "a", "--reason", "finished",
          "--review-in", "2"], "park is implemented only by the Rust"),
        (["--registry", str(registry), "unpark", "a"],
         "unpark is implemented only by the Rust"),
        (["--registry", str(registry), "org", "audit", "--json"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "org", "departure", "cancel", "a"],
         "org is implemented only by the Rust"),
        (["--registry", str(registry), "coordinator", "repair-reports", "--apply"],
         "coordinator is implemented only by the Rust"),
        (["--registry", str(registry), "start", "new-one",
          "--takes-reports", "a,b"], "--takes-reports is implemented only by the Rust"),
    ]
    for argv, needle in cases:
        assert cli.main(argv) == 2
        assert needle in capsys.readouterr().err
    # Refused before layout migration: the legacy agent never moved.
    assert (legacy / "agent.json").exists()
    assert not (registry / "agents" / "old").exists()


def test_help_states_cap_and_rust_only_syntax(
    capsys: pytest.CaptureFixture[str],
) -> None:
    expected = {
        "start": ["direct_report_cap", "default 8", "0 turns the cap off",
                  "warning", "6 or more", "--takes-reports", "at least two",
                  "delegate --to SUB", "manage NAME --by MANAGER", "exit 1",
                  "three live tree children", "coordinator repair-reports"],
        "adopt": ["direct_report_cap", "default 8", "warns at 6"],
        "manage": ["manage NAME [--by MANAGER | --clear] [--pin | --unpin]", "direct_report_cap",
                   "default 8", "no-increase"],
        "delegate": ["delegate --to SUB NAME... --brief-file PATH [--dry-run]",
                     "direct_report_cap", "default 8", "roster", "JSON"],
"org": ["org move --root NAME [--dry-run] [--json]",
                "org move NAME --under PARENT", "agentctl-org-move/v1",
                "agentctl-team-speakers/v1", "org speaker list", "exit 1", "75",
                "org audit [--json]", "org departure cancel NAME [--token TOKEN]",
                "unclassified"],
        "manager": ["manager grant NAME [--brief-file PATH]", "manager decline",
                    "charter", "finished worker never holds reports", "JSON"],
        "park": ["park NAME... --reason TEXT --review-in DAYS [--dry-run]",
                 "at most 7 days", "never alarms", "JSON"],
        "unpark": ["unpark NAME... [--dry-run]", "authorized now",
                   "direct_report_cap"],
        "coordinator": ["coordinator repair-reports [--from OLD] [--apply]",
                        "rewires the old generation's reports first",
                        "writing nothing by default", "Rust edition only"],
    }
    for command, needles in expected.items():
        with pytest.raises(SystemExit) as raised:
            cli.main([command, "--help"])
        assert raised.value.code == 0
        text = " ".join(capsys.readouterr().out.split())
        for needle in needles:
            assert needle in text, (command, needle)


def test_legacy_start_inherits_the_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 8)
    monkeypatch.setattr(
        legacy_cli, "HerdrClient", lambda **_kwargs: cast(HerdrClient, fake))
    code = legacy_cli.main([
        "start", "ninth", "--cwd", str(tmp_path),
        "--registry", str(manager.registry)])
    assert code == 1
    assert "direct-report cap refused" in capsys.readouterr().err
    assert fake.launched == []


def test_authoritative_recheck_under_the_cap_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A report that lands while the start waits for the leaf lock is
    seen by the locked recheck, not the unlocked preflight."""
    import fcntl
    from collections.abc import Iterator
    from contextlib import contextmanager

    manager, fake = setup(tmp_path, monkeypatch)
    _reports(manager.registry, 7)
    held = open(manager.registry / ".direct_reports.lock", "a+", encoding="utf-8")
    os.chmod(manager.registry / ".direct_reports.lock", 0o600)
    fcntl.flock(held, fcntl.LOCK_EX)
    entered = threading.Event()
    original = manager._direct_reports_lock

    @contextmanager
    def signalled() -> Iterator[None]:
        entered.set()
        with original():
            yield

    monkeypatch.setattr(manager, "_direct_reports_lock", signalled)
    outcomes: list[str] = []

    def start() -> None:
        try:
            manager.start("late", cwd=str(tmp_path), harness="codex", brief="no")
        except AgentRefused:
            outcomes.append("refused")
        else:
            outcomes.append("started")

    thread = threading.Thread(target=start)
    thread.start()
    try:
        assert entered.wait(timeout=10)
        _record(manager.registry, "report-h", managed_by=_edge(manager.registry, "coord"))
    finally:
        fcntl.flock(held, fcntl.LOCK_UN)
        held.close()
    thread.join(timeout=30)
    assert outcomes == ["refused"]
    assert fake.launched == [] and fake.submitted == []
    assert not (manager.registry / "agents" / "late").exists()


def test_refusal_shell_quotes_the_registry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _manager, fake = setup(tmp_path, monkeypatch)
    manager = ManagedAgents(cast(HerdrClient, fake), tmp_path / "reg istry")
    _reports(manager.registry, 8)
    with pytest.raises(AgentRefused) as raised:
        manager._check_direct_report_cap("ninth")
    assert f"--registry '{manager.registry}' stop report-a" in str(raised.value)


def test_status_names_the_owner_principal_only_for_the_coordinator(
    tmp_path: Path,
) -> None:
    registry = tmp_path / "registry"
    _record(registry, "coord", lifecycle="stopped")
    _record(registry, "lane", lifecycle="stopped")
    _designate(registry, "coord")
    # Sessions, not the base class: its status override is the CLI path.
    manager = Sessions(cast(HerdrClient, FakeManagedClient()), registry)
    assert manager.status("coord")["owner_principal"] == "owner"
    assert "owner_principal" not in manager.status("lane")


def test_tree_children_warn_only_when_materially_uncounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3129, spelled as the Rust edition spells it: lanes that were
    already free-floating still count for nobody (#3103), so the start
    succeeds, and only the warning names the load the cap cannot see.
    The start's own lane isn't that load, since its marker counts it."""
    manager, _fake = setup(tmp_path, monkeypatch)
    registry = manager.registry
    _record(registry, "coord")
    _designate(registry, "coord")
    _record(registry, "free-a")
    # One uncounted tree child after the start, because the subject
    # counts through its marker: no warning.
    assert manager._check_direct_report_cap("own") == []

    for name in ("lane-a", "lane-b"):
        _record(registry, name,
                managed_by=_edge(registry, "coord", token="tok-earlier"))
    _record(registry, "foreign", managed_by=_edge(
        registry, "coord", registry_text="/other/registry"))
    # A token some record still answers to is not stranded, the
    # lane's own token included.
    _record(registry, "selfish",
            managed_by=_edge(registry, "coord", token="tok-selfish"))
    warnings = manager._check_direct_report_cap("own")
    assert warnings == [
        'direct reports: manager "coord" has 6 live tree children, but '
        "the cap counts only 1 direct reports; 5 lanes hang "
        "there in the tree without counting (foreign, free-a, lane-a, "
        "lane-b, selfish), because free-floating, stale-token, "
        "other-registry and unexpired-parked lanes count for nobody and the cap will not "
        "refuse for them. Record a manager for lanes this team owns "
        f"('agentctl --registry {registry} manage NAME --by MANAGER'); "
        "2 of them name this coordinator and this registry with a stale "
        f"token (lane-a, lane-b), and 'agentctl --registry {registry} "
        "coordinator repair-reports' audits that stranded set without "
        f"writing, while 'agentctl --registry {registry} coordinator "
        "repair-reports --apply' rewires it to the designated coordinator"]
    # The cap off says nothing about the tree either.
    _settings(registry, '{"direct_report_cap": 0}')
    assert manager._check_direct_report_cap("own") == []


def test_adopt_carries_the_tree_warning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Adopt is a named warning path in the guide, in this edition
    too (#3129 review): the lane it adds hangs at the root unowned,
    so two free lanes beside it are a materially wider tree."""
    manager, fake = setup(tmp_path, monkeypatch)
    sessions = Sessions(cast(HerdrClient, fake), manager.registry)
    _record(sessions.registry, "coord")
    _designate(sessions.registry, "coord")
    _record(sessions.registry, "free-a")
    _record(sessions.registry, "free-b")
    result = _adopt_new(sessions, fake, tmp_path, "recovered")
    warnings = cast(list[str], result["direct_report_warnings"])
    assert len(warnings) == 1, warnings
    assert (
        'direct reports: manager "coord" has 3 live tree children, '
        "but the cap counts only 0 direct reports; 3 lanes "
        "hang there in the tree without counting "
        "(free-a, free-b, recovered)" in warnings[0])
