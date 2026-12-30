"""Token-bound recovery of an owned interactive generation, keeping its queued prompts."""
from __future__ import annotations

import copy
import hashlib
import json
import math
import os
import re
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from collections.abc import Iterator
from contextlib import contextmanager, nullcontext
from dataclasses import asdict, dataclass, replace
from pathlib import Path
from typing import cast

from agentctl import agent, launch_spec, registry_layout, sender_header
from agentctl.client import AgentPaneInfo, CustomProcessIdentity, HerdrClient, Pane, _os_error, herdr_error_code, muse_hooks_trust_dialog
from agentctl.errors import AgentDeliveryError, HerdrRunError, HerdrUnavailable, RecoveryAction, _with_recovery, launch_failure_class
from agentctl.profiles import LaunchProfile, check_required_env, check_stored_override, configuration_root, effective_environment, enforce_safety_arguments, hooks_trust_policy, load_profiles, reasoning_arguments, require_permission_bypass, required_env_for_launch, validate_structured_harness_argument_conflicts
from agentctl.subagents import (
    AgentRecord, ManagedAgents, _MAX_AGENT_RECORD_BYTES, _NAME, _SHA256, _bind_command,
    _PinnedAgentDirectory, _WorkspaceClient, _differing_session_selectors, _existing_slot_directory,
    _has_unowned_marker, _missing_target, _name, _native_session,
    _recorded_session_selectors, _rust_loser_remedy,
    _refuse_native_session_disagreement, _rename_directory_noreplace_at,
    _slot_shell_command, _spec_native_session, _spec_native_source, _with_model_override,
    discovered_slot_project,
    display_token_shapes, expected_token_shape, harness_arguments,
    token_marker, token_matches, wrkslots_executable,
)

_TOKEN = re.compile(r"[a-z0-9-]{1,80}\Z")
_JOURNAL_KEYS = {
    "schema", "name", "old_token", "new_token", "phase", "started_at",
    "old_directory_device", "old_directory_inode", "new_directory_device", "new_directory_inode",
    "old_record_sha256", "stopped_record_sha256", "ready_record_sha256", "proof",
}
_PROOF_KEYS = {
    "kind", "pane_id", "tab_id", "workspace_id", "cwd", "terminal_id",
    "reported_agent", "reported_session_agent", "reported_session_value", "shell", "shell_executable",
}


def _digest(content: bytes) -> str:
    return hashlib.sha256(content).hexdigest()


def journals(manager: ManagedAgents) -> list[dict[str, object]]:
    """Read both editions' journals without creating or tightening anything."""
    directory = manager.registry / ".revives"
    if not os.path.lexists(directory):
        return []
    agent._validate_private_directory(str(directory), "revive journal directory")
    found: list[dict[str, object]] = []
    for path in sorted(directory.iterdir()):
        if path.name.startswith("."):
            continue
        if _TOKEN.fullmatch(path.name):
            agent._validate_private_directory(str(path), "revive operation directory")
            continue
        if not path.name.endswith(".json"):
            raise AgentDeliveryError("unexpected entry in revive journal directory")
        with manager._pinned_parent_directory(directory, label="revive journal directory") as parent:
            pinned = _PinnedAgentDirectory("revive", directory, parent.descriptor, parent.device, parent.inode)
            content = manager._record_bytes(pinned, file_name=path.name)
        try:
            value: object = json.loads(content)
        except (ValueError, RecursionError) as exc:
            # Truncated, not UTF-8, or nested past decoding, as the
            # Rust parse refuses it: an unreadable claim, so the
            # duplicate guard refuses only the new fill (#2731).
            raise AgentDeliveryError(
                f"invalid revive journal: {display_token_shapes(str(path))}") from exc
        # A key a newer agentctl added is kept and ignored (#809 chat-bridge-json-forward-compat).
        if not isinstance(value, dict) or not _JOURNAL_KEYS <= set(value):
            raise AgentDeliveryError(f"invalid revive journal: {display_token_shapes(str(path))}")
        journal = cast(dict[str, object], value)
        name, old, new, started, proof = (journal[key] for key in ("name", "old_token", "new_token", "started_at", "proof"))
        try:
            finite_start = not isinstance(started, bool) and isinstance(started, (int, float)) and math.isfinite(started)
        except OverflowError:
            finite_start = False
        if (journal["schema"] != "agentctl-revive/v1"
                or not isinstance(name, str) or not _NAME.fullmatch(name) or name == "archive"
                or not isinstance(old, str) or not _TOKEN.fullmatch(old) or path.name != f"{old}.json"
                or not isinstance(new, str) or not _TOKEN.fullmatch(new) or old == new
                or journal["phase"] not in ("launching", "ready", "published")
                or not finite_start
                or any(not isinstance(journal[key], int) or isinstance(journal[key], bool)
                       or not 0 < cast(int, journal[key]) < 1 << 64 for key in (
                           "old_directory_device", "old_directory_inode", "new_directory_device", "new_directory_inode"))
                or any(not isinstance(journal[key], str) or not _SHA256.fullmatch(cast(str, journal[key]))
                       for key in ("old_record_sha256", "stopped_record_sha256"))
                or (journal["ready_record_sha256"] is not None and (
                    not isinstance(journal["ready_record_sha256"], str)
                    or not _SHA256.fullmatch(journal["ready_record_sha256"])))
                or (journal["phase"] != "launching" and journal["ready_record_sha256"] is None)
                or not isinstance(proof, dict) or not _PROOF_KEYS <= set(proof)):
            raise AgentDeliveryError(f"invalid revive journal: {display_token_shapes(str(path))}")
        _validate_proof(cast(dict[str, object], proof))
        cast(dict[str, object], proof).setdefault("gone_entry", False)
        found.append(journal)
    if len({journal["name"] for journal in found}) != len(found):
        raise AgentDeliveryError("multiple revive journals claim one name")
    return found


def _validate_proof(proof: dict[str, object]) -> None:
    if (proof["kind"] not in ("idle_shell", "missing")
            or not isinstance(proof.get("gone_entry", False), bool)
            or any(not isinstance(proof[key], str) or not proof[key] or "\0" in cast(str, proof[key])
                   for key in ("pane_id", "tab_id", "workspace_id", "cwd"))
            or not Path(cast(str, proof["cwd"])).is_absolute()
            or any(proof[key] is not None and (not isinstance(proof[key], str) or not proof[key]
                                               or "\0" in cast(str, proof[key]))
                   for key in ("terminal_id", "reported_agent", "reported_session_agent", "reported_session_value", "shell_executable"))):
        raise AgentDeliveryError("invalid revive presentation proof")
    if proof["shell_executable"] is not None and not Path(cast(str, proof["shell_executable"])).is_absolute():
        raise AgentDeliveryError("invalid revive shell executable")
    if proof["kind"] == "missing":
        if any(proof[key] is not None for key in ("terminal_id", "reported_agent", "reported_session_agent", "reported_session_value", "shell", "shell_executable")):
            raise AgentDeliveryError("invalid missing revive presentation proof")
    else:
        if proof.get("gone_entry") is True:
            raise AgentDeliveryError("invalid revive shell proof")
        shell = proof["shell"]
        if not isinstance(shell, dict) or not {"version", "boot_id", "pid", "starttime_ticks", "executable_device", "executable_inode"} <= set(shell):
            raise AgentDeliveryError("invalid revive shell proof")
        # The record decoder is the shared strict identity validator.
        identity = AgentRecord._from_value({
            "schema": 1, "name": "proof", "token": "proof", "harness": "muse", "cwd": "/",
            "adapter": "herdr-pane", "pane_id": proof["pane_id"],
            "created_at": 0, "lifecycle": "running", "arguments": [], "custom_process_identity": shell,
        }, Path("revive-proof"), "proof").custom_process_identity
        if identity is None or proof["shell_executable"] is None:
            raise AgentDeliveryError("invalid revive shell proof")


def refuse_pending(manager: ManagedAgents, names: tuple[str, ...]) -> None:
    """Refuse control of any name reserved by an incomplete revive."""
    for journal in journals(manager):
        name = journal["name"]
        if isinstance(name, str) and name in names:
            raise _with_recovery(AgentDeliveryError(
                f"revive of {name!r} is incomplete; rerun `agentctl revive {name}`"
            ), RecoveryAction(
                "revive", name=name, token=cast(str, journal["old_token"]),
            ), stop_reason=f"revive of {name!r} is incomplete")


def _paths(manager: ManagedAgents, journal: dict[str, object]) -> tuple[Path, Path, Path]:
    operation = manager.registry / ".revives" / cast(str, journal["old_token"])
    return operation, operation / "new", manager.registry / "archive" / f"{journal['name']}-{journal['old_token']}"


def _identity_matches(device: int, inode: int, identity: tuple[int | None, int]) -> bool:
    # A journal identity carries no device (None): st_dev is not stable for
    # the same filesystem across a reboot or remount (btrfs assigns anonymous
    # device numbers per mount), so only the inode locates the pinned
    # directory; the generation token plus record SHA-256 checked beside
    # every journal comparison identify the generation itself. An identity
    # read fresh in this run carries its device and stays strict.
    expected_device, expected_inode = identity
    return inode == expected_inode and (expected_device is None or device == expected_device)


def _newest_archive(archive: Path, name: str) -> Path | None:
    """Newest `archive/<name>-<token>` directory for `name`, by
    modification time (#741), as the Rust edition chooses it."""
    try:
        entries = list(archive.iterdir())
    except OSError:
        return None
    best: tuple[float, Path] | None = None
    for path in entries:
        if not path.is_dir() or not path.name.startswith(f"{name}-"):
            continue
        try:
            modified = path.stat().st_mtime
        except OSError:
            continue
        if best is None or modified > best[0]:
            best = (modified, path)
    return None if best is None else best[1]


def _refuse_absent(manager: ManagedAgents, name: str) -> None:
    """Name the archived revive where stop left one (#3402).

    A stopped lane's record is right there in the archive, so
    "unknown agent" alone sends somebody looking for a command
    agentctl already knows. The flag stays explicit, because stop
    was deliberate and a bare revive in a loop shouldn't resurrect
    what an operator retired; naming it costs nothing. The archived
    revive itself is the Rust edition's, so the hint says which
    edition to run it with rather than naming a flag this one
    doesn't have. Only a proved absence earns either answer: a
    directory that stands there unreadable still fails its own read.
    """
    if os.path.lexists(manager._directory(name)):
        return
    # A registry that isn't there proves no absence, exactly as a
    # load judges it, and neither does one whose agents directory
    # can't be read: a mount that isn't up yet leaves just such a
    # mountpoint behind, archive and all. Only a record still
    # absent once both directories have listed earns either
    # answer, which is the Rust edition's unreadable_registry
    # line; the second look is what lets a record that arrived
    # during the first one load normally.
    agent._validate_private_directory(str(manager.registry), "agent registry")
    for path, purpose in (
            (manager.registry, "the agent registry"),
            (registry_layout.agents_directory(manager.registry),
             "the agents directory")):
        try:
            with os.scandir(path) as entries:
                for _entry in entries:
                    pass
        except OSError as error:
            raise AgentDeliveryError(
                f"unknown agent {name!r} is not proved: {purpose} "
                f"{agent.display_path(str(path))} cannot be read: "
                f"{_os_error(error)}; a registry whose mount is not "
                "up yet looks the same, so this may answer on the "
                "next try (use list to inspect the registry)"
            ) from error
    if os.path.lexists(manager._directory(name)):
        return
    if _newest_archive(manager.registry / "archive", name) is not None:
        raise AgentDeliveryError(
            f"agent {name!r} has no live record, but stop archived one: "
            f"run `agentctl revive {name} --archived` with the Rust edition "
            "of agentctl to restore the newest archived generation")
    raise AgentDeliveryError(
        f"unknown agent {name!r}; use list to inspect the registry")


def _read_record(manager: ManagedAgents, path: Path, name: str, *, identity: tuple[int | None, int] | None = None,
                 digest: str | None = None, registry_scan: bool = False,
                 ) -> tuple[AgentRecord, bytes, tuple[int, int]]:
    with manager._pinned_parent_directory(path, label="revive record directory") as parent:
        if identity is not None and not _identity_matches(parent.device, parent.inode, identity):
            raise AgentDeliveryError("revive record directory generation changed")
        pinned = _PinnedAgentDirectory(name, path, parent.descriptor, parent.device, parent.inode)
        content = manager._record_bytes(pinned)
        if digest is not None and _digest(content) != digest:
            raise AgentDeliveryError("revive record bytes changed")
        try:
            value: object = json.loads(content)
        except (ValueError, UnicodeError, RecursionError) as exc:
            raise AgentDeliveryError("invalid revive record") from exc
        record = AgentRecord._from_value(
            value, path / "agent.json", name, registry_scan=registry_scan)
        return record, content, (parent.device, parent.inode)


def candidate_record_pairs(
    manager: ManagedAgents, *, registry_scan: bool = False,
) -> list[tuple[AgentRecord, AgentRecord]]:
    """Each pending revive's (old, staged) generations, digest-checked.

    Identity claims pass ``registry_scan`` (#2731), so a tmux or
    nested-tmux journal binds its sessions and pane instead of
    breaking the scan. Revive itself never does: this edition drives
    Herdr only, and its ordinary loader still refuses those rows.
    """
    records: list[tuple[AgentRecord, AgentRecord]] = []
    for journal in journals(manager):
        _operation, candidate, archive = _paths(manager, journal)
        name = cast(str, journal["name"])
        old_path = archive if os.path.lexists(archive) else manager._directory(name)
        old, old_bytes, _held = _read_record(
            manager, old_path, name, identity=_identity(journal, "old"),
            registry_scan=registry_scan)
        if (old.token != journal["old_token"]
                or _digest(old_bytes) not in (journal["old_record_sha256"], journal["stopped_record_sha256"])
                or old_path == archive and _digest(old_bytes) != journal["stopped_record_sha256"]):
            raise AgentDeliveryError("old revive generation changed while reserving identities")
        path = candidate if os.path.lexists(candidate) else manager._directory(cast(str, journal["name"]))
        record, _content, _candidate_identity = _read_record(
            manager, path, cast(str, journal["name"]), identity=_identity(journal, "new"),
            registry_scan=registry_scan)
        if record.token != journal["new_token"]:
            raise AgentDeliveryError("revive candidate token changed")
        if journal["ready_record_sha256"] is not None and _digest(_content) != journal["ready_record_sha256"]:
            raise AgentDeliveryError("ready revive record changed while reserving identities")
        records.append((old, record))
    return records


def candidate_records(
    manager: ManagedAgents, *, registry_scan: bool = False,
) -> list[AgentRecord]:
    """Both generations retain identity claims until stale cleanup finishes."""
    return [record for pair in candidate_record_pairs(
        manager, registry_scan=registry_scan) for record in pair]


def _discover_muse_session(record: AgentRecord) -> str | None:
    """Newest Muse session whose `session.jsonl` head mentions the record's
    cwd; the session id is its directory name (the session-index.db facts).
    """
    if record.harness != "muse":
        return None
    root = Path.home() / ".local" / "share" / "muse" / "sessions"
    best: tuple[float, str] | None = None
    for path in root.rglob("session.jsonl"):
        try:
            head = path.read_bytes()[:65536].decode("utf-8", "replace")
            mtime = path.stat().st_mtime
        except OSError:
            continue
        if record.cwd not in head:
            continue
        session = path.parent.name
        if not session or "\0" in session:
            continue
        if best is None or mtime > best[0]:
            best = (mtime, session)
    return None if best is None else best[1]


def _conversation_native_session(
    record: AgentRecord, pinned: str | None = None,
) -> dict[str, str]:
    """The record's own conversation, with the provenance of the
    selector that chose it (#1603 agentctl-orphaned-harness): the top
    field as recorded, a ``resume`` asserted, and a reported
    ``session_value``, a plan pin or a discovery observed. A plan row
    carries this structured session instead of inferring a source
    from whether the old record still selects the id, which upgraded
    a sole reported session to asserted."""
    if record._session_source != "asserted" and (
            (record.session_agent is None) != (record.session_value is None)
            or record.session_agent not in (None, record.harness)):
        raise AgentDeliveryError("recorded native conversation provider is incomplete or conflicts with the harness")
    reported = record.session_value if record._session_source != "asserted" else None
    values = [value for value in (
        None if record.native_session is None else record.native_session["value"],
        record.resume, reported,
    ) if value is not None]
    native = (
        dict(record.native_session) if record.native_session is not None
        else _native_session(record.harness, record.resume, "asserted")
        if record.resume is not None
        else _native_session(record.session_agent or record.harness, reported, "observed")
        if reported is not None else None)
    if not values:
        # A plan or candidate pin (#1603 agentctl-orphaned-harness)
        # replaces discovery only here: a recorded conversation and
        # the provider check above still decide first.
        discovered = pinned if pinned is not None else _discover_muse_session(record)
        if discovered is not None:
            values = [discovered]
            native = _native_session(record.harness, discovered, "observed")
    if native is None or not values or any(not value or "\0" in value for value in values):
        raise AgentDeliveryError("record has no usable native conversation; supply its reported ID when starting a replacement")
    if len(set(values)) != 1:
        raise AgentDeliveryError("recorded native conversation identities conflict")
    return native


def _conversation(record: AgentRecord, pinned: str | None = None) -> str:
    return _conversation_native_session(record, pinned)["value"]


def _mapped_spec_native_session(record: AgentRecord, value: str) -> dict[str, str]:
    """The launch spec's session in the top field's vocabulary
    (#1603 agentctl-orphaned-harness): observed stays observed, and
    its caller and argv sources are asserted."""
    return _native_session(
        record.harness, value,
        "observed" if _spec_native_source(record) == "observed" else "asserted")


def _record_native_session(record: AgentRecord) -> dict[str, str] | None:
    """The conversation the record itself names, with no discovery
    (#1603 agentctl-orphaned-harness), as the Rust edition's
    ``conversation_from_record``: the top field as recorded, a
    ``resume`` asserted, a reported ``session_value`` observed, then
    the launch spec's, whose caller and argv sources are asserted in
    the top field's vocabulary. ``None`` when it names none a revive
    may resume: an incomplete or conflicting provider, flat fields
    contradicting the chosen session, or a veto-only goal pin or a
    wrapper's ``headless.session`` (#2731) alone.
    """
    if record._session_source != "asserted" and (
            (record.session_agent is None) != (record.session_value is None)
            or record.session_agent not in (None, record.harness)):
        return None
    reported = record.session_value if record._session_source != "asserted" else None
    spec = _spec_native_session(record)
    if record.native_session is not None:
        native = dict(record.native_session)
    elif record.resume is not None:
        native = _native_session(record.harness, record.resume, "asserted")
    elif reported is not None:
        native = _native_session(record.session_agent or record.harness, reported, "observed")
    elif spec is not None:
        native = _mapped_spec_native_session(record, spec)
    else:
        return None
    value = native.get("value")
    if (native.get("schema") != "agentctl-native-session/v1"
            or native.get("agent") != record.harness
            or native.get("source") not in ("observed", "asserted")
            or not value or "\0" in value
            or record.session_agent not in (None, native.get("agent"))
            or record.session_value not in (None, value)
            or record.resume not in (None, value)):
        return None
    return native


def _extras(record: AgentRecord, pinned: str | None = None) -> tuple[str, ...]:
    arguments = tuple(record.arguments)
    if record.harness == "claude" and arguments[:1] == ("--session-id",):
        if len(arguments) < 2 or arguments[1] != _conversation(record, pinned) or record.resume is not None:
            raise AgentDeliveryError("recorded Claude conversation selector conflicts")
        arguments = arguments[2:]
    old_resume = record.resume
    if record.harness == "muse" and old_resume is not None:
        if arguments[-2:] != ("resume", old_resume):
            raise AgentDeliveryError("recorded Muse conversation selector conflicts")
        arguments, old_resume = arguments[:-2], None
    prefix = (*harness_arguments(record.harness, model=record.model, resume=old_resume),
              *reasoning_arguments(record.harness, record.reasoning_effort))
    if arguments[:len(prefix)] != prefix:
        raise AgentDeliveryError("recorded structured launch policy conflicts with its arguments")
    extra = arguments[len(prefix):]
    validate_structured_harness_argument_conflicts(record.harness, extra, label="recorded revive policy",
        structured_model=record.model is not None, structured_effort=record.reasoning_effort is not None, structured_resume=True)
    if record.harness == "claude" and any(
        argument.split("=", 1)[0] in ("--session-id", "--resume", "--continue", "--fork-session", "-r", "-c")
        or argument.startswith(("-r", "-c")) and not argument.startswith("--") for argument in extra
    ) or record.harness == "muse" and "resume" in extra:
        raise AgentDeliveryError("recorded raw conversation selector conflicts with revive")
    return extra


