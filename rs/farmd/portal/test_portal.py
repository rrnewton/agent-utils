#!/usr/bin/env python3
"""Offline pytest suite for the farm.example.com registration portal & CLI installers.

Zero cloud or network access required. Every guard includes a negative control.
"""
from __future__ import annotations

import base64
import contextlib
import dataclasses
import hashlib
import importlib
import json
import logging
import os
import re
import stat
import struct
import subprocess
import sys
import threading
import urllib.error
import urllib.request
from collections.abc import Iterator, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol, cast

import pytest


class _RsaPublicKey(Protocol):
    """An opaque ``cryptography`` RSA public key: only PyJWT reads it."""


class _RsaPrivateKey(Protocol):
    """The part of a ``cryptography`` RSA private key these tests use."""

    def public_key(self) -> _RsaPublicKey: ...


class _RsaModule(Protocol):
    """The part of ``cryptography``'s ``rsa`` module these tests use."""

    def generate_private_key(self, *, public_exponent: int, key_size: int) -> _RsaPrivateKey: ...


class _RsaAlgorithm(Protocol):
    """The part of PyJWT's ``RSAAlgorithm`` these tests use."""

    @staticmethod
    def to_jwk(key_obj: _RsaPublicKey) -> str: ...


class _JwtAlgorithms(Protocol):
    """The part of ``jwt.algorithms`` these tests use."""

    RSAAlgorithm: _RsaAlgorithm


class _JwtModule(Protocol):
    """The part of PyJWT these tests use."""

    def encode(
        self,
        payload: Mapping[str, object],
        key: _RsaPrivateKey,
        *,
        algorithm: str,
        headers: dict[str, str],
    ) -> str: ...


# PyJWT and cryptography are real test dependencies here, so a missing installation
# still fails at collection. Both load by name for the same reason as in auth.py: an
# environment that only type-checks the repository may have neither package installed
# (CI doesn't), and the protocols above pin the small surface the tests call either way.
_jwt = cast(_JwtModule, importlib.import_module("jwt"))
_jwt_algorithms = cast(_JwtAlgorithms, importlib.import_module("jwt.algorithms"))
_rsa = cast(
    _RsaModule,
    importlib.import_module("cryptography.hazmat.primitives.asymmetric.rsa"),
)

PORTAL_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PORTAL_DIR))

import auth as portal_auth  # noqa: E402
import fleet as portal_fleet  # noqa: E402
import server as portal_server  # noqa: E402
import validation as portal_validation  # noqa: E402

SERVER_KEY = "39bec9a304f45aa9bfd9e97a55d67c3a37ab5b7764f5d2b6ba3b9646578f5090"
SSH_FP = "SHA256:testfingerprint1234567890abcdef"
TEAM_DOMAIN = "example.cloudflareaccess.com"
AUDIENCE = "test-cf-access-aud-tag-0123456789"


def _make_ed25519_pubkey(seed_byte: int = 7, comment: str = "bob@laptop") -> str:
    """Build a syntactically and wire-format valid ssh-ed25519 public key."""
    key_type = b"ssh-ed25519"
    pub_bytes = bytes([(seed_byte + i) % 256 for i in range(32)])
    wire = struct.pack(">I", len(key_type)) + key_type + struct.pack(">I", len(pub_bytes)) + pub_bytes
    b64 = base64.b64encode(wire).decode("ascii")
    return f"ssh-ed25519 {b64} {comment}".strip()


def _make_rsa_jwks(tmp_path: Path, kid: str = "kid-1") -> tuple[_RsaPrivateKey, Path]:
    private_key = _rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk_raw: object = json.loads(_jwt_algorithms.RSAAlgorithm.to_jwk(private_key.public_key()))
    assert isinstance(jwk_raw, dict)
    jwk_dict: dict[str, object] = {
        key: value for key, value in jwk_raw.items() if isinstance(key, str)
    }
    jwk_dict["kid"] = kid
    jwk_dict["use"] = "sig"
    jwk_dict["alg"] = "RS256"
    jwks_path = tmp_path / "jwks.json"
    jwks_path.write_text(json.dumps({"keys": [jwk_dict]}), encoding="utf-8")
    return private_key, jwks_path


def _sign_cf_jwt(
    private_key: _RsaPrivateKey,
    *,
    email: str,
    kid: str = "kid-1",
    aud: str = AUDIENCE,
    iss: str = f"https://{TEAM_DOMAIN}",
    exp: int = 2_000_000_000,
    nbf: int = 1_000_000_000,
) -> str:
    return _jwt.encode(
        {"email": email, "aud": [aud], "iss": iss, "exp": exp, "nbf": nbf},
        private_key,
        algorithm="RS256",
        headers={"kid": kid},
    )


def _make_fake_farmd(tmp_path: Path, *, token: str = "tok_secret_one_time_987654321", ping_role: str = "worker") -> Path:
    script = tmp_path / "fake-farmd"
    script.write_text(
        f"""#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
if len(args) >= 2 and args[0] == "token" and args[1] == "mint":
    if "--role" not in args or args[args.index("--role") + 1] != "worker":
        print("refused non-worker role", file=sys.stderr)
        sys.exit(3)
    if "--state" not in args or "--id" not in args:
        print("missing state or id", file=sys.stderr)
        sys.exit(4)
    print({token!r})
    sys.exit(0)
if len(args) >= 2 and args[0] == "token" and args[1] == "mint-pairing":
    if "--role" not in args or args[args.index("--role") + 1] not in ("client", "worker"):
        print("refused invalid pairing role", file=sys.stderr)
        sys.exit(3)
    if "--state" not in args or "--id" not in args:
        print("missing state or id", file=sys.stderr)
        sys.exit(4)
    if args[args.index("--id") + 1] == "taken-name":
        print("farmd: wrong-role: taken-name is reserved for role client, not worker", file=sys.stderr)
        sys.exit(1)
    print(json.dumps({{"pairing_token": "pair_tok_secret_1234567890", "expires_ms": 2000000000000}}))
    sys.exit(0)
if len(args) >= 1 and args[0] == "ping":
    if "--token-file" not in args or "--server-key" not in args:
        print("missing ping args", file=sys.stderr)
        sys.exit(5)
    tok_path = args[args.index("--token-file") + 1]
    with open(tok_path, "r", encoding="utf-8") as fh:
        tok = fh.read().strip()
    if not tok:
        print("empty token file", file=sys.stderr)
        sys.exit(6)
    print(json.dumps({{"ok": True, "role": {ping_role!r}}}))
    sys.exit(0)
if len(args) >= 1 and args[0] == "fleet":
    with open(sys.argv[0] + ".calls", "a", encoding="utf-8") as fh:
        fh.write(" ".join(args) + "\\n")
    if "--state" not in args:
        sys.exit(4)
    if args[1] == "now":
        workers = [{{"id": f"w{{i:02}}", "online": i < 28}} for i in range(30)]
        print(json.dumps({{"now_ms": 1, "load": {{"workers_online": 28}}, "workers": workers}}))
    elif "broken" in args:
        print("corrupt-record: /secret/path", file=sys.stderr)
        sys.exit(1)
    else:
        print(json.dumps({{"view": args[1], "args": args[2:-2]}}))
    sys.exit(0)
print(f"unexpected args: {{args}}", file=sys.stderr)
sys.exit(9)
""",
        encoding="utf-8",
    )
    script.chmod(0o755)
    return script


