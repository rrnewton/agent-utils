"""Host relay for ``agentctl send`` from a slot box (#2935 Slice 2).

A slot box binds the registry read-only, so send cannot take its
lifecycle lock or enqueue there. The shim frames the send onto the
``systemd-run --pipe`` stdin; the host entry proves the sender from
the pipe itself: a live write holder whose nearest registered
harness ancestor is the sender record, inside that record's slot
slice. The host stamps the sender header itself and re-asserts the
proof under the target lifecycle lock before enqueue. Shim text is
data; a forged header in the body stays below the host header.
"""

from __future__ import annotations

import contextvars
import dataclasses
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import TYPE_CHECKING, BinaryIO, cast

if TYPE_CHECKING:
    import argparse

HOST_MARKER_ENV = "AGENTCTL_RELAY_HOST"
_FRAME_LIMIT = 8 * 1024 * 1024
_LOG_LIMIT_BYTES = 1024 * 1024
_START_FAILURE_MARKERS = (
    "Failed to connect to bus",
    "Failed to create bus connection",
    "Failed to start transient service",
)


@dataclasses.dataclass(frozen=True)
class RelayProof:
    """A host-verified send caller: holder generation and sender record."""

    holder_pid: int
    holder_start_ticks: int
    sender: str
    sender_token: str
    sender_identity: tuple[int, int]
    slot: str | None
    proof_fd: int


_PROOF_SCOPE: contextvars.ContextVar[RelayProof | None] = contextvars.ContextVar(
    "agentctl_relay_proof", default=None
)


def current_proof() -> RelayProof | None:
    """The relay proof for the send running on this host, if any."""

    return _PROOF_SCOPE.get()


def box_kind() -> str | None:
    """Which wrkslots box this process runs in: ``slot``, ``coordinator``, or None."""

    sandbox = os.environ.get("WRKSLOTS_SANDBOX")
    if sandbox == "cgroup":
        return None
    if sandbox in ("userns", "root"):
        return "coordinator" if os.environ.get("WRKSLOTS_BOX") else "slot"
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime and Path(runtime, "wrkslots").is_mount():
        return "coordinator" if os.environ.get("WRKSLOTS_BOX") else "slot"
    return None


def _refuse(message: str, remedy: str) -> int:
    print(f"agentctl send: refused: {message}", file=sys.stderr)
    print(f"remedy: {remedy}", file=sys.stderr)
    return 3


def _pipe_write_holders(fd: int) -> list[tuple[int, int]]:
    """``(pid, start_ticks)`` of live write holders of the proof pipe."""

    from agentctl import sender_header

    try:
        target = os.readlink(f"/proc/self/fd/{fd}")
    except OSError:
        return []
    if not (target.startswith("pipe:[") and target.endswith("]")):
        return []
    holders: list[tuple[int, int]] = []
    euid = os.geteuid()
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            if entry.stat().st_uid != euid:
                continue
            for candidate in (entry / "fd").iterdir():
                if os.readlink(candidate) != target:
                    continue
                info = (entry / "fdinfo" / candidate.name).read_text()
                flags_line = next(
                    (line for line in info.splitlines() if line.startswith("flags:")), ""
                )
                flags = int(flags_line.split()[1], 8)
                if flags & 0o3 not in (1, 2):
                    continue
                links = sender_header.ancestry(pid=int(entry.name))
                if links:
                    holders.append(links[0])
        except (OSError, ValueError, IndexError):
            continue
    return sorted(set(holders))


def _cgroup_path(pid: int) -> str:
    try:
        for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
            if line.startswith("0::"):
                return line[3:]
    except OSError:
        pass
    return ""


def _slice_slot(cgroup_path: str) -> str | None:
    """The agent slot named by a `wrkslots-<slot>.slice` cgroup component."""

    for component in cgroup_path.split("/"):
        marker = "wrkslots-"
        index = component.find(marker)
        if index < 0 or not component.endswith(".slice"):
            continue
        label = component[index + len(marker) : -len(".slice")]
        label = label.replace("\\x2d", "-").replace("\\x3a", ":")
        if ":" in label:
            continue
        if label:
            return label
    return None


def assert_current(proof: RelayProof) -> None:
    """Recheck the relay proof against live host evidence."""

    if (proof.holder_pid, proof.holder_start_ticks) not in _pipe_write_holders(
        proof.proof_fd
    ):
        raise ValueError(
            "relay proof holder no longer holds the proof pipe; the send was not run"
        )
    if _slice_slot(_cgroup_path(proof.holder_pid)) != proof.slot and proof.slot is not None:
        raise ValueError(
            "relay proof holder is outside the sender slot slice; the send was not run"
        )