def _revive_native_session(
    record: AgentRecord, pinned: str | None = None,
) -> dict[str, str]:
    """The structured conversation a revive resumes: the launch
    spec's, else the record's own. A top field naming the spec's
    conversation keeps its own provenance. Otherwise, when the
    record fallback names that conversation, the pin carries exactly
    an unpinned row's provenance (#1603 agentctl-orphaned-harness),
    as in the Rust edition; only when the fallback names another
    conversation or none does the spec's mapped source decide, so
    the spec's value still verifies a journal already launched."""
    spec = record.launch_spec
    native = None if spec is None else spec["native_session"]
    if isinstance(native, dict):
        value = cast(str, native["value"])
        top = record.native_session
        if top is not None and top["value"] == value:
            return dict(top)
        recorded = _record_native_session(record)
        if recorded is not None and recorded["value"] == value:
            return recorded
        return _mapped_spec_native_session(record, value)
    return _conversation_native_session(record, pinned)


def _revive_conversation(record: AgentRecord, pinned: str | None = None) -> str:
    """The conversation a revive resumes: the launch spec's, else the record's own."""
    return _revive_native_session(record, pinned)["value"]


def _planned_native_session(
    record: AgentRecord, planned: str | None = None,
) -> dict[str, str]:
    """The one structured conversation a new revive plan chooses
    (#1603 agentctl-orphaned-harness), source included.

    Discovery happens only here for a new plan, so a neighbour session
    becoming newest afterwards cannot change the candidate. A
    disagreement needs two ids, so it cannot see a sole veto-only goal
    pin or wrapper session (#2731): the choice must agree with every
    recorded selector too, and a dissent names its field. A
    restart's planned session is that choice carried through its
    exit; a record rewritten to another conversation meanwhile
    refuses instead of silently replacing it. A journal already
    launched never reaches a new plan, so its choice stands.
    """
    native = _revive_native_session(record, planned)
    chosen = native["value"]
    if planned is not None and chosen != planned:
        raise AgentDeliveryError(
            f"refusing to revive {record.name!r} on session {chosen!r}: "
            f"its restart planned {planned!r} before the exit, and "
            "agentctl will not choose another conversation")
    differing = _differing_session_selectors(record, chosen)
    if differing:
        raise AgentDeliveryError(
            f"refusing to revive {record.name!r} on session {chosen!r}: "
            "it contradicts the recorded session ("
            + ", ".join(f"{field} is {held!r}" for field, held in differing)
            + "), and agentctl will not choose between them; correct the record "
            "so every field names the intended conversation, then revive again")
    return native


def _recorded_revive_session(record: AgentRecord) -> str | None:
    """The recorded session a revive can resume without discovery.

    This mirrors ``_revive_conversation`` (#1603
    agentctl-orphaned-harness): the launch spec first, then the top
    field, ``resume`` and an observed ``session_value``, with the
    provider check ``_conversation`` makes when no spec session
    bypasses it. ``goal_session_id`` is veto-only and never selects,
    and neither does ``headless.session`` (#2731): this revive is
    interactive, and its named-record entry stops a wrapper earlier.
    A new plan refuses a disagreement first; a pending journal's proof
    keeps revive's own spec preference for the choice already made.
    """
    spec = _spec_native_session(record)
    if spec is not None:
        return spec
    if record._session_source != "asserted" and (
            (record.session_agent is None) != (record.session_value is None)
            or record.session_agent not in (None, record.harness)):
        return None
    for value in (
            None if record.native_session is None else record.native_session["value"],
            record.resume,
            record.session_value if record._session_source != "asserted" else None):
        if value is not None:
            return value if value and "\0" not in value else None
    return None


def _revived_adapter(record: AgentRecord) -> str:
    """agentctl launches the replacement itself, so a revived adopted agent is owned."""
    return "herdr" if record.adapter == "herdr-foreign" else record.adapter


def _recorded_arguments(record: AgentRecord, pinned: str | None = None) -> tuple[str, ...]:
    """The harness arguments ``record`` itself recorded, replayed for
    its conversation: the vector a revive launched before a recorded
    model override was applied to it (#2838)."""
    spec = record.launch_spec
    if spec is not None:
        return tuple(launch_spec.replay_arguments(
            record.harness, cast(list[str], spec["argv"]), _revive_conversation(record, pinned),
        ))
    return tuple(harness_arguments(
        record.harness, model=record.model, resume=_conversation(record, pinned),
        extra=(*reasoning_arguments(record.harness, record.reasoning_effort),
               *_extras(record, pinned))))


def _expected_arguments(record: AgentRecord, pinned: str | None = None) -> tuple[str, ...]:
    """The exact harness arguments a revive of ``record`` launches."""
    arguments = _recorded_arguments(record, pinned)
    # #2838: a set-model override recorded after launch wins over the
    # replayed vector, as in the Rust edition.
    if record.model_override is not None:
        return tuple(_with_model_override(list(arguments), record.model_override))
    return arguments


_ULTRA_GATE = "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT"


def _relaunch_environment(record: AgentRecord, selected: LaunchProfile) -> tuple[str, ...]:
    """The profile's entries plus the Muse ultra gate agentctl synthesizes at start
    for an ultra effort (#1216), which the recorded names may carry without it."""
    entries = list(selected.environment)
    if (record.harness == "muse" and record.reasoning_effort == "ultra"
            and not any(entry.startswith(_ULTRA_GATE + "=") for entry in entries)):
        entries.append(f"{_ULTRA_GATE}=on")
    return tuple(entries)


def _environment_reconstructs(record: AgentRecord, entries: tuple[str, ...], recorded: list[str]) -> bool:
    """Every recorded name is supplied; the only extra name is the synthesized gate."""
    have = {entry.partition("=")[0] for entry in entries}
    want = set(recorded)
    return want <= have and all(
        name == _ULTRA_GATE and record.harness == "muse" and record.reasoning_effort == "ultra"
        for name in have - want
    )


def _spec_environment(manager: ManagedAgents, record: AgentRecord, spec: dict[str, object]) -> tuple[str, ...]:
    """Literal environment entries for the spec's names, read again from its private profile."""
    names = cast(list[str], spec["environment_names"])
    if not names:
        return ()
    profile = spec["profile"]
    if not isinstance(profile, str):
        raise AgentDeliveryError("recorded environment cannot be replayed safely without its launch profile")
    root = configuration_root(record.cwd, manager.registry)
    _path, profiles = load_profiles(root)
    selected = profiles.get(profile)
    if selected is None:
        raise AgentDeliveryError("recorded launch profile is missing")
    entries = _relaunch_environment(record, selected)
    if not _environment_reconstructs(record, entries, names):
        raise AgentDeliveryError("recorded environment names cannot be reconstructed from the private launch profile")
    return entries


@dataclass(frozen=True)
class _ProfileRefresh:
    """A launch rebuilt from the profile's current definition (#1928)."""

    arguments: tuple[str, ...]
    environment: tuple[str, ...]
    environment_names: tuple[str, ...]
    model: str | None
    reasoning_effort: str | None
    fields: list[str]
    flags: list[str]


def _refuse_rust_only_launch(record: AgentRecord, selected: LaunchProfile) -> None:
    """Rust-only rendering refuses by name on every relaunch path (#2994),
    a legacy record with no launch spec included: it never reaches the
    profile refresh, so checking only there launched it unguarded."""
    if selected.strict_mcp_config is not None:
        raise AgentDeliveryError(
            f"recorded launch profile {record.profile!r} declares strict_mcp_config, "
            "which only the Rust edition of agentctl renders; relaunch it with the Rust agentctl"
        )
    if selected.command_guard:
        raise AgentDeliveryError(
            f"recorded launch profile {record.profile!r} declares command_guard, "
            "which only the Rust edition of agentctl enforces; relaunch it with the Rust agentctl"
        )
    if selected.no_mcp_servers or selected.coordinator_lean:
        raise AgentDeliveryError(
            f"recorded launch profile {record.profile!r} declares no-MCP or coordinator-lean rendering, "
            "which only the Rust edition of agentctl renders; relaunch it with the Rust agentctl"
        )
    # #1205: a write sandbox leaves no record field of its own for a
    # check like the masked record's below -- the Rust edition records
    # only the slot it derived -- so the profile is where this edition
    # sees it, whether it launched the lane or gained the key since.
    if selected.write_sandbox:
        raise AgentDeliveryError(
            f"recorded launch profile {record.profile!r} declares write_sandbox, "
            "which only the Rust edition of agentctl implements; relaunch it with the Rust agentctl "
            "rather than launching it unboxed"
        )
    # #3036: masks a profile gained since launch, unless the record's
    # override already decides (its empty form is the recorded unmask).
    if selected.masked_paths and record.masked_paths_override is None:
        raise AgentDeliveryError(
            f"recorded launch profile {record.profile!r} declares masked_paths, "
            "which only the Rust edition of agentctl implements; relaunch it with the Rust agentctl "
            "rather than launching unmasked"
        )


def _refuse_masked_record(record: AgentRecord) -> None:
    """A masked record refuses by name before any profile work (#3036).

    Start already refused the key here, but a Rust-launched masked agent
    revived, restarted -- its own pane included, which this edition
    cannot prove still masked -- or swept by revive-all got no namespace
    at all. An explicit override decides; ``[]`` is the recorded unmask.
    """
    if record.masked_paths_override is not None:
        if not record.masked_paths_override:
            return
        declared = "a masked_paths override"
    elif record.masked_paths:
        declared = "masked_paths"
    else:
        return
    raise AgentDeliveryError(
        f"agent {record.name!r} records {declared}, which only the Rust edition of agentctl "
        "implements; relaunch it with the Rust agentctl rather than launching unmasked"
    )


def _profile_refresh(
    manager: ManagedAgents, record: AgentRecord, pinned: str | None = None,
) -> _ProfileRefresh | None:
    """Rebuild ``record``'s launch from its profile as it stands now (#1928).

    ``None`` for a record with no profile or no launch spec. A profile that
    can no longer be applied — gone, or naming another harness, mode or a
    cloud launch — refuses by name rather than silently replaying the
    stored arguments.
    """
    spec = record.launch_spec
    if record.profile is None or spec is None:
        return None
    root = configuration_root(record.cwd, manager.registry)
    _path, profiles = load_profiles(root)
    selected = profiles.get(record.profile)
    if selected is None:
        raise AgentDeliveryError("recorded launch profile is missing")
    if (selected.harness != record.harness or selected.mode != record.mode
            or selected.agentcloud is not None):
        raise AgentDeliveryError(
            "recorded launch profile policy changed (harness, mode, model, effort, or arguments)")
    validate_structured_harness_argument_conflicts(
        record.harness, list(selected.argv), label="refreshed profile",
        structured_model=selected.model is not None,
        structured_effort=selected.reasoning_effort is not None,
        structured_resume=True,
    )
    declared_model = record.model_override or selected.model
    declared_effort = record.reasoning_effort or selected.reasoning_effort
    # #2558: arguments set with `agentctl set` replace the profile's argv
    # on this relaunch, as in the Rust edition; the strict pin is refused
    # by name here (only the Rust edition renders it).
    _refuse_rust_only_launch(record, selected)
    if record.args_override is not None:
        # As the Rust renderer: the allow-list against the profile's argv,
        # and no effort form (set stores effort in reasoning_effort).
        check_stored_override(
            record.name, record.harness, list(selected.argv), list(record.args_override))
    base_argv = list(record.args_override) if record.args_override is not None else list(selected.argv)
    structured = (*reasoning_arguments(record.harness, declared_effort), *base_argv)
    launch_env = manager._project_launch_env()
    codex_non_login_shell = bool(
        record.harness == "codex" and launch_env is not None
        and launch_env.codex_needs_non_login_shell()
    )
    base = harness_arguments(record.harness, model=declared_model, extra=structured)
    arguments = launch_spec.replay_arguments(
        record.harness, base, _revive_conversation(record, pinned))
    arguments = tuple(enforce_safety_arguments(
        record.harness, arguments, codex_non_login_shell=codex_non_login_shell))
    effective = copy.copy(record)
    effective.reasoning_effort = declared_effort
    entries = _relaunch_environment(effective, selected)
    names = tuple(sorted({entry.partition("=")[0] for entry in entries if "=" in entry}))
    recorded = spec.get("argv")
    old_argv = [value for value in recorded if isinstance(value, str)] \
        if isinstance(recorded, list) else list(record.arguments)
    fields: list[str] = []
    if record.model_override is None and record.model != selected.model:
        fields.append("model")
    if declared_effort != record.reasoning_effort:
        fields.append("reasoning_effort")
    if tuple(sorted(record.environment_names)) != names:
        fields.append("environment_names")
    if not launch_spec.same_launch_rest(record.harness, old_argv, list(base)):
        fields.append("argv")
    return _ProfileRefresh(
        arguments=tuple(arguments), environment=tuple(entries),
        environment_names=names, model=selected.model,
        reasoning_effort=declared_effort, fields=fields,
        flags=launch_spec.changed_flag_names(record.harness, old_argv, list(base)),
    )


def _refresh_report(old: AgentRecord, candidate: AgentRecord) -> dict[str, object] | None:
    """What a revive changed by rebuilding from the current profile (#1928):
    changed fields and changed flags, names only, never a value."""
    if old.profile is None:
        return None
    spec = old.launch_spec
    recorded = None if spec is None else spec.get("argv")
    old_argv = [value for value in recorded if isinstance(value, str)] \
        if isinstance(recorded, list) else list(old.arguments)
    fields: list[str] = []
    if old.model != candidate.model:
        fields.append("model")
    if old.reasoning_effort != candidate.reasoning_effort:
        fields.append("reasoning_effort")
    if list(old.environment_names) != list(candidate.environment_names):
        fields.append("environment_names")
    if not launch_spec.same_launch_rest(old.harness, old_argv, list(candidate.arguments)):
        fields.append("argv")
    if not fields:
        return None
    return {"fields": fields,
            "flags": launch_spec.changed_flag_names(old.harness, old_argv, list(candidate.arguments))}


@dataclass(frozen=True)
class _LaunchPolicy:
    # The plan's one chosen conversation, source included (#1603
    # agentctl-orphaned-harness), as the Rust launch plan's native
    # session: no later row re-derives its provenance from the id.
    native_session: dict[str, str]
    arguments: tuple[str, ...]
    environment: tuple[str, ...]
    slot_command: str | None
    relay_command: str | None
    workspace_id: str | None
    relay_executable: str | None = None
    # The discovered root replacing a self-referential slot_project (#1140).
    healed_slot_project: str | None = None
    # The launch policy a profile rebuild gives the new generation (#1928);
    # without a refresh these are the old generation's own values.
    model: str | None = None
    reasoning_effort: str | None = None
    environment_names: tuple[str, ...] = ()

    @property
    def conversation(self) -> str:
        return self.native_session["value"]


def _policy(
    manager: ManagedAgents, record: AgentRecord, planned: str | None = None,
) -> _LaunchPolicy:
    if (record.lifecycle != "running" or record.mode != "interactive" or record.backend != "herdr"
            or record.adapter not in ("herdr", "herdr-pane", "herdr-relay", "herdr-foreign")
            or record.harness not in ("claude", "codex", "muse")):
        raise AgentDeliveryError("revive requires a running Claude, Codex, or Muse interactive Herdr record")
    _refuse_masked_record(record)
    # New plans only, which is every caller here: a dry plan, a bare
    # revive and a restart before its exit. A pending revive journal
    # never reaches _policy, but it isn't an exception beside a
    # restart journal either: the neighbour fence refuses this
    # edition's completion there, and only the Rust operation that
    # owns that restart journal may finish the revive under it.
    #
    # A switch or replace journal fences in every phase, through
    # the strict restart reader that also fails closed on a
    # malformed journal; the loose discovery behind the refusal
    # only words the rerun. This edition has neither verb, so the
    # refusal names the Rust rerun and its inspected escape. The
    # journal goes first because a switch target also carries a
    # fresh mark, and the journal is the specific word about which
    # conversation it decided.
    if (refusal := _switch_journal_refusal(manager, record)) is not None:
        raise AgentDeliveryError(refusal)
    # A fresh mark this edition didn't journal refuses the way
    # Rust's headless preflight refuses one. Nothing here reads the
    # mark when it plans, so honouring the revive would resume the
    # old conversation; the journal it then wrote carried no fresh
    # field, and the finish fell back to the stopped record's mark
    # and taught that old conversation as fresh, superseding its
    # queue. A journal Rust already wrote still finishes here,
    # because it never reaches a new plan.
    if (marker := _fresh_mark(record)) is not None:
        reason = marker.get("reason")
        raise AgentDeliveryError(
            f"agent {record.name!r} carries a fresh-revive mark"
            + (f" ({reason})" if isinstance(reason, str) and reason else "")
            + ", which this edition can't plan: its revive would resume the old "
            "conversation and then teach it as fresh. Revive it with the Rust "
            f"edition (`agentctl revive {record.name}`), which starts the marked "
            "conversation; a journal Rust already wrote still finishes here")
    # New plans only (#1603 agentctl-orphaned-harness): a pending journal
    # never reaches _policy, and this precedes any profile refresh.
    _refuse_native_session_disagreement(record)
    spec = record.launch_spec
    if record.adapter == "herdr-foreign" and spec is None:
        raise AgentDeliveryError(
            f"adopted record has no launch spec; while its harness runs, capture one with "
            f"`agentctl anchor {record.name} --replace`"
        )
    if record._unknown.get("project_box") is not None:
        raise AgentDeliveryError("this edition cannot reconstruct the recorded project box")
    if manager._pending_move_destination(record) is not None:
        raise AgentDeliveryError("record has an incomplete move; finish that move before revive")
    if not Path(record.cwd).is_dir() or str(Path(record.cwd).resolve()) != record.cwd:
        raise AgentDeliveryError("recorded working directory is missing or changed")
    # A veto-only selector chooses now (#1603 agentctl-orphaned-harness),
    # before a profile refresh can rebuild around another discovery.
    # Other records choose at the first use below, so a legacy record
    # keeps its profile refusal instead of gaining a session one.
    native = (
        _planned_native_session(record, planned)
        if _recorded_session_selectors(record) and _recorded_revive_session(record) is None
        else None)
    environment: tuple[str, ...] = ()
    refresh: _ProfileRefresh | None = None
    if spec is not None:
        # The spec supplies the environment values whose names it recorded;
        # a profile rebuild (#1928) then replaces the launch policy itself.
        if (spec["cwd"] != record.cwd or spec["profile"] != record.profile
                or (spec["slot"], spec["slot_project"], spec["slot_isolation"])
                != (record.slot, record.slot_project, record.slot_isolation)
                or ("slot_path" in spec and spec["slot_path"] != record.slot_path)
                or ("slot_checkout_alias" in spec
                    and spec["slot_checkout_alias"] != record.slot_checkout_alias)
                or spec["environment_names"] != sorted(record.environment_names)):
            raise AgentDeliveryError("recorded launch spec contradicts its record (cwd, profile, slot, or environment names)")
        if not launch_spec.program_matches(record.harness, cast("str | None", spec["executable"])):
            raise AgentDeliveryError(
                f"recorded program {spec['executable']!r} is not the {record.harness} harness, so it cannot be replayed"
            )
        environment = _spec_environment(manager, record, spec)
        # Declared settings apply at the next natural restart or restore
        # (#1928): rebuild the launch from the profile's current definition
        # instead of replaying the stored arguments forever.
        if record.profile is not None and native is None:
            native = _planned_native_session(record, planned)
        refresh = _profile_refresh(
            manager, record, None if native is None else native["value"])
        if refresh is not None:
            environment = refresh.environment
    else:
        extra = _extras(record, native["value"] if native is not None else planned)
        if record.profile is not None:
            root = configuration_root(record.cwd, manager.registry)
            _path, profiles = load_profiles(root)
            selected = profiles.get(record.profile)
            if selected is None:
                raise AgentDeliveryError("recorded launch profile is missing")
            _refuse_rust_only_launch(record, selected)
            if (selected.harness != record.harness or selected.mode != record.mode
                    or selected.model != record.model or selected.reasoning_effort != record.reasoning_effort
                    or selected.argv != extra):
                raise AgentDeliveryError("recorded launch profile policy changed (harness, mode, model, effort, or arguments)")
            environment = _relaunch_environment(record, selected)
        if not _environment_reconstructs(record, environment, sorted(record.environment_names)):
            raise AgentDeliveryError("recorded environment names cannot be reconstructed from the private launch profile")
    _req_registry, _req_profile, _req_profiles = required_env_for_launch(record.cwd, manager.registry, record.profile)
    check_required_env(record.harness, effective_environment(environment),
                       registry_required=_req_registry, profile=_req_profile, profiles=_req_profiles)
    if native is None:
        native = _planned_native_session(record, planned)
    arguments = _expected_arguments(record, native["value"])
    if refresh is not None:
        arguments = refresh.arguments
    # #1822: a relaunch from arguments with no bypass flag refuses, as a
    # start would; headless records are exempt (runner-mediated approvals).
    if record.mode == "interactive":
        label = f"profile {record.profile!r}" if record.profile else f"agent {record.name!r} launch"
        require_permission_bypass(label, record.harness, arguments)
    slot_command = relay_command = relay_executable = healed_slot_project = None
    if record.slot is not None:
        if record.slot_project is None or record.slot_isolation is None:
            raise AgentDeliveryError("recorded slot lacks its project or isolation policy")
        # Heal a self-referential recording (#1140): forcing the slot
        # directory as its own root reads its config copy and
        # double-nests, so retry unforced from the slot and record the
        # discovered holding root in the new generation.
        project, explicit = record.slot_project, True
        slot_dir = record.slot_path or record.cwd
        if str(Path(record.slot_project).resolve()) == str(Path(slot_dir).resolve()):
            discovered = discovered_slot_project(slot_dir)
            if discovered is not None:
                project, explicit, healed_slot_project = slot_dir, False, discovered
        slot_command, held_slot, isolation, cwd, eden_checkout, _slot_type = _slot_shell_command(record.slot, isolation=record.slot_isolation,
            project=project, explicit_project=explicit, registry=manager.registry,
            checkout_alias=record.slot_checkout_alias)
        # Root first (#3195 agentctl-eden-slot-launch review): an old
        # Eden record's cwd is its slot directory, so the mapping check
        # below would otherwise answer a root lane with the wrong
        # refusal and no remedy.
        if eden_checkout is not None and isolation == "root":
            raise AgentDeliveryError(
                "the recorded slot is an Eden slot under root isolation, which can't enter one (#3195); "
                f"stop it with `agentctl stop {record.name} --keep-slot` and start it again with "
                "cgroup or userns isolation")
        if (eden_checkout is not None and record.slot_path is None
                and str(Path(held_slot).resolve()) == record.cwd
                and str(Path(cwd).resolve()) != record.cwd):
            # A record from before an Eden lane worked in its checkout:
            # it recorded the slot directory beside the mount, and no
            # relaunch may quietly move the lane's cwd for it.
            raise AgentDeliveryError(
                "the recorded slot is an Eden slot from before #3195 agentctl-eden-slot-launch, so the "
                f"record works in its slot directory ({record.cwd}) instead of its checkout ({cwd}); "
                f"stop it with `agentctl stop {record.name} --keep-slot` and start it again with "
                f"--slot {record.slot}, which records the checkout and the slot path")
        if (str(Path(held_slot).resolve()) != str(Path(slot_dir).resolve())
                or str(Path(cwd).resolve()) != record.cwd or isolation != record.slot_isolation):
            raise AgentDeliveryError("recorded slot mapping or isolation changed")
        if eden_checkout is not None:
            # The recorded cwd already had to stand, but an alias can
            # stand empty while the mount behind it is dead.
            _existing_slot_directory(
                eden_checkout, "the Eden checkout",
                "; its mount is missing or dead, so restore the mount and retry")
        if isolation == "root":
            executable = manager.client._harness_executable(record.harness)
            relay_command, _held, relay_isolation, relay_cwd, _eden, _relay_type = _slot_shell_command(record.slot, isolation=isolation,
                project=project, explicit_project=explicit, command=(executable, *arguments),
                registry=manager.registry)
            if str(Path(relay_cwd).resolve()) != record.cwd or relay_isolation != isolation:
                raise AgentDeliveryError("recorded slot relay policy changed")
            slot_command, relay_executable = None, executable
    elif record.adapter == "herdr-relay":
        raise AgentDeliveryError("relay record lacks the slot boxing policy")
    project_workspace = manager._project_workspace()
    workspace = record.workspace_id
    if workspace is not None:
        try:
            label = manager.client.workspace_label(workspace)
            if project_workspace is not None and label != project_workspace:
                workspace = None
        except HerdrUnavailable as exc:
            if _missing_target(exc) != "workspace-missing":
                raise
            workspace = None
    recorded_label = None if spec is None else spec["workspace_label"]
    if workspace is None and project_workspace is None and isinstance(recorded_label, str):
        # Without project policy, return to the workspace the agent was launched or adopted in.
        workspace = manager.client.workspace_id_for_label(recorded_label)
    return _LaunchPolicy(native, arguments, environment, slot_command, relay_command, workspace, relay_executable,
        healed_slot_project,
        model=record.model if refresh is None else refresh.model,
        reasoning_effort=record.reasoning_effort if refresh is None else refresh.reasoning_effort,
        environment_names=tuple(record.environment_names) if refresh is None else refresh.environment_names)