def _http_request(
    base_url: str,
    path: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    json_body: dict[str, object] | None = None,
) -> tuple[int, dict[str, str], bytes]:
    data = None
    req_headers = dict(headers or {})
    if json_body is not None:
        data = json.dumps(json_body).encode("utf-8")
        req_headers.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(f"{base_url}{path}", data=data, headers=req_headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, {k.lower(): v for k, v in exc.headers.items()}, exc.read()


@dataclass(frozen=True)
class PortalEnv:
    httpd: "portal_server.FarmPortalServer"
    """A running portal on a loopback port, with the key and paths behind it."""

    base_url: str
    priv_key: _RsaPrivateKey
    authz_path: Path
    fake_download: Path
    allowlist_path: Path
    fake_farmd: Path
    state_dir: Path


@pytest.fixture()
def portal_env(tmp_path: Path) -> Iterator[PortalEnv]:
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("# starter allowlist\nalice@example.com\nbob@example.com\n", encoding="utf-8")
    priv_key, jwks_path = _make_rsa_jwks(tmp_path)
    fake_farmd = _make_fake_farmd(tmp_path)
    state_dir = tmp_path / "farmd-state"
    state_dir.mkdir()
    authz_path = tmp_path / "authorized_keys"
    fake_download = tmp_path / "farmd-dist"
    fake_download.write_bytes(b"\x7fELFfake-static-farmd-binary-payload")

    fixed_now = 1_500_000_000.0
    authenticator = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(allowlist_path),
        cf_team_domain=TEAM_DOMAIN,
        cf_audience=AUDIENCE,
        jwks_file=jwks_path,
        wall_clock=lambda: fixed_now,
    )
    config = portal_server.PortalConfig(
        portal_url="https://farm.example.com",
        ssh_host="farm-server.example.com",
        ssh_user="farmd",
        ssh_host_fingerprint=SSH_FP,
        ssh_known_hosts_line=f"farm-server.example.com {_make_ed25519_pubkey(42, '')}",
        farmd_server_key=SERVER_KEY,
        farmd_bin=fake_farmd,
        farmd_state_dir=state_dir,
        authorized_keys_path=authz_path,
        farmd_download_path=fake_download,
    )
    httpd = portal_server.FarmPortalServer(("127.0.0.1", 0), config, authenticator)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    host_raw, port_raw = httpd.server_address[:2]
    host = host_raw.decode("ascii") if isinstance(host_raw, bytes) else str(host_raw)
    port = int(port_raw)
    try:
        yield PortalEnv(
            httpd=httpd,
            base_url=f"http://{host}:{port}",
            priv_key=priv_key,
            authz_path=authz_path,
            fake_download=fake_download,
            allowlist_path=allowlist_path,
            fake_farmd=fake_farmd,
            state_dir=state_dir,
        )
    finally:
        httpd.shutdown()
        httpd.server_close()


def test_auth_refuses_to_start_without_mode(tmp_path: Path) -> None:
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("alice@example.com\n", encoding="utf-8")
    allowlist = portal_auth.Allowlist.from_file(allowlist_path)
    with pytest.raises(portal_auth.AuthConfigError, match="Refusing to start"):
        portal_auth.PortalAuthenticator(allowlist=allowlist)

    rc = portal_server.main(
        [
            "--farmd-bin",
            str(tmp_path / "farmd"),
            "--farmd-state-dir",
            str(tmp_path),
            "--authorized-keys",
            str(tmp_path / "authorized_keys"),
            "--allowlist",
            str(allowlist_path),
        ]
    )
    assert rc == 2


def test_auth_rejects_empty_allowlist(tmp_path: Path) -> None:
    empty = tmp_path / "empty.txt"
    empty.write_text("# comment only\n\n", encoding="utf-8")
    with pytest.raises(portal_auth.AuthConfigError, match="empty"):
        portal_auth.Allowlist.from_file(empty)


def test_allowlist_rejects_bare_username_without_allowed_domains(tmp_path: Path) -> None:
    bare = tmp_path / "bare.txt"
    bare.write_text("alice\n", encoding="utf-8")
    with pytest.raises(portal_auth.AuthConfigError, match="bare username"):
        portal_auth.Allowlist.from_file(bare)

    scoped = portal_auth.Allowlist.from_file(bare, allowed_domains=frozenset({"example.com"}))
    assert scoped.is_allowed("alice@example.com")
    assert not scoped.is_allowed("alice@attacker.test")


@pytest.mark.parametrize(
    "jwks_text",
    ['[1, 2]', '"text"', '{"keys": "abc"}', '{"keys": null}', '{"keys": ["x"]}'],
)
def test_malformed_jwks_never_authenticates(tmp_path: Path, jwks_text: str) -> None:
    # A JWKS document that is not an object of key objects must fail closed
    # rather than yield a key, however well-formed the token itself is.
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("bob@example.com\n", encoding="utf-8")
    priv_key, jwks_path = _make_rsa_jwks(tmp_path)
    jwks_path.write_text(jwks_text, encoding="utf-8")
    authenticator = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(allowlist_path),
        cf_team_domain=TEAM_DOMAIN,
        cf_audience=AUDIENCE,
        jwks_file=jwks_path,
        wall_clock=lambda: 1_500_000_000.0,
    )
    token = _sign_cf_jwt(priv_key, email="bob@example.com")
    with pytest.raises(TypeError, match="JWKS"):
        authenticator.authenticate({"Cf-Access-Jwt-Assertion": token})


def test_jwks_without_keys_is_an_unknown_signing_key(tmp_path: Path) -> None:
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("bob@example.com\n", encoding="utf-8")
    priv_key, jwks_path = _make_rsa_jwks(tmp_path)
    jwks_path.write_text("{}", encoding="utf-8")
    authenticator = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(allowlist_path),
        cf_team_domain=TEAM_DOMAIN,
        cf_audience=AUDIENCE,
        jwks_file=jwks_path,
        wall_clock=lambda: 1_500_000_000.0,
    )
    token = _sign_cf_jwt(priv_key, email="bob@example.com")
    with pytest.raises(portal_auth.AuthError, match="Unknown Cloudflare Access signing key"):
        authenticator.authenticate({"Cf-Access-Jwt-Assertion": token})


def test_cf_access_auth_fail_closed_and_allowlist(portal_env: PortalEnv) -> None:
    base = portal_env.base_url
    priv_key = portal_env.priv_key

    # Missing headers -> 403
    status, _, _ = _http_request(base, "/")
    assert status == 403

    # Spoofed email header without valid JWT -> 403
    status, _, _ = _http_request(base, "/", headers={"Cf-Access-Authenticated-User-Email": "bob@example.com"})
    assert status == 403

    # Valid JWT for allowlisted user -> 200 and renders email
    good_jwt = _sign_cf_jwt(priv_key, email="bob@example.com")
    status, _, body = _http_request(
        base,
        "/",
        headers={
            "Cf-Access-Jwt-Assertion": good_jwt,
            "Cf-Access-Authenticated-User-Email": "bob@example.com",
        },
    )
    assert status == 200
    assert b"bob@example.com" in body

    # Valid JWT for non-allowlisted user -> 403
    stranger_jwt = _sign_cf_jwt(priv_key, email="stranger@example.com")
    status, _, _ = _http_request(base, "/", headers={"Cf-Access-Jwt-Assertion": stranger_jwt})
    assert status == 403

    # Expired JWT -> 403
    expired_jwt = _sign_cf_jwt(priv_key, email="bob@example.com", exp=1_400_000_000)
    status, _, _ = _http_request(base, "/", headers={"Cf-Access-Jwt-Assertion": expired_jwt})
    assert status == 403

    # Wrong audience -> 403
    wrong_aud_jwt = _sign_cf_jwt(priv_key, email="bob@example.com", aud="other-app-aud")
    status, _, _ = _http_request(base, "/", headers={"Cf-Access-Jwt-Assertion": wrong_aud_jwt})
    assert status == 403

    # Tampered signature -> 403
    tampered = good_jwt[:-4] + ("AAAA" if not good_jwt.endswith("AAAA") else "BBBB")
    status, _, _ = _http_request(base, "/", headers={"Cf-Access-Jwt-Assertion": tampered})
    assert status == 403

    # Mismatched Cf-Access-Authenticated-User-Email header vs JWT email -> 403
    status, _, _ = _http_request(
        base,
        "/",
        headers={
            "Cf-Access-Jwt-Assertion": good_jwt,
            "Cf-Access-Authenticated-User-Email": "alice@example.com",
        },
    )
    assert status == 403


