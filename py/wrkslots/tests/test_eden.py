"""Eden checkout kind, cap, salvage and remove checks (#1204)."""

from __future__ import annotations

import dataclasses
import hashlib
import json
import re
import shlex
from collections.abc import Callable, Mapping, Sequence
from typing import Literal, cast
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import eden, slotimage, worktreesimage

REV = "a" * 40
DIGEST = "b" * 64


def _present_nodes(argv: Sequence[str]) -> list[str]:
    """The nodes a batched ``present(a) + present(b)`` revset names."""

    args = list(argv)
    if "-r" not in args:
        return []
    return re.findall(r"present\(([^)]+)\)", args[args.index("-r") + 1])


def _classify_store_response(
    argv: Sequence[str], *,
    descriptions: Mapping[str, str] | None = None,
    authors: Mapping[str, str] | None = None,
    successors: Mapping[str, Sequence[str]] | None = None,
    hidden_subjects: Mapping[str, str] | None = None,
    hidden_successors: Mapping[str, Sequence[tuple[str, int]]] | None = None,
    public_nodes: Sequence[str] | set[str] | None = None,
) -> tuple[int, str, str] | None:
    """Answer one batched classification query from a scripted store (#3187).

    The queries put the interesting part in the template now, so a
    stub that dispatched on the revision set alone can't tell them
    apart. This recognises them by their markers -- ``revset(`` for
    the per-node successors, ``|json`` with ``subject=`` or with a
    description, and the ``public() & (`` revset -- and renders
    what real Sapling renders, which the map for this slice probed:
    a node the store doesn't hold produces no row at all, and a
    known node with no successor may produce one with nothing
    after its hash. Anything else returns None, so the stub keeps
    answering the stack, the census and the public history itself.
    """

    args = list(argv)
    if "-r" not in args or "-T" not in args:
        return None
    revset = args[args.index("-r") + 1]
    template = args[args.index("-T") + 1]
    requested = _present_nodes(args)
    if "revset('successors" in template:
        rows = []
        for node in requested:
            if "--hidden" in args:
                hidden = (hidden_successors or {}).get(node)
                if hidden is None:
                    continue
                tokens = [f"{item}|{rev}" for item, rev in hidden]
            else:
                visible = (successors or {}).get(node)
                if visible is None:
                    continue
                tokens = list(visible)
            rows.append(" ".join([node, *tokens]) + " \n")
        return (0, "".join(rows), "")
    if "|json" in template and "subject=" in template:
        return (0, "".join(
            json.dumps({"node": node, "subject": (hidden_subjects or {})[node]})
            + "\n"
            for node in requested if node in (hidden_subjects or {})
        ), "")
    if "|json" in template:
        return (0, "".join(
            json.dumps({
                "node": node,
                "author": (authors or {}).get(node, ""),
                "desc": (descriptions or {})[node],
            }) + "\n"
            for node in requested if node in (descriptions or {})
        ), "")
    if revset.startswith("public() & ("):
        return (0, "".join(
            f"{node}\n" for node in requested
            if node in set(public_nodes or ())
        ), "")
    return None


def _eden_obj() -> dict[str, object]:
    return {
        "name": "main",
        "path": "checkout",
        "repository": "/backing/repo",
        "branch": eden.EDEN_BRANCH,
        "start_point": REV,
        "remote": eden.EDEN_REMOTE,
        "remote_url_sha256": DIGEST,
        "landed_ref": eden.EDEN_LANDED_REF,
        "head": REV,
        "containing_remote_refs": [],
        "vcs": "eden",
    }


def test_eden_checkout_round_trip() -> None:
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    assert checkout.vcs == "eden" and checkout.head == REV
    assert wrkslots_cli._checkout_to_obj(checkout) == _eden_obj()


def test_eden_checkout_destination_is_always_checkout() -> None:
    slot = Path("/slots/s1")
    for layout in ("nested", "flat"):
        assert (
            wrkslots_cli._checkout_destination(slot, layout, "main", vcs="eden")
            == slot / "checkout"
        )
    assert (
        wrkslots_cli._checkout_destination(slot, "nested", "main")
        == slot / "main"
    )
    assert wrkslots_cli._checkout_destination(slot, "flat", "main") == slot






def test_parse_proc_stat_allows_pid1_zero_start() -> None:
    raw = (
        b"1 (systemd) S 0 1 1 0 -1 4194560 100 200 0 0 "
        b"10 10 0 0 20 0 1 0 0 1000 0 18446744073709551615"
    )
    parsed = wrkslots_cli._parse_proc_stat(raw)
    assert parsed is not None and parsed.pid == 1 and parsed.start_ticks == 0
    other = raw.replace(b"1 (systemd)", b"2 (kthreadd)", 1)
    assert wrkslots_cli._parse_proc_stat(other) is not None


def test_slot_eden_daemon_cmdline_recognition() -> None:
    slot = Path("/slots/s1")
    own = "/usr/local/libexec/eden/edenfs --edenfs --edenDir /slots/s1/.eden-state --foreground"
    other = "/usr/local/libexec/eden/edenfs --edenfs --edenDir /slots/s2/.eden-state"
    assert wrkslots_cli._cmdline_is_slot_eden_daemon(own, slot)
    assert wrkslots_cli._cmdline_is_slot_eden_daemon(
        "edenfs --edenDir=/slots/s1/.eden-state", slot
    )
    assert not wrkslots_cli._cmdline_is_slot_eden_daemon(other, slot)
    assert not wrkslots_cli._cmdline_is_slot_eden_daemon("vim /slots/s1/x", slot)
    assert wrkslots_cli._cmdline_is_slot_eden_daemon(
        "edenfs_privhelper --privhelper_uid=1", slot
    )


def test_eden_remote_unchanged_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    checkout = wrkslots_cli.Checkout(
        name="main",
        path="worktrees/slots/s1/checkout",
        repository="/backing/repo",
        branch=eden.EDEN_BRANCH,
        start_point=REV,
        remote=eden.EDEN_REMOTE,
        remote_url_sha256=DIGEST,
        landed_ref=eden.EDEN_LANDED_REF,
        head=REV,
        containing_remote_refs=(),
        vcs="eden",
    )
    path = Path("/slots/s1/checkout")
    vcs = wrkslots_cli._GitVcs()
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", lambda argv: (1, "", "daemon down")
    )
    assert not wrkslots_cli._checkout_remote_unchanged(vcs, path, checkout)
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", lambda argv: (0, "not json", "")
    )
    assert not wrkslots_cli._checkout_remote_unchanged(vcs, path, checkout)
    good = (
        '{"mount": "/slots/s1/checkout", "state_dir": "/s",'
        ' "backing_repo": "/backing/repo",'
        f' "checked_out_revision": "{REV}"}}'
    )
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", lambda argv: (0, good, "")
    )
    assert wrkslots_cli._checkout_remote_unchanged(vcs, path, checkout)
    other = good.replace("/backing/repo", "/backing/other")
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", lambda argv: (0, other, "")
    )
    assert not wrkslots_cli._checkout_remote_unchanged(vcs, path, checkout)


def test_eden_record_paths_accept_new_and_legacy_forms(
    tmp_path: Path,
) -> None:
    config = _direct_config(tmp_path)
    record = _eden_validate_record(config, "/backing/repo")
    new_path = record.checkouts[0].path
    legacy_path = new_path.rsplit("/", 1)[0] + "/main"
    for path in (new_path, legacy_path):
        legacy = dataclasses.replace(
            record,
            checkouts=(
                dataclasses.replace(record.checkouts[0], path=path),
            ),
        )
        wrkslots_cli._assert_record_paths(
            config, legacy, require_repository=False, historical=True
        )
        wrkslots_cli._assert_record_paths(
            config, legacy, require_repository=False
        )


def test_census_record_drops_owner_only_for_eden(tmp_path: Path) -> None:
    config = _direct_config(tmp_path)
    eden_record = _eden_validate_record(config, "/backing/repo")
    assert wrkslots_cli._census_record(None) is None
    git_record = dataclasses.replace(
        eden_record,
        checkouts=(
            dataclasses.replace(eden_record.checkouts[0], vcs="git"),
        ),
    )
    assert wrkslots_cli._census_record(git_record) is None
    census = wrkslots_cli._census_record(eden_record)
    assert census is not None
    assert census.owner is None
    assert wrkslots_cli._record_is_eden(census)


def test_eden_checkout_rejects_wrong_markers() -> None:
    bad = _eden_obj()
    bad["branch"] = "main"
    with pytest.raises(wrkslots_cli.StateError):
        wrkslots_cli._checkout_from_obj(bad, "row.checkouts[0]")
    bad = _eden_obj()
    bad["vcs"] = "svn"
    with pytest.raises(wrkslots_cli.StateError):
        wrkslots_cli._checkout_from_obj(bad, "row.checkouts[0]")


def _default_instance_violation(argv: Sequence[str]) -> str | None:
    """Why an eden call would touch the default instance, or None (#2313).

    The consumer's owner-checkout guard refuses any eden call against the
    user's default instance (``~/local/.eden``, ``~/.eden``, or its real
    path such as ``/data/users/<u>/.eden``), and an eden call with no
    ``--config-dir`` resolves through that instance. Matching any path
    component named ``.eden`` catches every spelling; a slot's own
    ``.eden-state`` is a different component.
    """

    if not argv or argv[0] != "eden":
        return None
    if len(argv) < 3 or argv[1] != "--config-dir":
        return f"eden call without --config-dir: {list(argv)}"
    for item in argv[1:]:
        if ".eden" in Path(item).parts:
            return f"eden call names the default instance: {list(argv)}"
    return None


def _fail_on_default_instance(argv: Sequence[str]) -> None:
    violation = _default_instance_violation(argv)
    if violation is not None:
        pytest.fail(violation)


def _guarded(runner: eden.Runner) -> eden.Runner:
    """``runner`` behind a fake owner guard that FAILS default-instance calls."""

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        _fail_on_default_instance(argv)
        return runner(argv)

    return run


def _fake_runner(table: dict[str, tuple[int, str, str]]) -> eden.Runner:
    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        return table[argv[2]]

    return _guarded(run)


def test_fake_owner_guard_catches_every_default_instance_spelling() -> None:
    for argv in (
        ["eden", "list"],
        ["eden", "du", "--json", "/m/one"],
        ["eden", "--config-dir", "/home/u/local/.eden", "list"],
        ["eden", "--config-dir", "/home/u/.eden", "list"],
        ["eden", "--config-dir", "/data/users/u/.eden/", "list"],
        ["eden", "--config-dir", "/s/.eden-state", "info", "/home/u/local/.eden/clients/x"],
    ):
        assert _default_instance_violation(argv) is not None, argv
    assert _default_instance_violation(
        ["eden", "--config-dir", "/slots/s1/.eden-state", "list"]
    ) is None
    assert _default_instance_violation(["sl", "root"]) is None


def test_cap_counts_every_config_dir_and_dedupes() -> None:
    runner = _fake_runner(
        {
            "/a/.eden-state": (0, "/m/one\n/m/two\n", ""),
            "/b/.eden-state": (0, "/m/two\n/m/three\n", ""),
        }
    )
    mounts = eden.count_checkouts(runner, ("/a/.eden-state", "/b/.eden-state"))
    assert mounts == ("/m/one", "/m/two", "/m/three")
    with pytest.raises(eden.EdenError, match="cap reached"):
        eden.assert_under_cap(mounts)
    eden.assert_under_cap(mounts[:2])


def test_cap_refuses_when_a_daemon_cannot_be_queried() -> None:
    runner = _fake_runner({"/a/.eden-state": (1, "", "daemon down")})
    with pytest.raises(eden.EdenError, match="cannot list"):
        eden.count_checkouts(runner, ("/a/.eden-state",))


def test_census_refuses_an_unmanaged_state_dir_before_any_eden_call() -> None:
    calls: list[tuple[str, ...]] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(tuple(argv))
        return (0, "", "")

    for unmanaged in ("/home/u/local/.eden", "/opt/tool/state"):
        with pytest.raises(eden.EdenError, match="does not manage"):
            eden.checkouts_by_state_dir(runner, ("/a/.eden-state", unmanaged))
    assert calls == []


def test_managed_split_is_by_name_only() -> None:
    dirs = (
        "/slots/s1/.eden-state",
        "/slots/s2/.eden-state/",
        "/home/u/local/.eden",
        "/data/users/u/.eden",
        "/opt/tool/eden-state",
    )
    assert eden.split_managed_config_dirs(dirs) == (
        ("/slots/s1/.eden-state", "/slots/s2/.eden-state/"),
        ("/home/u/local/.eden", "/data/users/u/.eden", "/opt/tool/eden-state"),
    )


def test_config_dir_discovery_from_daemons() -> None:
    cmdlines = (
        "/usr/local/libexec/eden/edenfs --edenfs --edenDir /state-a --foreground",
        "edenfs --edenDir=/state-b",
        "unrelated process",
    )
    assert eden.discover_config_dirs(cmdlines, ("/state-c",)) == (
        "/state-a",
        "/state-b",
        "/state-c",
    )


def test_salvage_and_remove_verification() -> None:
    assert eden.salvage_needed(" M file\n", REV, REV)
    assert eden.salvage_needed("", "c" * 40, REV)
    assert not eden.salvage_needed("", REV, REV)
    commands = eden.salvage_commands(
        "/m/one", Path("/salvage/slot"),
        draft_nodes=("a" * 40, "b" * 40), bases=("c" * 40,),
    )
    bundle = commands[-1][0]
    assert bundle[-1].endswith("drafts.bundle")
    assert "--all" not in bundle
    assert bundle[bundle.index("--base") + 1] == "c" * 40
    assert bundle.count("-r") == 2
    exports = [argv for argv, _out in commands if "export" in argv]
    assert len(exports) == 2
    assert commands[0][1] is not None and commands[0][1].endswith(
        "working-copy.patch"
    )
    assert "-o" not in commands[0][0]
    unbased = eden.salvage_commands(
        "/m/one", Path("/salvage/slot"), draft_nodes=("a" * 40,)
    )
    assert unbased[-1][0][unbased[-1][0].index("--base") + 1] == "null"
    assert eden.verify_removed((), "/m/one", ("/t/buck",), (), 10, 10) == ()
    problems = eden.verify_removed(
        ("/m/one",), "/m/one", ("/t/buck",), ("/t/buck",), 10, 99
    )
    assert len(problems) == 3


def test_eden_checkout_safe_proofs(tmp_path: Path) -> None:
    slot = tmp_path / "slot"
    (slot / "checkout").mkdir(parents=True)
    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
    )
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")

    def clean(argv: Sequence[str]) -> tuple[int, str, str]:
        if "info" in argv:
            return (
                0,
                '{"mount": "/slot/checkout", "state_dir": "/slot/.eden-state/c",'
                f' "backing_repo": "/backing/repo", "checked_out_revision": "{REV}"}}',
                "",
            )
        return (0, "", "")

    assert wrkslots_cli._assert_eden_checkout_safe(config, checkout, clean) == checkout

    def dirty(argv: Sequence[str]) -> tuple[int, str, str]:
        if "status" in argv:
            return (0, "M file\n", "")
        return clean(argv)

    with pytest.raises(wrkslots_cli.Refusal, match="uncommitted Sapling"):
        wrkslots_cli._assert_eden_checkout_safe(config, checkout, dirty)

    def moved(argv: Sequence[str]) -> tuple[int, str, str]:
        if "info" in argv:
            return (
                0,
                '{"mount": "/slot/checkout", "state_dir": "/slot/.eden-state/c",'
                ' "backing_repo": "/backing/repo",'
                f' "checked_out_revision": "{REV}",'
                f' "working_copy_parent": "{"c" * 40}"}}',
                "",
            )
        return clean(argv)

    # A clean checkout moved to a newer revision is accepted, and
    # the working-copy parent is what the finish receipt records
    # (#1702: no provisioning-revision pin; #3372: the checked-out
    # revision stayed at the base, so recording it named a revision
    # the checkout had already left).
    accepted = wrkslots_cli._assert_eden_checkout_safe(config, checkout, moved)
    assert accepted.head == "c" * 40


def test_trial_record_shape_replays(tmp_path: Path) -> None:
    """Replay of the exact edentrial record main rejected (#1204)."""

    slot_dir = tmp_path / "worktrees" / "validate" / "edentrial"
    (slot_dir / "checkout").mkdir(parents=True)
    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path / "worktrees",
        control=tmp_path / "worktrees",
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        layout="flat",
    )
    record = wrkslots_cli.ActiveRecord(
        slot="edentrial",
        agent="mu-eden",
        task="eden-trial",
        purpose="trial",
        slot_type="validate",
        machine="node-a",
        generation=1,
        created_at="2026-11-12T00:00:00Z",
        heartbeat_at="2026-11-12T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=wrkslots_cli.ProcessIdentity(
            pid=1, start_ticks=1, boot_id="boot", host_id="host", cgroup_path="/"
        ),
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path="worktrees/validate/edentrial/checkout",
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )
    parsed = wrkslots_cli._record_from_obj(
        wrkslots_cli._record_to_obj(record), "replay.record"
    )
    assert parsed.checkouts[0].vcs == "eden"
    wrkslots_cli._assert_record_paths(config, parsed)


def test_remove_sequence_cleans_and_stops(tmp_path: Path) -> None:
    calls: list[tuple[str, ...]] = []
    target = tmp_path / "buck"
    target.mkdir()

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(tuple(argv))
        if "remove" in argv:
            return (0, "", "")
        if "list" in argv:
            return (0, "/other/mount\n", "")
        if "du" in argv:
            return (0, '{"orphaned_redirections": 10}', "")
        return (0, "", "")

    def cleanup() -> tuple[str, ...]:
        target.rmdir()
        return ()

    # The target exists before the sequence and cleanup takes it:
    # only the state after the sequence is judged (#3076).
    problems = eden.remove_sequence(
        _guarded(runner), "/slot/.eden-state", "/slot/checkout",
        (str(target),), 10, cleanup=cleanup,
    )
    assert problems == ()
    assert any("stop" in call for call in calls)
    # du asks the slot's own instance, never the default one (#2313).
    assert (
        "eden", "--config-dir", "/slot/.eden-state", "du", "--json", "/slot/checkout"
    ) in calls
    # The slot's own daemon unit is stopped, disabled and verified
    # gone (#1702); no other unit and no shared daemon is named.
    # The disable carries --no-reload (#2694): a plain disable reloads
    # the user manager implicitly. stop/is-active keep their exact
    # argv (neither reloads).
    unit = eden.unit_name("/slot/.eden-state")
    assert ("systemctl", "--user", "stop", unit) in calls
    assert ("systemctl", "--user", "disable", "--no-reload", unit) in calls
    assert ("systemctl", "--user", "is-active", unit) in calls
    # No implicit-reload verb runs without --no-reload (#2694),
    # wherever systemctl sits in the argv (e.g. behind sudo -n).
    reload_verbs = {"enable", "disable", "link", "mask", "preset", "revert"}
    for call in calls:
        if "systemctl" in call:
            assert "daemon-reload" not in call, call
            if reload_verbs.intersection(call):
                assert "--no-reload" in call, call
    assert unit.startswith("edenfs@") and unit.endswith(".service")
    assert all(
        "/slot/.eden-state" in eden.unit_name("/slot/.eden-state")
        or "eden-state" not in call[-1] or call[-1] == unit
        for call in calls
        if call[:1] == ("systemctl",)
    )

    def failing(argv: Sequence[str]) -> tuple[int, str, str]:
        if "remove" in argv:
            return (1, "", "busy")
        return runner(argv)

    assert eden.remove_sequence(
        failing, "/slot/.eden-state", "/slot/checkout", (), 0
    ) == ("eden remove failed: busy",)


def test_remove_sequence_disable_failure_names_no_reload_argv() -> None:
    unit = eden.unit_name("/slot/.eden-state")

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        if "remove" in argv:
            return (0, "", "")
        if tuple(argv) == ("systemctl", "--user", "disable", "--no-reload", unit):
            return (1, "", "boom")
        return (0, "", "")

    problems = eden.remove_sequence(
        _guarded(runner), "/slot/.eden-state", "/slot/checkout", (), 0
    )
    # The hint is shell-quoted (shlex.join): the unit name carries a
    # literal \x2d escape that an unquoted paste would mangle (#2694).
    assert problems == (
        f"cannot disable the slot's daemon unit {unit}: "
        f"boom; run {shlex.join(['systemctl', '--user', 'disable', '--no-reload', unit])}",
    )


def test_provision_clone_info_redirects() -> None:
    calls: list[tuple[str, ...]] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(tuple(argv))
        if "clone" in argv:
            return (0, "", "")
        if "info" in argv:
            return (
                0,
                '{"mount": "/slot/checkout", "state_dir": "/slot/.eden-state/c",'
                f' "backing_repo": "/backing/repo", "checked_out_revision": "{REV}"}}',
                "",
            )
        return (0, '[{"repo_path": "buck-out", "type": "bind", "target": "/slot/buck"}]', "")

    info, redirects = eden.provision_checkout(
        runner, "/slot/.eden-state", "/backing/repo", "/slot/checkout", None
    )
    assert info.revision == REV and redirects[0].repo_path == "buck-out"
    assert eden.is_inside("/slot/buck", "/slot")
    assert not eden.is_inside("/data/scratch/buck", "/slot")
    assert calls[0][3] == "clone"


def test_storage_consistency_skips_eden_backing(tmp_path: Path) -> None:
    """An Eden row's external backing is not Git drift (#1409).

    The backing repo lives outside the project by design, so the
    storage check must not judge it by the Git sibling rule that
    refused Eden slot removal on host-b.
    """

    slot_dir = tmp_path / "worktrees" / "validate" / "edentrial"
    (slot_dir / "checkout").mkdir(parents=True)
    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path / "worktrees",
        control=tmp_path / "worktrees",
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        layout="flat",
    )
    record = wrkslots_cli.ActiveRecord(
        slot="edentrial",
        agent="mu-eden",
        task="eden-trial",
        purpose="trial",
        slot_type="validate",
        machine="node-a",
        generation=1,
        created_at="2026-11-12T00:00:00Z",
        heartbeat_at="2026-11-12T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=wrkslots_cli.ProcessIdentity(
            pid=1, start_ticks=1, boot_id="boot", host_id="host", cgroup_path="/"
        ),
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path="worktrees/validate/edentrial/checkout",
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )
    # Same proof for a plain-directory (non-image) agent Eden slot:
    # the Git-sibling rule never depended on image slots.
    agent_dir = tmp_path / "worktrees" / "edenagent"
    (agent_dir / "checkout").mkdir(parents=True)
    agent_record = dataclasses.replace(
        record,
        slot="edenagent",
        slot_type="agent",
        checkouts=(
            dataclasses.replace(
                record.checkouts[0], path="worktrees/edenagent/checkout"
            ),
        ),
    )
    state = wrkslots_cli.ActiveState(
        machine="node-a", revision=0, slots=(record, agent_record)
    )
    assert wrkslots_cli._registry_storage_inconsistencies(config, (state,)) == ()


def test_parse_daemon_facts() -> None:
    info = eden.parse_info(
        '{"mount": "/m/one", "state_dir": "/s/one",'
        ' "backing_repo": "/backing/repo",'
        f' "checked_out_revision": "{REV}"}}'
    )
    assert info.state_dir == "/s/one" and info.revision == REV
    redirects = eden.parse_redirections(
        '[{"repo_path": "buck-out", "type": "bind", "target": "/t/buck"}]'
    )
    assert redirects[0].target == "/t/buck"
    assert eden.parse_orphaned_bytes('{"orphaned_redirections": 41}') == 41
    with pytest.raises(eden.EdenError):
        eden.parse_info("{}")


# --------------------------------- absent Eden rows vs git scans (#1554)

import argparse
import os
import shutil
import subprocess
import sys
import time


def _git(cwd: Path, *args: str) -> None:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
        }
    )
    subprocess.run(
        [
            "git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
            "-c", "commit.gpgsign=false", "-C", str(cwd), *args,
        ],
        capture_output=True, text=True, check=True, env=env, timeout=60,
    )


def _absent_project(tmp_path: Path) -> tuple[Path, Path]:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    upstream = tmp_path / "upstream-repo"
    upstream.mkdir()
    _git(upstream, "init", "-q", "-b", "main")
    (upstream / "file.txt").write_text("one\n")
    _git(upstream, "add", "file.txt")
    _git(upstream, "commit", "-q", "-m", "one")
    _git(upstream, "remote", "add", "origin", str(upstream))
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    return root, upstream


def _eden_validate_record(
    config: wrkslots_cli.Config, backing: str, slot: str = "edenstuck"
) -> wrkslots_cli.ActiveRecord:
    identity = wrkslots_cli._read_process_identity(os.getpid())
    slot_path = wrkslots_cli._slot_directory(config, slot, "validate")
    return wrkslots_cli.ActiveRecord(
        slot=slot,
        agent=f"agent-{slot}",
        task="task-1",
        purpose="testing",
        slot_type="validate",
        machine="node-a",
        generation=1,
        created_at="2026-11-15T00:00:00Z",
        heartbeat_at="2026-11-15T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=identity,
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path=(slot_path / "checkout").relative_to(config.root).as_posix(),
                repository=backing,
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )


def _write_row(config: wrkslots_cli.Config, record: wrkslots_cli.ActiveRecord) -> None:
    wrkslots_cli._ensure_state_shard(config)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config,
        wrkslots_cli._append_record(state, record),
        action="slot-created",
        slot=record.slot,
        evidence={
            "slot_type": record.slot_type,
            "coordinator_authorized": True,
            "coordinator": wrkslots_cli._identity_to_obj(record.coordinator_lease),
        },
    )


def _git_create_args(root: Path, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = dict(
        project_root=str(root), machine="node-a", slot="slot-b", slot_type="agent",
        coordinator_authorized=True, agent="agent-new", task="task-1",
        purpose="testing", owner_pid=os.getpid(), coordinator_pid=os.getpid(),
        task_scope_unit=None, task_scope_invocation_id=None,
        repo=["repo=../upstream-repo"], remote=[], remote_url=[],
        branch=["repo=suite/new"], start=[], override_disk_floor=False,
        representation="config", format="human", wait_lock=0.0,
    )
    values.update(overrides)
    return argparse.Namespace(**values)


def test_git_create_tolerates_an_absent_eden_validate_row(tmp_path: Path) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    _write_row(config, _eden_validate_record(config, backing))

    assert wrkslots_cli._cmd_create(_git_create_args(root)) == 0


def test_create_overlapping_an_eden_slot_still_refuses(tmp_path: Path) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    _write_row(config, _eden_validate_record(config, backing))

    with pytest.raises(wrkslots_cli.Refusal):
        wrkslots_cli._cmd_create(
            _git_create_args(root, slot="edenstuck", slot_type="validate")
        )


def test_absent_validate_storage_accepts_an_eden_backing(tmp_path: Path) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)

    rows = wrkslots_cli._assert_absent_validate_rows_storage(config, [record])

    assert [row.slot for row, _paths in rows] == ["edenstuck"]


def test_absent_validate_storage_refuses_a_git_non_sibling(tmp_path: Path) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(
        config, str(tmp_path / "eden-backing-repos" / "backing")
    )
    git_path = (
        wrkslots_cli._slot_directory(config, "edenstuck", "validate")
        .relative_to(config.root)
        .as_posix()
    )
    git_record = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(
                record.checkouts[0], vcs="git", branch="main", path=git_path
            ),
        ),
    )

    with pytest.raises(wrkslots_cli.Refusal, match="direct sibling"):
        wrkslots_cli._assert_absent_validate_rows_storage(config, [git_record])


def test_absent_validate_storage_refuses_present_eden_storage(
    tmp_path: Path,
) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    wrkslots_cli._slot_directory(config, "edenstuck", "validate").mkdir(parents=True)

    with pytest.raises(wrkslots_cli.Refusal, match="still has physical storage"):
        wrkslots_cli._assert_absent_validate_rows_storage(config, [record])


def test_forget_absent_validate_binds_drops_only_named_slots(
    tmp_path: Path,
) -> None:
    from wrkslots import worktreesimage

    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record_file = worktreesimage.record_path(config.control)
    record_file.write_text(
        '{"binds": {"edenstuck": "sub-a", "other": "sub-b"}}'
    )

    wrkslots_cli._forget_absent_validate_binds(config, ["edenstuck"])

    assert set(worktreesimage.load_bind_records(config.control)) == {"other"}


# ------------------------------ archived Eden rows (#1554 archive path)


def test_archive_round_trip_validates_an_eden_record(tmp_path: Path) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    item = wrkslots_cli.AbsentValidateRow(
        machine="node-a",
        slot=record.slot,
        generation=record.generation,
        record_sha256=wrkslots_cli._record_sha256(record),
    )
    entry = wrkslots_cli._absent_validate_archive_entry(
        record, item, "2026-11-15T00:00:00Z"
    )
    archive_path = wrkslots_cli._archive_path(config)
    archive_path.write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 1, "records": [entry]})
    )

    archive = wrkslots_cli._load_archive(config)

    assert [row["slot"] for row in archive.records] == ["edenstuck"]
    assert wrkslots_cli._archive_to_obj(archive)["records"] == [entry]


def _absent_args(root: Path, input_path: Path, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = dict(
        project_root=str(root), machine="node-a", input=str(input_path),
        apply=False, coordinator_pid=os.getpid(), coordinator_authorized=True,
        format="human", wait_lock=0.0,
    )
    values.update(overrides)
    return argparse.Namespace(**values)


def test_recover_absent_validate_rows_disposes_an_eden_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    _write_row(config, record)
    input_path = root / "absent-validate-rows.json"
    input_path.write_text(
        json.dumps(
            {
                "schema": 1,
                "rows": [
                    {
                        "machine": "node-a",
                        "slot": record.slot,
                        "generation": record.generation,
                        "record_sha256": wrkslots_cli._record_sha256(record),
                    }
                ],
            }
        )
    )
    monkeypatch.setattr(wrkslots_cli, "_short_hostname", lambda: "node-a")
    monkeypatch.setattr(wrkslots_cli, "_absent_validate_process_snapshot", lambda: ())
    monkeypatch.setattr(
        wrkslots_cli, "_absent_validate_privileged_path_match", lambda *_a, **_k: None
    )
    monkeypatch.setattr(wrkslots_cli, "_user_systemd_snapshot", lambda: ())

    assert wrkslots_cli._cmd_recover_absent_validate_rows(
        _absent_args(root, input_path)
    ) == 0
    assert "outcome=planned" in capsys.readouterr().out
    assert wrkslots_cli._cmd_recover_absent_validate_rows(
        _absent_args(root, input_path, apply=True)
    ) == 0
    assert "outcome=recovered" in capsys.readouterr().out

    assert wrkslots_cli._load_active(config).slots == ()
    archive = wrkslots_cli._load_archive(config)
    assert [row["slot"] for row in archive.records] == ["edenstuck"]


@pytest.fixture(autouse=True)
def _no_build_cache_root(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")


# ------------------------------------------- create failure cleanup (#1558)


class _StubEdenDaemon:
    """A stubbed eden runner: mounts live per config dir, nothing is real."""

    def __init__(self, redirections: list[dict[str, str]]) -> None:
        self.redirections = redirections
        self.mounts: dict[str, set[str]] = {}
        self.calls: list[tuple[str, ...]] = []
        self.fail_fixup = False
        self.escape_after_fixup = False
        self.wedged = False
        self.working_copy_parent: str | None = None

    discovery_root: str | None = None
    cloned_mount: str | None = None

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        _fail_on_default_instance(argv)
        self.calls.append(tuple(argv))
        if argv[0] == "sl":
            return (0, f"{self.discovery_root or self.cloned_mount or ''}\n", "")
        config_dir = argv[2] if len(argv) > 2 and argv[1] == "--config-dir" else None
        rest = list(argv[3:] if config_dir is not None else argv[1:])
        if rest[:1] == ["clone"]:
            mount = rest[2]
            self.cloned_mount = mount
            assert config_dir is not None
            Path(config_dir).mkdir(parents=True, exist_ok=True)
            Path(mount).mkdir(parents=True, exist_ok=True)
            for item in self.redirections:
                (Path(mount) / item["repo_path"]).mkdir(exist_ok=True)
            self.mounts.setdefault(config_dir, set()).add(mount)
            return (0, "", "")
        if rest[:1] == ["info"]:
            mount = rest[1]
            return (
                0,
                json.dumps(
                    {
                        "mount": mount,
                        "state_dir": str(Path(config_dir or "") / "c"),
                        "backing_repo": "/backing/repo",
                        "checked_out_revision": REV,
                        "working_copy_parent": self.working_copy_parent or REV,
                    }
                ),
                "",
            )
        if rest[:2] == ["redirect", "list"]:
            return (0, json.dumps(self.redirections), "")
        if rest[:2] == ["redirect", "fixup"]:
            if self.fail_fixup:
                return (1, "", "fixup boom")
            mount = rest[rest.index("--mount") + 1]
            for item in self.redirections:
                backed = Path(mount) / item["repo_path"]
                if backed.is_dir() and not backed.is_symlink():
                    backed.rmdir()
                if not backed.is_symlink():
                    backed.symlink_to(item["target"], target_is_directory=True)
            if self.escape_after_fixup:
                for item in self.redirections:
                    derived = Path(item["target"])
                    if derived.is_symlink():
                        derived.unlink()
                        derived.mkdir()
            return (0, "", "")
        if rest[:2] == ["redirect", "unmount"]:
            return (0, "", "")
        if rest[:1] == ["remove"]:
            if not self.wedged and config_dir is not None:
                self.mounts.get(config_dir, set()).discard(rest[-1])
            return (0, "", "")
        if rest[:1] == ["stop"]:
            return (0, "", "")
        if rest[:1] == ["list"]:
            return (0, "".join(f"{m}\n" for m in sorted(self.mounts.get(config_dir or "", ()))), "")
        return (0, "", "")

    def daemon_writes(self) -> list[tuple[str, ...]]:
        """remove/stop calls: the only writes a cleanup may make to a daemon."""
        return [
            call
            for call in self.calls
            if len(call) > 3 and call[3] in {"remove", "stop"}
        ]


def _direct_config(tmp_path: Path) -> wrkslots_cli.Config:
    return wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        eden_mount_root=tmp_path / "eden-mounts",
    )


def test_retarget_creates_the_missing_derived_parent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Fresh clone: the derived parent under host scratch does not exist yet."""
    slot = tmp_path / "slot-a"
    derived = tmp_path / "scratch" / "deep" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    args = argparse.Namespace(
        slot="slot-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )

    checkout, in_slot, derived_targets = wrkslots_cli._provision_eden_slot(
        _direct_config(tmp_path), args, slot
    )

    assert checkout.vcs == "eden"
    assert in_slot == ("buck-out-target",)
    assert derived_targets == (str(derived),)
    assert derived.is_symlink()
    assert os.path.realpath(derived) == str(slot / "buck-out-target")


def test_create_records_the_working_copy_parent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A clone whose two revisions differ records Sapling's ``.`` (#3372).

    They normally agree at provisioning, so this pins the invariant
    rather than a shape anyone has seen: the recorded head is the
    working copy, which is also what the draft ledger capture reads.
    """
    slot = tmp_path / "slot-a"
    daemon = _StubEdenDaemon([])
    daemon.working_copy_parent = "b" * 40
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    args = argparse.Namespace(
        slot="slot-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )
    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        _direct_config(tmp_path), args, slot
    )
    assert checkout.head == checkout.start_point == "b" * 40


def test_fixup_failure_stops_only_the_slots_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    slot = tmp_path / "slot-a"
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.fail_fixup = True
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    args = argparse.Namespace(
        slot="slot-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )

    with pytest.raises(wrkslots_cli.Refusal, match="redirection fixup failed"):
        wrkslots_cli._provision_eden_slot(_direct_config(tmp_path), args, slot)

    config_dir = str(slot / ".eden-state")
    mount = tmp_path / "eden-mounts" / "agent" / "slot-a"
    assert daemon.daemon_writes() == [
        ("eden", "--config-dir", config_dir, "remove", "-y", str(mount)),
        ("eden", "--config-dir", config_dir, "stop"),
    ]
    assert not slot.exists()
    assert not derived.is_symlink()


def test_escape_refusal_stops_the_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    slot = tmp_path / "slot-a"
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.escape_after_fixup = True
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    args = argparse.Namespace(
        slot="slot-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )

    with pytest.raises(wrkslots_cli.Refusal, match="escapes its root"):
        wrkslots_cli._provision_eden_slot(_direct_config(tmp_path), args, slot)

    assert daemon.daemon_writes()
    assert all(call[2] == str(slot / ".eden-state") for call in daemon.daemon_writes())
    assert not slot.exists()


def test_nonempty_derived_target_is_refused_and_cleaned(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    slot = tmp_path / "slot-a"
    derived = tmp_path / "scratch" / "buck-out"
    derived.mkdir(parents=True)
    (derived / "keep.txt").write_text("evidence\n")
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    args = argparse.Namespace(
        slot="slot-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )

    with pytest.raises(wrkslots_cli.Refusal, match="not a fresh empty directory"):
        wrkslots_cli._provision_eden_slot(_direct_config(tmp_path), args, slot)

    assert daemon.daemon_writes()
    assert not slot.exists()
    # Nothing beyond what the create made was deleted.
    assert (derived / "keep.txt").read_text() == "evidence\n"


def _eden_project(tmp_path: Path) -> Path:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {tmp_path}/eden-mounts\n"
        "eden_host_cap: 10\n"
    )
    return root


def _eden_create_args(root: Path, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = dict(
        project_root=str(root), machine="node-a", slot="eden-a", slot_type="agent",
        coordinator_authorized=True, agent="agent-eden", task="task-1",
        purpose="testing", owner_pid=os.getpid(), coordinator_pid=os.getpid(),
        task_scope_unit=None, task_scope_invocation_id=None,
        repo=[], remote=[], remote_url=[], branch=[], start=[],
        eden=["main=/backing/repo"], eden_rev=[],
        override_disk_floor=False, representation="config", format="human",
        wait_lock=0.0,
    )
    values.update(overrides)
    return argparse.Namespace(**values)


def _recover_args(root: Path, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = dict(
        project_root=str(root), machine="node-a",
        coordinator_pid=os.getpid(), wait_lock=0.0, slot="eden-a",
        coordinator_authorized=False, discard_partial=False,
        discard_stale_image_copy=False, legacy_validate_checkout=None,
        ownerless_validate_checkout=None, ownerless_validate_cargo_home=None,
        frozen_validate_checkout=None, completed_record=None, repository=None,
        validation_proof_manifest=None, recovery_note=None,
        abort_import=False, abort_create=True, retry_running_hook=False,
        format="human",
    )
    values.update(overrides)
    return argparse.Namespace(**values)


def test_oserror_mid_loop_is_journaled_then_recover_aborts_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    # The derived parent is a regular file: mkdir parents raises OSError
    # mid-loop, after the clone has started the daemon.
    blocker = tmp_path / "scratch-file"
    blocker.write_text("not a directory\n")
    derived = blocker / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.wedged = True
    other_config = "/other-slot/.eden-state"
    daemon.mounts[other_config] = {"/other-slot/checkout"}
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    with pytest.raises(wrkslots_cli.Refusal, match="Eden cleanup incomplete"):
        wrkslots_cli._cmd_create(_eden_create_args(root))

    journals = sorted(config.control.glob("CREATE.*.journal"))
    assert len(journals) == 1
    fields = wrkslots_cli._parse_eden_create_journal(
        config, wrkslots_cli._as_mapping(
            wrkslots_cli._read_json(journals[0], "eden create journal"),
            "eden create journal",
        )
    )
    assert fields.phase == "cleanup-failed"
    assert fields.config_dir == str(slot_path / ".eden-state")
    assert fields.mount == str(tmp_path / "eden-mounts" / "agent" / "eden-a")
    assert fields.unit.startswith("edenfs@") and fields.unit.endswith(".service")
    printed = capsys.readouterr().err
    assert fields.config_dir in printed and fields.mount in printed
    # Another daemon was never written to.
    assert daemon.daemon_writes()
    assert all(call[2] == fields.config_dir for call in daemon.daemon_writes())
    assert daemon.mounts[other_config] == {"/other-slot/checkout"}

    # A retry over the journaled failure points at recover, not a bare path.
    with pytest.raises(wrkslots_cli.Refusal, match="recover"):
        wrkslots_cli._cmd_create(_eden_create_args(root))

    daemon.wedged = False
    assert wrkslots_cli._cmd_recover(_recover_args(root)) == 0
    assert not slot_path.exists()
    assert sorted(config.control.glob("CREATE.*.journal")) == []
    assert daemon.mounts[other_config] == {"/other-slot/checkout"}


def test_successful_eden_create_registers_and_clears_its_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0

    state = wrkslots_cli._load_active(config)
    assert [record.slot for record in state.slots] == ["eden-a"]
    assert state.slots[0].checkouts[0].vcs == "eden"
    assert sorted(config.control.glob("CREATE.*.journal")) == []
    assert daemon.daemon_writes() == []


def test_eden_create_writes_slot_buck_settings_for_buck2_projects(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A buck2 project slot gets local settings pinning the daemon slice.

    buck2's daemon resource control would otherwise spawn the daemon
    in buck2.slice, outside the slot slice and its caps. The written
    .bucksettings.local.toml turns resource control off so the daemon
    inherits the slot cgroup. A checkout without .buckconfig gets
    no file.
    """

    root = _eden_project(tmp_path)
    mount = tmp_path / "eden-mounts" / "agent" / "eden-a"
    mount.mkdir(parents=True)
    (mount / ".buckconfig").write_text("[buck2]\n", encoding="utf-8")
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0

    settings = mount / ".bucksettings.local.toml"
    assert settings.read_text(encoding="utf-8") == eden.SLOT_BUCK_SETTINGS
    assert '[resource_control]' in settings.read_text(encoding="utf-8")
    assert 'status = "off"' in settings.read_text(encoding="utf-8")


def test_write_slot_buck_settings_merges_existing_file(tmp_path: Path) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    target = tmp_path / ".bucksettings.local.toml"
    target.write_text(
        '[daemon]\nbuster = "x"\n\n[resource_control]\nstatus = "required"\ninit = "systemd"\n',
        encoding="utf-8",
    )
    assert eden.write_slot_buck_settings(tmp_path) is True
    text = target.read_text(encoding="utf-8")
    assert 'buster = "x"' in text
    assert 'status = "off"' in text
    assert 'status = "required"' not in text
    assert 'init = "systemd"' in text
    target.write_text("[daemon]\n", encoding="utf-8")
    assert eden.write_slot_buck_settings(tmp_path) is True
    text = target.read_text(encoding="utf-8")
    assert text.startswith("[daemon]\n")
    assert '[resource_control]\nstatus = "off"' in text


def test_write_slot_buck_settings_never_follows_symlink(tmp_path: Path) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    elsewhere = tmp_path / "elsewhere.toml"
    elsewhere.write_text('[resource_control]\nstatus = "off"\n', encoding="utf-8")
    (tmp_path / ".bucksettings.local.toml").symlink_to(elsewhere)
    # Enforcement already intact through the link: skip, never write.
    assert eden.write_slot_buck_settings(tmp_path) is True
    assert elsewhere.read_text(encoding="utf-8") == (
        '[resource_control]\nstatus = "off"\n'
    )
    assert (tmp_path / ".bucksettings.local.toml").is_symlink()


def test_write_slot_buck_settings_refuses_symlink_without_off(
    tmp_path: Path,
) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    elsewhere = tmp_path / "elsewhere.toml"
    elsewhere.write_text('[resource_control]\nstatus = "on"\n', encoding="utf-8")
    (tmp_path / ".bucksettings.local.toml").symlink_to(elsewhere)
    with pytest.raises(eden.EdenError, match="symlink"):
        eden.write_slot_buck_settings(tmp_path)
    assert elsewhere.read_text(encoding="utf-8") == (
        '[resource_control]\nstatus = "on"\n'
    )


def test_write_slot_buck_settings_commented_header(tmp_path: Path) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    target = tmp_path / ".bucksettings.local.toml"
    target.write_text(
        '[resource_control] # daemon control\nstatus = "on" # keep in slice\n',
        encoding="utf-8",
    )
    assert eden.write_slot_buck_settings(tmp_path) is True
    text = target.read_text(encoding="utf-8")
    assert text.count("[resource_control]") == 1
    assert 'status = "off" # keep in slice' in text
    assert "# daemon control" in text


def test_write_slot_buck_settings_header_at_eof(tmp_path: Path) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    target = tmp_path / ".bucksettings.local.toml"
    target.write_text("[resource_control]", encoding="utf-8")
    assert eden.write_slot_buck_settings(tmp_path) is True
    assert target.read_text(encoding="utf-8") == (
        '[resource_control]\nstatus = "off"\n'
    )


def test_write_slot_buck_settings_oversized_refuses_intact(
    tmp_path: Path,
) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    target = tmp_path / ".bucksettings.local.toml"
    original = "# pad\n" * 200_000
    target.write_text(original, encoding="utf-8")
    with pytest.raises(eden.EdenError, match="merge limit"):
        eden.write_slot_buck_settings(tmp_path)
    assert target.read_text(encoding="utf-8") == original


def test_write_slot_buck_settings_invalid_toml_refuses(
    tmp_path: Path,
) -> None:
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    target = tmp_path / ".bucksettings.local.toml"
    target.write_text("[resource_control\nstatus = ", encoding="utf-8")
    with pytest.raises(eden.EdenError, match="not valid TOML"):
        eden.write_slot_buck_settings(tmp_path)
    assert target.read_text(encoding="utf-8") == "[resource_control\nstatus = "


def test_write_slot_buck_settings_skips_non_buck2_checkouts(tmp_path: Path) -> None:
    assert eden.write_slot_buck_settings(tmp_path) is False
    assert not (tmp_path / ".bucksettings.local.toml").exists()
    (tmp_path / ".buckconfig").write_text("", encoding="utf-8")
    assert eden.write_slot_buck_settings(tmp_path) is True
    assert (tmp_path / ".bucksettings.local.toml").read_text(
        encoding="utf-8"
    ) == eden.SLOT_BUCK_SETTINGS


def test_eden_create_counts_mounted_clones_with_only_unmanaged_instances(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Only unmanaged instances run: their mounts still hold the cap.

    The default instance (home and real-path spellings) and another
    tool's instance are never invoked (#2313); the mount table shows
    three of their checkouts, so at cap 4 the first create fits and
    the second refuses naming all four.
    """

    root = _eden_project(tmp_path)
    config_path = root / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text().replace("eden_host_cap: 10", "eden_host_cap: 4")
    )
    daemon = _StubEdenDaemon([])
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    unmanaged_only = _HOST_CMDLINES[:3]
    table = tuple(
        _eden_mount(f"/data/users/u/adhoc-{index}", f"0:{400 + index}")
        for index in range(3)
    )
    real = wrkslots_cli._eden_cap_report
    monkeypatch.setattr(
        wrkslots_cli,
        "_eden_cap_report",
        lambda config, **_kw: real(config, cmdlines=unmanaged_only, host_mounts=table),
    )

    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0

    config = wrkslots_cli._load_config(str(root), "node-a")
    assert [record.slot for record in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    with pytest.raises(
        wrkslots_cli.Refusal, match="4 outer checkout"
    ):
        wrkslots_cli._cmd_create(
            _eden_create_args(root, slot="eden-b", agent="agent-eden-b", task="task-2")
        )
    listed = sorted({call[2] for call in daemon.calls if call[3:4] == ("list",)})
    slot_state = str(wrkslots_cli._slot_directory(config, "eden-a", "agent") / ".eden-state")
    assert listed == [slot_state]


# ------------------- absent-batch journal release (#1554)


def test_replayed_absent_batch_journal_disposes_an_eden_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A journal left by a refused apply replays to completion (#1554A2)."""
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    _write_row(config, record)
    input_path = root / "absent-validate-rows.json"
    input_path.write_text(
        json.dumps(
            {
                "schema": 1,
                "rows": [
                    {
                        "machine": "node-a",
                        "slot": record.slot,
                        "generation": record.generation,
                        "record_sha256": wrkslots_cli._record_sha256(record),
                    }
                ],
            }
        )
    )
    monkeypatch.setattr(wrkslots_cli, "_short_hostname", lambda: "node-a")
    monkeypatch.setattr(wrkslots_cli, "_absent_validate_process_snapshot", lambda: ())
    monkeypatch.setattr(
        wrkslots_cli, "_absent_validate_privileged_path_match", lambda *_a, **_k: None
    )
    monkeypatch.setattr(wrkslots_cli, "_user_systemd_snapshot", lambda: ())
    # The journal a refused apply leaves behind, byte for byte.
    input_sha256, requested = wrkslots_cli._read_absent_validate_rows_input(
        config, str(input_path)
    )
    planned = wrkslots_cli._plan_absent_validate_rows(config, requested)
    coordinator = wrkslots_cli._read_process_identity(os.getpid())
    journal = wrkslots_cli._absent_validate_batch_journal(
        config, input_sha256, planned, coordinator
    )
    wrkslots_cli._write_journal(config, journal)
    journal_path = wrkslots_cli._journal_path(config)
    assert journal_path.exists()

    assert wrkslots_cli._cmd_recover_absent_validate_rows(
        _absent_args(root, input_path, apply=True)
    ) == 0

    assert "outcome=recovered" in capsys.readouterr().out
    assert not journal_path.exists()
    assert wrkslots_cli._load_active(config).slots == ()
    assert [row["slot"] for row in wrkslots_cli._load_archive(config).records] == [
        "edenstuck"
    ]

def test_refused_fresh_apply_releases_its_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    _write_row(config, record)
    input_path = root / "absent-validate-rows.json"
    input_path.write_text(
        json.dumps(
            {
                "schema": 1,
                "rows": [
                    {
                        "machine": "node-a",
                        "slot": record.slot,
                        "generation": record.generation,
                        "record_sha256": wrkslots_cli._record_sha256(record),
                    }
                ],
            }
        )
    )
    monkeypatch.setattr(wrkslots_cli, "_short_hostname", lambda: "node-a")
    monkeypatch.setattr(wrkslots_cli, "_absent_validate_process_snapshot", lambda: ())
    monkeypatch.setattr(
        wrkslots_cli, "_absent_validate_privileged_path_match", lambda *_a, **_k: None
    )
    monkeypatch.setattr(wrkslots_cli, "_user_systemd_snapshot", lambda: ())

    def refused(*_args: object, **_kwargs: object) -> tuple[object, ...]:
        raise wrkslots_cli.Refusal("nothing was written")

    monkeypatch.setattr(wrkslots_cli, "_recover_absent_validate_rows", refused)
    with pytest.raises(wrkslots_cli.Refusal, match="nothing was written"):
        wrkslots_cli._cmd_recover_absent_validate_rows(
            _absent_args(root, input_path, apply=True)
        )
    assert not wrkslots_cli._journal_path(config).exists()
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["edenstuck"]


# ------------------------------- Eden validate remove flow (#1554B)


class _StubEdenRemoval:
    """Stubbed eden/sl runner for removal: one live mount, clean tree."""

    def __init__(self, mount: Path) -> None:
        self.mount = str(mount)
        self.calls: list[tuple[str, ...]] = []
        self.live = True

    def _classify(
        self, argv: Sequence[str], head: str
    ) -> tuple[int, str, str] | None:
        """The one-node store this stub always implied (#3187).

        Every ``sl log`` used to answer with the head, which the
        per-node queries read as its own successor, its description
        and a public node. The batched queries need that stated per
        node, since a bare hash isn't a row any of them can use.
        """

        requested = _present_nodes(argv)
        return _classify_store_response(
            argv,
            descriptions={node: head for node in requested},
            successors={node: (node,) for node in requested},
            public_nodes=tuple(requested),
        )

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        _fail_on_default_instance(argv)
        self.calls.append(tuple(argv))
        if argv[0] == "sl":
            if "status" in argv:
                return (0, "", "")
            if "id" in argv:
                # Real Sapling prints the 12-char short hash (#2827).
                return (0, REV[:12], "")
            classified = self._classify(argv, REV)
            if classified is not None:
                return classified
            return (0, REV, "")
        rest = list(argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:])
        if rest[:1] == ["info"]:
            return (
                0,
                json.dumps(
                    {
                        "mount": self.mount,
                        "state_dir": "/state",
                        "backing_repo": "/backing/repo",
                        "checked_out_revision": REV,
                    }
                ),
                "",
            )
        if rest[:2] == ["redirect", "list"]:
            return (0, "[]", "")
        if rest[:1] == ["du"] or "du" in argv:
            return (0, '{"orphaned_redirections": 0}', "")
        if rest[:1] == ["remove"]:
            self.live = False
            shutil.rmtree(self.mount, ignore_errors=True)
            return (0, "", "")
        if rest[:1] == ["list"]:
            return (0, f"{self.mount}\n" if self.live else "", "")
        return (0, "", "")


def test_remove_of_an_eden_validate_slot_uses_no_git(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    dead_owner = dataclasses.replace(
        wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
    )
    record = dataclasses.replace(record, owner=dead_owner)
    _write_row(config, record)
    slot_path = wrkslots_cli._slot_directory(config, "edenstuck", "validate")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir()
    (slot_path / "buck-out-target").mkdir()
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "edenstuck",
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
        == 0
    )

    assert wrkslots_cli._load_active(config).slots == ()
    assert [row["slot"] for row in wrkslots_cli._load_archive(config).records] == [
        "edenstuck"
    ]
    assert not slot_path.exists()
    config_dir = str(slot_path / ".eden-state")
    assert ("eden", "--config-dir", config_dir, "remove", "-y", str(mount)) in daemon.calls
    assert ("eden", "--config-dir", config_dir, "stop") in daemon.calls


class _StubEdenSalvage(_StubEdenRemoval):
    """_StubEdenRemoval with a moved revision and optional dirt."""

    def __init__(
        self, mount: Path, *, status: str = "",
        parents: dict[str, tuple[bytes, str]] | None = None,
    ) -> None:
        super().__init__(mount)
        self.status_text = status
        self.parents = parents or {}
        # The mount is a Sapling repo: model its store so the
        # verification clone's isolation proof has a source store.
        store = mount / ".hg" / "store"
        store.mkdir(parents=True, exist_ok=True)
        (store / "00changelog.i").write_bytes(b"source store\n")

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        if argv[0] == "eden" and "info" in argv:
            self.calls.append(tuple(argv))
            return (
                0,
                json.dumps(
                    {
                        "mount": str(self.mount),
                        "state_dir": "/state",
                        "backing_repo": "/backing/repo",
                        # The checkout moved to b… while Eden's
                        # checked-out revision stayed at the base
                        # (#3372); Sapling below answers b… for `.`.
                        "checked_out_revision": REV,
                        "working_copy_parent": "b" * 40,
                    }
                ),
                "",
            )
        if argv[0] == "sl":
            self.calls.append(tuple(argv))
            if "clone" in argv or "init" in argv:
                # Model a real clone/init: the scratch gets its
                # own store, sharing no inode with the source.
                dest = Path(argv[-1])
                store = dest / ".hg" / "store"
                store.mkdir(parents=True, exist_ok=True)
                (store / "00changelog.i").write_bytes(b"scratch store\n")
                return (0, "", "")
            if "status" in argv:
                if "--print0" in argv:
                    return (0, self.status_text.replace("\n", "\x00"), "")
                return (0, self.status_text, "")
            if "files" in argv:
                # Real Sapling, probed for #3187: records come back
                # sorted by path, a directory expands to its files,
                # and a missing path among good ones still returns 0
                # with the complaint on stderr. Alone, it returns 1.
                requested = [
                    item.removeprefix("path:")
                    for item in argv[list(argv).index("--") + 1:]
                ]
                found: dict[str, tuple[bytes, str]] = {}
                missing = []
                for path in requested:
                    children = {
                        name: value for name, value in self.parents.items()
                        if name == path or name.startswith(path + "/")
                    }
                    if children:
                        found.update(children)
                    else:
                        missing.append(path)
                return (
                    0 if found else 1,
                    "".join(
                        f"{len(data):10d} {flag} {path}\x00"
                        for path, (data, flag) in sorted(found.items())
                    ),
                    "\n".join(
                        f"{path}: no such file in rev" for path in missing
                    ),
                )
            if "diff" in argv and self.parents:
                return (0, "", "")
            if "id" in argv:
                return (0, ("b" * 40)[:12], "")
            if "log" in argv:
                classified = self._classify(argv, "b" * 40)
                if classified is not None:
                    return classified
                return (0, "b" * 40, "")
            return (0, REV, "")
        return super().__call__(argv)

    def run_bytes(
        self, argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        self.calls.append(tuple(argv))
        assert "cat" in argv, argv
        path = argv[-1].removeprefix("path:")
        if path not in self.parents:
            return (1, 0, f"{path}: no such file in rev")
        data = self.parents[path][0]
        sink(data[:limit])
        return (0, min(len(data), limit + 1), "")


def _eden_agent_row(
    config: wrkslots_cli.Config, tmp_path: Path
) -> tuple[wrkslots_cli.ActiveRecord, Path]:
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir()
    record = wrkslots_cli.ActiveRecord(
        slot="eden-a",
        agent="agent-eden-a",
        task="task-1",
        purpose="testing",
        slot_type="agent",
        machine="node-a",
        generation=1,
        created_at="2026-11-15T00:00:00Z",
        heartbeat_at="2026-11-15T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=dataclasses.replace(
            wrkslots_cli._read_process_identity(os.getpid()),
            pid=2_147_483_647,
        ),
        coordinator_lease=wrkslots_cli._read_process_identity(os.getpid()),
        coordinator_recovery_note=None,
        handoff=wrkslots_cli.Handoff(
            recorded_at="2026-11-15T00:00:00Z",
            validation=("eden remove focused tests",),
            limitations=(),
            continuation="done",
        ),
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path=mount.relative_to(config.root).as_posix(),
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )
    _write_row(config, record)
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0]),
        eden.DraftLedger(
            slot="eden-a",
            checkout="main",
            generation=1,
            nodes=(),
            captured_at="2026-11-15T00:00:00Z",
            last_error=None,
        ),
    )
    return record, mount


def test_eden_remove_clean_same_revision_skips_salvage(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#2827: sl id's short hash must not trigger salvage.

    The stub returns the real 12-char id; the full-node compare
    sees the recorded revision, so remove proceeds with no bundle.
    """
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "eden-a",
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
                "--coordinator-authorized",
            ]
        )
        == 0
    )
    assert wrkslots_cli._load_active(config).slots == ()
    assert not any("bundle" in argv for argv in daemon.calls)
    assert not any("export" in argv for argv in daemon.calls)


class _LockRecordingRunner:
    """One stub runner, with the lock state of every call (#3187)."""

    def __init__(self, daemon: _StubEdenRemoval) -> None:
        self.daemon = daemon
        self.calls: list[tuple[tuple[str, ...], bool]] = []

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        self.calls.append((tuple(argv), wrkslots_cli._MUTATION_LOCKS_HELD.get()))
        return self.daemon(argv)

    def run_bytes(
        self, argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        self.calls.append((tuple(argv), wrkslots_cli._MUTATION_LOCKS_HELD.get()))
        run_bytes = getattr(self.daemon, "run_bytes", None)
        assert run_bytes is not None, f"bytes call without a stub: {argv}"
        return cast("tuple[int, int, str]", run_bytes(argv, limit, sink))

    def locked(self) -> list[tuple[str, ...]]:
        return [argv for argv, locked in self.calls if locked]

    def enumerations(self) -> list[bool]:
        # One enumeration runs two status forms and the clean check
        # a third, so ``--copies`` is the call only an enumeration
        # makes, and counting status would prove nothing exact.
        return [locked for argv, locked in self.calls if "--copies" in argv]


def _capture_finish_contexts(
    monkeypatch: pytest.MonkeyPatch,
) -> list[tuple[wrkslots_cli.ActiveRecord, wrkslots_cli._FinishContext]]:
    seen: list[tuple[wrkslots_cli.ActiveRecord, wrkslots_cli._FinishContext]] = []
    real = wrkslots_cli._begin_finish

    def recording(*args: object, **kwargs: object) -> object:
        seen.append(
            (
                cast("wrkslots_cli.ActiveRecord", args[2]),
                cast("wrkslots_cli._FinishContext", args[3]),
            )
        )
        return real(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", recording)
    return seen


def _remove_eden_a(root: Path, *extra: str) -> int:
    return wrkslots_cli.main(
        [
            "--project-root", str(root),
            "remove", "eden-a",
            "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1",
            "--coordinator-authorized",
            *extra,
        ]
    )


def test_clean_removal_enumerates_once_before_the_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: the plan keeps the clean manifest.

    A clean removal enumerated four times, because a clean
    checkout made no salvage proof and each later phase started
    again. Salvage reads the plan, and slice 3b defers the finish,
    which leaves two: the pre-lock pass and the full re-proof
    immediately before ``eden remove``, neither under the locks.
    This test counts enumerations directly,
    so a later refactor that reintroduces a pass fails loudly, and
    it records the lock state beside each one because the total
    alone wouldn't say where the remaining passes run.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    # Finish never recorded a handoff, so reclaim evidence
    # synthesizes one between the pre-lock pass and the finish.
    # That's the removal whose durable evidence the plan feeds, and
    # the one a digest that can't follow its own record would lose.
    record = dataclasses.replace(record, handoff=None)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    runner = _LockRecordingRunner(_StubEdenRemoval(mount))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    seen = _capture_finish_contexts(monkeypatch)

    assert _remove_eden_a(root) == 0

    assert runner.enumerations() == [False, False]
    assert runner.locked() == []
    assert wrkslots_cli._load_active(config).slots == ()
    archived = wrkslots_cli._load_archive(config).records
    assert [row["slot"] for row in archived] == ["eden-a"]
    validation = cast("list[str]", archived[0]["validation"])
    assert any(
        "enumerated clean and accounted before the locks" in line
        for line in validation
    ), validation
    assert len(seen) == 1
    finished, context = seen[0]
    assert finished.handoff is not None  # the synthesized evidence
    plan = context.eden_plan
    assert plan is not None and plan.covers(finished)
    assert len(plan.checkouts) == 1
    planned = plan.checkouts[0]
    assert (planned.checkout_name, planned.mount_state, planned.head) == (
        "main", "mounted", REV,
    )
    assert planned.proof is None
    assert planned.manifest is not None and not planned.manifest.needed
    assert context.eden_salvage == ()


def test_salvaged_removal_carries_its_proof_in_the_plan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: a moved revision's proof rides in the plan.

    Slice 3a didn't improve the count here, since a proof already
    spared salvage its enumeration; deferral takes reclaim's
    locked pass away and leaves the pre-lock salvage and the
    unlocked full read-back.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    runner = _LockRecordingRunner(_StubEdenSalvage(mount))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    seen = _capture_finish_contexts(monkeypatch)

    assert _remove_eden_a(root) == 0

    assert runner.enumerations() == [False, False]
    assert runner.locked() == []
    assert len(seen) == 1
    finished, context = seen[0]
    plan = context.eden_plan
    assert plan is not None and plan.covers(finished)
    planned = plan.checkouts[0]
    assert planned.head == "b" * 40
    assert planned.manifest is not None and planned.manifest.needed
    assert planned.proof is not None
    assert context.eden_salvage == (planned.proof,)
    assert planned.proof.manifest is planned.manifest


def test_a_plan_for_another_record_keeps_the_old_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: a mismatched digest trusts nothing.

    The pre-lock pass salvaged this dirty checkout for real, so a
    plan read by checkout name would carry that proof straight
    through. The digest says the record isn't the one that pass
    read, salvage falls back to enumerating under the locks on
    the locked route, and a checkout needing salvage there
    refuses exactly as it did before the plan existed.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    (mount / "notes.txt").write_text("untracked\n")
    runner = _LockRecordingRunner(_StubEdenSalvage(mount, status="? notes.txt\n"))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    real = wrkslots_cli._eden_salvage_before_locks

    def mismatched(*args: object, **kwargs: object) -> object:
        plan = real(*args, **kwargs)  # type: ignore[arg-type]
        assert plan is not None and plan.checkouts[0].proof is not None
        return dataclasses.replace(plan, record_sha256="0" * 64)

    monkeypatch.setattr(wrkslots_cli, "_eden_salvage_before_locks", mismatched)
    args = _cli_args(
        root, "remove", "eden-a",
        "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        "--coordinator-authorized",
        "--no-lock-budget",
    )
    with pytest.raises(
        wrkslots_cli.Refusal, match="no Eden salvage runs under the locks"
    ):
        args.handler(args)

    assert runner.enumerations() == [False, True]
    assert mount.is_dir()
    assert [item.slot for item in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    assert wrkslots_cli._outstanding_journals(config) == []
    # The archive the pre-lock pass really made is still there; the
    # refusal is about which record it proves something for.
    assert len(list(config.control.rglob("wrkslots-salvage/**/receipt.json"))) == 1


def test_a_checkout_the_plan_does_not_name_enumerates_again(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: coverage is per checkout, not per removal.

    This plan binds to the record exactly and simply doesn't name
    its one checkout, which is the shape a route that skipped a
    checkout would leave. Salvage enumerates it on the old path,
    so the clean removal is back to four enumerations, and the
    evidence doesn't claim a pre-lock reading nobody took.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    record = dataclasses.replace(record, handoff=None)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    runner = _LockRecordingRunner(_StubEdenRemoval(mount))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    real = wrkslots_cli._eden_salvage_before_locks

    def uncovered(*args: object, **kwargs: object) -> object:
        plan = real(*args, **kwargs)  # type: ignore[arg-type]
        assert plan is not None and len(plan.checkouts) == 1
        return dataclasses.replace(plan, checkouts=())

    monkeypatch.setattr(wrkslots_cli, "_eden_salvage_before_locks", uncovered)

    assert _remove_eden_a(root, "--no-lock-budget") == 0

    assert runner.enumerations() == [False, True, True, True]
    validation = cast(
        "list[str]", wrkslots_cli._load_archive(config).records[0]["validation"]
    )
    assert any("enumerated clean and accounted (" in line for line in validation)
    assert not any("before the locks" in line for line in validation)


def test_a_prepared_fallback_still_salvages_lock_free(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: an uncovered checkout keeps the old route.

    On the locked route that means a refusal, which another test
    pins. Here the plan names no checkout and the removal prepares
    lock-free, so the fallback enumerates and salvages where it
    always did, and the proof it makes reaches the finish beside a
    plan that doesn't hold it. The deferral slice has to reconcile
    those two sets rather than trust ``covers()`` alone.
    """

    if wrkslots_cli._lsof_executable() is None:
        pytest.skip("the prepared route needs lsof")
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    (mount / "notes.txt").write_text("untracked\n")
    runner = _LockRecordingRunner(_StubEdenSalvage(mount, status="? notes.txt\n"))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    real_plan = wrkslots_cli._eden_salvage_before_locks
    salvage_lock_states: list[bool] = []
    real_salvage = wrkslots_cli._salvage_eden_checkout

    def recording_salvage(*args: object, **kwargs: object) -> object:
        salvage_lock_states.append(wrkslots_cli._MUTATION_LOCKS_HELD.get())
        return real_salvage(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_salvage_eden_checkout", recording_salvage)

    def uncovered(*args: object, **kwargs: object) -> object:
        plan = real_plan(*args, **kwargs)  # type: ignore[arg-type]
        assert plan is not None and plan.checkouts[0].proof is not None
        return dataclasses.replace(plan, checkouts=())

    monkeypatch.setattr(wrkslots_cli, "_eden_salvage_before_locks", uncovered)
    prepared: list[bool] = []
    real_prepare = wrkslots_cli._prepare_retirement_removal

    def recording_prepare(*args: object, **kwargs: object) -> object:
        result = real_prepare(*args, **kwargs)  # type: ignore[arg-type]
        prepared.append(result is not None)
        return result

    monkeypatch.setattr(
        wrkslots_cli, "_prepare_retirement_removal", recording_prepare
    )
    seen = _capture_finish_contexts(monkeypatch)

    assert _remove_eden_a(root) == 0

    assert prepared == [True]
    # The pre-lock salvage, then the fallback's own, both unlocked;
    # The plan doesn't reconcile, so this route stays inline.
    assert salvage_lock_states == [False, False]
    assert runner.enumerations() == [False, False, True, True]
    finished, context = seen[0]
    plan = context.eden_plan
    assert plan is not None and plan.covers(finished)
    assert plan.checkout("main") is None
    assert len(context.eden_salvage) == 1
    assert wrkslots_cli._load_active(config).slots == ()


def test_reclaim_evidence_refreshes_only_its_own_handoff(
    tmp_path: Path,
) -> None:
    """#3187 slice 3a: provenance comes from the events, not the shape.

    Finish and recover-unbound-owner build the same continuation
    reclaim does, take their validation from the caller, and allow
    no limitations, so the exact-shape handoff below could be any
    of the three. Only the action that last changed it says which,
    which is why an identical owner handoff stays untouched here
    while reclaim's own refreshes -- including across a
    supersession, which moves the generation and keeps the handoff.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    base, _mount = _eden_agent_row(config, tmp_path)
    clean = (
        "checkout main: eden checkout enumerated clean and accounted "
        "before the locks",
    )
    handoff = wrkslots_cli.Handoff(
        recorded_at="2026-11-15T00:00:00Z",
        validation=clean,
        limitations=(),
        continuation=(
            "wrkslots remove eden-a --coordinator-pid "
            "<current-coordinator-pid> --expected-generation 1"
        ),
    )
    record = dataclasses.replace(base, handoff=handoff)
    salvaged = (
        "checkout main: eden salvage archive /archives/new digest "
        + "c" * 64
        + " files 1 drafts 0",
    )
    admission = wrkslots_cli._RemovalAdmission(
        age=120.0, expired=True, owner_state="dead", detail="",
        live_validate_owner=False, owner_consent=None, owner_release=None,
        consent_liveness=None, attested_stop=None,
        attested_never_started=None, dead_liveness_detail=None,
        owner_unrecorded=False,
    )

    def event(action: str, row: wrkslots_cli.ActiveRecord) -> dict[str, object]:
        return {
            "kind": "active-state-recorded",
            "payload": {
                "action": action,
                "slot": row.slot,
                "record": wrkslots_cli._record_to_obj(row),
            },
        }

    def write(
        row: wrkslots_cli.ActiveRecord,
        evidence: tuple[str, ...],
        events: Sequence[dict[str, object]],
    ) -> tuple[wrkslots_cli.ActiveRecord, dict[str, object]] | None:
        return wrkslots_cli._reclaim_evidence_write(
            row, admission,
            coordinator=base.coordinator_lease,
            coordinator_authorized=True,
            salvage=(), evidence=evidence,
            stale_image=None, stale_holders=(),
            prior_events=events,
        )

    # The trap: this handoff has reclaim's exact shape, and the
    # events say finish recorded it.
    assert write(record, salvaged, [event("handoff-recorded", record)]) is None
    assert write(record, salvaged, []) is None
    imported: dict[str, object] = {
        "kind": "state-imported",
        "payload": {
            "active": {"slots": [wrkslots_cli._record_to_obj(record)]}
        },
    }
    assert write(record, salvaged, [imported]) is None

    own = [event("reclaim-evidence-recorded", record)]
    refreshed = write(record, salvaged, own)
    assert refreshed is not None
    assert refreshed[0].handoff is not None
    assert refreshed[0].handoff.validation == salvaged
    # An unchanged rerun writes no event for a new timestamp alone,
    # and an older salvage digest is just different evidence.
    assert write(record, clean, own) is None
    older = dataclasses.replace(
        record,
        handoff=dataclasses.replace(
            handoff,
            validation=(
                "checkout main: eden salvage archive /archives/old digest "
                + "d" * 64
                + " files 1 drafts 0",
            ),
        ),
    )
    again = write(older, salvaged, [event("reclaim-evidence-recorded", older)])
    assert again is not None and again[0].handoff is not None
    assert again[0].handoff.validation == salvaged

    superseded = dataclasses.replace(record, generation=2)
    moved = write(
        superseded, salvaged,
        [*own, event("handoff-superseded", superseded)],
    )
    assert moved is not None and moved[0].handoff is not None
    assert moved[0].handoff.continuation.endswith("--expected-generation 2")
    recovered = dataclasses.replace(
        record,
        handoff=dataclasses.replace(handoff, validation=("recovery note",)),
    )
    assert write(
        recovered, salvaged,
        [*own, event("owner-recovery-recorded", recovered)],
    ) is None
    # Nor one carrying accounting reclaim never synthesizes, even
    # where an event names reclaim as its writer.
    discarding = dataclasses.replace(
        record,
        handoff=dataclasses.replace(handoff, discarded_unaccounted=("e" * 40,)),
    )
    assert write(
        discarding, salvaged,
        [event("reclaim-evidence-recorded", discarding)],
    ) is None


def test_the_plan_rebinds_only_to_the_evidence_record_it_is_given(
    tmp_path: Path,
) -> None:
    """#3187 slice 3a: the caller names its write; a diff can't.

    ``None`` is the no-write fact, so there's no record for the
    helper to compare and no handoff change elsewhere in the
    removal can rebind the plan. A refreshed handoff rebinds like
    a synthesized one, which a ``None``-to-non-``None`` tightening
    would have rejected.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, _mount = _eden_agent_row(config, tmp_path)
    plan = wrkslots_cli._EdenRemovalPlan(wrkslots_cli._record_sha256(record), ())
    assert wrkslots_cli._eden_plan_after_reclaim_evidence(plan, record, None) == plan

    refreshed = dataclasses.replace(
        record,
        handoff=wrkslots_cli.Handoff(
            recorded_at="2026-11-16T00:00:00Z",
            validation=("this attempt salvaged it",),
            limitations=(),
            continuation="done",
        ),
    )
    rebound = wrkslots_cli._eden_plan_after_reclaim_evidence(
        plan, record, refreshed
    )
    assert rebound is not None and rebound.covers(refreshed)
    assert not rebound.covers(record)
    # Even the caller's record must differ in the handoff alone.
    assert wrkslots_cli._eden_plan_after_reclaim_evidence(
        plan, record,
        dataclasses.replace(refreshed, heartbeat_at="2026-11-16T00:00:00Z"),
    ) is None
    # And a plan that didn't cover the judged record stays dropped.
    changed = dataclasses.replace(record, heartbeat_at="2026-11-16T00:00:00Z")
    assert wrkslots_cli._eden_plan_after_reclaim_evidence(
        plan, changed, None
    ) is None


def test_a_not_mounted_checkout_rides_in_the_plan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3a: not-mounted is a reading, not an omission.

    Salvage doesn't probe the mount again or enumerate anything,
    the durable evidence says the reading ran before the locks, and
    the fresh removal still refuses before any journal -- by name
    in the locked phase now, where the handoff tail's daemon check
    used to refuse it.
    """

    class _NotMounted(_StubEdenRemoval):
        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            rest = list(
                argv[3:] if len(argv) > 2 and argv[1] == "--config-dir"
                else argv[1:]
            )
            if rest[:1] == ["list"]:
                self.calls.append(tuple(argv))
                return (0, f"{self.mount} (not mounted)\n", "")
            if rest[:1] == ["info"]:
                self.calls.append(tuple(argv))
                return (1, "", "daemon down")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    record = dataclasses.replace(record, handoff=None)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    runner = _LockRecordingRunner(_NotMounted(mount))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    seen = _capture_finish_contexts(monkeypatch)
    args = _cli_args(
        root, "remove", "eden-a",
        "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="is not mounted"):
        args.handler(args)

    assert runner.enumerations() == []
    assert len(seen) == 1
    finished, context = seen[0]
    plan = context.eden_plan
    assert plan is not None and plan.covers(finished)
    planned = plan.checkouts[0]
    assert (planned.checkout_name, planned.mount_state, planned.head) == (
        "main", "not-mounted", REV,
    )
    assert planned.manifest is None and planned.proof is None
    assert finished.handoff is not None
    assert any(
        "not mounted (eden list, before the locks)" in line
        for line in finished.handoff.validation
    ), finished.handoff.validation
    assert wrkslots_cli._outstanding_journals(config) == []


def test_eden_remove_moved_revision_salvages_before_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#2824: a moved revision salvages lock-free, then removes.

    The archive receipt exists before the first global lock is
    taken, so no Sapling salvage work runs under the locks (#2827).
    """
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenSalvage(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    receipts_at_lock: list[int] = []
    real_locks = wrkslots_cli._mutation_locks

    def recording_locks(*args: object, **kwargs: object) -> object:
        receipts_at_lock.append(
            len(list(config.control.rglob("wrkslots-salvage/**/receipt.json")))
        )
        return real_locks(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_mutation_locks", recording_locks)
    args = _cli_args(
        root,
        "remove",
        "eden-a",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--coordinator-authorized",
    )
    assert args.handler(args) == 0

    assert wrkslots_cli._load_active(config).slots == ()
    assert receipts_at_lock and receipts_at_lock[0] == 1
    receipts = list(config.control.rglob("wrkslots-salvage/**/receipt.json"))
    assert len(receipts) == 1
    receipt = json.loads(receipts[0].read_text())
    assert receipt["source_revision"] == "b" * 40
    assert receipt["result"] == "verified"
    assert receipt["bundle"] is None
    sl_calls = [argv for argv in daemon.calls if argv and argv[0] == "sl"]
    assert sl_calls and all(
        "extensions.commitcloud=!" in argv for argv in sl_calls
    )


def test_eden_remove_dirty_salvages_and_unauthorized_refuses_naming_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    (mount / "notes.txt").write_text("untracked\n")
    daemon = _StubEdenSalvage(mount, status="? notes.txt\n")
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    unauthorized = _cli_args(
        root,
        "remove",
        "eden-a",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="notes.txt"):
        unauthorized.handler(unauthorized)
    assert [item.slot for item in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    assert list(config.control.rglob("wrkslots-salvage/**/receipt.json")) == []

    args = _cli_args(
        root,
        "remove",
        "eden-a",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--coordinator-authorized",
    )
    assert args.handler(args) == 0
    assert wrkslots_cli._load_active(config).slots == ()
    receipts = list(config.control.rglob("wrkslots-salvage/**/receipt.json"))
    assert len(receipts) == 1
    assert (receipts[0].parent / "files" / "notes.txt").read_text() == "untracked\n"


def test_removal_argv_never_lists_the_revision(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    # #3187: a dirty, a removed and a missing tracked file, plus a
    # provisioned path exclusions drop, judged by the whole argv
    # set. Asserting the set matters more than one absence, since a
    # future call could reintroduce the revision listing under
    # another name.
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    (mount / "a.txt").write_text("working\n")
    (mount / "prov.txt").write_text("prov\n")
    record = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(
                record.checkouts[0],
                provisioned=(
                    wrkslots_cli.ProvisionedPath(
                        path="prov.txt", kind="file",
                        sha256=hashlib.sha256(b"prov\n").hexdigest(),
                    ),
                ),
            ),
        ),
    )
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    daemon = _StubEdenSalvage(
        mount,
        status="M a.txt\nR b.txt\n! c.txt\nM prov.txt\n",
        parents={
            "a.txt": (b"parent a\n", " "),
            "b.txt": (b"\x00\xffparent b\n", "x"),
            "c.txt": (b"parent c\n", " "),
        },
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", daemon.run_bytes)

    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    assert args.handler(args) == 0
    assert wrkslots_cli._load_active(config).slots == ()

    def subcommand(argv: tuple[str, ...]) -> tuple[str, str]:
        rest = list(argv[1:])
        if argv[0] == "eden" and rest[:1] == ["--config-dir"]:
            rest = rest[2:]
        if argv[0] == "systemctl" and rest[:1] == ["--user"]:
            rest = rest[1:]
        while argv[0] == "sl" and rest[:1] and rest[0] in (
            "--config", "--cwd", "-R"
        ):
            rest = rest[2:]
        return (argv[0], " ".join(rest[:2]) if rest[:1] == ["redirect"] else rest[0])

    commands = {subcommand(argv) for argv in daemon.calls}
    # No clone either (#3187): this stub's diff is empty and it holds
    # no drafts, so the read-back has no patch to import and doesn't
    # clone the backing graph to prove nothing in it.
    assert commands == {
        ("eden", "du"), ("eden", "info"), ("eden", "list"),
        ("eden", "redirect list"), ("eden", "remove"),
        ("eden", "stop"), ("sl", "cat"),
        ("sl", "diff"), ("sl", "files"), ("sl", "log"),
        ("sl", "status"), ("systemctl", "disable"),
        ("systemctl", "is-active"), ("systemctl", "stop"),
    }
    sl_calls = [argv for argv in daemon.calls if argv[0] == "sl"]
    assert sl_calls and all(
        "extensions.commitcloud=!" in argv for argv in sl_calls
    )
    assert not any("manifest" in argv for argv in daemon.calls)
    assert not any(
        "bundle" in argv and "--all" in argv for argv in daemon.calls
    )
    for argv in sl_calls:
        if subcommand(argv)[1] in ("files", "cat"):
            # `files` names 200 paths at a time now (#3187), so
            # everything after `--` has to be a path and the
            # provisioned one can't be among them. `cat` still
            # names exactly one, because its content has no framing.
            paths = argv[argv.index("--") + 1:]
            assert paths and all(item.startswith("path:") for item in paths), argv
            assert "path:prov.txt" not in paths, argv
            if subcommand(argv)[1] == "cat":
                assert len(paths) == 1, argv
    assert {
        argv[-1] for argv in sl_calls if subcommand(argv)[1] == "cat"
    } == {"path:a.txt", "path:b.txt", "path:c.txt"}
    receipts = list(config.control.rglob("wrkslots-salvage/**/receipt.json"))
    assert len(receipts) == 1
    receipt = json.loads(receipts[0].read_text())
    assert [row["path"] for row in receipt["parent_files"]] == [
        "a.txt", "b.txt", "c.txt"
    ]
    assert (receipts[0].parent / "parent" / "b.txt").read_bytes() == (
        b"\x00\xffparent b\n"
    )
    assert receipt["result"] == "verified"


def test_unreadable_modified_parent_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    # #3187: a modified path whose parent can't be read refuses,
    # rather than recording the hole the manifest lookup left.
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    (mount / "a.txt").write_text("working\n")
    daemon = _StubEdenSalvage(mount, status="M a.txt\n")
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", daemon.run_bytes)
    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(
        wrkslots_cli.Refusal, match="parent version of a.txt cannot be read"
    ):
        args.handler(args)
    assert mount.is_dir()
    assert [item.slot for item in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    assert list(config.control.rglob("wrkslots-salvage/**/receipt.json")) == []



def _parent_entry(path: str) -> wrkslots_cli._EdenFileEntry:
    return wrkslots_cli._EdenFileEntry(
        path=path, status="M", kind="file", sha256=None, size=0,
        executable=False, copy_source=None, parent_filenode=None,
        target=None,
    )


def test_parent_files_batch_250_paths_and_refuse_bad_sets(
    tmp_path: Path,
) -> None:
    """250 parents cost two `files` calls and a `cat` a path (#3187).

    The entries run in reverse order while the stub answers sorted,
    as real Sapling does, so parents coming back in entry order
    proves the code maps records by path rather than trusting argv
    order. Recording every argv lets this assert chunk sizes rather
    than only a total. The refusals matter as much as the count,
    because a batched exit code can't carry them: a missing path
    among good ones returns 0, a directory returns its children
    instead of itself, and extras refuse even though real Sapling
    probably can't produce them alone. None of those may reach a
    `cat`, and neither may a huge symlink, whose size is known
    before any content is read now.
    """
    paths = [f"f{index:03d}.txt" for index in reversed(range(250))]
    contents = {path: f"parent {path}\n".encode() for path in paths}
    daemon = _StubEdenSalvage(
        tmp_path / "mount",
        parents={
            path: (contents[path], "x" if path == paths[0] else " ")
            for path in paths
        },
    )
    parents = wrkslots_cli._enumerate_eden_parents(
        daemon, daemon.run_bytes, tmp_path / "mount", "main", REV,
        tuple(_parent_entry(path) for path in paths),
    )
    files_calls = [
        [item.removeprefix("path:") for item in argv[argv.index("--") + 1:]]
        for argv in daemon.calls if "files" in argv
    ]
    cat_calls = [
        argv[-1].removeprefix("path:")
        for argv in daemon.calls if "cat" in argv
    ]
    assert files_calls == [paths[:200], paths[200:]]
    assert cat_calls == paths
    assert [parent.path for parent in parents] == paths
    assert parents[0].executable and not parents[1].executable
    assert parents[3].sha256 == hashlib.sha256(contents[paths[3]]).hexdigest()
    assert parents[3].size == len(contents[paths[3]])

    def refused(
        store: dict[str, tuple[bytes, str]], requested: list[str],
        match: str,
    ) -> None:
        stub = _StubEdenSalvage(tmp_path / "mount", parents=store)
        with pytest.raises(wrkslots_cli.Refusal, match=match):
            wrkslots_cli._enumerate_eden_parents(
                stub, stub.run_bytes, tmp_path / "mount", "main", REV,
                tuple(_parent_entry(path) for path in requested),
            )
        assert not any("cat" in argv for argv in stub.calls), stub.calls

    # Missing among good ones: the stub returns 0, as Sapling does.
    refused(
        {"a.txt": (b"a\n", " "), "c.txt": (b"c\n", " ")},
        ["a.txt", "b.txt", "c.txt"],
        "parent version of b.txt cannot be read.*no such file",
    )
    # A directory expands to its children, so it comes back missing.
    refused(
        {"a.txt": (b"a\n", " "), "d/e.txt": (b"e\n", " ")},
        ["a.txt", "d"],
        "parent version of d cannot be read.*one versioned file",
    )
    # Every size is known first, so a huge symlink reads nothing.
    refused(
        {"a.txt": (b"a\n", " "), "link": (b"x" * 5000, "l")},
        ["a.txt", "link"],
        "5000-byte symlink target",
    )

    # Extras alone, which the stub can't produce and Sapling
    # probably can't either. The set has to match exactly anyway,
    # because a hash assigned to the wrong path is invisible later.
    def extras(argv: Sequence[str]) -> tuple[int, str, str]:
        return (0, "         2   a.txt\x00         2   z.txt\x00", "")

    def no_cat(
        argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        raise AssertionError(f"content was read anyway: {argv}")

    with pytest.raises(wrkslots_cli.Refusal, match="returned z.txt"):
        wrkslots_cli._enumerate_eden_parents(
            extras, no_cat, tmp_path / "mount", "main", REV,
            (_parent_entry("a.txt"),),
        )
    # No changed tracked path asks Sapling nothing at all.
    empty = _StubEdenSalvage(tmp_path / "mount")
    assert wrkslots_cli._enumerate_eden_parents(
        empty, empty.run_bytes, tmp_path / "mount", "main", REV, (),
    ) == ()
    assert empty.calls == []


def test_real_sl_batched_files_missing_and_directory(tmp_path: Path) -> None:
    """Batched `files` against real Sapling's own answers (#3187).

    A stub can only render what the code expects, and this slice
    rests on three things a stub can't prove: a missing path among
    good ones returns 0, a directory expands to its children, and
    records come back sorted rather than in argv order. The awkward
    paths ride along in the same call -- a glob, a leading dash, a
    colon, a space, a symlink and an executable -- since one argv
    now carries them together.
    """
    sl = shutil.which("sl")
    if sl is None:
        pytest.skip("sl is not available")
    home = tmp_path / "home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["HOME"] = str(home)
    repo = tmp_path / "repo"
    (repo / "d").mkdir(parents=True)
    contents = {
        "z.txt": b"z\n", "-dash.txt": b"dash\n", "a:b.txt": b"colon\n",
        "sp ace.txt": b"space\n", "glob*.txt": b"glob\n",
        "d/e.txt": b"e\n", "run.sh": b"#!/bin/sh\n",
    }
    for name, data in contents.items():
        (repo / name).write_bytes(data)
    (repo / "run.sh").chmod(0o755)
    (repo / "link.txt").symlink_to("z.txt")

    def run(*args: str) -> str:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>", *args],
            capture_output=True, text=True, env=env, timeout=60,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    run("init", str(repo))
    run("-R", str(repo), "add", str(repo))
    run("-R", str(repo), "commit", "-m", "base")
    revision = run("-R", str(repo), "log", "-r", ".", "-T", "{node}")

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        result = subprocess.run(
            [sl, *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=env, timeout=60,
        )
        return (result.returncode, result.stdout, result.stderr)

    def bytes_runner(
        argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        result = subprocess.run(
            [sl, *[str(item) for item in argv[1:]]],
            capture_output=True, env=env, timeout=60,
        )
        sink(result.stdout[:limit])
        return (
            result.returncode, min(len(result.stdout), limit + 1),
            result.stderr.decode("utf-8", "replace"),
        )

    order = ["z.txt", "link.txt", "-dash.txt", "a:b.txt", "sp ace.txt",
             "glob*.txt", "run.sh", "d/e.txt"]
    parents = wrkslots_cli._enumerate_eden_parents(
        runner, bytes_runner, repo, "main", revision,
        tuple(_parent_entry(path) for path in order),
    )
    assert [parent.path for parent in parents] == order
    by_path = {parent.path: parent for parent in parents}
    assert by_path["link.txt"].kind == "symlink"
    assert by_path["link.txt"].target == "z.txt"
    assert by_path["run.sh"].executable
    for name, data in contents.items():
        assert by_path[name].sha256 == hashlib.sha256(data).hexdigest(), name

    for requested, match in (
        (["z.txt", "nope.txt"], "parent version of nope.txt cannot be read"),
        (["z.txt", "d"], "parent version of d cannot be read"),
    ):
        with pytest.raises(wrkslots_cli.Refusal, match=match):
            wrkslots_cli._enumerate_eden_parents(
                runner, bytes_runner, repo, "main", revision,
                tuple(_parent_entry(path) for path in requested),
            )


def test_not_mounted_mounts_parsing() -> None:
    stdout = "/m/one\n/m/two (not mounted)\n\n/m/three (not mounted)\n"

    assert eden.not_mounted_mounts(stdout) == ("/m/two", "/m/three")
    assert eden.not_mounted_mounts("/m/one\n") == ()


def test_peer_unmount_order_is_deepest_first_within_the_shared_group() -> None:
    mountinfo = "\n".join(
        [
            "1 0 0:1 / /host/mnt ro shared:14071 - fuse.edenfs edenfs rw",
            "2 0 0:1 / /host/mnt/sub ro shared:14071 - fuse.edenfs edenfs rw",
            "3 0 0:1 / /host/other/deep/nest ro shared:14071 - fuse.edenfs edenfs rw",
            "4 0 0:1 / /host/unrelated ro shared:99 - fuse.edenfs edenfs rw",
            "5 0 0:1 / /host/mnt/plain ro shared:14071 - ext4 /dev/sda rw",
            "6 0 0:1 / /host/mnt ro shared:14071 - fuse.edenfs edenfs rw",
        ]
    )
    entries = slotimage._parse_mount_table(mountinfo)

    order = wrkslots_cli._eden_peer_unmount_order("/host/mnt", entries)

    # #3076: no entry at the mount itself, stacked or not. A plain
    # umount of a live Eden mount met EBUSY; eden remove owns it.
    assert order == ("/host/other/deep/nest", "/host/mnt/sub")
    # Without a shared peer id there are no proven peers.
    bare = slotimage._parse_mount_table(
        "1 0 0:1 / /host/mnt ro - fuse.edenfs edenfs rw"
    )
    assert wrkslots_cli._eden_peer_unmount_order("/host/mnt", bare) == ()


def _fake_peer_table(
    monkeypatch: pytest.MonkeyPatch, mountinfo: str
) -> list[list[str]]:
    entries = slotimage._parse_mount_table(mountinfo)
    monkeypatch.setattr(
        slotimage, "verification_table", lambda fresh=False, timeout=None: entries
    )
    calls: list[list[str]] = []

    def fake_run(argv: Sequence[str], timeout: float | None = None) -> str:
        calls.append(list(argv))
        return ""

    monkeypatch.setattr(slotimage, "_run_on_host", fake_run)
    return calls


def test_peer_outside_the_managed_root_refuses_and_unmounts_nothing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = _fake_peer_table(
        monkeypatch,
        "\n".join(
            [
                "1 0 0:1 / /managed/mnt ro shared:14071 - fuse.edenfs edenfs rw",
                "2 0 0:1 / /elsewhere/view ro shared:14071 - fuse.edenfs edenfs rw",
            ]
        ),
    )

    with pytest.raises(wrkslots_cli.Refusal, match="/elsewhere/view"):
        wrkslots_cli._unmount_eden_peer_group("/managed/mnt", ("/managed",))

    assert calls == []


def test_peer_group_under_the_root_unmounts_deepest_first(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls = _fake_peer_table(
        monkeypatch,
        "\n".join(
            [
                "1 0 0:1 / /managed/mnt ro shared:14071 - fuse.edenfs edenfs rw",
                "2 0 0:1 / /managed/mnt/sub ro shared:14071 - fuse.edenfs edenfs rw",
                "3 0 0:1 / /managed/a/b/c ro shared:14071 - fuse.edenfs edenfs rw",
            ]
        ),
    )

    wrkslots_cli._unmount_eden_peer_group("/managed/mnt", ("/managed",))

    assert calls == [
        ["umount", "/managed/a/b/c"],
        ["umount", "/managed/mnt/sub"],
    ]


def _current_eden_validate(
    tmp_path: Path, slot: str = "eden-a"
) -> tuple[wrkslots_cli.Config, wrkslots_cli.ActiveRecord, Path, Path]:
    """One current-layout Eden validate row (#3076).

    The slot is ``worktrees/validate/<slot>`` and the mount is
    ``<eden_mount_root>/validate/<slot>``, outside the worktrees.
    Neither path is named ``checkout``.
    """

    config = dataclasses.replace(
        _direct_config(tmp_path),
        root=tmp_path / "project",
        worktrees=tmp_path / "project" / "worktrees",
        control=tmp_path / "project" / "control",
        eden_mount_root=tmp_path / "eden-mounts",
    )
    record = _eden_validate_record(config, "/backing/repo", slot=slot)
    slot_path = wrkslots_cli._record_slot_directory(config, record)
    mount = wrkslots_cli._eden_mount_path(config, slot, "validate")
    record = dataclasses.replace(
        record,
        checkouts=(dataclasses.replace(record.checkouts[0], path=str(mount)),),
    )
    (slot_path / ".eden-state").mkdir(parents=True, exist_ok=True)
    mount.mkdir(parents=True, exist_ok=True)
    return config, record, slot_path, mount


def _active_systemd_unit(unit_id: str, exec_start: str) -> dict[str, str]:
    return {
        "Id": unit_id,
        "LoadState": "loaded",
        "ActiveState": "active",
        "SubState": "running",
        "MainPID": "0",
        "ControlGroup": f"/user.slice/{unit_id}",
        "WorkingDirectory": "",
        "ExecStart": exec_start,
        "Environment": "",
        "PendingJob": "no",
    }


def test_own_eden_daemon_unit_is_not_a_validation_run(tmp_path: Path) -> None:
    """#3076: the exemption follows the slot, not a ``checkout`` name."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    own = _active_systemd_unit(
        wrkslots_cli._edenfs_unit_name(str(slot_path / ".eden-state")),
        f"edenfs\0--edenDir\0{slot_path}/.eden-state\0{mount}",
    )
    paths = wrkslots_cli._validation_run_row_paths(config, record)
    assert paths[0] == slot_path and mount in paths

    wrkslots_cli._assert_absent_validate_systemd_unrelated(
        ((record, paths),), {}, (), snapshot=(own,)
    )
    # The in-slot layout the exemption was written for still passes.
    wrkslots_cli._assert_absent_validate_systemd_unrelated(
        ((record, (slot_path, slot_path / "checkout")),),
        {},
        (),
        snapshot=(own,),
    )


def test_only_the_exact_own_eden_daemon_unit_is_exempt(tmp_path: Path) -> None:
    """#3076: another daemon, a mount-local state dir and a Git row refuse."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    paths = wrkslots_cli._validation_run_row_paths(config, record)
    names_slot = f"tool\0--checkout={slot_path}"
    for unit_id in (
        wrkslots_cli._edenfs_unit_name(
            str(slot_path.parent / "eden-b" / ".eden-state")
        ),
        wrkslots_cli._edenfs_unit_name(str(mount / ".eden-state")),
        "validate-run.service",
    ):
        with pytest.raises(wrkslots_cli.Refusal, match="names validation row eden-a"):
            wrkslots_cli._assert_absent_validate_systemd_unrelated(
                ((record, paths),),
                {},
                (),
                snapshot=(_active_systemd_unit(unit_id, names_slot),),
            )
    git = dataclasses.replace(
        record,
        checkouts=(dataclasses.replace(record.checkouts[0], vcs="git"),),
    )
    own_id = wrkslots_cli._edenfs_unit_name(str(slot_path / ".eden-state"))
    with pytest.raises(wrkslots_cli.Refusal, match="names validation row eden-a"):
        wrkslots_cli._assert_absent_validate_systemd_unrelated(
            ((git, paths),),
            {},
            (),
            snapshot=(_active_systemd_unit(own_id, names_slot),),
        )
    # One row's daemon does not clear another row it names.
    _config, other, other_slot, _other_mount = _current_eden_validate(
        tmp_path, slot="eden-b"
    )
    other_paths = wrkslots_cli._validation_run_row_paths(config, other)
    with pytest.raises(wrkslots_cli.Refusal, match="names validation row eden-b"):
        wrkslots_cli._assert_absent_validate_systemd_unrelated(
            ((record, paths), (other, other_paths)),
            {},
            (),
            snapshot=(
                _active_systemd_unit(own_id, f"tool\0--checkout={other_slot}"),
            ),
        )


def _peer_table(points: Sequence[Path]) -> str:
    return "\n".join(
        f"{index + 1} 0 0:1 / {point} ro shared:14071 - fuse.edenfs edenfs rw"
        for index, point in enumerate(points)
    )


def test_external_eden_mount_is_its_own_managed_peer_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: a shared external mount is in its own peer group.

    The exact slot mount is managed, so a copy under it and a
    worktrees copy unmount deepest first, but the mount itself is
    left to eden remove. The whole mount root is not managed.
    """

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    roots = wrkslots_cli._eden_peer_managed_roots(config, record)
    assert str(mount) in roots
    assert str(tmp_path / "eden-mounts") not in roots
    nested = mount / "nested"
    view = config.worktrees / "view"
    calls = _fake_peer_table(monkeypatch, _peer_table((mount, nested, view)))

    wrkslots_cli._unmount_eden_peer_group(str(mount), roots)

    assert calls == [["umount", str(nested)], ["umount", str(view)]]


def test_own_shared_eden_mount_alone_unmounts_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: a live mount with no copies is no peer work at all."""

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    calls = _fake_peer_table(monkeypatch, _peer_table((mount,)))

    wrkslots_cli._unmount_eden_peer_group(
        str(mount), wrkslots_cli._eden_peer_managed_roots(config, record)
    )

    assert calls == []


@pytest.mark.parametrize("peer", ("eden-b", "eden-a-evil"))
def test_peer_at_another_external_mount_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, peer: str
) -> None:
    """#3076: exact-slot roots never authorise a sibling or prefix."""

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    other = mount.parent / peer
    calls = _fake_peer_table(monkeypatch, _peer_table((mount, other)))

    with pytest.raises(wrkslots_cli.Refusal, match="outside the managed"):
        wrkslots_cli._unmount_eden_peer_group(
            str(mount), wrkslots_cli._eden_peer_managed_roots(config, record)
        )

    assert calls == []


def test_live_eden_remove_unmounts_copies_then_leaves_its_mount_to_eden(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: the real removal met EBUSY on its own live mount.

    The host umount here refuses the mount itself just as the live
    one did, so removal only finishes if the copies go first and
    ``eden remove`` is the one unmount of the mount.
    """

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    nested = mount / "nested"
    view = config.worktrees / "view"
    entries = slotimage._parse_mount_table(_peer_table((mount, nested, view)))
    monkeypatch.setattr(
        slotimage, "verification_table", lambda fresh=False, timeout=None: entries
    )
    events: list[tuple[str, ...]] = []

    def fake_run(argv: Sequence[str], timeout: float | None = None) -> str:
        events.append(tuple(argv))
        if list(argv) == ["umount", str(mount)]:
            raise slotimage.ImageError(
                f"umount {mount} exited 32: umount: {mount}: target is busy."
            )
        return ""

    monkeypatch.setattr(slotimage, "_run_on_host", fake_run)
    daemon = _StubEdenRemoval(mount)

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        events.append(tuple(argv))
        return daemon(argv)

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    journal: dict[str, object] = {"removed": [], "removing": ["main"]}

    result = wrkslots_cli._finish_remove_paths(
        config,
        record,
        journal,
        wrkslots_cli._GitVcs(),
        wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
        journal_path=tmp_path / "finish.journal",
    )

    assert result["removed"] == ["main"]
    assert not slot_path.exists() and not mount.exists()
    eden_remove = (
        "eden",
        "--config-dir",
        str(slot_path / ".eden-state"),
        "remove",
        "-y",
        str(mount),
    )
    assert ("umount", str(mount)) not in events
    assert events.index(("umount", str(nested))) < events.index(
        ("umount", str(view))
    ) < events.index(eden_remove)


class _StubEdenNotMounted:
    """Eden already removed the checkout: list shows it (not mounted)."""

    def __init__(self, mount: Path) -> None:
        self.mount = str(mount)
        self.calls: list[tuple[str, ...]] = []
        self.live = True

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        self.calls.append(tuple(argv))
        if argv[0] == "sl":
            return (1, "", f"repository {self.mount} not found")
        rest = list(argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:])
        if rest[:2] == ["redirect", "list"]:
            return (0, "[]", "")
        if rest[:1] == ["du"] or "du" in argv:
            return (0, '{"orphaned_redirections": 0}', "")
        if rest[:1] == ["remove"]:
            self.live = False
            shutil.rmtree(self.mount, ignore_errors=True)
            return (0, "", "")
        if rest[:1] == ["list"]:
            if self.live:
                return (0, f"{self.mount} (not mounted)\n", "")
            return (0, "", "")
        return (0, "", "")


def test_remove_resumes_when_eden_lists_the_checkout_not_mounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = _direct_config(tmp_path)
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    mount = config.eden_mount_root / "agent" / "eden-a"  # type: ignore[operator]
    identity = wrkslots_cli._read_process_identity(os.getpid())
    record = wrkslots_cli.ActiveRecord(
        slot="eden-a",
        agent="agent-eden-a",
        task="task-1",
        purpose="testing",
        slot_type="agent",
        machine="node-a",
        generation=1,
        created_at="2026-11-15T00:00:00Z",
        heartbeat_at="2026-11-15T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=identity,
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path=str(mount),
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir(parents=True)
    _write_row(config, record)
    daemon = _StubEdenNotMounted(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    unmounted: list[tuple[str, tuple[str, ...]]] = []

    def capture_peer_group(mount_arg: str, roots: Sequence[str]) -> None:
        unmounted.append((mount_arg, tuple(roots)))

    monkeypatch.setattr(
        wrkslots_cli, "_unmount_eden_peer_group", capture_peer_group
    )
    journal: dict[str, object] = {
        "removed": [],
        "removing": ["main"],
    }
    journal_path = tmp_path / "finish.journal"

    result = wrkslots_cli._finish_remove_paths(
        config,
        record,
        journal,
        wrkslots_cli._GitVcs(),
        wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
        journal_path=journal_path,
    )

    assert result["removed"] == ["main"]
    assert not any(call[0] == "sl" for call in daemon.calls)
    assert not slot_path.exists()
    assert [point for point, _roots in unmounted] == [str(mount)]
    # #3076: removal passes the exact slot mount, not the mount root.
    assert str(mount) in unmounted[0][1]
    assert str(config.eden_mount_root) not in unmounted[0][1]


# ------------------------------- half-retired Eden removal (#3076)


class _StubEdenRedirectedRemoval(_StubEdenRemoval):
    """A live mount whose redirect list names the given targets."""

    def __init__(
        self,
        mount: Path,
        targets: Sequence[Path] = (),
        journal_path: Path | None = None,
    ) -> None:
        super().__init__(mount)
        self.targets = tuple(targets)
        self.journal_path = journal_path
        self.journal_at_remove: dict[str, object] | None = None

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        rest = list(argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:])
        if rest[:2] == ["redirect", "list"]:
            self.calls.append(tuple(argv))
            return (
                0,
                json.dumps(
                    [
                        {"repo_path": "buck-out", "type": "bind", "target": str(t)}
                        for t in self.targets
                    ]
                ),
                "",
            )
        if rest[:1] == ["remove"] and self.journal_path is not None:
            if self.journal_path.is_file():
                self.journal_at_remove = json.loads(
                    self.journal_path.read_text(encoding="utf-8")
                )
        return super().__call__(argv)


class _StubEdenGone(_StubEdenRemoval):
    """Eden already removed the checkout: no path, no listing, no Sapling."""

    def __init__(self, mount: Path) -> None:
        super().__init__(mount)
        self.live = False

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        if argv[0] == "sl":
            self.calls.append(tuple(argv))
            return (1, "", "abort: No such file or directory")
        rest = list(argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:])
        if rest[:1] == ["info"] or rest[:2] == ["redirect", "list"]:
            self.calls.append(tuple(argv))
            return (1, "", f"error: no EdenFS checkout found at {self.mount}")
        return super().__call__(argv)


def _derived_buck_out_symlink(slot_path: Path, derived: Path) -> Path:
    target = slot_path / "buck-out-target"
    target.mkdir(parents=True, exist_ok=True)
    (target / "artifact").write_text("built\n", encoding="utf-8")
    derived.parent.mkdir(parents=True, exist_ok=True)
    derived.symlink_to(target, target_is_directory=True)
    wrkslots_cli._record_eden_redirections(
        slot_path / ".eden-state",
        {
            "buck-out": {
                "form": "symlink",
                "target": str(target),
                "derived": str(derived),
            }
        },
    )
    return target


def test_live_eden_remove_cleans_its_derived_redirection_symlink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: the real buck-out target refused after ``eden remove``.

    The caller snapshotted what existed before the sequence, so a
    target that existed then was reported still present whatever
    Eden did, and nobody removed the slot's own derived symlink.
    Removal journals its intent first, cleans that symlink, and
    verifies the state after the sequence.
    """

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    derived = tmp_path / "scratch" / "derived" / "buck-out"
    _derived_buck_out_symlink(slot_path, derived)
    journal_path = tmp_path / "finish.journal"
    daemon = _StubEdenRedirectedRemoval(mount, (derived,), journal_path)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    result = wrkslots_cli._finish_remove_paths(
        config,
        record,
        {"removed": [], "removing": []},
        wrkslots_cli._GitVcs(),
        wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
        journal_path=journal_path,
    )

    assert daemon.journal_at_remove is not None
    assert daemon.journal_at_remove["removing"] == ["main"]
    assert result["removed"] == ["main"] and result["removing"] == []
    assert not derived.is_symlink() and not derived.exists()
    assert not slot_path.exists() and not mount.exists()


def test_unproven_eden_redirection_refuses_before_eden_remove(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: an outside target nobody can prove is never orphaned."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    outside = tmp_path / "elsewhere" / "buck-out"
    outside.mkdir(parents=True)
    (outside / "keep").write_text("keep\n", encoding="utf-8")
    daemon = _StubEdenRedirectedRemoval(mount, (outside,))
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    with pytest.raises(wrkslots_cli.Refusal, match="not this slot"):
        wrkslots_cli._finish_remove_paths(
            config,
            record,
            {"removed": [], "removing": []},
            wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    assert mount.is_dir() and slot_path.is_dir()
    assert (outside / "keep").is_file()
    assert not any(call[3:4] == ("remove",) for call in daemon.calls)


def _external_eden_validate_row(
    tmp_path: Path,
) -> tuple[Path, wrkslots_cli.Config, wrkslots_cli.ActiveRecord, Path, Path]:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo")
    slot_path = wrkslots_cli._slot_directory(config, "edenstuck", "validate")
    mount = wrkslots_cli._eden_mount_path(config, "edenstuck", "validate")
    dead_owner = dataclasses.replace(
        wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
    )
    record = dataclasses.replace(
        record,
        owner=dead_owner,
        checkouts=(dataclasses.replace(record.checkouts[0], path=str(mount)),),
    )
    _write_row(config, record)
    (slot_path / ".eden-state").mkdir(parents=True)
    return root, config, record, slot_path, mount


def test_validate_remove_finishes_a_checkout_eden_already_removed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3076: the real retry, with a row but no checkout or journal.

    The first removal took the checkout, then refused for its
    buck-out redirection and cleared its journal, so the retry met
    only ``no EdenFS checkout found``. A validate mount that is
    absent and unlisted by its own instance has no working copy to
    judge: removal stops its daemon, cleans its recorded derived
    symlink and archives the row.
    """

    root, config, _record, slot_path, mount = _external_eden_validate_row(tmp_path)
    derived = tmp_path / "scratch" / "derived" / "buck-out"
    _derived_buck_out_symlink(slot_path, derived)
    daemon = _StubEdenGone(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    # The private finish defers now (#3187), so its fresh census
    # really runs; stub it the way the lifecycle batch tests do.
    _stub_batch_censuses(monkeypatch)
    assert not mount.exists() and wrkslots_cli._outstanding_journals(config) == []

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "edenstuck", "--validate-complete",
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
        == 0
    )

    assert wrkslots_cli._load_active(config).slots == ()
    assert [row["slot"] for row in wrkslots_cli._load_archive(config).records] == [
        "edenstuck"
    ]
    assert not slot_path.exists() and not derived.is_symlink()
    assert not any(call[3:4] == ("remove",) for call in daemon.calls)
    assert not any(call[0] == "sl" for call in daemon.calls)
    config_dir = str(slot_path / ".eden-state")
    assert ("eden", "--config-dir", config_dir, "stop") in daemon.calls
    assert any(
        call[:3] == ("systemctl", "--user", "disable") for call in daemon.calls
    )


def test_refusal_after_eden_remove_keeps_the_finish_journal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3076: no fence stands for Eden, so ``removing`` is the proof.

    A refusal cleared the journal while the slot directory stood
    and nothing was yet ``removed``. That is exactly a half-retired
    Eden slot, so a journaled ``removing`` checkout keeps it.
    """

    class _ActiveUnit(_StubEdenRemoval):
        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            if "is-active" in argv:
                self.calls.append(tuple(argv))
                return (0, "active\n", "")
            return super().__call__(argv)

    root, config, _record, slot_path, mount = _external_eden_validate_row(tmp_path)
    mount.mkdir(parents=True)
    daemon = _ActiveUnit(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "edenstuck",
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
        != 0
    )

    assert not mount.exists() and slot_path.is_dir()
    journals = wrkslots_cli._outstanding_journals(config)
    assert len(journals) == 1
    _path, journal = wrkslots_cli._load_journal(config, selected_path=journals[0])
    assert journal["removing"] == ["main"] and journal["removed"] == []


def _gone_eden_agent(
    tmp_path: Path,
) -> tuple[wrkslots_cli.Config, wrkslots_cli.ActiveRecord, Path, Path]:
    config = _direct_config(tmp_path)
    record = _eden_validate_record(config, "/backing/repo", slot="eden-a")
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    record = dataclasses.replace(
        record,
        slot_type="agent",
        checkouts=(dataclasses.replace(record.checkouts[0], path=str(mount)),),
    )
    slot_path = wrkslots_cli._record_slot_directory(config, record)
    (slot_path / ".eden-state").mkdir(parents=True)
    _write_row(config, record)
    return config, record, slot_path, mount


def test_journaled_agent_remove_finishes_a_gone_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: ``removing`` proves an agent checkout was judged first."""

    config, record, slot_path, mount = _gone_eden_agent(tmp_path)
    daemon = _StubEdenGone(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    result = wrkslots_cli._finish_remove_paths(
        config,
        record,
        {"removed": [], "removing": ["main"]},
        wrkslots_cli._GitVcs(),
        wrkslots_cli._FinishContext(
            mode="remove", actor="coordinator", journaled_resume=True
        ),
        journal_path=tmp_path / "finish.journal",
    )

    assert result["removed"] == ["main"] and result["removing"] == []
    assert not slot_path.exists()
    assert not any(call[0] == "sl" for call in daemon.calls)


def test_unjournaled_agent_gone_checkout_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: authored work gone with no intent on record is not judged."""

    config, record, slot_path, mount = _gone_eden_agent(tmp_path)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", _StubEdenGone(mount))
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    with pytest.raises(wrkslots_cli.Refusal):
        wrkslots_cli._finish_remove_paths(
            config,
            record,
            {"removed": [], "removing": []},
            wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    assert slot_path.is_dir()


def test_eden_checkout_gone_requires_absent_and_unlisted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: an unmounted, listed or unanswerable checkout is not gone."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    checkout = record.checkouts[0]
    listing = [(0, "")]

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        assert list(argv[3:]) == ["list"]
        return (*listing[0], "boom")

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    assert not wrkslots_cli._eden_checkout_gone(config, record, checkout)
    mount.rmdir()
    assert wrkslots_cli._eden_checkout_gone(config, record, checkout)
    for text, rc in (
        (f"{mount}\n", 0),
        (f"{mount} (not mounted)\n", 0),
        ("", 1),
    ):
        listing[0] = (rc, text)
        assert not wrkslots_cli._eden_checkout_gone(config, record, checkout)
    listing[0] = (0, "")
    shutil.rmtree(slot_path / ".eden-state")
    assert not wrkslots_cli._eden_checkout_gone(config, record, checkout)


def test_eden_redirection_plan_and_bind_cleanup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: owned storage defers, a legacy symlink and a bind clean."""

    config, _record, slot_path, _mount = _current_eden_validate(tmp_path)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "targets"))
    buck_out = wrkslots_cli._slot_buck_out_root(config, slot_path.name)
    assert buck_out is not None
    buck_out.mkdir(parents=True)
    in_slot = slot_path / "buck-out-target"
    in_slot.mkdir()
    legacy = tmp_path / "scratch" / "legacy"
    legacy.parent.mkdir(parents=True)
    legacy.symlink_to(in_slot, target_is_directory=True)
    planned = wrkslots_cli._eden_derived_redirections(
        config, slot_path, (str(in_slot), str(buck_out), str(legacy))
    )
    assert [item.derived for item in planned] == [legacy]

    derived = tmp_path / "scratch" / "bound"
    derived.mkdir()
    wrkslots_cli._record_eden_redirections(
        slot_path / ".eden-state",
        {
            "buck-out": {
                "form": "bind",
                "target": str(buck_out),
                "derived": str(derived),
            }
        },
    )
    monkeypatch.setattr(
        wrkslots_cli, "_unbind_eden_redirections", lambda _path: ()
    )
    bound = wrkslots_cli._eden_derived_redirections(config, slot_path)
    (derived / "keep").write_text("keep\n", encoding="utf-8")
    assert wrkslots_cli._clean_eden_derived_redirections(slot_path, bound)
    assert (derived / "keep").is_file()
    (derived / "keep").unlink()
    assert wrkslots_cli._clean_eden_derived_redirections(slot_path, bound) == ()
    assert not derived.exists()


def test_unexpected_eden_slot_entry_refuses_before_eden_remove(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3076: teardown limits are judged while the checkout stands."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    (slot_path / "cargo-home").mkdir()
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    with pytest.raises(wrkslots_cli.Refusal, match="unexpected entry"):
        wrkslots_cli._finish_remove_paths(
            config,
            record,
            {"removed": [], "removing": []},
            wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    assert mount.is_dir() and daemon.calls == []


# ------------------------------------------- discovery guard (#1555)


def test_discovery_mismatch_refuses_create_and_rolls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.discovery_root = str(slot_path.parent)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    with pytest.raises(wrkslots_cli.Refusal, match="discovery guard"):
        wrkslots_cli._cmd_create(_eden_create_args(root))

    assert daemon.daemon_writes()
    assert not slot_path.exists()
    assert sorted(config.control.glob("CREATE.*.journal")) == []


def test_doctor_flags_a_mismatched_eden_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    states = [wrkslots_cli._load_active(config)]

    assert wrkslots_cli._eden_discovery_doctor_findings(config, states) == []

    daemon.discovery_root = str(root)
    findings = wrkslots_cli._eden_discovery_doctor_findings(config, states)
    assert len(findings) == 1
    assert findings[0]["kind"] == "eden-discovery-mismatch"


def test_partition_splits_outer_in_image_and_dedupes_aliases(
    tmp_path: Path,
) -> None:
    """A slot behind a symlinked root is the checkout the table names.

    The kernel lists the mount by its real path and the slot daemon
    lists the path it was given, so joining the two lexically would
    count this slot twice -- once in the image, once outer under the
    alias. Only the managed mount's parent resolves, never the mount
    point itself, which could hang on a wedged daemon.
    """

    image = tmp_path / "image"
    (image / "s1").mkdir(parents=True)
    alias = tmp_path / "alias"
    alias.symlink_to(image, target_is_directory=True)
    checkouts = eden.census_checkouts(
        (
            eden.HostMount("/host/one", "fuse", "edenfs:", "0:11"),
            eden.HostMount(
                str(image / "s1" / "checkout"), "fuse", "edenfs:", "0:12"
            ),
        ),
        (eden.ListedCheckout(str(alias / "s1" / "checkout"), "/slots/s1/.eden-state"),),
    )

    outer, in_image = eden.partition_census(checkouts, (str(image),))

    assert outer == ("/host/one",)
    assert in_image == (str(image / "s1" / "checkout"),)


def test_cap_ignores_in_image_and_refuses_at_outer_cap() -> None:
    outer = ("/host/one", "/host/two")
    in_image = ("/img/a/checkout", "/img/b/checkout")
    eden.assert_under_cap(outer, 3, in_image)

    with pytest.raises(eden.EdenError) as caught:
        eden.assert_under_cap((*outer, "/host/three"), 3, in_image)

    message = str(caught.value)
    assert "outer" in message and "/host/one" in message
    assert "in-image not counted" in message and "/img/a/checkout" in message


def _image_config(tmp_path: Path, **overrides: object) -> wrkslots_cli.Config:
    from wrkslots import worktreesimage

    values: dict[str, object] = dict(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path / "slots",
        control=tmp_path / "ctrl",
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img", size_bytes=1024**3
        ),
        worktrees_image_state=worktreesimage.MOUNTED,
    )
    values.update(overrides)
    return wrkslots_cli.Config(**values)  # type: ignore[arg-type]


def test_eden_image_roots_cover_mount_binds_and_validate(
    tmp_path: Path,
) -> None:
    from wrkslots import worktreesimage

    config = _image_config(tmp_path)
    worktreesimage.save_bind_records(
        config.control,
        {
            "s1": worktreesimage.BindRecord(
                subvolume="s1", target=str(config.worktrees / "s1")
            )
        },
    )

    roots = wrkslots_cli._eden_image_roots(config)

    assert str(worktreesimage.image_mount_dir(config.control)) in roots
    assert str(worktreesimage.validate_external_dir(config.worktrees)) in roots
    assert str(config.worktrees / "s1") in roots


def test_eden_image_roots_fail_safe_when_unknown(tmp_path: Path) -> None:
    from wrkslots import worktreesimage

    assert wrkslots_cli._eden_image_roots(
        _image_config(tmp_path, worktrees_image=None)
    ) == ()
    assert wrkslots_cli._eden_image_roots(
        _image_config(tmp_path, worktrees_image_state=worktreesimage.NOT_MOUNTED)
    ) == ()
    config = _image_config(tmp_path)
    config.control.mkdir(parents=True)
    worktreesimage.record_path(config.control).write_text("not json")
    assert wrkslots_cli._eden_image_roots(config) == ()


def test_eden_cap_report_counts_both(tmp_path: Path) -> None:
    config = _image_config(tmp_path)
    image = config.control / ".slots-image"
    runner = _fake_runner(
        {"/a/.eden-state": (0, f"/host/one\n{image}/s1/checkout\n", "")}
    )

    report = wrkslots_cli._eden_cap_report(
        config, runner=runner, cmdlines=(), known=("/a/.eden-state",)
    )

    assert report == {
        "cap": 3,
        "outer": 1,
        "in_image": 1,
        "excluded_dead": 0,
        "total": 2,
        "outer_mounts": ["/host/one"],
        "in_image_mounts": [f"{image}/s1/checkout"],
        "excluded_dead_mounts": [],
        "excluded_dead_checkouts": [],
        "unmanaged_state_dirs": [],
    }


def test_partition_counts_an_outside_mount_by_its_in_image_state_dir(
    tmp_path: Path,
) -> None:
    image = tmp_path / "image"
    state = image / "validate" / "s1" / ".eden-state"
    state.mkdir(parents=True)
    mounts = ("/mounts/validate/s1", "/host/one", "/host/two")
    checkouts = (
        eden.CensusCheckout(mounts[0], (mounts[0],), str(state)),
        eden.CensusCheckout(mounts[1], (mounts[1],), "/slots/s2/.eden-state"),
        eden.CensusCheckout(mounts[2], (mounts[2],)),
    )

    outer, in_image = eden.partition_census(checkouts, (str(image),))

    assert in_image == ("/mounts/validate/s1",)
    assert outer == ("/host/one", "/host/two")
    # Without a state dir the same outside mount is judged by path alone.
    by_path = tuple(eden.CensusCheckout(mount, (mount,)) for mount in mounts)
    assert eden.partition_census(by_path, (str(image),)) == (mounts, ())
    assert eden.partition_census(checkouts, ()) == (mounts, ())


def test_checkouts_by_state_dir_pairs_and_dedupes() -> None:
    a, b = "/a/.eden-state", "/b/.eden-state"
    runner = _fake_runner(
        {
            a: (0, "/m/one\n/m/two\n/m/dead (not mounted)\n", ""),
            b: (0, "/m/two\n/m/three\n", ""),
        }
    )

    pairs = eden.checkouts_by_state_dir(runner, (a, b))

    # The not-mounted reading rides along, and a mount two state dirs
    # claim is ambiguous rather than hiding behind the first (#3382).
    assert pairs == (
        eden.ListedCheckout("/m/one", a),
        eden.ListedCheckout("/m/two", a, ambiguous=True),
        eden.ListedCheckout("/m/dead", a, not_mounted=True),
        eden.ListedCheckout("/m/three", b),
    )
    assert eden.count_checkouts(runner, (a, b)) == (
        "/m/one",
        "/m/two",
        "/m/dead",
        "/m/three",
    )


def test_eden_cap_report_counts_an_outside_mount_with_slot_state_in_image(
    tmp_path: Path,
) -> None:
    from wrkslots import worktreesimage

    config = _image_config(tmp_path)
    validate = worktreesimage.validate_external_dir(config.worktrees)
    slot_state = validate / "s1" / ".eden-state"
    slot_state.mkdir(parents=True)
    outside_mount = str(tmp_path / "eden-mounts" / "validate" / "s1")
    runner = _fake_runner(
        {
            "/a/.eden-state": (0, "/host/one\n", ""),
            str(slot_state): (0, f"{outside_mount}\n", ""),
        }
    )

    report = wrkslots_cli._eden_cap_report(
        config, runner=runner, cmdlines=(), known=("/a/.eden-state", str(slot_state))
    )

    assert report["outer_mounts"] == ["/host/one"]
    assert report["in_image_mounts"] == [outside_mount]
    assert (report["outer"], report["in_image"], report["total"]) == (1, 1, 2)


#: Running daemons as a host with the user's default instance shows them:
#: the default daemon (under its home spelling and its real path), another
#: tool's instance, and one wrkslots slot daemon (#2313).
_HOST_CMDLINES = (
    "/usr/local/libexec/eden/edenfs --edenfs --edenDir /home/u/local/.eden --foreground",
    "/usr/local/libexec/eden/edenfs --edenfs --edenDir=/data/users/u/.eden",
    "/usr/local/libexec/eden/edenfs --edenfs --edenDir /opt/tool/eden-state",
    "/usr/local/libexec/eden/edenfs --edenfs --edenDir /slots/s1/.eden-state",
)


def test_eden_cap_report_never_invokes_the_default_instance(tmp_path: Path) -> None:
    config = _image_config(tmp_path)
    calls: list[tuple[str, ...]] = []

    def daemon(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(tuple(argv))
        assert argv[2] == "/slots/s1/.eden-state"
        return (0, "/host/s1\n", "")

    report = wrkslots_cli._eden_cap_report(
        config, runner=_guarded(daemon), cmdlines=_HOST_CMDLINES, known=()
    )

    assert calls == [("eden", "--config-dir", "/slots/s1/.eden-state", "list")]
    assert report["outer_mounts"] == ["/host/s1"]
    assert report["outer"] == 1
    assert report["unmanaged_state_dirs"] == [
        "/data/users/u/.eden",
        "/home/u/local/.eden",
        "/opt/tool/eden-state",
    ]


def test_eden_cap_report_stays_fail_closed_for_a_managed_instance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = _image_config(tmp_path)
    runner = _fake_runner({"/slots/s1/.eden-state": (1, "", "daemon down")})

    with pytest.raises(eden.EdenError, match="cannot list.*s1/.eden-state"):
        wrkslots_cli._eden_cap_report(
            config, runner=runner, cmdlines=_HOST_CMDLINES, known=()
        )

    real = wrkslots_cli._eden_cap_report
    monkeypatch.setattr(
        wrkslots_cli,
        "_eden_cap_report",
        lambda config, **_kw: real(config, runner=runner, cmdlines=_HOST_CMDLINES),
    )
    with pytest.raises(wrkslots_cli.Refusal, match="cannot list"):
        wrkslots_cli._assert_eden_host_cap(config)


def test_known_config_dirs_never_name_the_default_instance(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home = tmp_path / "home"
    (home / "local" / ".eden" / "clients").mkdir(parents=True)
    (home / ".eden").mkdir()
    monkeypatch.setenv("HOME", str(home))
    config = _image_config(tmp_path)
    slot_state = config.worktrees / "s1" / ".eden-state"
    slot_state.mkdir(parents=True)

    known = wrkslots_cli._eden_known_config_dirs(config)

    assert known == (str(slot_state),)
    assert all(eden.is_managed_state_dir(item) for item in known)


def _eden_mount(
    point: str, device: str, *, root: str = "/", fstype: str = "fuse",
    source: str = "edenfs:",
) -> slotimage.MountEntry:
    return slotimage.MountEntry(
        mount_point=Path(point), fstype=fstype, source=source,
        device=device, root=root,
    )


def test_eden_cap_report_counts_unmanaged_mounted_checkouts(
    tmp_path: Path,
) -> None:
    """Ad-hoc clones count from the mount table, never from a reserve.

    The default instance is still never invoked (#2313): the guarded
    runner fails any eden call naming it, and the kernel table alone
    supplies its checkouts. A bind copy shares the superblock device
    and counts once, a subdirectory bind mints nothing beside its
    checkout and counts that checkout on its own, a managed mount in
    both sources counts once, an NFS slot counts through its daemon
    alone, and a managed checkout that is configured but unmounted
    still counts.
    """

    config = _image_config(tmp_path, worktrees_image=None)
    runner = _fake_runner(
        {
            "/slots/s1/.eden-state": (
                0,
                "/mounts/agent/s1\n/mounts/agent/nfs-s1\n"
                "/mounts/agent/gone (not mounted)\n",
                "",
            )
        }
    )
    table = (
        _eden_mount("/home/u/monorepo", "0:101"),
        _eden_mount("/data/users/u/other-home/monorepo", "0:101"),
        _eden_mount("/home/u/monorepo/src", "0:101", root="/src"),
        _eden_mount("/data/users/u/adhoc-clone", "0:102"),
        _eden_mount("/mounts/agent/s1", "0:103"),
        # The checkout was unmounted from under this subdirectory bind,
        # which still pins its superblock.
        _eden_mount("/host/pinned/src", "0:104", root="/src"),
        _eden_mount(
            "/mounts/agent/nfs-s1", "0:105", fstype="nfs4", source="127.0.0.1:/eden"
        ),
        _eden_mount("/data", "0:30", fstype="btrfs", source="/dev/md0"),
    )

    report = wrkslots_cli._eden_cap_report(
        config, runner=runner, cmdlines=_HOST_CMDLINES, known=(),
        host_mounts=table,
    )

    assert sorted(cast("list[str]", report["outer_mounts"])) == [
        "/data/users/u/adhoc-clone",
        "/home/u/monorepo",
        "/host/pinned/src",
        "/mounts/agent/gone",
        "/mounts/agent/nfs-s1",
        "/mounts/agent/s1",
    ]
    assert (report["outer"], report["in_image"], report["total"]) == (6, 0, 6)
    assert "default_instance_reserve" not in report


def test_eden_cap_report_counts_stacked_mounts_and_no_image_alias(
    tmp_path: Path,
) -> None:
    """Stacked superblocks are two checkouts; an image bind exempts none."""

    config = _image_config(tmp_path)
    image = str(config.control / ".slots-image")
    runner = _fake_runner({})
    table = (
        _eden_mount("/host/one", "0:201"),
        _eden_mount("/host/one", "0:202"),
        _eden_mount("/host/two", "0:203"),
        _eden_mount(f"{image}/copy-of-two", "0:203"),
        _eden_mount(f"{image}/s1/checkout", "0:204"),
    )

    report = wrkslots_cli._eden_cap_report(
        config, runner=runner, cmdlines=(), known=(), host_mounts=table
    )

    assert report["outer"] == 3
    assert report["in_image_mounts"] == [f"{image}/s1/checkout"]


def test_eden_create_refuses_when_adhoc_clones_hold_the_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Hand-made clones alone, no managed checkout: the cap refuses before writing."""

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    daemon = _StubEdenDaemon([])
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(
        wrkslots_cli,
        "_eden_host_mount_table",
        lambda timeout=None: tuple(
            _eden_mount(f"/data/users/u/adhoc-{index}", f"0:{300 + index}")
            for index in range(config.eden_host_cap)
        ),
    )

    with pytest.raises(wrkslots_cli.Refusal, match="host Eden cap reached"):
        wrkslots_cli._cmd_create(_eden_create_args(root))

    assert not [c for c in daemon.calls if c[3:4] == ("clone",)]
    assert not list(config.control.glob("CREATE.*.journal"))
    assert wrkslots_cli._load_active(config).slots == ()


@pytest.mark.eden_host_mounts
def test_eden_cap_refuses_when_the_host_table_cannot_be_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """An unreadable or private mount table is not evidence of room.

    The marker keeps the real reader, so the ``ImageError`` wrapping is
    what's exercised rather than a stub of the reader itself. Status
    and doctor report that error in the section instead of refusing
    the whole command.
    """

    config = _image_config(tmp_path, worktrees_image=None)
    monkeypatch.setattr(slotimage, "box_kind", lambda: None)

    def unreadable(fresh: bool = False, timeout: float | None = None) -> list[slotimage.MountEntry]:
        assert fresh
        raise slotimage.ImageError("cannot read /proc/self/mountinfo: boom")

    monkeypatch.setattr(slotimage, "verification_table", unreadable)
    with pytest.raises(eden.EdenError, match="host mount table.*boom"):
        wrkslots_cli._eden_cap_report(config, runner=_fake_runner({}),
                                      cmdlines=(), known=())
    # A slot box sees only its private namespace, so the reader refuses
    # there instead of undercounting, before it reads anything.
    monkeypatch.setattr(slotimage, "box_kind", lambda: "slot")
    with pytest.raises(eden.EdenError, match="slot's box"):
        wrkslots_cli._eden_host_mount_table()
    record = _eden_validate_record(config, "/backing/repo")
    state = wrkslots_cli.ActiveState(
        machine=config.machine, revision=1, slots=(record,)
    )
    section = wrkslots_cli._eden_cap_section(config, [state])
    assert section is not None and "slot's box" in str(section["error"])


def test_fresh_host_table_leaves_no_cache_for_the_clone_after_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A census before a clone can't answer the checks after it.

    In a coordinator box the host table comes through the user manager
    and caches, while an Eden daemon mounts outside slotimage's own
    operations. Keeping the census read would leave the NFS protocol
    check and the rollback verification looking at a table from before
    the clone, so every NFS create there would roll itself back.
    """

    lines = [
        "1 0 0:1 / / rw shared:1 - btrfs /dev/md0 rw\n",
        "1 0 0:1 / / rw shared:1 - btrfs /dev/md0 rw\n"
        "2 1 0:2 / /mounts/agent/s1 rw shared:2 - nfs4 127.0.0.1:/eden rw\n",
    ]
    monkeypatch.setattr(slotimage, "box_kind", lambda: "coordinator")
    monkeypatch.setattr(slotimage, "_HOST_TABLE", [])
    monkeypatch.setattr(slotimage, "_user_manager_argv", lambda argv: list(argv))
    monkeypatch.setattr(slotimage, "_run", lambda argv, **_kw: lines.pop(0))

    census = slotimage.verification_table(fresh=True)
    assert [str(entry.mount_point) for entry in census] == ["/"]
    after = slotimage.verification_table()
    assert "/mounts/agent/s1" in [str(entry.mount_point) for entry in after]
    assert slotimage.verification_table() is after  # the ordinary read still caches


def test_slot_view_accepts_an_eden_slot_without_git_directories(
    tmp_path: Path,
) -> None:
    from wrkslots import imagecmd

    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)
    slot_path = wrkslots_cli._slot_directory(config, record.slot, "validate")
    (slot_path / "checkout").mkdir(parents=True)
    _write_row(config, record)

    view = imagecmd.slot_view(config, record.slot, "validate")

    assert view.slot_path == slot_path
    assert view.git_directories == ()


def test_image_convert_refuses_an_eden_slot(tmp_path: Path) -> None:
    from wrkslots import imagecmd

    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    backing = str(tmp_path / "eden-backing-repos" / "backing")
    record = _eden_validate_record(config, backing)

    with pytest.raises(wrkslots_cli.Refusal, match="Eden"):
        imagecmd._verify_checkouts(config, record)


def _fake_backing(root: Path, *, default: str | None = "fb:source-repo") -> Path:
    (root / ".hg" / "store").mkdir(parents=True)
    (root / ".hg" / "requires").write_text("remotefilelog\nstore\n")
    (root / ".hg" / "store" / "requires").write_text("lazychangelog\n")
    (root / ".hg" / "store" / "data.bin").write_bytes(b"x" * 100)
    lines = "" if default is None else f"[paths]\ndefault = {default}\n"
    (root / ".hg" / "hgrc").write_text(lines)
    return root


def test_backing_repo_problem_variants(tmp_path: Path) -> None:
    missing = tmp_path / "absent"
    assert "not seeded" in (eden.backing_repo_problem(missing) or "")
    plain = tmp_path / "plain"
    plain.mkdir()
    assert "not a Sapling backing repo" in (eden.backing_repo_problem(plain) or "")
    good = _fake_backing(tmp_path / "good")
    assert eden.backing_repo_problem(good) is None
    (good / ".hg" / "sharedpath").write_text("/elsewhere\n")
    assert "shared clone" in (eden.backing_repo_problem(good) or "")


def test_backing_facts_report_lazy_store_and_default(tmp_path: Path) -> None:
    good = _fake_backing(tmp_path / "good")
    facts = eden.backing_facts(good)
    assert facts["lazy"] is True
    assert facts["default_path"] == "fb:source-repo"
    assert "lazychangelog" in facts["requires"]  # type: ignore[operator]
    total, files = eden.measure_tree(good)
    assert total >= 100 and files >= 4


def test_seed_clone_argv_and_default_rewrite(tmp_path: Path) -> None:
    source = _fake_backing(tmp_path / "source")
    staging = tmp_path / "staging"
    cachepath = tmp_path / "image" / ".hgcache"
    calls: list[tuple[str, ...]] = []

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(tuple(argv))
        if tuple(argv[:2]) == ("sl", "clone"):
            _fake_backing(Path(argv[-1]), default=str(source))
            return 0, "", ""
        return 0, "a" * 40 + "\n", ""

    eden.seed_backing_repo(run, source, staging, cachepath)

    # Lazy: clones the source's upstream, never the source checkout.
    assert calls[0] == ("sl", "clone", "-U", "fb:source-repo", str(staging))
    assert calls[1][:3] == ("sl", "-R", str(staging))
    # The standalone proof names the public tip: a no-update clone's
    # default log is the null commit (empty stdout, exit 0).
    assert calls[1][3:6] == ("log", "-r", "last(public())")
    facts = eden.backing_facts(staging)
    assert facts["default_path"] == "fb:source-repo"
    hgrc = (staging / ".hg" / "hgrc").read_text(encoding="utf-8")
    assert f"cachepath = {cachepath}" in hgrc
    assert (source / ".hg" / "hgrc").read_text(encoding="utf-8").find("cachepath") < 0


def test_seed_proof_passes_lazy_clone_and_refuses_empty_one(tmp_path: Path) -> None:
    """The public-tip proof accepts a -U clone and refuses an empty one."""

    source = _fake_backing(tmp_path / "source")
    staging = tmp_path / "staging"

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        if tuple(argv[:2]) == ("sl", "clone"):
            _fake_backing(Path(argv[-1]), default=str(source))
            return 0, "", ""
        # The lazy clone's public tip reads; its default log (null
        # parent) would print nothing.
        assert "last(public())" in argv
        return 0, "b" * 40 + "\n", ""

    eden.seed_backing_repo(run, source, staging, tmp_path / "cache")

    empty = tmp_path / "empty"

    def run_empty(argv: Sequence[str]) -> tuple[int, str, str]:
        if tuple(argv[:2]) == ("sl", "clone"):
            _fake_backing(Path(argv[-1]), default=str(source))
            return 0, "", ""
        return 0, "", ""

    with pytest.raises(eden.EdenError, match="does not read standalone"):
        eden.seed_backing_repo(run_empty, source, empty, tmp_path / "cache")


def test_seed_refuses_when_clone_stays_pointed_at_source(tmp_path: Path) -> None:
    source = _fake_backing(tmp_path / "source", default=None)
    staging = tmp_path / "staging"

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        if tuple(argv[:2]) == ("sl", "clone"):
            _fake_backing(Path(argv[-1]), default=str(source))
            return 0, "", ""
        return 0, "a" * 40 + "\n", ""

    with pytest.raises(eden.EdenError, match="no \\[paths\\] default"):
        eden.seed_backing_repo(run, source, staging, tmp_path / "cache")


def test_seed_refuses_a_local_default_path(tmp_path: Path) -> None:
    source = _fake_backing(tmp_path / "source", default="/host/backing")
    staging = tmp_path / "staging"

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        return 0, "", ""

    with pytest.raises(eden.EdenError, match="local path"):
        eden.seed_backing_repo(run, source, staging, tmp_path / "cache")


def test_create_eden_refuses_backing_mismatch_before_writing(
    tmp_path: Path,
) -> None:
    from wrkslots import worktreesimage

    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path / "slots",
        control=tmp_path / "ctrl",
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img",
            size_bytes=1024**3,
            eden_backing_repos=(
                worktreesimage.EdenBacking("source-repo", "source-repo"),
            ),
        ),
        worktrees_image_state=worktreesimage.MOUNTED,
    )
    args = argparse.Namespace(eden=["main=/elsewhere/repo"], eden_rev=[])
    with pytest.raises(wrkslots_cli.Refusal, match="eden_backing_repo"):
        wrkslots_cli._eden_create_plan(config, args)
    args = argparse.Namespace(eden=["main=source-repo"], eden_rev=[])
    with pytest.raises(wrkslots_cli.Refusal, match="not seeded"):
        wrkslots_cli._eden_create_plan(config, args)


def test_seed_refuses_to_choose_among_several_backings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import imagecmd, worktreesimage

    config = _image_config(
        tmp_path,
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img",
            size_bytes=1024**3,
            eden_backing_repos=(
                worktreesimage.EdenBacking("alpha", "alpha"),
                worktreesimage.EdenBacking("beta", "beta"),
            ),
        ),
    )
    monkeypatch.setattr(
        imagecmd, "_wt_settings", lambda args: (config, config.worktrees_image)
    )
    args = argparse.Namespace(
        name=None, source="/host/backing", yes=False, format="human"
    )
    with pytest.raises(wrkslots_cli.Refusal, match="several eden backings"):
        imagecmd._cmd_wt_seed_eden_backing(args)
    args = argparse.Namespace(
        name="gamma", source="/host/backing", yes=False, format="human"
    )
    with pytest.raises(wrkslots_cli.Refusal, match="no eden backing named"):
        imagecmd._cmd_wt_seed_eden_backing(args)


def test_create_eden_selects_among_configured_backings(tmp_path: Path) -> None:
    from wrkslots import worktreesimage

    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path / "slots",
        control=tmp_path / "ctrl",
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img",
            size_bytes=1024**3,
            eden_backing_repos=(
                worktreesimage.EdenBacking("alpha", "alpha"),
                worktreesimage.EdenBacking("beta", "team/beta"),
            ),
        ),
        worktrees_image_state=worktreesimage.MOUNTED,
    )
    args = argparse.Namespace(eden=["main=gamma"], eden_rev=[])
    with pytest.raises(wrkslots_cli.Refusal, match="alpha.*beta"):
        wrkslots_cli._eden_create_plan(config, args)
    args = argparse.Namespace(eden=["main=beta"], eden_rev=[])
    with pytest.raises(wrkslots_cli.Refusal, match="not seeded"):
        wrkslots_cli._eden_create_plan(config, args)


# ------------------------- Eden mount outside the project (#1730)

def _eden_project_with_mount(tmp_path: Path) -> tuple[Path, Path]:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    mount_root = tmp_path / "eden-mounts"
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {mount_root}\n"
        "eden_host_cap: 10\n"
    )
    return root, mount_root


def test_create_eden_mounts_outside_the_project(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, mount_root = _eden_project_with_mount(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0

    mount = mount_root / "agent" / "eden-a"
    state = wrkslots_cli._load_active(config)
    assert [record.slot for record in state.slots] == ["eden-a"]
    checkout = state.slots[0].checkouts[0]
    assert checkout.path == str(mount)
    assert not str(mount).startswith(str(root) + "/")
    assert slot_path.is_dir() and (slot_path / ".eden-state").is_dir()
    wrkslots_cli._assert_record_paths(config, state.slots[0])
    assert daemon.cloned_mount == str(mount)
    assert sorted(config.control.glob("CREATE.*.journal")) == []


def test_eden_mount_root_inside_the_project_refuses(tmp_path: Path) -> None:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {root}/eden-mounts\n"
    )
    with pytest.raises((wrkslots_cli.StateError, wrkslots_cli.Refusal)):
        wrkslots_cli._load_config(str(root), "node-a")


def test_record_paths_refuse_an_eden_path_outside_the_mount_root(
    tmp_path: Path,
) -> None:
    root, _mount_root = _eden_project_with_mount(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo")
    outside = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(
                record.checkouts[0], path="/elsewhere/checkout"
            ),
        ),
    )
    with pytest.raises(wrkslots_cli.StateError):
        wrkslots_cli._assert_record_paths(
            config, outside, require_repository=False
        )


def test_remove_of_an_outside_mount_eden_validate_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root, mount_root = _eden_project_with_mount(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo")
    mount = mount_root / "validate" / record.slot
    record = dataclasses.replace(
        record,
        checkouts=(
            dataclasses.replace(record.checkouts[0], path=str(mount)),
        ),
    )
    dead_owner = dataclasses.replace(
        wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
    )
    record = dataclasses.replace(record, owner=dead_owner)
    _write_row(config, record)
    slot_path = wrkslots_cli._slot_directory(config, record.slot, "validate")
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir(parents=True)
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", record.slot,
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
        == 0
    )

    assert wrkslots_cli._load_active(config).slots == ()
    assert not slot_path.exists()
    assert not mount.exists()
    config_dir = str(slot_path / ".eden-state")
    assert ("eden", "--config-dir", config_dir, "remove", "-y", str(mount)) in daemon.calls


def test_classify_drafts_counts_landed_and_unaccounted() -> None:
    """Sapling drafts classify from sl evidence alone (#1702)."""
    landed_node = "a" * 40
    open_node = "b" * 40
    loose_node = "c" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        classified = _classify_store_response(args, descriptions={
            landed_node: "landed work\nDifferential Revision: D123\n",
            open_node: "on review\nDifferential Revision: D999\n",
            loose_node: "loose work\n",
        })
        if classified is not None:
            return classified
        if "draft() & ::." in args:
            return (0, f"{landed_node}\n{open_node}\n{loose_node}\n", "")
        if any("public()" in item for item in args):
            return (0, "landed work\nDifferential Revision: D123\n", "")
        if "bookmark()" in args:
            return (0, f"{open_node}\n", "")
        return (0, "loose work\n", "")

    entry = eden.classify_drafts(runner, "/slot/checkout", "main", "d" * 40)
    assert entry["checkout"] == "main"
    assert [node for node, _s in entry["landed"]] == [landed_node]  # type: ignore[attr-defined]
    assert [node for node, _s in entry["open"]] == [open_node]  # type: ignore[attr-defined]
    assert [node for node, _s in entry["unaccounted"]] == [loose_node]  # type: ignore[attr-defined]
    # #2072: a local bookmark without a revision is not open.
    def bookmarked(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        classified = _classify_store_response(
            args, descriptions={loose_node: "loose work\n"}
        )
        if classified is not None:
            return classified
        if "draft() & ::." in args:
            return (0, f"{loose_node}\n", "")
        if "bookmark()" in args:
            return (0, f"{loose_node}\n", "")
        return (0, "loose work\n", "")
    entry = eden.classify_drafts(bookmarked, "/slot/checkout", "main", "d" * 40)
    assert entry["open"] == [] and len(entry["unaccounted"]) == 1  # type: ignore[arg-type]
    # Stale/prose trailer: open by the weaker contract, and salvage
    # bundles open as well as unaccounted (cli draft_nodes).
    def trailer(argv: Sequence[str]) -> tuple[int, str, str]:
        classified = _classify_store_response(argv, descriptions={
            loose_node: "see Differential Revision: D999 in prose\n",
        })
        if classified is not None:
            return classified
        if "draft() & ::." in list(argv):
            return (0, f"{loose_node}\n", "")
        if any("public()" in x for x in argv):
            return (0, "", "")
        return (0, "see Differential Revision: D999 in prose\n", "")
    entry = eden.classify_drafts(trailer, "/slot/checkout", "main", "d" * 40)
    assert [n for n, _s in entry["open"]] == [loose_node]  # type: ignore[attr-defined]
    assert wrkslots_cli._eden_salvage_nodes(entry) == (loose_node,)


def test_finish_accounting_counts_eden_drafts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Finish accounting for an Eden slot counts Sapling drafts (#1702)."""
    slot = tmp_path / "slot"
    (slot / "checkout").mkdir(parents=True)
    config = wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
    )
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    landed_node = "a" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if "info" in args:
            return (
                0,
                '{"mount": "/slot/checkout", "state_dir": "/slot/.eden-state/c",'
                f' "backing_repo": "/backing/repo", "checked_out_revision": "{REV}"}}',
                "",
            )
        if "status" in args:
            return (0, "", "")
        classified = _classify_store_response(args, descriptions={
            landed_node: "landed\nDifferential Revision: D7\n",
        })
        if classified is not None:
            return classified
        if "draft() & ::." in args:
            return (0, f"{landed_node}\n", "")
        if any("public()" in item for item in args):
            return (0, "landed\nDifferential Revision: D7\n", "")
        if "bookmark()" in args:
            return (0, "", "")
        return (0, "landed\nDifferential Revision: D7\n", "")

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    sink: list[dict[str, object]] = []
    safe = wrkslots_cli._assert_checkout_safe(
        config, checkout, wrkslots_cli._GitVcs(),
        accounting=True, accounting_sink=sink,
    )
    assert safe.head == REV
    assert len(sink) == 1
    entry = sink[0]
    assert [node for node, _s in entry["landed"]] == [landed_node]  # type: ignore[attr-defined]
    assert entry["unaccounted"] == []


# --------------------------------- per-checkout drafts (#1925)


def test_classify_drafts_scoped_to_own_nodes() -> None:
    """Scoped classification never sees another checkout's draft."""
    own_node = "a" * 40
    other_node = "b" * 40
    revsets: list[str] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if "-r" in args:
            revset = args[args.index("-r") + 1]
            revsets.append(revset)
            classified = _classify_store_response(
                args,
                descriptions={own_node: "own loose work\n"},
                successors={own_node: (own_node,)},
            )
            if classified is not None:
                return classified
            if revset == "draft()":
                return (0, f"{own_node}\n{other_node}\n", "")
            if revset in ("public()", "last(public(), 1000)"):
                return (0, "", "")
            if revset == "bookmark()":
                return (0, "", "")
            return (0, "own loose work\n", "")
        return (0, "own loose work\n", "")

    entry = eden.classify_drafts(
        runner, "/slot/checkout", "main", "d" * 40, own_nodes=(own_node,)
    )
    assert [node for node, _s in entry["unaccounted"]] == [own_node]  # type: ignore[attr-defined]
    assert entry["landed"] == [] and entry["open"] == []
    assert "draft()" not in revsets


def test_classify_drafts_scoped_follows_amend_successor() -> None:
    """A recorded draft is classified at its amended successor."""
    old_node = "c" * 40
    new_node = "e" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if "-r" in args:
            revset = args[args.index("-r") + 1]
            classified = _classify_store_response(
                args,
                descriptions={new_node: "amended loose work\n"},
                successors={old_node: (new_node,)},
            )
            if classified is not None:
                return classified
            if revset in ("public()", "last(public(), 1000)"):
                return (0, "", "")
            if revset == "bookmark()":
                return (0, "", "")
            return (0, "amended loose work\n", "")
        return (0, "amended loose work\n", "")

    entry = eden.classify_drafts(
        runner, "/slot/checkout", "main", new_node, own_nodes=(old_node,)
    )
    assert [node for node, _s in entry["unaccounted"]] == [new_node]  # type: ignore[attr-defined]


def test_draft_ledger_round_trip_and_refusals() -> None:
    ledger = eden.DraftLedger(
        slot="s1", checkout="main", generation=2,
        nodes=("a" * 40, "b" * 40), captured_at="2026-11-19T00:00:00+00:00",
        last_error=None,
    )
    parsed = eden.draft_ledger_from_obj(eden.draft_ledger_payload(ledger), "ledger")
    assert parsed == ledger
    bad = eden.draft_ledger_payload(ledger)
    bad["nodes"] = ["b" * 40, "a" * 40]
    with pytest.raises(eden.EdenError, match="sorted"):
        eden.draft_ledger_from_obj(bad, "ledger")
    bad = eden.draft_ledger_payload(ledger)
    bad["nodes"] = ["not-a-node"]
    with pytest.raises(eden.EdenError, match="full Sapling"):
        eden.draft_ledger_from_obj(bad, "ledger")


def _scoped_config(tmp_path: Path) -> wrkslots_cli.Config:
    (tmp_path / "slot" / "checkout").mkdir(parents=True)
    return wrkslots_cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
    )


def _scoped_runner(own_node: str, other_node: str) -> eden.Runner:
    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if "info" in args:
            return (
                0,
                '{"mount": "/slot/checkout", "state_dir": "/slot/.eden-state/c",'
                f' "backing_repo": "/backing/repo", "checked_out_revision": "{REV}"}}',
                "",
            )
        if "status" in args:
            return (0, "", "")
        classified = _classify_store_response(
            args,
            descriptions={own_node: "own loose work\n"},
            successors={
                node: (own_node,) for node in _present_nodes(args)
            },
        )
        if classified is not None:
            return classified
        if "-r" in args:
            revset = args[args.index("-r") + 1]
            if revset == "draft() & ::.":
                return (0, f"{own_node}\n", "")
            if revset.startswith("successors("):
                return (0, f"{own_node}\n", "")
            if revset == "draft()":
                return (0, f"{own_node}\n{other_node}\n", "")
            if revset in ("public()", "last(public(), 1000)"):
                return (0, "", "")
            if revset == "bookmark()":
                return (0, "", "")
            return (0, "own loose work\n", "")
        return (0, "own loose work\n", "")

    return runner


def test_finish_accounting_scoped_by_ledger(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """With a ledger, finish accounts only this checkout's drafts."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    own_node, other_node = "c" * 40, "e" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="slot", checkout="main", generation=1, nodes=(own_node,),
            captured_at="2026-11-19T00:00:00+00:00", last_error=None,
        ),
    )
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", _scoped_runner(own_node, other_node)
    )
    sink: list[dict[str, object]] = []
    wrkslots_cli._assert_checkout_safe(
        config, checkout, wrkslots_cli._GitVcs(),
        accounting=True, accounting_sink=sink,
        eden_slot="slot", eden_generation=1,
    )
    assert len(sink) == 1
    entry = sink[0]
    assert [node for node, _s in entry["unaccounted"]] == [own_node]  # type: ignore[attr-defined]
    assert other_node not in str(entry)


def test_finish_accounting_without_ledger_refuses_naming_capture(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A pre-#1925 checkout fails closed, naming capture-drafts."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner", _scoped_runner("c" * 40, "e" * 40)
    )
    sink: list[dict[str, object]] = []
    with pytest.raises(wrkslots_cli.Refusal, match=r"capture-drafts slot"):
        wrkslots_cli._assert_checkout_safe(
            config, checkout, wrkslots_cli._GitVcs(),
            accounting=True, accounting_sink=sink,
            eden_slot="slot", eden_generation=1,
        )
    assert sink == []


def test_capture_ledger_create_update_and_no_seed(tmp_path: Path) -> None:
    """Capture unions stacks, never seeds silently, records failures."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    stack = ["a" * 40]

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        return (0, "".join(f"{node}\n" for node in stack), "")

    assert wrkslots_cli._capture_eden_draft_ledger(
        config, checkout, slot="slot", generation=1, runner=runner, create=False
    ) is None
    assert not path.exists()
    created = wrkslots_cli._capture_eden_draft_ledger(
        config, checkout, slot="slot", generation=1, runner=runner, create=True
    )
    assert created is not None and created.nodes == ("a" * 40,)
    stack[:] = ["b" * 40]
    updated = wrkslots_cli._capture_eden_draft_ledger(
        config, checkout, slot="slot", generation=1, runner=runner, create=False
    )
    assert updated is not None and updated.nodes == ("a" * 40, "b" * 40)

    def failing(argv: Sequence[str]) -> tuple[int, str, str]:
        return (1, "", "daemon down")

    with pytest.raises(eden.EdenError, match="daemon down"):
        wrkslots_cli._capture_eden_draft_ledger(
            config, checkout, slot="slot", generation=1, runner=failing,
            create=False,
        )
    ledger = wrkslots_cli._load_eden_draft_ledger(
        path, slot="slot", checkout=checkout, generation=1
    )
    assert ledger is not None
    assert ledger.nodes == ("a" * 40, "b" * 40)
    assert ledger.last_error is not None and "daemon down" in ledger.last_error


def test_classify_drafts_names_hidden_own_node() -> None:
    """A hidden own draft stays unaccounted and is named as hidden."""
    node = "a" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        # No visible row, a hidden subject, and a hidden successor
        # set whose newest is the node itself.
        classified = _classify_store_response(
            argv,
            hidden_subjects={node: "hidden work"},
            hidden_successors={node: ((node, 1),)},
        )
        return classified if classified is not None else (0, "", "")

    entry = eden.classify_drafts(runner, "/m", "main", node, own_nodes=(node,))
    assert entry["hidden"] == [(node, "hidden work")]
    assert [n for n, _s in entry["unaccounted"]] == [node]  # type: ignore[attr-defined]
    refusal = wrkslots_cli._accounting_refusal("s1", [entry])
    assert f"capture-drafts s1 --disown {node}" in refusal
    assert "unhide changes visibility in the shared store" in refusal


def test_classify_drafts_unknown_node_refuses_with_rebuild() -> None:
    """A ledger node the store does not know refuses, naming repair."""
    node = "a" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        # present() on an unknown node exits 0 with no output.
        return (0, "", "")

    with pytest.raises(eden.EdenError, match="not known to the store"):
        eden.classify_drafts(runner, "/m", "main", node, own_nodes=(node,))


def test_classify_drafts_public_without_revision_is_landed() -> None:
    """A public ledger node counts landed even without a D-revision."""
    node = "a" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        classified = _classify_store_response(
            argv,
            descriptions={node: "landed silently\n"},
            successors={node: (node,)},
            public_nodes=(node,),
        )
        return classified if classified is not None else (0, "", "")

    entry = eden.classify_drafts(runner, "/m", "main", node, own_nodes=(node,))
    assert [n for n, _s in entry["landed"]] == [node]  # type: ignore[attr-defined]
    assert entry["unaccounted"] == []


def test_classify_drafts_labels_foreign_ancestor() -> None:
    """An unaccounted node by another author is labelled foreign."""
    node = "a" * 40

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        classified = _classify_store_response(
            argv,
            descriptions={node: "foreign base\n"},
            authors={node: "Other Lane <other@example.invalid>"},
            successors={node: (node,)},
        )
        return classified if classified is not None else (0, "", "")

    entry = eden.classify_drafts(
        runner, "/m", "main", node, own_nodes=(node,),
        own_author="Own Lane <own@example.invalid>",
    )
    assert [n for n, _s in entry["unaccounted"]] == [node]  # type: ignore[attr-defined]
    assert [n for n, _s in entry["foreign"]] == [node]  # type: ignore[attr-defined]
    refusal = wrkslots_cli._accounting_refusal("s1", [entry])
    assert "ancestor not authored by this checkout" in refusal


def test_capture_ledger_concurrent_captures_union(tmp_path: Path) -> None:
    """Overlapping captures under the ledger flock lose no node."""
    import threading

    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    wrkslots_cli._capture_eden_draft_ledger(
        config, checkout, slot="slot", generation=1,
        runner=lambda argv: (0, "", ""), create=True,
    )
    nodes = [f"{index:040x}" for index in range(8)]
    errors: list[BaseException] = []

    def capture(node: str) -> None:
        try:
            wrkslots_cli._capture_eden_draft_ledger(
                config, checkout, slot="slot", generation=1,
                runner=lambda argv: (0, f"{node}\n", ""), create=False,
            )
        except BaseException as exc:  # noqa: BLE001 - collected and asserted
            errors.append(exc)

    threads = [threading.Thread(target=capture, args=(node,)) for node in nodes]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert errors == []
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(config, checkout),
        slot="slot", checkout=checkout, generation=1,
    )
    assert ledger is not None and ledger.nodes == tuple(sorted(nodes))


class _EdenDraftStub:
    """Eden daemon stub plus a scripted Sapling store for CLI tests."""

    def __init__(self) -> None:
        self.daemon = _StubEdenDaemon([])
        self.stack: list[str] = []
        self.candidates: list[tuple[str, str, int, str]] = []
        self.public_nodes: set[str] = set()
        self.hidden_nodes: set[str] = set()
        self.subjects: dict[str, str] = {}
        self.authors: dict[str, str] = {}
        self.username = "Lane <lane@example.invalid>"
        self.successors_map: dict[str, list[str]] = {}

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if args[0] == "eden":
            return self.daemon(argv)
        if "root" in args:
            return self.daemon(argv)
        if "status" in args:
            return (0, "", "")
        if "config" in args:
            return (0, f"{self.username}\n", "")
        revset = args[args.index("-r") + 1] if "-r" in args else ""
        template = args[args.index("-T") + 1] if "-T" in args else ""
        # Batched classification (#3187), from the same store the
        # per-node branches below answered from: successors stay
        # inclusive and carry the map's rewrites, a hidden node
        # with no rewrite produces no visible row, and no hidden
        # successor is ever named, since the first branch below
        # always shadowed that query and returned nothing for it.
        requested = _present_nodes(args)

        def visible(node: str) -> tuple[str, ...] | None:
            if node in self.hidden_nodes and node not in self.successors_map:
                return None
            return tuple(dict.fromkeys(
                (node, *self.successors_map.get(node, ()))
            ))

        classified = _classify_store_response(
            args,
            descriptions={
                node: self.subjects.get(node, "") for node in requested
            },
            authors=self.authors,
            successors={
                node: seen for node in requested
                if (seen := visible(node)) is not None
            },
            hidden_subjects={
                node: self.subjects.get(node, "")
                for node in self.hidden_nodes
            },
            public_nodes=self.public_nodes,
        )
        if classified is not None:
            return classified
        if revset.startswith(
            ("successors(", "predecessors(", "descendants(", "public() & (")
        ):
            # Real Sapling semantics: predecessors/successors are
            # inclusive, and a bare unknown hash aborts while
            # present() never does (fifth cold review).
            import re as _re2
            wrapped = _re2.findall(r"present\(([0-9a-f]{40})\)", revset)
            bare_text = _re2.sub(r"present\([^)]*\)", "", revset)
            bare = _re2.findall(r"[0-9a-f]{40}", bare_text)
            known = (
                set(self.subjects) | set(self.stack) | self.public_nodes
                | {item[0] for item in self.candidates}
            )
            for node in bare:
                if node not in known:
                    return (255, "", f"abort: unknown revision '{node}'!")
            inputs = wrapped + bare
            if revset.startswith("public()"):
                result = [node for node in inputs if node in self.public_nodes]
            elif revset.startswith("successors("):
                result = [
                    node for node in inputs
                    if node not in self.hidden_nodes
                    or node in self.successors_map
                ]
                for node in inputs:
                    for item in self.successors_map.get(node, []):
                        if item not in result:
                            result.append(item)
            else:
                result = list(inputs)
            return (0, "".join(f"{node}\n" for node in result), "")
        if revset == "draft() & ::.":
            return (0, "".join(f"{node}\n" for node in self.stack), "")
        if revset == "draft() - ::.":
            return (0, "".join(
                f"{node}|{author}|{when} +0000|{subject}\n"
                for node, author, when, subject in self.candidates
            ), "")
        if "--hidden" in args:
            import re as _re
            found = _re.findall(r"[0-9a-f]{40}", revset)
            node = found[0] if found else ""
            if node not in self.hidden_nodes:
                return (1, "", "hidden")
            if revset.startswith("successors("):
                return (0, f"{node}|1|{self.subjects.get(node, '')}\n", "")
            return (0, f"{node}\n{self.subjects.get(node, '')}", "")
        if revset.startswith("successors(present("):
            node = revset[len("successors(present("):-2]
            if node in self.successors_map:
                return (0, "".join(
                    f"{item}\n" for item in self.successors_map[node]
                ), "")
            if node in self.hidden_nodes:
                return (0, "", "")
            return (0, f"{node}\n" if node in self.subjects else "", "")
        if revset.startswith("public() &"):
            node = revset.rsplit("(", 1)[-1][:-1]
            return (0, f"{node}\n" if node in self.public_nodes else "", "")
        if revset in ("public()", "last(public(), 1000)", "bookmark()"):
            return (0, "", "")
        if template == "{author}":
            return (0, self.authors.get(revset, ""), "")
        if template == "{desc}":
            return (0, self.subjects.get(revset, ""), "")
        return (0, "", "")


def _cli_args(root: Path, *argv: str) -> argparse.Namespace:
    parser = wrkslots_cli._build_parser()
    return parser.parse_args(
        ["--project-root", str(root), "--machine", "node-a", *argv]
    )


def test_eden_cli_create_heartbeat_finish_and_migration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """End to end: create, heartbeat, capture, finish (#1925 D1)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    own, abandoned, foreign = "c" * 40, "d" * 40, "e" * 40
    stub.subjects = {own: "own work", abandoned: "abandoned own stack",
                     foreign: "other lane work"}
    stub.authors = {own: "Lane <lane@example.invalid>",
                    abandoned: "Lane <lane@example.invalid>",
                    foreign: "Other <other@example.invalid>"}

    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.generation == 1 and ledger.nodes == ()

    # The lane works; heartbeat captures its stack.
    stub.stack = [own]
    heartbeat = _cli_args(
        root, "heartbeat", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    assert heartbeat.handler(heartbeat) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == (own,)

    def finish() -> argparse.Namespace:
        return _cli_args(
            root, "finish", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            "--validation", "e2e test",
        )

    args = finish()
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        args.handler(args)
    assert own in str(refused.value) and foreign not in str(refused.value)

    # Migration: a pre-change slot has no ledger and two stacks off
    # its current one. First capture lists and refuses; the operator
    # includes the abandoned own stack and only that enters.
    ledger_path.unlink()
    stub.candidates = [
        (abandoned, stub.authors[abandoned], 4_000_000_000, "abandoned own stack"),
        (foreign, stub.authors[foreign], 4_000_000_000, "other lane work"),
    ]
    capture = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    with pytest.raises(wrkslots_cli.Refusal) as listed:
        capture.handler(capture)
    assert abandoned in str(listed.value) and foreign in str(listed.value)
    assert not ledger_path.exists()
    capture = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--include", abandoned, "--disown", foreign,
    )
    assert capture.handler(capture) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None
    assert set(ledger.nodes) == {own, abandoned} and foreign not in ledger.nodes
    assert [node for node, _by, _at in ledger.disowned] == [foreign]

    # Once the own drafts are public, finish passes end to end.
    stub.public_nodes = {own, abandoned}
    args = finish()
    assert args.handler(args) == 0


def test_finish_refuses_moved_off_despite_identity_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Attribution scopes with no identity configured at all (B1).

    The project configures no identity; a draft no slot's ledger
    records still refuses the real finish command, whatever author
    Sapling put on it.
    """
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    current, moved_off = "b" * 40, "a" * 40
    stub.subjects = {current: "current work", moved_off: "moved off work"}
    stub.authors = {
        current: stub.username, moved_off: stub.username,
    }
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    stub.stack = [current]
    stub.public_nodes = {current}
    stub.candidates = [
        (moved_off, stub.username, 4_000_000_000, "moved off work")
    ]
    args = _cli_args(
        root, "finish", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--validation", "mismatch test",
    )
    with pytest.raises(wrkslots_cli.Refusal, match=moved_off):
        args.handler(args)
    record = wrkslots_cli._load_active(config).slots[0]
    assert record.handoff is None


def test_finish_last_error_survives_plain_capture(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A failed capture clears only through explicit judgement (B2)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    current = "b" * 40
    stub.subjects = {current: "current work"}
    stub.authors = {current: stub.username}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    checkout = record.checkouts[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    stub.stack = [current]
    stub.public_nodes = {current}
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="eden-a", checkout="main", generation=1,
            nodes=(current,), captured_at="2026-01-01T00:00:00+00:00",
            last_error="Sapling accounting failed: boom",
        ),
    )

    def finish() -> argparse.Namespace:
        return _cli_args(
            root, "finish", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            "--validation", "gap test",
        )

    args = finish()
    with pytest.raises(wrkslots_cli.Refusal, match="failed draft capture"):
        args.handler(args)
    # A plain capture-drafts does not clear the gap either.
    plain = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    assert plain.handler(plain) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=checkout, generation=1
    )
    assert ledger is not None and ledger.last_error is not None
    args = finish()
    with pytest.raises(wrkslots_cli.Refusal, match="failed draft capture"):
        args.handler(args)
    # A judgement rebuild clears it; finish then passes.
    rebuild = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild",
    )
    assert rebuild.handler(rebuild) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=checkout, generation=1
    )
    assert ledger is not None and ledger.last_error is None
    args = finish()
    assert args.handler(args) == 0


def test_rebuild_blanket_never_disowns_successor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A recorded draft's successor needs per-node judgement (S1)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    recorded, successor = "c" * 40, "d" * 40
    stub.subjects = {recorded: "own work", successor: "own work rewritten"}
    stub.authors = {recorded: stub.username, successor: stub.username}
    stub.successors_map = {recorded: [successor]}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    checkout = record.checkouts[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="eden-a", checkout="main", generation=1,
            nodes=(recorded,), captured_at="2026-01-01T00:00:00+00:00",
            last_error=None,
        ),
    )
    stub.candidates = [
        (recorded, stub.username, 4_000_000_000, "own work"),
        (successor, stub.username, 4_000_000_000, "own work rewritten"),
    ]

    def capture(*extra: str) -> argparse.Namespace:
        return _cli_args(
            root, "capture-drafts", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            *extra,
        )

    for _ in range(2):
        blanket = capture(
            "--rebuild", "--disown", recorded, "--none-of-these-are-mine"
        )
        with pytest.raises(wrkslots_cli.Refusal, match="successor"):
            blanket.handler(blanket)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=checkout, generation=1
    )
    assert ledger is not None
    assert successor not in [node for node, _b, _a in ledger.disowned]


def test_blanket_never_clears_recorded_by_candidate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """--none-of-these-are-mine never disowns a sibling's draft (E1)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    sibling_node = "f" * 40
    stub.subjects = {sibling_node: "sibling work"}
    stub.authors = {sibling_node: stub.username}
    monkeypatch.setattr(
        wrkslots_cli, "_sibling_draft_nodes",
        lambda _c, _s, _r=None: ((sibling_node,), {sibling_node: "sibling"}),
    )
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(
        config, record.checkouts[0]
    )
    ledger_path.unlink()
    stub.candidates = [
        (sibling_node, stub.username, 4_000_000_000, "sibling work")
    ]

    def capture(*extra: str) -> argparse.Namespace:
        return _cli_args(
            root, "capture-drafts", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            *extra,
        )

    for _ in range(2):
        blanket = capture("--none-of-these-are-mine")
        with pytest.raises(wrkslots_cli.Refusal, match="recorded-by=sibling"):
            blanket.handler(blanket)
    assert not ledger_path.exists()


def test_capture_drafts_needs_owner_and_rebuild_repairs_corrupt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """capture-drafts refuses strangers; --rebuild repairs corruption."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])

    anonymous = _cli_args(root, "capture-drafts", "eden-a")
    with pytest.raises(wrkslots_cli.Refusal, match="needs its owner"):
        anonymous.handler(anonymous)

    ledger_path.write_text("{corrupt", encoding="utf-8")
    with pytest.raises(wrkslots_cli.Refusal, match="malformed JSON"):
        wrkslots_cli._eden_scoped_draft_nodes(
            config, record.checkouts[0], slot="eden-a", generation=1,
            runner=stub,
        )
    rebuild = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="unreadable"):
        rebuild.handler(rebuild)
    rebuild = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild", "--acknowledge-unreadable-ledger",
    )
    assert rebuild.handler(rebuild) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == ()


def test_capture_rebuild_carries_hidden_and_generation_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """--rebuild re-judges recorded nodes; generation is free (#2067)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    hidden = "d" * 40
    stub.subjects = {hidden: "hidden own work"}
    stub.authors = {hidden: "Lane <lane@example.invalid>"}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])
    stub.stack = [hidden]
    heartbeat = _cli_args(
        root, "heartbeat", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    assert heartbeat.handler(heartbeat) == 0

    # A generation bump (transfer-owner, supersede) must not strand
    # automatic captures: the ledger is per slot and checkout.
    captured = wrkslots_cli._capture_eden_draft_ledger(
        config, record.checkouts[0], slot="eden-a", generation=7,
        runner=stub, create=False,
    )
    assert captured is not None and captured.nodes == (hidden,)

    stub.stack = []
    stub.hidden_nodes = {hidden}
    stub.candidates = [
        (hidden, "Lane <lane@example.invalid>", 4_000_000_000, "hidden own work")
    ]
    # A rebuild lists the recorded hidden node and refuses until the
    # operator judges it: nothing is carried automatically.
    rebuild = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="no ledger was written"):
        rebuild.handler(rebuild)
    keep = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild", "--include", hidden,
    )
    assert keep.handler(keep) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == (hidden,)

    # An explicitly named hidden node may be disowned (#2067 remedy
    # for polluted ledgers): attribution only, audit-recorded.
    disown = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--rebuild", "--disown", hidden,
    )
    assert disown.handler(disown) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == ()
    assert [node for node, _by, _at in ledger.disowned] == [hidden]


def test_capture_first_lists_older_drafts_and_records_disown(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Drafts older than the slot are listed, judged and recorded."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    old = "d" * 40
    stub.subjects = {old: "backdated own work"}
    stub.authors = {old: "Lane <lane@example.invalid>"}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])
    ledger_path.unlink()
    stub.candidates = [(old, stub.authors[old], 1_000_000, "backdated own work")]

    capture = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    with pytest.raises(wrkslots_cli.Refusal) as listed:
        capture.handler(capture)
    assert old in str(listed.value) and "date=1970-01-12" in str(listed.value)
    assert not ledger_path.exists()

    capture = _cli_args(
        root, "capture-drafts", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--disown", old,
    )
    assert capture.handler(capture) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == ()
    assert [(n, b) for n, b, _a in ledger.disowned] == [(old, "agent-eden")]


def test_capture_after_real_transfer_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A real transfer-owner generation bump strands no capture."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    node = "c" * 40
    stub.subjects = {node: "successor work"}
    sleeper = subprocess.Popen(["sleep", "30"])
    try:
        assert wrkslots_cli._cmd_create(
            _eden_create_args(root, owner_pid=sleeper.pid)
        ) == 0
    finally:
        sleeper.terminate()
        sleeper.wait()
    transfer = _cli_args(
        root, "transfer-owner", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    assert transfer.handler(transfer) == 0
    record = wrkslots_cli._load_active(config).slots[0]

    stub.stack = [node]
    heartbeat = _cli_args(
        root, "heartbeat", "eden-a", "--agent", "agent-eden",
        "--owner-pid", str(os.getpid()),
        "--expected-generation", str(record.generation),
    )
    assert heartbeat.handler(heartbeat) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0]),
        slot="eden-a", checkout=record.checkouts[0],
        generation=record.generation,
    )
    assert ledger is not None and ledger.nodes == (node,)


def test_capture_none_needs_shown_list_and_never_covers_recorded(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """--none-of-these-are-mine: two-step, and never over recorded."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    own, foreign = "c" * 40, "e" * 40
    stub.subjects = {own: "own work", foreign: "other lane work"}
    stub.authors = {own: "Lane <l@example.invalid>",
                    foreign: "Other <o@example.invalid>"}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])
    ledger_path.unlink()
    stub.candidates = [(foreign, stub.authors[foreign], 1_000_000_000,
                        "other lane work")]

    def capture(*extra: str) -> argparse.Namespace:
        return _cli_args(
            root, "capture-drafts", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            *extra,
        )

    first = capture("--none-of-these-are-mine")
    with pytest.raises(wrkslots_cli.Refusal, match="has now been shown") as shown:
        first.handler(first)
    # The refusal that writes the shown-list marker prints every
    # candidate node id, so the rerun can never disown unseen work.
    assert foreign in str(shown.value)
    assert not ledger_path.exists()
    second = capture("--none-of-these-are-mine")
    assert second.handler(second) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == ()
    assert [n for n, _b, _a in ledger.disowned] == [foreign]

    # A recorded draft is never covered by the blanket: it needs
    # its own per-node --disown, so the blanket run refuses.
    stub.stack = [own]
    stub.candidates = [(own, stub.authors[own], 4_000_000_000, "own work")]
    repeat = capture()
    assert repeat.handler(repeat) == 0
    stub.stack = []
    blanket = capture("--rebuild", "--none-of-these-are-mine")
    with pytest.raises(wrkslots_cli.Refusal, match="Judge every listed"):
        blanket.handler(blanket)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=record.checkouts[0], generation=1
    )
    assert ledger is not None and ledger.nodes == (own,)


def test_bulk_judgement_on_busy_shared_store(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Busy store, one identity: bulk judgement stays practical (#2067).

    21 sibling checkouts x 5 drafts each, all dated after the slot
    was created, list 105 foreign candidates at finish, plus the
    slot's one moved-off draft. Possibly-yours candidates need
    per-node judgement, so the bulk path is --disown-from with the
    listed nodes (each audit-recorded); afterwards no candidate
    remains unjudged.
    """
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    stub = _EdenDraftStub()
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    author = "Lane <lane@example.invalid>"
    foreign = [f"{index:040x}" for index in range(1, 106)]
    abandoned = "a" * 40
    stub.subjects = {node: f"sibling work {node[:6]}" for node in foreign}
    stub.subjects[abandoned] = "moved off work"
    stub.authors = {node: author for node in [*foreign, abandoned]}
    assert wrkslots_cli._cmd_create(_eden_create_args(root)) == 0
    record = wrkslots_cli._load_active(config).slots[0]
    checkout = record.checkouts[0]
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    ledger_path.unlink()
    stub.candidates = [
        *((node, author, 4_000_000_000, stub.subjects[node]) for node in foreign),
        (abandoned, author, 4_000_000_000, "moved off work"),
    ]

    # The finish-time measure: every same-identity draft created
    # after the slot, outside its stack and ledger, lists once.
    unjudged = eden.unjudged_candidates(
        stub, str(checkout.path), own_nodes=(), disowned=(),
    )
    assert len(unjudged) == 106

    def capture(*extra: str) -> argparse.Namespace:
        return _cli_args(
            root, "capture-drafts", "eden-a", "--agent", "agent-eden",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            *extra,
        )

    first = capture()
    with pytest.raises(wrkslots_cli.Refusal, match="no ledger was written"):
        first.handler(first)
    disown_file = tmp_path / "foreign-nodes.txt"
    disown_file.write_text(
        "# sibling work, judged from the listing\n"
        + "\n".join(foreign) + "\n",
        encoding="utf-8",
    )
    bulk = capture(
        "--include", abandoned, "--disown-from", str(disown_file)
    )
    assert bulk.handler(bulk) == 0
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="eden-a", checkout=checkout, generation=1
    )
    assert ledger is not None
    assert abandoned in ledger.nodes
    assert sorted(node for node, _by, _at in ledger.disowned) == foreign
    assert eden.unjudged_candidates(
        stub, str(checkout.path), own_nodes=ledger.nodes,
        disowned=tuple(node for node, _by, _at in ledger.disowned),
    ) == ()


def test_sibling_draft_nodes_reads_other_ledgers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Sibling ledgers are read for attribution marks, never written."""
    config = _scoped_config(tmp_path)
    # Each checkout sits in its own slot directory, as a valid row's
    # does: the sibling ledger is found through the sibling record's
    # directory (#2698), never through the finishing slot's.
    checkout = dataclasses.replace(
        wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]"),
        path="slot/checkout",
    )
    sibling_checkout = dataclasses.replace(
        checkout, name="other", path="sibling/checkout"
    )
    node_a, node_b = "a" * 40, "b" * 40
    for slot_name, item, slot_nodes in (
        ("slot", checkout, (node_a,)),
        ("sibling", sibling_checkout, (node_b,)),
    ):
        path = wrkslots_cli._eden_draft_ledger_path(config, item)
        wrkslots_cli._write_eden_draft_ledger(
            path,
            eden.DraftLedger(
                slot=slot_name, checkout=item.name, generation=1,
                nodes=slot_nodes, captured_at=None, last_error=None,
            ),
        )
    record = checkout
    own_record = dataclasses.replace(
        wrkslots_cli.ActiveRecord(
            slot="slot", agent="a", task="t", purpose="p",
            slot_type="agent", machine="node-a", generation=1,
            created_at="2026-01-01T00:00:00+00:00",
            heartbeat_at="2026-01-01T00:00:00+00:00",
            heartbeat_ttl_seconds=60, owner=None,
            coordinator_lease=None, coordinator_recovery_note=None,  # type: ignore[arg-type]
            handoff=None, checkouts=(record,),
        )
    )
    sibling_record = dataclasses.replace(
        own_record, slot="sibling", checkouts=(sibling_checkout,)
    )
    state = wrkslots_cli.ActiveState(
        machine="node-a", revision=1, slots=(own_record, sibling_record)
    )
    monkeypatch.setattr(wrkslots_cli, "_load_active", lambda _c: state)
    nodes, slots = wrkslots_cli._sibling_draft_nodes(config, "slot")
    assert nodes == (node_b,)
    assert slots == {node_b: "sibling"}


def test_remove_mode_filters_unrelated_candidates(tmp_path: Path) -> None:
    """Remove recheck: only own successors/descendants refuse (S3)."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    own, child, foreign = "a" * 40, "b" * 40, "f" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(own,), captured_at=None, last_error=None),
    )

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        revset = args[args.index("-r") + 1] if "-r" in args else ""
        if revset == "draft() & ::.":
            return (0, "", "")
        if revset == "draft() - ::.":
            return (0, f"{child}|L <l@e.invalid>|4000000000 +0000|child work\n"
                       f"{foreign}|L <l@e.invalid>|4000000000 +0000|foreign work\n", "")
        if revset.startswith("successors("):
            return (0, f"{own}\n", "")
        if "descendants(" in revset:
            return (0, f"{own}\n{child}\n", "")
        if revset.startswith("predecessors("):
            return (0, f"{own}\n", "")
        return (0, "", "")

    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            created_at="2020-01-01T00:00:00+00:00",
            candidates_since="2026-01-01T00:00:00+00:00",
        )
    message = str(refused.value)
    assert child in message and foreign not in message
    assert "no checkout was removed" in message


def test_draft_ledger_tmp_leftover_names_manual_remedy(tmp_path: Path) -> None:
    """A crashed capture's .tmp file names its real remedy."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    path.parent.mkdir(parents=True, exist_ok=True)
    (path.parent / f"{path.name}.tmp.123").write_text("partial")
    with pytest.raises(wrkslots_cli.StateError, match="remove that .tmp file by hand"):
        wrkslots_cli._write_eden_draft_ledger(
            path,
            eden.DraftLedger(slot="slot", checkout="main", generation=1,
                             nodes=(), captured_at=None, last_error=None),
        )


def test_hidden_query_failure_refuses_not_drops() -> None:
    """A failed hidden query is an error, never an unknown node (#3187).

    The failure asymmetry survives batching, and this checks both
    halves of it. The subject query decides whether a hidden draft
    exists, so its failure refuses by name. The successor query
    only improves the name in that refusal, so the same failure
    there leaves the recorded node named rather than dropping it
    or refusing the whole classification.
    """
    node = "a" * 40

    def subjects_fail(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        template = args[args.index("-T") + 1] if "-T" in args else ""
        if "subject=" in template:
            return (1, "", "daemon boom")
        classified = _classify_store_response(args)
        return classified if classified is not None else (0, "", "")

    with pytest.raises(eden.EdenError, match="hidden query failed"):
        eden.classify_drafts(
            subjects_fail, "/m", "main", node, own_nodes=(node,)
        )

    def successors_fail(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        template = args[args.index("-T") + 1] if "-T" in args else ""
        if "--hidden" in args and "revset('successors" in template:
            return (1, "", "daemon boom")
        classified = _classify_store_response(
            args, hidden_subjects={node: "hidden work"}
        )
        return classified if classified is not None else (0, "", "")

    entry = eden.classify_drafts(
        successors_fail, "/m", "main", node, own_nodes=(node,)
    )
    assert entry["hidden"] == [(node, "hidden work")]



def test_classify_drafts_batches_250_ledger_nodes() -> None:
    """250 ledger nodes cost chunk calls, not a call a node (#3187).

    The store holds 240 visible nodes and 10 hidden ones with a
    newer hidden successor each, and the ledger repeats a hidden
    node and a visible one. Recording every argv lets this assert
    the chunk sizes rather than only a total, which is what stops a
    later edit quietly going back to a call a node while keeping
    the total plausible for small ledgers. The classification
    assertions ride along, because batching is only worth having
    if the ledger's order, the duplicate hidden node, the trailer
    short-circuit before the public query and the newest hidden
    successor's name all survive it.
    """
    nodes = [f"{index + 1:040x}" for index in range(250)]
    visible, hidden = nodes[:240], nodes[240:]
    newest = {node: f"{1000 + index:040x}" for index, node in enumerate(hidden)}
    descriptions = {node: f"loose {index}\n" for index, node in enumerate(visible)}
    for node in visible[:30]:
        descriptions[node] = "landed work\nDifferential Revision: D123\n"
    descriptions[visible[30]] = "landed silently\n"
    descriptions[visible[31]] = "on review\nDifferential Revision: D999\n"
    descriptions[visible[32]] = "foreign base\n"
    seen: list[list[str]] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        seen.append(args)
        classified = _classify_store_response(
            args,
            descriptions=descriptions,
            authors={visible[32]: "Other Lane <other@example.invalid>"},
            successors={node: (node,) for node in visible},
            hidden_subjects={
                **{node: "hidden recorded" for node in hidden},
                **{node: "hidden newest" for node in newest.values()},
            },
            hidden_successors={
                node: ((node, 1), (newest[node], 2)) for node in hidden
            },
            public_nodes=(visible[30],),
        )
        if classified is not None:
            return classified
        if "last(public(), 1000)" in args:
            return (0, "landed work\nDifferential Revision: D123\n", "")
        raise AssertionError(f"unexpected Sapling call: {args}")

    entry = eden.classify_drafts(
        runner, "/m", "main", visible[0],
        own_nodes=tuple([*nodes, hidden[-1], visible[0]]),
        own_author="Own Lane <own@example.invalid>",
    )

    def chunks(marker: str, *, hidden_query: bool | None = None) -> list[list[str]]:
        found = []
        for args in seen:
            template = args[args.index("-T") + 1] if "-T" in args else ""
            revset = args[args.index("-r") + 1] if "-r" in args else ""
            if marker not in template and marker not in revset:
                continue
            if hidden_query is not None and ("--hidden" in args) != hidden_query:
                continue
            if marker == "|json" and "subject=" in template:
                continue
            found.append(_present_nodes(args))
        return found

    assert chunks("revset('successors", hidden_query=False) == [
        nodes[:200], nodes[200:],
    ]
    assert chunks("subject=") == [
        hidden, [newest[node] for node in hidden],
    ]
    assert chunks("revset('successors", hidden_query=True) == [hidden]
    assert chunks("|json") == [visible[:200], visible[200:]]
    # The 30 trailer-landed nodes never reach the public query.
    assert chunks("public() & (") == [visible[30:230], visible[230:]]
    assert len(seen) == 10, seen
    assert [n for n, _s in entry["landed"]] == [*visible[:30], visible[30]]  # type: ignore[attr-defined]
    assert [n for n, _s in entry["open"]] == [visible[31]]  # type: ignore[attr-defined]
    assert [n for n, _s in entry["foreign"]] == [visible[32]]  # type: ignore[attr-defined]
    expected_hidden = [(newest[node], "hidden newest") for node in hidden]
    assert entry["hidden"] == [*expected_hidden, expected_hidden[-1]]
    assert entry["hidden_own"][0] == (  # type: ignore[index]
        hidden[0], newest[hidden[0]], "hidden newest",
    )
    assert len(entry["unaccounted"]) == 11 + 208  # type: ignore[arg-type]

    # An empty ledger asks Sapling nothing but the public history,
    # since real Sapling rejects an empty revision set outright.
    seen.clear()
    empty = eden.classify_drafts(
        runner, "/m", "main", visible[0], own_nodes=()
    )
    assert empty["unaccounted"] == [] and len(seen) == 1
    assert "last(public(), 1000)" in seen[0]


def test_scoped_finish_ignores_store_wide_journal(tmp_path: Path) -> None:
    """A store-wide journal never attributes foreign drafts (#2067).

    On an Eden mount sharing one backing repo, `sl journal` names
    other checkouts' drafts. Finish accounting must not read it:
    the own set is the ledger plus this mount's current stack.
    """
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    own = "a" * 40
    foreign = "f" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(), captured_at=None, last_error=None),
    )
    seen: list[list[str]] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        seen.append(args)
        if "config" in args:
            return (0, "Lane <lane@example.invalid>\n", "")
        if "journal" in args:
            return (0, f"{foreign[:12]} -> {foreign[:12]} other lane\n", "")
        revset = args[args.index("-r") + 1] if "-r" in args else ""
        if revset == "draft() & ::.":
            return (0, f"{own}\n", "")
        if revset == "draft()":
            return (0, f"{own}\n{foreign}\n", "")
        if revset.startswith("successors("):
            return (0, f"{foreign}\n", "")
        return (0, "", "")

    scoped = wrkslots_cli._eden_scoped_draft_nodes(
        config, checkout, slot="slot", generation=1, runner=runner
    )
    assert scoped == (own,)
    assert all("journal" not in args for args in seen)
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="slot", checkout=checkout, generation=1
    )
    assert ledger is not None and ledger.nodes == (own,)


def test_classify_shared_store_counts_only_own(tmp_path: Path) -> None:
    """Shared store, many foreign drafts: only own classify (#2067).

    Deterministic fake Sapling: the store holds the slot's landed,
    open and unaccounted drafts plus a crowd of foreign drafts.
    Neither the stack reading nor the ledger reading may count,
    list, or even query the store-wide `draft()` set as own work.
    """
    landed_node = "a" * 40
    open_node = "b" * 40
    loose_node = "c" * 40
    foreign = [f"{i:040x}" for i in range(1, 60)]
    revsets: list[str] = []

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        if "-r" in args:
            revset = args[args.index("-r") + 1]
            revsets.append(revset)
            classified = _classify_store_response(
                args,
                descriptions={
                    landed_node: "landed work\nDifferential Revision: D123\n",
                    open_node: "on review\nDifferential Revision: D999\n",
                    loose_node: "loose work\n",
                },
                successors={
                    node: (node,)
                    for node in (landed_node, open_node, loose_node)
                },
            )
            if classified is not None:
                return classified
            if revset == "draft() & ::.":
                return (0, f"{landed_node}\n{open_node}\n{loose_node}\n", "")
            if revset == "draft()":
                return (0, "".join(f"{n}\n" for n in foreign), "")
            if revset in ("public()", "last(public(), 1000)"):
                return (0, "landed work\nDifferential Revision: D123\n", "")
            if revset == "bookmark()":
                return (0, f"{open_node}\n", "")
            return (0, "loose work\n", "")
        return (0, "loose work\n", "")

    stack_entry = eden.classify_drafts(runner, "/m", "main", "d" * 40)
    assert "last(public(), 1000)" in revsets
    assert [n for n, _s in stack_entry["landed"]] == [landed_node]  # type: ignore[attr-defined]
    assert [n for n, _s in stack_entry["open"]] == [open_node]  # type: ignore[attr-defined]
    assert [n for n, _s in stack_entry["unaccounted"]] == [loose_node]  # type: ignore[attr-defined]
    assert "draft()" not in revsets
    assert not any(node in str(stack_entry) for node in foreign)

    revsets.clear()
    ledger_entry = eden.classify_drafts(
        runner, "/m", "main", "d" * 40,
        own_nodes=(landed_node, open_node, loose_node),
    )
    assert [n for n, _s in ledger_entry["landed"]] == [landed_node]  # type: ignore[attr-defined]
    assert [n for n, _s in ledger_entry["open"]] == [open_node]  # type: ignore[attr-defined]
    assert [n for n, _s in ledger_entry["unaccounted"]] == [loose_node]  # type: ignore[attr-defined]
    assert "draft()" not in revsets
    assert not any(node in str(ledger_entry) for node in foreign)



def test_real_sl_batched_classify_hidden_chain_and_forging_desc(
    tmp_path: Path,
) -> None:
    """One batched classify over real Sapling, awkward nodes together (#3187).

    A stub can only render what the code expects, so this is the
    case that proves the templates themselves. The ledger holds an
    amended-then-hidden chain beside a visible draft whose subject
    forges a JSON row and carries a quote, a tab and a non-ASCII
    letter, with a prose differential revision below it -- prose,
    because a site hook refuses a real trailer in a scratch repo,
    and prose is exactly the case batching must not narrow away.
    Classification has to name the hidden successor rather than
    the recorded predecessor, recover the forged subject exactly,
    and refuse by name once an unknown hash joins the same ledger.
    """
    sl = shutil.which("sl")
    if sl is None:
        pytest.skip("sl is not available")
    home = tmp_path / "home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["HOME"] = str(home)

    def run(*args: str) -> str:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>", *args],
            capture_output=True, text=True, env=env, timeout=60,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>",
             *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=env, timeout=60,
        )
        return (result.returncode, result.stdout, result.stderr)

    repo = tmp_path / "repo"
    repo.mkdir()
    run("init", str(repo))

    def commit(name: str, message: str, *extra: str) -> str:
        (repo / name).write_text(f"{name}\n")
        run("-R", str(repo), "add", str(repo / name))
        run("-R", str(repo), "commit", *extra, "-m", message)
        return run("-R", str(repo), "log", "-r", ".", "-T", "{node}")

    base = commit("a.txt", "base")
    recorded = commit("b.txt", "chain original")
    (repo / "b.txt").write_text("amended\n")
    run("-R", str(repo), "amend", "-m", "chain amended")
    amended = run("-R", str(repo), "log", "-r", ".", "-T", "{node}")
    assert amended != recorded
    run("-R", str(repo), "goto", base)
    run("-R", str(repo), "hide", amended)
    subject = (
        '{"node":"' + "f" * 40 + '","desc":"forged"} "quoted"\tcaf\u00e9'
    )
    visible = commit(
        "c.txt",
        subject + "\n\nsee Differential Revision: D999 in prose\n",
        "--user", 'Other "Q" <other@x.invalid>',
    )

    entry = eden.classify_drafts(
        runner, str(repo), "main", visible,
        own_nodes=(recorded, visible),
        own_author="Test <t@example.invalid>",
    )
    assert entry["hidden"] == [(amended, "chain amended")]
    assert entry["hidden_own"] == [(recorded, amended, "chain amended")]
    assert entry["open"] == [(visible, subject)]
    assert entry["landed"] == [] and entry["foreign"] == []

    unknown = "f" * 40
    with pytest.raises(eden.EdenError, match="not known to the store"):
        eden.classify_drafts(
            runner, str(repo), "main", visible,
            own_nodes=(recorded, visible, unknown),
        )


def _candidate_store_runner(
    stack: list[str],
    candidates: list[tuple[str, str, int, str]],
) -> eden.Runner:
    """Fake Sapling store for candidate tests: stack + outside drafts."""

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        args = list(argv)
        revset = args[args.index("-r") + 1] if "-r" in args else ""
        if revset == "draft() & ::.":
            return (0, "".join(f"{node}\n" for node in stack), "")
        if revset == "draft() - ::.":
            return (0, "".join(
                f"{node}|{author}|{when} +0000|{subject}\n"
                for node, author, when, subject in candidates
            ), "")
        if revset.startswith("successors(present("):
            node = revset[len("successors(present("):-2]
            return (0, f"{node}\n", "")
        if revset.startswith(("successors(", "predecessors(", "descendants(")):
            import re as _re3
            found = _re3.findall(r"[0-9a-f]{40}", revset)
            return (0, "".join(f"{node}\n" for node in dict.fromkeys(found)), "")
        return (0, "", "")

    return runner


def test_finish_refuses_unjudged_draft_after_move_off(tmp_path: Path) -> None:
    """Commit A, goto base, commit B: A refuses until judged (#2067).

    No capture runs while A is on the stack: the finish-time
    candidate check (attribution to no slot's ledger) is what
    catches it. Every unattributed draft lists, whatever its
    author or date; recent ones are marked possibly-yours.
    """
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    moved_off = "a" * 40
    current = "b" * 40
    foreign = "f" * 40
    old_own = "e" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(), captured_at=None, last_error=None),
    )
    author = "Lane <lane@example.invalid>"
    runner = _candidate_store_runner(
        [current],
        [
            (moved_off, author, 4_000_000_000, "moved off work"),
            (foreign, "Other <other@example.invalid>", 4_000_000_000, "other lane"),
            (old_own, author, 1, "predates the slot"),
        ],
    )
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            author=author, created_at="2026-01-01T00:00:00+00:00",
        )
    message = str(refused.value)
    assert moved_off in message and "moved off work" in message
    assert "possibly-yours" in message and "predates-slot" in message
    assert foreign in message and old_own in message

    # Judging A into the ledger and disowning the rest closes the
    # refusal; A then classifies as this slot's unaccounted work.
    judged = wrkslots_cli._capture_eden_draft_ledger(
        config, checkout, slot="slot", generation=1, runner=runner,
        create=False, include_nodes=(moved_off,),
        disown_nodes=(foreign, old_own), actor="op",
    )
    assert judged is not None and moved_off in judged.nodes
    scoped = wrkslots_cli._eden_scoped_draft_nodes(
        config, checkout, slot="slot", generation=1, runner=runner,
        author=author, created_at="2026-01-01T00:00:00+00:00",
    )
    assert set(scoped) == {moved_off, current}


def test_finish_refuses_unjudged_hidden_draft(tmp_path: Path) -> None:
    """Commit A, then hide it before any capture: still refused."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    hidden_own = "a" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(), captured_at=None, last_error=None),
    )
    author = "Lane <lane@example.invalid>"
    # The hidden draft is visible only to the --hidden candidate
    # query, which the fake serves identically; Sapling draft()
    # without --hidden would not list it at all.
    runner = _candidate_store_runner(
        [], [(hidden_own, author, 4_000_000_000, "hidden work")]
    )
    with pytest.raises(wrkslots_cli.Refusal, match=hidden_own):
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            author=author, created_at="2026-01-01T00:00:00+00:00",
        )


def test_rebuild_refuses_unjudged_stack_leaver(tmp_path: Path) -> None:
    """A recorded node leaving the stack mid-rebuild refuses (fix 5)."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    recorded = "a" * 40
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(recorded,), captured_at=None, last_error=None),
    )
    runner = _candidate_store_runner([], [])
    with pytest.raises(eden.EdenError, match="neither on the stack nor judged"):
        wrkslots_cli._capture_eden_draft_ledger(
            config, checkout, slot="slot", generation=1, runner=runner,
            create=False, rebuild=True, replace=True, actor="op",
        )
    ledger = wrkslots_cli._load_eden_draft_ledger(
        ledger_path, slot="slot", checkout=checkout, generation=1
    )
    assert ledger is not None and ledger.nodes == (recorded,)


def test_failed_capture_gap_refuses_without_scope(tmp_path: Path) -> None:
    """A recorded capture failure is not cleared by later success."""
    config = _scoped_config(tmp_path)
    checkout = wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]")
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(slot="slot", checkout="main", generation=1,
                         nodes=(), captured_at=None,
                         last_error="Sapling accounting failed: boom"),
    )
    runner = _candidate_store_runner([], [])
    with pytest.raises(wrkslots_cli.Refusal, match="failed draft capture"):
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
        )


def test_real_sl_attribution_without_author_match(tmp_path: Path) -> None:
    """Real Sapling: attribution scopes with no author match (#2067).

    Commits carry authors from SL_USER and -u that match neither
    ui.username nor any configured identity, ui.username itself is
    unset for the accounting runner, and an sl config failure is
    irrelevant because accounting never reads it. The slot's own
    moved-off draft still refuses; the remove-style recheck
    (candidates since the handoff) honours last_error.
    """
    sl = shutil.which("sl")
    if sl is None:
        pytest.skip("sl is not available")

    home = tmp_path / "home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["HOME"] = str(home)
    env.pop("SL_USER", None)
    env.pop("HGUSER", None)

    def run(*args: str, extra_env: dict[str, str] | None = None) -> str:
        merged = {**env, **(extra_env or {})}
        result = subprocess.run(
            [sl, "--config", "ui.username=Base <b@example.invalid>", *args],
            capture_output=True, text=True, env=merged, timeout=60,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        result = subprocess.run(
            [sl, "--config", "ui.username=Unrelated <u@example.invalid>",
             *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=env, timeout=60,
        )
        return (result.returncode, result.stdout, result.stderr)

    backing = tmp_path / "backing"
    backing.mkdir()
    run("init", str(backing))
    (backing / "a.txt").write_text("a\n")
    run("-R", str(backing), "add", str(backing / "a.txt"))
    run("-R", str(backing), "commit", "-m", "public base")
    wc1 = tmp_path / "wc1"
    run("clone", str(backing), str(wc1))
    shutil.rmtree(wc1 / ".hg" / "store")
    (wc1 / ".hg" / "sharedpath").write_text(str(backing / ".hg") + "\n")
    base_node = run("-R", str(wc1), "log", "-r", ".", "-T", "{node}")

    # A is committed under SL_USER, an author nothing else reports.
    (wc1 / "b.txt").write_text("wc1 moved off\n")
    run("-R", str(wc1), "add", str(wc1 / "b.txt"))
    run("-R", str(wc1), "commit", "-m", "wc1 moved off draft",
        extra_env={"SL_USER": "Bot <bot@example.invalid>"})
    moved_off = run("-R", str(wc1), "log", "-r", ".", "-T", "{node}")
    run("-R", str(wc1), "goto", base_node)
    (wc1 / "c.txt").write_text("wc1 current\n")
    run("-R", str(wc1), "add", str(wc1 / "c.txt"))
    run("-R", str(wc1), "commit", "-m", "wc1 current draft", "-u",
        "Other Bot <other@example.invalid>")

    config = dataclasses.replace(
        _scoped_config(tmp_path), eden_mount_root=tmp_path
    )
    checkout = dataclasses.replace(
        wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]"),
        path=str(wc1), repository=str(backing),
    )
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="slot", checkout="main", generation=1, nodes=(),
            captured_at="2026-11-19T00:00:00+00:00", last_error=None,
        ),
    )
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            created_at="2020-01-01T00:00:00+00:00",
        )
    assert moved_off in str(refused.value)

    # An sl config failure changes nothing: accounting never reads
    # config, and every other Sapling error refuses.
    def config_failing(argv: Sequence[str]) -> tuple[int, str, str]:
        if "config" in list(argv):
            return (255, "", "config exploded")
        return runner(argv)

    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1,
            runner=config_failing, created_at="2020-01-01T00:00:00+00:00",
        )
    assert moved_off in str(refused.value)

    # The remove-style recheck honours last_error even when the
    # candidate window (since the handoff) is empty.
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="slot", checkout="main", generation=1, nodes=(),
            captured_at="2026-11-19T00:00:00+00:00",
            last_error="Sapling accounting failed: boom",
        ),
    )
    with pytest.raises(wrkslots_cli.Refusal, match="failed draft capture"):
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            created_at="2020-01-01T00:00:00+00:00",
            candidates_since="2026-01-01T00:00:00+00:00",
        )


def test_real_sl_sibling_unknown_and_public_nodes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Real Sapling: sibling marks, unknown nodes, public remove.

    A sibling ledger naming this slot's own moved-off draft lists
    it as recorded-by (never hidden); a sibling node from another
    backing repo never aborts; an unknown own node refuses a
    rebuild naming it; a public own node passes the remove
    recheck. All on a scratch sharedpath store.
    """
    sl = shutil.which("sl")
    if sl is None:
        pytest.skip("sl is not available")

    home = tmp_path / "home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["HOME"] = str(home)

    def run(*args: str) -> str:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>", *args],
            capture_output=True, text=True, env=env, timeout=60,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>",
             *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=env, timeout=60,
        )
        return (result.returncode, result.stdout, result.stderr)

    backing = tmp_path / "backing"
    backing.mkdir()
    run("init", str(backing))
    (backing / "a.txt").write_text("a\n")
    run("-R", str(backing), "add", str(backing / "a.txt"))
    run("-R", str(backing), "commit", "-m", "public base")
    wc1 = tmp_path / "wc1"
    run("clone", str(backing), str(wc1))
    shutil.rmtree(wc1 / ".hg" / "store")
    (wc1 / ".hg" / "sharedpath").write_text(str(backing / ".hg") + "\n")
    base_node = run("-R", str(wc1), "log", "-r", ".", "-T", "{node}")
    (wc1 / "b.txt").write_text("moved off\n")
    run("-R", str(wc1), "add", str(wc1 / "b.txt"))
    run("-R", str(wc1), "commit", "-m", "moved off draft")
    moved_off = run("-R", str(wc1), "log", "-r", ".", "-T", "{node}")
    run("-R", str(wc1), "goto", base_node)
    (wc1 / "c.txt").write_text("current\n")
    run("-R", str(wc1), "add", str(wc1 / "c.txt"))
    run("-R", str(wc1), "commit", "-m", "current draft")

    config = dataclasses.replace(
        _scoped_config(tmp_path), eden_mount_root=tmp_path
    )
    checkout = dataclasses.replace(
        wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]"),
        path=str(wc1), repository=str(backing),
    )
    # In its own slot directory, as a valid row's checkout is: the
    # sibling ledger resolves through the sibling record (#2698).
    sibling_checkout = dataclasses.replace(
        checkout, name="other", path=str(tmp_path / "sibling" / "checkout")
    )
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    sibling_path = wrkslots_cli._eden_draft_ledger_path(
        config, sibling_checkout
    )

    def write_ledger(path: Path, slot: str, name: str, nodes: tuple[str, ...]) -> None:
        wrkslots_cli._write_eden_draft_ledger(
            path,
            eden.DraftLedger(
                slot=slot, checkout=name, generation=1, nodes=nodes,
                captured_at="2026-11-19T00:00:00+00:00", last_error=None,
            ),
        )

    def record(slot: str, item: object) -> object:
        return dataclasses.replace(
            wrkslots_cli.ActiveRecord(
                slot=slot, agent="a", task="t", purpose="p",
                slot_type="agent", machine="node-a", generation=1,
                created_at="2026-01-01T00:00:00+00:00",
                heartbeat_at="2026-01-01T00:00:00+00:00",
                heartbeat_ttl_seconds=60, owner=None,
                coordinator_lease=None,  # type: ignore[arg-type]
                coordinator_recovery_note=None, handoff=None,
                checkouts=(item,),  # type: ignore[arg-type]
            )
        )

    state = wrkslots_cli.ActiveState(
        machine="node-a", revision=1,
        slots=(record("slot", checkout), record("sibling", sibling_checkout)),  # type: ignore[arg-type]
    )
    monkeypatch.setattr(wrkslots_cli, "_load_active", lambda _c: state)

    write_ledger(ledger_path, "slot", "main", ())
    write_ledger(sibling_path, "sibling", "other", (moved_off,))
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            created_at="2020-01-01T00:00:00+00:00",
        )
    assert moved_off in str(refused.value)
    assert "recorded-by=sibling" in str(refused.value)

    # A sibling on a different backing repo never aborts: its
    # real draft node is unknown to this store, and the
    # same-backing filter keeps it out of every query.
    backing2 = tmp_path / "backing2"
    backing2.mkdir()
    run("init", str(backing2))
    (backing2 / "x.txt").write_text("x\n")
    run("-R", str(backing2), "add", str(backing2 / "x.txt"))
    run("-R", str(backing2), "commit", "-m", "other backing draft")
    other_node = run(
        "-R", str(backing2), "log", "-r", ".", "-T", "{node}"
    )
    other_checkout = dataclasses.replace(
        sibling_checkout, repository=str(backing2)
    )
    state = wrkslots_cli.ActiveState(
        machine="node-a", revision=1,
        slots=(record("slot", checkout), record("sibling", other_checkout)),  # type: ignore[arg-type]
    )
    monkeypatch.setattr(wrkslots_cli, "_load_active", lambda _c: state)
    write_ledger(sibling_path, "sibling", "other", (other_node,))
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, slot="slot", generation=1, runner=runner,
            created_at="2020-01-01T00:00:00+00:00",
        )
    assert moved_off in str(refused.value)
    assert "unknown revision" not in str(refused.value)

    # An unknown node in the slot's own ledger: the rebuild repair
    # runs and refuses naming it, with --disown the only remedy.
    unknown = "e" * 40
    write_ledger(ledger_path, "slot", "main", (unknown,))
    with pytest.raises(eden.EdenError, match=unknown):
        wrkslots_cli._capture_eden_draft_ledger(
            config, checkout, slot="slot", generation=1, runner=runner,
            create=False, rebuild=True, replace=True, actor="op",
        )

    # A public own node in the remove recheck passes: it is
    # classified landed, and no draft candidate is related to it.
    write_ledger(
        ledger_path, "slot", "main", tuple(sorted((base_node, moved_off)))
    )
    scoped = wrkslots_cli._eden_scoped_draft_nodes(
        config, checkout, slot="slot", generation=1, runner=runner,
        created_at="2020-01-01T00:00:00+00:00",
        candidates_since="2026-01-01T00:00:00+00:00",
    )
    assert base_node in scoped


def test_real_sl_shared_store_scopes_drafts(tmp_path: Path) -> None:
    """Real Sapling: two working copies, one backing store (#1925).

    The sharedpath construction gives both working copies the same
    store (the Eden shape), so store-wide draft() leaks the other
    copy's draft while the per-checkout stack and successors do not.
    """
    sl = shutil.which("sl")
    if sl is None:
        pytest.skip("sl is not available")

    home = tmp_path / "home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["HOME"] = str(home)

    def run(*args: str) -> str:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>", *args],
            capture_output=True, text=True, env=env, timeout=60,
        )
        assert result.returncode == 0, result.stderr
        return result.stdout.strip()

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        result = subprocess.run(
            [sl, "--config", "ui.username=Test <t@example.invalid>",
             *[str(item) for item in argv[1:]]],
            capture_output=True, text=True, env=env, timeout=60,
        )
        return (result.returncode, result.stdout, result.stderr)

    backing = tmp_path / "backing"
    backing.mkdir()
    run("init", str(backing))
    (backing / "a.txt").write_text("a\n")
    run("-R", str(backing), "add", str(backing / "a.txt"))
    run("-R", str(backing), "commit", "-m", "public base")
    copies: dict[str, Path] = {}
    for name in ("wc1", "wc2"):
        copy = tmp_path / name
        run("clone", str(backing), str(copy))
        shutil.rmtree(copy / ".hg" / "store")
        (copy / ".hg" / "sharedpath").write_text(str(backing / ".hg") + "\n")
        copies[name] = copy
    nodes: dict[str, str] = {}
    for name, filename in (("wc1", "b.txt"), ("wc2", "c.txt")):
        copy = copies[name]
        (copy / filename).write_text(f"{name}\n")
        run("-R", str(copy), "add", str(copy / filename))
        run("-R", str(copy), "commit", "-m", f"{name} draft")
        nodes[name] = run("-R", str(copy), "log", "-r", ".", "-T", "{node}")

    wc1, wc2 = str(copies["wc1"]), str(copies["wc2"])
    # The defect, reproduced: the shared store leaks wc2's draft.
    assert set(eden._run_nodes(runner, wc1, "draft()")) >= {nodes["wc1"], nodes["wc2"]}
    # The per-checkout stack does not.
    assert nodes["wc1"] in eden.draft_stack_nodes(runner, wc1)
    assert nodes["wc2"] not in eden.draft_stack_nodes(runner, wc1)
    assert nodes["wc2"] in eden.draft_stack_nodes(runner, wc2)
    assert nodes["wc1"] not in eden.draft_stack_nodes(runner, wc2)

    (copies["wc1"] / "b.txt").write_text("wc1 amended\n")
    run("-R", wc1, "amend", "-m", "wc1 draft amended")
    amended = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    assert eden.successor_nodes(runner, wc1, (nodes["wc1"],)) == (amended,)
    entry = eden.classify_drafts(
        runner, wc1, "main", amended, own_nodes=(nodes["wc1"],)
    )
    assert [node for node, _s in entry["unaccounted"]] == [amended]  # type: ignore[attr-defined]
    assert nodes["wc2"] not in str(entry)

    # The ledger, captured while each stack is checked out, is the
    # attribution record (#2067): wc1 sat on the amended draft, left
    # it for the base, and built a second draft. Both recorded
    # stacks finish accounting, and never wc2's.
    base_node = run("-R", str(backing), "log", "-r", ".", "-T", "{node}")
    config = dataclasses.replace(
        _scoped_config(tmp_path), eden_mount_root=tmp_path
    )
    checkout = dataclasses.replace(
        wrkslots_cli._checkout_from_obj(_eden_obj(), "row.checkouts[0]"),
        path=wc1, repository=str(backing),
    )
    ledger_path = wrkslots_cli._eden_draft_ledger_path(config, checkout)
    wrkslots_cli._write_eden_draft_ledger(
        ledger_path,
        eden.DraftLedger(
            slot="slot", checkout="main", generation=1, nodes=(),
            captured_at="2026-11-19T00:00:00+00:00", last_error=None,
        ),
    )

    def capture() -> None:
        captured = wrkslots_cli._capture_eden_draft_ledger(
            config, checkout, slot="slot", generation=1, runner=runner,
            create=False,
        )
        assert captured is not None

    def fresh_scoped() -> tuple[str, ...]:
        # Ledger accounting only: the candidate judgement is
        # exercised separately at the end of this test.
        captured = wrkslots_cli._capture_eden_draft_ledger(
            config, checkout, slot="slot", generation=1, runner=runner,
            create=False,
        )
        assert captured is not None
        return captured.nodes

    capture()
    run("-R", wc1, "goto", base_node)
    (copies["wc1"] / "d.txt").write_text("wc1 second\n")
    run("-R", wc1, "add", str(copies["wc1"] / "d.txt"))
    run("-R", wc1, "commit", "-m", "wc1 second draft")
    second = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    scoped = fresh_scoped()
    assert amended in scoped and second in scoped
    assert nodes["wc2"] not in scoped

    def draft_by_subject(subject: str) -> str:
        for line in run(
            "-R", wc1, "log", "-r", "draft()", "-T", "{node} {desc|firstline}\n"
        ).splitlines():
            node, _, found = line.partition(" ")
            if found == subject:
                return node
        raise AssertionError(f"no draft with subject {subject!r}")

    # Metaedit variant: a recorded draft rewritten while not
    # checked out is followed to its visible successor at classify
    # time; the obsolete predecessor never counts separately.
    (copies["wc1"] / "f.txt").write_text("wc1 third\n")
    run("-R", wc1, "add", str(copies["wc1"] / "f.txt"))
    run("-R", wc1, "commit", "-m", "wc1 third draft")
    third = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    capture()
    run("-R", wc1, "goto", base_node)
    result = subprocess.run(
        [sl, "--config", "ui.username=Test <t@example.invalid>",
         "--config", "ui.editor=sed -i 's/third draft/third edited/'",
         "-R", wc1, "metaedit", "-r", third],
        capture_output=True, text=True, env=env, timeout=60,
    )
    assert result.returncode == 0, result.stderr
    edited = draft_by_subject("wc1 third edited")
    scoped = fresh_scoped()
    assert third in scoped and nodes["wc2"] not in scoped
    entry = eden.classify_drafts(runner, wc1, "main", edited, own_nodes=scoped)
    assert edited in [node for node, _s in entry["unaccounted"]]  # type: ignore[attr-defined]
    assert nodes["wc2"] not in str(entry)

    # Rebase variant: same shape through a rebase off the
    # checked-out parent.
    (copies["wc1"] / "g.txt").write_text("wc1 rebase\n")
    run("-R", wc1, "add", str(copies["wc1"] / "g.txt"))
    run("-R", wc1, "commit", "-m", "wc1 rebase draft")
    rebased_from = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    capture()
    run("-R", wc1, "goto", base_node)
    run("-R", wc1, "rebase", "-s", rebased_from, "-d", second)
    rebased = draft_by_subject("wc1 rebase draft")
    assert rebased != rebased_from and rebased_from in fresh_scoped()
    entry = eden.classify_drafts(
        runner, wc1, "main", rebased, own_nodes=fresh_scoped()
    )
    assert rebased in [node for node, _s in entry["unaccounted"]]  # type: ignore[attr-defined]

    # A recorded draft hidden after capture is included as itself,
    # so classification names it hidden.
    (copies["wc1"] / "h.txt").write_text("wc1 hidden\n")
    run("-R", wc1, "add", str(copies["wc1"] / "h.txt"))
    run("-R", wc1, "commit", "-m", "wc1 hidden draft")
    hidden_node = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    capture()
    run("-R", wc1, "goto", base_node)
    run("-R", wc1, "hide", hidden_node)
    assert hidden_node in fresh_scoped()
    entry = eden.classify_drafts(
        runner, wc1, "main", hidden_node, own_nodes=(hidden_node,)
    )
    assert entry["hidden"] == [(hidden_node, "wc1 hidden draft")]

    # A hidden own draft is named as hidden, never silently dropped.
    run("-R", wc1, "hide", amended)
    entry = eden.classify_drafts(
        runner, wc1, "main", amended, own_nodes=(amended,)
    )
    assert entry["hidden"] == [(amended, "wc1 draft amended")]
    assert [node for node, _s in entry["unaccounted"]] == [amended]  # type: ignore[attr-defined]

    # Cold-review scenarios, with NO capture while on the stack
    # (#2067): commit A, goto base, commit B refuses naming A;
    # commit C then hide refuses naming C. The author/date scope
    # cannot separate wc2's same-author draft, so only the named
    # node is asserted; attribution still needs operator judgement.
    scoped_kwargs = {
        "slot": "slot", "generation": 1, "runner": runner,
        "author": "Test <t@example.invalid>",
        "created_at": "2020-01-01T00:00:00+00:00",
    }
    (copies["wc1"] / "i.txt").write_text("wc1 moved off\n")
    run("-R", wc1, "add", str(copies["wc1"] / "i.txt"))
    run("-R", wc1, "commit", "-m", "wc1 moved off draft")
    moved_off = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    run("-R", wc1, "goto", base_node)
    (copies["wc1"] / "j.txt").write_text("wc1 current\n")
    run("-R", wc1, "add", str(copies["wc1"] / "j.txt"))
    run("-R", wc1, "commit", "-m", "wc1 current draft")
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, **scoped_kwargs  # type: ignore[arg-type]
        )
    assert moved_off in str(refused.value)

    (copies["wc1"] / "k.txt").write_text("wc1 hidden unjudged\n")
    run("-R", wc1, "add", str(copies["wc1"] / "k.txt"))
    run("-R", wc1, "commit", "-m", "wc1 hidden unjudged draft")
    unjudged_hidden = run("-R", wc1, "log", "-r", ".", "-T", "{node}")
    run("-R", wc1, "goto", base_node)
    run("-R", wc1, "hide", unjudged_hidden)
    with pytest.raises(wrkslots_cli.Refusal) as refused:
        wrkslots_cli._eden_scoped_draft_nodes(
            config, checkout, **scoped_kwargs  # type: ignore[arg-type]
        )
    assert unjudged_hidden in str(refused.value)


# ------------------------------------------------ #2392 seat B2: Eden under unit-proof


class _Sink(Exception):
    """A trapped Eden or recursive deletion sink was reached."""


def _trap_every_eden_and_recursive_sink(monkeypatch: pytest.MonkeyPatch) -> list[str]:
    reached: list[str] = []

    def trap(name: str) -> object:
        def sink(*args: object, **kwargs: object) -> object:
            reached.append(name)
            raise _Sink(name)

        return sink

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", trap("_eden_runner"))
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", trap("_eden_bytes_runner"))
    monkeypatch.setattr(eden, "remove_sequence", trap("eden.remove_sequence"))
    monkeypatch.setattr(shutil, "rmtree", trap("shutil.rmtree"))
    monkeypatch.setattr(wrkslots_cli, "_remove_slot_directory", trap("_remove_slot_directory"))
    monkeypatch.setattr(wrkslots_cli, "_remove_fenced_directory", trap("_remove_fenced_directory"))
    return reached


def _eden_unit_proof_slot(tmp_path: Path) -> tuple[Path, wrkslots_cli.Config, Path, Path]:
    """An Eden validate row with a dead owner, its state dir holding a 'bound' tree (the
    stand-in for a bind under .eden-state that rmtree would traverse), and a sentinel
    outside the slot. Returns (root, config, slot path, victim file)."""

    root, _upstream = _absent_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, str(tmp_path / "eden-backing-repos" / "backing"))
    dead_owner = dataclasses.replace(
        wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
    )
    _write_row(config, dataclasses.replace(record, owner=dead_owner))
    slot_path = wrkslots_cli._slot_directory(config, "edenstuck", "validate")
    (slot_path / "checkout").mkdir(parents=True)
    victim = slot_path / ".eden-state" / "bound" / "victim.txt"
    victim.parent.mkdir(parents=True)
    victim.write_text("keep", encoding="utf-8")
    return root, config, slot_path, victim


def test_b2_unit_proof_remove_refuses_an_eden_row_before_seal_hold_or_any_sink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Real entry (remove --validate-complete --unit-proof): an Eden validate row is
    refused by name at admission; no seal, hold or finish journal is written and no Eden,
    rmtree or generic storage sink is reached; the slot and every byte under it stay."""

    root, config, slot_path, victim = _eden_unit_proof_slot(tmp_path)
    reached = _trap_every_eden_and_recursive_sink(monkeypatch)
    code = wrkslots_cli.main(
        [
            "--project-root", str(root),
            "remove", "edenstuck", "--validate-complete", "--unit-proof",
            "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
            "--expected-generation", "1",
        ]
    )
    output = capsys.readouterr()
    assert code != 0
    assert "slot-not-unit-proof-placed" in output.out + output.err
    assert "Eden" in output.out + output.err
    assert reached == []
    assert victim.read_text(encoding="utf-8") == "keep"
    assert (slot_path / "checkout").is_dir()
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["edenstuck"]
    assert not list(config.control.glob("FINISH.*"))
    assert wrkslots_cli._load_hold(config, "edenstuck") is None


@pytest.mark.ordinary_environment(
    reason="validation-run handles are judged against host PIDs and the host's user-systemd units (#2065)"
)
def test_b2_unit_proof_finish_and_recovery_refuse_an_eden_row_before_the_eden_branch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A unit-proof finish journal on an Eden row (as 2951f89e could write it, its
    admission check disabled here) is refused by name on recovery, before any recovery
    fence work and before the Eden dispatch: no sink is reached, the journal and the
    hold stay, and nothing under the slot is touched."""

    root, config, slot_path, victim = _eden_unit_proof_slot(tmp_path)
    real_check = wrkslots_cli._assert_unit_proof_representation

    class Interrupted(BaseException):
        pass

    def interrupt(*args: object, **kwargs: object) -> object:
        raise Interrupted()

    monkeypatch.setattr(wrkslots_cli, "_assert_unit_proof_representation", lambda record: None)
    monkeypatch.setattr(wrkslots_cli, "_assert_unit_proof_placement", lambda *_a: None)
    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", interrupt)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", _StubEdenRemoval(slot_path / "checkout"))
    with pytest.raises(Interrupted):
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "edenstuck", "--validate-complete", "--unit-proof",
                "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
    monkeypatch.undo()
    journals = list(config.control.glob("FINISH.*edenstuck*.journal"))
    assert len(journals) == 1
    journal = json.loads(journals[0].read_text(encoding="utf-8"))
    assert journal["x"]["removal_policy"]["policy"] == "unit-proof"
    assert wrkslots_cli._load_hold(config, "edenstuck") is not None
    capsys.readouterr()

    # The in-policy finish itself refuses first, whatever its caller.
    reached = _trap_every_eden_and_recursive_sink(monkeypatch)
    record = wrkslots_cli._load_active(config).slots[0]
    with pytest.raises(wrkslots_cli.Refusal, match="slot-not-unit-proof-placed.*Eden"):
        wrkslots_cli._finish_remove_paths_in_policy(
            config, record, {"removed": [], "removing": []}, wrkslots_cli._GitVcs(),
            cast(
                wrkslots_cli._FinishContext,
                argparse.Namespace(validation_removal_proof=None, private_cleanup=None),
            ),
            journal_path=journals[0], unit_proof_mode=True,
        )
    assert real_check is wrkslots_cli._assert_unit_proof_representation
    code = wrkslots_cli.main(
        [
            "--project-root", str(root),
            "recover", "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
        ]
    )
    output = capsys.readouterr()
    assert code != 0
    # Recover judges live validation-run evidence first on a churned
    # host, so its refusal may name the unverifiable authority
    # instead of the placement: either refusal is fail-closed and
    # the invariants below (no sink reached, journal and hold stay,
    # slot untouched) are the safety property. The placement
    # refusal itself is pinned deterministically by the direct
    # in-policy call above, which reads no host evidence.
    refusal = output.out + output.err
    assert (
        "slot-not-unit-proof-placed" in refusal
        or "validation-run authority is unverifiable" in refusal
    ), refusal
    assert reached == []
    assert victim.read_text(encoding="utf-8") == "keep"
    assert journals[0].exists()
    assert wrkslots_cli._load_hold(config, "edenstuck") is not None


def test_eden_remove_not_mounted_refused_as_before(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A fresh not-mounted checkout refuses as on the base (#2827)."""

    class _NotMounted(_StubEdenRemoval):
        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            rest = list(
                argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:]
            )
            if rest[:1] == ["list"]:
                self.calls.append(tuple(argv))
                return (0, f"{self.mount} (not mounted)\n", "")
            if rest[:1] == ["info"]:
                self.calls.append(tuple(argv))
                return (1, "", "daemon down")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", _NotMounted(mount))

    args = _cli_args(
        root,
        "remove",
        "eden-a",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="is not mounted"):
        args.handler(args)
    assert [item.slot for item in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    assert wrkslots_cli._outstanding_journals(config) == []


def test_eden_remove_runner_timeout_refuses_by_name(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A Sapling call past the bound refuses by name (#2827)."""

    def timing_out(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        raise subprocess.TimeoutExpired(list(argv), timeout or 0)

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", timing_out)
    with pytest.raises(wrkslots_cli.Refusal, match="timed out after 120"):
        wrkslots_cli._eden_remove_runner(["sl", "-R", "/mount", "status"])

# ------------------------------------- aggregate removal budget (#3187)


class _BudgetStub:
    """A stub runner whose calls cost fake-clock seconds (#3187).

    A call whose cost fits the timeout it was given succeeds and
    advances the clock by its cost.  One that doesn't advances it by
    the timeout plus the group-termination grace, then times out the
    way the real runner does, so no test here waits in real time.
    """

    def __init__(
        self,
        daemon: _StubEdenRemoval,
        clock: list[float],
        cost: Callable[[Sequence[str]], float],
    ) -> None:
        self.daemon = daemon
        self.clock = clock
        self.cost = cost
        self.calls: list[tuple[tuple[str, ...], float]] = []

    def __call__(
        self, argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        assert timeout is not None, f"unbounded removal call: {argv}"
        self.calls.append((tuple(argv), timeout))
        cost = self.cost(argv)
        if cost > timeout:
            self.clock[0] += timeout + 10.0  # SIGTERM grace, then the reap
            raise subprocess.TimeoutExpired(list(argv), timeout)
        self.clock[0] += cost
        return self.daemon(argv)


def _fake_clock(monkeypatch: pytest.MonkeyPatch) -> list[float]:
    clock = [0.0]
    monkeypatch.setattr(wrkslots_cli, "_wall_now", lambda: clock[0])
    return clock


def test_slow_calls_exhaust_the_aggregate_before_eden_remove(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: every call fits its own cap, and the sum still refuses.

    This is the case per-call caps can't catch, and the one a
    caller's 600 s timeout found in practice.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenRemoval(mount)
    clock = _fake_clock(monkeypatch)
    stub = _BudgetStub(
        daemon, clock, lambda argv: 119.0 if argv[0] == "sl" else 14.0
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    journal: dict[str, object] = {"removed": [], "removing": []}

    with pytest.raises(wrkslots_cli._EdenRemovalBudgetRefusal) as caught:
        wrkslots_cli._finish_remove_paths(
            config, record, journal, wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    message = str(caught.value)
    assert "pool=pre-destructive" in message and "eden-a" in message
    assert mount.is_dir() and journal["removing"] == []
    assert not any(call[3:4] == ("remove",) for call, _t in stub.calls)
    # Each successful call really was inside its own cap.
    assert all(timeout <= 120.0 for _call, timeout in stub.calls)


def test_hanging_eden_du_refuses_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: a failed ``du`` falls back to zero, a hung one refuses."""

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    clock = _fake_clock(monkeypatch)
    stub = _BudgetStub(
        _StubEdenRemoval(mount), clock,
        lambda argv: 3600.0 if "du" in argv else 0.0,
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)

    with pytest.raises(wrkslots_cli._EdenRemovalBudgetRefusal) as caught:
        wrkslots_cli._finish_remove_paths(
            config, record, {"removed": [], "removing": []},
            wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    assert "timed out after 15 seconds" in str(caught.value)
    assert "du" in str(caught.value)
    assert mount.is_dir() and slot_path.is_dir()
    assert not any(call[3:4] == ("remove",) for call, _t in stub.calls)


def test_hanging_eden_remove_keeps_the_removing_journal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 with #3076: the destructive hang stays recoverable.

    The whole validate removal runs here, so ``_begin_finish`` is
    the code that has to keep the journal, and the validate route
    is the one that has to install a budget at all.
    """

    root, config, _record, slot_path, mount = _external_eden_validate_row(tmp_path)
    mount.mkdir(parents=True)
    clock = _fake_clock(monkeypatch)
    stub = _BudgetStub(
        _StubEdenRemoval(mount), clock,
        lambda argv: 3600.0 if list(argv[3:4]) == ["remove"] else 0.0,
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)

    assert (
        wrkslots_cli.main(
            [
                "--project-root", str(root),
                "remove", "edenstuck",
                "--coordinator-pid", str(os.getpid()),
                "--expected-generation", "1",
            ]
        )
        != 0
    )

    # The sequence drew on the reserve, at ``eden remove``'s own cap.
    assert [
        timeout for call, timeout in stub.calls if call[3:4] == ("remove",)
    ] == [180.0]
    assert slot_path.is_dir()
    journals = wrkslots_cli._outstanding_journals(config)
    assert len(journals) == 1
    _path, journal = wrkslots_cli._load_journal(config, selected_path=journals[0])
    assert journal["removing"] == ["main"] and journal["removed"] == []


def test_locked_calls_draw_on_the_tighter_pool(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: locked proof calls refuse what the whole removal would allow."""

    clock = _fake_clock(monkeypatch)
    stub = _BudgetStub(
        _StubEdenRemoval(tmp_path / "mount"), clock, lambda _argv: 119.0
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a")
    token = wrkslots_cli._MUTATION_LOCKS_HELD.set(True)
    try:
        with wrkslots_cli._eden_removal_budget_scope(budget):
            for _ in range(2):
                wrkslots_cli._eden_remove_runner(["sl", "-R", "/m", "status"])
            with pytest.raises(wrkslots_cli._EdenRemovalBudgetRefusal) as caught:
                wrkslots_cli._eden_remove_runner(["sl", "-R", "/m", "status"])
    finally:
        wrkslots_cli._MUTATION_LOCKS_HELD.reset(token)

    assert "pool=locked" in str(caught.value)
    # The third call got the 2 s the locked pool had left, and the
    # 10 s of termination grace counts against that pool too.
    assert stub.calls[-1][1] == 2.0
    assert budget.locked_seconds == 250.0
    assert budget.pre_destructive_seconds == 250.0



def _offset_item_clocks(
    monkeypatch: pytest.MonkeyPatch,
) -> tuple[list[float], list[float]]:
    """The item clocks, real underneath with a jumpable offset (#3187).

    Only ``_wall_now`` and ``_process_cpu_seconds`` move, so the
    censuses and lock waits that read ``time.monotonic`` direct
    keep their real deadlines while an Eden pass spends what a
    lazy checkout really spent.
    """

    cpu, wall = [0.0], [0.0]
    real_cpu, real_wall = wrkslots_cli._process_cpu_seconds, wrkslots_cli._wall_now
    monkeypatch.setattr(wrkslots_cli, "_process_cpu_seconds", lambda: real_cpu() + cpu[0])
    monkeypatch.setattr(wrkslots_cli, "_wall_now", lambda: real_wall() + wall[0])
    return cpu, wall


def _slow_first_enumeration(
    monkeypatch: pytest.MonkeyPatch, cpu: list[float], wall: list[float]
) -> list[wrkslots_cli._ItemDeadline]:
    """Spend the reported reclaim's time in the first enumeration (#3187).

    The jump lands in the in-process FUSE walk between Sapling
    calls, not in a call, so excusing external calls alone can't
    pass this.  Later enumerations stay fast, which keeps the
    Eden pools honest: in-process time never reaches a pool.
    """

    real = wrkslots_cli._eden_expanded_entries
    seen: list[wrkslots_cli._ItemDeadline] = []

    def expanded(
        mount: Path, checkout_name: str, entries: Sequence[eden.StatusEntry]
    ) -> list[tuple[str, str, str | None]]:
        if not seen:
            deadline = wrkslots_cli._ITEM_DEADLINE.get()
            assert deadline is not None
            assert deadline.phase == "Eden enumeration"
            seen.append(deadline)
            cpu[0] += 775.9
            wall[0] += 836.0
        return real(mount, checkout_name, entries)

    monkeypatch.setattr(wrkslots_cli, "_eden_expanded_entries", expanded)
    return seen


def _slow_archive_and_finish_work(
    monkeypatch: pytest.MonkeyPatch, cpu: list[float], wall: list[float],
    slot_path: Path,
) -> list[tuple[str, str]]:
    """Spend past both item clocks in the archive and the finish (#3187).

    Slowing the enumeration alone left three stretches unpinned,
    because a wrapper can drop out silently where no test spends
    time inside it.  Each jump here lands in in-process work that
    only its own stretch covers: the salvage copy that reads a
    working-copy file through the mount and hashes it into the
    archive, which sits beside the archive read-back rather than
    inside that proof; the removal sequence's redirection cleanup,
    before any budgeted call in it could take the net stretch of
    its own; and the teardown ``rmtree`` of the slot's Eden state.
    Every jump passes the 60-second CPU budget and its 600-second
    wall backstop on its own, so losing any one of the three
    stretches charges both clocks past what the cases allow.  The
    places return with the phase each one read, since a jump that
    never ran -- a salvaged shape with no file to copy, say --
    would otherwise pass by not happening.
    """

    slowed: list[tuple[str, str]] = []

    def spend(place: str) -> None:
        if any(name == place for name, _phase in slowed):
            return
        deadline = wrkslots_cli._ITEM_DEADLINE.get()
        assert deadline is not None, place
        slowed.append((place, deadline.phase))
        cpu[0] += 300.0
        wall[0] += 700.0

    real_copy = wrkslots_cli._copy_eden_salvage_file

    def copy(source: Path, dest: Path) -> str:
        spend("archive copy")
        return real_copy(source, dest)

    monkeypatch.setattr(wrkslots_cli, "_copy_eden_salvage_file", copy)
    real_cleanup = wrkslots_cli._clean_eden_derived_redirections

    def cleanup(
        path: Path,
        redirections: Sequence[wrkslots_cli._EdenDerivedRedirection],
    ) -> tuple[str, ...]:
        spend("sequence cleanup")
        return real_cleanup(path, redirections)

    monkeypatch.setattr(wrkslots_cli, "_clean_eden_derived_redirections", cleanup)
    real_rmtree = shutil.rmtree

    def rmtree(*args: object, **kwargs: object) -> None:
        # Only the teardown's own entry: the stub daemon removes the
        # mount through the same function inside a budgeted call,
        # and scratch proofs remove their trees beside it.
        if args and args[0] == slot_path / ".eden-state":
            spend("teardown rmtree")
        real_rmtree(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(shutil, "rmtree", rmtree)
    return slowed


@pytest.mark.parametrize("salvaged", [False, True])
def test_liveness_runs_after_an_eden_pass_past_the_item_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, salvaged: bool,
) -> None:
    """#3187: the item budget isn't a second Eden bound.

    A clean checkout's pre-lock enumeration spent 775.9
    CPU-seconds and 836 wall-seconds in practice, against a
    60-second item budget and its 600-second backstop, and
    removal then refused at the registered liveness command
    without spawning it.  Both shapes run whole here, because
    liveness sits in a different place in each: a salvaged
    checkout asks it inside the pre-lock pass, between the
    enumeration and the archive, while a clean one asks it in
    the lock-free validation that follows.  The marker the
    probe itself writes is the evidence it ran, since a removal
    that merely succeeded couldn't tell a spawned probe from a
    skipped one.  The salvaged shape carries a real untracked
    file, because a moved revision alone archives no file and
    the archive copy is one of the places that spends past both
    clocks here, beside the sequence cleanup and the teardown
    in each shape.  A whole pure-Eden removal also settles the
    report field, which a unit case that ends the deadline by
    hand can't see: the Eden finish never ends it, so the item
    reports null rather than a real wall time.
    """

    root = _eden_project(tmp_path)
    marker = tmp_path / "liveness-ran"
    (root / "live.py").write_text(
        "import pathlib, sys\n"
        f"pathlib.Path({str(marker)!r}).write_text(sys.argv[1])\n"
    )
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    if salvaged:
        (mount / "notes.txt").write_text("untracked\n")
        daemon: _StubEdenRemoval = _StubEdenSalvage(mount, status="? notes.txt\n")
    else:
        daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    cpu, wall = _offset_item_clocks(monkeypatch)
    seen = _slow_first_enumeration(monkeypatch, cpu, wall)
    slowed = _slow_archive_and_finish_work(monkeypatch, cpu, wall, mount.parent)

    assert _remove_eden_a(root) == 0

    assert marker.read_text(encoding="utf-8") == "agent-eden-a"
    assert wrkslots_cli._load_active(config).slots == ()
    assert len(seen) == 1
    # What stands against the budget is the registry, census and
    # liveness work alone, on both clocks.  The clocks come first,
    # so a stretch that dropped out fails on the time it charged
    # rather than on the phase it left standing.
    assert seen[0].cpu_elapsed() < 60.0
    assert seen[0].wall_elapsed() < 600.0
    # And each stretch really spent its time, under its own phase:
    # the clean shape archives nothing, so it has no copy to slow.
    assert slowed == [
        *([("archive copy", "Eden salvage")] if salvaged else []),
        ("sequence cleanup", "Eden removal"),
        ("teardown rmtree", "Eden removal"),
    ]
    # The report copies this field as it stands, so a pure-Eden
    # item's ``seconds_before_deletion`` is null (#3187).
    assert seen[0].seconds_before_deletion is None


def test_a_locked_inline_finish_keeps_its_pools_and_the_item_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: deferral isn't what makes the exclusion work.

    Recovery and the other inline routes hold the mutation locks
    through the fresh proof and the removal sequence, so this
    finish runs with the locks held and an item deadline active.
    The proof's, the sequence cleanup's and the teardown's
    in-process time spend neither item clock -- the peer unmount
    is stubbed out here, so this case says nothing about that
    wrapper -- while the proof's calls still charge the locked
    pool and the sequence still draws the destructive reserve.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", _StubEdenRemoval(mount))
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    cpu, wall = _offset_item_clocks(monkeypatch)
    seen = _slow_first_enumeration(monkeypatch, cpu, wall)
    slowed = _slow_archive_and_finish_work(monkeypatch, cpu, wall, mount.parent)
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    context = wrkslots_cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    token = wrkslots_cli._MUTATION_LOCKS_HELD.set(True)
    try:
        with (
            wrkslots_cli._agent_batch_item_deadline(context),
            wrkslots_cli._eden_removal_budget_scope(budget),
        ):
            journal = wrkslots_cli._finish_remove_paths(
                config, record, {"removed": [], "removing": []},
                wrkslots_cli._GitVcs(),
                wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
                journal_path=tmp_path / "finish.journal",
            )
            assert wrkslots_cli._item_seconds_left("the path fence") is not None
    finally:
        wrkslots_cli._MUTATION_LOCKS_HELD.reset(token)

    assert journal["removed"] == ["main"] and not mount.exists()
    assert budget.locked_seconds > 0.0 and budget.destructive_seconds > 0.0
    assert seen[0].cpu_elapsed() < 60.0 and seen[0].wall_elapsed() < 600.0
    assert slowed == [
        ("sequence cleanup", "Eden removal"),
        ("teardown rmtree", "Eden removal"),
    ]
    assert seen[0].seconds_before_deletion is None


def test_eden_accounting_is_a_stretch_and_the_pools_still_refuse(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the handoff tail's classification, and the bounds.

    Draft accounting sits in the Eden branch of a check whose
    other branch is Git, so the stretch has to cover that branch
    rather than the function.  The second half keeps the pools
    exact under an item deadline: locked proof calls still
    refuse on the locked pool, and the destructive reserve still
    gives ``eden remove`` its whole cap afterwards.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    clock = _fake_clock(monkeypatch)
    cpu = [0.0]
    monkeypatch.setattr(wrkslots_cli, "_process_cpu_seconds", lambda: cpu[0])
    real_classify = eden.classify_drafts
    phases: list[str] = []

    def classify(*args: object, **kwargs: object) -> dict[str, object]:
        deadline = wrkslots_cli._ITEM_DEADLINE.get()
        assert deadline is not None
        phases.append(deadline.phase)
        cpu[0] += 500.0
        clock[0] += 500.0
        return real_classify(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(eden, "classify_drafts", classify)
    context = wrkslots_cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    with (
        wrkslots_cli._agent_batch_item_deadline(context),
        wrkslots_cli._eden_removal_budget_scope(budget),
    ):
        sink: list[dict[str, object]] = []
        wrkslots_cli._assert_checkout_safe(
            config, record.checkouts[0], wrkslots_cli._GitVcs(),
            accounting=True, accounting_sink=sink,
            eden_slot=record.slot, eden_generation=record.generation,
            eden_created_at=record.created_at, removal_eden=True,
            eden_slot_path=wrkslots_cli._record_slot_directory(config, record),
        )
        assert phases == ["Eden accounting"] and len(sink) == 1
        assert wrkslots_cli._item_seconds_left("a Git command") == pytest.approx(60.0)

        calls: list[tuple[tuple[str, ...], float]] = []

        def runner(
            argv: Sequence[str], timeout: float | None = None
        ) -> tuple[int, str, str]:
            assert timeout is not None
            calls.append((tuple(argv), timeout))
            if argv[0] == "sl" and timeout < 119.0:
                clock[0] += timeout + 10.0
                cpu[0] += 130.0
                raise subprocess.TimeoutExpired(list(argv), timeout)
            clock[0] += 119.0 if argv[0] == "sl" else timeout
            cpu[0] += 200.0
            return (0, "", "")

        monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
        token = wrkslots_cli._MUTATION_LOCKS_HELD.set(True)
        try:
            for _ in range(2):
                wrkslots_cli._eden_remove_runner(["sl", "-R", "/m", "status"])
            with pytest.raises(wrkslots_cli._EdenRemovalBudgetRefusal) as caught:
                wrkslots_cli._eden_remove_runner(["sl", "-R", "/m", "status"])
            assert "pool=locked" in str(caught.value)
            assert calls[-1][1] == 2.0 and budget.locked_seconds == 250.0
            wrkslots_cli._assert_eden_budget_before_removing()
            with wrkslots_cli._eden_destructive_calls():
                wrkslots_cli._eden_remove_runner(
                    ["eden", "--config-dir", "/slot/.eden-state", "remove", "-y", "/m"]
                )
        finally:
            wrkslots_cli._MUTATION_LOCKS_HELD.reset(token)
        assert calls[-1][1] == 180.0
        assert budget.locked_seconds == 250.0
        assert budget.destructive_seconds == 180.0
        assert wrkslots_cli._item_seconds_left("a Git command") == pytest.approx(60.0)


def test_eden_call_caps_and_the_destructive_reserve(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: daemon calls are bounded at last, and the reserve waits."""

    _fake_clock(monkeypatch)
    timeouts: list[float] = []

    def record(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        assert timeout is not None
        timeouts.append(timeout)
        return (0, "", "")

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", record)
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a")
    base = ["eden", "--config-dir", "/slot/.eden-state"]
    with wrkslots_cli._eden_removal_budget_scope(budget):
        for argv in (
            [*base, "info", "/m"], [*base, "list"],
            [*base, "redirect", "list", "--mount", "/m", "--json"],
            [*base, "du", "--json", "/m"], ["sl", "-R", "/m", "status"],
            ["systemctl", "--user", "is-active", "edenfs@x.service"],
            [*base, "stop"], [*base, "remove", "-y", "/m"],
        ):
            wrkslots_cli._eden_remove_runner(argv)
        assert timeouts == [15.0, 15.0, 15.0, 15.0, 120.0, 20.0, 60.0, 180.0]
        with pytest.raises(wrkslots_cli.StateError, match="unbudgeted"):
            wrkslots_cli._eden_remove_runner([*base, "clone", "/a", "/b"])
        # A proof that spent its whole pool still gets the reserve.
        budget.pre_destructive_seconds = wrkslots_cli._EDEN_PRE_DESTRUCTIVE_SECONDS
        wrkslots_cli._assert_eden_budget_before_removing()
        with wrkslots_cli._eden_destructive_calls():
            wrkslots_cli._eden_remove_runner([*base, "remove", "-y", "/m"])
        assert timeouts[-1] == 180.0 and budget.phase == "pre-destructive"
        # The reserve follows the sequence into the locks too.  A
        # locked proof with 0.1 s of its pool left used to start
        # ``eden remove`` with that 0.1 s, which made the inline
        # and recovery reserve a claim rather than a reserve.
        budget.locked_seconds = wrkslots_cli._EDEN_LOCKED_SECONDS - 0.1
        token = wrkslots_cli._MUTATION_LOCKS_HELD.set(True)
        try:
            wrkslots_cli._assert_eden_budget_before_removing()
            with wrkslots_cli._eden_destructive_calls():
                wrkslots_cli._eden_remove_runner([*base, "remove", "-y", "/m"])
            assert timeouts[-1] == 180.0
            assert budget.locked_seconds == wrkslots_cli._EDEN_LOCKED_SECONDS - 0.1
            # A reserve that can't give the first call its cap
            # refuses before this checkout joins the journal,
            # whether that call is the remove or, for a checkout
            # Eden already took, the stop.  Recovery then resumes
            # it with a fresh budget instead of a 0.1 s sequence.
            budget.destructive_seconds = wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS - 0.1
            with pytest.raises(
                wrkslots_cli._EdenRemovalBudgetRefusal, match="pool=destructive"
            ):
                wrkslots_cli._assert_eden_budget_before_removing()
            budget.destructive_seconds = wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS - 59.9
            with pytest.raises(
                wrkslots_cli._EdenRemovalBudgetRefusal, match="pool=destructive"
            ):
                wrkslots_cli._assert_eden_budget_before_removing(eden_remove=False)
            budget.destructive_seconds = (
                wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS - wrkslots_cli._EDEN_STOP_SECONDS
            )
            wrkslots_cli._assert_eden_budget_before_removing(eden_remove=False)
        finally:
            wrkslots_cli._MUTATION_LOCKS_HELD.reset(token)


def test_budget_refusal_after_a_peer_unmount_names_the_copy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the journal check runs after the peers, so say they went.

    The unmount itself succeeds and its spawn and cleanup push
    the pool past its end, which is exactly the refusal that used
    to claim nothing destructive had followed.
    """

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    _write_row(config, record)
    clock = _fake_clock(monkeypatch)
    stub = _BudgetStub(_StubEdenRemoval(mount), clock, lambda _argv: 0.0)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    nested = mount / "nested"
    entries = slotimage._parse_mount_table(_peer_table((mount, nested)))
    monkeypatch.setattr(
        slotimage, "verification_table", lambda fresh=False, timeout=None: entries
    )

    def unmount(argv: Sequence[str], timeout: float | None = None) -> str:
        assert list(argv) == ["umount", str(nested)]
        clock[0] += 11.0
        return ""

    monkeypatch.setattr(slotimage, "_run_on_host", unmount)
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    budget.pre_destructive_seconds = 890.0
    journal: dict[str, object] = {"removed": [], "removing": []}
    with wrkslots_cli._eden_removal_budget_scope(budget), pytest.raises(
        wrkslots_cli._EdenRemovalBudgetRefusal
    ) as caught:
        wrkslots_cli._finish_remove_paths(
            config, record, journal, wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
            journal_path=tmp_path / "finish.journal",
        )

    message = str(caught.value)
    assert f"FUSE peer copies were already unmounted at {nested}" in message
    assert "nothing destructive" not in message
    assert journal == {"removed": [], "removing": []} and mount.is_dir()
    assert not any(call[3:4] == ("remove",) for call, _t in stub.calls)


def test_second_checkout_refusal_names_the_removed_sibling(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: pre-destructive again isn't untouched again.

    The finish runs under the locks with 0.1 s of locked proof
    time, so this also proves the inline route: the first
    ``eden remove`` takes its whole cap from the reserve, the
    second checkout's probe then times out on the proof pool, and
    that refusal names the removed sibling and recovery rather
    than telling the operator to rerun remove on its own journal.
    Real records hold one Eden checkout today, which is why the
    wording survived a slice; the code has always looped, and the
    loader still takes a second checkout at its slot path, gone
    here so its probe is the ``eden list`` that would prove that.
    """

    config, record, slot_path, mount = _current_eden_validate(tmp_path)
    second = slot_path / "second"
    record = dataclasses.replace(
        record,
        checkouts=(
            record.checkouts[0],
            dataclasses.replace(
                record.checkouts[0], name="second",
                path=second.relative_to(config.root).as_posix(),
            ),
        ),
    )
    _write_row(config, record)

    class TwoMounts(_StubEdenRemoval):
        def __init__(self) -> None:
            super().__init__(mount)
            self.live_mounts = {str(mount)}

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            rest = list(
                argv[3:] if len(argv) > 2 and argv[1] == "--config-dir" else argv[1:]
            )
            if rest[:1] == ["remove"]:
                self.calls.append(tuple(argv))
                self.live_mounts.discard(rest[-1])
                shutil.rmtree(rest[-1], ignore_errors=True)
                return (0, "", "")
            if rest[:1] == ["list"]:
                self.calls.append(tuple(argv))
                return (0, "".join(f"{item}\n" for item in sorted(self.live_mounts)), "")
            if rest[:1] == ["info"]:
                self.calls.append(tuple(argv))
                return (
                    0,
                    json.dumps({
                        "mount": rest[-1], "state_dir": "/state",
                        "backing_repo": "/backing/repo",
                        "checked_out_revision": REV,
                    }),
                    "",
                )
            return super().__call__(argv)

    clock = _fake_clock(monkeypatch)
    lists = [0]

    def cost(argv: Sequence[str]) -> float:
        # The first list verifies the removal sequence; the second
        # is the gone checkout's own probe.
        if list(argv[3:4]) == ["list"]:
            lists[0] += 1
            return 3600.0 if lists[0] == 2 else 0.0
        return 0.0

    stub = _BudgetStub(TwoMounts(), clock, cost)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", stub)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    budget.pre_destructive_seconds = 899.0
    budget.locked_seconds = wrkslots_cli._EDEN_LOCKED_SECONDS - 0.1
    journal_path = tmp_path / "finish.journal"
    journal: dict[str, object] = {"removed": [], "removing": []}
    token = wrkslots_cli._MUTATION_LOCKS_HELD.set(True)
    try:
        with wrkslots_cli._eden_removal_budget_scope(budget), pytest.raises(
            wrkslots_cli._EdenRemovalBudgetRefusal
        ) as caught:
            wrkslots_cli._finish_remove_paths(
                config, record, journal, wrkslots_cli._GitVcs(),
                wrkslots_cli._FinishContext(mode="remove", actor="coordinator"),
                journal_path=journal_path,
            )
    finally:
        wrkslots_cli._MUTATION_LOCKS_HELD.reset(token)

    message = str(caught.value)
    assert "phase=pre-destructive, pool=locked" in message
    assert "already names removed checkout(s) main" in message, message
    assert "nothing destructive" not in message
    assert "then run 'wrkslots recover'" in message
    assert "rerun remove" not in message
    # The first sequence really ran inline on the reserve.
    assert [
        timeout for call, timeout in stub.calls if call[3:4] == ("remove",)
    ] == [180.0]
    assert not mount.exists() and not second.exists()
    written = json.loads(journal_path.read_text(encoding="utf-8"))
    assert written["removed"] == ["main"] and written["removing"] == []


def test_peer_unmount_and_table_clip_to_the_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: ``slotimage``'s own default, clipped, not a second number."""

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    clock = _fake_clock(monkeypatch)
    nested = mount / "nested"
    entries = slotimage._parse_mount_table(_peer_table((mount, nested)))
    seen: list[tuple[str, float | None]] = []

    def table(
        fresh: bool = False, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        seen.append(("table", timeout))
        clock[0] += 5.0
        return entries

    def run_on_host(argv: Sequence[str], timeout: float | None = None) -> str:
        seen.append((argv[0], timeout))
        clock[0] += 1.0
        return ""

    monkeypatch.setattr(slotimage, "verification_table", table)
    monkeypatch.setattr(slotimage, "_run_on_host", run_on_host)
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    budget.pre_destructive_seconds = 880.0
    with wrkslots_cli._eden_removal_budget_scope(budget):
        wrkslots_cli._unmount_eden_peer_group(
            str(mount), wrkslots_cli._eden_peer_managed_roots(config, record)
        )
    assert seen == [("table", 20.0), ("umount", 15.0)]
    assert budget.pre_destructive_seconds == 886.0


def test_budget_refusal_is_not_an_accounting_failure() -> None:
    """#3187: 124 is for a failed query, never for a spent budget."""

    def spent(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        raise wrkslots_cli._EdenRemovalBudgetRefusal("pool=locked")

    with pytest.raises(wrkslots_cli._EdenRemovalBudgetRefusal):
        wrkslots_cli._accounting_runner(spent)(["sl", "log"])

    def slow(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        raise subprocess.TimeoutExpired(list(argv), timeout or 0)

    assert wrkslots_cli._accounting_runner(slow)(["sl", "log"])[0] == 124


def test_an_ordinary_budget_starts_with_an_unread_journal() -> None:
    """#3187: an unread journal isn't an empty one, on any route.

    Recovery already started unknown, but an ordinary removal's
    budget claimed empty sets before anything had read a journal
    into it.  The pre-lock pass skipping a readable finish journal
    made that nearly true, and an unreadable or late-appearing one
    is where the refusal asserted that no checkout was journaled
    beside a remedy that hedged about whether a journal stood.
    The finish still notes the empty sets it actually reads, which
    is what earns the stronger sentence.
    """

    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a")
    unread = str(
        budget._refusal("Eden removal budget spent", "pre-destructive", "locked")
    )
    assert "hasn't read the finish journal" in unread, unread
    assert "no checkout is journaled" not in unread, unread

    wrkslots_cli._eden_budget_note_journal(
        budget, {"removed": [], "removing": []}
    )
    read = str(
        budget._refusal("Eden removal budget spent", "pre-destructive", "locked")
    )
    assert "no checkout is journaled removing or removed" in read, read


def test_classify_drafts_uses_the_injected_runner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: classification used to build its own runner and vanish."""

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenRemoval(mount)
    seen: list[tuple[str, ...]] = []

    def injected(argv: Sequence[str]) -> tuple[int, str, str]:
        seen.append(tuple(argv))
        return daemon(argv)

    def trap(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        raise AssertionError(f"the plain runner saw a removal call: {argv}")

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", trap)
    wrkslots_cli._enumerate_eden_manifest(
        config, record, record.checkouts[0], runner=injected
    )
    assert any("last(public(), 1000)" in argv for argv in seen)


def test_recovery_budgets_are_one_per_journal(tmp_path: Path) -> None:
    """#3187: a slow slot can't spend another slot's allowance."""

    token = wrkslots_cli._EDEN_RECOVERY_BUDGETS.set({})
    try:
        first = wrkslots_cli._eden_recovery_budget(tmp_path / "a.journal", "a")
        first.pre_destructive_seconds = 500.0
        assert wrkslots_cli._eden_recovery_budget(tmp_path / "a.journal", "a") is first
        other = wrkslots_cli._eden_recovery_budget(tmp_path / "b.journal", "b")
        assert other is not first and other.pre_destructive_seconds == 0.0
        # A scope restores the budget it covered.
        with wrkslots_cli._eden_removal_budget_scope(first):
            with wrkslots_cli._eden_removal_budget_scope(other):
                assert wrkslots_cli._EDEN_REMOVAL_BUDGET.get() is other
            assert wrkslots_cli._EDEN_REMOVAL_BUDGET.get() is first
        assert wrkslots_cli._EDEN_REMOVAL_BUDGET.get() is None
    finally:
        wrkslots_cli._EDEN_RECOVERY_BUDGETS.reset(token)


def test_legacy_seal_recovery_draws_on_its_journals_budget(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187: the one locked route that still reached Eden unbounded.

    A real validate batch leaves the seal and the paired finish,
    both identities go back to the three-tuple mount-id form an
    older journal carries, and recovery then runs through its real
    handler.  The upgrade re-proves the checkout before
    ``_recover_finish`` installs anything, so the seeded registry
    is what proves the point: its locked proof pool has five seconds
    left, every proof call the stub sees is clipped to that, and the
    upgrade and the resume draw on the one object rather than a
    fresh allowance each.  The stub also refuses an unbounded
    call outright, which is what the plain runner used to hand it.
    """

    root, config, _record, slot_path, mount = _external_eden_validate_row(tmp_path)
    mount.mkdir(parents=True)
    daemon = _StubEdenRemoval(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    empty = lambda _paths, **_options: wrkslots_cli._ProcessPathCensus(  # noqa: E731
        (), (), owner_cgroup_complete=True
    )
    monkeypatch.setattr(wrkslots_cli, "_capture_lsof_process_path_census", empty)
    monkeypatch.setattr(wrkslots_cli, "_capture_same_uid_process_path_census", empty)
    monkeypatch.setattr(
        wrkslots_cli,
        "_scoped_validation_run_cgroup_state",
        lambda _record: ("empty", None, "stubbed empty owner cgroup"),
    )

    class Interrupted(RuntimeError):
        pass

    def interrupt(point: str) -> None:
        if point == "after-finish-journal":
            raise Interrupted

    monkeypatch.setattr(wrkslots_cli, "_interrupt_for_test", interrupt)
    with pytest.raises(Interrupted):
        wrkslots_cli.main([
            "--project-root", str(root), "remove-validate-batch",
            "--coordinator-pid", str(os.getpid()), "--slot", "edenstuck=1",
        ])
    monkeypatch.setattr(wrkslots_cli, "_interrupt_for_test", lambda _point: None)

    journals = wrkslots_cli._outstanding_journals(config)
    assert len(journals) == 1
    finish_path = journals[0]
    seal_path = wrkslots_cli._validate_batch_seal_journal_path(config)
    finish = json.loads(finish_path.read_text(encoding="utf-8"))
    seal = json.loads(seal_path.read_text(encoding="utf-8"))
    metadata = slot_path.stat()
    legacy = [metadata.st_dev, metadata.st_ino, 865]
    finish["private_census_identity"] = legacy
    seal["targets"][0]["identity"] = legacy
    finish_path.write_text(json.dumps(finish, indent=2) + "\n", encoding="utf-8")
    seal_path.write_text(json.dumps(seal, indent=2) + "\n", encoding="utf-8")
    # The journal an older build wrote has no append-only evidence
    # naming the newer identity, as the lifecycle legacy case has it.
    shutil.rmtree(wrkslots_cli._event_directory(config))

    clock = _fake_clock(monkeypatch)
    budgets: list[wrkslots_cli._EdenRemovalBudget | None] = []
    inner = _BudgetStub(daemon, clock, lambda _argv: 0.0)

    def recorded(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        budgets.append(wrkslots_cli._EDEN_REMOVAL_BUDGET.get())
        return inner(argv, timeout=timeout)

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", recorded)
    real_upgrade = wrkslots_cli._upgrade_legacy_private_cleanup_identity
    upgrades: list[int] = []

    def upgrade(*args: object, **kwargs: object) -> tuple[int, int, int, str]:
        upgrades.append(len(inner.calls))
        return real_upgrade(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_upgrade_legacy_private_cleanup_identity", upgrade
    )
    budget = wrkslots_cli._EdenRemovalBudget(slot="edenstuck")
    budget.locked_seconds = wrkslots_cli._EDEN_LOCKED_SECONDS - 5.0
    token = wrkslots_cli._EDEN_RECOVERY_BUDGETS.set({finish_path: budget})
    try:
        code = wrkslots_cli.main([
            "--project-root", str(root), "recover",
            "--coordinator-pid", str(os.getpid()),
        ])
    finally:
        wrkslots_cli._EDEN_RECOVERY_BUDGETS.reset(token)

    assert code == 0
    assert inner.calls, "recovery made no Eden calls"
    # The upgrade's own proof comes first: info, then Sapling
    # status, both clipped to the locked pool's last five seconds.
    assert upgrades == [0], "the upgrade wasn't recovery's first Eden work"
    assert inner.calls[0][0][3:4] == ("info",)
    assert inner.calls[1][0][0] == "sl" and "status" in inner.calls[1][0]
    # Every proof call took the locked pool's last five seconds,
    # and the destructive reserve still gave ``eden remove`` its
    # whole cap.  Recovery is the route that most needs that
    # second half, since it can't defer its proof.
    remove_at = next(
        index for index, (call, _t) in enumerate(inner.calls)
        if call[3:4] == ("remove",)
    )
    assert all(timeout <= 5.0 for _call, timeout in inner.calls[:remove_at]), inner.calls
    assert inner.calls[remove_at][1] == 180.0, inner.calls
    assert budgets and all(item is budget for item in budgets)
    assert not slot_path.exists() and not mount.exists()
    assert not finish_path.exists() and not seal_path.exists()


def _process_group_script(*, leader_ignores: bool = False, output: str = "") -> str:
    """A leader whose child ignores SIGTERM, ready only once it does.

    ``sys.argv[1]`` is the child's ready file and ``sys.argv[2]``
    takes both process IDs, so a test synchronises on the group
    existing rather than betting that Python starts within a few
    seconds on a hot host.

    Both processes sleep far longer than
    ``_assert_process_group_gone`` will wait.  Matching lifetimes
    made that assertion vacuous, because a survivor nobody killed
    exited on its own just before the assertion complained; its
    ``finally`` kills whatever a failing case leaves behind.
    """

    child = (
        "import pathlib, signal, sys, time; "
        "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
        "pathlib.Path(sys.argv[1]).write_text('1'); time.sleep(600)"
    )
    return (
        "import os, pathlib, signal, subprocess, sys, time\n"
        + ("signal.signal(signal.SIGTERM, signal.SIG_IGN)\n" if leader_ignores else "")
        + f"child = subprocess.Popen([sys.executable, '-c', {child!r}, sys.argv[1]])\n"
        "while not pathlib.Path(sys.argv[1]).exists(): time.sleep(0.01)\n"
        "pathlib.Path(sys.argv[2]).write_text(f'{os.getpid()} {child.pid}')\n"
        + output
        + "time.sleep(600)\n"
    )


def _assert_process_group_gone(pids_file: Path) -> None:
    pids = [int(item) for item in pids_file.read_text(encoding="utf-8").split()]
    assert len(pids) == 2
    try:
        for pid in pids:
            # Generous, because this waits on process exit rather
            # than measuring how fast a loaded host reaps a group.
            deadline = time.monotonic() + 60.0
            while Path(f"/proc/{pid}").exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            assert not Path(f"/proc/{pid}").exists(), f"process {pid} survived"
    finally:
        for pid in pids:
            try:
                os.kill(pid, 9)
            except OSError:
                pass


def _dying_wrapper_stub(
    directory: Path, name: str, hang_on: str | None = None
) -> Path:
    """A real executable whose helper ignores SIGTERM and holds the pipes.

    The wrapper exits as soon as the helper exists, which is the
    shape ``subprocess.run(timeout=...)`` can't bound: POSIX kills
    a leader that's already dead, then waits without a bound for
    stdout.  Nothing here patches a runner, because a stubbed
    ``_run`` or ``subprocess.run`` is exactly what hid this.
    ``hang_on`` leaves every other invocation succeeding at once,
    so a caller that carries on after the timeout is visible in
    the call log instead of paying a second timeout.
    """

    directory.mkdir(parents=True, exist_ok=True)
    ready = directory / f"{name}.ready"
    pids = directory / f"{name}.pids"
    path = directory / name
    path.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$*\" >> {directory / f'{name}.calls'}\n"
        + (
            f"case \"$*\" in *{hang_on}*) ;; *) exit 0 ;; esac\n"
            if hang_on is not None
            else ""
        )
        + f"( trap '' TERM; echo ready > {ready}; "
        "while :; do sleep 600; done ) &\n"
        "child=$!\n"
        f"while [ ! -e {ready} ]; do sleep 0.01; done\n"
        f"printf '%s %s' \"$$\" \"$child\" > {pids}\n"
        "exit 0\n"
    )
    path.chmod(0o755)
    return pids


def test_peer_unmount_reaps_the_group_of_a_dying_wrapper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the budgeted peer unmount, through its real host runner.

    Only the mount table is fixture data.  The ``umount`` on PATH
    is a real process, the budget clips it to eight seconds --
    generous for a shell to start on a hot host, and the wait the
    test pays -- and the assertion is that neither the wrapper
    nor its SIGTERM-ignoring helper survives the refusal.
    """

    config, record, _slot_path, mount = _current_eden_validate(tmp_path)
    nested = mount / "nested"
    entries = slotimage._parse_mount_table(_peer_table((mount, nested)))
    monkeypatch.setattr(
        slotimage, "verification_table", lambda fresh=False, timeout=None: entries
    )
    monkeypatch.setattr(slotimage, "_via_user_manager", lambda anchor=None: False)
    monkeypatch.setattr(slotimage, "TERM_GRACE_SECONDS", 0.2)
    pids = _dying_wrapper_stub(tmp_path / "bin", "umount")
    monkeypatch.setenv("PATH", f"{tmp_path / 'bin'}:/usr/bin:/bin")
    budget = wrkslots_cli._EdenRemovalBudget(slot=record.slot)
    budget.pre_destructive_seconds = wrkslots_cli._EDEN_PRE_DESTRUCTIVE_SECONDS - 8.0

    with wrkslots_cli._eden_removal_budget_scope(budget), pytest.raises(
        wrkslots_cli.Refusal, match="cannot unmount Eden peer"
    ) as caught:
        wrkslots_cli._unmount_eden_peer_group(
            str(mount), wrkslots_cli._eden_peer_managed_roots(config, record)
        )

    assert "timed out" in str(caught.value)
    _assert_process_group_gone(pids)


def test_redirection_unbind_reaps_the_group_of_a_dying_wrapper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the budgeted unbind, through ``worktreesimage._run``.

    A scratch ``sudo`` on PATH stands in for the privileged
    wrapper, which is the process whose death used to leave the
    helper holding the pipes and the caller waiting on them.  The
    unbind runs in the destructive phase, as it does inside the
    removal sequence, with its per-call cap cut to eight seconds
    and reserve to spare.  That spare reserve is the point of the
    second redirection: only the first umount hangs, so a loop
    that carried on would unbind the second and read the mount
    table to verify it, which is mount work behind a helper that
    may still hold the namespace on either real privileged route.
    A scratch ``sudo`` runs as the caller, so this can't show the
    transient-service or root helper itself; it shows the caller
    coming back bounded, the reachable group gone, and nothing
    further attempted.
    """

    config_dir = tmp_path / ".eden-state"
    derived = tmp_path / "buck-out"
    second = tmp_path / "other-out"
    derived.mkdir(parents=True)
    second.mkdir()
    config_dir.mkdir()
    wrkslots_cli._record_eden_redirections(
        config_dir,
        {"buck-out": {"form": "bind", "derived": str(derived),
                      "target": str(tmp_path / "target")},
         "other-out": {"form": "bind", "derived": str(second),
                       "target": str(tmp_path / "other-target")}},
    )
    monkeypatch.setattr(worktreesimage, "_in_host_mount_namespace", lambda: True)
    monkeypatch.setattr(
        "wrkslots.worktreesimage.privexec.refusal", lambda *a, **k: None
    )
    monkeypatch.setattr(slotimage, "TERM_GRACE_SECONDS", 0.2)
    monkeypatch.setattr(worktreesimage, "_SUDO_TIMEOUT_SECONDS", 8.0)
    tables: list[str] = []

    def table(
        mountinfo: Path = Path("/proc/self/mountinfo"), *, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        tables.append(str(mountinfo))
        return []

    def own(
        fresh: bool = False, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        tables.append("own")
        return []

    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(slotimage, "mount_table", table)
    monkeypatch.setattr(slotimage, "verification_table", own)
    pids = _dying_wrapper_stub(tmp_path / "bin", "sudo", hang_on=str(derived))
    monkeypatch.setenv("PATH", f"{tmp_path / 'bin'}:/usr/bin:/bin")
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a", phase="destructive")

    with wrkslots_cli._eden_removal_budget_scope(budget):
        problems = wrkslots_cli._unbind_eden_redirections(config_dir)

    assert len(problems) == 1 and "timed out after" in problems[0], problems
    assert "may still be running" in problems[0], problems
    calls = (tmp_path / "bin" / "sudo.calls").read_text(encoding="utf-8")
    assert calls.splitlines() == [f"-n umount {derived}"]
    assert tables == []
    _assert_process_group_gone(pids)


def _write_stateful_unbind_sudo(directory: Path, state: Path) -> None:
    """Write the stateful scratch ``sudo`` of ``_stateful_unbind_stub``."""

    path = directory / "sudo"
    path.write_text(
        f"#!{sys.executable}\n"
        "import sys\n"
        "from pathlib import Path\n"
        f"state = Path({str(state)!r})\n"
        f"calls = Path({str(directory / 'sudo.calls')!r})\n"
        "with calls.open('a', encoding='utf-8') as handle:\n"
        "    handle.write(' '.join(sys.argv[1:]) + '\\n')\n"
        "target = sys.argv[-1]\n"
        "flag = next(\n"
        "    (p for p in state.iterdir()\n"
        "     if p.suffix not in ('.fail', '.stacked') and p.read_text() == target), None)\n"
        "if flag is None:\n"
        "    print(f'umount: {target}: not mounted.', file=sys.stderr)\n"
        "    raise SystemExit(1)\n"
        "fail = state / (flag.name + '.fail')\n"
        "if fail.exists():\n"
        "    fail.unlink()\n"
        "    print('umount: target is busy', file=sys.stderr)\n"
        "    raise SystemExit(1)\n"
        "stacked = state / (flag.name + '.stacked')\n"
        "if stacked.exists():\n"
        "    stacked.unlink()  # the top copy went; one still stands\n"
        "    raise SystemExit(0)\n"
        "flag.unlink()\n",
        encoding="utf-8",
    )
    path.chmod(0o755)


def _stateful_unbind_stub(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    binds: Mapping[str, Path],
    *,
    unreadable_reads: int = 0,
    peer_namespace: bool = False,
) -> tuple[Path, Path, list[tuple[str, float | None]]]:
    """A modeled kernel for the redirection unbind (#3187).

    A flag file means the bind is mounted on the host, ``umount``
    of a present bind clears it, and ``umount`` of an absent one
    exits 1 with ``not mounted.``, which is what the real command
    says about a mount point its bind already left.  A
    ``<name>.fail`` flag makes that bind busy once, and a
    ``<name>.stacked`` one lets a successful umount take only the
    top copy, so the host still shows the point.  Pid 1's table
    comes from the same flags, so it never disagrees with the stub
    kernel, and ``unreadable_reads`` makes its first reads fail
    instead.  This process's own table holds none of the points,
    which is the peer namespace a review caught the unbind
    judging by: the ordinary cases forced the host namespace and
    stubbed one table for both views, so they couldn't see a busy
    host bind reading clean.  ``peer_namespace`` therefore also
    routes the privileged command the way production does there,
    through a scratch ``systemd-run`` that records its argv and
    runs what follows the ``--``.  That's still the caller running
    as itself, so it proves the routing and the callers' logic
    against a modeled kernel rather than a real bind, transient
    service or root helper.  Every table read records which table
    it asked for, so a read of the wrong one fails the case
    instead of passing it.
    """

    monkeypatch.setattr(
        worktreesimage, "_in_host_mount_namespace", lambda: not peer_namespace
    )
    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(
        "wrkslots.worktreesimage.privexec.refusal", lambda *a, **k: None
    )
    state = tmp_path / "mounted"
    state.mkdir()
    for name, derived in binds.items():
        (state / name).write_text(str(derived), encoding="utf-8")
    directory = tmp_path / "bin"
    directory.mkdir()
    _write_stateful_unbind_sudo(directory, state)
    manager = directory / "systemd-run"
    manager.write_text(
        f"#!{sys.executable}\n"
        "import os, sys\n"
        "from pathlib import Path\n"
        f"calls = Path({str(directory / 'systemd.calls')!r})\n"
        "with calls.open('a', encoding='utf-8') as handle:\n"
        "    handle.write(' '.join(sys.argv[1:]) + '\\n')\n"
        "inner = sys.argv[sys.argv.index('--') + 1:]\n"
        "os.execvp(inner[0], inner)\n",
        encoding="utf-8",
    )
    manager.chmod(0o755)
    tables: list[tuple[str, float | None]] = []
    host_reads = [0]

    def table(
        mountinfo: Path = Path("/proc/self/mountinfo"), *, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        tables.append((str(mountinfo), timeout))
        if mountinfo != Path("/proc/1/mountinfo"):
            return []  # this namespace holds none of the host's binds
        host_reads[0] += 1
        if host_reads[0] <= unreadable_reads:
            raise slotimage.ImageError("cannot read /proc/1/mountinfo: timed out")
        return [
            slotimage.MountEntry(
                mount_point=Path(flag.read_text(encoding="utf-8")),
                fstype="btrfs",
                source="/dev/loop1",
            )
            for flag in sorted(state.iterdir())
            if flag.suffix not in (".fail", ".stacked")
        ]

    def own(
        fresh: bool = False, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        tables.append(("own", timeout))
        return []

    monkeypatch.setattr(slotimage, "mount_table", table)
    monkeypatch.setattr(slotimage, "verification_table", own)
    monkeypatch.setenv("PATH", f"{directory}:/usr/bin:/bin")
    return state, directory, tables


#: One unbind table read, as the stub records it (#3187): pid 1's
#: table, at the per-call cap every route clips from.
_HOST_TABLE_READ = ("/proc/1/mountinfo", 120.0)


def _mounted_binds(state: Path) -> list[str]:
    return sorted(
        flag.name for flag in state.iterdir()
        if flag.suffix not in (".fail", ".stacked")
    )


def test_redirection_unbind_still_collects_ordinary_failures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: stopping is a timeout rule, not a failure rule.

    A umount that exits nonzero finished, so nothing may still
    hold the namespace and the caller still deserves every
    problem that stands.  Both redirections take their attempt
    here, through the stateful scratch ``sudo``, and both are
    busy once with their bind still in the table the failure
    earns.  The table therefore excuses neither, and the
    original busy failure is what the caller sees rather than a
    still-mounted problem invented from the read.  Each read is
    fresh and charged to the destructive pool between the
    umounts, because the budgeted route doesn't get a free
    external call for judging a failure.
    """

    config_dir = tmp_path / ".eden-state"
    first = tmp_path / "buck-out"
    second = tmp_path / "other-out"
    first.mkdir(parents=True)
    second.mkdir()
    config_dir.mkdir()
    wrkslots_cli._record_eden_redirections(
        config_dir,
        {"buck-out": {"form": "bind", "derived": str(first),
                      "target": str(tmp_path / "target")},
         "other-out": {"form": "bind", "derived": str(second),
                       "target": str(tmp_path / "other-target")}},
    )
    state, directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, {"buck-out": first, "other-out": second}
    )
    (state / "buck-out.fail").write_text("busy once", encoding="utf-8")
    (state / "other-out.fail").write_text("busy once", encoding="utf-8")
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a", phase="destructive")

    with wrkslots_cli._eden_removal_budget_scope(budget):
        problems = wrkslots_cli._unbind_eden_redirections(config_dir)

    assert len(problems) == 2, problems
    assert all("target is busy" in problem for problem in problems), problems
    assert not any("still mounted" in problem for problem in problems), problems
    assert _mounted_binds(state) == ["buck-out", "other-out"]
    calls = (directory / "sudo.calls").read_text(encoding="utf-8")
    assert calls.splitlines() == [
        f"-n umount {first}", f"-n umount {second}",
    ]
    assert tables == [_HOST_TABLE_READ] * 2
    assert [label for label, _seconds in budget.calls] == [
        f"umount {first}", "host mount table",
        f"umount {second}", "host mount table",
    ]


def test_budget_refusal_for_the_unbind_table_propagates(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: a pool spent before the read refuses by name.

    The umount fails ordinarily and its charge carries the
    destructive pool past its end, so the read that would judge
    the failure has no allowance at all.  Folding that refusal
    into a problem would hand the removal a journal-shaped
    answer where a pool with nothing left stops it by name, and
    the removal's caller would never learn the pool ran out.
    The table is never read, since a refused call doesn't run.
    A read that spends what was left is the other shape, and it
    has its own case below.
    """

    config_dir = tmp_path / ".eden-state"
    derived = tmp_path / "buck-out"
    derived.mkdir(parents=True)
    config_dir.mkdir()
    wrkslots_cli._record_eden_redirections(
        config_dir,
        {"buck-out": {"form": "bind", "derived": str(derived),
                      "target": str(tmp_path / "target")}},
    )
    _state, _directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, {"buck-out": derived}
    )
    clock = _fake_clock(monkeypatch)

    def slow_failure(
        argv: list[str], *, sudo: bool = False, timeout: float | None = None
    ) -> subprocess.CompletedProcess[str]:
        assert argv == ["umount", str(derived)] and sudo and timeout == 10.0
        clock[0] += 15.0  # the allowance, and the reap behind it
        raise worktreesimage.WorktreesImageError(
            f"sudo -n umount {derived} failed: umount: not mounted."
        )

    monkeypatch.setattr(worktreesimage, "_run", slow_failure)
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a", phase="destructive")
    budget.destructive_seconds = wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS - 10.0

    with wrkslots_cli._eden_removal_budget_scope(budget), pytest.raises(
        wrkslots_cli._EdenRemovalBudgetRefusal, match="pool=destructive"
    ) as caught:
        wrkslots_cli._unbind_eden_redirections(config_dir)

    assert "budget spent before host mount table" in str(caught.value)
    assert tables == []


def test_pool_the_unbind_table_spends_does_not_refuse_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the guide's other half, since the two shapes differ.

    A pool with nothing left before the read refuses by name and
    the read never runs.  Here ten seconds stand when the read
    starts, so it runs with that allowance, times out inside it,
    and its charge carries the pool past its end.  Outside
    supervision that timeout is an ``ImageError`` -- an unreadable
    host table -- rather than a budget refusal, so the original
    busy problem is what stands and only a later external call
    would meet the spent pool.  The guide claimed a spent pool
    there refuses by name, which is true of the first shape
    alone.
    """

    config_dir = tmp_path / ".eden-state"
    derived = tmp_path / "buck-out"
    derived.mkdir(parents=True)
    config_dir.mkdir()
    wrkslots_cli._record_eden_redirections(
        config_dir,
        {"buck-out": {"form": "bind", "derived": str(derived),
                      "target": str(tmp_path / "target")}},
    )
    _state, _directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, {"buck-out": derived}
    )
    clock = _fake_clock(monkeypatch)

    def busy(
        argv: list[str], *, sudo: bool = False, timeout: float | None = None
    ) -> subprocess.CompletedProcess[str]:
        assert argv == ["umount", str(derived)] and sudo and timeout == 10.0
        raise worktreesimage.WorktreesImageError(
            f"sudo -n umount {derived} failed: umount: target is busy"
        )

    def slow_table(
        mountinfo: Path = Path("/proc/self/mountinfo"), *, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        tables.append((str(mountinfo), timeout))
        clock[0] += 15.0  # its allowance, and the reap behind it
        raise slotimage.ImageError("cannot read /proc/1/mountinfo: timed out")

    monkeypatch.setattr(worktreesimage, "_run", busy)
    monkeypatch.setattr(slotimage, "mount_table", slow_table)
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a", phase="destructive")
    budget.destructive_seconds = wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS - 10.0

    with wrkslots_cli._eden_removal_budget_scope(budget):
        problems = wrkslots_cli._unbind_eden_redirections(config_dir)

    assert len(problems) == 1 and "target is busy" in problems[0], problems
    assert tables == [("/proc/1/mountinfo", 10.0)]
    assert budget.destructive_seconds > wrkslots_cli._EDEN_DESTRUCTIVE_SECONDS
    assert [label for label, _seconds in budget.calls] == [
        f"umount {derived}", "host mount table",
    ]


@pytest.mark.parametrize("timed_out", [True, False])
def test_create_rollback_keeps_the_record_an_unbind_problem_needs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, timed_out: bool
) -> None:
    """#3187: the rollback caller, which the loop cases can't see.

    A rollback carries no removal budget, so its unbind takes
    the privileged command's own bound, and the prompt return
    the reap bought used to let this caller delete every slot
    entry behind a helper that may still be running.  Losing
    ``.eden-state`` is the part that doesn't recover, because
    ``wrkslots-redirections.json`` there is the only record a
    ``cleanup-failed`` retry reads, so a bind that never went
    away could outlive a rollback that later reported itself
    clean.  An ordinary unbind failure lost the record the
    same way, and both shapes have to stop before any
    deletion.  The retry at the end is what proves the record
    still works rather than merely existing, and it runs
    against the stateful stub rather than one that always
    succeeds.  That's the difference that matters for the
    timeout, because the helper the operator waits for usually
    does finish: the retry repeats a finished ``umount``, hears
    ``not mounted``, and only the mount table can tell it the
    bind is already gone.  The attempt that timed out reads no
    table at all, which the recorded reads pin.
    """

    slot = tmp_path / "eden-a"
    config_dir = slot / ".eden-state"
    config_dir.mkdir(parents=True)
    (slot / "checkout").mkdir()
    target = slot / "buck-out-target"
    target.mkdir()
    (target / "data").write_text("x\n", encoding="utf-8")
    derived = tmp_path / "derived-buck-out"
    derived.mkdir()
    # A derived symlink the caller would unlink first, so
    # carrying on shows up there as well as in the slot.
    link = tmp_path / "derived-link"
    link.symlink_to(target)
    forms = {"buck-out": {"form": "bind", "derived": str(derived),
                          "target": str(target)}}
    wrkslots_cli._record_eden_redirections(config_dir, forms)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    state, directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, {"buck-out": derived}
    )
    pids: Path | None = None
    if timed_out:
        monkeypatch.setattr(slotimage, "TERM_GRACE_SECONDS", 0.2)
        monkeypatch.setattr(worktreesimage, "_SUDO_TIMEOUT_SECONDS", 8.0)
        # The dying wrapper stands in for the first attempt
        # alone; the retry goes back to the modeled kernel,
        # whose flag the test clears the way a helper that
        # eventually succeeded would have.
        pids = _dying_wrapper_stub(directory, "sudo", hang_on=str(derived))
    else:
        (state / "buck-out.fail").write_text("busy once", encoding="utf-8")
    config = _direct_config(tmp_path)

    def rollback() -> tuple[str, ...]:
        return wrkslots_cli._eden_remove_slot_storage(
            config, slot, ["buck-out-target"], [str(derived), str(link)],
            mount=slot / "checkout",
        )

    problems = rollback()

    assert len(problems) == 1 and "cannot unbind redirection buck-out" in problems[0]
    assert ("may still be running" in problems[0]) is timed_out
    if pids is not None:
        _assert_process_group_gone(pids)
    # A timeout earns no table read in its own attempt, while
    # the ordinary busy failure earns the fresh read that still
    # shows its bind and so keeps the problem.
    assert tables == ([] if timed_out else [_HOST_TABLE_READ])
    assert _mounted_binds(state) == ["buck-out"]
    assert sorted(entry.name for entry in slot.iterdir()) == [
        ".eden-state", "buck-out-target", "checkout",
    ]
    assert wrkslots_cli._load_eden_redirection_forms(config_dir) == forms
    assert (target / "data").read_text(encoding="utf-8") == "x\n"
    assert derived.is_dir() and link.is_symlink()

    # The retry a cleanup-failed journal drives.  Behind a
    # timeout the helper has finished and taken the bind with
    # it, so the modeled kernel starts the retry with nothing
    # mounted and answers the repeated umount the way the real
    # command does; behind the busy failure the same stub simply
    # lets the umount through.  Either way the record names the
    # bind again, and the storage goes only after the table
    # proves the mount point absent.
    if timed_out:
        (state / "buck-out").unlink()
        _write_stateful_unbind_sudo(directory, state)

    assert rollback() == ()

    assert _mounted_binds(state) == []
    calls = (directory / "sudo.calls").read_text(encoding="utf-8")
    assert calls.splitlines() == [f"-n umount {derived}"] * 2
    assert tables == [_HOST_TABLE_READ] * (1 if timed_out else 2)
    assert not slot.exists() and not link.is_symlink()


def _eden_rollback_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, names: Sequence[str]
) -> tuple[Path, dict[str, Path], Path, Callable[[], tuple[str, ...]]]:
    """One Eden slot's storage, and the rollback that removes it (#3187).

    The derived symlink beside the binds is storage the rollback
    unlinks only behind a clean unbind, so a kept slot shows up
    there as well as in the slot itself.
    """

    slot = tmp_path / "eden-a"
    (slot / ".eden-state").mkdir(parents=True)
    (slot / "checkout").mkdir()
    target = slot / "buck-out-target"
    target.mkdir()
    (target / "data").write_text("x\n", encoding="utf-8")
    derived = {}
    for name in names:
        derived[name] = tmp_path / f"derived-{name}"
        derived[name].mkdir()
    link = tmp_path / "derived-link"
    link.symlink_to(target)
    wrkslots_cli._record_eden_redirections(
        slot / ".eden-state",
        {name: {"form": "bind", "derived": str(path), "target": str(target)}
         for name, path in derived.items()},
    )
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    config = _direct_config(tmp_path)

    def rollback() -> tuple[str, ...]:
        return wrkslots_cli._eden_remove_slot_storage(
            config, slot, ["buck-out-target"],
            [*(str(path) for path in derived.values()), str(link)],
            mount=slot / "checkout",
        )

    return slot, derived, link, rollback


def test_rollback_retry_finishes_a_partial_unbind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: a retry finishes what the first attempt started.

    Two binds, and the second is busy once.  The first attempt
    unmounts the first bind and keeps the storage behind the
    second one's problem, which is exactly the state a review
    probe got stuck in: the mount point outlives its bind, so
    the retry repeated a finished ``umount``, heard ``not
    mounted``, and by the second retry nothing was mounted at
    all while the rollback still couldn't proceed.  The same
    stateful ``sudo`` runs every attempt here, so the retry
    hears that refusal for real and the fresh table is what
    recognizes the bind as already unbound.  Only then does the
    second bind go, and the storage behind it.
    """

    slot, derived, link, rollback = _eden_rollback_slot(
        tmp_path, monkeypatch, ["a-out", "b-out"]
    )
    state, directory, tables = _stateful_unbind_stub(tmp_path, monkeypatch, derived)
    (state / "b-out.fail").write_text("busy once", encoding="utf-8")

    problems = rollback()

    assert len(problems) == 1 and "b-out" in problems[0], problems
    assert "target is busy" in problems[0]
    assert _mounted_binds(state) == ["b-out"]
    assert slot.is_dir() and link.is_symlink()
    assert all(path.is_dir() for path in derived.values())

    assert rollback() == ()

    assert _mounted_binds(state) == []
    assert not slot.exists() and not link.is_symlink()
    calls = (directory / "sudo.calls").read_text(encoding="utf-8")
    # The retry really did repeat the finished umount, and the
    # table judged that failure rather than the loop skipping it.
    assert calls.splitlines() == [
        f"-n umount {derived['a-out']}", f"-n umount {derived['b-out']}",
        f"-n umount {derived['a-out']}", f"-n umount {derived['b-out']}",
    ]
    assert tables == [_HOST_TABLE_READ] * 4


def test_rollback_retry_finishes_when_the_table_read_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: an unreadable table proves nothing, either way round.

    One bind and two unreadable reads.  The first attempt's
    ``umount`` is busy and the table can't judge it, so the
    original busy problem stands rather than a verification
    problem taking its place.  The retry unmounts the bind and
    then can't verify it, which keeps the storage with nothing
    mounted.  A further retry is where that finished work gets
    recognized: ``umount`` says ``not mounted``, the table
    reads at last, and it proves the mount point absent.
    """

    slot, derived, link, rollback = _eden_rollback_slot(
        tmp_path, monkeypatch, ["buck-out"]
    )
    state, directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, derived, unreadable_reads=2
    )
    (state / "buck-out.fail").write_text("busy once", encoding="utf-8")

    problems = rollback()

    assert len(problems) == 1 and "target is busy" in problems[0], problems
    assert "cannot verify" not in problems[0]
    assert _mounted_binds(state) == ["buck-out"] and slot.is_dir()

    problems = rollback()

    assert len(problems) == 1 and "cannot verify redirection unbind" in problems[0]
    assert "host mount table" in problems[0]
    assert _mounted_binds(state) == []
    assert slot.is_dir() and link.is_symlink()

    assert rollback() == ()

    assert not slot.exists() and not link.is_symlink()
    calls = (directory / "sudo.calls").read_text(encoding="utf-8")
    assert calls.splitlines() == [f"-n umount {derived['buck-out']}"] * 3
    assert tables == [_HOST_TABLE_READ] * 3


@pytest.mark.parametrize("shape", ["busy", "stacked"])
def test_peer_namespace_rollback_judges_the_unbind_by_the_host_table(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, shape: str
) -> None:
    """#3187: a peer namespace can't call a live host bind clean.

    The privileged ``umount`` runs in the host namespace wherever
    this process sits, because ``worktreesimage`` wraps a caller
    outside it in a user-manager service there.  The table that
    judged the result didn't follow it: outside a coordinator box
    the verification table is this process's own, and a peer
    namespace needn't hold the mount point at all.  A busy host
    bind therefore read as already unbound, and the rollback
    deleted the storage and the only redirection record behind a
    bind that was still live; a successful umount was verified
    against the same empty view, so a stacked copy the host still
    held looked gone too.  The ordinary cases couldn't see either
    one, since they forced the host namespace and stubbed one
    table for both views.

    Here this namespace's table lacks the point on every read and
    pid 1's still shows it, which is the whole regression.  The
    busy shape keeps its original problem and the stacked shape
    reports the bind still mounted, both keep every slot entry,
    and the recorded reads pin pid 1's table alone.  The retry
    then finishes in the same peer namespace, so the host table
    isn't a refusal a rollback can never get past.
    """

    slot, derived, link, rollback = _eden_rollback_slot(
        tmp_path, monkeypatch, ["buck-out"]
    )
    state, directory, tables = _stateful_unbind_stub(
        tmp_path, monkeypatch, derived, peer_namespace=True
    )
    flag = "buck-out.fail" if shape == "busy" else "buck-out.stacked"
    (state / flag).write_text(shape, encoding="utf-8")
    point = derived["buck-out"]

    problems = rollback()

    assert len(problems) == 1, problems
    if shape == "busy":
        assert "cannot unbind redirection buck-out" in problems[0]
        assert "target is busy" in problems[0]
        assert "still mounted" not in problems[0]
    else:
        assert problems[0] == f"redirection buck-out still mounted at {point}"
    assert _mounted_binds(state) == ["buck-out"]
    assert sorted(entry.name for entry in slot.iterdir()) == [
        ".eden-state", "buck-out-target", "checkout",
    ]
    assert wrkslots_cli._load_eden_redirection_forms(slot / ".eden-state")
    assert point.is_dir() and link.is_symlink()
    assert tables == [_HOST_TABLE_READ]

    assert rollback() == ()

    assert _mounted_binds(state) == []
    assert not slot.exists() and not link.is_symlink()
    assert tables == [_HOST_TABLE_READ] * 2
    routed = (directory / "systemd.calls").read_text(encoding="utf-8")
    assert routed.splitlines() == [
        "--user --wait --pipe --collect -p PrivateMounts=no -- "
        f"sudo -n umount {point}"
    ] * 2


def test_removal_retry_removes_the_mount_points_a_partial_unbind_kept(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the removal caller, which shares the unbind and the trap.

    ``_clean_eden_derived_redirections`` returns any problem
    before it removes a mount point, so a partial unbind there
    left the finish journal repeating a finished unmount too.
    The fix sits in the unbind both callers share, and this is
    the budgeted half of it: the retry's table reads are fresh,
    clipped and charged to the destructive pool, and the mount
    points go only behind the clean run.
    """

    slot = tmp_path / "eden-a"
    (slot / ".eden-state").mkdir(parents=True)
    derived = {}
    for name in ("a-out", "b-out"):
        derived[name] = tmp_path / f"derived-{name}"
        derived[name].mkdir()
    target = slot / "buck-out-target"
    wrkslots_cli._record_eden_redirections(
        slot / ".eden-state",
        {name: {"form": "bind", "derived": str(path), "target": str(target)}
         for name, path in derived.items()},
    )
    state, _directory, tables = _stateful_unbind_stub(tmp_path, monkeypatch, derived)
    (state / "b-out.fail").write_text("busy once", encoding="utf-8")
    redirections = tuple(
        wrkslots_cli._EdenDerivedRedirection(path, "bind", target)
        for path in derived.values()
    )
    budget = wrkslots_cli._EdenRemovalBudget(slot="eden-a", phase="destructive")

    with wrkslots_cli._eden_removal_budget_scope(budget):
        problems = wrkslots_cli._clean_eden_derived_redirections(slot, redirections)

        assert len(problems) == 1 and "target is busy" in problems[0], problems
        assert _mounted_binds(state) == ["b-out"]
        assert all(path.is_dir() for path in derived.values())

        assert wrkslots_cli._clean_eden_derived_redirections(slot, redirections) == ()

    assert _mounted_binds(state) == []
    assert not any(path.exists() for path in derived.values())
    assert tables == [_HOST_TABLE_READ] * 4
    assert [label for label, _seconds in budget.calls] == [
        f"umount {derived['a-out']}", "host mount table",
        f"umount {derived['b-out']}", "host mount table",
    ] * 2


@pytest.mark.parametrize("leader_ignores", [False, True])
def test_stopping_a_group_kills_a_descendant_that_ignores_sigterm(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, leader_ignores: bool
) -> None:
    """#3187: one real group, since a stub can't prove a group died.

    The polite leader is the case that matters, and it's the
    ordinary one -- a Sapling or daemon client exits on SIGTERM
    while its helper doesn't.  Asking ``poll()`` whether the group
    still needs a SIGKILL reaps exactly that leader, so the answer
    was always no and the helper kept the checkout.  The leader
    reports itself ready on stdout, so nothing here waits on a
    wall clock for Python to start.
    """

    monkeypatch.setattr(wrkslots_cli, "_AGENT_REMOVE_BATCH_TERM_GRACE_SECONDS", 0.2)
    monkeypatch.setattr(wrkslots_cli, "_AGENT_REMOVE_BATCH_REAP_SECONDS", 5.0)
    pids_file = tmp_path / "pids"
    process = subprocess.Popen(
        [
            sys.executable, "-c",
            _process_group_script(
                leader_ignores=leader_ignores,
                output="print('ready', flush=True)\n",
            ),
            str(tmp_path / "ready"), str(pids_file),
        ],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        start_new_session=True,
    )
    assert process.stdout is not None
    assert process.stdout.readline() == "ready\n"

    wrkslots_cli._stop_process_group(process)

    assert process.returncode is not None
    _assert_process_group_gone(pids_file)


def test_sl_cat_overshoot_kills_a_descendant_that_ignores_sigterm(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the bytes runner's stop, through the runner itself.

    An overshoot is what stops the group, so the timeout can stay
    generous and a loaded host can't flake the case; the runner's
    timeout path calls this same stop.  The leader takes SIGTERM
    politely after writing past the reported size, which is the
    shape where waiting on the leader used to return with its
    helper still running.
    """

    monkeypatch.setattr(wrkslots_cli, "_AGENT_REMOVE_BATCH_TERM_GRACE_SECONDS", 0.2)
    monkeypatch.setattr(wrkslots_cli, "_AGENT_REMOVE_BATCH_REAP_SECONDS", 5.0)
    pids_file = tmp_path / "pids"
    _rc, total, _errors = wrkslots_cli._eden_bytes_runner(
        [
            sys.executable, "-c",
            _process_group_script(output="os.write(1, b'y' * 100000)\n"),
            str(tmp_path / "ready"), str(pids_file),
        ],
        1000, lambda _chunk: None, timeout=120.0,
    )
    assert total == 1001
    _assert_process_group_gone(pids_file)


def test_sl_cat_streams_under_the_reported_size(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187: the known size bounds the cat before it spawns.

    Real subprocesses here, because a stub can't prove the runner
    doesn't buffer.  An exact file arrives in chunks while stderr
    drains beside it, and a command that produces more than
    Sapling reported stops at one byte past the size instead of
    growing in memory.
    """

    monkeypatch.setattr(wrkslots_cli, "_AGENT_REMOVE_BATCH_TERM_GRACE_SECONDS", 0.2)
    chunks: list[bytes] = []
    script = (
        "import os, sys\n"
        "os.write(2, b'e' * 200000)\n"
        "sys.stdout.buffer.write(b'x' * 200000)\n"
    )
    rc, total, errors = wrkslots_cli._eden_bytes_runner(
        [sys.executable, "-c", script], 200000, chunks.append, timeout=30.0
    )
    assert (rc, total) == (0, 200000)
    assert b"".join(chunks) == b"x" * 200000
    assert max(len(chunk) for chunk in chunks) <= 64 * 1024
    assert len(errors) == 64 * 1024

    chunks.clear()
    script = (
        "import sys, time\n"
        "sys.stdout.buffer.write(b'y' * 10000000); sys.stdout.buffer.flush()\n"
        "time.sleep(60)\n"
    )
    _rc, total, _errors = wrkslots_cli._eden_bytes_runner(
        [sys.executable, "-c", script], 1000, chunks.append, timeout=30.0
    )
    assert total == 1001 and b"".join(chunks) == b"y" * 1000


def test_huge_symlink_parent_refuses_before_the_cat(tmp_path: Path) -> None:
    """#3187: the one parent held in memory is judged by its size first."""

    def runner(argv: Sequence[str]) -> tuple[int, str, str]:
        return (0, f"{5000:10d} l link\x00", "")

    def trap(
        argv: Sequence[str], limit: int, sink: Callable[[bytes], None]
    ) -> tuple[int, int, str]:
        raise AssertionError(f"the cat spawned for a 5000-byte symlink: {argv}")

    entry = wrkslots_cli._EdenFileEntry(
        path="link", status="M", kind="symlink", sha256=None, size=1,
        executable=False, copy_source=None, parent_filenode=None, target="x",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="5000-byte symlink"):
        wrkslots_cli._enumerate_eden_parents(
            runner, trap, tmp_path, "main", REV, (entry,)
        )

def test_eden_resume_salvage_needed_names_recover(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A journaled resume refuses by name, pointing at recover (#2827)."""
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    daemon = _StubEdenSalvage(mount)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    journal: dict[str, object] = {"removed": [], "removing": ["main"]}

    with pytest.raises(wrkslots_cli.Refusal, match="wrkslots recover"):
        wrkslots_cli._finish_remove_paths(
            config,
            record,
            journal,
            wrkslots_cli._GitVcs(),
            wrkslots_cli._FinishContext(
                mode="remove", actor="coordinator", journaled_resume=True
            ),
            journal_path=tmp_path / "finish.journal",
        )
    assert mount.is_dir()
    assert not any("bundle" in argv for argv in daemon.calls)


# ------------------------------------------- in-image mounts (#2975)


def _in_image_config(tmp_path: Path, **overrides: object) -> wrkslots_cli.Config:
    values: dict[str, object] = {"eden_in_image_mounts": True}
    values.update(overrides)
    return _image_config(tmp_path, **values)


def _host_runner_for(
    daemon: _StubEdenDaemon,
) -> Callable[[Sequence[str]], tuple[int, str, str]]:
    """Fake user-manager runner: unwrap systemd-run, dispatch to the stub."""

    def run(argv: Sequence[str]) -> tuple[int, str, str]:
        assert argv[0] == "systemd-run", argv
        assert "PrivateMounts=no" in argv, argv
        inner = list(argv[argv.index("--") + 1 :])
        return daemon(inner)

    return run


def _stub_image_storage(
    monkeypatch: pytest.MonkeyPatch, config: wrkslots_cli.Config
) -> dict[Path, Path]:
    from wrkslots import worktreesimage

    def create_subvolume(path: Path, _quota: int) -> None:
        path.mkdir(parents=True, exist_ok=True)

    def bind_slot(
        _control: Path, _mount_dir: Path, _slot: str, slot_path: Path
    ) -> None:
        slot_path.mkdir(parents=True, exist_ok=True)

    monkeypatch.setattr(worktreesimage, "create_slot_subvolume", create_subvolume)
    monkeypatch.setattr(worktreesimage, "bind_slot", bind_slot)

    binds: dict[Path, Path] = {}

    def bind_private(source: Path, target: Path) -> None:
        binds[target] = source
        # Simulate the mount for path resolution: the derived path
        # resolves to the bound source while the bind stands.
        target.rmdir()
        target.symlink_to(source, target_is_directory=True)

    def run(
        argv: list[str], *, sudo: bool = False, timeout: float | None = None
    ) -> subprocess.CompletedProcess[str]:
        if argv[:1] == ["umount"]:
            point = Path(argv[1])
            binds.pop(point, None)
            if point.is_symlink():
                point.unlink()
                point.mkdir()
        return subprocess.CompletedProcess(argv, 0, "", "")

    def entries() -> list[slotimage.MountEntry]:
        return [
            slotimage.MountEntry(
                mount_point=target, fstype="btrfs", source="/dev/loop1"
            )
            for target in binds
        ]

    def table(
        fresh: bool = False, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        return entries()

    def host(
        mountinfo: Path = Path("/proc/self/mountinfo"), *, timeout: float | None = None
    ) -> list[slotimage.MountEntry]:
        # The binds live on the host (#3187), so only pid 1's table
        # shows them; a rollback judging by this namespace's view
        # would find nothing and delete behind them.
        return entries() if mountinfo == Path("/proc/1/mountinfo") else []

    monkeypatch.setattr(worktreesimage, "_bind_private", bind_private)
    monkeypatch.setattr(worktreesimage, "_run", run)
    monkeypatch.setattr(slotimage, "box_kind", lambda: None)
    monkeypatch.setattr(slotimage, "mount_table", host)
    monkeypatch.setattr(slotimage, "verification_table", table)
    return binds


def test_in_image_mount_root_derives_under_the_image(tmp_path: Path) -> None:
    from wrkslots import worktreesimage

    config = _in_image_config(tmp_path)
    root = wrkslots_cli._eden_mount_root(config)
    assert root == worktreesimage.image_mount_dir(config.control) / "eden-mounts"
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    assert wrkslots_cli._eden_mount_in_image(config, mount)


def test_in_image_mounts_require_the_image(tmp_path: Path) -> None:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        "eden_in_image_mounts: true\n"
    )
    with pytest.raises(wrkslots_cli.StateError, match="requires worktrees_image"):
        wrkslots_cli._load_config(str(root), "node-a")


def test_mount_root_inside_image_needs_the_opt_in(tmp_path: Path) -> None:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    base = (
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        "worktrees_image:\n"
        "  path: worktrees.img\n"
        "  size_bytes: 2147483648\n"
        f"eden_mount_root: {root}/.slots-image/eden-mounts\n"
    )
    (root / ".wrkslots.yml").write_text(base)
    with pytest.raises(wrkslots_cli.StateError, match="outside the project"):
        wrkslots_cli._load_config(str(root), "node-a")
    (root / ".wrkslots.yml").write_text(base + "eden_in_image_mounts: true\n")
    config = wrkslots_cli._load_config(str(root), "node-a")
    assert config.eden_in_image_mounts
    assert wrkslots_cli._eden_mount_root(config) == (
        root / ".slots-image/eden-mounts"
    )


def test_discovery_ancestors_name_marker_repositories(tmp_path: Path) -> None:
    mount = tmp_path / "img" / "eden-mounts" / "agent" / "s1"
    mount.mkdir(parents=True)
    (mount / ".hg").mkdir()
    (tmp_path / ".hg").mkdir()
    (tmp_path / "img" / ".eden").mkdir()
    ancestors = eden.discovery_ancestors(str(mount))
    assert str(tmp_path) in ancestors
    assert str(tmp_path / "img") in ancestors
    assert str(mount) not in ancestors
    assert ancestors[0] == str(tmp_path / "img")


def test_discovery_proof_requires_both_forms(tmp_path: Path) -> None:
    mount = tmp_path / "mnt"
    mount.mkdir()
    answers: dict[tuple[str, ...], tuple[int, str, str]] = {
        ("sl", "-R", str(mount), "root"): (0, f"{mount}\n", ""),
        ("sl", "--cwd", str(mount), "root"): (0, f"{tmp_path}\n", ""),
    }
    proven, detail = eden.discovery_proof(
        str(mount), lambda argv: answers[tuple(argv)]
    )
    assert not proven
    assert "sl --cwd" in detail and str(tmp_path) in detail
    answers[("sl", "--cwd", str(mount), "root")] = (0, f"{mount}\n", "")
    proven, _detail = eden.discovery_proof(
        str(mount), lambda argv: answers[tuple(argv)]
    )
    assert proven


def _provision_in_image(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, daemon: _StubEdenDaemon
) -> tuple[wrkslots_cli.Config, Path, argparse.Namespace, dict[Path, Path]]:
    config = _in_image_config(tmp_path)
    config.control.mkdir(parents=True, exist_ok=True)
    config.worktrees.mkdir(parents=True, exist_ok=True)
    binds = _stub_image_storage(monkeypatch, config)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
    monkeypatch.setattr(wrkslots_cli, "_eden_manager_runner", _host_runner_for(daemon))
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "targets"))
    slot_path = config.worktrees / "eden-a"
    args = argparse.Namespace(
        slot="eden-a", slot_type="agent", eden=["main=/backing/repo"], eden_rev=[]
    )
    return config, slot_path, args, binds


def test_in_image_create_proves_discovery_and_records_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )

    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )

    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    assert checkout.vcs == "eden"
    assert daemon.cloned_mount == str(mount)
    record = json.loads(
        (slot_path / ".eden-state" / "wrkslots-discovery.json").read_text()
    )
    assert record["mount"] == str(mount)
    assert record["proof"] == ["sl -R root", "sl --cwd root"]
    host_calls = [
        call for call in daemon.calls if call[:1] == ("sl",)
    ]
    assert ("sl", "-R", str(mount), "root") in host_calls
    assert ("sl", "--cwd", str(mount), "root") in host_calls


def test_in_image_escape_refuses_and_rolls_back_clean(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / ".hg").mkdir()
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.discovery_root = str(tmp_path)
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")

    with pytest.raises(wrkslots_cli._EdenProvisionFailure) as failure:
        wrkslots_cli._provision_eden_slot(config, args, slot_path)

    assert "discovery escapes to" in str(failure.value)
    assert str(tmp_path) in str(failure.value)
    assert failure.value.cleaned
    assert not slot_path.exists()
    assert not mount.exists()
    assert daemon.mounts == {} or all(
        not mounts for mounts in daemon.mounts.values()
    )


def test_escape_passes_only_when_the_proof_is_skipped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Mutation red: without G1 the escaping mount would be recorded."""

    (tmp_path / ".hg").mkdir()
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.discovery_root = str(tmp_path)
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )
    monkeypatch.setattr(
        eden, "discovery_proof", lambda _mount, _runner: (True, "skipped")
    )

    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )
    assert checkout.vcs == "eden"


def test_doctor_in_image_mismatch_is_an_error(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )
    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    record = _eden_validate_record(config, "/backing/repo")
    record = dataclasses.replace(
        record,
        slot="eden-a",
        checkouts=(dataclasses.replace(checkout, path=str(mount)),),
    )
    state = wrkslots_cli.ActiveState(
        machine=config.machine, revision=1, slots=(record,)
    )
    assert wrkslots_cli._eden_discovery_doctor_findings(config, [state]) == []

    daemon.discovery_root = str(tmp_path)
    findings = wrkslots_cli._eden_discovery_doctor_findings(config, [state])
    assert len(findings) == 1
    assert findings[0]["kind"] == "eden-discovery-mismatch"
    assert str(findings[0]["detail"]).startswith("ERROR: in-image Eden mount:")


def test_partition_counts_in_image_mount_by_path(tmp_path: Path) -> None:
    image = tmp_path / "ctrl" / ".slots-image"
    mount = image / "eden-mounts" / "agent" / "s1"
    mount.mkdir(parents=True)
    outer, in_image = eden.partition_census(
        [eden.CensusCheckout(str(mount), (str(mount),))], [str(image)]
    )
    assert outer == ()
    assert in_image == (str(mount),)


def test_in_image_redirection_binds_buck_out_to_scratch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "targets"))
    config, slot_path, args, binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )

    checkout, in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )

    assert checkout.vcs == "eden"
    buck_root = wrkslots_cli._slot_buck_out_root(config, "eden-a")
    assert buck_root is not None
    assert binds == {derived: buck_root}
    assert in_slot == ()
    forms = json.loads(
        (slot_path / ".eden-state" / "wrkslots-redirections.json").read_text()
    )["redirections"]
    assert forms["buck-out"]["form"] == "bind"
    assert forms["buck-out"]["target"] == str(buck_root)


def test_in_image_bind_failure_falls_back_to_symlink(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import worktreesimage

    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "targets"))
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )

    def refuse_bind(_source: Path, _target: Path) -> None:
        raise worktreesimage.WorktreesImageError("bind not visible in host")

    monkeypatch.setattr(worktreesimage, "_bind_private", refuse_bind)
    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )

    assert checkout.vcs == "eden"
    buck_root = wrkslots_cli._slot_buck_out_root(config, "eden-a")
    assert derived.is_symlink()
    assert os.path.realpath(derived) == str(buck_root)
    forms = json.loads(
        (slot_path / ".eden-state" / "wrkslots-redirections.json").read_text()
    )["redirections"]
    assert forms["buck-out"]["form"] == "symlink"
    assert "bind not visible" in forms["buck-out"]["fallback_reason"]


def test_rollback_unbinds_redirection_binds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / ".hg").mkdir()
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    daemon.discovery_root = str(tmp_path)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "targets"))
    config, slot_path, args, binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )

    with pytest.raises(wrkslots_cli._EdenProvisionFailure) as failure:
        wrkslots_cli._provision_eden_slot(config, args, slot_path)

    assert failure.value.cleaned
    assert binds == {}
    assert not slot_path.exists()


def test_nfs_protocol_writes_rc_and_verifies_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )
    config = dataclasses.replace(config, eden_mount_protocol="nfs")
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    monkeypatch.setattr(
        slotimage,
        "verification_table",
        lambda: [
            slotimage.MountEntry(
                mount_point=mount, fstype="nfs4", source="127.0.0.1:/eden"
            )
        ],
    )

    checkout, _in_slot, _derived = wrkslots_cli._provision_eden_slot(
        config, args, slot_path
    )

    assert checkout.vcs == "eden"
    rc = (slot_path / ".eden-state" / "edenfs.rc").read_text()
    assert 'default-mount-protocol = "NFS"' in rc


def test_nfs_protocol_refuses_a_fuse_mount(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    derived = tmp_path / "scratch" / "buck-out"
    daemon = _StubEdenDaemon(
        [{"repo_path": "buck-out", "type": "bind", "target": str(derived)}]
    )
    config, slot_path, args, _binds = _provision_in_image(
        tmp_path, monkeypatch, daemon
    )
    config = dataclasses.replace(config, eden_mount_protocol="nfs")
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    monkeypatch.setattr(
        slotimage,
        "verification_table",
        lambda: [
            slotimage.MountEntry(mount_point=mount, fstype="fuse", source="edenfs:")
        ],
    )

    with pytest.raises(wrkslots_cli._EdenProvisionFailure, match="not NFS"):
        wrkslots_cli._provision_eden_slot(config, args, slot_path)
    assert not slot_path.exists()


def _eden_launch_project(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[Path, wrkslots_cli.Config, wrkslots_cli.ActiveRecord, Path, Path, Path, Path]:
    """A real project holding one Eden slot, as create records it (#3195).

    The mount sits outside the slot, the backing outside the project and
    no direct sibling of it, and the configuration hides a home directory
    of its own choosing, so a mask check that read defaults instead of
    the configured settings would miss it. Nothing calls Eden: the mount
    and backing are ordinary directories.
    """

    root, _upstream = _absent_project(tmp_path)
    mounts = tmp_path / "eden-mounts"
    config_path = root / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text()
        + f"eden_mount_root: {mounts}\n"
        + "sandbox:\n  home_hidden:\n    - .ssh\n    - private-thing\n"
    )
    config = wrkslots_cli._load_config(str(root), "node-a")
    mount = wrkslots_cli._eden_mount_path(config, "lane-a", "agent")
    mount.mkdir(parents=True)
    backing = tmp_path / "host-backing" / "eden-backing"
    backing.mkdir(parents=True)
    slot = wrkslots_cli._slot_directory(config, "lane-a", "agent")
    (slot / ".eden-state").mkdir(parents=True)
    (config.worktrees / "other" / ".eden-state").mkdir(parents=True)
    home = tmp_path / "home"
    home.mkdir()
    held = _eden_validate_record(config, str(backing), slot="lane-a")
    record = dataclasses.replace(
        held,
        slot_type="agent",
        checkouts=(dataclasses.replace(held.checkouts[0], path=str(mount)),),
    )
    _write_row(config, record)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    return root, config, record, slot, mount, backing, home


def test_eden_launch_landing_and_guards(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3195: the launch guard runs for real, containment included.

    No slot directory or stored path is monkeypatched away here: the
    record, the mount root, the backing and the configured settings are
    the ones the printed run would read, which is the only way the mask
    cases below can prove anything.
    """

    from wrkslots import imagecmd

    _root, config, record, slot, mount, backing, home = _eden_launch_project(tmp_path, monkeypatch)
    alias = tmp_path / "checkout"
    alias.mkdir()
    git = dataclasses.replace(
        record, checkouts=(dataclasses.replace(record.checkouts[0], vcs="git"),)
    )
    launch = imagecmd._shell_launch

    assert launch(config, record, "cgroup", None) == (slot, mount, mount)
    assert launch(config, record, "userns", str(alias)) == (slot, mount, alias)
    # Root stays printable: the Rust agentctl may coerce it, and each
    # edition refuses what remains root itself.
    assert launch(config, record, "root", None)[2] == mount
    assert launch(config, git, "cgroup", None) == (slot, None, slot)
    # Spellings Path collapses mean the same alias, a leading // included.
    for spelling in (f"/{alias}", f"{tmp_path}//checkout/", f"{tmp_path}/./checkout"):
        assert launch(config, record, "userns", spelling)[2] == alias, spelling
    # A benign symlinked parent stays allowed, and a missing alias below
    # the fresh /tmp works at any depth, as the guides have always said.
    real = tmp_path / "real"
    (real / "checkout").mkdir(parents=True)
    (tmp_path / "link-real").symlink_to(real, target_is_directory=True)
    assert launch(config, record, "userns", str(tmp_path / "link-real" / "checkout"))[2] == (
        tmp_path / "link-real" / "checkout"
    )
    fresh = tmp_path / "fresh" / "deep" / "checkout"
    assert launch(config, record, "userns", str(fresh))[2] == fresh

    def empty(path: Path) -> Path:
        path.mkdir(parents=True, exist_ok=True)
        return path

    masked = (
        empty(backing / "alias"),
        empty(config.control / "slot-state" / "alias"),
        empty(home / "private-thing" / "alias"),
        empty(home / "local" / ".eden" / "alias"),
        empty(config.worktrees / "other" / ".eden-state" / "alias"),
        backing.parent,  # above a mask: the mask would poke a hole in the bind
    )
    in_slot = empty(slot / "alias")
    in_mount = empty(mount / "alias")
    nonempty = empty(tmp_path / "nonempty")
    (nonempty / "file").write_text("x\n")
    final_link = tmp_path / "link-alias"
    final_link.symlink_to(alias, target_is_directory=True)
    for name, destination in (
        ("link-slot", slot), ("link-mount", mount), ("link-backing", backing)
    ):
        (tmp_path / name).symlink_to(destination, target_is_directory=True)
    cases: list[tuple[wrkslots_cli.ActiveRecord, str, str | None, str]] = [
        (record, "cgroup", str(alias), "needs a file-system view"),
        (git, "userns", str(alias), "this slot has none"),
        (dataclasses.replace(record, checkouts=record.checkouts * 2), "cgroup", None, "one checkout"),
        (dataclasses.replace(record, checkouts=(*record.checkouts, *git.checkouts)), "cgroup", None, "one checkout"),
        # The view masks last, so each of these would lose its bind and
        # the lane's chdir would fail inside the pane.
        *[(record, "userns", str(path), "masked path") for path in masked],
        (record, "userns", f"/{backing / 'alias'}", "masked path"),
        (record, "userns", str(in_slot), "overlap the slot"),
        (record, "userns", str(in_mount), "overlap the Eden checkout"),
        # Only the final component used to get a symlink check.
        (record, "userns", str(tmp_path / "link-slot" / "alias"), "overlap the slot"),
        (record, "userns", str(tmp_path / "link-mount" / "alias"), "overlap the Eden checkout"),
        (record, "userns", str(tmp_path / "link-backing" / "alias"), "masked path"),
        (record, "userns", str(nonempty), "not empty"),
        (record, "userns", str(final_link), "not a real directory"),
        (record, "userns", "/wrkslots-alias-missing-3195", "does not exist"),
        (record, "userns", "relative-alias", "absolute path"),
        (record, "userns", f"{tmp_path}/../checkout", "absolute path"),
    ]
    assert not Path("/wrkslots-alias-missing-3195").exists()
    for held, isolation, given, message in cases:
        with pytest.raises(wrkslots_cli.Refusal, match=message):
            launch(config, held, isolation, given)
    if os.getuid() != 0:
        # An unreadable directory fails; it never reads as empty.
        unreadable = empty(tmp_path / "unreadable")
        unreadable.chmod(0)
        try:
            with pytest.raises(wrkslots_cli.Refusal, match="unreadable"):
                launch(config, record, "userns", str(unreadable))
        finally:
            unreadable.chmod(0o755)
    # The isolated Git policy's masks are in the same list, so an alias
    # under one refuses in build_spec even though inherit would take it.
    from wrkslots import sandbox

    view = dataclasses.replace(
        imagecmd.slot_view(config, "lane-a", "agent"),
        checkout_alias=empty(home / ".config" / "git" / "alias"),
    )
    with pytest.raises(sandbox.SandboxError, match="masked path"):
        sandbox.build_spec(
            view, config.sandbox_settings, home, mount, git_config_policy="isolated"
        )
    # The mount itself goes through the stored-path rule, which looks at
    # the filesystem: a symlinked component refuses here, not in the pane.
    shutil.rmtree(mount)
    empty(tmp_path / "real-mount")
    mount.symlink_to(tmp_path / "real-mount", target_is_directory=True)
    with pytest.raises(wrkslots_cli.Refusal, match="crosses a symlink"):
        launch(config, record, "cgroup", None)


def test_eden_alias_symlinked_parent_into_tmp_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A host alias reached through a link into /tmp names a covered directory.

    The fixture itself sits below /tmp, so the link has to stand outside
    it for the spelling to be a host one at all; /dev/shm serves.
    """

    import tempfile

    from wrkslots import imagecmd

    shm = Path("/dev/shm")
    if not shm.is_dir() or not os.access(shm, os.W_OK):
        pytest.skip("no writable /dev/shm outside /tmp here")
    _root, config, record, _slot, _mount, _backing, _home = _eden_launch_project(
        tmp_path, monkeypatch
    )
    (tmp_path / "checkout").mkdir()
    outside = Path(tempfile.mkdtemp(prefix="wrkslots-alias-3195-", dir=shm))
    try:
        (outside / "link").symlink_to(tmp_path, target_is_directory=True)
        with pytest.raises(wrkslots_cli.Refusal, match="resolves into /tmp"):
            imagecmd._shell_launch(config, record, "userns", str(outside / "link" / "checkout"))
        with pytest.raises(wrkslots_cli.Refusal, match="resolves into /tmp"):
            imagecmd._shell_launch(config, record, "userns", str(outside / "link" / "missing"))
    finally:
        shutil.rmtree(outside)


def test_eden_alias_cli_json_run_and_refusals(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#3195 through the CLI: the JSON payload, the run --cwd line, direct run.

    Only the user D-Bus probe is stubbed, since it says whether this host
    has a user manager and nothing about the alias; loading, slot_view
    and the guard all run, so the payload case doesn't skip on a host
    without D-Bus.
    """

    from wrkslots import imagecmd, sandbox

    root, config, _record, slot, mount, backing, _home = _eden_launch_project(tmp_path, monkeypatch)
    monkeypatch.setattr(sandbox, "scope_in_place_available", lambda: True)
    alias = tmp_path / "checkout"
    alias.mkdir()
    (backing / "alias").mkdir()
    (tmp_path / "link-slot").symlink_to(slot, target_is_directory=True)
    (slot / "alias").mkdir()

    def main(*args: str) -> tuple[int, str, str]:
        code = wrkslots_cli.main(["--project-root", str(root), *args])
        out = capsys.readouterr()
        return code, out.out, out.err

    code, out, _err = main(
        "shell-command", "lane-a", "--format", "json",
        "--checkout-alias", str(alias), "--", "/bin/echo", "x",
    )
    assert code == 0
    payload = json.loads(out)
    # argv exactly (#3328): it's the command as words, without the
    # shell's leading exec, so a caller can spawn it directly -- the
    # real interpreter in isolated mode on the package entry point,
    # the project, the run verb with the record's slot type and the
    # alias as both cwd and checkout alias, and the command last
    # behind the one separator. Pinning the whole list means a new
    # or moved word fails here instead of reaching a spawner.
    assert {key: payload[key] for key in payload if key != "command"} == {
        "argv": [
            os.path.realpath(sys.executable),
            "-I",
            str(Path(imagecmd.__file__).resolve().with_name("__main__.py")),
            "--project-root", str(config.root),
            "run", "lane-a", "--slot-type", "agent", "--cwd", str(alias),
            "--checkout-alias", str(alias),
            "--", "/bin/echo", "x",
        ],
        "slot_path": str(slot),
        "slot_type": "agent",
        "isolation": "userns",
        "cwd": str(alias),
        "checkout": {"kind": "eden", "path": str(mount)},
        "checkout_alias": str(alias),
    }
    assert (
        f" run lane-a --slot-type agent --cwd {alias} --checkout-alias {alias} -- /bin/echo x"
        in payload["command"]
    )
    code, out, _err = main("shell-command", "lane-a", "--isolation", "cgroup", "--format", "json")
    assert code == 0
    payload = json.loads(out)
    assert payload["cwd"] == str(mount) and payload["checkout_alias"] is None
    assert f" run lane-a --slot-type agent --cwd {mount} --isolation cgroup -- " in payload["command"]
    # The box shape carries no cwd or slot type; slot_path is where the pane lands.
    code, out, _err = main("shell-command", "--box", "--format", "json", "--", "/bin/echo", "x")
    assert code == 0
    payload = json.loads(out)
    assert "cwd" not in payload and "slot_type" not in payload
    assert payload["slot_path"] == str(root) and payload["box"] == "coordinator"

    for args, message in (
        (("shell-command", "lane-a", "--format", "json", "--checkout-alias", str(backing / "alias")), "masked path"),
        (("run", "lane-a", "--print", "--checkout-alias", str(backing / "alias"), "--", "true"), "masked path"),
        (("run", "lane-a", "--print", "--checkout-alias", str(tmp_path / "link-slot" / "alias"), "--", "true"), "overlap the slot"),
        # No --print: cgroup builds no spec, so this is the entry that
        # used to ignore an alias altogether.
        (("run", "lane-a", "--isolation", "cgroup", "--checkout-alias", str(alias), "--", "true"), "needs a file-system view"),
        (("shell-command", "lane-a", "--slot-type", "validate", "--format", "json"), "is a agent slot, not validate"),
        (("run", "lane-a", "--slot-type", "validate", "--print", "--", "true"), "is a agent slot, not validate"),
    ):
        code, _out, err = main(*args)
        assert code == 3, (args, err)
        assert message in err, (args, err)

# ------------------------------- deferred Eden finish (#3187 slice 3b)


def _install_lock_recording(
    monkeypatch: pytest.MonkeyPatch, daemon: _StubEdenRemoval
) -> _LockRecordingRunner:
    runner = _LockRecordingRunner(daemon)
    monkeypatch.setattr(wrkslots_cli, "_eden_runner", runner)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", runner.run_bytes)
    return runner


def _stub_batch_censuses(monkeypatch: pytest.MonkeyPatch) -> list[tuple[Path, ...]]:
    """Empty censuses, with every same-UID target recorded (#3187)."""

    seen: list[tuple[Path, ...]] = []

    def shared(paths: Sequence[Path], **_options: object) -> object:
        return wrkslots_cli._ProcessPathCensus((), (), owner_cgroup_complete=True)

    def fresh(paths: Sequence[Path], **_options: object) -> object:
        seen.append(tuple(paths))
        return wrkslots_cli._ProcessPathCensus((), ())

    monkeypatch.setattr(wrkslots_cli, "_capture_process_path_census", shared)
    monkeypatch.setattr(wrkslots_cli, "_capture_lsof_process_path_census", shared)
    monkeypatch.setattr(wrkslots_cli, "_capture_same_uid_process_path_census", fresh)
    monkeypatch.setattr(
        wrkslots_cli,
        "_scoped_validation_run_cgroup_state",
        lambda _record: ("empty", None, "stubbed empty owner cgroup"),
    )
    return seen


class _MultiMountStub(_StubEdenRemoval):
    """Clean stub daemons for several mounts, chosen by argv (#3187)."""

    def __init__(self, mounts: Sequence[Path]) -> None:
        super().__init__(mounts[0])
        self.daemons = {str(mount): _StubEdenRemoval(mount) for mount in mounts}
        self.by_config = {
            str(mount.parent / ".eden-state"): str(mount) for mount in mounts
        }

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        self.calls.append(tuple(argv))
        if argv[0] == "systemctl":
            return (0, "", "")
        mount = next(
            (item for item in self.daemons if item in argv),
            self.by_config.get(argv[2]) if len(argv) > 2 else None,
        )
        assert mount is not None, argv
        return self.daemons[mount](argv)


def test_no_sapling_or_eden_call_runs_under_the_mutation_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b: no runner call reaches Sapling or Eden locked.

    Clean, salvaged and plain validate removals each record every
    argv the two Eden runners carry beside the lock state, the bytes
    runner included, and the salvaged case carries a tracked parent
    so that runner really runs.  The name promises only what those
    wrappers can see.  Git, lsof, the peer unmount and a direct
    ``subprocess`` call are all invisible here, and the locked phase
    really does still run some of them, so this test doesn't prove
    it judges the registry alone.  What it keeps true is narrower
    and worth keeping: a Sapling or Eden judgement that creeps back
    under the locks through the budgeted runners shows up by argv.
    """

    # Clean agent, with no handoff finish recorded.
    root = _eden_project(tmp_path / "clean")
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path / "clean")
    record = dataclasses.replace(record, handoff=None)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, record),
        action="slot-created", slot="eden-a", evidence={},
    )
    runner = _install_lock_recording(monkeypatch, _StubEdenRemoval(mount))
    assert _remove_eden_a(root) == 0
    assert runner.calls and runner.locked() == [], runner.locked()
    assert runner.enumerations() == [False, False]
    assert wrkslots_cli._load_active(config).slots == ()

    # Salvaged agent: a modified tracked file, so enumeration and
    # the archive read parent bytes through the bytes runner.
    root = _eden_project(tmp_path / "salvaged")
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path / "salvaged")
    (mount / "a.txt").write_text("working\n")
    daemon = _StubEdenSalvage(
        mount, status="M a.txt\n", parents={"a.txt": (b"parent a\n", " ")}
    )
    runner = _install_lock_recording(monkeypatch, daemon)
    assert _remove_eden_a(root) == 0
    assert runner.locked() == [], runner.locked()
    assert runner.enumerations() == [False, False]
    assert any("cat" in argv for argv, _locked in runner.calls), runner.calls
    assert wrkslots_cli._load_active(config).slots == ()
    assert len(list(config.control.rglob("wrkslots-salvage/**/receipt.json"))) == 1

    # Plain validate, which had no plan and no finish clean check.
    root, _upstream = _absent_project(tmp_path / "validate")
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo")
    record = dataclasses.replace(
        record,
        owner=dataclasses.replace(
            wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
        ),
    )
    _write_row(config, record)
    slot_path = wrkslots_cli._slot_directory(config, "edenstuck", "validate")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir()
    runner = _install_lock_recording(monkeypatch, _StubEdenRemoval(mount))
    assert wrkslots_cli.main([
        "--project-root", str(root), "remove", "edenstuck",
        "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
    ]) == 0
    assert runner.calls and runner.locked() == [], runner.locked()
    # The clean check ran before the locks and again in the finish.
    assert len([argv for argv, _l in runner.calls if argv[0] == "sl"]) >= 2
    assert wrkslots_cli._load_active(config).slots == ()


def test_change_after_the_journal_refuses_and_keeps_the_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b: the window deferral widens, judged in full.

    The checkout dirties after the journal is durable and before
    the unlocked deletion.  Nothing destructive has followed, so
    the refusal clears the prepared journal under re-taken locks
    -- the rule the inline finish always applied, and the one that
    keeps a batch driver from stopping on it -- and a rerun
    salvages the new state and removes the slot.
    """

    class _Dirty(_StubEdenRemoval):
        dirty = False

        def __init__(self, mount: Path) -> None:
            super().__init__(mount)
            store = mount / ".hg" / "store"
            store.mkdir(parents=True, exist_ok=True)
            (store / "00changelog.i").write_bytes(b"source store\n")

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            if argv[0] == "sl" and ("clone" in argv or "init" in argv):
                self.calls.append(tuple(argv))
                store = Path(argv[-1]) / ".hg" / "store"
                store.mkdir(parents=True, exist_ok=True)
                (store / "00changelog.i").write_bytes(b"scratch store\n")
                return (0, "", "")
            if argv[0] == "sl" and "status" in argv and self.dirty:
                self.calls.append(tuple(argv))
                text = "? notes.txt\n"
                return (0, text.replace("\n", "\x00") if "--print0" in argv else text, "")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    daemon = _Dirty(mount)
    runner = _install_lock_recording(monkeypatch, daemon)
    real_delete = wrkslots_cli._delete_prepared_deferred_finish
    journals_at_delete: list[int] = []

    def dirty_then_delete(*args: object, **kwargs: object) -> object:
        journals_at_delete.append(len(wrkslots_cli._outstanding_journals(config)))
        if not daemon.dirty:
            daemon.dirty = True
            (mount / "notes.txt").write_text("after the journal\n")
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_delete_prepared_deferred_finish", dirty_then_delete
    )
    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="Eden salvage needed"):
        args.handler(args)
    assert journals_at_delete == [1]
    assert runner.locked() == []
    assert mount.is_dir() and (mount / "notes.txt").exists()
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["eden-a"]
    assert wrkslots_cli._outstanding_journals(config) == []
    assert not any(call[3:4] == ("remove",) for call, _l in runner.calls)

    assert _remove_eden_a(root) == 0
    assert wrkslots_cli._load_active(config).slots == ()
    receipts = list(config.control.rglob("wrkslots-salvage/**/receipt.json"))
    assert len(receipts) == 1
    assert (receipts[0].parent / "files" / "notes.txt").read_text() == (
        "after the journal\n"
    )


def test_a_failed_draft_capture_still_refuses_a_clean_removal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b: enumeration alone refuses fewer things.

    A recorded ``last_error`` doesn't stop salvage's census, so
    the plan is clean and the fresh enumeration is clean too.  The
    handoff tail's scoped accounting is what refuses it, and this
    proves the unlocked finish really runs that tail instead of
    dropping it with the locked phase.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    ledger = wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0])
    wrkslots_cli._write_eden_draft_ledger(
        ledger,
        eden.DraftLedger(
            slot="eden-a", checkout="main", generation=1, nodes=(),
            captured_at="2026-11-15T00:00:00Z",
            last_error="Sapling accounting failed: boom",
        ),
    )
    runner = _install_lock_recording(monkeypatch, _StubEdenRemoval(mount))
    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="failed draft capture"):
        args.handler(args)
    assert runner.locked() == []
    assert mount.is_dir()
    assert wrkslots_cli._outstanding_journals(config) == []
    assert not any(call[3:4] == ("remove",) for call, _l in runner.calls)


def test_validate_head_moved_after_the_journal_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b: validate's clean check pins the journaled head.

    The finish made no clean check for validate at all before this
    slice, and a check that accepted any clean revision would
    archive a head nobody journaled, since completion compares
    this slot's record exactly. The daemon here takes the shape a
    real one takes when the checkout commits (#3372): the working
    copy moves while ``checked_out_revision`` stays at the base it
    checked out, so a pin reading that field would call this
    checkout unmoved.
    """

    class _Moved(_StubEdenRemoval):
        working_copy_parent = REV

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            if argv[0] == "eden" and "info" in argv:
                self.calls.append(tuple(argv))
                return (0, json.dumps({
                    "mount": self.mount, "state_dir": "/state",
                    "backing_repo": "/backing/repo",
                    "checked_out_revision": REV,
                    "working_copy_parent": self.working_copy_parent,
                }), "")
            return super().__call__(argv)

    root, config, _record, _slot_path, mount = _external_eden_validate_row(tmp_path)
    mount.mkdir(parents=True)
    daemon = _Moved(mount)
    runner = _install_lock_recording(monkeypatch, daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    real_delete = wrkslots_cli._delete_prepared_deferred_finish

    def move_then_delete(*args: object, **kwargs: object) -> object:
        daemon.working_copy_parent = "b" * 40
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_delete_prepared_deferred_finish", move_then_delete
    )
    args = _cli_args(
        root, "remove", "edenstuck", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="journaled revision"):
        args.handler(args)
    assert runner.locked() == []
    assert mount.is_dir()
    assert wrkslots_cli._outstanding_journals(config) == []

    monkeypatch.setattr(wrkslots_cli, "_delete_prepared_deferred_finish", real_delete)
    assert wrkslots_cli.main([
        "--project-root", str(root), "remove", "edenstuck",
        "--coordinator-pid", str(os.getpid()), "--expected-generation", "1",
    ]) == 0
    assert wrkslots_cli._load_active(config).slots == ()


def test_a_not_mounted_plan_never_deletes_a_remounted_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b, from the cold review: current state still decides.

    The plan's not-mounted reading is a reading from before the
    locks, and a checkout mounted and dirtied after it used to
    depend entirely on the locked reclaim re-proof noticing.
    Deferral keeps something stronger than a re-probe: a fresh
    not-mounted agent refuses by name in the locked phase, before
    any journal, so the unlocked proof never runs and nothing can
    delete work the plan never enumerated.  A rerun judges the
    mounted checkout from the start.
    """

    class _Remounted(_StubEdenRemoval):
        mounted = False

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            rest = list(
                argv[3:] if len(argv) > 2 and argv[1] == "--config-dir"
                else argv[1:]
            )
            if not self.mounted and rest[:1] == ["list"]:
                self.calls.append(tuple(argv))
                return (0, f"{self.mount} (not mounted)\n", "")
            if not self.mounted and rest[:1] == ["info"]:
                self.calls.append(tuple(argv))
                return (1, "", "daemon down")
            if self.mounted and argv[0] == "sl" and "status" in argv:
                self.calls.append(tuple(argv))
                return (0, "? notes.txt\n", "")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    _record, mount = _eden_agent_row(config, tmp_path)
    daemon = _Remounted(mount)
    runner = _install_lock_recording(monkeypatch, daemon)
    real_begin = wrkslots_cli._begin_finish

    def remount_then_begin(*args: object, **kwargs: object) -> object:
        # Mounted and dirtied after the pre-lock pass, inside the
        # locked window the old reclaim re-proof used to cover.
        daemon.mounted = True
        (mount / "notes.txt").write_text("remounted work\n")
        return real_begin(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", remount_then_begin)
    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="is not mounted"):
        args.handler(args)
    assert runner.locked() == []
    assert mount.is_dir() and (mount / "notes.txt").exists()
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["eden-a"]
    assert wrkslots_cli._outstanding_journals(config) == []
    assert not any(call[3:4] == ("remove",) for call, _l in runner.calls)


def _second_eden_agent(
    config: wrkslots_cli.Config, first: wrkslots_cli.ActiveRecord
) -> Path:
    slot_path = wrkslots_cli._slot_directory(config, "eden-b", "agent")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir()
    record = dataclasses.replace(
        first, slot="eden-b", agent="agent-eden-b",
        checkouts=(dataclasses.replace(
            first.checkouts[0],
            path=mount.relative_to(config.root).as_posix(),
        ),),
    )
    _write_row(config, record)
    wrkslots_cli._write_eden_draft_ledger(
        wrkslots_cli._eden_draft_ledger_path(config, record.checkouts[0]),
        eden.DraftLedger(
            slot="eden-b", checkout="main", generation=1, nodes=(),
            captured_at="2026-11-15T00:00:00Z", last_error=None,
        ),
    )
    return mount


def test_grouped_eden_members_run_their_tail_without_the_scan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b: no scan walks an Eden mount, no seal chmods it.

    Two Eden members would be a group of two for Git.  The scan and
    the seal are trapped outright here, so a member joining them in
    any form fails, while each journal still carries ``x.group``
    for recovery's sibling classification.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    first, mount_a = _eden_agent_row(config, tmp_path)
    mount_b = _second_eden_agent(config, first)
    runner = _install_lock_recording(
        monkeypatch, _MultiMountStub([mount_a, mount_b])
    )

    def trapped(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("an Eden member joined the group scan or seal")

    monkeypatch.setattr(wrkslots_cli._AgentRemoveBatchContext, "scan_group", trapped)
    monkeypatch.setattr(wrkslots_cli._AgentRemoveBatchContext, "seal_group", trapped)
    groups: list[object] = []
    real_delete = wrkslots_cli._delete_prepared_deferred_finish

    def recording_delete(*args: object, **kwargs: object) -> object:
        prepared = cast("wrkslots_cli._PreparedDeferredFinish", args[1])
        extension = prepared.journal.get("x")
        groups.append(
            extension.get("group") if isinstance(extension, dict) else None
        )
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_delete_prepared_deferred_finish", recording_delete
    )
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-agent-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot=eden-a=1", "--slot=eden-b=1", "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert code == 0, payload
    assert [row["slot"] for row in payload["removed"]] == ["eden-a", "eden-b"]
    assert payload["refused"] == []
    assert len(groups) == 2 and all(group is not None for group in groups)
    assert runner.locked() == [], runner.locked()
    assert wrkslots_cli._load_active(config).slots == ()


def test_validate_batch_defers_serial_and_grouped_eden_items(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b: private cleanup censuses the canonical slot.

    The grouped case is the one that used to delete an Eden slot
    inline and then report it retained as not fenced or removed.
    Census targets are recorded, so this also proves no census was
    pointed at a fence nobody stood; the same-UID census reads
    ``/proc`` and stats its target, and it never walks the mount.
    """

    for label, slots in (("serial", ["eden-a"]), ("grouped", ["eden-a", "eden-b"])):
        root = _eden_project(tmp_path / label)
        config = wrkslots_cli._load_config(str(root), "node-a")
        mounts: list[Path] = []
        slot_paths: list[Path] = []
        for slot in slots:
            record = _eden_validate_record(config, "/backing/repo", slot=slot)
            record = dataclasses.replace(
                record,
                owner=dataclasses.replace(
                    wrkslots_cli._read_process_identity(os.getpid()),
                    pid=2_147_483_647,
                ),
            )
            _write_row(config, record)
            slot_path = wrkslots_cli._slot_directory(config, slot, "validate")
            mount = slot_path / "checkout"
            (slot_path / ".eden-state").mkdir(parents=True)
            mount.mkdir()
            mounts.append(mount)
            slot_paths.append(slot_path)
        runner = _install_lock_recording(monkeypatch, _MultiMountStub(mounts))
        censused = _stub_batch_censuses(monkeypatch)
        monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
        code = wrkslots_cli.main([
            "--project-root", str(root), "remove-validate-batch",
            "--coordinator-pid", str(os.getpid()),
            *[f"--slot={slot}=1" for slot in slots], "--format", "json",
        ])
        payload = json.loads(capsys.readouterr().out)
        assert code == 0, payload
        assert [row["slot"] for row in payload["removed"]] == slots, payload
        assert payload["retained"] == [], payload
        assert runner.calls and runner.locked() == [], (label, runner.locked())
        assert censused, label
        assert all(
            path in slot_paths for paths in censused for path in paths
        ), censused
        assert wrkslots_cli._load_active(config).slots == ()
        assert not any(path.exists() for path in slot_paths)


def test_private_eden_refusal_clears_its_journal_and_restores_the_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b: a batch item's refusal doesn't poison the batch."""

    class _Dirty(_StubEdenRemoval):
        dirty = False

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            if argv[0] == "sl" and "status" in argv and self.dirty:
                self.calls.append(tuple(argv))
                return (0, "? notes.txt\n", "")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = _eden_validate_record(config, "/backing/repo", slot="eden-a")
    record = dataclasses.replace(
        record,
        owner=dataclasses.replace(
            wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
        ),
    )
    _write_row(config, record)
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "validate")
    mount = slot_path / "checkout"
    (slot_path / ".eden-state").mkdir(parents=True)
    mount.mkdir()
    slot_path.chmod(0o755)
    original_mode = slot_path.stat().st_mode & 0o7777
    daemon = _Dirty(mount)
    _install_lock_recording(monkeypatch, daemon)
    _stub_batch_censuses(monkeypatch)
    real_delete = wrkslots_cli._delete_prepared_private_finish

    def dirty_then_delete(*args: object, **kwargs: object) -> object:
        daemon.dirty = True
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_delete_prepared_private_finish", dirty_then_delete
    )
    # The mode at the journal clear itself, since seal retirement
    # later would restore it even if the helper hadn't.
    modes_at_clear: list[tuple[int, int, bool]] = []
    real_clear = wrkslots_cli._clear_prepared_eden_journal_locked

    def recording_clear(*args: object, **kwargs: object) -> object:
        before = slot_path.stat().st_mode & 0o7777
        cleared = real_clear(*args, **kwargs)  # type: ignore[arg-type]
        modes_at_clear.append(
            (before, slot_path.stat().st_mode & 0o7777, bool(cleared))
        )
        return cleared

    monkeypatch.setattr(
        wrkslots_cli, "_clear_prepared_eden_journal_locked", recording_clear
    )
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()), "--slot=eden-a=1",
        "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert payload["removed"] == [] and len(payload["retained"]) == 1, payload
    assert "uncommitted Sapling changes" in payload["retained"][0]["reason"]
    assert code != 0 or payload["retained"]
    assert mount.is_dir()
    assert wrkslots_cli._outstanding_journals(config) == []
    assert wrkslots_cli._validate_batch_seal_journals(config) == []
    assert slot_path.stat().st_mode & 0o7777 == original_mode
    assert modes_at_clear == [(0o700, original_mode, True)], modes_at_clear


def test_failure_after_eden_remove_recovers_from_the_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b with #3076: ``removing`` still owns the slot.

    The deferred deletion takes the checkout and then refuses for
    its still-active daemon unit.  That journal isn't the prepared
    one a pre-destructive refusal clears, so it stays, the refusal
    names recovery rather than a rerun, and recovery — inline and
    bounded by the locked pool — finishes the removal.
    """

    class _ActiveUnit(_StubEdenRemoval):
        active = True

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            if "is-active" in argv and self.active:
                self.calls.append(tuple(argv))
                return (0, "active\n", "")
            return super().__call__(argv)

    root, config, _record, slot_path, mount = _external_eden_validate_row(tmp_path)
    mount.mkdir(parents=True)
    daemon = _ActiveUnit(mount)
    runner = _install_lock_recording(monkeypatch, daemon)
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)
    args = _cli_args(
        root, "remove", "edenstuck", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="wrkslots recover"):
        args.handler(args)
    assert runner.locked() == []
    assert not mount.exists() and slot_path.is_dir()
    journals = wrkslots_cli._outstanding_journals(config)
    assert len(journals) == 1
    _path, journal = wrkslots_cli._load_journal(config, selected_path=journals[0])
    assert journal["removing"] == ["main"] and journal["removed"] == []

    daemon.active = False
    assert wrkslots_cli.main([
        "--project-root", str(root), "recover",
        "--coordinator-pid", str(os.getpid()),
    ]) == 0
    assert wrkslots_cli._load_active(config).slots == ()
    assert not slot_path.exists()
    assert wrkslots_cli._outstanding_journals(config) == []


def test_deletion_flock_refuses_recover_while_other_slots_progress(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """#3187 slice 3b: busy for this slot, free for every other.

    The removal pauses inside its unlocked deletion, on an event
    rather than a clock.  A heartbeat for another slot completes, which
    it couldn't do behind the registry locks, and a child
    ``recover`` -- a real process, since the flock is reentrant
    within one and recovery won't ask about its own remover --
    refuses busy instead of finishing the same slot beside a live
    remover.  The child installs the stub daemon itself, so no
    real daemon is reached.
    """

    import threading

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    first, mount = _eden_agent_row(config, tmp_path)
    mount_b = _second_eden_agent(config, first)
    state = wrkslots_cli._load_active(config)
    neighbor = wrkslots_cli._find_record(state, "eden-b")
    neighbor = dataclasses.replace(
        neighbor, owner=wrkslots_cli._read_process_identity(os.getpid())
    )
    wrkslots_cli._write_active_state(
        config, wrkslots_cli._replace_record(state, neighbor),
        action="slot-created", slot="eden-b", evidence={},
    )
    runner = _install_lock_recording(
        monkeypatch, _MultiMountStub([mount, mount_b])
    )
    entered = threading.Event()
    release = threading.Event()
    real_delete = wrkslots_cli._finish_remove_paths

    def blocking_delete(*args: object, **kwargs: object) -> object:
        entered.set()
        assert release.wait(timeout=300)  # hang guard only
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", blocking_delete)
    results: list[int] = []
    remover = threading.Thread(target=lambda: results.append(_remove_eden_a(root)))
    remover.start()
    try:
        assert entered.wait(timeout=120), "remove never reached its deletion"
        assert wrkslots_cli.main([
            "--project-root", str(root), "heartbeat", "eden-b",
            "--agent", "agent-eden-b", "--owner-pid", str(os.getpid()),
            "--expected-generation", "1",
        ]) == 0
        assert wrkslots_cli._find_record(
            wrkslots_cli._load_active(config), "eden-b"
        ).heartbeat_at != neighbor.heartbeat_at
        assert remover.is_alive()
        py_root = Path(wrkslots_cli.__file__).resolve().parents[1]
        script = (
            "import sys; from pathlib import Path; "
            f"sys.path.insert(0, {str(py_root)!r}); "
            "from wrkslots import cli; "
            "from wrkslots.tests.test_eden import _StubEdenRemoval; "
            "from wrkslots.tests.idle_validation_host import ("
            "no_eden_mounts, no_retained_cgroup_members, no_validation_runs, "
            "whole_host_process_view); "
            f"cli._eden_runner = _StubEdenRemoval(Path({str(mount)!r})); "
            "cli._unmount_eden_peer_group = lambda *a: None; "
            "cli._validation_run_host_evidence = no_validation_runs; "
            "cli._retained_unit_cgroup_members = no_retained_cgroup_members; "
            "cli._assert_host_process_view = whole_host_process_view; "
            "cli._eden_host_mount_table = no_eden_mounts; "
            "raise SystemExit(cli.main(sys.argv[1:]))"
        )
        child = subprocess.run(
            [
                sys.executable, "-c", script,
                "--project-root", str(root), "recover",
                "--coordinator-pid", str(os.getpid()),
            ],
            text=True, capture_output=True, check=False, timeout=180,
        )
        assert child.returncode == 75, (child.stdout, child.stderr)
        assert remover.is_alive()
        assert mount.is_dir()
    finally:
        release.set()
        remover.join(timeout=180)
    assert results == [0]
    assert runner.locked() == []
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["eden-b"]


def _validate_batch_project(
    tmp_path: Path, slots: Sequence[str]
) -> tuple[Path, wrkslots_cli.Config, list[Path], list[Path]]:
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    mounts: list[Path] = []
    slot_paths: list[Path] = []
    for slot in slots:
        record = _eden_validate_record(config, "/backing/repo", slot=slot)
        record = dataclasses.replace(
            record,
            owner=dataclasses.replace(
                wrkslots_cli._read_process_identity(os.getpid()), pid=2_147_483_647
            ),
        )
        _write_row(config, record)
        slot_path = wrkslots_cli._slot_directory(config, slot, "validate")
        mount = slot_path / "checkout"
        (slot_path / ".eden-state").mkdir(parents=True)
        mount.mkdir()
        mounts.append(mount)
        slot_paths.append(slot_path)
    return root, config, mounts, slot_paths


def _budget_checked_censuses(
    monkeypatch: pytest.MonkeyPatch,
    *,
    fresh_hook: Callable[[tuple[Path, ...]], None] | None = None,
) -> None:
    """Empty censuses that still judge the shared deadline (#3187).

    A census stub that never reads the budget would make every
    budget test below vacuous, so each one calls
    ``remaining_seconds`` the way the real census does.
    """

    def shared(paths: Sequence[Path], **options: object) -> object:
        budget = options.get("budget")
        if isinstance(budget, wrkslots_cli._ReadOnlyCommandBudget):
            budget.remaining_seconds()
        return wrkslots_cli._ProcessPathCensus((), (), owner_cgroup_complete=True)

    def fresh(paths: Sequence[Path], **options: object) -> object:
        if fresh_hook is not None:
            fresh_hook(tuple(paths))
        budget = options.get("budget")
        assert isinstance(budget, wrkslots_cli._ReadOnlyCommandBudget)
        budget.remaining_seconds()
        return wrkslots_cli._ProcessPathCensus((), ())

    monkeypatch.setattr(wrkslots_cli, "_capture_process_path_census", shared)
    monkeypatch.setattr(wrkslots_cli, "_capture_lsof_process_path_census", shared)
    monkeypatch.setattr(wrkslots_cli, "_capture_same_uid_process_path_census", fresh)
    monkeypatch.setattr(
        wrkslots_cli,
        "_scoped_validation_run_cgroup_state",
        lambda _record: ("empty", None, "stubbed empty owner cgroup"),
    )
    monkeypatch.setattr(wrkslots_cli, "_unmount_eden_peer_group", lambda *_a: None)


def _offset_monotonic(monkeypatch: pytest.MonkeyPatch) -> list[float]:
    """A wall clock this test can jump, with no real wait (#3187).

    Only the offset is invented: every deadline, pause and refusal
    still reads the production clock, so a jump inside a deletion
    is exactly what a slow daemon does to a wall deadline.
    """

    offset = [0.0]
    real = time.monotonic
    monkeypatch.setattr(time, "monotonic", lambda: real() + offset[0])
    return offset


def test_census_budget_does_not_pay_for_eden_time(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b review: a slow daemon isn't a slow census.

    The grouped case is the review probe.  Two slots share a
    180-second census deadline, the first deletion takes 1,000
    seconds of wall time on the injected clock, and the second
    item's fresh census used to refuse and strand it behind its
    journal and the batch seal.  The serial case is the same bug
    in milder form, where a slow pre-lock ``sl status`` starved
    the fresh census that followed it.  Nothing waits here; the
    clock jumps where a real daemon would spend the time.
    """

    offset = _offset_monotonic(monkeypatch)
    root, config, mounts, slot_paths = _validate_batch_project(
        tmp_path / "grouped", ["eden-a", "eden-b"]
    )
    runner = _install_lock_recording(monkeypatch, _MultiMountStub(mounts))
    _budget_checked_censuses(monkeypatch)
    real_finish = wrkslots_cli._finish_remove_paths
    deletions: list[int] = []

    def slow_first_deletion(*args: object, **kwargs: object) -> object:
        result = real_finish(*args, **kwargs)  # type: ignore[arg-type]
        deletions.append(1)
        if len(deletions) == 1:
            offset[0] += 1000.0
        return result

    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", slow_first_deletion)
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot=eden-a=1", "--slot=eden-b=1", "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert code == 0, payload
    assert [row["slot"] for row in payload["removed"]] == ["eden-a", "eden-b"]
    assert payload["retained"] == [], payload
    assert len(deletions) == 2
    assert wrkslots_cli._outstanding_journals(config) == []
    assert wrkslots_cli._validate_batch_seal_journals(config) == []
    assert not any(path.exists() for path in slot_paths)
    assert runner.locked() == []

    # Serial: the pre-lock clean check spends the time instead.
    monkeypatch.setattr(wrkslots_cli, "_finish_remove_paths", real_finish)
    offset[0] = 0.0
    root, config, mounts, slot_paths = _validate_batch_project(
        tmp_path / "serial", ["eden-a"]
    )
    runner = _install_lock_recording(monkeypatch, _MultiMountStub(mounts))
    _budget_checked_censuses(monkeypatch)
    real_plan = wrkslots_cli._eden_salvage_before_locks

    def slow_plan(*args: object, **kwargs: object) -> object:
        result = real_plan(*args, **kwargs)  # type: ignore[arg-type]
        offset[0] += 1000.0
        return result

    monkeypatch.setattr(wrkslots_cli, "_eden_salvage_before_locks", slow_plan)
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot=eden-a=1", "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert code == 0, payload
    assert [row["slot"] for row in payload["removed"]] == ["eden-a"], payload
    assert payload["retained"] == [], payload
    assert wrkslots_cli._outstanding_journals(config) == []
    assert wrkslots_cli._validate_batch_seal_journals(config) == []
    assert runner.locked() == []


def test_grouped_census_refusal_rolls_its_item_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b review: the belt behind the paused deadline.

    Here the fresh census itself spends the allowance, which no
    pause should excuse.  The driver used to continue past that
    refusal alone, so the slot stayed behind a prepared journal
    and the batch seal while the refusal told the operator to
    rerun with a larger ``--census-seconds``.  It rolls the item
    back now, and the rerun below is what proves the advice.
    """

    offset = _offset_monotonic(monkeypatch)
    root, config, mounts, slot_paths = _validate_batch_project(
        tmp_path, ["eden-a", "eden-b"]
    )
    _install_lock_recording(monkeypatch, _MultiMountStub(mounts))
    slow = [True]

    def spend_the_allowance(paths: tuple[Path, ...]) -> None:
        # The grouped census covers both slots; the fresh one after
        # it is the census that really is too slow.
        if slow[0] and len(paths) == 1:
            offset[0] += 1000.0

    _budget_checked_censuses(monkeypatch, fresh_hook=spend_the_allowance)
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot=eden-a=1", "--slot=eden-b=1", "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert code != 0, payload
    assert [row["slot"] for row in payload["removed"]] == ["eden-a"], payload
    assert [row["slot"] for row in payload["retained"]] == ["eden-b"], payload
    assert "--census-seconds" in payload["retained"][0]["reason"]
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["eden-b"]
    assert slot_paths[1].is_dir() and mounts[1].is_dir()
    assert wrkslots_cli._outstanding_journals(config) == []
    assert wrkslots_cli._validate_batch_seal_journals(config) == []

    slow[0] = False
    offset[0] = 0.0
    code = wrkslots_cli.main([
        "--project-root", str(root), "remove-validate-batch",
        "--coordinator-pid", str(os.getpid()),
        "--slot=eden-b=1", "--format", "json",
    ])
    payload = json.loads(capsys.readouterr().out)
    assert code == 0, payload
    assert [row["slot"] for row in payload["removed"]] == ["eden-b"], payload
    assert wrkslots_cli._load_active(config).slots == ()


def test_holder_entering_after_the_caller_check_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#3187 slice 3b review: the tail's use check, restored.

    A real process enters the clean slot inside ``_begin_finish``,
    after the caller's locked check has already passed, and the
    removal used to delete the slot under it.  ``--no-lock-budget``
    is the route that lost a fresh scan rather than only directory
    identity.  The holder sits in the in-slot checkout, so this
    also shows the bounded /proc census sees a legacy mount's user
    without walking that mount, and no lsof starts in the tail.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    slot_path = wrkslots_cli._record_slot_directory(config, record)
    runner = _install_lock_recording(monkeypatch, _StubEdenRemoval(mount))
    real_begin = wrkslots_cli._begin_finish
    holders: list[subprocess.Popen[bytes]] = []
    lsof_after_journal: list[Path] = []
    real_lsof = wrkslots_cli._lsof_slot_use

    def begin_with_holder(*args: object, **kwargs: object) -> object:
        if not holders:
            holders.append(
                subprocess.Popen(
                    [sys.executable, "-c", "import time; time.sleep(120)"],
                    cwd=mount,
                )
            )
            assert os.readlink(f"/proc/{holders[0].pid}/cwd") == str(mount)
        return real_begin(*args, **kwargs)  # type: ignore[arg-type]

    def recording_lsof(*args: object, **kwargs: object) -> object:
        if holders and wrkslots_cli._outstanding_journals(config):
            lsof_after_journal.append(cast("Path", args[1]))
        return real_lsof(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_begin_finish", begin_with_holder)
    monkeypatch.setattr(wrkslots_cli, "_lsof_slot_use", recording_lsof)
    try:
        code = _remove_eden_a(root, "--no-lock-budget")
        captured = capsys.readouterr()
        assert code != 0, (captured.out, captured.err)
        assert f"live process {holders[0].pid} uses slot" in (
            captured.out + captured.err
        )
        assert [row.slot for row in wrkslots_cli._load_active(config).slots] == [
            "eden-a"
        ]
        assert mount.is_dir() and slot_path.is_dir()
        assert wrkslots_cli._outstanding_journals(config) == []
        assert not any("remove" in argv for argv, _locked in runner.calls)
        assert lsof_after_journal == []
        assert holders[0].poll() is None
    finally:
        for holder in holders:
            holder.kill()
            holder.wait()

    # The refusal kept no journal, so the rerun it invites works.
    assert _remove_eden_a(root, "--no-lock-budget") == 0
    assert wrkslots_cli._load_active(config).slots == ()
    assert not slot_path.exists()


def test_unused_validate_plans_pay_no_clean_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187 slice 3b review: no Sapling time for a discarded plan.

    A proof manifest, a unit-proof teardown and a row mixing Git
    with Eden all keep the inline finish, so their pre-lock clean
    check bought nothing.  The runners are trapped, which is what
    makes "no check" more than a reading of the branch.
    """

    _root, config, _mounts, _slots = _validate_batch_project(tmp_path, ["eden-a"])
    record = wrkslots_cli._load_active(config).slots[0]

    def trapped(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("an unused validate plan ran an Eden call")

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", trapped)
    monkeypatch.setattr(wrkslots_cli, "_eden_bytes_runner", trapped)
    coordinator = wrkslots_cli._read_process_identity(os.getpid())
    mixed = dataclasses.replace(
        record,
        checkouts=(
            *record.checkouts,
            dataclasses.replace(record.checkouts[0], name="other", vcs="git"),
        ),
    )
    for subject, may_defer in ((record, False), (mixed, True)):
        assert wrkslots_cli._eden_salvage_before_locks(
            config,
            subject,
            argparse.Namespace(),
            coordinator=coordinator,
            handoff_writer=None,
            salvage_archive_root=None,
            agent_batch=None,
            validate_plan_may_defer=may_defer,
        ) is None


# --- the cap and proved-dead rows (#3382 eden-dead-rows) ----------------


def _cap_runner(lists: dict[str, str]) -> eden.Runner:
    def run(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        _fail_on_default_instance(argv)
        if argv[3:4] == ["socket"]:
            return (0, f"{argv[2]}/socket\n", "")
        return (0, lists[argv[2]], "")

    return run


def _cap_agent_record(
    config: wrkslots_cli.Config,
    slot: str = "s1",
    *,
    owner: str = "dead",
    heartbeat: str = "2026-11-15T00:00:00Z",
    slot_type: str = "agent",
) -> wrkslots_cli.ActiveRecord:
    identity = wrkslots_cli._read_process_identity(os.getpid())
    owners = {
        "dead": dataclasses.replace(identity, boot_id="an-earlier-boot"),
        "live": identity,
        "absent": None,
    }
    slot_path = wrkslots_cli._slot_directory(config, slot, "agent")
    return wrkslots_cli.ActiveRecord(
        slot=slot, agent=f"agent-{slot}", task="task-1", purpose="testing",
        slot_type=slot_type, machine="node-a", generation=2,
        created_at="2026-11-15T00:00:00Z", heartbeat_at=heartbeat,
        heartbeat_ttl_seconds=60, owner=owners[owner],
        coordinator_lease=identity, coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            wrkslots_cli.Checkout(
                name="main",
                path=(slot_path / "checkout").relative_to(config.root).as_posix(),
                repository="/backing/repo", branch=eden.EDEN_BRANCH,
                start_point=REV, remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST, landed_ref=eden.EDEN_LANDED_REF,
                head=REV, containing_remote_refs=(), vcs="eden",
            ),
        ),
    )


def _cap_report(
    config: wrkslots_cli.Config,
    record: wrkslots_cli.ActiveRecord | None,
    *,
    listing: str | None = None,
    host_mounts: Sequence[slotimage.MountEntry] = (),
    liveness_state: str = "dead",
    connect: Callable[[str, float], bool] | None = None,
    known: Sequence[str] | None = None,
    lists: dict[str, str] | None = None,
    asked: list[tuple[str, ...]] | None = None,
) -> dict[str, object]:
    slot_path = wrkslots_cli._slot_directory(config, "s1", "agent")
    state = str(slot_path / ".eden-state")
    mount = str(slot_path / "checkout")

    def liveness(
        records: Sequence[wrkslots_cli.ActiveRecord],
    ) -> dict[tuple[str, str, int], wrkslots_cli._LivenessAnswer]:
        if asked is not None:
            asked.append(tuple(item.slot for item in records))
        return {
            (item.machine, item.slot, item.generation):
            wrkslots_cli._LivenessAnswer(liveness_state, "scripted")
            for item in records
        }

    return wrkslots_cli._eden_cap_report(
        config,
        runner=_cap_runner(
            lists if lists is not None
            else {state: listing if listing is not None else f"{mount} (not mounted)\n"}
        ),
        cmdlines=(),
        known=(state,) if known is None else known,
        host_mounts=tuple(host_mounts),
        records=() if record is None else (record,),
        liveness=liveness,
        connect=(lambda _p, _t: False) if connect is None else connect,
    )


def test_the_cap_excludes_only_a_proved_dead_checkout(tmp_path: Path) -> None:
    config = _image_config(tmp_path, worktrees_image=None, eden_host_cap=1)
    record = _cap_agent_record(config)
    slot_path = wrkslots_cli._slot_directory(config, "s1", "agent")
    mount = str(slot_path / "checkout")
    asked: list[tuple[str, ...]] = []

    report = _cap_report(config, record, asked=asked)

    assert asked == [("s1",)]
    assert report == {
        "cap": 1,
        "outer": 0,
        "in_image": 0,
        "excluded_dead": 1,
        "total": 1,
        "outer_mounts": [],
        "in_image_mounts": [],
        "excluded_dead_mounts": [mount],
        "excluded_dead_checkouts": [{
            "slot": "s1", "agent": "agent-s1", "generation": 2,
            "checkout": "main", "mount": mount,
            "state_dir": str(slot_path / ".eden-state"),
        }],
        "unmanaged_state_dirs": [],
    }
    assert wrkslots_cli._eden_cap_line(report) == (
        "eden: outer=0 cap=1 in-image=0 excluded-dead=1 total=1"
    )
    with pytest.raises(eden.EdenError, match=r"proved-dead not counted: 1: s1 \("):
        eden.assert_under_cap(
            ["/host/one"], 1, (), wrkslots_cli._eden_excluded_dead_labels(report)
        )


def test_everything_short_of_proved_dead_keeps_counting(tmp_path: Path) -> None:
    import datetime as dt

    config = _image_config(tmp_path, worktrees_image=None)
    record = _cap_agent_record(config)
    slot_path = wrkslots_cli._slot_directory(config, "s1", "agent")
    mount = str(slot_path / "checkout")
    fresh = dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")
    cases: dict[str, dict[str, object]] = {
        "live owner": {"record": _cap_agent_record(config, owner="live")},
        "absent owner": {"record": _cap_agent_record(config, owner="absent")},
        "fresh heartbeat": {"record": _cap_agent_record(config, heartbeat=fresh)},
        "validate row": {"record": _cap_agent_record(config, slot_type="validate")},
        "orphan state dir": {"record": None},
        "liveness alive": {"record": record, "liveness_state": "alive"},
        "liveness unverifiable": {"record": record, "liveness_state": "unverifiable"},
        "socket answers": {"record": record, "connect": lambda _p, _t: True},
        "listed plain": {"record": record, "listing": f"{mount}\n"},
        "mounted fuse": {
            "record": record, "host_mounts": (_eden_mount(mount, "0:11"),),
        },
        # The table check asks every row: an NFS mount carries no Eden
        # marker, and the alias groups alone couldn't see it mounted.
        "mounted nfs": {
            "record": record,
            "host_mounts": (_eden_mount(
                mount, "0:12", fstype="nfs", source="server:/export"
            ),),
        },
    }
    for name, kwargs in cases.items():
        report = _cap_report(config, **kwargs)  # type: ignore[arg-type]
        assert report["outer"] == 1 and report["excluded_dead"] == 0, name
        assert report["outer_mounts"] == [mount], name

    def unqueryable(_path: str, _timeout: float) -> bool:
        raise eden.UnqueryableEdenError("socket timed out")

    report = _cap_report(config, record, connect=unqueryable)
    assert report["outer"] == 1 and report["excluded_dead"] == 0

    # Conflicting claims count, whatever either says alone.
    other = str(tmp_path / "other" / ".eden-state")
    state = str(slot_path / ".eden-state")
    report = _cap_report(
        config, record, known=(state, other),
        lists={state: f"{mount} (not mounted)\n", other: f"{mount}\n"},
    )
    assert report["outer"] == 1 and report["excluded_dead"] == 0

    # Cheaper evidence rejecting a candidate means liveness isn't asked.
    asked: list[tuple[str, ...]] = []
    _cap_report(config, _cap_agent_record(config, owner="live"), asked=asked)
    _cap_report(config, None, asked=asked)
    assert asked == []


def test_an_in_image_dead_checkout_stays_in_image(tmp_path: Path) -> None:
    config = _image_config(tmp_path)
    image = config.control / ".slots-image"
    # Bind the slot into the image the way the roots helper records it.
    worktreesimage.save_bind_records(
        config.control,
        {"s1": worktreesimage.BindRecord(
            subvolume="s1", target=str(config.worktrees / "s1")
        )},
    )
    assert image
    asked: list[tuple[str, ...]] = []
    report = _cap_report(config, _cap_agent_record(config), asked=asked)
    assert report["in_image"] == 1 and report["excluded_dead"] == 0
    assert asked == []


def test_absent_row_verbs_refuse_an_eden_row_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Neither verb can judge an Eden row (#3382): the live-owner retire
    # runs no census at all, and absent recovery would ask Git for
    # refs/heads/eden. Both name Eden and write no journal.
    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record = dataclasses.replace(_cap_agent_record(config, owner="live"), slot="s1")
    _write_row(config, record)
    args = _cli_args(
        root, "remove", "s1", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "2", "--retire-absent-row",
        "--agent", "agent-s1",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="holds an Eden checkout"):
        args.handler(args)
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["s1"]

    monkeypatch.setattr(wrkslots_cli, "_short_hostname", lambda: "node-a")
    for extra in ((), ("--apply", "--coordinator-authorized",
                        "--coordinator-pid", str(os.getpid()))):
        args = _cli_args(
            root, "recover-absent-agent-row", "s1",
            "--expected-generation", "2",
            "--record-sha256", wrkslots_cli._record_sha256(record), *extra,
        )
        with pytest.raises(
            wrkslots_cli.Refusal, match="holds an Eden checkout.*absent-directory"
        ):
            args.handler(args)
    assert wrkslots_cli._outstanding_journals(config) == []
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == ["s1"]


def test_create_cap_judges_the_rows_the_commit_holds(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    config = _image_config(tmp_path, worktrees_image=None, eden_host_cap=1)
    (tmp_path / "live.py").write_text("# probe\n")
    record = _cap_agent_record(config)
    slot_path = wrkslots_cli._slot_directory(config, "s1", "agent")
    (slot_path / ".eden-state").mkdir(parents=True)
    state = str(slot_path / ".eden-state")
    mount = str(slot_path / "checkout")
    monkeypatch.setattr(
        wrkslots_cli, "_eden_runner",
        _cap_runner({state: f"{mount} (not mounted)\n"}),
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_proc_cmdlines", lambda: [])
    monkeypatch.setattr(
        wrkslots_cli, "_eden_socket_connect", lambda _p, _t: False
    )
    with pytest.raises(wrkslots_cli.Refusal, match="host Eden cap reached"):
        wrkslots_cli._assert_eden_host_cap(config)
    wrkslots_cli._assert_eden_host_cap(config, (record,))


class _DeadDaemonStub(_StubEdenRemoval):
    """A down daemon listing its checkout unmounted (#3382)."""

    def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
        rest = list(
            argv[3:] if len(argv) > 2 and argv[1] == "--config-dir"
            else argv[1:]
        )
        if argv[0] == "eden" and rest[:1] == ["list"]:
            self.calls.append(tuple(argv))
            return (0, f"{self.mount} (not mounted)\n", "")
        if argv[0] == "eden" and rest[:1] == ["info"]:
            self.calls.append(tuple(argv))
            return (1, "", "daemon does not answer")
        return super().__call__(argv)


def test_batch_and_expired_retire_pending_never_restart(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None, capsys: pytest.CaptureFixture[str],
) -> None:
    """The restart scope's two look-alikes, trapped (#3382).

    An agent-batch item renames its command to ``remove`` and is
    told apart only by its batch and candidate, while an expired
    retire-pending candidate clears its candidate and passes no
    batch, leaving the command name and the wait deadline to tell
    it apart. Hand enumeration says the predicate is right today;
    these cases exist because that's exactly what a later refactor
    breaks quietly. The trap records rather than only raising,
    since both routes turn an unexpected exception into a report
    row.
    """

    restarts: list[tuple[object, ...]] = []

    def trap(*args: object, **_kwargs: object) -> object:
        restarts.append(args)
        raise AssertionError("a route that selected the slot restarted it")

    monkeypatch.setattr(eden, "restart_slot_daemon", trap)
    _stub_batch_censuses(monkeypatch)
    for label in ("batch", "expired"):
        root = _eden_project(tmp_path / label)
        config = wrkslots_cli._load_config(str(root), "node-a")
        record, mount = _eden_agent_row(config, tmp_path / label)
        if label == "expired":
            # Unhanded, heartbeat long past its time-to-live, the
            # recorded owner dead and live.py answering dead: the
            # attemptable expired shape, not an action row.
            record = dataclasses.replace(record, handoff=None)
            state = wrkslots_cli._load_active(config)
            wrkslots_cli._write_active_state(
                config, wrkslots_cli._replace_record(state, record),
                action="slot-created", slot="eden-a", evidence={},
            )
        daemon = _DeadDaemonStub(mount)
        monkeypatch.setattr(wrkslots_cli, "_eden_runner", daemon)
        if label == "batch":
            code = wrkslots_cli.main([
                "--project-root", str(root), "remove-agent-batch",
                "--coordinator-pid", str(os.getpid()),
                "--coordinator-authorized", "--slot=eden-a=1",
                "--format", "json",
            ])
            payload = json.loads(capsys.readouterr().out)
            assert code == 1 and payload["error"] is None, payload
            assert payload["removed"] == [], payload
            rows = payload["refused"]
        else:
            code = wrkslots_cli.main([
                "--project-root", str(root), "retire-pending",
                "--limit", "1", "--coordinator-pid", str(os.getpid()),
                "--coordinator-authorized", "--include-expired-unhanded",
                "--format", "json",
            ])
            payload = json.loads(capsys.readouterr().out)
            assert code == 0 and payload["removed"] == [], payload
            assert payload["actions"] == [], payload
            assert payload["could_not_determine"] == [], payload
            rows = payload["retained"]
        assert [row["slot"] for row in rows] == ["eden-a"], payload
        assert "is not mounted" in rows[0]["reason"], payload
        assert restarts == [], label
        assert mount.is_dir(), label
        assert [
            row.slot for row in wrkslots_cli._load_active(config).slots
        ] == ["eden-a"], label
        assert wrkslots_cli._outstanding_journals(config) == [], label
        # The pre-lock pass really did read the dead checkout, so
        # the empty trap isn't a route that never got there.
        assert any("list" in call for call in daemon.calls), label


def _eden_owner_release(
    record: wrkslots_cli.ActiveRecord, tmp_path: Path
) -> wrkslots_cli._OwnerRelease:
    assert record.owner is not None
    return wrkslots_cli._OwnerRelease(
        sequence=1, recorded_at="2026-11-15T00:00:00Z", slot=record.slot,
        generation=record.generation, agent=record.agent,
        owner=record.owner, heartbeat_at=record.heartbeat_at,
        handoff_path=tmp_path / "handoff.json", sha256="a" * 64,
        intent_sequence=1,
    )


def test_only_a_passing_gate_caches_its_admission(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Timing alone can't refuse a gated salvage (#3382 review).

    The first checkout stands unmounted while the tentative
    judgement can't pass, and the blocker clears while the dirty
    sibling enumerates. A hold makes admission refuse, and a dead
    owner's release does something quieter: it admits before the
    heartbeat time-to-live expires, with an empty gate. Caching
    either shape -- the empty gate, or the admission behind it --
    left the needed salvage refused on a judgement nobody re-took.
    Nothing here needs a daemon: the seams around the cache are
    the whole case, and the pass itself, its gate and its reuse
    test run for real.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    base, mount = _eden_agent_row(config, tmp_path)
    other = dataclasses.replace(
        base.checkouts[0], name="other",
        path=(mount.parent / "other").relative_to(config.root).as_posix(),
    )
    record = dataclasses.replace(
        base, checkouts=(base.checkouts[0], other), handoff=None
    )
    manifest = wrkslots_cli._EdenManifest(
        checkout_name="other", source_revision=REV, recorded_head=REV,
        backing_repo="/backing/repo",
        entries=(wrkslots_cli._EdenFileEntry(
            path="notes.txt", status="?", kind="file", sha256="c" * 64,
            size=5, executable=False, copy_source=None,
            parent_filenode=None, target=None,
        ),),
        parents=(), unjudged_custody=(), drafts=(), bases=(),
        bundle_nodes=(), excluded_cache=(), excluded_provisioned=(),
        wc_patch=b"", digest="d" * 64,
    )
    proof = wrkslots_cli._EdenSalvageProof(
        checkout_name="other", archive_dir=tmp_path / "archive",
        receipt_path=tmp_path / "archive" / "receipt.json",
        digest=manifest.digest, source_revision=REV, manifest=manifest,
    )
    release = _eden_owner_release(record, tmp_path)
    monkeypatch.setattr(
        wrkslots_cli, "_eden_not_mounted",
        lambda _c, _r, checkout: checkout.name == "main",
    )
    monkeypatch.setattr(
        wrkslots_cli, "_eden_checkout_gone", lambda *_a: False
    )
    for label in ("held", "released"):
        blocked = True
        admissions: list[bool] = []
        gates: list[wrkslots_cli._EdenSalvageGate] = []

        def admission_now(
            *_args: object, **_kwargs: object
        ) -> wrkslots_cli._RemovalAdmission:
            admissions.append(blocked)
            if label == "held" and blocked:
                raise wrkslots_cli.Refusal("slot eden-a is held")
            released = label == "released"
            return wrkslots_cli._RemovalAdmission(
                age=30.0 if blocked else 120.0, expired=not blocked,
                owner_state="dead", detail="",
                live_validate_owner=False, owner_consent=None,
                owner_release=release if released else None,
                consent_liveness=(
                    ("dead", "liveness reports dead") if released else None
                ),
                attested_stop=None, attested_never_started=None,
                dead_liveness_detail=(
                    None if released else "liveness reports dead"
                ),
                owner_unrecorded=False,
            )

        def enumerate_dirty(*_args: object, **_kwargs: object) -> object:
            nonlocal blocked
            blocked = False
            return manifest

        def salvage(*_args: object, **kwargs: object) -> object:
            gates.append(
                cast("wrkslots_cli._EdenSalvageGate", kwargs["gate"])
            )
            return proof

        monkeypatch.setattr(wrkslots_cli, "_removal_admission", admission_now)
        monkeypatch.setattr(
            wrkslots_cli, "_enumerate_eden_manifest", enumerate_dirty
        )
        monkeypatch.setattr(wrkslots_cli, "_salvage_eden_checkout", salvage)
        plan = wrkslots_cli._eden_salvage_before_locks(
            config, record, argparse.Namespace(coordinator_authorized=True),
            coordinator=record.coordinator_lease, handoff_writer=None,
            salvage_archive_root=None, agent_batch=None,
            explicit_agent_remove=True,
        )

        # Judged while blocked -- twice, for the restart and the
        # receipt -- then judged again once the dirty checkout
        # needed salvage, in the released shape as much as the held
        # one. A cached ungated admission makes this one call.
        assert admissions == [True, True, False], label
        assert [gate.basis for gate in gates] == ["dead-liveness"], label
        assert plan is not None, label
        planned = plan.checkout("other")
        assert planned is not None and planned.proof is proof, label
        unmounted = plan.checkout("main")
        assert unmounted is not None and unmounted.proof is None, label


def test_a_dead_proof_needs_the_current_gate(tmp_path: Path) -> None:
    """A receipt can't outlive its gate (#3382 review).

    A release lets admission succeed with liveness merely
    recorded, so liveness flipping to alive between the pre-lock
    pass and preparation still admits the removal. A mounted
    checkout has the finish's re-enumeration behind it, while a
    gone one has only the receipt, and the evidence claims the
    owner was proved dead again now. The salvage pass therefore
    asks the current admission for its gate before it accepts a
    dead checkout's proof.
    """

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, _mount = _eden_agent_row(config, tmp_path)
    archive = tmp_path / "archive"
    archive.mkdir()
    (archive / "receipt.json").write_text(json.dumps({
        "schema": 1, "kind": "wrkslots-eden-salvage",
        "recorded_at": "2026-11-16T00:00:00Z",
    }))
    manifest = wrkslots_cli._EdenManifest(
        checkout_name="main", source_revision=REV, recorded_head=REV,
        backing_repo="/backing/repo", entries=(), parents=(),
        unjudged_custody=(), drafts=(), bases=(), bundle_nodes=(),
        excluded_cache=(), excluded_provisioned=(), wc_patch=b"",
        digest="d" * 64,
    )
    proof = wrkslots_cli._EdenSalvageProof(
        checkout_name="main", archive_dir=archive,
        receipt_path=archive / "receipt.json", digest=manifest.digest,
        source_revision=REV, manifest=manifest,
    )

    def admission(liveness: str) -> wrkslots_cli._RemovalAdmission:
        return wrkslots_cli._RemovalAdmission(
            age=120.0, expired=True, owner_state="dead", detail="",
            live_validate_owner=False, owner_consent=None,
            owner_release=_eden_owner_release(record, tmp_path),
            consent_liveness=(liveness, f"liveness reports {liveness}"),
            attested_stop=None, attested_never_started=None,
            dead_liveness_detail=None, owner_unrecorded=False,
        )

    def salvage(
        state: Literal["mounted", "not-mounted", "gone"], liveness: str
    ) -> tuple[str, ...]:
        plan = wrkslots_cli._EdenRemovalPlan(
            wrkslots_cli._record_sha256(record),
            (wrkslots_cli._EdenCheckoutPlan(
                checkout_name="main",
                mount_state=state,
                manifest=manifest if state == "mounted" else None,
                proof=proof, head=REV,
            ),),
        )
        _git, evidence, proofs = wrkslots_cli._removal_salvage(
            config, record, admission(liveness),
            salvage_archive_root=None, archive_drifted=False,
            archive_private_history=False, eden_plan=plan,
            coordinator=record.coordinator_lease,
            coordinator_authorized=True, eden_salvage_may_run=False,
        )
        assert proofs == (proof,)
        return evidence

    for state in ("gone", "not-mounted"):
        with pytest.raises(
            wrkslots_cli.Refusal, match="current admission doesn't pass"
        ) as raised:
            salvage(state, "alive")
        assert "nothing was removed" in str(raised.value), state
        evidence = salvage(state, "dead")
        assert any("proved dead again now" in line for line in evidence)
    # The mounted shape keeps its old path: the finish
    # re-enumerates it, so this pass doesn't demand the gate again.
    assert salvage("mounted", "alive")

def test_a_receipt_checkout_that_mounts_again_refuses_in_the_finish(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    pinned_process_evidence: None,
) -> None:
    """The finish re-probe in its new shape (#3382 review).

    The older remounted case holds no receipt, so reclaim refuses
    it before the finish ever looks. Here a verified receipt
    carries the unmounted checkout through the locks and the
    journal, and the checkout mounts again before the unlocked
    deletion. The receipt no longer describes what's there, so
    the finish has to refuse it rather than delete work nobody
    enumerated.
    """

    class _ReceiptDaemon(_StubEdenSalvage):
        mounted = True

        def __call__(self, argv: Sequence[str]) -> tuple[int, str, str]:
            rest = list(
                argv[3:] if len(argv) > 2 and argv[1] == "--config-dir"
                else argv[1:]
            )
            if not self.mounted and argv[0] == "eden" and rest[:1] == ["list"]:
                self.calls.append(tuple(argv))
                return (0, f"{self.mount} (not mounted)\n", "")
            if not self.mounted and argv[0] == "eden" and rest[:1] == ["info"]:
                self.calls.append(tuple(argv))
                return (1, "", "daemon does not answer")
            return super().__call__(argv)

    root = _eden_project(tmp_path)
    config = wrkslots_cli._load_config(str(root), "node-a")
    record, mount = _eden_agent_row(config, tmp_path)
    (mount / "notes.txt").write_text("receipt work\n")
    daemon = _ReceiptDaemon(mount, status="? notes.txt\n")
    runner = _install_lock_recording(monkeypatch, daemon)
    _stub_batch_censuses(monkeypatch)
    proof = wrkslots_cli._salvage_eden_checkout(
        config, record, record.checkouts[0],
        gate=wrkslots_cli._EdenSalvageGate(
            "dead-liveness", None, record.coordinator_lease
        ),
        archive_root=None,
    )
    assert proof is not None and proof.archive_dir.is_dir()
    daemon.mounted = False

    def failed_restart(*_args: object, **_kwargs: object) -> object:
        raise eden.EdenError("unit failed to start")

    monkeypatch.setattr(eden, "restart_slot_daemon", failed_restart)
    real_delete = wrkslots_cli._delete_prepared_deferred_finish
    journals_at_delete: list[int] = []

    def remount_then_delete(*args: object, **kwargs: object) -> object:
        # A journal standing here is what says the receipt really
        # carried this checkout through the locked phase.
        journals_at_delete.append(len(wrkslots_cli._outstanding_journals(config)))
        daemon.mounted = True
        (mount / "later.txt").write_text("work after the receipt\n")
        return real_delete(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots_cli, "_delete_prepared_deferred_finish", remount_then_delete
    )
    args = _cli_args(
        root, "remove", "eden-a", "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1", "--coordinator-authorized",
    )
    with pytest.raises(wrkslots_cli.Refusal, match="stands otherwise now"):
        args.handler(args)

    assert journals_at_delete == [1]
    assert mount.is_dir() and (mount / "later.txt").exists()
    assert [row.slot for row in wrkslots_cli._load_active(config).slots] == [
        "eden-a"
    ]
    assert wrkslots_cli._outstanding_journals(config) == []
    assert not any(call[3:4] == ("remove",) for call, _l in runner.calls)