def _old_process(record: AgentRecord) -> CustomProcessIdentity:
    identity = (record.harness_anchor if record.adapter in ("herdr", "herdr-foreign")
                # The wrapper records the harness process it spawned itself;
                # there is no pane pin, so no anchor rule gates this identity.
                else record.harness_identity if record.adapter == "harness-wrapper"
                else record.custom_process_identity)
    if identity is None:
        raise AgentDeliveryError("record lacks an independently pinned harness process; inspect it before replacing its generation")
    return identity


def _validate_census(panes: tuple[Pane, ...]) -> None:
    if (len({pane.pane_id for pane in panes}) != len(panes)
            or any(not value or "\0" in value for pane in panes for value in (pane.pane_id, pane.tab_id, pane.workspace_id))):
        raise AgentDeliveryError("revive pane census contains duplicate identities")


def _census(manager: ManagedAgents) -> tuple[Pane, ...]:
    panes = manager.client.panes()
    _validate_census(panes)
    return panes


def _journal_candidate_pane(manager: ManagedAgents, record: AgentRecord) -> str | None:
    """The staged candidate's pane while a revive journal for this name is open."""
    for journal in journals(manager):
        if journal["name"] != record.name:
            continue
        path = manager.registry / ".revives" / str(journal["old_token"]) / "new" / "agent.json"
        try:
            document = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            break
        pane = document.get("pane_id")
        if isinstance(pane, str):
            return pane
    # The candidate may already be published as the active record.
    try:
        active = AgentRecord.load(manager._directory(record.name) / "agent.json", record.name)
    except Exception:
        return None
    if active.token != record.token and active._unknown.get("revived_from") == record.token:
        return active.pane_id
    return None


def _journal_proof(manager: ManagedAgents, name: str) -> dict[str, object] | None:
    """The recorded proof of the open revive journal for ``name``."""
    for journal in journals(manager):
        if journal["name"] == name:
            return cast(dict[str, object], journal["proof"])
    return None


def _journal_recorded_gone_entry(manager: ManagedAgents, record: AgentRecord) -> bool:
    proof = _journal_proof(manager, record.name)
    return proof is not None and proof.get("gone_entry") is True


def _journal_gone_entry_applies(manager: ManagedAgents, record: AgentRecord) -> bool:
    """The journal recorded the old pane gone at preflight (#2662 review).

    After launch the name sits on this revive's candidate, so the entry can
    no longer prove itself by name. Re-prove by pane on every call: previous
    boot, the process lookup still answers pane_not_found, the old pane's
    census presentation is unchanged with no sibling in its tab, and the
    name now sits on this journal's candidate pane.
    """
    proof = _journal_proof(manager, record.name)
    if proof is None or proof.get("gone_entry") is not True:
        return False
    if not manager._previous_boot_proven_dead(record) or not record.pane_id:
        return False
    try:
        if not manager.client.pane_process_missing(record.pane_id):
            return False
    except Exception:
        return False
    candidate = _journal_candidate_pane(manager, record)
    try:
        named = manager.client.agent_pane(record.name)
    except Exception:
        return False
    if candidate is None or named != candidate:
        return False
    try:
        panes = _census(manager)
    except Exception:
        return False
    occupants = [pane for pane in panes if pane.tab_id == proof["tab_id"]]
    return (
        len(occupants) == 1
        and occupants[0].pane_id == record.pane_id
        and occupants[0].workspace_id == proof["workspace_id"]
    )


def _proof(
    manager: ManagedAgents, record: AgentRecord, planned: str | None = None,
) -> dict[str, object]:
    if planned is None:
        # An open journal already pinned the stale report it proved
        # (#1603 agentctl-orphaned-harness); only that exact report
        # verifies again, so completion never discovers a session.
        journal = _journal_proof(manager, record.name)
        reported = None if journal is None else journal.get("reported_session_value")
        planned = reported if isinstance(reported, str) else None
    # Previous-boot proof (#1944): boot change proves death; a missing pane
    # plus a stale Herdr agent object cannot block revive.
    if _journal_gone_entry_applies(manager, record):
        override, message = "applies", None
    else:
        override, message = manager._boot_override(record)
    if override == "refuse":
        candidate = _journal_candidate_pane(manager, record)
        try:
            named = manager.client.agent_pane(record.name)
        except Exception:
            named = None
        session = _recorded_revive_session(record)
        reports_session = False
        if named is not None and session is not None:
            try:
                reports_session = manager.client.pane_info(named).session_value == session
            except Exception:
                reports_session = False
        if (candidate is not None and named == candidate) or (reports_session and any(journal["name"] == record.name for journal in journals(manager))):
            override = "applies"  # this revive's own candidate holds the name (F1)
    if override == "refuse":
        raise AgentDeliveryError(message or "the recorded Herdr agent name points at a live pane")
    if override == "applies":
        # After launch the revive's own harness holds the session (item 1):
        # while a journal is open, the preflight scan is the holder proof.
        refusal = (None if any(journal["name"] == record.name for journal in journals(manager))
                   else manager._live_session_holder_refusal(record))
        if refusal is not None:
            raise AgentDeliveryError(refusal)
        if not record.pane_id or not record.tab_id or not record.workspace_id:
            raise AgentDeliveryError("record lacks its owned pane, tab, or workspace")
        # Keep the validated, repeated census (F4). A restored entry proved
        # gone (#2662) still sits in it: exactly that pane item, in its
        # recorded tab, is not an appearance. After launch the live proof
        # is gone with the name; the journal recorded it at preflight.
        gone_entry = manager._recorded_pane_gone_entry(record) or _journal_recorded_gone_entry(manager, record)
        for panes in (_census(manager), _census(manager)):
            if any(
                (pane.pane_id == record.pane_id or pane.tab_id == record.tab_id)
                and not (gone_entry and pane.pane_id == record.pane_id and pane.tab_id == record.tab_id)
                for pane in panes
            ):
                raise AgentDeliveryError("recorded presentation changed during the missing-pane proof")
        return {
            "kind": "missing", "pane_id": record.pane_id, "tab_id": record.tab_id,
            "workspace_id": record.workspace_id, "cwd": record.cwd, "terminal_id": None,
            "reported_agent": None, "reported_session_agent": None, "reported_session_value": None,
            "shell": None, "shell_executable": None, "gone_entry": gone_entry,
        }
    if manager.client.process_liveness(_old_process(record)) != "dead":
        raise AgentDeliveryError(f"recorded harness is still alive or its process death cannot be proved; a missing pane in the current boot is not proof of death — remedy: retire this generation with `agentctl stop {record.name} --retire-dead-native --expected-token {token_marker(record.token)} --expected-record-sha256 <sha256-of-agent.json>` once its harness process is gone, then start a fresh agent")
    if not record.pane_id or not record.tab_id or not record.workspace_id:
        raise AgentDeliveryError("record lacks its owned pane, tab, or workspace")
    panes = _census(manager)
    matches = [pane for pane in panes if pane.pane_id == record.pane_id]
    result: dict[str, object] = {
        "kind": "missing", "pane_id": record.pane_id, "tab_id": record.tab_id,
        "workspace_id": record.workspace_id, "cwd": record.cwd, "terminal_id": None,
        "reported_agent": None, "reported_session_agent": None, "reported_session_value": None,
        "shell": None, "shell_executable": None, "gone_entry": False,
    }
    if not matches:
        if any(pane.tab_id == record.tab_id for pane in panes):
            raise AgentDeliveryError("recorded tab contains a different pane")
        try:
            manager.client.pane_info(record.pane_id)
        except HerdrUnavailable as exc:
            if _missing_target(exc) not in ("pane-missing", "workspace-missing", "tab-missing"):
                raise
        else:
            raise AgentDeliveryError("missing pane census conflicts with the pane probe")
        if any(pane.pane_id == record.pane_id or pane.tab_id == record.tab_id for pane in _census(manager)):
            raise AgentDeliveryError("recorded presentation changed during the missing-pane proof")
        return result
    proof = manager._dead_pane_proof(
        record, operation="revive", allow_reported_dead=True, planned_session=planned)
    _census(manager)
    if manager.client.process_liveness(_old_process(record)) != "dead":
        raise AgentDeliveryError("harness process death changed during revive proof")
    owner = manager._claim_owner(record.pane_id, proof.info.terminal_id, exclude=record.name)
    if owner is not None:
        raise AgentDeliveryError(f"revive pane is claimed by {owner!r}")
    result.update({
        "kind": "idle_shell", "terminal_id": proof.info.terminal_id,
        "reported_agent": proof.info.agent, "reported_session_agent": proof.info.session_agent,
        "reported_session_value": proof.info.session_value, "shell": asdict(proof.shell.identity),
        "shell_executable": proof.shell.executable_path,
    })
    return result


def _name_available(manager: ManagedAgents, record: AgentRecord, conversation: str) -> None:
    # Previous-boot proof (#1944): ignore a stale-only Herdr agent object
    # (Herdr offers no agent-object deletion) when the recorded pane is gone.
    override, message = manager._boot_override(record)
    if override == "refuse":
        candidate = _journal_candidate_pane(manager, record)
        try:
            named = manager.client.agent_pane(record.name)
        except Exception:
            named = None
        session = _recorded_revive_session(record)
        reports_session = False
        if named is not None and session is not None:
            try:
                reports_session = manager.client.pane_info(named).session_value == session
            except Exception:
                reports_session = False
        if (candidate is not None and named == candidate) or (reports_session and any(journal["name"] == record.name for journal in journals(manager))):
            override = "applies"  # this revive's own candidate holds the name (F1)
    if override == "refuse":
        raise AgentDeliveryError(message or "the recorded Herdr agent name points at a live pane")
    if override == "applies":
        owner = manager._identity_owner(record.harness, conversation, exclude=record.name)
        if owner is not None:
            raise AgentDeliveryError(f"native conversation is already registered as {owner.name!r}")
        return
    try:
        pane = manager.client.agent_pane(record.name)
    except HerdrUnavailable as exc:
        if herdr_error_code(str(exc)) not in ("agent_not_found", "pane_not_found", "workspace_not_found"):
            raise
    else:
        if pane != record.pane_id:
            raise AgentDeliveryError("managed name points to a different live presentation")
    owner = manager._identity_owner(record.harness, conversation, exclude=record.name)
    if owner is not None:
        raise AgentDeliveryError(f"native conversation is already registered as {owner.name!r}")


def _candidate_native_session(candidate: AgentRecord) -> dict[str, str] | None:
    """A launched candidate's structured pin (#1603
    agentctl-orphaned-harness), as in the Rust edition: its top
    field as recorded, else its asserted ``resume``. Those are the
    copies candidate verification checks; its spec is not, and the
    old record cannot say where the candidate's session came from,
    so no source is inferred from either."""
    if candidate.native_session is not None:
        return dict(candidate.native_session)
    if candidate.resume is not None:
        return _native_session(candidate.harness, candidate.resume, "asserted")
    return None


def _plan(
    record: AgentRecord, action: str, reason: str | None,
    pinned: dict[str, str] | None = None,
) -> dict[str, object]:
    # A structured session a policy or a launched candidate already
    # chose wins over the top field (#1603 agentctl-orphaned-harness),
    # source included: it may be discovered, named only in the spec,
    # or the candidate's, while the top field is absent or names what
    # a pending journal replaced. Inferring the source here from the
    # id upgraded a sole reported session and downgraded an asserted
    # candidate. Without a pin the row names only what the record
    # itself names, the top field or its resume, reported or spec
    # fallback, so a dry run never discovers a session for the
    # document alone. This edition has no fresh or auto-fresh plan,
    # so no pin is ephemeral.
    native = dict(pinned) if pinned is not None else _record_native_session(record)
    return {"name": record.name, "token": record.token, "harness": record.harness, "profile": record.profile,
        "model": record.model, "cwd": record.cwd, "slot": record.slot, "native_session": native,
        "action": action, "reason": reason}