@pytest.mark.parametrize(
    "bad_key",
    [
        f"{_make_ed25519_pubkey(1)}\n{_make_ed25519_pubkey(2)}",
        f"{_make_ed25519_pubkey(1)}\r{_make_ed25519_pubkey(2)}",
        f'command="id" {_make_ed25519_pubkey(1)}',
        f"restrict {_make_ed25519_pubkey(1)}",
        "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ user@host",
        "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY= user@host",
        f"{_make_ed25519_pubkey(1, '')} $(whoami)",
        f"{_make_ed25519_pubkey(1, '')} user;rm",
        "ssh-ed25519 not-valid-base64!!! user@host",
        "ssh-ed25519 AAAA user@host",
    ],
)
def test_ssh_pubkey_injection_negative_controls(portal_env: PortalEnv, bad_key: str) -> None:
    base = portal_env.base_url
    good_jwt = _sign_cf_jwt(portal_env.priv_key, email="bob@example.com")
    status, _, _ = _http_request(
        base,
        "/api/register",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": good_jwt},
        json_body={"worker_name": "bob-box", "ssh_public_key": bad_key},
    )
    assert status == 400
    assert not portal_env.authz_path.exists()


@pytest.mark.parametrize("bad_name", ["../evil", "UPPER", "a", "bad name", "-leading", "a" * 33, "ok\nevil"])
def test_worker_name_negative_controls(portal_env: PortalEnv, bad_name: str) -> None:
    base = portal_env.base_url
    good_jwt = _sign_cf_jwt(portal_env.priv_key, email="bob@example.com")
    status, _, _ = _http_request(
        base,
        "/api/register",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": good_jwt},
        json_body={"worker_name": bad_name, "ssh_public_key": _make_ed25519_pubkey(3)},
    )
    assert status == 400
    assert not portal_env.authz_path.exists()


def test_e2e_registration_idempotent_and_never_logs_token(
    portal_env: PortalEnv,
    caplog: pytest.LogCaptureFixture,
) -> None:
    base = portal_env.base_url
    good_jwt = _sign_cf_jwt(portal_env.priv_key, email="bob@example.com")
    pub_key = _make_ed25519_pubkey(9, "bob@workstation")
    expected_b64 = pub_key.split()[1]

    with caplog.at_level(logging.DEBUG, logger="farm_portal"):
        status, headers, body = _http_request(
            base,
            "/api/register",
            method="POST",
            headers={"Cf-Access-Jwt-Assertion": good_jwt},
            json_body={"worker_name": "bob-box", "ssh_public_key": pub_key},
        )
        assert status == 200
        assert "no-store" in headers.get("cache-control", "")
        data = json.loads(body.decode("utf-8"))
        assert data["worker_name"] == "bob-box"
        assert data["owner"] == "bob@example.com"
        assert data["token"] == "tok_secret_one_time_987654321"
        assert data["authorized_keys_status"] == "added"
        assert data["ssh_host_fingerprint"] == SSH_FP
        assert data["farmd_server_key"] == SERVER_KEY
        # Secret token must never be embedded in copy-paste installer commands
        assert data["token"] not in data["install_commands"]["linux"]

        lines = portal_env.authz_path.read_text(encoding="utf-8").splitlines()
        assert lines == [f"restrict,port-forwarding ssh-ed25519 {expected_b64} farmd-tunnel@bob-box"]

        # Second registration with the same key must be idempotent
        status2, _, body2 = _http_request(
            base,
            "/api/register",
            method="POST",
            headers={"Cf-Access-Jwt-Assertion": good_jwt},
            json_body={"worker_name": "bob-box", "ssh_public_key": pub_key},
        )
        assert status2 == 200
        assert json.loads(body2.decode("utf-8"))["authorized_keys_status"] == "already_present"
        assert len(portal_env.authz_path.read_text(encoding="utf-8").splitlines()) == 1

    # Secret token must NEVER appear in any server log message
    for record in caplog.records:
        assert "tok_secret_one_time_987654321" not in record.getMessage()


def test_download_endpoints_and_sha256_headers(portal_env: PortalEnv) -> None:
    base = portal_env.base_url
    good_jwt = _sign_cf_jwt(portal_env.priv_key, email="alice@example.com")
    for path in ("/downloads/install.sh", "/downloads/farmd"):
        status, headers, body = _http_request(base, path, headers={"Cf-Access-Jwt-Assertion": good_jwt})
        assert status == 200, path
        assert headers["x-content-sha256"] == hashlib.sha256(body).hexdigest()


def test_download_versions_come_from_the_release_list_beside_the_binaries(portal_env: PortalEnv) -> None:
    auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(portal_env.priv_key, email="alice@example.com")}
    linux = portal_env.fake_download
    windows = linux.parent / "farmd.exe"
    windows.write_bytes(b"MZ fake windows client")
    portal_env.httpd.config = dataclasses.replace(portal_env.httpd.config, farmd_windows_download_path=windows)

    def release_list(windows_version: str, linux_version: str) -> None:
        entries = {
            "windows-x86_64": (windows, windows_version),
            "linux-x86_64": (linux, linux_version),
        }
        (linux.parent / "releases.json").write_text(
            json.dumps(
                {
                    platform: {
                        "file": path.name,
                        "version": version,
                        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                    }
                    for platform, (path, version) in entries.items()
                }
            )
        )

    def seen() -> tuple[list[str], str, str, str]:
        page = _http_request(portal_env.base_url, "/", headers=auth)[2].decode()
        assert "__" not in re.sub(r"<script>.*?</script>", "", page, flags=re.S)
        names = [
            _http_request(portal_env.base_url, path, headers=auth)[1]["content-disposition"].split('"')[1]
            for path in ("/downloads/farmd.exe", "/downloads/farmd")
        ]
        return re.findall(r'class="version-badge">([^<]*)<', page), names[0], names[1], page

    release_list("0.65.0", "0.65.0")
    badges, exe, elf, page = seen()
    assert (badges, exe, elf) == (["Latest: v0.65.0"], "farmd-0.65.0.exe", "farmd-0.65.0-linux-x86_64")
    assert "Download farmd v0.65.0" in page
    # The commands on the page name the files the browser saves.
    assert 'const FILE = "farmd-0.65.0-linux-x86_64";' in page

    release_list("0.65.1", "0.65.0")
    assert seen()[:3] == (
        ["Windows: v0.65.1", "Linux: v0.65.0"],
        "farmd-0.65.1.exe",
        "farmd-0.65.0-linux-x86_64",
    )
    # A binary replaced without its list entry has no known version.
    windows.write_bytes(b"MZ a newer build")
    assert seen()[:3] == (["Linux: v0.65.0"], "farmd.exe", "farmd-0.65.0-linux-x86_64")
    # A version that is not one never reaches the page or a header.
    release_list('1"<script>', "0.65.0")
    assert seen()[:2] == (["Linux: v0.65.0"], "farmd.exe")
    for broken in ("not json", "[]", '{"linux-x86_64": 3}'):
        (linux.parent / "releases.json").write_text(broken)
        assert seen()[:3] == ([], "farmd.exe", "farmd"), broken
    (linux.parent / "releases.json").unlink()
    badges, exe, elf, page = seen()
    assert (badges, exe, elf) == ([], "farmd.exe", "farmd")
    assert 'const FILE = "farmd";' in page


