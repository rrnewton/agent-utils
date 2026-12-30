#!/usr/bin/env python3
"""farmd self-service worker registration portal.

Dependency-minimal HTTP server designed to bind to `127.0.0.1` behind Caddy TLS
and Cloudflare Access on `farm.example.com`.

Endpoints:
  GET  /                       Dark-mode worker registration UI (auth required)
  POST /api/register           Validate worker + SSH key, update authorized_keys,
                               mint one-time worker-only token (auth required)
  GET  /downloads/install.sh   Linux interactive pairing installer (+ X-Content-Sha256)
  GET  /downloads/farmd        Configured Linux farmd binary (+ X-Content-Sha256)
  GET  /downloads/farmd.exe    Configured Windows farmd client (+ X-Content-Sha256)
  GET  /farm                   Fleet dashboard: workers, load history, job statistics
  GET  /api/fleet/{workers,load,jobs}  The dashboard's data (auth required)
  GET  /healthz                Loopback liveness probe (no secrets)
"""
from __future__ import annotations

import argparse
import base64
import fcntl
import hashlib
import html
import json
import logging
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Callable, Optional, Sequence
from urllib.parse import parse_qs, urlsplit
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from auth import Allowlist, AuthConfigError, AuthError, PortalAuthenticator  # noqa: E402
from fleet import FleetError, FleetReader  # noqa: E402
from validation import (  # noqa: E402
    SERVER_KEY_RE,
    ValidationError,
    upsert_authorized_key,
    validate_ssh_public_key,
    validate_worker_name,
)

LOGGER = logging.getLogger("farm_portal")
MAX_BODY_BYTES = 16 * 1024
DEFAULT_PORTAL_URL = "https://farm.example.com"
DEFAULT_SSH_HOST = "farm-server.example.com"
DEFAULT_SSH_USER = "farmd"
DEFAULT_SERVER_KEY = "39bec9a304f45aa9bfd9e97a55d67c3a37ab5b7764f5d2b6ba3b9646578f5090"


@dataclass(frozen=True)
class PortalConfig:
    portal_url: str
    ssh_host: str
    ssh_user: str
    ssh_host_fingerprint: str
    ssh_known_hosts_line: str
    farmd_server_key: str
    farmd_bin: Path
    farmd_state_dir: Path
    authorized_keys_path: Path
    farmd_download_path: Optional[Path]
    farmd_windows_download_path: Optional[Path] = None
    dashboards_dir: Optional[Path] = None
    api_url: str = ""
    release_keys: tuple[str, ...] = ()
    owners_dir: Optional[Path] = None
    install_sh_path: Path = HERE / "install-worker.sh"
    ui_html_path: Path = HERE / "ui.html"
    fleet_html_path: Path = HERE / "fleet.html"
    nda_text_path: Optional[Path] = None
    nda_title: str = "Contributor Confidentiality Agreement"
    nda_exempt_emails: tuple[str, ...] = ()
    nda_email_webhook_url: str = ""
    nda_email_webhook_token: str = ""
    nda_email_subject: str = "Copy of your signed Contributor Confidentiality Agreement"

    def effective_owners_dir(self) -> Path:
        return self.owners_dir or (self.authorized_keys_path.parent / "portal-owners")

    def effective_api_url(self) -> str:
        return (self.api_url or f"{self.portal_url.rstrip('/')}/farm-api/v1").rstrip("/")

    def __post_init__(self) -> None:
        if not SERVER_KEY_RE.fullmatch(self.farmd_server_key):
            raise ValueError("farmd_server_key must be 64 lowercase hex characters.")
        for rk in self.release_keys:
            if not SERVER_KEY_RE.fullmatch(rk):
                raise ValueError("release_keys entries must be 64 lowercase hex characters.")
        if self.nda_text_path is not None:
            if not self.nda_text_path.is_file():
                raise ValueError(f"nda_text_path does not exist: {self.nda_text_path}")
            if not self.nda_text_path.read_text(encoding="utf-8").strip():
                raise ValueError("nda_text_path must not be empty.")


RELEASE_VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+.][0-9A-Za-z.-]+)?")


def _release_version(binary: Path, platform: str, sha256: str) -> Optional[str]:
    """The version of a staged binary, from the releases.json in its directory.

    The entry counts only when its hash is that of the staged file, so a list
    and a binary from different releases never show a wrong version.
    """
    manifest = binary.parent / "releases.json"
    try:
        entry = json.loads(manifest.read_text(encoding="utf-8"))[platform]
        version, listed = entry["version"], entry["sha256"]
    except FileNotFoundError:
        return None
    except (OSError, ValueError, KeyError, TypeError) as exc:
        LOGGER.warning("no %s version from %s: %r", platform, manifest, exc)
        return None
    if listed != sha256:
        LOGGER.warning("%s lists another %s binary than %s", manifest, platform, binary)
        return None
    return version if isinstance(version, str) and RELEASE_VERSION_RE.fullmatch(version) else None


def _windows_filename(version: Optional[str]) -> str:
    return f"farmd-{version}.exe" if version else "farmd.exe"


def _linux_filename(version: Optional[str]) -> str:
    return f"farmd-{version}-linux-x86_64" if version else "farmd"