def _encode_frame(frame: dict[str, object]) -> bytes:
    payload = json.dumps(frame, sort_keys=True).encode("utf-8")
    if len(payload) > _FRAME_LIMIT:
        raise ValueError("relay frame exceeds the size bound")
    return struct.pack(">I", len(payload)) + payload


def _read_frame() -> dict[str, object]:
    stream = cast(BinaryIO, getattr(sys.stdin, "buffer", sys.stdin))
    header = stream.read(4)
    if len(header) != 4:
        raise ValueError("relay frame is truncated; the send was not run")
    (size,) = struct.unpack(">I", header)
    if size > _FRAME_LIMIT:
        raise ValueError("relay frame exceeds the size bound; nothing was run")
    payload = stream.read(size)
    if len(payload) != size:
        raise ValueError("relay frame is truncated; the send was not run")
    frame = json.loads(payload.decode("utf-8"))
    if not isinstance(frame, dict) or frame.get("v") != 1:
        raise ValueError("relay frame has an unknown shape; nothing was run")
    return frame


def _systemd_escape(text: str) -> str:
    result = subprocess.run(
        ["systemd-escape", text], capture_output=True, text=True, check=False, timeout=30
    )
    if result.returncode != 0:
        raise ValueError(f"cannot escape relay unit name: {result.stderr.strip()}")
    return result.stdout.strip()


def _systemd_run_argv(cwd: str) -> list[str]:
    systemd_run = shutil.which("systemd-run")
    if systemd_run is None:
        raise FileNotFoundError("systemd-run not found on PATH")
    slot = os.environ.get("WRKSLOTS_SLOT", "slot")
    unit = f"agentctl-relay-{_systemd_escape(slot)}-{os.getpid()}-{int(time.time())}"
    package_root = Path(__file__).resolve().parents[1]
    return [
        systemd_run,
        "--user",
        "--quiet",
        "--collect",
        "--wait",
        "--pipe",
        "--service-type=exec",
        "--expand-environment=no",
        f"--unit={unit}",
        f"--working-directory={cwd}",
        f"--setenv={HOST_MARKER_ENV}=1",
        f"--setenv=PYTHONPATH={package_root}",
        "--",
        sys.executable,
        "-m",
        "agentctl",
    ]


