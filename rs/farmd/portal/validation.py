#!/usr/bin/env python3
"""Input validation and atomic authorized_keys management for farmd portal."""
from __future__ import annotations

import base64
import fcntl
import os
import re
import struct
import tempfile
from dataclasses import dataclass
from pathlib import Path

WORKER_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,31}$")
SAFE_COMMENT_RE = re.compile(r"^[A-Za-z0-9._@+-]{1,128}$")
SERVER_KEY_RE = re.compile(r"^[0-9a-f]{64}$")
ALLOWED_KEY_TYPE = "ssh-ed25519"
AUTHORIZED_KEYS_OPTIONS = "restrict,port-forwarding"


class ValidationError(ValueError):
    """Raised when user-supplied registration parameters fail strict validation."""


@dataclass(frozen=True)
class ValidatedSshKey:
    """Strictly validated single-line OpenSSH ed25519 public key."""

    key_type: str
    key_b64: str

    @property
    def canonical_key(self) -> str:
        return f"{self.key_type} {self.key_b64}"

    def authorized_keys_line(self, worker_name: str) -> str:
        validate_worker_name(worker_name)
        return f"{AUTHORIZED_KEYS_OPTIONS} {self.key_type} {self.key_b64} farmd-tunnel@{worker_name}"


def validate_worker_name(name: str) -> str:
    """Validate worker slug: 2-32 chars, lowercase alphanumeric + hyphen."""
    if not isinstance(name, str):
        raise ValidationError("Worker name must be a string.")
    if "\n" in name or "\r" in name:
        raise ValidationError("Worker name must not contain newlines.")
    cleaned = name.strip()
    if not WORKER_NAME_RE.fullmatch(cleaned):
        raise ValidationError(
            "Worker name must be 2-32 lowercase letters, digits, or hyphens, "
            "starting with a letter or digit (e.g. 'bob-desktop')."
        )
    return cleaned


def _verify_ed25519_wire_format(raw: bytes) -> None:
    """Verify OpenSSH public key wire format for ssh-ed25519:
    uint32 len('ssh-ed25519') + b'ssh-ed25519' + uint32 32 + 32-byte key.
    """
    if len(raw) < 8:
        raise ValidationError("SSH public key payload is too short.")
    (type_len,) = struct.unpack(">I", raw[:4])
    offset = 4 + type_len
    if offset + 4 > len(raw):
        raise ValidationError("SSH public key payload is truncated.")
    key_type_bytes = raw[4:offset]
    if key_type_bytes != b"ssh-ed25519":
        raise ValidationError("SSH public key wire format is not ssh-ed25519.")
    (key_len,) = struct.unpack(">I", raw[offset : offset + 4])
    if key_len != 32 or offset + 4 + key_len != len(raw):
        raise ValidationError("SSH ed25519 public key must contain a 32-byte public key.")


def validate_ssh_public_key(raw_key: str) -> ValidatedSshKey:
    """Strictly validate a single-line ssh-ed25519 public key.

    Rejects:
    - Embedded newlines, carriage returns, NUL bytes, or tabs
    - Leading authorized_keys options (command=, restrict, etc.)
    - Non-ed25519 key types
    - Invalid base64 or malformed OpenSSH ed25519 wire format
    - Shell metacharacters or unsafe characters in the optional comment
    """
    if not isinstance(raw_key, str):
        raise ValidationError("SSH public key must be a string.")
    if any(ch in raw_key for ch in ("\n", "\r", "\x00", "\t")):
        raise ValidationError("SSH public key must be a single line without control characters.")

    stripped = raw_key.strip()
    if not stripped:
        raise ValidationError("SSH public key is required.")

    parts = stripped.split(" ")
    parts = [p for p in parts if p != ""]
    if len(parts) < 2 or len(parts) > 3:
        raise ValidationError(
            "SSH public key must have the form 'ssh-ed25519 <base64> [comment]' with no options."
        )

    key_type, key_b64 = parts[0], parts[1]
    if key_type != ALLOWED_KEY_TYPE:
        raise ValidationError(
            f"Only '{ALLOWED_KEY_TYPE}' public keys are accepted (got {key_type!r}). "
            "Do not include leading authorized_keys options."
        )

    if not re.fullmatch(r"[A-Za-z0-9+/]+=*", key_b64):
        raise ValidationError("SSH public key contains invalid base64 characters.")

    try:
        decoded = base64.b64decode(key_b64, validate=True)
    except Exception as exc:
        raise ValidationError(f"SSH public key is not valid base64: {exc}") from exc

    _verify_ed25519_wire_format(decoded)

    if len(parts) == 3:
        comment = parts[2]
        if not SAFE_COMMENT_RE.fullmatch(comment):
            raise ValidationError(
                "SSH public key comment may contain only letters, digits, and . _ @ + -."
            )

    canonical_b64 = base64.b64encode(decoded).decode("ascii")
    return ValidatedSshKey(key_type=ALLOWED_KEY_TYPE, key_b64=canonical_b64)


def upsert_authorized_key(
    authorized_keys_path: Path,
    key: ValidatedSshKey,
    worker_name: str,
) -> str:
    """Atomically and idempotently ensure `key` is present in `authorized_keys_path`.

    Returns `'added'` if a new line was appended, or `'already_present'` if the exact
    `ssh-ed25519 <base64>` key was already authorized.
    """
    target_line = key.authorized_keys_line(worker_name)
    authorized_keys_path.parent.mkdir(parents=True, exist_ok=True)
    lock_path = authorized_keys_path.parent / f".{authorized_keys_path.name}.lock"

    with lock_path.open("a+", encoding="utf-8") as lock_file:
        fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        try:
            existing_mode = 0o644
            if authorized_keys_path.exists():
                existing_mode = authorized_keys_path.stat().st_mode & 0o777
                existing_lines = authorized_keys_path.read_text(encoding="utf-8").splitlines()
            else:
                existing_lines = []

            for line in existing_lines:
                stripped = line.strip()
                if not stripped or stripped.startswith("#"):
                    continue
                tokens = stripped.split()
                for idx in range(len(tokens) - 1):
                    if tokens[idx] == key.key_type and tokens[idx + 1] == key.key_b64:
                        return "already_present"

            new_lines = list(existing_lines) + [target_line]
            content = "\n".join(new_lines) + "\n"

            fd, tmp_name = tempfile.mkstemp(
                prefix=f".{authorized_keys_path.name}.tmp.",
                dir=str(authorized_keys_path.parent),
            )
            tmp_path = Path(tmp_name)
            try:
                os.fchmod(fd, existing_mode)
                with os.fdopen(fd, "w", encoding="utf-8") as tmp_file:
                    tmp_file.write(content)
                    tmp_file.flush()
                    os.fsync(tmp_file.fileno())
                os.replace(tmp_path, authorized_keys_path)
            except BaseException:
                tmp_path.unlink(missing_ok=True)
                raise
            return "added"
        finally:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)
