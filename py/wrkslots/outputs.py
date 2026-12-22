"""Declared slot outputs, collection receipts, and teardown readiness.

This is the first slice of ``#3340 ephemeral-agent-slots`` (#3341
slot-output-collection), and it follows the job farm's rule rather than
inventing a second one. An output is a file somebody declared and the
infrastructure collected, with a receipt naming the bytes that left the
slot. Everything else in a slot is internal state, which is what makes a
slot deletable once its code is committed and its outputs are somewhere
durable that isn't its working directory.

Collection speaks farmd's host-store plugin protocol
(``farmd/host-store-request/v1``), so the plugin a host writes for its
object store serves farm jobs and slots alike, and no store, bucket, or
credential name enters this tree. The plugin sees content, not work: a
hash, a size, a content-derived key, and one staging path. Wrkslots'
declaration is the authorization, the same relationship cache custody
already has between the two tools.

Nothing here deletes anything. ``check_collected`` says whether a slot's
outputs are collected and current, and it returns the verified record in
the same read, so the CLI gate (#3344 output-removal-gate) never records
a receipt it judged in one read and copied in another. A slot with no
declaration keeps the existing rules, because stranding every slot that
never opted in isn't this slice.

Slots diverge from farm jobs in one place. A job's oversized output drops
and the job still ends, because the alternative loses the small
provenance that explains the failure. A slot's collection refuses
instead, since the slot is still there and a partial collection that
reads as success is exactly what would let a later teardown delete the
part that didn't fit.
"""

from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import signal
import stat
import subprocess
import tempfile
from collections.abc import Callable, Iterator, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

DECLARATION_SCHEMA = "wrkslots/output-declaration/v1"
RECEIPT_SCHEMA = "wrkslots/output-receipt/v1"
#: farmd's host-store plugin protocol, shared byte for byte.
STORE_PLUGIN_SCHEMA = "farmd/host-store-plugin/v1"
STORE_REQUEST_SCHEMA = "farmd/host-store-request/v1"
STORE_UPLOAD_SCHEMA = "farmd/host-upload/v1"
STORE_RECEIPT_SCHEMA = "farmd/host-store-receipt/v1"
#: The reserved root naming a slot's build cache, beside checkout names.
BUILD_CACHE_ROOT = "build-cache"
#: farmd caps a job at 64 declared outputs; a slot needs no more.
MAX_OUTPUTS = 64
_PLUGIN_STDOUT_CAP = 64 * 1024
_RECORD_CAP = 1024 * 1024
_HASH_RE = re.compile(r"[0-9a-f]{64}\Z")
_ENV_KEY_RE = re.compile(r"[A-Za-z0-9_]+\Z")
_CHUNK = 1024 * 1024


class OutputError(ValueError):
    """An output declaration, collection, or record refused by name."""


@dataclass(frozen=True)
class Declared:
    """One declared output: a root, a path under it, and whether it's owed."""

    root: str
    path: str
    required: bool = True

    def label(self) -> str:
        """Return the declared output name."""
        return f"{self.root}={self.path}"


@dataclass(frozen=True)
class CollectedOutput:
    """One output a receipt proves reached the store, rehashed current."""

    root: str
    path: str
    required: bool
    size: int
    sha256: str
    key: str

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {
            "root": self.root,
            "path": self.path,
            "required": self.required,
            "bytes": self.size,
            "sha256": self.sha256,
            "key": self.key,
        }


@dataclass(frozen=True)
class MissingOutput:
    """One declared output the receipt names missing, still absent."""

    root: str
    path: str

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {"root": self.root, "path": self.path}


@dataclass(frozen=True)
class CollectedOutputs:
    """The handoff's ``collected_outputs`` record (#3344, schema level 4).

    Entries keep declaration order, which is sorted by root and path.
    An empty pair of lists is the ``--none`` slot: somebody said its
    commits are the only result, and collection confirmed it.
    """

    declaration_sha256: str
    collected_at: str
    missing: tuple[MissingOutput, ...] = ()
    outputs: tuple[CollectedOutput, ...] = ()

    def to_obj(self) -> dict[str, object]:
        """To obj."""
        return {
            "declaration_sha256": self.declaration_sha256,
            "collected_at": self.collected_at,
            "missing": [item.to_obj() for item in self.missing],
            "outputs": [item.to_obj() for item in self.outputs],
        }

    @classmethod
    def from_obj(cls, value: object, label: str = "collected_outputs") -> "CollectedOutputs":
        """Parse one handoff record strictly, or refuse it by name."""

        return _collected_outputs_from_obj(value, label)


@dataclass(frozen=True)
class CheckedOutputs:
    """One gate read: whether a declaration exists, its problems, and,
    only when there are none, the verified collected record.

    ``declaration_present`` stays true for a malformed declaration, so a
    caller can't mistake a broken opt-in for a older slot.
    """

    declaration_present: bool
    problems: tuple[dict[str, object], ...] = ()
    collected: CollectedOutputs | None = None


@dataclass(frozen=True)
class SlotOutputs:
    """Where one slot generation's declaration and receipt live."""

    directory: Path
    machine: str
    slot: str
    generation: int
    agent: str

    @property
    def declaration_path(self) -> Path:
        """Declaration path."""
        return self.directory / f"declaration.{self.generation}.json"

    @property
    def receipt_path(self) -> Path:
        """Receipt path."""
        return self.directory / f"receipt.{self.generation}.json"


def slot_outputs(
    control: Path, machine: str, slot: str, generation: int, agent: str
) -> SlotOutputs:
    """One generation's output records, outside the slot and the registry.

    A collection that grows with use gets its own directory, so these live
    under ``outputs/<machine>/<slot>/`` rather than beside the control
    directory's fixed files. The caller has already validated the names.
    """

    return SlotOutputs(
        directory=control / "outputs" / machine / slot,
        machine=machine,
        slot=slot,
        generation=generation,
        agent=agent,
    )