def _run_host_service(frame_bytes: bytes, cwd: str) -> tuple[int, bytes, bytes]:
    read_fd, write_fd = os.pipe()
    try:
        argv = _systemd_run_argv(cwd)
    except FileNotFoundError:
        os.close(read_fd)
        os.close(write_fd)
        raise
    try:
        proc = subprocess.Popen(
            argv, stdin=read_fd, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
    finally:
        os.close(read_fd)
    try:
        os.write(write_fd, frame_bytes)
        out, err = proc.communicate()
    finally:
        os.close(write_fd)
    return proc.returncode, out, err


def shim(args: "argparse.Namespace", text: str) -> int:
    """Relay one send from a slot box to the host."""

    if os.environ.get(HOST_MARKER_ENV):
        return _refuse(
            "relay loop: the host entry never relays again",
            "run the send outside the slot box",
        )
    if args.herdr_bin != "herdr":
        return _refuse(
            "relay does not carry a caller-chosen --herdr-bin; the host resolves Herdr itself",
            "drop --herdr-bin or run the send outside the slot box",
        )
    frame: dict[str, object] = {
        "v": 1,
        "verb": "send",
        "cwd": os.getcwd(),
        "registry": str(Path(args.registry).resolve()),
        "agentctl_agent_env": os.environ.get("AGENTCTL_AGENT"),
        "target": {"kind": "name", "name": args.name},
        "text": text,
        "message_id": args.message_id,
        "supersede_key": args.supersede_key,
        "model": args.model,
        "queue_only": bool(getattr(args, "queue_only", False)),
        "options": {
            key: getattr(args, key)
            for key in ("ready_timeout", "working_timeout", "max_attempts", "deadline")
            if hasattr(args, key)
        },
        "deliver_while_working": bool(getattr(args, "deliver_while_working", False)),
    }
    try:
        frame_bytes = _encode_frame(frame)
    except ValueError as exc:
        return _refuse(str(exc), "shrink the message and retry")
    for attempt in (1, 2):
        try:
            code, out, err = _run_host_service(frame_bytes, str(frame["cwd"]))
        except (FileNotFoundError, OSError) as exc:
            return _refuse(
                f"relay cannot reach the user manager: {exc}",
                "run the send from the coordinator or restore the user manager",
            )
        err_text = err.decode("utf-8", "replace")
        if attempt == 1 and "Remote peer disconnected" in err_text:
            continue
        if code != 0 and any(marker in err_text for marker in _START_FAILURE_MARKERS):
            return _refuse(
                "relay cannot reach the user manager: the host service did not start",
                "run the send from the coordinator or restore the user manager",
            )
        sys.stdout.buffer.write(out)
        sys.stdout.buffer.flush()
        sys.stderr.buffer.write(err)
        sys.stderr.buffer.flush()
        return code
    return _refuse(
        "relay cannot reach the user manager: the connection dropped twice",
        "run the send from the coordinator or restore the user manager",
    )


def _log_path(registry: Path) -> Path:
    return registry / ".relay-log" / "send.jsonl"


def _append_log(registry: Path, record: dict[str, object]) -> None:
    path = _log_path(registry)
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


def _capture_proof(registry: Path, claimed_env: object) -> RelayProof:
    from agentctl.subagents import ManagedAgents

    manager = ManagedAgents.__new__(ManagedAgents)
    manager.registry = registry
    for pid, start in _pipe_write_holders(0):
        sender = manager.agent_for_holder_pid(pid)
        if sender is None:
            continue
        record = manager._load(sender)
        slot = record.slot
        slice_slot = _slice_slot(_cgroup_path(pid))
        if slot is not None and slice_slot != slot:
            continue
        if slot is None:
            identity = record.harness_identity or record.custom_process_identity
            if identity is None or _slice_slot(_cgroup_path(identity.pid)) != slice_slot:
                continue
        if isinstance(claimed_env, str) and claimed_env and claimed_env != sender:
            raise ValueError(
                "relay proof refused: AGENTCTL_AGENT does not match the proved sender"
            )
        identity = record.harness_identity or record.custom_process_identity
        if identity is None:
            continue
        return RelayProof(
            holder_pid=pid,
            holder_start_ticks=start,
            sender=sender,
            sender_token=record.token,
            sender_identity=(identity.pid, identity.starttime_ticks),
            slot=slot,
            proof_fd=0,
        )
    raise ValueError(
        "relay proof refused: no live pipe holder names a registered sender "
        "inside its slot slice; the send was not run"
    )


def host_entry() -> int:
    """Run one relayed send on the host after proving the sender."""

    from agentctl import cli as cli_module

    try:
        frame = _read_frame()
        if frame.get("verb") != "send":
            raise ValueError(f"relay refuses verb {frame.get('verb')!r}; nothing was run")
        registry = Path(str(frame["registry"]))
        text = frame["text"]
        if not isinstance(text, str):
            raise ValueError("relay frame text is malformed; nothing was run")
        target = frame["target"]
        if not isinstance(target, dict) or target.get("kind") != "name":
            raise ValueError("relay frame target is malformed; nothing was run")
        name = str(target["name"])
        os.chdir(str(frame["cwd"]))
        proof = _capture_proof(registry, frame.get("agentctl_agent_env"))
        _append_log(
            registry,
            {
                "event": "accepted",
                "sender": proof.sender,
                "slot": proof.slot,
                "target": name,
                "queue_only": bool(frame.get("queue_only")),
                "holder_pid": proof.holder_pid,
                "prompt_bytes": len(text.encode("utf-8")),
                "prompt_sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
            },
        )
    except (ValueError, OSError, KeyError) as exc:
        return _refuse(str(exc), "fix the relay caller and retry")
    log_dir = registry / ".relay-log"
    log_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", encoding="utf-8", dir=log_dir, prefix="prompt-", delete=False
    ) as prompt_file:
        prompt_file.write(text)
        prompt_path = prompt_file.name
    argv = ["--registry", str(registry), "send", name, "--file", prompt_path]
    if frame.get("message_id") is not None:
        argv += ["--message-id", str(frame["message_id"])]
    if frame.get("supersede_key") is not None:
        argv += ["--supersede-key", str(frame["supersede_key"])]
    if frame.get("model") is not None:
        argv += ["--model", str(frame["model"])]
    if frame.get("queue_only"):
        argv.append("--queue-only")
    options = frame.get("options")
    if isinstance(options, dict):
        for key in ("ready_timeout", "working_timeout", "max_attempts", "deadline"):
            if options.get(key) is not None:
                argv += [f"--{key.replace('_', '-')}", str(options[key])]
    if frame.get("deliver_while_working"):
        argv.append("--deliver-while-working")
    token = _PROOF_SCOPE.set(proof)
    try:
        code = cli_module.main(argv)
    finally:
        _PROOF_SCOPE.reset(token)
        Path(prompt_path).unlink(missing_ok=True)
    try:
        _append_log(
            registry,
            {"event": "verdict", "sender": proof.sender, "target": name, "exit_code": code},
        )
    except OSError as exc:
        print(f"agentctl: note: relay verdict log failed: {exc}", file=sys.stderr)
    return code
