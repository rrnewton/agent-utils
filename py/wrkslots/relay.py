"""Host relay for slot-box protocol verbs (#2935, #3493).

A slot box binds the wrkslots control directory read-only, so the
owner verbs (adopt, heartbeat, write-handoff, finish, release,
transfer-owner) cannot write their events from inside the box.
The relay runs those verbs on the host instead: an in-box shim
frames the parsed request onto the ``systemd-run --pipe`` stdin,
and the host entry proves the caller from the pipe itself. The
write holder of that pipe is a process descended from the slot's
recorded owner inside the slot's own cgroup slice; the host
derives every pid from the holder, never from shim claims, and
rechecks the proof under the control locks at execution time
through the ordinary owner checks. The allowlist is the security
boundary: only the six owner verbs relay, only for the slot
whose slice the holder sits in, and coordinator claims never
relay. No persisted format changes: host writers produce the
same events, shards, sidecars, and queue items as direct runs.

``finish`` is the one relayed verb that judges a checkout: the
host runs the ordinary finish, whose clean-tree, commit-accounting,
remote-identity and path checks read the slot's own checkout from
the host side. Those reads trust the checkout's repository-local
Git configuration exactly as a coordinator's removal of the same
slot does; the box is an accident boundary, not containment, and
the guide's "Limits of the box" says so.
"""

from __future__ import annotations

import base64
import contextvars
import dataclasses
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path
from typing import TYPE_CHECKING, BinaryIO, cast

if TYPE_CHECKING:
    import argparse

    from wrkslots.cli import ActiveRecord, Config, ProcessIdentity, _RegularFileIdentity

RELAY_VERBS = frozenset(
    {"adopt", "heartbeat", "write-handoff", "finish", "release", "transfer-owner"}
)
#: Flags that make a relayed frame a coordinator claim rather than the
#: slot owner's own request. transfer-owner has always refused them on
#: the host; finish has no such flags of its own, so a frame carrying one
#: is refused by name instead of reaching the argument parser (#3493).
_COORDINATOR_CLAIM_FLAGS = ("--reopen", "--coordinator-pid", "--coordinator-authorized")
_COORDINATOR_CLAIM_VERBS = frozenset({"transfer-owner", "finish"})

HOST_MARKER_ENV = "WRKSLOTS_RELAY_HOST"
_FRAME_LIMIT = 2 * 1024 * 1024
_LOG_LIMIT_BYTES = 1024 * 1024
_START_FAILURE_MARKERS = (
    "Failed to connect to bus",
    "Failed to create bus connection",
    "Failed to start transient service",
)


def _carries_coordinator_claim(raw_arguments: list[str]) -> bool:
    """Whether any word is a coordinator-claim flag, spelled any way argparse accepts.

    Exact, ``--flag=value`` and unique-prefix spellings all count, so the
    refusal cannot be dodged by how a claim is written; words after ``--``
    are operands, not flags.
    """

    for item in raw_arguments:
        if item == "--":
            break
        if not item.startswith("--"):
            continue
        spelled = item.split("=", 1)[0]
        if len(spelled) > 2 and any(
            flag.startswith(spelled) for flag in _COORDINATOR_CLAIM_FLAGS
        ):
            return True
    return False


@dataclasses.dataclass(frozen=True)
class RelayProof:
    """A host-verified relay caller: live holder, owner, and slot."""

    holder: ProcessIdentity
    owner: ProcessIdentity
    slot: str
    proof_fd: int


_PROOF_SCOPE: contextvars.ContextVar[RelayProof | None] = contextvars.ContextVar(
    "wrkslots_relay_proof", default=None
)


def current_proof() -> RelayProof | None:
    """The relay proof for the verb running on this host, if any."""

    return _PROOF_SCOPE.get()


@dataclasses.dataclass(frozen=True)
class RelayHandoff:
    """A host-verified handoff source: canonical path, identity, bytes."""

    source_path: str
    identity: _RegularFileIdentity
    contents: bytes


_HANDOFF_SCOPE: contextvars.ContextVar[RelayHandoff | None] = contextvars.ContextVar(
    "wrkslots_relay_handoff", default=None
)


def current_handoff() -> RelayHandoff | None:
    """The host-verified handoff source for this relay, if any."""

    return _HANDOFF_SCOPE.get()


def _refuse(message: str, remedy: str) -> int:
    print(f"REFUSED: {message}", file=sys.stderr)
    print(f"REMEDY: {remedy}", file=sys.stderr)
    return 3