def safe_output_path(path: str) -> bool:
    """Whether ``path`` is a declared output path, by farmd's rules.

    Relative, bounded, no ``..`` or empty part, no control character or
    backslash, and nothing inside a Git directory. A handoff isn't an
    output either; it has its own sidecar and its own reader.
    """

    if not path or len(path) > 512 or path.startswith("/"):
        return False
    if any(ord(char) < 32 or ord(char) == 127 or char == "\\" for char in path):
        return False
    parts = path.split("/")
    if any(not part or len(part) > 255 or part in (".", "..", ".git") for part in parts):
        return False
    return not parts[-1].startswith("HANDOFF")


def parse_output(text: str, *, required: bool) -> Declared:
    """One ``ROOT=RELPATH`` argument, or a refusal naming what was wrong."""

    root, separator, path = text.partition("=")
    if not separator or not root or not path:
        raise OutputError(
            f"invalid output {text!r}: name one as ROOT=RELPATH, where ROOT is a "
            f"checkout name or {BUILD_CACHE_ROOT}, for example repo=out/report.json"
        )
    if not safe_output_path(path):
        raise OutputError(
            f"invalid output path {path!r}: an output is a relative path with no '..', "
            "empty part, Git directory, or handoff name, and it's one regular file "
            "rather than a tree"
        )
    return Declared(root=root, path=path, required=required)


def declaration_digest(outputs: Sequence[Declared]) -> str:
    """The canonical hash a receipt binds, so a later declaration shows."""

    lines = "\n".join(
        f"{item.root}\0{item.path}\0{'required' if item.required else 'optional'}"
        for item in outputs
    )
    return hashlib.sha256(
        b"wrkslots/output-declaration/v1\0" + lines.encode("utf-8")
    ).hexdigest()


def _sorted(outputs: Sequence[Declared]) -> tuple[Declared, ...]:
    return tuple(sorted(outputs, key=lambda item: (item.root, item.path)))