def _live_slot_owner(manager: ManagedAgents, record: AgentRecord) -> object | None:
    """Slot ownership for a live-skip plan (#1130 restore-slot-rebind): read
    the slot's status row and ask whether wrkslots judges the pinned live
    harness its live owner generation, since a reused pid matches a dead
    owner exactly. ``None`` when the record names no slot; otherwise
    ``"already-owned"`` when it does, or ``{"owed": ...}`` with the rebind
    remedy. This never transfers over a live harness — only the publish path,
    behind its death proof, rebinds — and a status read mutates nothing, so
    an already-owned slot needs no new write.
    """
    slot = record.slot
    if slot is None:
        return None

    def owed(reason: str) -> dict[str, object]:
        return {"owed": f"{reason}; run `agentctl rebind-slot {record.name}`"}

    identity = record.harness_identity or record.custom_process_identity
    if identity is None:
        return owed(f"slot {slot} ownership is unverified: the live harness has no pinned process")
    project = record.slot_project
    if project is None:
        return owed(f"slot {slot} ownership is unverified: the record names no slot project")
    executable = wrkslots_executable(manager.registry)
    if not executable:
        return owed(f"slot {slot} ownership is unverified: no wrkslots found")
    try:
        # The bind loops' wait and retries (#786, #1604), as Rust's slot_row.
        listed = _bind_command(
            [executable, "--project-root", project, "--wait-lock", "30",
             "status", "--slot", slot, "--format", "json"], project,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return owed(f"slot {slot} ownership is unverified: wrkslots status failed: {exc}")
    if listed.returncode != 0:
        return owed(f"slot {slot} ownership is unverified: wrkslots status failed: {listed.stderr.strip()}")
    try:
        document = json.loads(listed.stdout)
        row = next(item for item in document["active"] if item.get("slot") == slot)
    except (ValueError, KeyError, TypeError, StopIteration, AttributeError):
        return owed(f"slot {slot} ownership is unverified: slot {slot} is not active")
    owner = row.get("owner")
    owner_pid = owner.get("pid") if isinstance(owner, dict) else None
    # Wrkslots judged the whole recorded generation (boot, start ticks,
    # machine, a zombie awaiting reaping) to answer owner_state, so a
    # pid match beside anything but "live" is a reused pid or an
    # unjudged row, and a row with no state proves nothing (#3328 review).
    if owner_pid == identity.pid and row.get("owner_state") == "live":
        return "already-owned"
    if owner_pid == identity.pid:
        state = row.get("owner_state")
        shown_state = state if isinstance(state, str) else "missing"
        return owed(
            f"slot {slot} still names pid {identity.pid}, but wrkslots doesn't judge that owner "
            f"generation live (owner_state {shown_state}), so the pid match alone doesn't prove "
            "the live harness owns it")
    shown = f"pid {owner_pid}" if isinstance(owner_pid, int) else "no process"
    return owed(f"slot {slot} is owned by {shown}, not by the live harness pid {identity.pid}")


def _pending_old(manager: ManagedAgents, journal: dict[str, object]) -> AgentRecord | None:
    """A journal's old generation where it stands now, else None. The
    coordination refusal asks before completion touches anything; a
    record nobody can read is completion's own error to report, in
    its own words, rather than a second guess here."""
    name = cast(str, journal["name"])
    _operation, _candidate, archived = _paths(manager, journal)
    path = archived if os.path.lexists(archived) else manager._directory(name)
    try:
        record, _content, _held = _read_record(
            manager, path, name, identity=_identity(journal, "old"))
    except Exception:
        return None
    return record if record.token == journal["old_token"] else None


def plan(manager: ManagedAgents, name: str, *, expected_token: str | None = None) -> dict[str, object]:
    """Inspect one generation's recovery eligibility without changing state."""
    _name(name)
    pending = [journal for journal in journals(manager) if journal["name"] == name]
    if pending:
        journal = pending[0]
        _operation, _candidate, archived = _paths(manager, journal)
        path = manager._directory(name)
        if os.path.lexists(archived):
            path = archived
        record, old_content, _held = _read_record(manager, path, name, identity=_identity(journal, "old"))
        if record.token != journal["old_token"]:
            raise AgentDeliveryError("old revive generation changed")
        if expected_token is not None and not token_matches(expected_token, str(journal["old_token"])):
            raise AgentDeliveryError("revive token changed before this operation")
        # A plan that could promise a recovery asks the same
        # neighbour fence the real completion binds under its
        # locks, as a snapshot and in the real command's order:
        # a rename or restart journal, a departure for the pinned
        # token, and malformed markers each block the row rather
        # than leaving the editions to answer a dry run
        # differently. Rust's dry pending branch fences strangers
        # the same way, its own revive journal exempted.
        try:
            manager._refuse_revive_neighbours(name, str(journal["old_token"]))
        except AgentDeliveryError as exc:
            result = _plan(record, "blocked", str(exc))
            result["transaction_phase"] = journal["phase"]
            return result
        # A journal doesn't make the tree this edition's to settle:
        # completing it here would publish a candidate whose carried
        # edge, stamp, or reports nobody rejudged.
        refusal = manager._coordination_refusal("revive", record.to_document())
        if refusal is not None:
            result = _plan(record, "blocked", refusal)
            result["transaction_phase"] = journal["phase"]
            return result
        try:
            if _digest(old_content) not in (journal["old_record_sha256"], journal["stopped_record_sha256"]):
                raise AgentDeliveryError("old revive record bytes changed")
            if path == archived and (record.lifecycle != "stopped"
                                     or _digest(old_content) != journal["stopped_record_sha256"]):
                raise AgentDeliveryError("archived revive generation lacks the prepared stopped record")
            original = copy.copy(record)
            original.lifecycle = "running"
            _prepared_stopped(manager, journal, original)
            published = not os.path.lexists(_candidate)
            candidate, ready_content, _held = _read_record(manager, manager._directory(name) if published else _candidate,
                name, identity=_identity(journal, "new"))
            if candidate.token != journal["new_token"]:
                raise AgentDeliveryError("revive candidate token changed")
            if journal["ready_record_sha256"] is not None and _digest(ready_content) != journal["ready_record_sha256"]:
                raise AgentDeliveryError("ready revive record bytes changed")
            if published:
                if journal["ready_record_sha256"] is None:
                    raise AgentDeliveryError("published candidate lacks durable ready evidence")
            else:
                prospective = copy.copy(candidate)
                if prospective.lifecycle in ("starting", "launch_failed") and journal["phase"] == "launching":
                    prospective.lifecycle, prospective.error = "running", None
                try:
                    _ready(manager, prospective, original, cast(dict[str, object], journal["proof"]))
                except HerdrRunError as exc:
                    raise AgentDeliveryError(
                        f"retained revive candidate cannot be verified: {exc}; inspect {display_token_shapes(str(_candidate / 'agent.json'))} "
                        "and its recorded terminal; no automatic relaunch"
                    ) from exc
            current = _proof(manager, original)
            if current != journal["proof"] and not (published and current["kind"] == "missing"):
                raise AgentDeliveryError("stale revive presentation changed")
            result = _plan(record, "recover", "incomplete revive transaction; rerun the same command",
                           _candidate_native_session(candidate))
        except (HerdrRunError, OSError, ValueError) as exc:
            result = _plan(record, "blocked", str(exc))
        result["transaction_phase"] = journal["phase"]
        _note_owed_switch_journal(manager, record, result)
        return result
    _refuse_absent(manager, name)
    record, content, identity = _read_record(manager, manager._directory(name), name)
    if expected_token is not None and not token_matches(expected_token, record.token):
        raise AgentDeliveryError("agent was replaced before revive")
    try:
        # As in Rust: a live skip doesn't make an owed handoff a
        # row `revive --all` may walk past.
        if (refusal := _switch_journal_refusal(manager, record)) is not None:
            return _plan(record, "blocked", f"{refusal}; nothing was changed")
        if record.lifecycle != "running":
            return _plan(record, "skip", "record lifecycle is not running")
        if manager.client.process_liveness(_old_process(record)) == "alive":
            skipped = _plan(record, "skip", "recorded harness is still alive")
            slot_owner = _live_slot_owner(manager, record)
            if slot_owner is not None:
                skipped["slot_owner"] = slot_owner
            return skipped
        # After the skips, so `--all` doesn't call every live
        # coordinated lane blocked when there's nothing to revive,
        # the remaining journals this route doesn't own block the
        # row in the real command's own words and order: a pending
        # rename first, then the journal pin (an ordinary restart
        # journal here, since a switch or replace already blocked
        # the row above and this branch has no revive journal of
        # its own). Rust fences strangers at exactly this point
        # too, after its skips and before its preflight. The except below
        # turns each refusal, an unreadable journal included,
        # into the blocked row; a departure still reaches the
        # coordination refusal, which names the Rust command.
        manager._refuse_pending_rename(name)
        manager._refuse_journal_pin("revive", name)
        refusal = manager._coordination_refusal("revive", record.to_document())
        if refusal is not None:
            return _plan(record, "blocked", refusal)
        policy = _policy(manager, record)
        _name_available(manager, record, policy.conversation)
        _proof(manager, record, policy.conversation)
        destination = manager.registry / "archive" / f"{record.name}-{record.token}"
        if os.path.lexists(destination):
            raise AgentDeliveryError("revive archive destination already exists")
        _read_record(manager, manager._directory(name), name, identity=identity, digest=_digest(content))
        result = _plan(record, "revive", None, policy.native_session)
        result["workspace_id"] = policy.workspace_id
        refresh = _profile_refresh(manager, record, policy.conversation)
        if refresh is not None and refresh.fields:
            result["profile_refresh"] = {"fields": refresh.fields, "flags": refresh.flags}
        return result
    except (HerdrRunError, OSError, ValueError) as exc:
        return _plan(record, "blocked", str(exc))


def _write_journal(manager: ManagedAgents, journal: dict[str, object]) -> None:
    directory = manager.registry / ".revives"
    with manager._pinned_parent_directory(directory, label="revive journal directory") as parent:
        pinned = _PinnedAgentDirectory(cast(str, journal["name"]), directory, parent.descriptor, parent.device, parent.inode)
        manager._atomic_snapshot_bytes(pinned, agent._json_text(journal).encode("utf-8"), name=f"{journal['old_token']}.json")
        manager._verify_pinned_parent_directory(parent, label="revive journal directory")


def _new_candidate(old: AgentRecord, token: str, policy: _LaunchPolicy) -> AgentRecord:
    conversation = policy.conversation
    slot_project = policy.healed_slot_project or old.slot_project
    # #2838: no previous generation's resolved model survives the
    # relaunch; launch capture reads the harness's own record again.
    candidate = replace(old, resolved_model=None, token=token, created_at=time.time(), lifecycle="starting",
        slot_project=slot_project,
        adapter=_revived_adapter(old),
        model=policy.model, reasoning_effort=policy.reasoning_effort,
        environment_names=list(policy.environment_names),
        resume=conversation, arguments=list(policy.arguments), native_session=_native_session(old.harness, conversation, "asserted"),
        workspace_id=None, tab_id=None, pane_id=None, session_agent=None, session_value=None,
        terminal_id=None, harness_identity=None, anchor_rule=None, custom_process_identity=None, foreign_shell_identity=None,
        pane_reported_by_agentctl=False, startup_warning=None, effective_reasoning_effort=None, error=None, runtime_home=None,
        goal_delivery=None, goal_message_id=None, goal_messages={}, goal_session_id=None, goal_command=None)
    candidate._unknown = copy.deepcopy(old._unknown)
    # A nested row keeps its marker in extensions, which the flat
    # candidate wouldn't otherwise carry; a valid marker is the one
    # coordination field a revive here may keep, and losing it would
    # leave the revived lane free-floating.
    marker = ManagedAgents._record_field(old.to_document(), "unowned")
    if _has_unowned_marker(marker):
        candidate._unknown["unowned"] = copy.deepcopy(marker)
    # A mark never reaches a candidate here, since _policy refuses
    # one; dropping it anyway keeps a future policy from handing
    # the next generation a mark its own revive would refuse, as
    # the Rust candidate drops it.
    candidate._unknown.pop("fresh_revive", None)
    candidate._unknown["revived_from"] = old.token
    previous = old.launch_spec
    _spec = launch_spec.build(
        source="revive", captured_at=candidate.created_at, harness=old.harness,
        executable=policy.relay_executable, argv=policy.arguments, cwd=old.cwd, profile=old.profile,
        environment_names=candidate.environment_names, slot=old.slot, slot_project=slot_project,
        slot_isolation=old.slot_isolation,
        # Both new fields ride along (#3195 agentctl-eden-slot-launch
        # review): the record keeps them through replace(), so a spec
        # without them contradicted its own generation and no lane
        # revived twice, Git slots included.
        slot_path=old.slot_path, slot_checkout_alias=old.slot_checkout_alias,
        workspace_label=None if previous is None else cast("str | None", previous["workspace_label"]),
        native_session=(conversation, "asserted"),
    )
    if old.args_override is not None:
        _spec["schema"] = launch_spec.SCHEMA_SET
    candidate.set_launch_spec(_spec)
    candidate._nested_storage = None
    candidate._session_source = None
    return candidate


def _slot_project_matches(candidate: AgentRecord, old: AgentRecord) -> bool:
    """The candidate's slot project is the old one's, or the discovered root
    healing a self-referential recording (#1140)."""
    if candidate.slot_project == old.slot_project:
        return True
    # The slot directory decides, as in _policy: an Eden cwd is the
    # mount outside the slot (#3195 agentctl-eden-slot-launch), so
    # comparing against it never recognised the heal it verified.
    slot_dir = old.slot_path or old.cwd
    if old.slot_project is None or str(Path(old.slot_project).resolve()) != str(Path(slot_dir).resolve()):
        return False
    return candidate.slot_project == discovered_slot_project(slot_dir)


def _same_policy(candidate: AgentRecord, old: AgentRecord,
                 refresh: _ProfileRefresh | None = None) -> bool:
    # A candidate launched by a refreshing revive carries the profile's
    # current policy, not the old generation's (#1928). An in-flight
    # journal also finishes against its own recorded launch spec
    # (#1992): either generation's policy verifies. The candidate is
    # the durable pin for a discovered conversation (#1603
    # agentctl-orphaned-harness): a recorded old conversation still
    # decides first, but verification never discovers another.
    pinned = _recorded_revive_session(candidate)
    if refresh is not None and _same_policy_recorded(candidate, old, None, pinned):
        return True
    return _same_policy_recorded(candidate, old, refresh, pinned)


def _same_policy_recorded(candidate: AgentRecord, old: AgentRecord,
                          refresh: _ProfileRefresh | None = None,
                          pinned: str | None = None) -> bool:
    if (candidate.name != old.name
            or candidate.token == old.token or candidate.harness != old.harness
            or candidate.cwd != old.cwd or candidate.adapter != _revived_adapter(old)
            or candidate.mode != old.mode or candidate.backend != old.backend
            or candidate.model != (old.model if refresh is None else refresh.model)
            or candidate.profile != old.profile
            or candidate.reasoning_effort != (old.reasoning_effort if refresh is None else refresh.reasoning_effort)
            or candidate.environment_names != (list(old.environment_names) if refresh is None else list(refresh.environment_names))
            or candidate.slot != old.slot or not _slot_project_matches(candidate, old)
            or candidate.slot_isolation != old.slot_isolation
            or candidate.slot_path != old.slot_path
            or candidate.slot_checkout_alias != old.slot_checkout_alias
            or candidate.paused != old.paused):
        return False
    conversation = _revive_conversation(old, pinned)
    if candidate.resume != conversation or _conversation(candidate) != conversation:
        return False
    # Candidate verification only (#2838): a candidate journalled before
    # a recorded model override was applied to the revive vector
    # carries the recorded vector alone, and finishing its journal
    # must not strand it. A fresh revive launches the override vector
    # only, through _policy, and no other arguments verify.
    allowed = ((refresh.arguments,) if refresh is not None
               else (_recorded_arguments(old, conversation), _expected_arguments(old, conversation)))
    return tuple(candidate.arguments) in allowed


class _SessionCensusClient:
    """Exclude one proven dead presentation only during revive verification."""

    def __init__(self, manager: ManagedAgents, old: AgentRecord, proof: dict[str, object]) -> None:
        self.manager, self.old, self.proof = manager, old, proof

    def __getattr__(self, name: str) -> object:
        return cast(object, getattr(self.manager.client, name))

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        """Keep the dead generation proof around each candidate identity probe."""
        if pane_id == self.proof["pane_id"]:
            raise AgentDeliveryError("revive verification cannot target the retired presentation")
        if _proof(self.manager, self.old) != self.proof:
            raise AgentDeliveryError("dead presentation changed before revive identity probe")
        info = self.manager.client.pane_info(pane_id)
        if _proof(self.manager, self.old) != self.proof:
            raise AgentDeliveryError("dead presentation changed during revive identity probe")
        return info

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        """Return a census excluding only the journal-bound dead presentation."""
        if _proof(self.manager, self.old) != self.proof:
            raise AgentDeliveryError("dead presentation changed before revive session census")
        panes = self.manager.client.panes() if workspace_id is None else self.manager.client.panes(workspace_id)
        if _proof(self.manager, self.old) != self.proof:
            raise AgentDeliveryError("dead presentation changed during revive session census")
        _validate_census(panes)
        old = [pane for pane in panes if pane.pane_id == self.proof["pane_id"]]
        if (not old and workspace_id in (None, self.proof["workspace_id"])
                or old and (old[0].tab_id != self.proof["tab_id"]
                            or old[0].workspace_id != self.proof["workspace_id"])):
            raise AgentDeliveryError("excluded dead presentation changed in revive session census")
        return tuple(pane for pane in panes if pane.pane_id != self.proof["pane_id"])


def _candidate_manager(manager: ManagedAgents, old: AgentRecord, proof: dict[str, object]) -> ManagedAgents:
    if proof["reported_session_value"] is None:
        return manager
    candidate_manager = copy.copy(manager)
    candidate_manager.client = cast(HerdrClient, _SessionCensusClient(manager, old, proof))
    return candidate_manager


def _answer_candidate_hooks_trust(
    manager: ManagedAgents, candidate: AgentRecord, pane_id: str,
) -> None:
    """Clear a Muse candidate's plugin-hooks trust dialog (#1932).

    Called only after the candidate's target and pane have been
    verified as the candidate's own, so keys never land in a pane that
    merely sits where the candidate's used to. A candidate launched
    before this answer existed can sit at the dialog while its record
    is otherwise ready; answer per the registry's policy and let the
    caller re-verify. Only the exact dialog is answered.
    """
    if candidate.harness != "muse" or candidate.adapter == "herdr-foreign":
        return
    answer = getattr(manager.client, "answer_hooks_trust_dialog", None)
    read = getattr(manager.client, "read", None)
    if answer is None or read is None:
        return
    screen = read(pane_id, source="visible", lines=200)
    if not muse_hooks_trust_dialog(screen):
        return
    decision, source = hooks_trust_policy(candidate.cwd, manager.registry, candidate.profile)
    count = answer(
        pane_id, decision, deadline=time.monotonic() + 30.0,
    )
    if count is not None:
        verb = "trusted all hooks" if decision == "trust" else "declined hook trust"
        print(
            f"agentctl: {candidate.name}: {verb} ({count} hooks) per {source}",
            file=sys.stderr,
        )


def _ready(manager: ManagedAgents, candidate: AgentRecord, old: AgentRecord, proof: dict[str, object]) -> None:
    if (candidate.lifecycle != "running" or not _same_policy(candidate, old, _profile_refresh(manager, old, _recorded_revive_session(candidate)))
            or candidate.terminal_id is None or (candidate.harness_anchor is None if candidate.adapter == "herdr"
                                               else candidate.custom_process_identity is None)):
        raise AgentDeliveryError("revive candidate lacks the recorded policy or independent runtime anchors")
    verifier = _candidate_manager(manager, old, proof)
    info = agent.resolve_target(verifier.client, manager._target(candidate))
    verifier._checked(candidate)
    # The pane is proven the candidate's own above; only now may keys
    # be sent to it (#1932).
    _answer_candidate_hooks_trust(manager, candidate, info.pane_id)


def _prepared_stopped(manager: ManagedAgents, journal: dict[str, object], old: AgentRecord) -> bytes:
    operation, _candidate, _archive = _paths(manager, journal)
    with manager._pinned_parent_directory(operation, label="revive operation") as parent:
        pinned = _PinnedAgentDirectory(old.name, operation, parent.descriptor, parent.device, parent.inode)
        content = manager._record_bytes(pinned, file_name="stopped.json")
    value: object = json.loads(content)
    stopped = AgentRecord._from_value(value, operation / "stopped.json", old.name)
    expected = old.to_document()
    expected["lifecycle"] = "stopped"
    if stopped.to_document() != expected:
        raise AgentDeliveryError("prepared stopped record differs from the old generation")
    if len(content) > _MAX_AGENT_RECORD_BYTES or _digest(content) != journal["stopped_record_sha256"]:
        raise AgentDeliveryError("prepared stopped bytes changed")
    return content


def _identity(journal: dict[str, object], prefix: str) -> tuple[int | None, int]:
    # Journal boundary (#952): the recorded device is deliberately dropped;
    # see _identity_matches. The field stays in the journal for schema
    # compatibility with the Rust edition, which writes and validates it.
    return None, cast(int, journal[f"{prefix}_directory_inode"])


#: What the owning rerun's result says when a replace that began
#: under an older agentctl can't be given a barrier any more,
#: because its brief -- which carried no orientation -- has
#: already been delivered. The prompt that proves that lives in
#: the restart journal, and a journal standing at the neighbour
#: fence refuses this edition's completion, so a public Python
#: revive doesn't name this gap; the Rust rerun does. The harness
#: matrix has to say the same thing in prose.
_LEGACY_REPLACE_ORIENTATION_GAP = (
    "this replace began under an older agentctl whose first prompt carried no orientation, "
    "and that brief had already been delivered when its journal was finished, so the fresh "
    "conversation finished untaught; no barrier can be put in front of a delivered prompt, "
    "and the lane should run `agentctl orientation` itself before its verdicts are relied on")


def _fresh_mark(record: AgentRecord) -> dict[str, object] | None:
    """The record's explicit fresh-revive mark, when it carries one."""
    marker = record._unknown.get("fresh_revive")
    if (isinstance(marker, dict) and marker.get("schema") == "agentctl-fresh-revive/v1"
            and isinstance(marker.get("session"), str) and marker["session"]
            and "\0" not in cast(str, marker["session"])):
        return cast(dict[str, object], marker)
    return None


def _fresh_start(
        journal: dict[str, object], old: AgentRecord,
        candidate: AgentRecord | None = None) -> dict[str, object] | None:
    """The fresh conversation this journal starts, when it starts one.

    The journal's own ``fresh`` field decides, since only it knows
    an auto-fresh attempt and the reason a replace suppressed the
    generic teaching for. A journal an older build wrote has no
    such field, and its stopped record's explicit mark answers
    instead; only an old auto-fresh attempt stays unrecognised.
    This edition used to keep and ignore the field, so a Rust crash
    after publication let it delete the journal and drain the old
    queue into an untaught conversation.

    The candidate still has to agree with the mark. An older Rust
    candidate really did start on it, while a journal this edition
    wrote before it learned to refuse a mark resumed the old
    conversation, and teaching that lane as fresh would supersede
    its queue. An asserted selector naming another conversation is
    the proof either way; a fresh harness that mints its own ids
    asserts nothing, so its observed session still counts.
    """
    fresh = journal.get("fresh")
    if isinstance(fresh, dict) and isinstance(fresh.get("session"), str) and fresh["session"]:
        return cast(dict[str, object], fresh)
    marker = _fresh_mark(old)
    if marker is None:
        return None
    if candidate is not None:
        native = candidate.native_session
        asserted = (
            native.get("value") if native is not None and native.get("source") == "asserted"
            else candidate.resume if native is None else None)
        if asserted is not None and asserted != marker["session"]:
            return None
    return {"session": marker["session"], "reason": marker.get("reason") or "",
            "brief_id": marker.get("brief_id")}


def _switch_journal(manager: ManagedAgents, name: str) -> dict[str, object] | None:
    """A switch or replace journal for ``name``, wherever it stands.

    Discovery only, never a fence: this reader skips what it can't
    parse and takes the first match it finds, so a caller that
    refuses or reports on its answer asks the strict restart
    reader first. The replace queue work is the one other caller,
    and the neighbour fence has already refused any restart
    journal that stood beside that revive before it runs, so a
    match there isn't an owned pair this edition may finish.
    """
    directory = manager.registry / ".restarts"
    if not directory.is_dir():
        return None
    for path in sorted(directory.glob("*.json")):
        try:
            document = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if not isinstance(document, dict) or "harness_switch" not in document:
            continue
        replace = document.get("replace")
        if document.get("name") == name or (
                isinstance(replace, dict) and replace.get("new_name") == name):
            return cast(dict[str, object], document)
    return None


def _switch_journal_what(document: dict[str, object]) -> tuple[str, str]:
    """What the journal is, and the verb this edition hasn't got."""
    if isinstance(document.get("replace"), dict):
        return "replace", "replace"
    switch = document.get("harness_switch")
    harness = switch.get("harness") if isinstance(switch, dict) else None
    return (f"harness switch to {harness if isinstance(harness, str) and harness else 'another harness'}",
            "harness switch")


def _switch_journal_rerun(record: AgentRecord, document: dict[str, object]) -> str:
    """The Rust rerun that finishes one standing journal.

    This edition has neither verb, so its refusals name the
    edition and the command that actually works, escape included,
    rather than telling the operator to rerun something it will
    only refuse again. The command names the journal's own lane:
    where the refused name is only a replace's `new_name`, a rerun
    of that name finds no record, and this record's token marker
    isn't the source lane's to expect either.
    """
    source = document.get("name")
    lane = source if isinstance(source, str) and source else record.name
    if isinstance(document.get("replace"), dict):
        return (f"rerun `agentctl replace {lane}` with the same brief in the Rust "
                "edition (add --brief-inspected after inspecting the pane if its "
                "teaching or brief was cancelled, failed or lost)")
    switch = document.get("harness_switch")
    profile = switch.get("profile") if isinstance(switch, dict) else None
    # One plain shell word, on the Rust printed-word terms: a
    # profile carrying spaces or quoting isn't a command this
    # refusal may print.
    if isinstance(profile, str) and re.fullmatch(r"[A-Za-z0-9._-]+", profile):
        expected = (f" --expected-token {token_marker(record.token)}"
                    if lane == record.name else "")
        return (f"rerun `agentctl restart {lane} --switch-profile {profile}"
                f"{expected}` in the Rust edition "
                "(add --orientation-inspected after inspecting the pane if its "
                "teaching was cancelled, failed or lost)")
    return ("rerun that harness switch in the Rust edition (add "
            "--orientation-inspected after inspecting the pane if its teaching "
            "was cancelled, failed or lost)")


def _standing_switch_journals(
        manager: ManagedAgents, name: str) -> list[dict[str, object]]:
    """Every switch or replace journal the strict reader pins on ``name``.

    The strict reader decides the whole set, malformed journals
    included, because it raises on a document nobody can say which
    record it pins. Loose discovery took the first match in
    filename order, so an owed journal and a superseded copy
    together produced whichever sorted first and hid the other.
    An ordinary restart journal answers nothing here and keeps the
    strict pin's own words at the caller's fence.
    """
    return [journal.document for journal in manager._restart_journals()
            if name in journal.names
            and isinstance(journal.document.get("harness_switch"), dict)]


def _switch_journal_refusal(
        manager: ManagedAgents, record: AgentRecord,
        action: str = "revive or restart it") -> str | None:
    documents = _standing_switch_journals(manager, record.name)
    if not documents:
        return None
    reasons = []
    for document in documents:
        what, verb = _switch_journal_what(document)
        source = document.get("name")
        sources = [source if isinstance(source, str) and source else record.name]
        # The named rerun and the retirement remedy both belong here.
        # This edition has no token lineage, so it can't tell the owed
        # journal the rerun finishes from a superseded copy a Rust
        # owner route would retire, and saying only one of them sends
        # half the operators to a command that can't help.
        reasons.append(
            f"agent {record.name!r} carries a pending restart journal, an "
            f"interrupted {what}, so the handoff is still owed if that "
            f"journal is the operation's own, and this edition has no {verb}; "
            f"{_switch_journal_rerun(record, document)}; "
            f"{_rust_loser_remedy(sources)}; this edition "
            f"won't {action} meanwhile")
    return "; also ".join(reasons)


def _note_owed_switch_journal(
        manager: ManagedAgents, record: AgentRecord, result: dict[str, object]) -> None:
    """Name a handoff journal still standing beside a result, if one does.

    A pending revive beside a restart journal refuses at the
    neighbour fence, so this isn't the exception that lets one
    finish; it's the snapshot's honesty where a journal stands
    by the time a plan or a result is worded. A journal nobody
    can read leaves no note rather than failing work that already
    landed, since the strict fences refuse it by name. The note
    carries the refusal's conditional remedy too, because this
    edition can't tell an owed journal from a superseded copy and
    a bare "still owed" would call the copy work no rerun finishes.
    """
    try:
        documents = _standing_switch_journals(manager, record.name)
    except AgentDeliveryError:
        return
    for document in documents:
        what, _verb = _switch_journal_what(document)
        source = document.get("name")
        sources = [source if isinstance(source, str) and source else record.name]
        note = (f"its interrupted {what} journal still stands, so the handoff is "
                f"still owed if that journal is the operation's own: "
                f"{_switch_journal_rerun(record, document)}; "
                f"{_rust_loser_remedy(sources)}")
        notes = result.get("notes")
        if isinstance(notes, list):
            notes.append(note)
        else:
            result["notes"] = [note]

def _brief_carries_orientation(prompt: str) -> bool:
    """Whether a journalled first prompt carries the orientation.

    The composition puts it before the handoff and task headings,
    and an older build went straight from the preamble to a
    heading, so the head's closing line decides. The brief's own
    text sits below a heading and can't fake it.
    """
    return prompt.split("\n\n## ", 1)[0].endswith("Run agentctl orientation to read this again.")


def _standing_item(queue: Path, identifier: str) -> tuple[str, dict[str, object], Path] | None:
    """Where one queue id stands, with its document and path.

    An acknowledged failure lives in a dated archive the phase scan
    doesn't read, but the receipt finds it, and treating it as
    absent would queue a second copy of a prompt an operator has
    already judged.
    """
    if agent._MESSAGE_ID.fullmatch(identifier) is None:
        return None
    found = agent._phase_paths(str(queue), identifier) if queue.is_dir() else []
    if found:
        state, path = found[0]
        try:
            return state, agent._load(path), Path(path)
        except Exception:
            return None
    try:
        receipt, _code = agent.receipt_document(str(queue), identifier)
    except Exception:
        return None
    record = receipt.get("record")
    if receipt.get("state") != "failed" or not isinstance(record, str):
        return None
    try:
        return "failed", agent._load(record), Path(record)
    except Exception:
        return None


def _item_matches(document: dict[str, object], identifier: str, prompt: str) -> bool:
    """Whether a standing item is the prompt this journal names."""
    original = document.get("raw_text") or document.get("text")
    return original in (prompt, agent._shown_text(prompt, identifier))


def _judge_standing_brief(item: tuple[str, dict[str, object], Path], identifier: str,
                          prompt: str) -> None:
    state, document, _path = item
    if not _item_matches(document, identifier, prompt):
        raise AgentDeliveryError(
            f"message id {identifier} already holds a different prompt ({state}), not this "
            "replace's journalled brief, so the replace won't adopt it; nothing new was "
            "queued, and the replace journal stands until that id is dealt with by hand")
    order, problem = agent._parsed_delivery_order(document)
    if problem is not None or isinstance(order, agent.DeliveryAfter):
        why = problem or f"it waits after {cast(agent.DeliveryAfter, order).id} instead of carrying a barrier"
        raise AgentDeliveryError(
            f"the replace brief ({identifier}) carries a delivery order this journal can't "
            f"honour: {why}; the replace journal stands until that item is dealt with by hand")


@contextmanager
def _delivery_lock(queue: Path) -> Iterator[None]:
    """One queue's delivery lock, as the internal queueing takes it."""
    agent._prepare(str(queue))
    identity = agent._queue_directory_identity(str(queue))
    lock_path = str(queue / ".delivery.lock")
    descriptor = agent._open_private_lock(lock_path, "queue delivery lock")
    took = False
    try:
        took = agent._acquire_flock(descriptor)
        agent._verify_queue_lock(str(queue), identity, lock_path, descriptor, "queue delivery lock")
        yield
    finally:
        agent._release_flock(descriptor, took)
        os.close(descriptor)


def _ordered_document(document: dict[str, object], sequence: int) -> dict[str, object]:
    ordered = dict(document)
    ordered[agent.DELIVERY_ORDER] = {"kind": "barrier", "sequence": sequence}
    for key in ("not_after", "pacing_tier", "pacing_reason", "pacing_owed_since",
                "pacing_entry_count"):
        ordered.pop(key, None)
    return ordered


def _stamp_barrier(queue: Path, identifier: str, sequence: int) -> None:
    """Put one standing prompt on a barrier in place, under the delivery lock.

    Pending and failed items take the stamp, an acknowledged
    archive copy included, because a brief an older build queued
    as an ordinary prompt still has to type first and the gate
    ranks a failed barrier wherever it sits. A
    delivered or cancelled prompt keeps its document whole, and an
    item in ``inbox.v2/`` moves to ``inbox/``, where both editions
    can see its order.
    """
    with _delivery_lock(queue):
        item = _standing_item(queue, identifier)
        if item is None:
            return
        state, document, path = item
        if state not in ("pending", "failed"):
            return
        ordered = _ordered_document(document, sequence)
        if path.parent.name == "inbox.v2":
            agent._atomic_json(str(queue / "inbox" / path.name), ordered)
            path.unlink()
        elif ordered != document:
            agent._atomic_json(str(path), ordered)


def _barrier_holds(queue: Path, identifier: str) -> bool:
    """Whether ``identifier``'s barrier still holds ``queue``.

    Pending or in flight counts, and so does a failed filing
    without an operator's release. A cancelled or released copy
    doesn't, whatever a note would like to promise.
    """
    item = _standing_item(queue, identifier)
    if item is None:
        return False
    if item[0] in ("pending", "inflight"):
        return True
    return item[0] == "failed" and any(
        barrier.id == identifier for barrier in agent._holding_failed_barriers(str(queue)))


def _orientation_text(
        manager: ManagedAgents, record: AgentRecord, taught_name: str) -> str:
    from agentctl import orientation

    documents = manager._orientation_documents()
    return orientation.render(
        taught_name, manager._orientation_manager(taught_name, documents)
        if taught_name in documents else manager._orientation_manager(record.name, documents),
        manager._orientation_markers())


def _queue_orientation_barrier(
        manager: ManagedAgents, record: AgentRecord, queue: Path, session: str,
        taught_name: str) -> str:
    """Queue the orientation as the first barrier, or order the standing copy.

    The id comes from the fresh session alone, in the Rust
    edition's spelling, so every caller that finishes the journal
    finds the same teaching.
    """
    identifier = f"orientation-{hashlib.sha256(session.encode()).hexdigest()[:16]}"
    if _standing_item(queue, identifier) is None:
        text = _orientation_text(manager, record, taught_name)
        agent.queue_internal_items(
            str(queue), manager._target(record),
            (agent.InternalQueueItem(identifier, text,
                                     send_kind="orientation",
                                     delivery_order=agent.DeliveryBarrier(0),
                                     no_derived_sender=True),),
            recipient_agent=record.name, recipient_token=record.token)
    else:
        _stamp_barrier(queue, identifier, 0)
    return identifier


def _ensure_replace_brief(
        manager: ManagedAgents, record: AgentRecord, queue: Path, session: str, prompt: str,
        identifier: str, taught_name: str) -> tuple[str | None, str | None]:
    """Make sure one replace brief stands as a barrier in ``queue``.

    A brief an older build composed without an orientation takes a
    teaching barrier in front of it, unless it's already been
    delivered, in which case the gap is named instead. A cancelled
    or failed brief keeps its phase for its caller to judge. A
    restart journal standing at the neighbour fence doesn't reach
    this helper, because that pair belongs to the Rust rerun.
    """
    standing = _standing_item(queue, identifier)
    if standing is not None:
        _judge_standing_brief(standing, identifier, prompt)
    legacy = not _brief_carries_orientation(prompt)
    if legacy and standing is not None and standing[0] == "delivered":
        return None, _LEGACY_REPLACE_ORIENTATION_GAP
    teaching = (_queue_orientation_barrier(manager, record, queue, session, taught_name)
                if legacy else None)
    sequence = 1 if legacy else 0
    if standing is None:
        agent.queue_internal_items(
            str(queue), manager._target(record),
            (agent.InternalQueueItem(identifier, prompt, send_kind="brief",
                                     delivery_order=agent.DeliveryBarrier(sequence)),),
            recipient_agent=record.name, recipient_token=record.token)
    else:
        _stamp_barrier(queue, identifier, sequence)
    return teaching, None


def _rejudge_orientation(queue: Path, orientation: dict[str, object], paused: bool) -> None:
    """Rejudge a reported orientation from the queue, clearing stale fields."""
    for id_key, state_key, delivered_key, reason_key in (
            ("message_id", "state", "delivered", "reason"),
            ("notice_message_id", "notice_state", "notice_delivered", "notice_reason")):
        identifier = orientation.get(id_key)
        if not isinstance(identifier, str):
            continue
        orientation.pop(reason_key, None)
        if id_key == "message_id":
            orientation.pop("error", None)
            orientation.pop("detail", None)
        try:
            receipt, _code = agent.receipt_document(str(queue), identifier)
        except Exception:
            receipt = {}
        state = receipt.get("state") if isinstance(receipt.get("state"), str) else "unknown"
        orientation[state_key] = state
        orientation[delivered_key] = state == "delivered"
        if state != "delivered":
            if isinstance(receipt.get("reason"), str):
                orientation[reason_key] = receipt["reason"]
            if id_key == "message_id" and paused:
                orientation["detail"] = (
                    "queued as a barrier; the agent is paused, so it drains first "
                    "whenever the lane resumes")


def _finish_queue(
        manager: ManagedAgents, journal: dict[str, object], original: AgentRecord,
        candidate: AgentRecord, archive: Path,
) -> tuple[dict[str, object] | None, str | None, dict[str, list[dict[str, object]]],
           str | None]:
    """Queue the teaching and carry the old queue, inside the journal.

    The journal decides the teaching, never the caller and never the
    edition. This edition plans no fresh revive of its own, but it
    finishes a Rust journal with no neighbour it doesn't own, and a
    published candidate skips candidate verification here -- exactly
    where a missing-proof lane whose orientation hadn't queued yet
    used to lose its journal and drain the old queue untaught. A
    restart journal beside that journal has already refused at the
    neighbour fence, so this queue work isn't a switch or replace
    rerun. When the published journal's ``fresh`` field names a
    replace brief, that brief carries its orientation, so no generic
    barrier stands beside it and the carry gives it its barrier in
    the phase it keeps. The journalled prompt ordinarily lives in
    the fenced restart journal, which leaves judging an older
    build's brief -- a teaching barrier in front of it, or the gap
    where it already delivered -- to the Rust rerun that owns it.
    An enqueue or carry failure propagates and leaves the journal
    standing, where the old order unlinked it first and caught the
    carry's ``OSError`` into a result field.
    """
    name = candidate.name
    queue = manager._directory(name) / "queue"
    fresh = _fresh_start(journal, original, candidate)
    orientation: dict[str, object] | None = None
    gap: str | None = None
    brief: tuple[str, int] | None = None
    queued_brief: dict[str, object] | None = None
    if fresh is not None:
        session = cast(str, fresh["session"])
        if fresh.get("reason") == "replace":
            switch = _switch_journal(manager, name)
            replace = switch.get("replace") if switch is not None else None
            replace = cast(dict[str, object], replace) if isinstance(replace, dict) else {}
            brief_id = fresh.get("brief_id") or replace.get("message_id")
            prompt = replace.get("brief")
            taught = replace.get("new_name")
            taught_name = taught if isinstance(taught, str) and taught else name
            if isinstance(brief_id, str) and isinstance(prompt, str):
                in_new = _standing_item(queue, brief_id)
                in_archive = _standing_item(archive / "queue", brief_id)
                for item in (in_new, in_archive):
                    if item is not None:
                        _judge_standing_brief(item, brief_id, prompt)
                delivered = any(item is not None and item[0] == "delivered"
                                for item in (in_new, in_archive))
                legacy = not _brief_carries_orientation(prompt)
                if legacy and delivered:
                    gap = _LEGACY_REPLACE_ORIENTATION_GAP
                    # The carry still brings the delivered brief over
                    # whole, as the proof that the task already ran.
                    brief = (brief_id, 1)
                else:
                    if legacy:
                        orientation = {"message_id": _queue_orientation_barrier(
                            manager, candidate, queue, session, taught_name)}
                    sequence = 1 if legacy else 0
                    if in_new is None and in_archive is None:
                        _ensure_replace_brief(manager, candidate, queue, session, prompt,
                                              brief_id, taught_name)
                        queued_brief = {
                            "id": brief_id, "sender": _prompt_sender({}, prompt),
                            "first_line": _prompt_first_line(prompt), "lane": "inbox"}
                    brief = (brief_id, sequence)
            elif isinstance(brief_id, str):
                brief = (brief_id, 0)
            else:
                gap = ("this replace journal names no brief and no switch journal stands "
                       "beside it, so the fresh conversation's teaching couldn't be proved "
                       "or ordered; the lane should run `agentctl orientation` itself "
                       "before its verdicts are relied on")
        else:
            # The pair is judged whole before anything writes, as in
            # Rust: an exact standing copy counts as done, an
            # operator's cancel too, and a failed or mismatched one
            # errors with this journal standing, so no queue carries
            # in behind a teaching nobody has answered. Checking
            # standing first here carried and completed where Rust
            # refused, and the edition shouldn't decide the outcome.
            # The replace brief differs on purpose, because the
            # journal names it and a failed or acknowledged copy
            # keeps its phase and its hold through the carry.
            identifier = f"orientation-{hashlib.sha256(session.encode()).hexdigest()[:16]}"
            items = [agent.InternalQueueItem(
                identifier, _orientation_text(manager, candidate, name),
                send_kind="orientation",
                delivery_order=agent.DeliveryBarrier(0), no_derived_sender=True)]
            orientation = {"message_id": identifier}
            notice = fresh.get("notice")
            if isinstance(notice, str) and notice:
                notice_id = f"fresh-notice-{hashlib.sha256(session.encode()).hexdigest()[:16]}"
                items.append(agent.InternalQueueItem(
                    notice_id, notice, send_kind="brief",
                    delivery_order=agent.DeliveryBarrier(1), no_derived_sender=True))
                orientation["notice_message_id"] = notice_id
            agent.queue_internal_items(
                str(queue), manager._target(candidate), items,
                recipient_agent=name, recipient_token=candidate.token)
    carry = _carry_over_queue(
        manager, name, archive, fresh=fresh is not None,
        orientation_id=cast(str, orientation["message_id"]) if orientation else None,
        brief=brief)
    if queued_brief is not None:
        carry["carried"].append(queued_brief)
    if brief is not None:
        _stamp_barrier(queue, brief[0], brief[1])
    if orientation is not None:
        _rejudge_orientation(queue, orientation, candidate.paused)
    # The brief travels beside the carry, as Rust's finished queue
    # has it. A brief standing only in the new queue carries no
    # row, and one the gone switch journal named may stand
    # nowhere at all, so neither the rows nor the orientation can
    # tell the drain producer this finish named a brief.
    return orientation, gap, carry, brief[0] if brief is not None else None


def _complete(manager: ManagedAgents, journal: dict[str, object]) -> dict[str, object]:
    _operation, _stage, archive = _paths(manager, journal)
    name = cast(str, journal["name"])
    queue_lock = nullcontext() if os.path.lexists(archive) else manager._queue_locks(name)
    try:
        with queue_lock, manager._pane_lock(cast(str, cast(dict[str, object], journal["proof"])["pane_id"])):
            return _complete_locked(manager, journal)
    except (HerdrRunError, OSError, ValueError) as exc:
        raise AgentDeliveryError(f"{exc}; revive state retained; rerun `agentctl revive {name}`") from exc


def _complete_locked(manager: ManagedAgents, journal: dict[str, object]) -> dict[str, object]:
    name = cast(str, journal["name"])
    operation, stage, archive = _paths(manager, journal)
    active = manager._directory(name)
    old_path = archive if os.path.lexists(archive) else active
    old, old_bytes, old_identity = _read_record(manager, old_path, name, identity=_identity(journal, "old"))
    if old.token != journal["old_token"] or _digest(old_bytes) not in (journal["old_record_sha256"], journal["stopped_record_sha256"]):
        raise AgentDeliveryError("old revive generation changed")
    if old.lifecycle not in ("running", "stopped"):
        raise AgentDeliveryError("old revive lifecycle changed")
    if old_path == archive and (old.lifecycle != "stopped" or _digest(old_bytes) != journal["stopped_record_sha256"]):
        raise AgentDeliveryError("archived revive generation lacks the prepared stopped record")
    original = copy.copy(old)
    original.lifecycle = "running"
    stopped_bytes = _prepared_stopped(manager, journal, original)
    published = not os.path.lexists(stage)
    candidate_path = active if published else stage
    candidate, ready_bytes, new_identity = _read_record(manager, candidate_path, name, identity=_identity(journal, "new"))
    if candidate.token != journal["new_token"]:
        raise AgentDeliveryError("revive candidate token changed")
    if not published:
        if candidate.lifecycle in ("starting", "launch_failed") and journal["phase"] == "launching":
            recovered = copy.copy(candidate)
            recovered.lifecycle, recovered.error = "running", None
            try:
                _ready(manager, recovered, original, cast(dict[str, object], journal["proof"]))
            except HerdrRunError as exc:
                raise AgentDeliveryError(
                    f"revive launch is incomplete; inspect {display_token_shapes(str(stage / 'agent.json'))} and its recorded terminal. "
                    f"Use `agentctl revive {name} --dry-run`, then rerun `agentctl revive {name}` "
                    "after the saved process and terminal anchors can be verified; no second harness was launched"
                ) from exc
            recovered._storage = stage, new_identity[0], new_identity[1]
            manager._save_as_owner(recovered)  # the journal's staged candidate
            candidate, ready_bytes, new_identity = _read_record(manager, stage, name, identity=new_identity)
        _ready(manager, candidate, original, cast(dict[str, object], journal["proof"]))
    if journal["ready_record_sha256"] is not None and _digest(ready_bytes) != journal["ready_record_sha256"]:
        raise AgentDeliveryError("ready revive record bytes changed")
    if published and journal["ready_record_sha256"] is None:
        raise AgentDeliveryError("published candidate lacks durable ready evidence")
    if not published and journal["phase"] == "launching":
        journal["ready_record_sha256"] = _digest(ready_bytes)
        journal["phase"] = "ready"
        _write_journal(manager, journal)
    # Name and identity reservations cover both directory moves. Existing queue locks
    # are held only while the old active directory still exists, never via reused NAME.
    if old_path == active:
        with manager._pinned_agent_directory(name) as pinned:
            if _proof(manager, original) != journal["proof"]:
                raise AgentDeliveryError("stale revive presentation changed before retirement")
            current = manager._managed_record_snapshot(pinned, expected_token=original.token)
            if (current.directory_device, current.directory_inode) != old_identity or current.content != old_bytes:
                raise AgentDeliveryError("old revive generation changed before retirement")
            if not published:
                _read_record(manager, stage, name, identity=new_identity, digest=_digest(ready_bytes))
                _ready(manager, candidate, original, cast(dict[str, object], journal["proof"]))
            _archive_parent, destination = manager._archive_destination(original)
            if journal["proof"] != _proof(manager, original):
                raise AgentDeliveryError("stale revive presentation changed before output capture")
            proof = cast(dict[str, object], journal["proof"])
            if proof["kind"] == "idle_shell":
                text = manager._bounded_terminal_text(cast(str, proof["pane_id"]), operation="revive")
                if journal["proof"] != _proof(manager, original):
                    raise AgentDeliveryError("stale revive presentation changed during output capture")
                manager._atomic_snapshot_bytes(pinned, agent._json_text({
                    "text": text, "captured_at": time.time(), "pane_id": proof["pane_id"],
                    "retirement_shell_identity": {**cast(dict[str, object], proof["shell"]), "executable_path": proof["shell_executable"]},
                }).encode("utf-8"))
            manager._atomic_snapshot_bytes(pinned, stopped_bytes, name="agent.json")
            if journal["proof"] != _proof(manager, original):
                raise AgentDeliveryError("stale revive presentation changed before archival")
            manager._publish_pinned_directory(pinned, destination, expected_record=stopped_bytes)
    if not published:
        _read_record(manager, stage, name, identity=new_identity, digest=_digest(ready_bytes))
        _ready(manager, candidate, original, cast(dict[str, object], journal["proof"]))
        # The old generation has left its directory, so the new one is published in layout 2
        # whichever layout the old one used (#593 registry-agents-subdir).
        registry_layout.prepare(manager.registry)
        active = manager._directory(name)
        with manager._pinned_parent_directory(operation, label="revive operation") as parent, manager._pinned_parent_directory(active.parent, label="agent registry") as registry:
            staged = os.stat("new", dir_fd=parent.descriptor, follow_symlinks=False)
            if (staged.st_dev, staged.st_ino) != new_identity:
                raise AgentDeliveryError("revive candidate directory changed before publication")
            manager._verify_pinned_parent_directory(parent, label="revive operation")
            manager._verify_pinned_parent_directory(registry, label="agent registry")
            _rename_directory_noreplace_at(parent.descriptor, "new", registry.descriptor, name)
            failures: list[str] = []
            for descriptor in (parent.descriptor, registry.descriptor):
                try:
                    os.fsync(descriptor)
                except OSError as exc:
                    failures.append(str(exc))
            if failures:
                raise AgentDeliveryError(f"revive directory publication durability failed: {'; '.join(failures)}")
            manager._verify_pinned_parent_directory(parent, label="revive operation")
            manager._verify_pinned_parent_directory(registry, label="agent registry")
        _read_record(manager, active, name, identity=new_identity, digest=_digest(ready_bytes))
    journal["phase"] = "published"
    _write_journal(manager, journal)
    # Publishing is final even if the replacement later exits. Finish only cleanup.
    current_proof = _proof(manager, original)
    pane_closed = False
    # An adopted agent's pane was never agentctl's to close, even as an idle shell.
    if current_proof["kind"] != "missing" and original.adapter != "herdr-foreign":
        if current_proof != journal["proof"]:
            raise AgentDeliveryError("stale revive shell or tab ownership changed; replacement and journal retained")
        _read_record(manager, active, name, identity=new_identity, digest=_digest(ready_bytes))
        if _proof(manager, original) != journal["proof"]:
            raise AgentDeliveryError("stale revive shell changed immediately before close")
        try:
            manager.client.close_pane(cast(str, current_proof["pane_id"]))
        except HerdrRunError:
            if _proof(manager, original)["kind"] != "missing":
                raise
        pane_closed = True
        if _proof(manager, original)["kind"] != "missing":
            raise AgentDeliveryError("stale revive pane closure could not be confirmed")
    _read_record(manager, active, name, identity=new_identity, digest=_digest(ready_bytes))
    _read_record(manager, archive, name, identity=old_identity, digest=cast(str, journal["stopped_record_sha256"]))
    # The queue work, inside the journal and under the locks the
    # caller still holds (owner 358). The old order unlinked the
    # journal first and caught a carry failure into
    # ``archived_prompts_error``, so a crash or a write failure in
    # between lost a resumed lane's pending barrier and its queue
    # with nothing left for a rerun to revisit.
    orientation, orientation_gap, carry, brief_id = _finish_queue(
        manager, journal, original, candidate, archive)
    directory = manager.registry / ".revives"
    with manager._pinned_parent_directory(directory, label="revive journal directory") as parent:
        pinned = _PinnedAgentDirectory(name, directory, parent.descriptor, parent.device, parent.inode)
        journal_name = f"{journal['old_token']}.json"
        if json.loads(manager._record_bytes(pinned, file_name=journal_name)) != journal:
            raise AgentDeliveryError("revive journal changed before cleanup")
        os.unlink(journal_name, dir_fd=parent.descriptor)
        os.fsync(parent.descriptor)
        manager._verify_pinned_parent_directory(parent, label="revive journal directory")
    candidate._storage = None
    result = manager._status_record(candidate)
    result.update({"revived": True, "previous_token": original.token, "archive": str(archive),
                   "pane_closed": pane_closed, "tab_closed": pane_closed or current_proof["kind"] == "missing"})
    if (report := _refresh_report(original, candidate)) is not None:
        result["profile_refresh"] = report
    # Bind the new harness as the slot's owner, as restart does (#1130
    # restore-slot-rebind): a refusal is reported owed, never raised, so the
    # revive still succeeds. Non-slot revives gain no key.
    if candidate.slot is not None:
        rebind = getattr(manager, "rebind_slot", None)
        if rebind is None:
            result["slot_owner"] = {"owed": "this edition cannot transfer slot ownership; run `agentctl rebind-slot`"}
        else:
            try:
                rebind(name)
                result["slot_owner"] = "transferred"
            except Exception as error:
                result["slot_owner"] = {"owed": str(error)}
    result["queued_carried"] = carry["carried"]
    result["queued_archived"] = carry["archived"]
    result["archived_prompts"] = carry["archived"]
    result["queued_uncertain"] = carry["uncertain"]
    result["queued_delivered"] = []
    result["queued_pending"] = [cast(str, row["id"]) for row in carry["carried"]]
    if orientation is not None:
        result["orientation"] = orientation
    if orientation_gap is not None:
        result["orientation_gap"] = orientation_gap
    if brief_id is not None:
        # An internal key the producer consumes before any caller
        # sees the result: Rust keeps its brief id in the finished
        # queue beside the result, so a public field here would
        # split a shape the editions otherwise share. Every route
        # that finishes a journal runs that producer -- a bare
        # revive, a `revive --all` row and a restart alike.
        result["_finished_brief_id"] = brief_id
    # The neighbour fence refused a restart journal before this
    # completion, so a note here can only name one that stands by
    # the time the result is worded; this edition can't finish
    # that half either way.
    _note_owed_switch_journal(manager, candidate, result)
    return result


#: Longest first line one archived prompt's report row carries.
_FIRST_LINE_CHARS = 80


def _is_header_line(line: str) -> bool:
    return (sender_header.parse(line) is not None or line.startswith("[from ")
            or line.startswith("[team message:") or line.startswith("[reply:"))


def _prompt_sender(document: dict[str, object], text: str) -> str:
    for key in ("sender", "from"):
        value = document.get(key)
        if isinstance(value, str) and value.strip():
            return value
    lines = text.splitlines()
    header = sender_header.parse(lines[0].strip()) if lines else None
    return header.sender if header is not None else "unknown"


def _prompt_first_line(text: str) -> str:
    for line in text.splitlines():
        line = line.strip()
        if not line or _is_header_line(line):
            continue
        return line if len(line) <= _FIRST_LINE_CHARS else line[:_FIRST_LINE_CHARS - 1] + "…"
    return ""


def _copy_carried_raw(source: Path, target: Path) -> None:
    """Copy one carried artifact's exact bytes, privately, or leave it.

    A tombstone and a failure sidecar aren't the carry's to read:
    Rust copies both raw and ignores a copy it can't make, while
    parsing them here let a torn, surrogate or deeply nested file
    crash a carry part-way through populating the new queue. Only a
    regular file is copied, so a directory or FIFO under the name
    can't block the carry either, and an unreadable or vanished
    source is left where it stands in the archive. The bytes land
    through a private temporary file and a no-replace link, since
    the caller has already seen no target standing.
    """
    temporary = ""
    descriptor = -1
    try:
        descriptor = os.open(source, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            return
        with os.fdopen(descriptor, "rb") as source_handle:
            descriptor = -1
            with tempfile.NamedTemporaryFile(
                    "wb", dir=target.parent, prefix=".message.", delete=False) as handle:
                temporary = handle.name
                os.fchmod(handle.fileno(), 0o600)
                while chunk := source_handle.read(64 << 10):
                    handle.write(chunk)
                handle.flush()
                os.fsync(handle.fileno())
        try:
            os.link(temporary, target)
        except FileExistsError:
            return
        agent._fsync_dir(str(target.parent))
    except OSError:
        return
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        if temporary:
            try:
                os.unlink(temporary)
            except OSError:
                pass


def _carry_over_queue(
        manager: ManagedAgents, name: str, archive: Path, *, fresh: bool = False,
        orientation_id: str | None = None, brief: tuple[str, int] | None = None,
) -> dict[str, list[dict[str, object]]]:
    """Carry the archived queue into the new generation (#1413 revive-keeps-queued-messages).

    Pending items move with their ids, oldest first; expired or cancelled items are set
    aside in the new ``cancelled/`` with their reason; in-flight items, whose outcome is
    unknown, are quarantined in the new ``failed/`` and never retyped; already-failed
    items stay failed. Delivery itself happens in :func:`_deliver_carried`, after the
    revive locks are released, and the new queue's delivery lock stands for the whole
    carry so no drain reads a half-copied item.

    Documents copy whole, ``delivery_order`` included. A fresh
    conversation supersedes the old one's pending ordering items by
    name, because that teaching mustn't hold or teach this
    conversation, while a resumed one keeps them; ``brief`` names
    this conversation's own replace brief, the one ordering item a
    fresh carry mustn't supersede, and a copy an older build queued
    as an ordinary prompt takes its barrier as it carries. A cancel
    tombstone sets an ordering item aside here too, not only a
    writer's ``not_after``: both are explicit words the drain would
    honour as well. A tombstone itself comes over only when the
    new queue still gives it work, or when neither queue has seen
    its identifier, since the carry settles most of what one named
    and a spent tombstone is one no drain could clear.
    """
    new_queue = manager._directory(name) / "queue"
    with _delivery_lock(new_queue):
        return _carry_over_queue_locked(manager, name, archive, fresh, orientation_id, brief)


def _carry_over_queue_locked(
        manager: ManagedAgents, name: str, archive: Path, fresh: bool,
        orientation_id: str | None, brief: tuple[str, int] | None,
) -> dict[str, list[dict[str, object]]]:
    old_queue = archive / "queue"
    new_queue = manager._directory(name) / "queue"
    carried: list[dict[str, object]] = []
    archived: list[dict[str, object]] = []
    uncertain: list[dict[str, object]] = []
    now = time.time()

    def row(document: dict[str, object], identifier: str, lane: str) -> dict[str, object]:
        text = document.get("text")
        return {"id": identifier, "sender": _prompt_sender(document, text if isinstance(text, str) else ""),
                "first_line": _prompt_first_line(text if isinstance(text, str) else ""), "lane": lane}

    def ordered(document: dict[str, object], identifier: str) -> dict[str, object]:
        return (_ordered_document(document, brief[1])
                if brief is not None and brief[0] == identifier else document)

    def move(path: Path, lane_directory: Path,
             document: dict[str, object] | None = None) -> Path:
        # A copy, never a move: the archive keeps its complete forensic queue.
        lane_directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        target = lane_directory / path.name
        if not os.path.lexists(target):
            if document is not None:
                agent._atomic_json(str(target), document)
            else:
                # No document means this isn't the carry's to read --
                # a tombstone, whose exact bytes come over as they
                # stand, torn or deeply nested included.
                _copy_carried_raw(path, target)
        return target

    def read(path: Path) -> dict[str, object] | None:
        # Prompts go through the queue reader itself, as Rust's
        # carry reads them with load_message, rather than a plain
        # read that borrowed only its shape bound. A FIFO in any
        # lane blocked that read indefinitely while the carry held
        # the new queue's delivery lock, a symlink to a valid
        # document outside the queue carried in, and a failed,
        # in-flight or cancelled document with no text or a
        # non-string id came over where load_message skips it. A
        # pending FIFO drops here where Rust's raw copy of an
        # unreadable pending prompt still hangs on it, which is
        # the better answer rather than a parity loss to hide.
        try:
            return agent._load(str(path))
        except (AgentDeliveryError, OSError):
            return None

    def judge_source_id(path: Path, identifier: str, document: dict[str, object]) -> None:
        # Rust's judge, in its words and at its places in each lane.
        # The queue reader rejects a non-string id, but it accepts a
        # missing one and never compares a present one with the file
        # name, so this carry used to move either shape into the live
        # queue under the stem. The next Rust carry then refused the
        # queue's own copy on every rerun, which is the poisoning the
        # Rust fix names. Digests and ordinary acknowledged failures
        # stay forensic before this runs, as they do there, since
        # neither one copies anything into the live queue.
        if document.get("id") != identifier:
            raise AgentDeliveryError(
                f"archived queue file {display_token_shapes(str(path))} doesn't name "
                f"message {identifier} in its document, so the carry won't copy or "
                "repair anything from it")

    def paths(lane: str) -> list[Path]:
        directory = old_queue / lane
        return sorted(directory.glob("*.json")) if directory.is_dir() else []

    def supersedes(document: dict[str, object], identifier: str) -> bool:
        # Every phase this carry would otherwise copy: a failed
        # barrier keeps holding its queue, so the old teaching's
        # failure mustn't hold this conversation either.
        return (fresh and agent.DELIVERY_ORDER in document
                and not (brief is not None and brief[0] == identifier))

    def supersede(document: dict[str, object], identifier: str, lane: str) -> dict[str, object]:
        detail = (f"superseded by {orientation_id}: a fresh conversation gets its own "
                  "teaching, so the old delivery order doesn't hold it"
                  if orientation_id else
                  "superseded by the fresh conversation's own first prompt, so the "
                  "old delivery order doesn't hold it")
        aside = dict(document)
        aside.update({"delivery_state": "cancelled", "cancel_reason": "superseded",
                      "cancel_detail": detail, "cancelled_at": now, "archived_by_revive": True})
        if orientation_id:
            aside["superseded_by"] = orientation_id
        if _standing_item(new_queue, identifier) is None:
            target = new_queue / "cancelled" / f"{identifier}.json"
            (new_queue / "cancelled").mkdir(mode=0o700, parents=True, exist_ok=True)
            if not os.path.lexists(target):
                agent._atomic_json(str(target), aside)
        return {**row(document, identifier, lane), "reason": "superseded", "detail": detail}

    # The dated archives an acknowledgement moves filings to carry
    # their barriers and this conversation's brief too, in the
    # same-named directory: acknowledging a digest is tidying, so
    # it mustn't drop a hold the gate still ranks, and a judged
    # brief only the archive held would otherwise be lost while
    # the queue behind it typed on. Ordinary
    # acknowledged failures have no force left and stay forensic.
    # failed/ wins a duplicated id, and a release stamp rides
    # inside the document, so a cancel still releases afterwards.
    failed_seen: set[str] = set()
    for index, directory in enumerate(agent._failed_directories(str(old_queue))):
        acknowledged = index > 0
        lane_paths = sorted(Path(directory).glob("*.json")) if Path(directory).is_dir() else []
        for path in lane_paths:
            identifier = path.stem
            if identifier in failed_seen:
                continue
            failed_seen.add(identifier)
            document = read(path)
            if document is None or identifier.startswith("failed-digest-") or document.get("failed_digest") is True:
                continue
            is_brief = brief is not None and brief[0] == identifier
            if (acknowledged and not is_brief
                    and agent._barrier_rank(document, identifier) is None):
                continue
            judge_source_id(path, identifier, document)
            if supersedes(document, identifier):
                archived.append(supersede(document, identifier, "failed"))
                continue
            if _standing_item(new_queue, identifier) is None:
                target = move(path, new_queue / Path(directory).name,
                              ordered(document, identifier))
                sidecar = Path(f"{path}.error")
                if os.path.lexists(sidecar) and not os.path.lexists(f"{target}.error"):
                    _copy_carried_raw(sidecar, Path(f"{target}.error"))
            archived.append({**row(document, identifier, "failed"), "reason": "failed",
                             "detail": "already failed before revive; kept failed, never replayed"})
    for path in paths("inflight"):
        identifier = path.stem
        document = read(path)
        if document is None:
            continue
        judge_source_id(path, identifier, document)
        if supersedes(document, identifier):
            archived.append(supersede(document, identifier, "inflight"))
            continue
        if _standing_item(new_queue, identifier) is None:
            target = move(path, new_queue / "failed", ordered(document, identifier))
            if not os.path.lexists(f"{target}.error"):
                agent._atomic_json(f"{target}.error", {
                    "error": ("archived by revive, outcome unknown: the prompt was in flight to the old "
                              "pane and may have been typed; it is never replayed"),
                    "failed_at": now,
                })
        entry = {**row(document, identifier, "inflight"), "reason": "uncertain",
                 "detail": "in flight to the old pane; outcome unknown, reported and never replayed"}
        uncertain.append(entry)
        archived.append(entry)
    for lane in ("inbox", "inbox.v2"):
        for path in sorted(paths(lane), key=_carried_order):
            identifier = path.stem
            document = read(path)
            if document is None:
                continue
            judge_source_id(path, identifier, document)
            reason: str | None = None
            detail = ""
            tombstone = old_queue / "cancel" / f"{identifier}.json"
            not_after = document.get("not_after")
            if os.path.lexists(tombstone):
                reason, detail = "cancelled", "cancelled by a tombstone before revive"
            elif isinstance(not_after, (int, float)) and not isinstance(not_after, bool) and not_after <= time.time() * 1000:
                reason, detail = "expired", f"not_after {not_after} passed before revive"
            elif supersedes(document, identifier):
                archived.append(supersede(document, identifier, lane))
                continue
            if reason is not None:
                aside = dict(document)
                aside.update({"delivery_state": "cancelled", "cancel_reason": reason,
                              "cancel_detail": detail, "cancelled_at": now, "archived_by_revive": True})
                if reason == "superseded" and orientation_id:
                    aside["superseded_by"] = orientation_id
                if _standing_item(new_queue, identifier) is None:
                    target = new_queue / "cancelled" / f"{identifier}.json"
                    (new_queue / "cancelled").mkdir(mode=0o700, parents=True, exist_ok=True)
                    if not os.path.lexists(target):
                        agent._atomic_json(str(target), aside)
                archived.append({**row(document, identifier, lane), "reason": reason, "detail": detail})
                continue
            standing = _standing_item(new_queue, identifier)
            if standing is not None and standing[0] in ("failed", "cancelled"):
                archived.append({**row(document, identifier, lane), "reason": "duplicate",
                                 "detail": "the new queue already holds this id settled; the "
                                           "archived copy was not replayed"})
                continue
            if standing is None:
                target_lane = "inbox" if brief is not None and brief[0] == identifier else lane
                move(path, new_queue / target_lane, ordered(document, identifier))
            carried.append(row(document, identifier, lane))
    for path in paths("cancelled"):
        document = read(path)
        if document is None:
            continue
        judge_source_id(path, path.stem, document)
        if _standing_item(new_queue, path.stem) is None:
            move(path, new_queue / "cancelled", document)
        archived.append({**row(document, path.stem, "cancelled"),
                         "reason": str(document.get("cancel_reason") or "cancelled"),
                         "detail": str(document.get("cancel_detail") or "set aside before revive")})
    if brief is not None:
        # Processed items don't carry, except this conversation's
        # own replace brief: it's the proof that the task already
        # ran, so the new queue keeps it whole, barrier or not.
        path = old_queue / "processed" / f"{brief[0]}.json"
        document = read(path) if path.is_file() else None
        if document is not None:
            judge_source_id(path, brief[0], document)
        if document is not None and _standing_item(new_queue, brief[0]) is None:
            move(path, new_queue / "processed", document)
            carried.append(row(document, brief[0], "processed"))
    # A tombstone comes over only when the new queue still gives
    # it work — a live copy it stops, or a barrier filing whose
    # release it records — or when neither queue has seen its
    # identifier, since a tombstone for an id not yet arrived keeps
    # its force here. Judging the new queue alone would resurrect
    # the rest as unknown ones: a processed item doesn't carry,
    # and neither does an ordinary acknowledged failure. The loops
    # above have already settled everything else, and copying its
    # tombstone beside the cancelled or failed copy they just made
    # left an orphan this edition refused the queue for, for good.
    for path in paths("cancel"):
        state = agent._tombstone_state(str(new_queue), path.name)
        if state in ("live", "failed_barrier") or (
                state == "unknown"
                and agent._tombstone_state(str(old_queue), path.name) == "unknown"):
            move(path, new_queue / "cancel")
    # An older build's carry may already have poisoned this queue,
    # and declining to copy wouldn't remove what's standing. The
    # delivery lock still stands, so the rerun heals it here.
    agent._sweep_spent_tombstones(str(new_queue))
    return {"carried": carried, "archived": archived, "uncertain": uncertain}


def _carried_order(path: Path) -> tuple[bool, float, str]:
    try:
        # The queue reader itself, as the carry's prompt reader
        # uses it: a file that reader is about to skip -- torn, a
        # surrogate, no text, a symlink -- takes no timed place,
        # and a FIFO can't block the order under the delivery lock.
        queued_at = agent._load(str(path)).get("queued_at")
    except (AgentDeliveryError, OSError):
        queued_at = None
    try:
        numeric = (float(queued_at) if isinstance(queued_at, (int, float))
                   and not isinstance(queued_at, bool) else None)
    except OverflowError:
        numeric = None
    if numeric is not None and not math.isfinite(numeric):
        numeric = None
    return (numeric is None, numeric if numeric is not None else 0.0, path.name)


def _deliver_carried(manager: ManagedAgents, name: str, result: dict[str, object],
                     *, always_report: bool = False) -> None:
    """Drain what a revive carried, once its locks are released (#1413).

    This edition does not honour ``inbox.v2`` expiry lanes, and its
    drain refuses a queue holding one outright, so a carried v2
    item leaves the whole queue undrained here -- the teaching and
    every ordinary carried item included, all pending for the Rust
    drainer. Otherwise the teaching drains beside the carry even
    when nothing carried, and
    every reported state comes from the queue afterwards, so a
    barrier a watcher landed doesn't keep an earlier drain's reason.

    ``always_report`` is a restart's own drain. Rust runs one after
    the wrapper's whatever carried, so an empty carry still meets
    a queue damaged in the meantime; this edition has only the one
    producer, and skipping it for an empty carry would leave that
    damage, and a prompt queued during the relaunch, out of the
    one report the operator gets.

    A paused lane always reaches the producer too, restart or not,
    because Rust's wrapper takes its paused arm before it asks
    what carried. So does a brief on its own: that wrapper drains
    when carried ids, an orientation or a brief exist, and a
    brief standing only in the new queue -- where an earlier
    finish's ensure leaves it -- carries no row of its own, so
    skipping the producer there left the lane without its task
    and the journal already gone. The early return below
    therefore covers only the unpaused empty shape with no brief
    standing, where that wrapper genuinely drains nothing and
    the editions agree in silence.
    """
    brief_id = result.pop("_finished_brief_id", None)
    carried = result.get("queued_carried")
    rows = ([cast(dict[str, object], item) for item in carried if isinstance(item, dict)]
            if isinstance(carried, list) else [])
    ids = [cast(str, row["id"]) for row in rows]
    orientation = result.get("orientation")
    orientation = cast(dict[str, object], orientation) if isinstance(orientation, dict) else None
    queue = manager._directory(name) / "queue"
    try:
        paused = manager._load(name).paused
    except Exception:
        paused = False
    if (not rows and orientation is None and not isinstance(brief_id, str)
            and not always_report and not paused):
        return
    drain_error: str | None = None
    named_pending: set[str] = set()
    if paused:
        # A paused queue that won't read is a drain error, not an
        # empty queue, on the Rust wrapper's terms. Globbing the
        # inboxes answered `pending: []` for a lane sealed at mode
        # 0 or replaced by a file, and the revive journal had
        # already gone by then, so nothing anywhere said the
        # carried work was standing in a queue nobody had judged.
        # The whole queue validates before either inbox lists, and
        # only a genuinely absent one answers empty. The report
        # still carries no `blocked`, deliberately: Rust's paused
        # arms don't compute one, a drain after the resume names the
        # barrier in full, and inventing the field here alone
        # would split a shape the editions otherwise share.
        try:
            pending = agent._pending_identifiers(str(queue))
        except Exception as exc:  # noqa: BLE001 - the error field is the whole record left
            drain_error = str(exc)
            result["queued_drain_error"] = drain_error
        else:
            result["queued_drain"] = {
                "delivered": [], "pending": pending,
                "outcome": "paused",
                "detail": "the agent is paused, so nothing drained; the queue waits, "
                          "ordered, until it resumes"}
    elif any(row.get("lane") == "inbox.v2" for row in rows):
        # Refusing to drain v2 here is right, but the queue still
        # gets judged: this producer is where damage gets named,
        # and a carried v2 item beside a lane replaced by a file
        # used to report exactly what a sound queue reported,
        # with the journal already gone. The paused arm's reader
        # validates the whole queue before either inbox lists.
        # Its pending list isn't reported as a drain, though,
        # since nothing drained. That list is what names the
        # undrained work below, because the reader lists by file
        # name rather than by document: a carried document torn,
        # sealed, symlinked or replaced by a directory in the
        # window still stands pending in it, where a load-based
        # scan answers None and a restart then drops the id and
        # the notes gated on it together, reading clean over
        # work nobody can load. Naming it defers it to the Rust
        # drainer, whose drain quarantines a torn item at its own
        # turn; a drain error here would instead tell the
        # operator to fix by hand a queue that drainer settles.
        # A misnamed or newly expired document waits on the same
        # terms, and work a concurrent Rust drain already
        # processed or filed failed isn't in the list at all, so
        # nothing resurrects settled work.
        try:
            named_pending = set(agent._pending_identifiers(str(queue)))
        except Exception as exc:  # noqa: BLE001 - the error field is the whole record left
            drain_error = str(exc)
            result["queued_drain_error"] = drain_error
            # Structural damage doesn't unname the work still
            # visible beside it. A sealed inbox hides its own
            # names, which nobody can list, but a torn v2 item
            # beside a lane replaced by a file stays a name this
            # report can still carry next to its error.
            named_pending = {
                identifier for identifier in ids
                if any(os.path.lexists(queue / lane / f"{identifier}.json")
                       for lane in ("inbox", "inbox.v2"))}
        # The reader lists the inboxes only, and a concurrent
        # drain can leave a carried item in flight. A sound one
        # reads inflight below; a torn one needs its name here.
        named_pending.update(
            identifier for identifier in ids
            if os.path.lexists(queue / "inflight" / f"{identifier}.json"))
    else:
        try:
            drained = manager.drain(name, ready_timeout=60.0, deliver_while_working=True)
            # The block rides beside the lists, as the Rust wrapper
            # reports it: pending work a failed barrier holds looks
            # like ordinary pending work without the sentence that
            # names the barrier and the cancel that releases it.
            result["queued_drain"] = {
                "delivered": list(drained.delivered), "pending": list(drained.pending),
                "cancelled": list(drained.cancelled),
                "quarantined": list(drained.quarantined), "blocked": drained.blocked,
                "outcome": drained.outcome}
        except Exception as exc:  # noqa: BLE001 - a failed drain leaves items pending, never archived
            drain_error = str(exc)
            result["queued_drain_error"] = drain_error
    def state(identifier: str) -> str | None:
        item = _standing_item(queue, identifier)
        return None if item is None else item[0]

    result["queued_delivered"] = [i for i in ids if state(i) == "delivered"]
    # Only the undrained arm fills ``named_pending``. A paused
    # queue lists a torn item in its drain by name in both
    # editions, and a drain that ran quarantines one, so neither
    # arm needs a name-based list beside where the work stands.
    result["queued_pending"] = [
        i for i in ids
        if i in named_pending or state(i) in ("pending", "inflight")]
    if orientation is not None:
        _rejudge_orientation(queue, orientation, paused)
        if orientation.get("delivered") is not True and not paused and drain_error:
            orientation["error"] = drain_error


def _preserve_unlaunched_setup(
    manager: ManagedAgents, old: AgentRecord, operation: Path, content: bytes,
    identity: tuple[int, int], proof: dict[str, object],
) -> None:
    """Quarantine pre-journal setup; launching always requires a durable journal."""
    if not os.path.lexists(operation):
        return
    if any(journal["old_token"] == old.token for journal in journals(manager)):
        raise AgentDeliveryError("revive setup acquired a journal before recovery")
    parent_path = operation.parent
    with manager._pinned_parent_directory(parent_path, label="revive journal directory") as parent, manager._pinned_parent_directory(operation, label="orphaned revive setup") as held:
        entries = set(os.listdir(held.descriptor))
        for entry in entries:
            if entry in ("new", "stopped.json"):
                continue
            if re.fullmatch(r"\.stopped\.json-recovery-[0-9]+-(?:[0-9a-f]{32}|[0-9]+-[0-9]+)", entry) is None:
                raise AgentDeliveryError("orphaned revive setup has unexpected contents; inspect it before recovery")
            metadata = os.stat(entry, dir_fd=held.descriptor, follow_symlinks=False)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                    or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_size > _MAX_AGENT_RECORD_BYTES):
                raise AgentDeliveryError("orphaned revive staging artifact is unsafe")
        if "stopped.json" in entries:
            pinned = _PinnedAgentDirectory(old.name, operation, held.descriptor, held.device, held.inode)
            stopped = AgentRecord._from_value(json.loads(manager._record_bytes(pinned, file_name="stopped.json")), operation / "stopped.json", old.name)
            expected = old.to_document()
            expected["lifecycle"] = "stopped"
            if stopped.to_document() != expected:
                raise AgentDeliveryError("orphaned revive setup belongs to a different old generation")
        if "new" in entries:
            stage = operation / "new"
            with manager._pinned_parent_directory(stage, label="orphaned revive candidate") as staged:
                candidate_entries = set(os.listdir(staged.descriptor))
                for entry in candidate_entries - {"agent.json"}:
                    metadata = os.stat(entry, dir_fd=staged.descriptor, follow_symlinks=False)
                    if (re.fullmatch(r"\.agent\.json-recovery-[0-9]+-(?:[0-9a-f]{32}|[0-9]+-[0-9]+)", entry) is None
                            or not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                            or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_size > _MAX_AGENT_RECORD_BYTES):
                        raise AgentDeliveryError("orphaned revive candidate has unexpected contents")
                if "agent.json" in candidate_entries:
                    candidate, _bytes, _held = _read_record(manager, stage, old.name, identity=(staged.device, staged.inode))
                    if (candidate.lifecycle != "starting" or not _same_policy(candidate, old, _profile_refresh(manager, old, _recorded_revive_session(candidate)))
                            or candidate._unknown.get("revived_from") != old.token
                            or candidate.pane_reported_by_agentctl
                            or any(value is not None for value in (
                                candidate.workspace_id, candidate.tab_id, candidate.pane_id, candidate.terminal_id,
                                candidate.harness_identity, candidate.anchor_rule, candidate.custom_process_identity,
                                candidate.foreign_shell_identity, candidate.session_agent, candidate.session_value, candidate.runtime_home))):
                        raise AgentDeliveryError("orphaned revive candidate may have been launched; no automatic relaunch")
                manager._verify_pinned_parent_directory(staged, label="orphaned revive candidate")
        _read_record(manager, manager._directory(old.name), old.name, identity=identity, digest=_digest(content))
        if _proof(manager, old, cast("str | None", proof["reported_session_value"])) != proof or set(os.listdir(held.descriptor)) != entries:
            raise AgentDeliveryError("old generation or orphaned setup changed before recovery")
        manager._verify_pinned_parent_directory(held, label="orphaned revive setup")
        manager._verify_pinned_parent_directory(parent, label="revive journal directory")
        destination = f".orphan-{old.token}-{uuid.uuid4().hex}"
        _rename_directory_noreplace_at(parent.descriptor, old.token, parent.descriptor, destination)
        os.fsync(parent.descriptor)
        saved = os.stat(destination, dir_fd=parent.descriptor, follow_symlinks=False)
        if (saved.st_dev, saved.st_ino) != (held.device, held.inode) or os.path.lexists(operation):
            raise AgentDeliveryError("orphaned revive setup publication changed generation")
        manager._verify_pinned_parent_directory(parent, label="revive journal directory")
        _read_record(manager, manager._directory(old.name), old.name, identity=identity, digest=_digest(content))
        if _proof(manager, old, cast("str | None", proof["reported_session_value"])) != proof:
            raise AgentDeliveryError("old presentation changed while preserving revive setup")


def revive(manager: ManagedAgents, name: str, *, dry_run: bool = False, expected_token: str | None = None,
           startup_timeout: float = 30.0, planned_conversation: str | None = None) -> dict[str, object]:
    """Resume one verified dead generation, or inspect its immutable recovery plan.

    ``planned_conversation`` is a restart's pre-exit choice (#1603
    agentctl-orphaned-harness), never a caller selector: a pending
    journal ignores it and finishes the candidate already launched.
    """
    _name(name)
    if not math.isfinite(startup_timeout) or not 0 < startup_timeout <= 300:
        raise AgentDeliveryError("startup timeout must be between 0 and 300 seconds")
    if expected_token is not None and not expected_token_shape(expected_token):
        raise AgentDeliveryError("invalid expected revive token")
    if dry_run:
        return plan(manager, name, expected_token=expected_token)
    with manager._lock(name), manager._identity_transaction():
        pending = [journal for journal in journals(manager) if journal["name"] == name]
        if pending:
            if expected_token is not None and not token_matches(expected_token, str(pending[0]["old_token"])):
                raise AgentDeliveryError("revive token changed before this operation")
            manager._refuse_revive_neighbours(name, str(pending[0]["old_token"]))
            if (held := _pending_old(manager, pending[0])) is not None:
                manager._refuse_coordinated_lifecycle("revive", held)
            return _complete(manager, pending[0])
        manager._refuse_pending_rename(name)
        # A restart journal reserves the name for the operation it
        # still owes, and a departure owns the record; this edition's
        # revive has no journal yet to own a pin with.
        if (reason := manager._journal_write_pin(name)) is not None:
            raise AgentDeliveryError(f"revive refused: {reason}; nothing was changed")
        _refuse_absent(manager, name)
        old, content, identity = _read_record(manager, manager._directory(name), name)
        manager._refuse_pinned_record("revive", old)
        if expected_token is not None and not token_matches(expected_token, old.token):
            raise AgentDeliveryError("agent was replaced before revive")
        manager._refuse_coordinated_lifecycle("revive", old)
        policy = _policy(manager, old, planned_conversation)
        _name_available(manager, old, policy.conversation)
        proof = _proof(manager, old, policy.conversation)
        if os.path.lexists(manager.registry / "archive" / f"{name}-{old.token}"):
            raise AgentDeliveryError("revive archive destination already exists")
        parent = manager.registry / ".revives"
        if not os.path.lexists(parent):
            parent.mkdir(mode=0o700)
            agent._fsync_dir(str(manager.registry))
        agent._validate_private_directory(str(parent), "revive journal directory")
        operation = parent / old.token
        _preserve_unlaunched_setup(manager, old, operation, content, identity, proof)
        operation.mkdir(mode=0o700)
        stage = operation / "new"
        stage.mkdir(mode=0o700)
        agent._fsync_dir(str(parent))
        agent._fsync_dir(str(operation))
        metadata = stage.stat(follow_symlinks=False)
        candidate = _new_candidate(old, uuid.uuid4().hex, policy)
        candidate._storage = stage, metadata.st_dev, metadata.st_ino
        manager._save_as_owner(candidate)  # the journal's staged candidate
        stopped_document = cast(dict[str, object], json.loads(content))
        stopped_document["lifecycle"] = "stopped"
        stopped = agent._json_text(stopped_document).encode("utf-8")
        if len(stopped) > _MAX_AGENT_RECORD_BYTES:
            raise AgentDeliveryError("prepared stopped record exceeds its size bound")
        with manager._pinned_parent_directory(operation, label="revive operation") as pinned_parent:
            pinned = _PinnedAgentDirectory(name, operation, pinned_parent.descriptor, pinned_parent.device, pinned_parent.inode)
            manager._atomic_snapshot_bytes(pinned, stopped, name="stopped.json")
            manager._verify_pinned_parent_directory(pinned_parent, label="revive operation")
        journal: dict[str, object] = {
            "schema": "agentctl-revive/v1", "name": name, "old_token": old.token, "new_token": candidate.token,
            "phase": "launching", "started_at": time.time(), "old_directory_device": identity[0], "old_directory_inode": identity[1],
            "new_directory_device": metadata.st_dev, "new_directory_inode": metadata.st_ino,
            "old_record_sha256": _digest(content), "stopped_record_sha256": _digest(stopped), "ready_record_sha256": None, "proof": proof,
        }
        _write_journal(manager, journal)
        with manager._pane_lock(cast(str, proof["pane_id"])):
            _read_record(manager, manager._directory(name), name, identity=identity, digest=_digest(content))
            if _proof(manager, old) != proof:
                raise AgentDeliveryError("old revive presentation changed before launch")
            try:
                _candidate_manager(manager, old, proof)._launch_interactive(candidate, policy.workspace_id, policy.environment, manager._project_workspace(),
                    startup_timeout, policy.slot_command, policy.relay_command)
                _ready(manager, candidate, old, proof)
            except (HerdrRunError, OSError, ValueError) as exc:
                candidate.lifecycle = "launch_failed"
                candidate.error = (f"revive launch failed ({launch_failure_class(str(exc))}); inspect its retained terminal" if policy.environment else str(exc))
                manager._save_as_owner(candidate)  # the journal's staged candidate
                raise AgentDeliveryError(f"revive launch failed; inspect {display_token_shapes(str(stage / 'agent.json'))} and its terminal; rerun `agentctl revive {name}`") from exc
        return _complete(manager, journal)


def restart(manager: ManagedAgents, name: str, *, when_idle: bool = False,
            wait_timeout: float = 3600.0, startup_timeout: float = 30.0,
            stop_background_tasks: bool = False,
            discard_queued_input: bool = False) -> dict[str, object]:
    """Restart one live agent in its own pane (R1 restart-when-idle): wait
    for an idle turn with nothing queued, exit the harness gracefully, then
    revive in the same pane with the recorded session. Refuses with no
    state changed when the recorded sessions disagree, when the session is
    unknown or contradicts the running argv, when queued input is in
    flight, when Muse's panel lists background items, or when Claude's
    background-task exit dialog appears.
    """
    _name(name)
    record = manager._load(name)
    # Before the session checks, any wait or any input: a switch or
    # replace journal names its Rust rerun and inspected escape,
    # and the strict pin set behind that wording also fences a
    # rename, an ordinary restart journal and a departure. A lane
    # with no captured session still hears which journal fences it
    # and which rerun works; _policy fences again before the exit.
    if (refusal := _switch_journal_refusal(manager, record)) is not None:
        raise AgentDeliveryError(refusal)
    manager._refuse_pinned_record("restart", record)
    # A restart ends in a revive, so a coordinated lane refuses here,
    # before any wait or input, rather than exiting its harness first
    # and meeting the refusal afterwards.
    manager._refuse_coordinated_lifecycle("restart", record)
    if record.pane_id is None:
        raise AgentDeliveryError(f"agent {name!r} has no recorded pane to restart in")
    if record.harness not in ("muse", "claude", "codex"):
        raise AgentDeliveryError(f"restart supports Muse, Claude, and Codex, not {record.harness!r}")
    # Before any input (#1603 agentctl-orphaned-harness): revive alone
    # would refuse only after /exit. The recorded session is the one
    # revive resumes, the launch spec included, so a running argv
    # naming another id refuses here; a sole veto-only goal pin or
    # wrapper session (#2731) has no such session, named below, and
    # exiting first would strand it or let discovery
    # choose another conversation.
    _refuse_native_session_disagreement(record)
    recorded = _recorded_revive_session(record)
    selectors = _recorded_session_selectors(record)
    if recorded is None and selectors:
        raise AgentDeliveryError(
            f"agent {name!r} has no recorded session revive can resume ("
            + ", ".join(f"{field} is {held!r}" for field, held in selectors)
            + "); refusing to restart it before its harness exits")
    derived: str | None = None
    foreground = getattr(manager.client, "foreground_session", None)
    if foreground is not None:
        try:
            derived = foreground(record.pane_id, record.harness)
        except Exception:
            derived = None
    if recorded is not None and derived is not None and recorded != derived:
        raise AgentDeliveryError(
            f"running argv resumes {derived!r}, which contradicts the recorded session "
            f"{recorded!r}; refusing to restart")
    session = recorded if recorded is not None else derived
    if session is None:
        raise AgentDeliveryError(f"no recorded or running session for {name!r}; refusing to restart without one")
    # The launch plan itself, before the exit (#1603
    # agentctl-orphaned-harness), as in the Rust edition: a running
    # argv no selector records strands Claude or Codex in revive and
    # leaves Muse discovery free to choose a neighbour. Its pinned
    # conversation must be the running one, and that pin -- not a
    # second discovery after the idle wait -- is what revive resumes.
    planned = _policy(manager, record)
    if planned.conversation != session:
        raise AgentDeliveryError(
            f"restart session {session!r} for {name!r} is not the conversation "
            f"revive would resume ({planned.conversation!r}); refusing to restart "
            "it on another one: record the running session with "
            f"`agentctl bind-session {name} {session}`, then restart again")
    identity = record.custom_process_identity
    alive = identity is not None and manager.client.process_liveness(identity) == "alive"
    if not alive:
        try:
            alive = manager.client.pane_info(record.pane_id).agent == record.harness
        except Exception:
            alive = False

    pane = record.pane_id

    def bound() -> None:
        try:
            current = manager._load(record.name)
        except Exception as error:
            raise AgentDeliveryError(
                f"{name!r} record changed while waiting to exit pane {pane}: "
                f"{error}; nothing was restarted") from error
        if (current.token != record.token or current.pane_id != pane
                or current.harness != record.harness):
            raise AgentDeliveryError(
                f"{name!r} changed while waiting to exit: its record no longer "
                f"names pane {pane} running {record.harness} under the captured "
                "generation; nothing was restarted")
        # The session proof is bound too (#1603
        # agentctl-orphaned-harness): a selector rewritten, cleared or
        # left goal-only while waiting must refuse before /exit, not in
        # the revive afterwards.
        _refuse_native_session_disagreement(current)
        if ((_recorded_session_selectors(current) or recorded is not None)
                and _recorded_revive_session(current) != session):
            raise AgentDeliveryError(
                f"{name!r} changed while waiting to exit: its record no longer "
                f"names session {session!r} under the captured generation; "
                "nothing was restarted")

    def idle() -> tuple[bool, str]:
        # Idle is the verified status `agentctl status` reports (#2838
        # agentctl-model-failure-idle), never the raw Herdr report: a Muse
        # pane whose turn ended on a model failure reads idle from its
        # pinned-process screen proof while Herdr still says working. The
        # proof reads the captured record's exact pane through its
        # workspace client, never the name: resolving the name again
        # would route through checked session resolution and scan the
        # workspace on every poll, and could land on a pane this exit
        # does not target. The record on disk is re-read around each
        # proof only to bind it to the capture, so a pane moved or a
        # generation reused while waiting refuses at once. The detail
        # names the blocker a refusal reports.
        bound()
        queue = Path(manager._queue(record.name))
        try:
            queued = sum(
                len(list((queue / lane).glob("*.json")))
                for lane in ("inbox", "inbox.v2") if (queue / lane).is_dir())
        except OSError as error:
            return False, f"queue unreadable: {error}"
        if queued:
            return False, f"{queued} prompt(s) queued"
        try:
            info = _WorkspaceClient(
                manager.client, record, check_prompt=False).pane_info(pane)
        except Exception as error:
            return False, f"pane unreadable: {error}"
        if info.pane_id != pane:
            raise AgentDeliveryError(
                f"{name!r} idle proof came from pane {info.pane_id}, not the "
                f"exit pane {pane}; nothing was restarted")
        if info.agent is not None and info.agent != record.harness:
            raise AgentDeliveryError(
                f"{name!r} pane {pane} reports {info.agent}, not the captured "
                f"{record.harness}; nothing was restarted")
        bound()
        detail = info.status
        if info.reported_status and info.reported_status != info.status:
            detail = f"{info.status} (Herdr reports {info.reported_status})"
        return info.status in ("idle", "done"), detail

    discarded_queued_input: list[str] = []
    stopped_background_items: list[str] = []
    if alive:
        deadline = time.monotonic() + wait_timeout
        # One probe per poll: its result decides the wait and names the
        # last status a deadline refusal reports.
        poll = idle()
        if not poll[0] and not when_idle:
            raise AgentDeliveryError(f"{name!r} is not idle with an empty queue (status {poll[1]}); rerun with --when-idle to wait")
        while not poll[0]:
            if time.monotonic() >= deadline:
                raise AgentDeliveryError(f"{name!r} did not become idle (last status {poll[1]}); nothing was restarted")
            time.sleep(0.25)
            poll = idle()
        time.sleep(3)
        stayed, detail = idle()
        if not stayed:
            raise AgentDeliveryError(f"{name!r} did not stay idle (status {detail}); nothing was restarted")
    # The wait above holds no lock, because a queued prompt has to
    # drain while `--when-idle` waits. Everything from the final idle
    # proof through the bare shell and the revive holds the lane's
    # lifecycle lock instead, as the Rust exit loop does: this
    # edition writes no restart journal, so the lock is the only
    # thing that keeps a Rust switch from claiming its journal
    # between the pin check and `/exit`, or between the shell and
    # the revive. `_lock` is counted for the thread that holds it,
    # so the revive's own hold nests, and the carried queue drains
    # after the lock drops, where it always did.
    with manager._lock(name):
        if alive:
            stayed, detail = idle()
            if not stayed:
                raise AgentDeliveryError(f"{name!r} did not stay idle (status {detail}); nothing was restarted")
            # Right before the exit: the harness's own queued UI inputs are
            # not in agentctl's queue and no resume replays them (#2045).
            from agentctl.queued_input import check_queued_ui_input
            queued_screen = manager.client.read(record.pane_id, source="visible", lines=200)
            discarded_queued_input = check_queued_ui_input(
                name, record.harness, queued_screen, discard_queued_input)
            # Same screen, same moment: the panel items this exit stops
            # (#2838 agentctl-model-failure-idle).
            from agentctl.background_panel import check_background_panel
            stopped_background_items = check_background_panel(
                name, record.harness, queued_screen, stop_background_tasks)
            bound()
            # A journal or a departure can land during a long idle
            # wait, and `_load` knows only revive and rename journals,
            # so the last reading before the exit asks the whole pin
            # set on the record as it stands now. The cap leaf the
            # coordination refusal takes stays a leaf in here.
            current = manager._load(record.name)
            manager._refuse_pinned_record("restart", current)
            manager._refuse_coordinated_lifecycle("restart", current)
            manager.client.send_text(record.pane_id, "/exit")
            manager.client.send_keys(record.pane_id, "Enter")
            time.sleep(0.5)
            screen = manager.client.read(record.pane_id, source="visible", lines=200)
            if "Exit and stop tasks" in screen:
                if stop_background_tasks:
                    manager.client.send_keys(record.pane_id, "Enter")
                else:
                    try:
                        manager.client.send_keys(record.pane_id, "Escape")
                    except Exception:
                        pass
                    raise AgentDeliveryError(
                        f"{name!r} has background tasks (its exit dialog appeared); finish or stop "
                        "them, note what to re-arm, then restart (or pass --stop-background-tasks "
                        "when the agent confirms they are stale)")
            shelled = False
            for attempt in range(2):
                shell_deadline = time.monotonic() + (15 if attempt == 0 else 60)
                while time.monotonic() < shell_deadline:
                    if manager.client.pane_is_idle_shell(record.pane_id):
                        shelled = True
                        break
                    time.sleep(0.25)
                if shelled:
                    break
                manager.client.send_keys(record.pane_id, "ctrl+c")
                time.sleep(1)
                manager.client.send_keys(record.pane_id, "ctrl+c")
            if not shelled:
                raise AgentDeliveryError(f"{name!r} did not exit to a bare shell; it was not restarted")
        result = revive(manager, name, expected_token=record.token, startup_timeout=startup_timeout,
                        planned_conversation=planned.conversation)
    if result.get("revived") is True:
        _deliver_carried(manager, name, result, always_report=True)
    drain_error = result.get("queued_drain_error")
    drain_error = drain_error if isinstance(drain_error, str) else None
    old_pid = None if identity is None else identity.pid
    new = manager._load(name)
    renamed = False
    try:
        manager.client.rename_agent(cast(str, new.pane_id), name)
        renamed = True
    except Exception:
        renamed = False
    slot: object = None
    if new.slot is not None:
        rebind = getattr(manager, "rebind_slot", None)
        if rebind is None:
            slot = {"owed": "this edition cannot transfer slot ownership; run `agentctl rebind-slot`"}
        else:
            try:
                rebind(name)
                slot = "transferred"
            except Exception as error:
                slot = {"owed": str(error)}
    stopped = (
        "these panel items were stopped at the restart, so re-arm what is "
        "still wanted:\n"
        + "\n".join(f"  - {item}" for item in stopped_background_items)
        if stopped_background_items
        else "re-arm what your restart note listed"
    )
    notice = (
        f"You were restarted in place (same pane, session {session}). Background shells, "
        f"monitors, internal subagents, and session-only crons did NOT survive: {stopped}. "
        f"Your slot ownership was {'transferred to the new process' if slot == 'transferred' else 'not transferred; check the restart report'}."
    )
    # A paused lane refuses an ordinary send, so its re-arm notice
    # queues internally behind whatever barrier orders the queue.
    notice_id = f"restart-{session[:8]}"
    notified = False
    # A queue nobody judged gets no re-arm notice, as in Rust,
    # where the error keeps the restart journal and stops the tail
    # before the notice. This edition writes no restart journal and
    # the revive's has already gone, so it can't offer that rerun;
    # the result below carries the error and the recovery instead,
    # which is the whole record there's left to carry it in. Work a
    # barrier merely holds isn't damage, and its notice still
    # queues behind the hold.
    if drain_error is None:
        try:
            queue = manager._directory(name) / "queue"
            if new.paused:
                if _standing_item(queue, notice_id) is None:
                    agent.queue_internal_items(
                        str(queue), manager._target(new),
                        (agent.InternalQueueItem(notice_id, notice,
                                                 send_kind="restart-notice"),),
                        recipient_agent=name, recipient_token=new.token)
            else:
                manager._send_kind(name, notice, send_kind="restart-notice",
                                   message_id=notice_id)
            notified = True
        except Exception:
            notified = False
    orientation = result.get("orientation")
    carried = result.get("queued_carried")
    carried_v2 = any(isinstance(row, dict) and row.get("lane") == "inbox.v2"
                     for row in (carried if isinstance(carried, list) else []))
    # Where the notice stands decides whether it's owed in words,
    # rather than the flag alone: a send can queue its notice and
    # still give up on a pane that won't take it yet, and an
    # earlier attempt's notice can already stand in the queue a
    # drain error kept this restart from sending over. A failed
    # or cancelled copy answers nothing, though, so it doesn't
    # suppress the wording.
    notice_item = _standing_item(manager._directory(name) / "queue", notice_id)
    notice_answered = notified or (
        notice_item is not None
        and notice_item[0] in ("pending", "inflight", "delivered"))
    notes: list[str] = []
    if drain_error is not None:
        if carried_v2:
            # The error names the damage, not an edition, and this
            # edition's own drain would only refuse the v2 work
            # again once the queue is sound. The recovery therefore
            # has to name the Rust drainer itself.
            recovery = (
                f"fix the queue by hand, then run `agentctl resume {name}` and "
                f"`agentctl drain {name}` in the Rust edition, since this "
                "edition doesn't drain inbox.v2/" if new.paused else
                f"fix the queue by hand, then run `agentctl drain {name}` in "
                "the Rust edition, since this edition doesn't drain inbox.v2/")
        else:
            recovery = (
                f"fix the queue by hand, then run `agentctl resume {name}` and "
                f"`agentctl drain {name}`" if new.paused else
                f"once the cause is fixed, run `agentctl drain {name}`, with the "
                "edition the error names where it names one")
        unread = ("paused queue couldn't be read" if new.paused
                  else "queue couldn't be judged" if carried_v2
                  else "queue couldn't be drained")
        notes.append(
            f"the harness relaunched, but its {unread} "
            f"({drain_error}), so the restart didn't send its re-arm notice "
            f"over a queue nobody judged; {recovery}"
            + ("; its re-arm notice already stands in the queue"
               if notice_answered else
               ", and tell the lane what the restart stopped, since that "
               "notice is still owed"))
    elif result.get("queued_drain") is None and carried_v2:
        # The one shape always_report still doesn't drain: carried
        # inbox.v2/ work, which this edition's drain refuses whole.
        # Its send refuses the queue on the same terms, so the
        # re-arm notice ordinarily never queues either, and
        # ``notified: false`` alone left a later Rust drain typing
        # the carried work to a lane nobody had told what its
        # restart stopped. The pending list doesn't gate the note
        # whole, either: a concurrent Rust drain can settle every
        # carried item in the window and leave newer v2 work
        # refusing the notice, and that notice is owed in words
        # even where no carried work is left to name.
        owed = ("" if notice_answered else
                "; its re-arm notice didn't queue here either, so tell the "
                "lane what the restart stopped, since that notice is still owed")
        if result.get("queued_pending"):
            notes.append(
                "the queue wasn't drained here, because this edition doesn't "
                "drain inbox.v2/; the pending work in this report waits for "
                f"the Rust drainer{owed}")
        elif owed:
            notes.append(
                "the queue wasn't drained here, because this edition doesn't "
                f"drain inbox.v2/{owed}")
    if isinstance(orientation, dict):
        _rejudge_orientation(manager._directory(name) / "queue",
                             cast(dict[str, object], orientation), new.paused)
        if orientation.get("delivered") is not True:
            untaken = "the pane wouldn't take it yet"
            notes.append(
                f"the fresh conversation's orientation ({orientation.get('message_id')}) is "
                f"{orientation.get('state')}, not delivered "
                f"({orientation.get('reason') or orientation.get('detail') or untaken}); "
                + ("its barrier keeps everything behind it from typing first until a "
                   "drain lands it or an operator answers it"
                   if _barrier_holds(manager._directory(name) / "queue",
                                     str(orientation.get("message_id")))
                   else "its barrier no longer holds the queue, so work behind it "
                        "can type"))
    new_identity = new.custom_process_identity or new.harness_identity
    # A plain restart refreshes through its revive (#1928).
    refresh_report = result.get("profile_refresh")
    replayed = [
        {"old_id": row["id"], "new_id": row["id"], "lane": row["lane"]}
        for row in (carried if isinstance(carried, list) else [])
        if isinstance(row, dict) and isinstance(row.get("id"), str)
        and isinstance(row.get("lane"), str)]
    # The whole drain, on Rust's restart terms, beside the queue
    # lists this result used to drop with it. A dead lane skips the
    # idle proof that wants an empty queue, so a carried failed
    # barrier with work behind it is an ordinary restart here, and
    # it read as a clean one: no pending id, no barrier, no cancel,
    # and empty notes, with the re-arm notice queued behind a hold
    # nothing had named.
    restarted: dict[str, object] = {
        "name": name, "action": "restarted", "pane_id": new.pane_id,
        "previous_pane_id": record.pane_id,
        "harness_pid": None if new_identity is None else new_identity.pid,
        "previous_harness_pid": old_pid, "session": session,
        "token": result.get("token"), "renamed": renamed,
        "discarded_queued_input": discarded_queued_input,
        "stopped_background_items": stopped_background_items,
        "slot_owner": slot, "notified": notified,
        "replayed_prompts": replayed,
        "queued_delivered": result.get("queued_delivered", []),
        "queued_pending": result.get("queued_pending", []),
        "queued_archived": result.get("queued_archived", []),
        "drain": result.get("queued_drain"),
        "orientation": orientation if isinstance(orientation, dict) else None,
        "orientation_gap": result.get("orientation_gap"), "notes": notes,
        "profile_refresh": (
            cast(dict[str, object], refresh_report).get("fields")
            if isinstance(refresh_report, dict) else None
        ),
    }
    if drain_error is not None:
        restarted["queued_drain_error"] = drain_error
    return restarted


def restart_team(manager: ManagedAgents, caller: str, *, when_idle: bool = False,
                 wait_timeout: float = 3600.0, startup_timeout: float = 30.0) -> dict[str, object]:
    """Restart every agent managed by `caller`, workers first and never the
    caller itself (R2 team restart). Finished lanes are skipped.
    """
    # Workers first: walk each record's managed_by edge to the caller.
    def depth_below(name: str) -> int | None:
        depth = 0
        seen: set[str] = set()
        current = name
        while current != caller:
            if current in seen or depth > 32:
                return None
            seen.add(current)
            try:
                document = json.loads((manager._directory(current) / "agent.json").read_text())
                edge = document.get("managed_by")
            except Exception:
                return None
            if edge is None:
                return None
            current = str(edge.get("agent") or "")
            if not current:
                return None
            depth += 1
        return depth if name != caller else None

    team = sorted(
        (name for name in manager._registered_names() if depth_below(name) is not None),
        key=lambda name: (-(depth_below(name) or 0), name),
    )
    rows: list[dict[str, object]] = []
    for name in team:
        try:
            record = manager._load(name)
        except Exception as error:
            rows.append({"name": name, "action": "failed", "reason": str(error)})
            continue
        if record.lifecycle != "running":
            rows.append({"name": name, "action": "skipped",
                         "reason": f"lifecycle is {record.lifecycle}, not running; finished lanes are stopped, not restarted"})
            continue
        try:
            result = manager.restart(name, when_idle=when_idle, wait_timeout=wait_timeout,
                                     startup_timeout=startup_timeout)
            rows.append({"name": name, "action": "restarted",
                         "pane_id": result.get("pane_id"), "session": result.get("session")})
        except Exception as error:
            rows.append({"name": name, "action": "failed", "reason": str(error)})
    return {"caller": caller,
            "restarted": sum(1 for row in rows if row["action"] == "restarted"),
            "agents": rows}


def revive_all(manager: ManagedAgents, *, dry_run: bool = False, startup_timeout: float = 30.0) -> dict[str, object]:
    """Plan or recover all names, retaining individual refusals in the result."""
    if not math.isfinite(startup_timeout) or not 0 < startup_timeout <= 300:
        raise AgentDeliveryError("startup timeout must be between 0 and 300 seconds")
    names = {cast(str, journal["name"]) for journal in journals(manager)}
    if manager.registry.exists():
        agent._validate_private_directory(str(manager.registry), "agent registry")
        names.update(registry_layout.names(manager.registry))
    rows: list[dict[str, object]] = []
    revived = blocked = 0
    for name in sorted(names):
        try:
            result = plan(manager, name)
            if not dry_run and result["action"] in ("revive", "recover"):
                result = revive(manager, name, expected_token=cast(str, result["token"]), startup_timeout=startup_timeout)
                _deliver_carried(manager, name, result)
                revived += 1
            elif result["action"] == "blocked":
                blocked += 1
            rows.append(result)
        except (HerdrRunError, ValueError, OSError) as exc:
            blocked += 1
            rows.append({"name": name, "action": "blocked", "reason": str(exc)})
    return {"dry_run": dry_run, "agents": rows, "revived": revived, "blocked": blocked}