def _installer_env(tmp_path: Path, podman: bool) -> dict[str, str]:
    """An environment in which the install script does or doesn't find Podman, whatever this host has."""
    startup = tmp_path / f"podman-{podman}.bash"
    startup.write_text(
        "podman() { :; }\n" if podman
        else 'command() { [[ "$*" == *podman* ]] && return 1; builtin command "$@"; }\n',
        encoding="utf-8",
    )
    return {**os.environ, "BASH_ENV": str(startup)}


def test_linux_installer_says_so_when_podman_is_missing(tmp_path: Path) -> None:
    proc = subprocess.run(
        ["bash", str(PORTAL_DIR / "install-worker.sh"), "--worker-name", "bob-box", "--server-key", SERVER_KEY,
         "--farmd-bin", str(_make_fake_farmd(tmp_path, ping_role="worker")), "--config-dir", str(tmp_path / "cfg"),
         "--state-dir", str(tmp_path / "state"), "--units-dir", str(tmp_path / "units"),
         "--autostart=no", "--skip-systemd", "--skip-smoke"],
        input="tok\n", text=True, capture_output=True, check=False, env=_installer_env(tmp_path, podman=False),
    )
    assert proc.returncode == 1
    assert "can't run farm jobs yet, because Podman is missing" in proc.stderr
    assert "profiles" not in json.loads((tmp_path / "cfg" / "worker.json").read_text(encoding="utf-8"))