@contextlib.contextmanager
def locked(record: SlotOutputs) -> Iterator[None]:
    """Serialize declaration and collection for one slot.

    This lock is the outputs directory's own, never the registry's.
    Collection runs a store plugin, which is slow work, and holding the
    mutation locks through it would stall every other slot on the host.
    """

    record.directory.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(record.directory / ".lock", os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        yield
    finally:
        os.close(descriptor)


def _write_json(path: Path, document: Mapping[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(
        prefix=path.name + ".", suffix=".tmp", dir=str(path.parent)
    )
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(document, handle, indent=2, sort_keys=True)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temporary)
        raise


def _read_record(path: Path, label: str) -> dict[str, object] | None:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise OutputError(f"cannot inspect {label} {path}: {exc}") from exc
    if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
        raise OutputError(f"{label} {path} isn't a regular file")
    if info.st_size > _RECORD_CAP:
        raise OutputError(f"{label} {path} is {info.st_size} bytes, over the record cap")
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise OutputError(f"{label} {path} can't be read as JSON: {exc}") from exc
    if not isinstance(value, dict):
        raise OutputError(f"{label} {path} isn't a JSON object")
    return value


def _check_identity(
    document: Mapping[str, object], record: SlotOutputs, label: str, schema: str
) -> None:
    expected: dict[str, object] = {
        "schema": schema,
        "machine": record.machine,
        "slot": record.slot,
        "generation": record.generation,
        "agent": record.agent,
    }
    for key, want in expected.items():
        if document.get(key) != want:
            raise OutputError(
                f"{label} names {key} {document.get(key)!r}, not {want!r}; a record "
                "from another slot, agent, or generation proves nothing about this one"
            )


def _declared_from(value: object, label: str) -> tuple[Declared, ...]:
    if not isinstance(value, list) or len(value) > MAX_OUTPUTS:
        raise OutputError(f"{label} outputs isn't a list of at most {MAX_OUTPUTS}")
    outputs: list[Declared] = []
    for index, entry in enumerate(value):
        if not isinstance(entry, dict) or set(entry) != {"root", "path", "required"}:
            raise OutputError(f"{label} outputs[{index}] doesn't hold exactly root, path, required")
        root, path, required = entry["root"], entry["path"], entry["required"]
        if not isinstance(root, str) or not root or not isinstance(path, str):
            raise OutputError(f"{label} outputs[{index}] names no root and path")
        if not isinstance(required, bool) or not safe_output_path(path):
            raise OutputError(f"{label} outputs[{index}] path {path!r} isn't a safe output path")
        outputs.append(Declared(root=root, path=path, required=required))
    if len({(item.root, item.path) for item in outputs}) != len(outputs):
        raise OutputError(f"{label} declares one output twice")
    return _sorted(outputs)


def load_declaration(record: SlotOutputs) -> tuple[Declared, ...] | None:
    """This generation's declaration, or ``None`` when nobody declared.

    An empty tuple is a different answer: somebody said this slot produces
    no outputs beyond its commits.
    """

    # Only this generation's file answers. An advance that continues
    # the work carries the records across explicitly (prepare_carry),
    # while recycle deliberately doesn't, and filenames alone can't
    # tell those apart: inferring a carry here governed a recycled
    # slot with its predecessor's declaration, forged agent and all.
    document = _read_record(record.declaration_path, "output declaration")
    if document is None:
        return None
    _check_identity(document, record, "output declaration", DECLARATION_SCHEMA)
    return _declared_from(document.get("outputs"), "output declaration")


def declare(
    record: SlotOutputs,
    added: Sequence[Declared],
    roots: Mapping[str, Path],
    *,
    none: bool = False,
) -> tuple[Declared, ...]:
    """Grow one generation's declaration, refusing anything that shrinks it.

    A declaration you can withdraw at teardown time isn't a promise anyone
    can rely on, so this adds outputs and refuses to remove one or to turn
    a required output optional. Redeclaring the same output the same way is
    a no-op, because a coordinator and an agent may both name it.
    """

    if none and added:
        raise OutputError("--none says this slot produces no outputs, so it takes no --output")
    if not none and not added:
        raise OutputError(
            "declare at least one --output ROOT=RELPATH, or --none when this slot's "
            "commits are its only result"
        )
    for item in added:
        if item.root not in roots:
            named = ", ".join(sorted(roots)) or "none"
            raise OutputError(
                f"output {item.label()} names root {item.root!r}, which this slot "
                f"doesn't have; its roots are {named}"
            )
    existing = load_declaration(record) or ()
    if none and existing:
        raise OutputError(
            "this slot already declares outputs, so --none can't withdraw them; "
            "collect what it owes instead"
        )
    merged = {(item.root, item.path): item for item in existing}
    for item in added:
        before = merged.get((item.root, item.path))
        if before is not None and before.required and not item.required:
            raise OutputError(
                f"output {item.label()} is already declared required, and a later "
                "declaration can't make it optional"
            )
        if before is None or item.required:
            merged[(item.root, item.path)] = item
    outputs = _sorted(tuple(merged.values()))
    if len(outputs) > MAX_OUTPUTS:
        raise OutputError(
            f"this slot would declare {len(outputs)} outputs, over the cap of "
            f"{MAX_OUTPUTS}; archive a directory of results under one fixed name"
        )
    _write_json(
        record.declaration_path,
        {
            "schema": DECLARATION_SCHEMA,
            "machine": record.machine,
            "slot": record.slot,
            "generation": record.generation,
            "agent": record.agent,
            "outputs": [
                {"root": item.root, "path": item.path, "required": item.required}
                for item in outputs
            ],
        },
    )
    return outputs


def content_key(sha256: str) -> str:
    """Farmd's content key. A plugin may prefix its own namespace inside
    its store, but it may not choose or report a different key."""

    return f"objects/sha256/{sha256[:2]}/{sha256}"


class StorePlugin:
    """One operator-configured host-store plugin, handshaken before use.

    No shell, an absolute program, a cleared environment plus exactly what
    the operator named, the verb as the final argument, one JSON request on
    stdin, and a deadline after which the whole process group dies. A
    wrapper's store client must not outlive its transfer.
    """

    def __init__(
        self,
        argv: Sequence[str],
        environment: Mapping[str, str] | None = None,
        *,
        timeout_seconds: float = 600.0,
    ) -> None:
        env = dict(environment or {})
        if (
            not argv
            or not Path(argv[0]).is_absolute()
            or any("\0" in argument for argument in argv)
            or any(not _ENV_KEY_RE.match(key) or "\0" in value for key, value in env.items())
            or not 0.1 <= timeout_seconds <= 7 * 86_400
        ):
            raise OutputError(
                "the store plugin needs an absolute program, plain environment names, "
                "and a timeout between 0.1 seconds and a week"
            )
        self.argv = tuple(argv)
        self.environment = env
        self.timeout_seconds = timeout_seconds
        # A handshake isn't a transfer, so it never inherits hours.
        answer = self._run(
            "manifest",
            {"schema": STORE_REQUEST_SCHEMA, "verb": "manifest"},
            timeout=min(timeout_seconds, 30.0),
        )
        ceiling = answer.get("max_object_bytes")
        if (
            set(answer) != {"schema", "max_object_bytes", "put", "get"}
            or answer.get("schema") != STORE_PLUGIN_SCHEMA
            or not isinstance(ceiling, int)
            or isinstance(ceiling, bool)
            or not 1 <= ceiling <= 1 << 55
            or answer.get("put") is not True
            or not isinstance(answer.get("get"), bool)
        ):
            raise OutputError(f"the store plugin's handshake isn't {STORE_PLUGIN_SCHEMA}: {answer!r}")
        self.max_object_bytes = ceiling
        self.can_get = bool(answer["get"])

    def _run(self, verb: str, request: Mapping[str, object], *, timeout: float) -> dict[str, object]:
        try:
            process = subprocess.Popen(
                [*self.argv, verb],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=dict(self.environment),
                start_new_session=True,
            )
        except OSError as exc:
            raise OutputError(f"the store plugin {self.argv[0]} couldn't run: {exc}") from exc
        try:
            stdout, stderr = process.communicate(
                json.dumps(request).encode("utf-8"), timeout=timeout
            )
        except subprocess.TimeoutExpired as exc:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise OutputError(
                f"the store plugin didn't answer {verb} within {timeout:g} seconds, "
                "so its process group was killed and nothing was recorded"
            ) from exc
        if process.returncode != 0:
            detail = stderr.decode("utf-8", errors="replace").strip()[-2000:]
            raise OutputError(
                f"the store plugin refused {verb} with exit {process.returncode}: "
                f"{detail or 'it said nothing on stderr'}"
            )
        if len(stdout) > _PLUGIN_STDOUT_CAP:
            raise OutputError(f"the store plugin's {verb} answer is over {_PLUGIN_STDOUT_CAP} bytes")
        try:
            answer = json.loads(stdout.decode("utf-8"))
        except (UnicodeError, json.JSONDecodeError) as exc:
            raise OutputError(f"the store plugin's {verb} answer isn't JSON: {exc}") from exc
        if not isinstance(answer, dict):
            raise OutputError(f"the store plugin's {verb} answer isn't a JSON object")
        return answer

    def put(self, source: Path, sha256: str, size: int) -> bool:
        """Store one staged object, and refuse a receipt for other bytes.

        Returns whether the object was already there. That's dedup
        information for the coordinator, and it may be true only when the
        stored length matches.
        """

        if size > self.max_object_bytes:
            raise OutputError(
                f"an output of {size} bytes is over the store's ceiling of "
                f"{self.max_object_bytes} bytes; shrink or split it, because "
                "collection won't drop it quietly"
            )
        answer = self._run(
            "put",
            {
                "schema": STORE_REQUEST_SCHEMA,
                "verb": "put",
                "manifest": {
                    "schema": STORE_UPLOAD_SCHEMA,
                    "sha256": sha256,
                    "bytes": size,
                    "key": content_key(sha256),
                },
                "source": str(source),
            },
            timeout=self.timeout_seconds,
        )
        if (
            set(answer) != {"schema", "sha256", "bytes", "existed"}
            or answer.get("schema") != STORE_RECEIPT_SCHEMA
            or answer.get("sha256") != sha256
            or answer.get("bytes") != size
            or not isinstance(answer.get("existed"), bool)
        ):
            raise OutputError(
                f"the store plugin's receipt doesn't name the content it was given "
                f"({sha256}, {size} bytes): {answer!r}"
            )
        return bool(answer["existed"])


def _open_output(root: Path, item: Declared) -> int | None:
    """A no-follow descriptor for one output, or ``None`` when it's absent.

    Every parent has to be a real directory. A symlinked output, or a
    symlinked directory above it, could otherwise hand collection a token
    file or a sibling slot's work, and neither is this slot's output.
    """

    try:
        info = root.lstat()
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise OutputError(f"output {item.label()}: its root {root} can't be inspected: {exc}") from exc
    if not stat.S_ISDIR(info.st_mode):
        raise OutputError(f"output {item.label()}: its root {root} isn't a real directory")
    parts = item.path.split("/")
    try:
        current = os.open(root, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise OutputError(
            f"output {item.label()}: its root {root} can't be opened "
            f"without following a link: {exc}"
        ) from exc
    try:
        for part in parts[:-1]:
            try:
                nxt = os.open(part, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY, dir_fd=current)
            except FileNotFoundError:
                return None
            except OSError as exc:
                raise OutputError(f"output {item.label()} crosses {part}, which won't follow a symlink: {exc}") from exc
            os.close(current); current = nxt
        try:
            descriptor = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=current)
        except FileNotFoundError:
            return None
        except OSError as exc:
            raise OutputError(f"output {item.label()} can't be opened without following a link: {exc}") from exc
    finally:
        os.close(current)
    if not stat.S_ISREG(os.fstat(descriptor).st_mode):
        os.close(descriptor)
        raise OutputError(f"output {item.label()} isn't a regular file")
    return descriptor


def _hash_descriptor(descriptor: int) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    while chunk := os.read(descriptor, _CHUNK):
        digest.update(chunk)
        size += len(chunk)
    return digest.hexdigest(), size


def _stage(descriptor: int, item: Declared, staging: Path, ceiling: int) -> tuple[Path, str, int]:
    """Copy one output into host custody, hashing the bytes that moved.

    The plugin reads the staged copy rather than the slot, so an agent that
    rewrites a file mid-transfer can't change what the receipt describes.
    Metadata is judged first, which means an oversized output never gets
    copied, and a file that changes size while it's read refuses.
    """

    expected = os.fstat(descriptor).st_size
    if expected > ceiling:
        raise OutputError(
            f"output {item.label()} is {expected} bytes, over the store's ceiling "
            f"of {ceiling} bytes; shrink or split it, because collection won't "
            "drop it quietly"
        )
    staged_descriptor, name = tempfile.mkstemp(prefix="object.", dir=str(staging))
    staged = Path(name)
    digest = hashlib.sha256()
    size = 0
    try:
        with os.fdopen(staged_descriptor, "wb") as handle:
            while chunk := os.read(descriptor, _CHUNK):
                size += len(chunk)
                if size > ceiling:
                    raise OutputError(f"output {item.label()} grew past the store's ceiling")
                digest.update(chunk)
                handle.write(chunk)
            handle.flush()
            os.fsync(handle.fileno())
        if size != expected:
            raise OutputError(
                f"output {item.label()} changed while it was being collected "
                f"({expected} bytes became {size}); stop whatever writes it and retry"
            )
    except BaseException:
        staged.unlink(missing_ok=True)
        raise
    return staged, digest.hexdigest(), size


def collect(
    record: SlotOutputs,
    roots: Mapping[str, Path],
    plugin: StorePlugin,
    *,
    collected_at: str,
    before_write: Callable[[], None] | None = None,
) -> dict[str, object]:
    """Store every declared output and write this generation's receipt.

    Every output is staged before any transfer starts, so a missing
    required output or an oversized one refuses with nothing uploaded and
    no receipt touched. A transfer that fails part-way leaves objects in
    the store and no receipt, which a retry finishes idempotently, since
    the keys are content-derived. That's the safe side to fail on: stored
    bytes nobody recorded cost space, while a receipt for bytes that never
    landed costs the work.
    """

    declared = load_declaration(record)
    if declared is None:
        raise OutputError(
            f"slot {record.slot} generation {record.generation} has declared no "
            "outputs, so there's nothing to collect; run outputs declare first, "
            "with --none when its commits are the only result"
        )
    for item in declared:
        if item.root not in roots:
            raise OutputError(
                f"output {item.label()} names root {item.root!r}, which this slot "
                "doesn't have anymore; preserve the slot and the declaration"
            )
    record.directory.mkdir(parents=True, exist_ok=True)
    collected: list[dict[str, object]] = []
    missing: list[dict[str, object]] = []
    with tempfile.TemporaryDirectory(prefix="staging.", dir=str(record.directory)) as name:
        staging = Path(name)
        os.chmod(staging, 0o700)
        staged: list[tuple[Declared, Path, str, int]] = []
        for item in declared:
            descriptor = _open_output(roots[item.root], item)
            if descriptor is None:
                if item.required:
                    raise OutputError(
                        f"required output {item.label()} isn't there, so nothing was "
                        "collected and no receipt changed; produce it, or have the "
                        "coordinator decide this slot doesn't owe it"
                    )
                missing.append({"root": item.root, "path": item.path})
                continue
            try:
                path, sha256, size = _stage(descriptor, item, staging, plugin.max_object_bytes)
            finally:
                os.close(descriptor)
            staged.append((item, path, sha256, size))
        for item, path, sha256, size in staged:
            existed = plugin.put(path, sha256, size)
            collected.append(
                {
                    "root": item.root,
                    "path": item.path,
                    "required": item.required,
                    "sha256": sha256,
                    "bytes": size,
                    "key": content_key(sha256),
                    "existed": existed,
                }
            )
    receipt: dict[str, object] = {
        "schema": RECEIPT_SCHEMA,
        "machine": record.machine,
        "slot": record.slot,
        "generation": record.generation,
        "agent": record.agent,
        "collected_at": collected_at,
        "declaration_sha256": declaration_digest(declared),
        "outputs": collected,
        "missing": missing,
    }
    if before_write is not None:
        before_write()
    _write_json(record.receipt_path, receipt)
    return receipt


def load_receipt(record: SlotOutputs) -> dict[str, object] | None:
    """Load receipt."""
    document = _read_record(record.receipt_path, "output receipt")
    if document is None:
        return None
    _check_identity(document, record, "output receipt", RECEIPT_SCHEMA)
    digest = document.get("declaration_sha256")
    if not isinstance(digest, str) or not _HASH_RE.match(digest):
        raise OutputError("the output receipt names no declaration hash")
    if not isinstance(document.get("collected_at"), str):
        raise OutputError("the output receipt names no collection time")
    return document


def _receipt_entries(
    receipt: Mapping[str, object],
) -> tuple[dict[tuple[str, str], dict[str, object]], set[tuple[str, str]]]:
    entries: dict[tuple[str, str], dict[str, object]] = {}
    raw = receipt.get("outputs")
    if not isinstance(raw, list) or len(raw) > MAX_OUTPUTS:
        raise OutputError("the output receipt's outputs aren't a bounded list")
    for index, entry in enumerate(raw):
        if not isinstance(entry, dict) or set(entry) != {
            "root", "path", "required", "sha256", "bytes", "key", "existed"
        }:
            raise OutputError(f"the output receipt's outputs[{index}] has the wrong fields")
        sha256, size = entry["sha256"], entry["bytes"]
        if (
            not isinstance(entry["root"], str)
            or not isinstance(entry["path"], str)
            or not safe_output_path(str(entry["path"]))
            or not isinstance(entry["required"], bool)
            or not isinstance(sha256, str)
            or not _HASH_RE.match(sha256)
            or not isinstance(size, int)
            or isinstance(size, bool)
            or size < 0
            or entry["key"] != content_key(sha256)
            or not isinstance(entry["existed"], bool)
        ):
            raise OutputError(f"the output receipt's outputs[{index}] doesn't name valid content")
        key = (str(entry["root"]), str(entry["path"]))
        if key in entries:
            raise OutputError("the output receipt names one output twice")
        entries[key] = entry
    missing: set[tuple[str, str]] = set()
    raw_missing = receipt.get("missing")
    if not isinstance(raw_missing, list) or len(raw_missing) > MAX_OUTPUTS:
        raise OutputError("the output receipt's missing list isn't bounded")
    for entry in raw_missing:
        if (
            not isinstance(entry, dict)
            or set(entry) != {"root", "path"}
            or not isinstance(entry["root"], str)
            or not isinstance(entry["path"], str)
        ):
            raise OutputError("the output receipt's missing list holds a malformed entry")
        key = (str(entry["root"]), str(entry["path"]))
        if key in missing:
            raise OutputError("the output receipt names one output twice")
        missing.add(key)
    if missing & set(entries):
        raise OutputError("the output receipt calls one output both collected and missing")
    return entries, missing


def _assert_collected_keys(
    keys: Sequence[tuple[str, str]], label: str
) -> None:
    """Refuse one (root, path) named twice, or on both lists.

    Ancestor paths stay legal, matching the other reader: two optional
    outputs can both be missing when neither exists, and subtraction
    works on exact triples, so one receipt line can't excuse a
    directory's worth of ignored files.
    """

    if len(set(keys)) != len(keys):
        raise OutputError(f"{label} names one output twice")


def _collected_root_path(
    entry: Mapping[str, object], label: str
) -> tuple[str, str]:
    root, path = entry["root"], entry["path"]
    if (
        not isinstance(root, str)
        or not root
        or not isinstance(path, str)
        or not safe_output_path(path)
    ):
        raise OutputError(f"{label} doesn't name a root and a safe output path")
    return root, path


def collected_entries_from_obj(
    value: object, label: str = "collected_outputs"
) -> tuple[CollectedOutput, ...]:
    """One strict collected-output list, as a salvage receipt carries it.

    Exact keys, a hex digest whose content key matches, a safe path, a
    non-negative size, a real boolean, and no duplicate entry.
    Writers keep declaration order, while readers accept any order the
    other reader does. Nothing here trusts a key the
    writer chose: the key is content-derived, so a different one names
    other bytes.
    """

    if not isinstance(value, list) or len(value) > MAX_OUTPUTS:
        raise OutputError(f"{label} isn't a list of at most {MAX_OUTPUTS}")
    outputs: list[CollectedOutput] = []
    for index, raw in enumerate(value):
        entry_label = f"{label}[{index}]"
        if not isinstance(raw, dict) or set(raw) != {
            "root", "path", "required", "bytes", "sha256", "key"
        }:
            raise OutputError(
                f"{entry_label} doesn't hold exactly root, path, required, "
                "bytes, sha256, key"
            )
        root, path = _collected_root_path(raw, entry_label)
        required, size, sha256 = raw["required"], raw["bytes"], raw["sha256"]
        if (
            not isinstance(required, bool)
            or not isinstance(size, int)
            or isinstance(size, bool)
            or size < 0
            or not isinstance(sha256, str)
            or not _HASH_RE.match(sha256)
            or raw["key"] != content_key(sha256)
        ):
            raise OutputError(f"{entry_label} doesn't name valid collected content")
        outputs.append(
            CollectedOutput(
                root=root,
                path=path,
                required=required,
                size=size,
                sha256=sha256,
                key=content_key(sha256),
            )
        )
    _assert_collected_keys([(item.root, item.path) for item in outputs], label)
    return tuple(outputs)


def _collected_outputs_from_obj(value: object, label: str) -> CollectedOutputs:
    if not isinstance(value, dict) or set(value) != {
        "declaration_sha256", "collected_at", "missing", "outputs"
    }:
        raise OutputError(
            f"{label} doesn't hold exactly declaration_sha256, collected_at, "
            "missing, outputs"
        )
    digest, collected_at = value["declaration_sha256"], value["collected_at"]
    if not isinstance(digest, str) or not _HASH_RE.match(digest):
        raise OutputError(f"{label} names no declaration hash")
    if not isinstance(collected_at, str):
        raise OutputError(f"{label} names no collection time")
    raw_missing = value["missing"]
    if not isinstance(raw_missing, list) or len(raw_missing) > MAX_OUTPUTS:
        raise OutputError(f"{label}.missing isn't a list of at most {MAX_OUTPUTS}")
    missing: list[MissingOutput] = []
    for index, raw in enumerate(raw_missing):
        entry_label = f"{label}.missing[{index}]"
        if not isinstance(raw, dict) or set(raw) != {"root", "path"}:
            raise OutputError(f"{entry_label} doesn't hold exactly root, path")
        root, path = _collected_root_path(raw, entry_label)
        missing.append(MissingOutput(root=root, path=path))
    missing_keys = [(item.root, item.path) for item in missing]
    collected = collected_entries_from_obj(value["outputs"], f"{label}.outputs")
    if len(missing) + len(collected) > MAX_OUTPUTS:
        raise OutputError(
            f"{label} holds more than {MAX_OUTPUTS} outputs across "
            "outputs and missing"
        )
    _assert_collected_keys(
        [*missing_keys, *[(item.root, item.path) for item in collected]], label
    )
    return CollectedOutputs(
        declaration_sha256=digest,
        collected_at=collected_at,
        missing=tuple(missing),
        outputs=collected,
    )


def check_collected(
    record: SlotOutputs, roots: Mapping[str, Path]
) -> CheckedOutputs:
    """Every reason this slot's outputs aren't collected, rehashed now,
    plus the verified record when there are none.

    The receipt alone can't answer this. A slot whose output changed after
    collection, or whose declaration grew since, holds bytes no store has,
    and only reading the slot again can see that. No problems means every
    declared output is in the store under the hash the receipt names, or
    that the slot declared it produces none, and the collected record
    comes from this same read: the declaration decides the entries and
    their order, and the rehash decides whether the receipt still covers
    them. A caller that records the result therefore never trusts a
    second read of a file the first one judged.
    """

    try:
        declared = load_declaration(record)
    except OutputError as exc:
        return CheckedOutputs(
            True, ({"kind": "outputs-declaration-invalid", "detail": str(exc)},)
        )
    if declared is None:
        return CheckedOutputs(
            False,
            (
                {
                    "kind": "outputs-not-declared",
                    "detail": (
                        f"slot {record.slot} generation {record.generation} hasn't declared "
                        "its outputs, so nobody can tell its results from its internal "
                        "state; run outputs declare, with --none when its commits are "
                        "the only result"
                    ),
                },
            ),
        )
    try:
        receipt = load_receipt(record)
    except OutputError as exc:
        return CheckedOutputs(
            True, ({"kind": "outputs-receipt-invalid", "detail": str(exc)},)
        )
    return _check_documents(record, declared, receipt, roots)


def _check_documents(
    record: SlotOutputs,
    declared: tuple[Declared, ...],
    receipt: dict[str, object] | None,
    roots: Mapping[str, Path],
) -> CheckedOutputs:
    """Judge one declaration and receipt against the slot's bytes now.

    The documents arrive already read, so the same judgment covers the
    current generation's files and records a reader reconstructed from
    a carry a crash interrupted. Nothing here writes either form.
    """

    try:
        entries, missing = _receipt_entries(receipt) if receipt is not None else ({}, set())
    except OutputError as exc:
        return CheckedOutputs(
            True, ({"kind": "outputs-receipt-invalid", "detail": str(exc)},)
        )
    if receipt is None:
        return CheckedOutputs(
            True,
            (
                {
                    "kind": "outputs-not-collected",
                    "detail": (
                        f"slot {record.slot} declares {len(declared)} output(s) and no "
                        "receipt says they reached a durable store; run outputs collect"
                    ),
                },
            ),
        )
    for item in declared:
        entry = entries.get((item.root, item.path))
        if entry is not None and entry["required"] != item.required:
            return CheckedOutputs(
                True,
                (
                    {
                        "kind": "outputs-receipt-invalid",
                        "detail": (
                            f"the output receipt calls {item.label()} "
                            f"{'required' if entry['required'] else 'optional'}, "
                            "which contradicts the declaration"
                        ),
                    },
                ),
            )
    problems: list[dict[str, object]] = []
    if receipt["declaration_sha256"] != declaration_digest(declared):
        problems.append(
            {
                "kind": "outputs-declaration-changed",
                "detail": (
                    "the declaration changed after collection, so the receipt doesn't "
                    "cover what's declared now; collect again"
                ),
            }
        )
    for item in declared:
        key = (item.root, item.path)
        if item.root not in roots:
            problems.append(
                {
                    "kind": "outputs-root-missing",
                    "detail": f"output {item.label()} names a root this slot doesn't have anymore",
                }
            )
            continue
        try:
            descriptor = _open_output(roots[item.root], item)
        except OutputError as exc:
            problems.append({"kind": "outputs-unsafe", "detail": str(exc)})
            continue
        if descriptor is None:
            if key in entries:
                problems.append(
                    {
                        "kind": "outputs-vanished",
                        "detail": (
                            f"output {item.label()} was collected and isn't in the slot "
                            "anymore; the store holds it, but the slot changed after "
                            "collection and somebody should say why"
                        ),
                    }
                )
            elif item.required and key in missing:
                problems.append(
                    {
                        "kind": "outputs-not-collected",
                        "detail": (
                            f"required output {item.label()} isn't there, and the "
                            "receipt names it missing; a required output can't be "
                            "missing, so produce it and collect again"
                        ),
                    }
                )
            elif item.required or key not in missing:
                problems.append(
                    {
                        "kind": "outputs-not-collected",
                        "detail": f"output {item.label()} isn't there and the receipt doesn't name it missing",
                    }
                )
            continue
        try:
            sha256, size = _hash_descriptor(descriptor)
        finally:
            os.close(descriptor)
        entry = entries.get(key)
        if entry is None:
            problems.append(
                {
                    "kind": "outputs-not-collected",
                    "detail": (
                        f"output {item.label()} is in the slot and no receipt entry "
                        "covers it; collect again"
                    ),
                }
            )
        elif entry["sha256"] != sha256 or entry["bytes"] != size:
            problems.append(
                {
                    "kind": "outputs-changed-since-collection",
                    "detail": (
                        f"output {item.label()} changed after collection "
                        f"({entry['bytes']} bytes became {size}), so the store holds "
                        "an older version; collect again"
                    ),
                }
            )
    declared_keys = {(item.root, item.path) for item in declared}
    for root, path in sorted(set(entries) | missing):
        if (root, path) not in declared_keys:
            problems.append(
                {
                    "kind": "outputs-receipt-undeclared",
                    "detail": f"the receipt names {root}={path}, which this slot hasn't declared",
                }
            )
    if problems:
        return CheckedOutputs(True, tuple(problems))
    # No problems means every declared output is either a receipt entry
    # the rehash matched or a named-missing absence, with nothing extra
    # in the receipt. The declaration supplies required, so a receipt
    # entry that disagrees with it can't weaken the record finish keeps.
    return CheckedOutputs(
        True,
        (),
        CollectedOutputs(
            declaration_sha256=declaration_digest(declared),
            collected_at=str(receipt["collected_at"]),
            missing=tuple(
                MissingOutput(root=item.root, path=item.path)
                for item in declared
                if (item.root, item.path) in missing
            ),
            outputs=tuple(
                CollectedOutput(
                    root=item.root,
                    path=item.path,
                    required=item.required,
                    size=int(str(entries[(item.root, item.path)]["bytes"])),
                    sha256=str(entries[(item.root, item.path)]["sha256"]),
                    key=str(entries[(item.root, item.path)]["key"]),
                )
                for item in declared
                if (item.root, item.path) in entries
            ),
        ),
    )


def check(record: SlotOutputs, roots: Mapping[str, Path]) -> list[dict[str, object]]:
    """Every reason this slot's outputs aren't collected, rehashed now."""

    return list(check_collected(record, roots).problems)


def declaration_present(record: SlotOutputs) -> bool:
    """Whether this generation has a declaration file, broken or not.

    The current file alone decides: stray names and other generations
    in the same directory aren't this lane's declaration, while a file
    that can't even be inspected still counts, so the check can refuse
    it by name instead of calling the slot undeclared.
    """

    try:
        record.declaration_path.lstat()
    except FileNotFoundError:
        return False
    except OSError:
        return True
    return True


def earlier_declaration_present(record: SlotOutputs) -> bool:
    """Whether an earlier generation left a declaration file here.

    This only decides whether a reader needs the registry history at
    all. The filename proves nothing by itself, because the history
    still has to show whether the generation arrived by a carry or by
    a recycle, and an unreadable directory counts as present so that
    question doesn't get skipped.
    """

    try:
        names = os.listdir(record.directory)
    except FileNotFoundError:
        return False
    except OSError:
        return True
    for name in names:
        stem, dot, suffix = name.rpartition(".")
        prefix, separator, generation = stem.rpartition(".")
        if (
            dot
            and suffix == "json"
            and separator
            and prefix == "declaration"
            and generation.isascii()
            and generation.isdigit()
            and int(generation) < record.generation
        ):
            return True
    return False


def uncollected_declared(
    record: SlotOutputs, roots: Mapping[str, Path]
) -> tuple[Declared, ...]:
    """Declared outputs whose present bytes no receipt proves stored.

    Cache cleaning asks this rather than whether a declaration exists,
    because a collected output, a ``--none`` slot and a report outside
    the cache trees shouldn't exempt build output from cleaning. An
    absent output protects nothing either: deleting a cache can't lose
    bytes that aren't there. A malformed declaration raises, since
    nobody can say what it names; a malformed or absent receipt simply
    proves nothing, so every present output counts as uncollected.
    The receipt's declaration digest doesn't enter: an entry that
    rehashes to the present bytes proves the store holds them even
    when the declaration later grew past that receipt.
    """

    declared = load_declaration(record)
    if not declared:
        return ()
    try:
        receipt = load_receipt(record)
    except OutputError:
        receipt = None
    return _uncollected_documents(declared, receipt, roots)


def _uncollected_documents(
    declared: tuple[Declared, ...],
    receipt: dict[str, object] | None,
    roots: Mapping[str, Path],
) -> tuple[Declared, ...]:
    try:
        entries = _receipt_entries(receipt)[0] if receipt is not None else {}
    except OutputError:
        entries = {}
    uncollected: list[Declared] = []
    for item in declared:
        root = roots.get(item.root)
        if root is None:
            continue
        try:
            descriptor = _open_output(root, item)
        except OutputError:
            # Present but unsafe or unreadable: cleaning shouldn't be
            # the thing that decides what it was.
            uncollected.append(item)
            continue
        if descriptor is None:
            continue
        try:
            entry = entries.get((item.root, item.path))
            if (
                entry is None
                or entry["required"] != item.required
                or entry["bytes"] != os.fstat(descriptor).st_size
            ):
                uncollected.append(item)
                continue
            sha256, size = _hash_descriptor(descriptor)
            if entry["sha256"] != sha256 or entry["bytes"] != size:
                uncollected.append(item)
        finally:
            os.close(descriptor)
    return tuple(uncollected)


@dataclass(frozen=True)
class PreparedCarry:
    """One generation's output records, ready to cross an advance.

    The documents are judged before the registry write and written
    only after it, so a malformed record refuses the advance with
    nothing changed, and a failed registry write never strands a
    declaration for a generation that didn't happen. Callers hold
    ``locked`` across both halves; that keeps a declaration from
    landing between the judgement and the write, in either
    generation's name.
    """

    new: SlotOutputs
    declaration: dict[str, object] | None
    receipt: dict[str, object] | None

    def declared(self) -> tuple[Declared, ...] | None:
        """The declaration this carry holds, if it holds one."""

        if self.declaration is None:
            return None
        return _declared_from(self.declaration.get("outputs"), "output declaration")

    def check(self, roots: Mapping[str, Path]) -> CheckedOutputs:
        """Judge these records against the slot without publishing them.

        A reader that reconstructs a carry a crash interrupted has to
        enforce it, but `slot-blockers` and `outputs check` promise to
        change nothing, so enforcement can't depend on writing the
        missing files first.
        """

        declared = self.declared()
        assert declared is not None
        return _check_documents(self.new, declared, self.receipt, roots)

    def uncollected(self, roots: Mapping[str, Path]) -> tuple[Declared, ...]:
        """Present outputs in these records that no receipt proves stored."""

        declared = self.declared()
        assert declared is not None
        return _uncollected_documents(declared, self.receipt, roots)

    def write(self) -> None:
        """Publish the carried records for the durable generation."""

        try:
            if self.declaration is None:
                # Nothing crosses, and a file planted for a generation
                # that hadn't happened yet doesn't get to govern it.
                self.new.declaration_path.unlink(missing_ok=True)
                self.new.receipt_path.unlink(missing_ok=True)
                return
            _write_json(self.new.declaration_path, self.declaration)
            if self.receipt is None:
                self.new.receipt_path.unlink(missing_ok=True)
            else:
                _write_json(self.new.receipt_path, self.receipt)
        except OSError as exc:
            raise OutputError(
                f"slot {self.new.slot} generation {self.new.generation} is "
                f"durable, but its outputs couldn't carry there: {exc}; the "
                "old generation's records are still on disk"
            ) from exc


def prepare_carry(old: SlotOutputs, new: SlotOutputs) -> PreparedCarry:
    """Judge the records an advance that continues the work carries.

    The declaration and its receipt travel together, rewritten under
    the continuing identity, because a collected lane shouldn't have
    to collect again after a transfer or a checkpoint. Recycle never
    calls this: its new lane starts undeclared. An identity that
    doesn't match the old record refuses here, which is what stops a
    forged declaration from crossing under a new agent's name.
    """

    try:
        document = _read_record(old.declaration_path, "output declaration")
        if document is None:
            return PreparedCarry(new=new, declaration=None, receipt=None)
        _check_identity(document, old, "output declaration", DECLARATION_SCHEMA)
        declared = _declared_from(document.get("outputs"), "output declaration")
        receipt = load_receipt(old)
        if receipt is not None:
            _receipt_entries(receipt)
            receipt = {
                **receipt,
                "machine": new.machine,
                "slot": new.slot,
                "generation": new.generation,
                "agent": new.agent,
            }
    except OutputError as exc:
        raise OutputError(
            f"slot {new.slot} outputs can't carry to generation "
            f"{new.generation}: {exc}"
        ) from exc
    return PreparedCarry(
        new=new,
        declaration={
            "schema": DECLARATION_SCHEMA,
            "machine": new.machine,
            "slot": new.slot,
            "generation": new.generation,
            "agent": new.agent,
            "outputs": [
                {"root": item.root, "path": item.path, "required": item.required}
                for item in declared
            ],
        },
        receipt=receipt,
    )