def assert_holder_current(proof: RelayProof) -> None:
    """Recheck the relay proof against live host evidence.

    The holder must still write the proof pipe and still descend
    from the recorded owner generation. A holder reparented by
    owner death, or a reused pid, fails here.
    """

    from wrkslots import cli

    if proof.holder not in cli._pipe_write_holders(proof.proof_fd):
        raise cli.Refusal(
            "relay proof holder no longer holds the proof pipe; "
            "the relayed command was not run"
        )
    cli._assert_process_descends_from(proof.holder, proof.owner, "relay holder")


def _encode_frame(frame: dict[str, object]) -> bytes:
    payload = json.dumps(frame, sort_keys=True).encode("utf-8")
    if len(payload) > _FRAME_LIMIT:
        raise ValueError("relay frame exceeds the size bound")
    return struct.pack(">I", len(payload)) + payload


def _read_frame(stream: BinaryIO) -> dict[str, object]:
    from wrkslots import cli

    header = stream.read(4)
    if len(header) != 4:
        raise cli.Refusal("relay frame is truncated; the relayed command was not run")
    (size,) = struct.unpack(">I", header)
    if size > _FRAME_LIMIT:
        raise cli.Refusal("relay frame exceeds the size bound; nothing was run")
    payload = stream.read(size)
    if len(payload) != size:
        raise cli.Refusal("relay frame is truncated; the relayed command was not run")
    try:
        frame = json.loads(payload.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise cli.Refusal(f"relay frame is not valid JSON: {exc}") from exc
    if not isinstance(frame, dict) or frame.get("v") != 1:
        raise cli.Refusal("relay frame has an unknown shape; nothing was run")
    return frame


def _handoff_frame(args: "argparse.Namespace") -> dict[str, object]:
    from wrkslots import cli

    requested = Path(args.from_file).absolute()
    contents, identity = cli._read_regular_file_identity(
        requested, "handoff input", cli.HANDOFF_BYTES_LIMIT
    )
    try:
        contents.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise cli.Refusal(f"handoff input is not UTF-8 text: {exc}") from exc
    source = cli._canonical_handoff_source(requested, contents, identity, "handoff input")
    cli._assert_external_handoff_source(source)
    return {
        "source_path": str(source),
        "identity": {
            "device": identity.device,
            "inode": identity.inode,
            "size": identity.size,
            "sha256": identity.sha256,
        },
        "contents_b64": base64.b64encode(contents).decode("ascii"),
    }


def _systemd_run_argv(cwd: str) -> list[str]:
    from wrkslots import sandbox

    systemd_run = shutil.which("systemd-run")
    if systemd_run is None:
        raise FileNotFoundError("systemd-run not found on PATH")
    slot = os.environ.get("WRKSLOTS_SLOT", "slot")
    unit = f"wrkslots-relay-{sandbox.systemd_escape(slot)}-{os.getpid()}-{int(time.time())}"
    return [
        systemd_run,
        "--user",
        "--quiet",
        "--collect",
        "--wait",
        "--pipe",
        "--service-type=exec",
        *sandbox.systemd_run_no_expand_args(),
        f"--unit={unit}",
        f"--working-directory={cwd}",
        f"--setenv={HOST_MARKER_ENV}=1",
        f"--setenv=PYTHONPATH={Path(__file__).resolve().parents[1]}",
        "--",
        sys.executable,
        "-m",
        "wrkslots",
    ]


def _run_host_service(frame_bytes: bytes, cwd: str) -> tuple[int, bytes, bytes]:
    """Run the host entry; tests replace this seam with an in-process pipe."""

    read_fd, write_fd = os.pipe()
    try:
        argv = _systemd_run_argv(cwd)
    except FileNotFoundError:
        os.close(read_fd)
        os.close(write_fd)
        raise
    try:
        proc = subprocess.Popen(
            argv,
            stdin=read_fd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    finally:
        os.close(read_fd)
    try:
        os.write(write_fd, frame_bytes)
        out, err = proc.communicate()
    finally:
        os.close(write_fd)
    return proc.returncode, out, err


def shim(args: "argparse.Namespace") -> int:
    """Relay one allowlisted verb from a slot box to the host."""

    from wrkslots import cli

    if os.environ.get(HOST_MARKER_ENV):
        return _refuse(
            "relay loop: the host entry never relays again",
            "run the verb outside the slot box",
        )
    frame: dict[str, object] = {
        "v": 1,
        "verb": args.command,
        "raw_arguments": list(args.raw_arguments),
        "cwd": os.getcwd(),
        "machine_env": os.environ.get("WRKSLOTS_MACHINE"),
    }
    if args.command == "write-handoff":
        try:
            frame["handoff"] = _handoff_frame(args)
        except cli.Refusal as exc:
            return _refuse(str(exc), "fix the handoff source and retry")
    try:
        frame_bytes = _encode_frame(frame)
    except ValueError as exc:
        return _refuse(str(exc), "shrink the handoff source and retry")
    for attempt in (1, 2):
        try:
            code, out, err = _run_host_service(frame_bytes, cast(str, frame["cwd"]))
        except FileNotFoundError:
            return _refuse(
                "relay cannot reach the user manager: systemd-run not found",
                "run the verb from the coordinator or restore the user manager",
            )
        except OSError as exc:
            return _refuse(
                f"relay cannot reach the user manager: {exc}",
                "run the verb from the coordinator or restore the user manager",
            )
        err_text = err.decode("utf-8", "replace")
        if attempt == 1 and "Remote peer disconnected" in err_text:
            continue
        if code != 0 and any(marker in err_text for marker in _START_FAILURE_MARKERS):
            return _refuse(
                "relay cannot reach the user manager: the host service did not start",
                "run the verb from the coordinator or restore the user manager",
            )
        sys.stdout.buffer.write(out)
        sys.stdout.buffer.flush()
        sys.stderr.buffer.write(err)
        sys.stderr.buffer.flush()
        return code
    return _refuse(
        "relay cannot reach the user manager: the connection dropped twice",
        "run the verb from the coordinator or restore the user manager",
    )


def _log_path(config: Config) -> Path:
    return config.control / "relay-log" / f"{config.machine}.jsonl"


def _append_log(config: Config, record: dict[str, object]) -> None:
    path = _log_path(config)
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        if path.stat().st_size > _LOG_LIMIT_BYTES:
            path.replace(path.with_suffix(".jsonl.1"))
    except OSError:
        pass
    line = (json.dumps(record, sort_keys=True) + "\n").encode("utf-8")
    fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
    try:
        os.write(fd, line)
        os.fsync(fd)
    finally:
        os.close(fd)


def _capture_proof(
    config: Config, record: ActiveRecord, owner: ProcessIdentity, proof_fd: int
) -> RelayProof:
    from wrkslots import cli

    for holder in cli._pipe_write_holders(proof_fd):
        try:
            cli._assert_process_descends_from(holder, owner, "relay holder")
        except cli.Refusal:
            continue
        if not cli._cgroup_in_slot_box(
            holder.cgroup_path, record.slot_type, record.slot
        ):
            continue
        return RelayProof(holder=holder, owner=owner, slot=record.slot, proof_fd=proof_fd)
    raise cli.Refusal(
        "relay proof refused: no live pipe holder descended from the "
        f"recorded owner of slot {record.slot} inside its slot slice; "
        "the relayed command was not run"
    )


def _verify_handoff(frame: dict[str, object], proof: RelayProof, config: Config, record: ActiveRecord) -> RelayHandoff:
    from wrkslots import cli

    raw = frame.get("handoff")
    if not isinstance(raw, dict):
        raise cli.Refusal("relay frame carries no handoff source; nothing was run")
    try:
        contents = base64.b64decode(str(raw["contents_b64"]), validate=True)
        claimed = cast(dict[str, object], raw["identity"])
        claimed_identity = cli._RegularFileIdentity(
            device=int(cast(int, claimed["device"])),
            inode=int(cast(int, claimed["inode"])),
            size=int(cast(int, claimed["size"])),
            sha256=str(claimed["sha256"]),
        )
    except (KeyError, TypeError, ValueError) as exc:
        raise cli.Refusal(f"relay handoff source is malformed: {exc}") from exc
    if len(contents) > cli.HANDOFF_BYTES_LIMIT:
        raise cli.Refusal("relay handoff source exceeds the size bound")
    digest = hashlib.sha256(contents).hexdigest()
    if digest != claimed_identity.sha256 or len(contents) != claimed_identity.size:
        raise cli.Refusal(
            "relay handoff source digest mismatch; the relayed command was not run"
        )
    try:
        contents.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise cli.Refusal(f"handoff input is not UTF-8 text: {exc}") from exc
    source_path = cast(str, raw["source_path"])
    candidates = [Path(source_path), Path(f"/proc/{proof.holder.pid}/root{source_path}")]
    home = Path.home()
    try:
        relative = Path(source_path).relative_to(home)
    except ValueError:
        relative = None
    if relative is not None:
        from wrkslots import slotimage

        image = slotimage.load(config.control, record.slot_type, record.slot)
        state_directory = (
            image.state_mount
            if image is not None
            else config.control / "slot-state" / record.slot_type / record.slot
        )
        layer_home = state_directory / "home"
        candidates.insert(0, layer_home / relative)
    for candidate in candidates:
        try:
            host_contents, host_identity = cli._read_regular_file_identity(
                candidate, "handoff input", cli.HANDOFF_BYTES_LIMIT
            )
        except (cli.Refusal, OSError):
            continue
        if host_contents == contents and host_identity == claimed_identity:
            cli._assert_external_handoff_source(candidate)
            return RelayHandoff(
                source_path=source_path,
                identity=host_identity,
                contents=contents,
            )
    raise cli.Refusal(
        "relay handoff source cannot be verified on the host; "
        "the relayed command was not run"
    )


def host_entry() -> int:
    """Run one relayed verb on the host after proving the caller."""

    from wrkslots import cli

    proof_fd = 0
    try:
        frame = _read_frame(sys.stdin.buffer)
        verb = frame.get("verb")
        if verb not in RELAY_VERBS:
            raise cli.Refusal(f"relay refuses verb {verb!r}; nothing was run")
        raw_arguments = frame.get("raw_arguments")
        if not isinstance(raw_arguments, list) or not all(
            isinstance(item, str) for item in raw_arguments
        ):
            raise cli.Refusal("relay frame arguments are malformed; nothing was run")
        if verb in _COORDINATOR_CLAIM_VERBS and _carries_coordinator_claim(
            raw_arguments
        ):
            raise cli.Refusal(
                f"relay refuses coordinator claims on {verb}; "
                "run it from the coordinator"
            )
        cwd = str(frame.get("cwd") or "/")
        os.chdir(cwd)
        if frame.get("machine_env"):
            os.environ["WRKSLOTS_MACHINE"] = str(frame["machine_env"])
        parser = cli._build_parser()
        args = parser.parse_args(raw_arguments)
        args.raw_arguments = raw_arguments
        if args.command != verb:
            raise cli.Refusal("relay frame verb does not match its arguments")
        if verb == "finish" and (
            args.dry_run or any(value is None for value in (
                args.agent, args.owner_pid, args.expected_generation, args.validation
            ))
        ):
            raise cli.Refusal("finish relay requires the owner and handoff arguments")
        if args.wait_lock is None:
            args.wait_lock = 30.0
            args.wait_lock_defaulted = True
        else:
            args.wait_lock_defaulted = False
        config = cli._load_config(args.project_root, args.machine)
        state = cli._load_active(config)
        record = next((item for item in state.slots if item.slot == args.slot), None)
        if record is None:
            raise cli.Refusal(f"slot {args.slot} is not in the active records")
        if verb in ("adopt", "transfer-owner"):
            owner = cli._read_process_identity(args.owner_pid)
        else:
            if record.owner is None:
                raise cli.Refusal(
                    f"slot {record.slot} has no bound owner process; adopt it first"
                )
            owner = record.owner
            supplied = cli._read_process_identity(args.owner_pid)
            if supplied != owner:
                raise cli.Refusal(
                    f"owner process generation mismatch for slot {record.slot}"
                )
        proof = _capture_proof(config, record, owner, proof_fd)
        if verb == "write-handoff":
            args._relay_handoff = _verify_handoff(frame, proof, config, record)
        _append_log(
            config,
            {
                "event": "accepted",
                "slot": record.slot,
                "verb": verb,
                "argv": raw_arguments,
                "holder_pid": proof.holder.pid,
                "holder_start_ticks": proof.holder.start_ticks,
                "owner_pid": owner.pid,
                "cwd": cwd,
                "at": cli._utc_now(),
            },
        )
    except cli.Refusal as exc:
        remedy = getattr(exc, "remedy", None) or "fix the relay caller and retry"
        return _refuse(str(exc), remedy)
    except OSError as exc:
        return _refuse(f"relay host entry failed: {exc}", "run the verb outside the box")
    token = _PROOF_SCOPE.set(proof)
    handoff_token = _HANDOFF_SCOPE.set(getattr(args, "_relay_handoff", None))
    try:
        code = cli.main(raw_arguments)
    finally:
        _HANDOFF_SCOPE.reset(handoff_token)
        _PROOF_SCOPE.reset(token)
    try:
        _append_log(
            config,
            {
                "event": "verdict",
                "slot": record.slot,
                "verb": verb,
                "exit_code": code,
                "at": cli._utc_now(),
            },
        )
    except OSError as exc:
        print(f"wrkslots: note: relay verdict log failed: {exc}", file=sys.stderr)
    return code