def test_linux_installer_piped_default_yes_mode600_and_smoke(tmp_path: Path) -> None:
    fake_farmd = _make_fake_farmd(tmp_path, ping_role="worker")
    farmd_sha = hashlib.sha256(fake_farmd.read_bytes()).hexdigest()
    cfg_dir = tmp_path / "cfg"
    state_dir = tmp_path / "state"
    units_dir = tmp_path / "units"
    token_file = cfg_dir / "worker-bob-box.token"
    secret_token = "super_secret_worker_tok_xyz_999"

    proc = subprocess.run(
        [
            "bash",
            str(PORTAL_DIR / "install-worker.sh"),
            "--worker-name",
            "bob-box",
            "--server-key",
            SERVER_KEY,
            "--farmd-bin",
            str(fake_farmd),
            "--farmd-sha256",
            farmd_sha,
            "--config-dir",
            str(cfg_dir),
            "--state-dir",
            str(state_dir),
            "--units-dir",
            str(units_dir),
            "--token-file",
            str(token_file),
            "--smoke-socket",
            str(tmp_path / "fake.sock"),
            "--skip-systemd",
            "--release-key",
            "ab" * 32,
        ],
        input=f"{secret_token}\n\n",  # token + empty Enter -> default Yes for [Y/n]
        env=_installer_env(tmp_path, podman=True),
        text=True,
        capture_output=True,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    assert "Autostart on login: enabled" in proc.stdout
    assert "Smoke test:         PASS" in proc.stdout
    # Without the release key a worker never updates itself.
    config_file = cfg_dir / "worker.json"
    assert json.loads(config_file.read_text(encoding="utf-8"))["release_keys"] == ["ab" * 32]
    assert stat.S_IMODE(config_file.stat().st_mode) == 0o600
    # Token must never be echoed to stdout or stderr
    assert secret_token not in proc.stdout
    assert secret_token not in proc.stderr
    # Token file must be mode 0600 with the exact token
    assert stat.S_IMODE(token_file.stat().st_mode) == 0o600
    assert token_file.read_text(encoding="utf-8").strip() == secret_token
    # Polite idle systemd units written
    worker_unit = (units_dir / "farmd-worker.service").read_text(encoding="utf-8")
    assert "Nice=19" in worker_unit and "CPUWeight=idle" in worker_unit
    assert "PrivateNetwork=yes" not in worker_unit
    assert "RestrictAddressFamilies=AF_UNIX AF_NETLINK" in worker_unit.splitlines()
    assert "ExecStartPre=/usr/bin/env podman info" in worker_unit


def test_linux_installer_autostart_no_and_negative_controls(tmp_path: Path) -> None:
    fake_farmd = _make_fake_farmd(tmp_path, ping_role="worker")
    cfg_dir = tmp_path / "cfg"
    units_dir = tmp_path / "units"

    # User answers 'n' to [Y/n] -> autostart disabled, no units written
    proc = subprocess.run(
        [
            "bash",
            str(PORTAL_DIR / "install-worker.sh"),
            "--worker-name",
            "bob-box",
            "--server-key",
            SERVER_KEY,
            "--farmd-bin",
            str(fake_farmd),
            "--config-dir",
            str(cfg_dir),
            "--state-dir",
            str(tmp_path / "state"),
            "--units-dir",
            str(units_dir),
            "--smoke-socket",
            str(tmp_path / "fake.sock"),
            "--skip-systemd",
        ],
        input="tok_autostart_no\nn\n",
        env=_installer_env(tmp_path, podman=True),
        text=True,
        capture_output=True,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    assert "Autostart on login: disabled" in proc.stdout
    assert not units_dir.exists()

    # Negative control: SHA-256 mismatch fails before running farmd
    bad_sha = subprocess.run(
        [
            "bash",
            str(PORTAL_DIR / "install-worker.sh"),
            "--worker-name",
            "bob-box",
            "--server-key",
            SERVER_KEY,
            "--farmd-bin",
            str(fake_farmd),
            "--farmd-sha256",
            "0" * 64,
            "--autostart=no",
            "--skip-systemd",
            "--skip-smoke",
        ],
        input="tok_any\n",
        text=True,
        capture_output=True,
        check=False,
    )
    assert bad_sha.returncode != 0
    assert "SHA-256 mismatch" in bad_sha.stderr

    # Negative control: non-worker role on farmd ping fails smoke test
    bad_dir = tmp_path / "badping"
    bad_dir.mkdir()
    bad_ping_farmd = _make_fake_farmd(bad_dir, ping_role="submitter")
    fail_smoke = subprocess.run(
        [
            "bash",
            str(PORTAL_DIR / "install-worker.sh"),
            "--worker-name",
            "bob-box",
            "--server-key",
            SERVER_KEY,
            "--farmd-bin",
            str(bad_ping_farmd),
            "--config-dir",
            str(tmp_path / "cfg2"),
            "--state-dir",
            str(tmp_path / "state2"),
            "--smoke-socket",
            str(tmp_path / "fake.sock"),
            "--autostart=no",
            "--skip-systemd",
        ],
        input="tok_bad_role\n",
        text=True,
        capture_output=True,
        check=False,
    )
    assert fail_smoke.returncode != 0
    assert "Smoke test:         FAIL" in fail_smoke.stdout


def test_windows_download_and_optional_dashboards(tmp_path: Path, portal_env: PortalEnv) -> None:
    # Unconfigured Windows download returns 404 and hides the card.
    tok_alice = _sign_cf_jwt(portal_env.priv_key, email="alice@example.com")
    st_missing, _, _ = _http_request(
        portal_env.base_url, "/downloads/farmd.exe", headers={"Cf-Access-Jwt-Assertion": tok_alice}
    )
    assert st_missing == 404
    st_home, _, home_bytes = _http_request(
        portal_env.base_url, "/", headers={"Cf-Access-Jwt-Assertion": tok_alice}
    )
    assert st_home == 200
    assert b"/downloads/farmd.exe" not in home_bytes

    # Configured Windows binary + optional Tier 2 dashboard allowlist.
    dash_allow = tmp_path / "dash-allowlist.txt"
    dash_allow.write_text("viewer@example.com\n", encoding="utf-8")
    dash_dir = tmp_path / "dashboards"
    (dash_dir / "validate").mkdir(parents=True)
    (dash_dir / "validate" / "index.html").write_text("<h1>validate ok</h1>", encoding="utf-8")
    fake_win = tmp_path / "farmd.exe"
    win_payload = b"MZfake-windows-farmd-client-payload"
    fake_win.write_bytes(win_payload)
    expected_win_sha = hashlib.sha256(win_payload).hexdigest()

    priv_key, jwks_path = _make_rsa_jwks(tmp_path, kid="kid-win")
    fixed_now = 1_500_000_000.0
    auth = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(portal_env.allowlist_path),
        dashboard_allowlist=portal_auth.Allowlist.from_file(dash_allow, allow_empty=True),
        cf_team_domain=TEAM_DOMAIN,
        cf_audience=AUDIENCE,
        jwks_file=jwks_path,
        wall_clock=lambda: fixed_now,
    )
    cfg = portal_server.PortalConfig(
        portal_url="https://farm.example.com",
        ssh_host="farm-server.example.com",
        ssh_user="farmd",
        ssh_host_fingerprint=SSH_FP,
        ssh_known_hosts_line=f"farm-server.example.com {_make_ed25519_pubkey(42, '')}",
        farmd_server_key=SERVER_KEY,
        farmd_bin=portal_env.fake_farmd,
        farmd_state_dir=portal_env.state_dir,
        authorized_keys_path=portal_env.authz_path,
        farmd_download_path=portal_env.fake_download,
        farmd_windows_download_path=fake_win,
        dashboards_dir=dash_dir,
    )
    httpd = portal_server.FarmPortalServer(("127.0.0.1", 0), cfg, auth)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    host_raw, port_raw = httpd.server_address[:2]
    base_url = f"http://{host_raw.decode('ascii') if isinstance(host_raw, bytes) else host_raw}:{int(port_raw)}"
    try:
        tok_worker = _sign_cf_jwt(priv_key, email="alice@example.com", kid="kid-win")
        tok_viewer = _sign_cf_jwt(priv_key, email="viewer@example.com", kid="kid-win")

        st, _, html_body = _http_request(base_url, "/", headers={"Cf-Access-Jwt-Assertion": tok_worker})
        assert st == 200
        html_text = html_body.decode("utf-8")
        assert "/downloads/farmd.exe" not in html_text  # it has no worker, so the page doesn't offer it
        assert "/downloads/farmd" in html_text
        assert hashlib.sha256(portal_env.fake_download.read_bytes()).hexdigest() in html_text
        assert "/validate/" in html_text
        # The farm has only workers. A volunteer's computer was once registered as a viewer without
        # its owner noticing, so the page must not offer or mention any other kind.
        radios = re.findall(r'<input type="radio" name="(\w+)" value="(\w+)"([^>]*)>', html_text)
        assert [(n, v) for n, v, _ in radios] == [("system", "windows"), ("system", "linux")]
        assert all("checked" not in rest and "required" in rest for _, _, rest in radios)
        assert "client" not in html_text and "only show" not in html_text.lower()
        assert 'role: "worker" }' in html_text
        assert "After this setup, the computer runs farm jobs." in html_text
        assert html_text.index("This computer will store our neural network.") < html_text.index('id="register-form"')
        assert "You must not pass it on to anyone else." in html_text
        # Workers are generic: the commands install Podman and write limits, never a job profile.
        assert "apt-get install -y podman" in html_text
        # The owner reads what the computer will take, and that an update cannot widen it.
        assert "takes every kind of farm job that fits its limits" in html_text
        assert "An update never raises your limits." in html_text
        assert '"profiles"' not in html_text
        # Header shows just the signed-in email (no "Signed in as" prefix) and
        # wraps body in Cloudflare email_off; SSH endpoint is plain text, never an <a>.
        assert "Signed in as" not in html_text
        assert "<!--email_off-->" in html_text
        assert '<code id="coord-ssh-endpoint">farmd<span>&#64;</span>farm-server.example.com</code>' in html_text
        assert "Ed25519 public key that <code>farmd</code> verifies" in html_text

        st, hdrs, dl_bytes = _http_request(
            base_url, "/downloads/farmd.exe", headers={"Cf-Access-Jwt-Assertion": tok_worker}
        )
        assert st == 200
        assert dl_bytes == win_payload
        assert hdrs.get("x-content-sha256") == expected_win_sha
        assert 'filename="farmd.exe"' in hdrs.get("content-disposition", "")

        # Tier 2 viewer can read /validate/ but is denied / and /downloads/farmd.exe.
        st_v, _, body_v = _http_request(
            base_url, "/validate/", headers={"Cf-Access-Jwt-Assertion": tok_viewer}
        )
        assert st_v == 200
        assert b"validate ok" in body_v
        st_deny_home, _, _ = _http_request(
            base_url, "/", headers={"Cf-Access-Jwt-Assertion": tok_viewer}
        )
        assert st_deny_home == 403
        st_deny_dl, _, _ = _http_request(
            base_url, "/downloads/farmd.exe", headers={"Cf-Access-Jwt-Assertion": tok_viewer}
        )
        assert st_deny_dl == 403
    finally:
        httpd.shutdown()
        httpd.server_close()


def test_crit1_connection_code_auth_and_owner_binding(portal_env: PortalEnv) -> None:
    base = portal_env.base_url
    bob_jwt = _sign_cf_jwt(portal_env.priv_key, email="bob@example.com")
    alice_jwt = _sign_cf_jwt(portal_env.priv_key, email="alice@example.com")

    # 1. Unauthenticated POST /api/connection-code must return 403 (never 500 or 200).
    st_unauth, _, _ = _http_request(
        base,
        "/api/connection-code",
        method="POST",
        json_body={"worker_name": "bob-desktop"},
    )
    assert st_unauth == 403

    # 2. Authenticated bob@example.com can mint a connection code for bob-desktop.
    st_bob, _, body_bob = _http_request(
        base,
        "/api/connection-code",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": bob_jwt},
        json_body={"worker_name": "bob-desktop", "role": "client"},
    )
    assert st_bob == 200
    assert json.loads(body_bob.decode("utf-8"))["connection_code"].startswith("farmd1_")

    # A name registered earlier for another role can't become a worker; the page says so plainly.
    st_taken, _, body_taken = _http_request(
        base,
        "/api/connection-code",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": bob_jwt},
        json_body={"worker_name": "taken-name", "role": "worker"},
    )
    assert (st_taken, json.loads(body_taken)["error"]) == (
        409, "The name taken-name is already taken. Please choose a different name.")

    # 3. Another allowlisted user (alice@example.com) MUST be rejected with 403
    # on both /api/connection-code and /api/register for bob-desktop.
    st_hijack_code, _, _ = _http_request(
        base,
        "/api/connection-code",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": alice_jwt},
        json_body={"worker_name": "bob-desktop", "role": "client"},
    )
    assert st_hijack_code == 403

    st_hijack_reg, _, _ = _http_request(
        base,
        "/api/register",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": alice_jwt},
        json_body={"worker_name": "bob-desktop", "ssh_public_key": _make_ed25519_pubkey(12, "alice@evil")},
    )
    assert st_hijack_reg == 403
    assert not portal_env.authz_path.exists()

    # 4. Original owner bob@example.com can still re-issue / register bob-desktop.
    st_bob2, _, _ = _http_request(
        base,
        "/api/register",
        method="POST",
        headers={"Cf-Access-Jwt-Assertion": bob_jwt},
        json_body={"worker_name": "bob-desktop", "ssh_public_key": _make_ed25519_pubkey(13, "bob@ok")},
    )
    assert st_bob2 == 200


def test_high2_connection_code_embeds_pinned_release_keys(portal_env: PortalEnv) -> None:
    rel_key = "b" * 64
    cfg = portal_server.PortalConfig(
        portal_url="https://farm.example.com",
        ssh_host="farm.example.com",
        ssh_user="farmd",
        ssh_host_fingerprint=SSH_FP,
        ssh_known_hosts_line=f"farm.example.com {_make_ed25519_pubkey(42, '')}",
        farmd_server_key=SERVER_KEY,
        farmd_bin=portal_env.fake_farmd,
        farmd_state_dir=portal_env.state_dir,
        authorized_keys_path=portal_env.authz_path,
        farmd_download_path=portal_env.fake_download,
        release_keys=(rel_key,),
    )
    auth = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(portal_env.allowlist_path),
        dev_user="bob@example.com",
    )
    httpd = portal_server.FarmPortalServer(("127.0.0.1", 0), cfg, auth)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    host_raw, port_raw = httpd.server_address[:2]
    base = f"http://{host_raw.decode('ascii') if isinstance(host_raw, bytes) else host_raw}:{int(port_raw)}"
    try:
        st, _, body = _http_request(
            base,
            "/api/connection-code",
            method="POST",
            json_body={"worker_name": "rel-test", "role": "client"},
        )
    finally:
        httpd.shutdown()
        httpd.server_close()
    assert st == 200
    doc = json.loads(body.decode("utf-8"))
    assert doc["farmd_release_keys"] == [rel_key]
    code = doc["connection_code"]
    assert code.startswith("farmd1_")
    b64 = code[len("farmd1_"):]
    padded = b64 + "=" * (-len(b64) % 4)
    decoded = json.loads(base64.urlsafe_b64decode(padded))
    assert decoded["release_keys"] == [rel_key]


