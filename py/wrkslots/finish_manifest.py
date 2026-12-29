"""Read the declared scope and outputs of a future manifest-driven finish.

Validation here is lexical. Adapters must resolve and verify paths, refs,
identities, and receipt destinations before performing any operation.
"""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass
from pathlib import PurePosixPath

from .yamlconfig import YamlError, loads_json


SCHEMA = "wrkslots-finish/v1"
IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}")


class FinishManifestError(ValueError):
    """The input failed manifest validation before any operation."""


@dataclass(frozen=True)
class Resource:
    kind: str
    authority: str
    id: str
    generation: int


@dataclass(frozen=True)
class BranchOutput:
    checkout: PurePosixPath
    ref: str
    destination_remote: str
    destination_ref: str


@dataclass(frozen=True)
class PathOutput:
    kind: str
    source: PurePosixPath
    destination: PurePosixPath


@dataclass(frozen=True)
class Credential:
    authority: str
    id: str


@dataclass(frozen=True)
class FinishManifest:
    task: str
    owner: str
    resource: Resource
    roots: tuple[PurePosixPath, ...]
    outputs: tuple[BranchOutput | PathOutput, ...]
    credentials: tuple[Credential, ...]
    digest: str


def _fields(value: object, context: str, *names: str) -> dict[str, object]:
    if not isinstance(value, dict) or value.keys() != set(names):
        raise FinishManifestError(f"{context} requires exactly: {', '.join(names)}")
    return value


def _items(value: object, context: str) -> list[object]:
    if not isinstance(value, list):
        raise FinishManifestError(f"{context} must be an array")
    return value


def _identifier(value: object, context: str) -> str:
    if not isinstance(value, str) or IDENTIFIER.fullmatch(value) is None:
        raise FinishManifestError(f"{context} must be a registered identifier")
    return value


def _path(value: object, context: str) -> PurePosixPath:
    if not isinstance(value, str) or not value.startswith("/") or value.startswith("//"):
        raise FinishManifestError(f"{context} must be a normalized absolute path")
    path = PurePosixPath(value)
    if not path.name or ".." in path.parts or str(path) != value or any(ord(c) < 32 for c in value):
        raise FinishManifestError(f"{context} must be a normalized absolute path")
    return path


def _branch_ref(value: object, context: str) -> str:
    if (
        not isinstance(value, str)
        or not value.startswith("refs/heads/")
        or value.endswith(".")
        or ".." in value
        or "@{" in value
        or any(char.isspace() or ord(char) < 32 or ord(char) == 127 or char in "~^:?*[\\" for char in value)
        or any(not part or part.startswith(".") or part.endswith(".lock") for part in value.split("/"))
    ):
        raise FinishManifestError(f"{context} must be a full branch ref")
    return value


def _resource(value: object) -> Resource:
    data = _fields(value, "resource", "kind", "authority", "id", "generation")
    kind = data["kind"]
    generation = data["generation"]
    if not isinstance(kind, str) or kind not in {"slot", "container", "server"}:
        raise FinishManifestError("resource.kind must be slot, container, or server")
    if type(generation) is not int or generation <= 0:
        raise FinishManifestError("resource.generation must be a positive integer")
    return Resource(
        kind,
        _identifier(data["authority"], "resource.authority"),
        _identifier(data["id"], "resource.id"),
        generation,
    )


def _output(value: object, roots: tuple[PurePosixPath, ...]) -> BranchOutput | PathOutput:
    kind = value.get("kind") if isinstance(value, dict) else None
    if kind == "branch":
        data = _fields(value, "branch output", "kind", "source", "ref", "remote", "destination_ref")
    elif isinstance(kind, str) and kind in {"file", "directory"}:
        data = _fields(value, "file output", "kind", "source", "destination")
    else:
        raise FinishManifestError("output.kind must be branch, file, or directory")
    source = _path(data["source"], "output.source")
    if not any(source.is_relative_to(root) for root in roots):
        raise FinishManifestError("output.source must be inside a retirement root")
    if kind == "branch":
        return BranchOutput(
            source,
            _branch_ref(data["ref"], "output.ref"),
            _identifier(data["remote"], "output.remote"),
            _branch_ref(data["destination_ref"], "output.destination_ref"),
        )
    destination = _path(data["destination"], "output.destination")
    if any(destination.is_relative_to(root) or root.is_relative_to(destination) for root in roots):
        raise FinishManifestError("output.destination must be disjoint from retirement roots")
    assert isinstance(kind, str)
    return PathOutput(kind, source, destination)


def _credential(value: object) -> Credential:
    data = _fields(value, "credential", "authority", "id")
    return Credential(_identifier(data["authority"], "credential.authority"),
                      _identifier(data["id"], "credential.id"))


def parse_finish_manifest(text: str) -> FinishManifest:
    """Decode strict JSON and bind the declared scope to a canonical SHA-256 digest.

    Object key order and whitespace do not affect the digest. Array order is
    retained. The resulting digest identifies the declaration, not an approval.
    """
    try:
        value = loads_json(text)
    except YamlError as exc:
        raise FinishManifestError("invalid finish manifest JSON") from exc
    data = _fields(value, "manifest", "schema", "task", "owner", "resource", "roots", "outputs", "credentials")
    if data["schema"] != SCHEMA:
        raise FinishManifestError("unsupported finish manifest schema")
    task = _identifier(data["task"], "task")
    owner = _identifier(data["owner"], "owner")
    resource = _resource(data["resource"])
    roots = tuple(_path(item, "root") for item in _items(data["roots"], "roots"))
    if not roots or len(set(roots)) != len(roots):
        raise FinishManifestError("roots must contain distinct retirement paths")
    outputs = tuple(_output(item, roots) for item in _items(data["outputs"], "outputs"))
    destinations = {
        (output.destination_remote, output.destination_ref)
        if isinstance(output, BranchOutput) else output.destination
        for output in outputs
    }
    if len(destinations) != len(outputs):
        raise FinishManifestError("each output must have a distinct destination")
    credentials = tuple(_credential(item) for item in _items(data["credentials"], "credentials"))
    if len(set(credentials)) != len(credentials):
        raise FinishManifestError("credential identifiers must be distinct within their authority")
    encoded = json.dumps(data, sort_keys=True, separators=(",", ":")).encode("ascii")
    return FinishManifest(
        task, owner, resource, roots, outputs, credentials, hashlib.sha256(encoded).hexdigest()
    )