def _version_badges(windows: Optional[str], linux: Optional[str]) -> str:
    """One badge when every staged binary has the same version, else one each."""
    if windows and windows == linux:
        labels = [f"Latest: v{windows}"]
    else:
        labels = [f"{name}: v{v}" for name, v in (("Windows", windows), ("Linux", linux)) if v]
    return "".join(f'<span class="version-badge">{html.escape(label)}</span>' for label in labels)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def mint_worker_token(farmd_bin: Path, state_dir: Path, worker_name: str) -> str:
    """Mint a worker-only token via `farmd token mint --state <DIR> --id <worker> --role worker`.

    Captures stdout into an atomic 0600 temp file inside a private 0700 temp directory
    and unlinks it immediately after reading. Never logs the token.
    """
    validate_worker_name(worker_name)
    cmd = [
        str(farmd_bin),
        "token",
        "mint",
        "--state",
        str(state_dir),
        "--id",
        worker_name,
        "--role",
        "worker",
        "--waiting",
    ]
    tmp_dir = Path(tempfile.mkdtemp(prefix="farmd-mint-"))
    os.chmod(tmp_dir, 0o700)
    token_tmp = tmp_dir / "token.tmp"
    try:
        fd = os.open(str(token_tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            with os.fdopen(fd, "wb") as out_fh:
                proc = subprocess.run(
                    cmd,
                    stdout=out_fh,
                    stderr=subprocess.PIPE,
                    check=False,
                    timeout=30,
                )
        except BaseException:
            token_tmp.unlink(missing_ok=True)
            raise

        if proc.returncode != 0:
            err_msg = proc.stderr.decode("utf-8", errors="replace").strip()
            if "token-exists" in err_msg:
                lst = subprocess.run(
                    [str(farmd_bin), "token", "list", "--state", str(state_dir)],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    check=False,
                    timeout=30,
                )
                existing_role = None
                for line in lst.stdout.decode("utf-8", errors="replace").splitlines():
                    parts = line.split()
                    if len(parts) >= 2 and parts[0] == worker_name:
                        existing_role = parts[1]
                        break
                if existing_role != "worker":
                    raise ValueError(f"Worker name {worker_name!r} is reserved (role={existing_role or 'unknown'}).")
                rev = subprocess.run(
                    [str(farmd_bin), "token", "revoke", "--state", str(state_dir), "--id", worker_name],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    check=False,
                    timeout=30,
                )
                if rev.returncode != 0:
                    rev_err = rev.stderr.decode("utf-8", errors="replace").strip()
                    LOGGER.error("farmd token revoke failed for worker=%s exit=%d stderr=%s", worker_name, rev.returncode, rev_err)
                    raise RuntimeError(f"farmd token revoke failed (exit {rev.returncode}).")
                LOGGER.info("Rotated existing worker token for worker=%s", worker_name)
                token_tmp.unlink(missing_ok=True)
                fd2 = os.open(str(token_tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                try:
                    with os.fdopen(fd2, "wb") as out_fh2:
                        proc = subprocess.run(cmd, stdout=out_fh2, stderr=subprocess.PIPE, check=False, timeout=30)
                except BaseException:
                    token_tmp.unlink(missing_ok=True)
                    raise
                if proc.returncode != 0:
                    err_msg = proc.stderr.decode("utf-8", errors="replace").strip()
                    LOGGER.error("farmd token re-mint failed for worker=%s exit=%d stderr=%s", worker_name, proc.returncode, err_msg)
                    raise RuntimeError(f"farmd token re-mint failed (exit {proc.returncode}).")
            else:
                LOGGER.error(
                    "farmd token mint failed for worker=%s exit=%d stderr=%s",
                    worker_name,
                    proc.returncode,
                    err_msg,
                )
                raise RuntimeError(f"farmd token mint failed (exit {proc.returncode}).")

        token = token_tmp.read_text(encoding="utf-8").strip()
        if not token or "\n" in token or "\r" in token:
            raise RuntimeError("farmd token mint returned an empty or malformed token.")
        return token
    finally:
        token_tmp.unlink(missing_ok=True)
        try:
            tmp_dir.rmdir()
        except OSError:
            pass


def mint_pairing_token(
    farmd_bin: Path,
    state_dir: Path,
    worker_name: str,
    ttl_secs: int = 900,
    role: str = "client",
) -> tuple[str, int]:
    """Mint a short-lived single-use pairing token via `farmd token mint-pairing`."""
    validate_worker_name(worker_name)
    if role not in ("client", "worker"):
        raise ValidationError("role must be 'client' or 'worker'.")
    cmd = [
        str(farmd_bin),
        "token",
        "mint-pairing",
        "--state",
        str(state_dir),
        "--id",
        worker_name,
        "--role",
        role,
        "--ttl-secs",
        str(ttl_secs),
        "--waiting",
    ]
    tmp_dir = Path(tempfile.mkdtemp(prefix="farmd-pair-"))
    os.chmod(tmp_dir, 0o700)
    out_tmp = tmp_dir / "pair.tmp"
    try:
        fd = os.open(str(out_tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            with os.fdopen(fd, "wb") as out_fh:
                proc = subprocess.run(
                    cmd,
                    stdout=out_fh,
                    stderr=subprocess.PIPE,
                    check=False,
                    timeout=30,
                )
        except BaseException:
            out_tmp.unlink(missing_ok=True)
            raise
        if proc.returncode != 0:
            err_msg = proc.stderr.decode("utf-8", errors="replace").strip()
            raise RuntimeError(f"farmd token mint-pairing failed (exit {proc.returncode}): {err_msg}")
        doc = json.loads(out_tmp.read_text(encoding="utf-8"))
        tok = str(doc["pairing_token"]).strip()
        exp = int(doc["expires_ms"])
        if not tok:
            raise RuntimeError("farmd token mint-pairing returned empty pairing_token")
        return tok, exp
    finally:
        out_tmp.unlink(missing_ok=True)
        try:
            tmp_dir.rmdir()
        except OSError:
            pass


class OwnershipError(Exception):
    """Raised when an account attempts to modify another account's machine ID."""


def claim_or_verify_owner(owners_dir: Path, worker_name: str, owner_email: str) -> None:
    """Bind `worker_name` to `owner_email` durably under an exclusive lock.

    Raises OwnershipError if `worker_name` is already registered to a different
    email address, preventing cross-user credential or SSH-key hijacking.
    """
    validate_worker_name(worker_name)
    normalized_owner = owner_email.strip().lower()
    if not normalized_owner:
        raise OwnershipError("Authenticated owner email is required.")
    owners_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(owners_dir, 0o700)
    records_dir = owners_dir / "machines"
    records_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(records_dir, 0o700)
    lock_path = owners_dir / ".owners.lock"
    rec_path = records_dir / f"{worker_name}.json"
    with lock_path.open("a+", encoding="utf-8") as lock_fh:
        os.chmod(lock_path, 0o600)
        fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX)
        try:
            if rec_path.exists():
                raw = json.loads(rec_path.read_text(encoding="utf-8"))
                existing = str(raw.get("owner", "")).strip().lower()
                if not existing or existing != normalized_owner:
                    raise OwnershipError(
                        f"Machine name '{worker_name}' is already registered to another account."
                    )
                return
            payload = json.dumps(
                {
                    "worker_name": worker_name,
                    "owner": normalized_owner,
                    "registered_ms": int(time.time() * 1000),
                },
                sort_keys=True,
            ).encode("utf-8")
            tmp_path = records_dir / f".{worker_name}.tmp.{os.getpid()}"
            fd = os.open(str(tmp_path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            try:
                with os.fdopen(fd, "wb") as out_fh:
                    out_fh.write(payload)
                    out_fh.flush()
                    os.fsync(out_fh.fileno())
                os.replace(tmp_path, rec_path)
            except BaseException:
                tmp_path.unlink(missing_ok=True)
                raise
        finally:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)


def _atomic_write_json(path: Path, data: dict[str, object]) -> None:
    """Write JSON to `path` atomically with mode 0600."""
    payload = json.dumps(data, sort_keys=True).encode("utf-8")
    tmp_path = path.parent / f".{path.name}.tmp.{os.getpid()}"
    fd = os.open(str(tmp_path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "wb") as out_fh:
            out_fh.write(payload)
            out_fh.flush()
            os.fsync(out_fh.fileno())
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


def _nda_record_path(owners_dir: Path, email: str) -> Path:
    digest = hashlib.sha256(email.strip().lower().encode("utf-8")).hexdigest()
    return owners_dir / "nda" / f"{digest}.json"


def _load_nda_text_and_hash(cfg: PortalConfig) -> tuple[str, str]:
    if cfg.nda_text_path is None:
        raise ValueError("NDA is not configured.")
    text = cfg.nda_text_path.read_text(encoding="utf-8").strip()
    if not text:
        raise ValueError("nda_text_path must not be empty.")
    version_hash = hashlib.sha256(text.encode("utf-8")).hexdigest()
    return text, version_hash


def validate_typed_name(raw: object) -> str:
    """Validate a contributor's typed full name for NDA signing."""
    if not isinstance(raw, str):
        raise ValidationError("Please type your full name (2 to 120 characters).")
    if "\n" in raw or "\r" in raw:
        raise ValidationError("Typed name must be a single line.")
    cleaned = raw.strip()
    if len(cleaned) < 2 or len(cleaned) > 120:
        raise ValidationError("Please type your full name (2 to 120 characters).")
    return cleaned


def nda_status_for_user(cfg: PortalConfig, user_email: str) -> dict[str, object]:
    """Return the current NDA gate status for `user_email`."""
    if cfg.nda_text_path is None:
        return {"enabled": False, "required": False, "exempt": False, "signed": False}
    nda_text, version_hash = _load_nda_text_and_hash(cfg)
    norm_email = user_email.strip().lower()
    exempt_set = {e.strip().lower() for e in cfg.nda_exempt_emails if e.strip()}
    if norm_email in exempt_set:
        return {
            "enabled": True,
            "required": False,
            "exempt": True,
            "signed": False,
            "title": cfg.nda_title,
            "nda_version_sha256": version_hash,
        }
    rec_path = _nda_record_path(cfg.effective_owners_dir(), norm_email)
    if rec_path.is_file():
        try:
            rec_obj: object = json.loads(rec_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            rec_obj = None
        if (
            isinstance(rec_obj, dict)
            and rec_obj.get("nda_version_sha256") == version_hash
            and isinstance(rec_obj.get("typed_name"), str)
            and bool(rec_obj["typed_name"].strip())
        ):
            return {
                "enabled": True,
                "required": False,
                "exempt": False,
                "signed": True,
                "title": cfg.nda_title,
                "nda_version_sha256": version_hash,
                "signed_record": rec_obj,
            }
    return {
        "enabled": True,
        "required": True,
        "exempt": False,
        "signed": False,
        "title": cfg.nda_title,
        "text": nda_text,
        "nda_version_sha256": version_hash,
    }


def _send_nda_email_copy(
    cfg: PortalConfig, record: dict[str, object], nda_text: str
) -> tuple[bool, str]:
    """Post a copy of the signed NDA to the configured email webhook, if any."""
    if not cfg.nda_email_webhook_url:
        return False, "skipped_not_configured"
    body = (
        f"{cfg.nda_title}\n\n"
        f"Signed by: {record['typed_name']} ({record['email']})\n"
        f"Signed at (UTC): {record['signed_at_utc']}\n"
        f"Agreement SHA-256: {record['nda_version_sha256']}\n\n"
        "---\n\n"
        f"{nda_text}\n"
    )
    payload = json.dumps(
        {
            "to": record["email"],
            "subject": cfg.nda_email_subject,
            "body": body,
            "signed_record": record,
        }
    ).encode("utf-8")
    headers = {
        "Content-Type": "application/json",
        "User-Agent": "farmd-portal/1.0",
    }
    if cfg.nda_email_webhook_token:
        headers["Authorization"] = f"Bearer {cfg.nda_email_webhook_token}"
    req = urllib.request.Request(
        cfg.nda_email_webhook_url,
        data=payload,
        headers=headers,
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=5.0) as resp:
            if 200 <= resp.status < 300:
                return True, "sent"
            return False, f"failed: HTTP {resp.status}"
    except Exception as exc:
        LOGGER.warning("nda email delivery failed user=%s error=%s", record["email"], exc)
        msg = str(exc).replace("\n", " ")[:200]
        return False, f"failed: {msg}"


def record_nda_signature(
    cfg: PortalConfig, user_email: str, typed_name_raw: object
) -> dict[str, object]:
    """Validate, persist, and optionally email a contributor NDA signature."""
    if cfg.nda_text_path is None:
        raise ValidationError("NDA is not enabled on this portal.")
    clean_name = validate_typed_name(typed_name_raw)
    norm_email = user_email.strip().lower()
    if not norm_email:
        raise OwnershipError("Authenticated user email is required.")
    nda_text, version_hash = _load_nda_text_and_hash(cfg)
    owners_dir = cfg.effective_owners_dir()
    owners_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(owners_dir, 0o700)
    nda_dir = owners_dir / "nda"
    nda_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(nda_dir, 0o700)
    lock_path = owners_dir / ".nda.lock"
    rec_path = _nda_record_path(owners_dir, norm_email)
    with lock_path.open("a+", encoding="utf-8") as lock_fh:
        os.chmod(lock_path, 0o600)
        fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX)
        try:
            if rec_path.is_file():
                try:
                    existing: object = json.loads(rec_path.read_text(encoding="utf-8"))
                except (OSError, ValueError):
                    existing = None
                if (
                    isinstance(existing, dict)
                    and existing.get("nda_version_sha256") == version_hash
                    and isinstance(existing.get("typed_name"), str)
                    and bool(existing["typed_name"].strip())
                ):
                    return existing
            signed_at_utc = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
            record: dict[str, object] = {
                "email": norm_email,
                "typed_name": clean_name,
                "signed_at": signed_at_utc,
                "signed_at_utc": signed_at_utc,
                "nda_version_sha256": version_hash,
                "email_sent": False,
                "email_delivery_status": "pending",
            }
            email_sent, delivery_status = _send_nda_email_copy(cfg, record, nda_text)
            record["email_sent"] = email_sent
            record["email_delivery_status"] = delivery_status
            _atomic_write_json(rec_path, record)
            LOGGER.info(
                "recorded nda signature user=%s sha256=%s email_status=%s",
                norm_email,
                version_hash[:12],
                delivery_status,
            )
            return record
        finally:
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_UN)


def encode_connection_code(
    api_url: str,
    server_key: str,
    pairing_token: str,
    expires_ms: int,
    release_keys: Sequence[str] = (),
) -> str:
    body: dict[str, object] = {
        "v": 1,
        "server": api_url.rstrip("/"),
        "server_key": server_key,
        "pairing_token": pairing_token,
        "expires_ms": expires_ms,
    }
    if release_keys:
        body["release_keys"] = list(release_keys)
    payload = json.dumps(body, separators=(",", ":")).encode("utf-8")
    b64 = base64.urlsafe_b64encode(payload).rstrip(b"=").decode("ascii")
    return f"farmd1_{b64}"


def build_install_commands(cfg: PortalConfig, worker_name: str, farmd_sha256: Optional[str]) -> dict[str, str]:
    """Build the copy-pasteable installer command (never containing the token)."""
    base = cfg.portal_url.rstrip("/")
    linux_args = [
        "--portal-url",
        base,
        "--worker-name",
        worker_name,
        "--ssh-host",
        cfg.ssh_host,
        "--ssh-user",
        cfg.ssh_user,
        "--server-key",
        cfg.farmd_server_key,
    ]
    if cfg.ssh_host_fingerprint:
        linux_args += ["--ssh-fingerprint", cfg.ssh_host_fingerprint]
    if farmd_sha256:
        linux_args += ["--farmd-sha256", farmd_sha256]
    for key in cfg.release_keys:
        linux_args += ["--release-key", key]

    linux_cmd = (
        f"curl -fsSL {shlex.quote(base + '/downloads/install.sh')} -o /tmp/install-worker.sh "
        f"&& bash /tmp/install-worker.sh {shlex.join(linux_args)}"
    )

    return {
        "linux": linux_cmd,
    }


class FarmPortalServer(ThreadingHTTPServer):
    """HTTP server holding immutable portal config and authenticator."""

    allow_reuse_address = True

    def __init__(
        self,
        server_address: tuple[str, int],
        config: PortalConfig,
        authenticator: PortalAuthenticator,
    ) -> None:
        self.config = config
        self.authenticator = authenticator
        self.ui_template = config.ui_html_path.read_text(encoding="utf-8")
        self.fleet_template = config.fleet_html_path.read_text(encoding="utf-8")
        self.fleet = FleetReader(config.farmd_bin, config.farmd_state_dir)
        super().__init__(server_address, _PortalHandler)


class _PortalHandler(BaseHTTPRequestHandler):
    server: FarmPortalServer

    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        LOGGER.info("%s - %s", self.address_string(), format % args)

    def _send_security_headers(self) -> None:
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("X-Frame-Options", "DENY")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; "
            "connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
        )

    def _send_json(self, status: int, payload: dict[str, object], *, no_store: bool = True) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self._send_security_headers()
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        if no_store:
            self.send_header("Cache-Control", "no-store")
            self.send_header("Pragma", "no-cache")
        self.end_headers()
        self.wfile.write(body)

    def _send_html(self, status: int, body_text: str) -> None:
        body = body_text.encode("utf-8")
        self.send_response(status)
        self._send_security_headers()
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        # A phone must not bring an old page, and its old script, back from any cache.
        self.send_header("Cache-Control", "no-store, no-cache, must-revalidate")
        self.end_headers()
        self.wfile.write(body)

    def _send_file(
        self,
        path: Optional[Path],
        content_type: str,
        filename: str,
        saved_as: Optional[Callable[[Path, str], str]] = None,
    ) -> None:
        if path is None or not path.is_file():
            self._send_json(HTTPStatus.NOT_FOUND, {"error": f"Download '{filename}' is not available."})
            return
        resolved = path.resolve()
        if not resolved.is_file():
            self._send_json(HTTPStatus.NOT_FOUND, {"error": f"Download '{filename}' is not available."})
            return
        data = resolved.read_bytes()
        sha256 = hashlib.sha256(data).hexdigest()
        if saved_as is not None:
            filename = saved_as(path, sha256)
        self.send_response(HTTPStatus.OK)
        self._send_security_headers()
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Disposition", f'attachment; filename="{filename}"')
        self.send_header("Content-Length", str(len(data)))
        self.send_header("X-Content-Sha256", sha256)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def _require_auth(self) -> Optional[str]:
        try:
            return self.server.authenticator.authenticate(dict(self.headers.items()))
        except AuthError as exc:
            LOGGER.warning("auth denied path=%s status=%d reason=%s", self.path, exc.status, exc.message)
            self._send_json(exc.status, {"error": exc.message})
            return None

    def _require_dashboard_auth(self) -> Optional[str]:
        try:
            return self.server.authenticator.authenticate_dashboard(dict(self.headers.items()))
        except AuthError as exc:
            LOGGER.warning("dashboard auth denied path=%s status=%d reason=%s", self.path, exc.status, exc.message)
            self._send_json(exc.status, {"error": exc.message})
            return None

    def _serve_dashboard(self, section: str, rel_path: str) -> None:
        dash_root = self.server.config.dashboards_dir
        if dash_root is None:
            self._send_json(HTTPStatus.NOT_FOUND, {"error": "Dashboards are not configured on this server."})
            return
        section_root = (dash_root / section).resolve()
        if not section_root.is_dir():
            self._send_json(HTTPStatus.NOT_FOUND, {"error": f"Dashboard '{section}' is not published yet."})
            return
        clean_rel = rel_path.lstrip("/") or "index.html"
        if ".." in Path(clean_rel).parts:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "Invalid dashboard asset path."})
            return
        candidate = (section_root / clean_rel).resolve()
        try:
            candidate.relative_to(section_root)
        except ValueError:
            self._send_json(HTTPStatus.FORBIDDEN, {"error": "Path escapes dashboard root."})
            return
        if not candidate.is_file():
            self._send_json(HTTPStatus.NOT_FOUND, {"error": "Dashboard asset not found."})
            return
        content_types = {
            ".html": "text/html; charset=utf-8",
            ".json": "application/json; charset=utf-8",
            ".csv": "text/csv; charset=utf-8",
            ".svg": "image/svg+xml",
            ".css": "text/css; charset=utf-8",
            ".js": "application/javascript; charset=utf-8",
        }
        ctype = content_types.get(candidate.suffix.lower())
        if ctype is None:
            self._send_json(HTTPStatus.FORBIDDEN, {"error": "Unsupported dashboard asset type."})
            return
        data = candidate.read_bytes()
        self.send_response(HTTPStatus.OK)
        self._send_security_headers()
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self) -> None:  # noqa: N802
        path = urlsplit(self.path).path
        if path == "/healthz":
            self._send_json(HTTPStatus.OK, {"status": "ok"})
            return

        for section in ("validate", "bench"):
            if path == f"/{section}":
                if self._require_dashboard_auth() is None:
                    return
                self.send_response(HTTPStatus.FOUND)
                self._send_security_headers()
                self.send_header("Location", f"/{section}/")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            prefix = f"/{section}/"
            if path.startswith(prefix):
                if self._require_dashboard_auth() is None:
                    return
                self._serve_dashboard(section, path[len(prefix):])
                return

        user_email = self._require_auth()
        if user_email is None:
            return

        cfg = self.server.config
        if path == "/":
            portal_host = urlsplit(cfg.portal_url).netloc or cfg.portal_url
            dashboard_links = '<a href="/farm">Fleet dashboard (/farm)</a>'
            if cfg.dashboards_dir is not None and cfg.dashboards_dir.is_dir():
                dashboard_links += (
                    '<a href="/validate/">Test Health (/validate/)</a>'
                    '<a href="/bench/">Benchmarks (/bench/)</a>'
                )
            dashboard_nav = f'<nav class="portal-nav">{dashboard_links}</nav>'
            win_version: Optional[str] = None
            linux_version: Optional[str] = None
            if cfg.farmd_windows_download_path is not None and cfg.farmd_windows_download_path.is_file():
                win_sha = _sha256_file(cfg.farmd_windows_download_path)
                win_version = _release_version(cfg.farmd_windows_download_path, "windows-x86_64", win_sha)
                win_size_kib = max(1, cfg.farmd_windows_download_path.stat().st_size // 1024)
                windows_dl_block = (
                    '<div class="platform-actions">'
                    '<a class="dl-primary" href="/downloads/farmd.exe" id="dl-farmd-exe">'
                    f"Download farmd.exe{f' v{win_version}' if win_version else ''} ({win_size_kib:,} KiB)</a>"
                    "</div>"
                    '<div class="sha-row"><span class="sha-label">SHA-256:</span> '
                    f'<code id="win-sha256">{html.escape(win_sha, quote=True)}</code></div>'
                )
            else:
                windows_dl_block = (
                    '<p class="hint"><em>Windows binary not staged on this server.</em></p>'
                )
            if cfg.farmd_download_path is not None and cfg.farmd_download_path.is_file():
                linux_sha = _sha256_file(cfg.farmd_download_path)
                linux_version = _release_version(cfg.farmd_download_path, "linux-x86_64", linux_sha)
                linux_size_kib = max(1, cfg.farmd_download_path.stat().st_size // 1024)
                linux_dl_block = (
                    '<div class="platform-actions">'
                    '<a class="dl-primary secondary-dl" href="/downloads/farmd" id="dl-farmd-linux">'
                    f"Download farmd{f' v{linux_version}' if linux_version else ''} ({linux_size_kib:,} KiB)</a>"
                    "</div>"
                    '<div class="sha-row"><span class="sha-label">SHA-256:</span> '
                    f'<code id="linux-sha256">{html.escape(linux_sha, quote=True)}</code></div>'
                )
            else:
                linux_dl_block = (
                    '<p class="hint"><em>Linux binary not staged on this server.</em></p>'
                )
            rendered = (
                self.server.ui_template
                .replace("__USER_EMAIL__", html.escape(user_email, quote=True))
                .replace("__PORTAL_HOST__", html.escape(portal_host, quote=True))
                .replace("__DASHBOARD_NAV__", dashboard_nav)
                .replace("__WINDOWS_DOWNLOAD_BLOCK__", windows_dl_block)
                .replace("__LINUX_DOWNLOAD_BLOCK__", linux_dl_block)
                .replace("__VERSION_BADGES__", _version_badges(win_version, linux_version))
                .replace("__WINDOWS_FILENAME__", html.escape(_windows_filename(win_version), quote=True))
                .replace("__LINUX_FILENAME__", html.escape(_linux_filename(linux_version), quote=True))
                .replace("__SSH_USER__", html.escape(cfg.ssh_user, quote=True))
                .replace("__SSH_HOST__", html.escape(cfg.ssh_host, quote=True))
                .replace(
                    "__SSH_HOST_FINGERPRINT__",
                    html.escape(cfg.ssh_host_fingerprint or "(not configured)", quote=True),
                )
                .replace("__FARMD_SERVER_KEY__", html.escape(cfg.farmd_server_key, quote=True))
                .replace(
                    "__NDA_STATE_JSON__",
                    json.dumps(nda_status_for_user(cfg, user_email))
                    .replace("<", "\\u003c")
                    .replace(">", "\\u003e")
                    .replace("&", "\\u0026"),
                )
            )
            self._send_html(HTTPStatus.OK, rendered)
            return

        if path == "/api/nda":
            self._send_json(HTTPStatus.OK, nda_status_for_user(cfg, user_email))
            return

        if path == "/farm":
            self._send_html(
                HTTPStatus.OK,
                self.server.fleet_template.replace("__USER_EMAIL__", html.escape(user_email, quote=True)),
            )
            return
        if path.startswith("/api/fleet/"):
            query = parse_qs(urlsplit(self.path).query, keep_blank_values=True)
            try:
                reply = self.server.fleet.answer(path[len("/api/fleet/"):], query)
            except FleetError as exc:
                self._send_json(exc.status, {"error": str(exc)})
                return
            if reply is not None:
                self._send_json(HTTPStatus.OK, reply)
                return

        if path == "/downloads/install.sh":
            self._send_file(cfg.install_sh_path, "text/x-shellscript; charset=utf-8", "install-worker.sh")
            return
        if path == "/downloads/farmd":
            self._send_file(
                cfg.farmd_download_path,
                "application/octet-stream",
                "farmd",
                lambda path, sha: _linux_filename(_release_version(path, "linux-x86_64", sha)),
            )
            return
        if path == "/downloads/farmd.exe":
            self._send_file(
                cfg.farmd_windows_download_path,
                "application/octet-stream",
                "farmd.exe",
                lambda path, sha: _windows_filename(_release_version(path, "windows-x86_64", sha)),
            )
            return

        self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found."})

    def _read_json_object(self) -> Optional[dict[str, object]]:
        raw_len = self.headers.get("Content-Length")
        if raw_len is None:
            self._send_json(HTTPStatus.LENGTH_REQUIRED, {"error": "Content-Length header is required."})
            return None
        try:
            length = int(raw_len)
        except ValueError:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "Invalid Content-Length header."})
            return None
        if length <= 0 or length > MAX_BODY_BYTES:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "Request body is empty or too large."})
            return None
        raw_body = self.rfile.read(length)
        try:
            payload: object = json.loads(raw_body.decode("utf-8"))
        except Exception:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "Request body must be valid JSON."})
            return None
        if not isinstance(payload, dict):
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "JSON body must be an object."})
            return None
        return payload

    def _require_nda_signed(self, user_email: str) -> bool:
        status = nda_status_for_user(self.server.config, user_email)
        if status.get("required"):
            self._send_json(
                HTTPStatus.FORBIDDEN,
                {
                    "error": "Please review and sign the contributor NDA before registering a machine.",
                    "nda_required": True,
                    "nda_version_sha256": status.get("nda_version_sha256"),
                },
            )
            return False
        return True

    def do_POST(self) -> None:  # noqa: N802
        # Authenticate BEFORE any route branching (CRIT-1).
        user_email = self._require_auth()
        if user_email is None:
            return

        path = urlsplit(self.path).path
        if path == "/api/nda/sign":
            self._handle_nda_sign(user_email)
            return
        if path == "/api/connection-code":
            self._handle_connection_code(user_email)
            return
        if path != "/api/register":
            self._send_json(HTTPStatus.NOT_FOUND, {"error": "Not found."})
            return

        if not self._require_nda_signed(user_email):
            return

        payload = self._read_json_object()
        if payload is None:
            return

        try:
            raw_worker = payload.get("worker_name", "")
            raw_ssh_key = payload.get("ssh_public_key", "")
            worker_name = validate_worker_name(raw_worker if isinstance(raw_worker, str) else "")
            ssh_key = validate_ssh_public_key(raw_ssh_key if isinstance(raw_ssh_key, str) else "")
        except ValidationError as exc:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
            return

        cfg = self.server.config
        try:
            claim_or_verify_owner(cfg.effective_owners_dir(), worker_name, user_email)
        except OwnershipError as exc:
            LOGGER.warning("owner conflict user=%s worker=%s", user_email, worker_name)
            self._send_json(HTTPStatus.FORBIDDEN, {"error": str(exc)})
            return
        try:
            authz_status = upsert_authorized_key(cfg.authorized_keys_path, ssh_key, worker_name)
            token = mint_worker_token(cfg.farmd_bin, cfg.farmd_state_dir, worker_name)
        except Exception as exc:
            LOGGER.error("registration failed user=%s worker=%s error=%s", user_email, worker_name, exc)
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": "Worker registration failed."})
            return

        connection_code: Optional[str] = None
        connection_code_expires_ms: Optional[int] = None
        try:
            pair_tok, pair_exp = mint_pairing_token(cfg.farmd_bin, cfg.farmd_state_dir, worker_name)
            connection_code = encode_connection_code(
                cfg.effective_api_url(),
                cfg.farmd_server_key,
                pair_tok,
                pair_exp,
                release_keys=cfg.release_keys,
            )
            connection_code_expires_ms = pair_exp
        except Exception:
            # Older farmd binaries or minimal test fakes may not implement mint-pairing.
            pass

        farmd_sha256: Optional[str] = None
        if cfg.farmd_download_path is not None and cfg.farmd_download_path.is_file():
            farmd_sha256 = _sha256_file(cfg.farmd_download_path)
        farmd_windows_sha256: Optional[str] = None
        if cfg.farmd_windows_download_path is not None and cfg.farmd_windows_download_path.is_file():
            farmd_windows_sha256 = _sha256_file(cfg.farmd_windows_download_path)

        LOGGER.info(
            "registered worker=%s owner=%s authorized_keys=%s",
            worker_name,
            user_email,
            authz_status,
        )
        self._send_json(
            HTTPStatus.OK,
            {
                "worker_name": worker_name,
                "owner": user_email,
                "token": token,
                "connection_code": connection_code,
                "connection_code_expires_ms": connection_code_expires_ms,
                "api_url": cfg.effective_api_url(),
                "authorized_keys_status": authz_status,
                "ssh_host": cfg.ssh_host,
                "ssh_user": cfg.ssh_user,
                "ssh_host_fingerprint": cfg.ssh_host_fingerprint,
                "ssh_known_hosts_line": cfg.ssh_known_hosts_line,
                "farmd_server_key": cfg.farmd_server_key,
                "downloads": {
                    "install_sh": "/downloads/install.sh",
                    "farmd": "/downloads/farmd",
                    "farmd_sha256": farmd_sha256,
                    "farmd_windows": "/downloads/farmd.exe" if farmd_windows_sha256 else None,
                    "farmd_windows_sha256": farmd_windows_sha256,
                },
                "install_commands": build_install_commands(cfg, worker_name, farmd_sha256),
            },
            no_store=True,
        )

    def _handle_nda_sign(self, user_email: str) -> None:
        payload = self._read_json_object()
        if payload is None:
            return
        try:
            record = record_nda_signature(
                self.server.config, user_email, payload.get("typed_name", "")
            )
        except ValidationError as exc:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
            return
        except OwnershipError as exc:
            self._send_json(HTTPStatus.FORBIDDEN, {"error": str(exc)})
            return
        self._send_json(HTTPStatus.OK, {"signed": True, "signed_record": record}, no_store=True)

    def _handle_connection_code(self, user_email: str) -> None:
        if not self._require_nda_signed(user_email):
            return
        payload = self._read_json_object()
        if payload is None:
            return
        try:
            raw_worker = payload.get("worker_name", "")
            worker_name = validate_worker_name(raw_worker if isinstance(raw_worker, str) else "")
        except ValidationError as exc:
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": str(exc)})
            return
        raw_role = payload.get("role", "client")
        role = str(raw_role).strip() if raw_role is not None else "client"
        if role not in ("client", "worker"):
            self._send_json(HTTPStatus.BAD_REQUEST, {"error": "role must be 'client' or 'worker'."})
            return
        cfg = self.server.config
        try:
            claim_or_verify_owner(cfg.effective_owners_dir(), worker_name, user_email)
        except OwnershipError as exc:
            LOGGER.warning("owner conflict user=%s worker=%s", user_email, worker_name)
            self._send_json(HTTPStatus.FORBIDDEN, {"error": str(exc)})
            return
        try:
            pair_tok, pair_exp = mint_pairing_token(
                cfg.farmd_bin, cfg.farmd_state_dir, worker_name, role=role
            )
        except Exception as exc:
            LOGGER.error("connection-code mint failed user=%s worker=%s error=%s", user_email, worker_name, exc)
            if "wrong-role" in str(exc):
                self._send_json(
                    HTTPStatus.CONFLICT,
                    {"error": f"The name {worker_name} is already taken. Please choose a different name."},
                )
                return
            self._send_json(HTTPStatus.INTERNAL_SERVER_ERROR, {"error": "Could not mint connection code."})
            return
        code = encode_connection_code(
            cfg.effective_api_url(),
            cfg.farmd_server_key,
            pair_tok,
            pair_exp,
            release_keys=cfg.release_keys,
        )
        LOGGER.info(
            "minted connection code worker=%s role=%s owner=%s expires_ms=%d",
            worker_name,
            role,
            user_email,
            pair_exp,
        )
        self._send_json(
            HTTPStatus.OK,
            {
                "worker_name": worker_name,
                "role": role,
                "owner": user_email,
                "connection_code": code,
                "expires_ms": pair_exp,
                "expires_in_secs": max(0, int((pair_exp - int(time.time() * 1000)) // 1000)),
                "api_url": cfg.effective_api_url(),
                "farmd_server_key": cfg.farmd_server_key,
                "farmd_release_keys": list(cfg.release_keys),
            },
            no_store=True,
        )


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="farmd self-service worker registration portal")
    ap.add_argument("--bind", default="127.0.0.1", help="Bind address (default: 127.0.0.1)")
    ap.add_argument("--port", type=int, default=8420, help="Listen port (default: 8420)")
    ap.add_argument("--portal-url", default=DEFAULT_PORTAL_URL, help="Public portal URL")
    ap.add_argument(
        "--api-url",
        default="",
        help="Public HTTPS farm API base URL (default: <portal-url>/farm-api/v1)",
    )
    ap.add_argument("--ssh-host", default=DEFAULT_SSH_HOST, help="Farm SSH host")
    ap.add_argument("--ssh-user", default=DEFAULT_SSH_USER, help="Farm SSH tunnel user")
    ap.add_argument("--ssh-host-fingerprint", default="", help="Pinned SHA256 SSH host fingerprint")
    ap.add_argument("--ssh-known-hosts-line", default="", help="Pinned known_hosts line for ssh-host")
    ap.add_argument("--farmd-server-key", default=DEFAULT_SERVER_KEY, help="64-hex farmd server key")
    ap.add_argument(
        "--release-key",
        action="append",
        default=[],
        help="Pinned 64-hex offline Ed25519 release-signing public key (repeatable)",
    )
    ap.add_argument("--farmd-bin", required=True, help="Path to farmd binary used for token minting")
    ap.add_argument("--farmd-state-dir", required=True, help="Path to farmd server state directory")
    ap.add_argument("--authorized-keys", required=True, help="Path to farmd tunnel authorized_keys")
    ap.add_argument("--farmd-download", default="", help="Path to Linux farmd binary served at /downloads/farmd")
    ap.add_argument(
        "--farmd-windows-download",
        default="",
        help="Optional path to Windows farmd.exe client served at /downloads/farmd.exe",
    )
    ap.add_argument("--allowlist", required=True, help="Path to approved users allowlist file")
    ap.add_argument(
        "--dashboard-allowlist",
        default="",
        help="Optional path to read-only dashboard viewer allowlist file (combined with --allowlist)",
    )
    ap.add_argument(
        "--dashboards-dir",
        default="",
        help="Optional directory containing static validate/ and bench/ dashboards",
    )
    ap.add_argument("--nda-text-file", default="", help="Optional path to contributor NDA text file (enables one-time NDA gate)")
    ap.add_argument("--nda-title", default="Contributor Confidentiality Agreement", help="Heading shown on the NDA gate")
    ap.add_argument("--nda-exempt-email", action="append", default=[], help="Email address exempt from the NDA gate (repeatable)")
    ap.add_argument("--nda-exempt-emails-file", default="", help="Optional file of NDA-exempt email addresses (one per line)")
    ap.add_argument("--nda-email-webhook-url", default="", help="Optional HTTPS endpoint to send a copy of signed NDAs")
    ap.add_argument("--nda-email-webhook-token-file", default="", help="Optional file containing Bearer token for --nda-email-webhook-url")
    ap.add_argument(
        "--nda-email-subject",
        default="Copy of your signed Contributor Confidentiality Agreement",
        help="Subject line passed to --nda-email-webhook-url",
    )

    auth_group = ap.add_argument_group("Authentication (choose exactly one mode)")
    auth_group.add_argument("--cf-team-domain", default="", help="Cloudflare Access team domain (<team>.cloudflareaccess.com)")
    auth_group.add_argument("--cf-audience", default="", help="Cloudflare Access application AUD tag")
    auth_group.add_argument("--jwks-file", default="", help="Optional local JWKS JSON file (for offline tests)")
    auth_group.add_argument("--proxy-secret-file", default="", help="File containing shared proxy secret")
    auth_group.add_argument("--dev-user", default="", help="Local dev/test user email ONLY (never use in prod)")
    return ap.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    args = parse_args(argv)
    try:
        allowlist = Allowlist.from_file(Path(args.allowlist))
        dashboard_allowlist = (
            Allowlist.from_file(Path(args.dashboard_allowlist), allow_empty=True)
            if args.dashboard_allowlist
            else None
        )
        proxy_secret = (
            Path(args.proxy_secret_file).read_text(encoding="utf-8").strip()
            if args.proxy_secret_file
            else None
        )
        exempt_emails: list[str] = [e.strip().lower() for e in args.nda_exempt_email if e.strip()]
        if args.nda_exempt_emails_file:
            for line in Path(args.nda_exempt_emails_file).read_text(encoding="utf-8").splitlines():
                stripped = line.split("#", 1)[0].strip().lower()
                if stripped:
                    exempt_emails.append(stripped)
        nda_webhook_token = (
            Path(args.nda_email_webhook_token_file).read_text(encoding="utf-8").strip()
            if args.nda_email_webhook_token_file
            else ""
        )
        authenticator = PortalAuthenticator(
            allowlist=allowlist,
            dashboard_allowlist=dashboard_allowlist,
            cf_team_domain=args.cf_team_domain or None,
            cf_audience=args.cf_audience or None,
            jwks_file=Path(args.jwks_file) if args.jwks_file else None,
            proxy_secret=proxy_secret,
            dev_user=args.dev_user or None,
        )
        config = PortalConfig(
            portal_url=args.portal_url,
            ssh_host=args.ssh_host,
            ssh_user=args.ssh_user,
            ssh_host_fingerprint=args.ssh_host_fingerprint,
            ssh_known_hosts_line=args.ssh_known_hosts_line,
            farmd_server_key=args.farmd_server_key,
            farmd_bin=Path(args.farmd_bin),
            farmd_state_dir=Path(args.farmd_state_dir),
            authorized_keys_path=Path(args.authorized_keys),
            farmd_download_path=Path(args.farmd_download) if args.farmd_download else None,
            farmd_windows_download_path=(
                Path(args.farmd_windows_download) if args.farmd_windows_download else None
            ),
            dashboards_dir=Path(args.dashboards_dir) if args.dashboards_dir else None,
            api_url=args.api_url,
            release_keys=tuple(k.strip().lower() for k in args.release_key if k.strip()),
            nda_text_path=Path(args.nda_text_file) if args.nda_text_file else None,
            nda_title=args.nda_title,
            nda_exempt_emails=tuple(exempt_emails),
            nda_email_webhook_url=args.nda_email_webhook_url.strip(),
            nda_email_webhook_token=nda_webhook_token,
            nda_email_subject=args.nda_email_subject,
        )
    except (AuthConfigError, ValueError, OSError) as exc:
        print(f"farm-portal configuration error: {exc}", file=sys.stderr)
        return 2

    if authenticator.mode == "dev-user":
        LOGGER.warning("RUNNING IN --dev-user TEST MODE (%s) — NEVER USE IN PRODUCTION", args.dev_user)

    httpd = FarmPortalServer((args.bind, args.port), config, authenticator)
    LOGGER.info("farm-portal listening on http://%s:%d (auth=%s)", args.bind, args.port, authenticator.mode)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