def test_high5_install_worker_sh_rejects_injection_chars(tmp_path: Path) -> None:
    script = Path(__file__).resolve().parent / "install-worker.sh"
    bad_cases = [
        ["--ssh-host", "farm.example.com\nExecStartPost=/bin/id"],
        ["--ssh-host", "farm.example.com;id"],
        ["--ssh-user", "farmd\nExecStartPost=/bin/id"],
        ["--config-dir", f"{tmp_path}/cfg\nExecStartPost=/bin/id"],
        ["--state-dir", f"{tmp_path}/state$(id)"],
    ]
    for extra in bad_cases:
        proc = subprocess.run(
            ["bash", str(script), "--dry-run", "--worker-name", "safe-worker", *extra],
            capture_output=True,
            text=True,
            timeout=10,
        )
        assert proc.returncode == 2, f"expected rc=2 for {extra}, got {proc.returncode}: {proc.stderr}"


def _get_json(env: PortalEnv, path: str) -> tuple[int, dict[str, object]]:
    auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(env.priv_key, email="alice@example.com")}
    status, _, body = _http_request(env.base_url, path, headers=auth)
    reply: object = json.loads(body)
    assert isinstance(reply, dict)
    return status, cast("dict[str, object]", reply)


def _fleet_calls(env: PortalEnv) -> list[str]:
    log = Path(f"{env.fake_farmd}.calls")
    return log.read_text(encoding="utf-8").splitlines() if log.exists() else []


@pytest.mark.parametrize("path", ["/farm", "/api/fleet/machines", "/api/fleet/workers", "/api/fleet/load", "/api/fleet/jobs"])
def test_fleet_pages_need_a_signed_in_user(portal_env: PortalEnv, path: str) -> None:
    status, _, body = _http_request(portal_env.base_url, path)
    assert status in (401, 403)
    assert b"w00" not in body
    assert _fleet_calls(portal_env) == [], "farmd ran for a stranger"


def test_fleet_workers_are_paged(portal_env: PortalEnv) -> None:
    def ids(reply: dict[str, object]) -> list[str]:
        rows = reply["workers"]
        assert isinstance(rows, list)
        return [str(cast("dict[str, object]", row)["id"]) for row in cast("list[object]", rows)]

    status, first = _get_json(portal_env, "/api/fleet/workers")
    assert status == 200
    assert ids(first) == [f"w{i:02}" for i in range(25)]
    assert (first["page"], first["pages"], first["total"]) == (1, 2, 30)
    assert first["load"] == {"workers_online": 28}
    _, second = _get_json(portal_env, "/api/fleet/workers?page=2&page_size=25")
    assert ids(second) == [f"w{i:02}" for i in range(25, 30)]
    _, past = _get_json(portal_env, "/api/fleet/workers?page=99&page_size=7")
    assert (past["page"], ids(past)) == (5, ["w28", "w29"])
    # Three pages, one read of the farm's records.
    assert len(_fleet_calls(portal_env)) == 1
    for bad in ("page=0", "page=x", "page=-1", "page_size=101", "page_size=0"):
        status, _ = _get_json(portal_env, f"/api/fleet/workers?{bad}")
        assert status == 400, bad


def test_fleet_history_and_category_reach_farmd_only_when_valid(portal_env: PortalEnv) -> None:
    _, machines = _get_json(portal_env, "/api/fleet/machines")
    assert machines == {"view": "machines", "args": []}
    _, load = _get_json(portal_env, "/api/fleet/load?window=7d")
    assert load == {"view": "load", "args": ["--window", "7d"]}
    _, jobs = _get_json(portal_env, "/api/fleet/jobs?window=24h&category=self-play")
    assert jobs["args"] == ["--window", "24h", "--category", "self-play"]
    _, everything = _get_json(portal_env, "/api/fleet/jobs?category=")
    assert everything["args"] == ["--window", "24h"]
    calls = len(_fleet_calls(portal_env))
    for bad in ("load?window=1y", "jobs?category=a%20b", "jobs?category=" + "x" * 65, "jobs?window=24h%0a"):
        status, _ = _get_json(portal_env, f"/api/fleet/{bad}")
        assert status == 400, bad
    assert len(_fleet_calls(portal_env)) == calls, "a refused request still ran farmd"
    assert _get_json(portal_env, "/api/fleet/secrets")[0] == 404
    status, failed = _get_json(portal_env, "/api/fleet/jobs?category=broken")
    assert status == 502
    assert "secret" not in str(failed)


def test_fleet_page_loads_nothing_from_elsewhere(portal_env: PortalEnv) -> None:
    auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(portal_env.priv_key, email="alice@example.com")}
    status, headers, body = _http_request(portal_env.base_url, "/farm", headers=auth)
    assert status == 200
    assert {"no-store", "no-cache"} <= set(headers["cache-control"].split(", "))
    page = body.decode("utf-8")
    assert "alice@example.com" in page
    assert "__USER_EMAIL__" not in page
    assert "innerHTML" not in page, "farm data must reach the page as text"
    for outside in ("src=", "@import", "url(", "https://"):
        assert outside not in page, outside
    assert 'id="worker-drawer"' in page
    assert 'role="dialog"' in page
    assert 'class: "worker-trigger"' in page
    assert 'ev.key === "Escape"' in page
    _, _, home = _http_request(portal_env.base_url, "/", headers=auth)
    assert b'href="/farm"' in home


def test_fleet_page_has_tabs_and_inline_warnings() -> None:
    page = (PORTAL_DIR / "fleet.html").read_text(encoding="utf-8")
    for tab in ("machines", "utilization", "history", "jobs"):
        assert f'role="tab" id="tab-{tab}"' in page
        assert f'id="panel-{tab}" role="tabpanel"' in page
    assert 'class: "warn-trigger"' in page
    assert "Show warnings for ${w.id}" in page
    assert 'id="attention"' not in page, "warnings belong beside each machine, not in a list of their own"
    assert 'closest("button, a, canvas")' not in page, "a tap on the CPU chart opens the machine"


def test_fleet_workers_forwards_hardware_details_and_approval_lists(tmp_path: Path) -> None:
    """`/api/fleet/workers` forwards enriched hardware, host-peer, and approval fields."""
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("alice@example.com\n", encoding="utf-8")
    state_dir = tmp_path / "state"
    state_dir.mkdir()
    fake = tmp_path / "fake-farmd-rich"
    fake.write_text(
        """#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
if len(args) >= 2 and args[0] == "fleet" and args[1] == "now":
    print(json.dumps({
        "now_ms": 1_800_000_000_000,
        "load": {"workers_online": 2, "workers_working": 1, "workers_idle": 1},
        "waiting_for_approval": ["new-box"],
        "registers_again": [],
        "workers": [{
            "id": "fedora-gpu",
            "online": True,
            "working": True,
            "paused": False,
            "machine_id": "a1b2c3d4e5f6",
            "peers_on_machine": ["fedora-bg"],
            "gpu_model": "NVIDIA GeForce RTX 5090",
            "utilization": {"machine": "a1b2c3d4e5f6" + "0" * 52, "at_ms": 1_799_999_995_000,
                            "foreground": 25, "background": 50,
                            "host": {"threads": 32, "run_queue": 4, "processes": 800,
                                     "memory_total_bytes": 64 << 30, "memory_free_bytes": 24 << 30,
                                     "disk_total_bytes": 1000 << 30, "disk_free_bytes": 400 << 30,
                                     "cpu_model": "AMD Ryzen 9 7950X",
                                     "pressure": {"cpu": 2, "memory": 0, "io": 5}}},
            "active_jobs": [{"id": "job-1", "label": "train-step", "category": "training",
                             "profile": "podman-oci", "class": "batch",
                             "cpu_millicores": 8000, "memory_bytes": 16 << 30,
                             "gpu": True, "started_ms": 1_799_999_900_000}],
            "oci_capabilities": {"runtime": "podman-oci", "classes": ["ci", "batch"],
                                 "placements": ["foreground"], "networks": ["none"],
                                 "limits": "cgroup", "allow_gpu": True},
        }],
    }))
    sys.exit(0)
sys.exit(1)
""",
        encoding="utf-8",
    )
    fake.chmod(0o755)
    reader = portal_fleet.FleetReader(fake, state_dir)
    reply = reader.answer("workers", {"page": ["1"], "page_size": ["25"]})
    assert reply is not None
    assert reply["waiting_for_approval"] == ["new-box"]
    assert reply["registers_again"] == []
    workers = cast("list[dict[str, object]]", reply["workers"])
    assert len(workers) == 1
    w = workers[0]
    assert w["gpu_model"] == "NVIDIA GeForce RTX 5090"
    assert w["machine_id"] == "a1b2c3d4e5f6"
    assert w["peers_on_machine"] == ["fedora-bg"]
    assert isinstance(w["active_jobs"], list) and len(w["active_jobs"]) == 1
    assert isinstance(w["oci_capabilities"], dict)


@contextlib.contextmanager
def _start_nda_portal(
    tmp_path: Path,
    *,
    nda_text: str = "Thanks for helping with compute farm research! Keep all weights and code confidential.",
    exempt_emails: tuple[str, ...] = ("bob@example.com",),
    webhook_url: str = "",
    webhook_token: str = "",
) -> Iterator[tuple[PortalEnv, Path]]:
    allowlist_path = tmp_path / "allowlist.txt"
    allowlist_path.write_text("alice@example.com\nbob@example.com\n", encoding="utf-8")
    priv_key, jwks_path = _make_rsa_jwks(tmp_path)
    fake_farmd = _make_fake_farmd(tmp_path)
    state_dir = tmp_path / "farmd-state"
    state_dir.mkdir()
    authz_path = tmp_path / "authorized_keys"
    fake_download = tmp_path / "farmd-dist"
    fake_download.write_bytes(b"\x7fELFfake-static-farmd-binary-payload")
    nda_file = tmp_path / "nda.txt"
    nda_file.write_text(nda_text, encoding="utf-8")

    fixed_now = 1_500_000_000.0
    authenticator = portal_auth.PortalAuthenticator(
        allowlist=portal_auth.Allowlist.from_file(allowlist_path),
        cf_team_domain=TEAM_DOMAIN,
        cf_audience=AUDIENCE,
        jwks_file=jwks_path,
        wall_clock=lambda: fixed_now,
    )
    config = portal_server.PortalConfig(
        portal_url="https://farm.example.com",
        ssh_host="farm-server.example.com",
        ssh_user="farmd",
        ssh_host_fingerprint=SSH_FP,
        ssh_known_hosts_line=f"farm-server.example.com {_make_ed25519_pubkey(42, '')}",
        farmd_server_key=SERVER_KEY,
        farmd_bin=fake_farmd,
        farmd_state_dir=state_dir,
        authorized_keys_path=authz_path,
        farmd_download_path=fake_download,
        nda_text_path=nda_file,
        nda_title="Compute Farm Contributor Confidentiality Agreement",
        nda_exempt_emails=exempt_emails,
        nda_email_webhook_url=webhook_url,
        nda_email_webhook_token=webhook_token,
    )
    httpd = portal_server.FarmPortalServer(("127.0.0.1", 0), config, authenticator)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    host_raw, port_raw = httpd.server_address[:2]
    host = host_raw.decode("ascii") if isinstance(host_raw, bytes) else str(host_raw)
    port = int(port_raw)
    env = PortalEnv(
        httpd=httpd,
        base_url=f"http://{host}:{port}",
        priv_key=priv_key,
        authz_path=authz_path,
        fake_download=fake_download,
        allowlist_path=allowlist_path,
        fake_farmd=fake_farmd,
        state_dir=state_dir,
    )
    try:
        yield env, nda_file
    finally:
        httpd.shutdown()
        httpd.server_close()


def test_nda_gate_blocks_registration_until_signed_and_emails_copy(tmp_path: Path) -> None:
    from http.server import BaseHTTPRequestHandler, HTTPServer

    received: list[tuple[str, str, dict[str, object]]] = []

    class _WebhookHandler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            return

        def do_POST(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8"))
            assert isinstance(body, dict)
            received.append(
                (
                    self.headers.get("Authorization", ""),
                    self.headers.get("User-Agent", ""),
                    cast("dict[str, object]", body),
                )
            )
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"ok":true}')

    hook = HTTPServer(("127.0.0.1", 0), _WebhookHandler)
    hook_thread = threading.Thread(target=hook.serve_forever, daemon=True)
    hook_thread.start()
    hook_port = int(hook.server_address[1])
    nda_text = "Thanks for helping with compute farm research! Keep all weights and code confidential."
    expected_hash = hashlib.sha256(nda_text.encode("utf-8")).hexdigest()

    try:
        with _start_nda_portal(
            tmp_path,
            nda_text=nda_text,
            webhook_url=f"http://127.0.0.1:{hook_port}/send",
            webhook_token="hook-secret-token",
        ) as (env, nda_file):
            auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(env.priv_key, email="alice@example.com")}
            status, _, raw = _http_request(env.base_url, "/api/nda", headers=auth)
            assert status == 200
            nda_info = cast("dict[str, object]", json.loads(raw.decode("utf-8")))
            assert nda_info["enabled"] is True
            assert nda_info["required"] is True
            assert nda_info["nda_version_sha256"] == expected_hash

            # Registration endpoints must refuse until NDA is signed.
            st_cc, _, cc_body = _http_request(
                env.base_url,
                "/api/connection-code",
                method="POST",
                headers=auth,
                json_body={"worker_name": "alice-box", "role": "worker"},
            )
            assert st_cc == 403
            assert json.loads(cc_body.decode("utf-8"))["nda_required"] is True

            st_reg, _, _ = _http_request(
                env.base_url,
                "/api/register",
                method="POST",
                headers=auth,
                json_body={"worker_name": "alice-box", "ssh_public_key": _make_ed25519_pubkey()},
            )
            assert st_reg == 403

            # Invalid typed names fail with 400.
            for bad_name in ("", " ", "A", "Alice\nBob"):
                st_bad, _, _ = _http_request(
                    env.base_url,
                    "/api/nda/sign",
                    method="POST",
                    headers=auth,
                    json_body={"typed_name": bad_name},
                )
                assert st_bad == 400

            # Valid signature succeeds, persists 0600 JSON, and invokes email webhook.
            st_ok, _, sign_body = _http_request(
                env.base_url,
                "/api/nda/sign",
                method="POST",
                headers=auth,
                json_body={"typed_name": "  Alice Researcher  "},
            )
            assert st_ok == 200
            signed_resp = cast("dict[str, object]", json.loads(sign_body.decode("utf-8")))
            assert signed_resp["signed"] is True
            rec = cast("dict[str, object]", signed_resp["signed_record"])
            assert rec["email"] == "alice@example.com"
            assert rec["typed_name"] == "Alice Researcher"
            assert rec["nda_version_sha256"] == expected_hash
            assert rec["email_sent"] is True
            assert rec["email_delivery_status"] == "sent"
            assert isinstance(rec["signed_at_utc"], str) and rec["signed_at_utc"].endswith("Z")

            rec_files = list((env.httpd.config.effective_owners_dir() / "nda").glob("*.json"))
            assert len(rec_files) == 1
            assert stat.S_IMODE(rec_files[0].stat().st_mode) == 0o600

            assert len(received) == 1
            auth_hdr, ua_hdr, mail_payload = received[0]
            assert auth_hdr == "Bearer hook-secret-token"
            assert ua_hdr == "farmd-portal/1.0"
            assert mail_payload["to"] == "alice@example.com"
            assert "Alice Researcher" in str(mail_payload["body"])
            assert nda_text in str(mail_payload["body"])

            # Second visit skips prompt; idempotent re-sign does not re-send email.
            _, _, raw2 = _http_request(env.base_url, "/api/nda", headers=auth)
            nda_info2 = cast("dict[str, object]", json.loads(raw2.decode("utf-8")))
            assert nda_info2["required"] is False
            assert nda_info2["signed"] is True

            st_cc2, _, cc_body2 = _http_request(
                env.base_url,
                "/api/connection-code",
                method="POST",
                headers=auth,
                json_body={"worker_name": "alice-box", "role": "worker"},
            )
            assert st_cc2 == 200
            assert "connection_code" in json.loads(cc_body2.decode("utf-8"))

            st_idem, _, _ = _http_request(
                env.base_url,
                "/api/nda/sign",
                method="POST",
                headers=auth,
                json_body={"typed_name": "Alice Researcher"},
            )
            assert st_idem == 200
            assert len(received) == 1

            # Updating NDA text changes hash and re-prompts.
            nda_file.write_text(nda_text + "\nUpdated clause.", encoding="utf-8")
            _, _, raw3 = _http_request(env.base_url, "/api/nda", headers=auth)
            nda_info3 = cast("dict[str, object]", json.loads(raw3.decode("utf-8")))
            assert nda_info3["required"] is True
    finally:
        hook.shutdown()
        hook.server_close()


def test_nda_exempt_email_and_webhook_failure_graceful(tmp_path: Path) -> None:
    # Point webhook at an unreachable localhost port to verify graceful failure handling.
    with _start_nda_portal(
        tmp_path,
        exempt_emails=("bob@example.com",),
        webhook_url="http://127.0.0.1:1/unreachable",
    ) as (env, _):
        bob_auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(env.priv_key, email="Bob@Example.com")}
        st_bob, _, bob_nda = _http_request(env.base_url, "/api/nda", headers=bob_auth)
        assert st_bob == 200
        bob_info = cast("dict[str, object]", json.loads(bob_nda.decode("utf-8")))
        assert bob_info["required"] is False
        assert bob_info["exempt"] is True

        st_bob_cc, _, _ = _http_request(
            env.base_url,
            "/api/connection-code",
            method="POST",
            headers=bob_auth,
            json_body={"worker_name": "bob-box", "role": "worker"},
        )
        assert st_bob_cc == 200

        # Non-exempt user signs while webhook is down: signature still persists cleanly.
        alice_auth = {"Cf-Access-Jwt-Assertion": _sign_cf_jwt(env.priv_key, email="alice@example.com")}
        st_sign, _, sign_raw = _http_request(
            env.base_url,
            "/api/nda/sign",
            method="POST",
            headers=alice_auth,
            json_body={"typed_name": "Alice Offline"},
        )
        assert st_sign == 200
        rec = cast("dict[str, object]", json.loads(sign_raw.decode("utf-8"))["signed_record"])
        assert rec["email_sent"] is False
        assert str(rec["email_delivery_status"]).startswith("failed:")

        st_alice_cc, _, _ = _http_request(
            env.base_url,
            "/api/connection-code",
            method="POST",
            headers=alice_auth,
            json_body={"worker_name": "alice-box", "role": "worker"},
        )
        assert st_alice_cc == 200
