#!/usr/bin/env python3
"""Fail-closed Cloudflare Access authentication and allowlist enforcement.

Supported modes (mutually exclusive; server refuses to start if none is configured):
1. Cloudflare Access JWT verification (`cf_team_domain` + `cf_audience`, optional
   `jwks_file` for offline/hermetic tests): verifies RS256 signature on
   `Cf-Access-Jwt-Assertion` (or `CF_Authorization` cookie) against Cloudflare Access
   JWKS, checks `aud`, `iss`, `exp`, `nbf`, and extracts the `email` claim. If
   `Cf-Access-Authenticated-User-Email` is also sent, it must match the JWT email.
2. Shared-secret reverse-proxy mode (`proxy_secret_file`): only when Caddy/nginx
   terminates Cloudflare Access JWT verification and injects `X-Farm-Portal-Proxy-Secret`
   alongside `Cf-Access-Authenticated-User-Email` (verified with `hmac.compare_digest`).
3. Local dev/test mode (`dev_user`): explicit CLI opt-in for local tests only;
   cannot be combined with production auth flags.
"""
from __future__ import annotations

import hmac
import http.cookies
import importlib
import json
import threading
import time
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Mapping, Optional, Protocol, cast


class _RsaAlgorithm(Protocol):
    """The part of PyJWT's ``RSAAlgorithm`` this module uses."""

    @staticmethod
    def from_jwk(jwk: str) -> object: ...


class _JwtAlgorithms(Protocol):
    """The part of ``jwt.algorithms`` this module uses."""

    RSAAlgorithm: _RsaAlgorithm


class _JwtModule(Protocol):
    """The part of PyJWT this module uses.

    Keys stay opaque (``object``) between :meth:`_RsaAlgorithm.from_jwk` and
    ``decode``: PyJWT produces them and consumes them, and nothing here inspects one.
    """

    def get_unverified_header(self, token: str) -> dict[str, object]: ...

    def decode(
        self,
        token: str,
        *,
        key: object,
        algorithms: list[str],
        audience: str,
        issuer: str,
        options: Mapping[str, object],
    ) -> dict[str, object]: ...


@dataclass(frozen=True)
class _PyJwt:
    module: _JwtModule
    algorithms: _JwtAlgorithms


def _load_pyjwt() -> Optional[_PyJwt]:
    """Load the optional PyJWT dependency, or return ``None`` when it is absent.

    Only JWT mode needs PyJWT, and an environment that type-checks or runs the portal in
    another mode may not have it installed at all, so the import happens by name and the
    result is pinned to the small protocols above rather than to whatever a given
    environment happens to provide. Both modules load together: a half-importable
    installation counts as absent, exactly as a missing one does. PyJWT installed
    without cryptography is that case in disguise — both modules import cleanly, but
    ``jwt.algorithms`` defines no ``RSAAlgorithm`` — so the check below leaves JWT mode
    refusing to start rather than dying on its first JWKS refresh.
    """
    try:
        module = importlib.import_module("jwt")
        algorithms = importlib.import_module("jwt.algorithms")
    except ImportError:
        return None
    if not hasattr(algorithms, "RSAAlgorithm"):
        return None
    return _PyJwt(
        module=cast(_JwtModule, module),
        algorithms=cast(_JwtAlgorithms, algorithms),
    )


_PYJWT = _load_pyjwt()


class AuthError(Exception):
    """Raised when a request fails authentication or authorization."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status
        self.message = message


class AuthConfigError(ValueError):
    """Raised when the portal authentication configuration is incomplete or unsafe."""


@dataclass(frozen=True)
class Allowlist:
    """Approved users loaded from a newline-delimited allowlist file.

    Entries are case-insensitive full email addresses (`user@example.com`).
    Bare usernames are rejected unless explicit `allowed_domains` are supplied
    (MED-8 fail-closed: never match `<user>@*` across arbitrary domains).
    Empty allowlists fail closed (deny everyone).
    """

    emails: frozenset[str]
    usernames: frozenset[str] = frozenset()
    allowed_domains: frozenset[str] = frozenset()

    @classmethod
    def from_file(
        cls,
        path: Path,
        *,
        allow_empty: bool = False,
        allowed_domains: Optional[frozenset[str]] = None,
    ) -> "Allowlist":
        if not path.is_file():
            raise AuthConfigError(f"allowlist file does not exist: {path}")
        domains = frozenset(d.strip().lower() for d in (allowed_domains or frozenset()) if d.strip())
        emails: set[str] = set()
        usernames: set[str] = set()
        for raw_line in path.read_text(encoding="utf-8").splitlines():
            line = raw_line.split("#", 1)[0].strip().lower()
            if not line:
                continue
            if "@" in line:
                local, domain = line.split("@", 1)
                if not local or not domain or "@" in domain:
                    raise AuthConfigError(f"malformed email in allowlist {path}: {line!r}")
                emails.add(line)
            else:
                if not domains:
                    raise AuthConfigError(
                        f"bare username {line!r} in allowlist {path} refused without explicit allowed_domains; use full local@domain"
                    )
                usernames.add(line)
        if not allow_empty and not emails and not usernames:
            raise AuthConfigError(f"allowlist file is empty (fail-closed): {path}")
        return cls(
            emails=frozenset(emails),
            usernames=frozenset(usernames),
            allowed_domains=domains,
        )

    def union(self, other: "Allowlist") -> "Allowlist":
        return Allowlist(
            emails=self.emails | other.emails,
            usernames=self.usernames | other.usernames,
            allowed_domains=self.allowed_domains | other.allowed_domains,
        )

    def is_allowed(self, email: str) -> bool:
        normalized = email.strip().lower()
        if not normalized or "@" not in normalized:
            return False
        if normalized in self.emails:
            return True
        if not self.usernames or not self.allowed_domains:
            return False
        local_part, domain = normalized.split("@", 1)
        return local_part in self.usernames and domain in self.allowed_domains


class _JwksCache:
    """Thread-safe cache for Cloudflare Access JWKS keys."""

    def __init__(
        self,
        certs_url: str,
        jwks_file: Optional[Path] = None,
        ttl_seconds: float = 300.0,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._certs_url = certs_url
        self._jwks_file = jwks_file
        self._ttl_seconds = ttl_seconds
        self._clock = clock
        self._lock = threading.Lock()
        self._keys: dict[str, object] = {}
        self._expires_at: float = 0.0

    def get_key(self, kid: str) -> Optional[object]:
        now = self._clock()
        with self._lock:
            if now < self._expires_at and kid in self._keys:
                return self._keys[kid]
        self._refresh()
        with self._lock:
            return self._keys.get(kid)

    def _refresh(self) -> None:
        pyjwt = _PYJWT
        if pyjwt is None:
            raise AuthError(500, "PyJWT/cryptography is required for Cloudflare Access JWT verification")
        if self._jwks_file is not None:
            raw = self._jwks_file.read_text(encoding="utf-8")
        else:
            req = urllib.request.Request(
                self._certs_url,
                headers={"User-Agent": "farmd-portal/1.0"},
            )
            with urllib.request.urlopen(req, timeout=10) as resp:  # nosec B310
                raw = resp.read().decode("utf-8")
        data: object = json.loads(raw)
        if not isinstance(data, dict):
            raise TypeError("JWKS document must be a JSON object")
        keys: object = data.get("keys", [])
        if not isinstance(keys, list):
            raise TypeError("JWKS keys must be a JSON array")
        parsed: dict[str, object] = {}
        for jwk_entry in keys:
            if not isinstance(jwk_entry, dict):
                raise TypeError("JWKS key entries must be JSON objects")
            kid: object = jwk_entry.get("kid")
            if not kid:
                continue
            parsed[str(kid)] = pyjwt.algorithms.RSAAlgorithm.from_jwk(json.dumps(jwk_entry))
        with self._lock:
            self._keys = parsed
            self._expires_at = self._clock() + self._ttl_seconds


class PortalAuthenticator:
    """Fail-closed authenticator for incoming HTTP requests."""

    def __init__(
        self,
        *,
        allowlist: Allowlist,
        dashboard_allowlist: Optional[Allowlist] = None,
        cf_team_domain: Optional[str] = None,
        cf_audience: Optional[str] = None,
        jwks_file: Optional[Path] = None,
        proxy_secret: Optional[str] = None,
        dev_user: Optional[str] = None,
        wall_clock: Callable[[], float] = time.time,  # clock-wall-ok: JWT exp/nbf claim verification
        mono_clock: Callable[[], float] = time.monotonic,
    ) -> None:
        modes = sum(
            [
                bool(cf_team_domain or cf_audience),
                bool(proxy_secret is not None),
                bool(dev_user is not None),
            ]
        )
        if modes == 0:
            raise AuthConfigError(
                "Refusing to start without an auth mode: pass --cf-team-domain + --cf-audience, "
                "--proxy-secret-file, or --dev-user (tests only)."
            )
        if modes > 1:
            raise AuthConfigError("Only one auth mode may be configured at a time.")

        self._allowlist = allowlist
        self._dashboard_allowlist = (
            allowlist.union(dashboard_allowlist) if dashboard_allowlist is not None else allowlist
        )
        self._wall_clock = wall_clock
        self._dev_user: Optional[str] = None
        self._proxy_secret: Optional[str] = None
        self._cf_issuer: Optional[str] = None
        self._cf_audience: Optional[str] = None
        self._jwks: Optional[_JwksCache] = None

        if cf_team_domain or cf_audience:
            if not cf_team_domain or not cf_audience:
                raise AuthConfigError("Both --cf-team-domain and --cf-audience are required for JWT mode.")
            if _PYJWT is None:
                raise AuthConfigError("PyJWT + cryptography must be installed for Cloudflare Access JWT mode.")
            domain = cf_team_domain.strip().removeprefix("https://").rstrip("/")
            if not domain.endswith(".cloudflareaccess.com"):
                raise AuthConfigError(
                    f"cf_team_domain must end with .cloudflareaccess.com (got {cf_team_domain!r})"
                )
            self._cf_issuer = f"https://{domain}"
            self._cf_audience = cf_audience.strip()
            self._jwks = _JwksCache(
                certs_url=f"{self._cf_issuer}/cdn-cgi/access/certs",
                jwks_file=jwks_file,
                clock=mono_clock,
            )
        elif proxy_secret is not None:
            secret = proxy_secret.strip()
            if len(secret) < 16:
                raise AuthConfigError("proxy_secret must be at least 16 characters.")
            self._proxy_secret = secret
        else:
            assert dev_user is not None
            user = dev_user.strip().lower()
            if "@" not in user:
                raise AuthConfigError(f"--dev-user must be an email address (got {dev_user!r})")
            self._dev_user = user

    @property
    def mode(self) -> str:
        if self._jwks is not None:
            return "cloudflare-access-jwt"
        if self._proxy_secret is not None:
            return "proxy-secret"
        return "dev-user"

    def _verify_identity(self, headers: Mapping[str, str]) -> str:
        """Verify request credentials and return the normalized email without checking tier allowlists."""
        ci_headers = {k.lower(): v for k, v in headers.items()}

        if self._dev_user is not None:
            email = self._dev_user
        elif self._proxy_secret is not None:
            email = self._verify_proxy_secret(ci_headers)
        else:
            email = self._verify_cf_jwt(ci_headers)
        return email.strip().lower()

    def authenticate(self, headers: Mapping[str, str]) -> str:
        """Return the authenticated, allowlisted user email or raise AuthError(403)."""
        email = self._verify_identity(headers)
        if not self._allowlist.is_allowed(email):
            raise AuthError(403, "Authenticated user is not on the farm portal allowlist.")
        return email

    def authenticate_dashboard(self, headers: Mapping[str, str]) -> str:
        """Return the authenticated dashboard viewer email or raise AuthError(403)."""
        email = self._verify_identity(headers)
        if not self._dashboard_allowlist.is_allowed(email):
            raise AuthError(403, "Authenticated user is not on the farm dashboard allowlist.")
        return email

    def _verify_proxy_secret(self, ci_headers: Mapping[str, str]) -> str:
        assert self._proxy_secret is not None
        provided = ci_headers.get("x-farm-portal-proxy-secret", "")
        if not provided or not hmac.compare_digest(provided, self._proxy_secret):
            raise AuthError(403, "Missing or invalid reverse-proxy authentication secret.")
        email = ci_headers.get("cf-access-authenticated-user-email", "").strip().lower()
        if not email or "@" not in email:
            raise AuthError(403, "Missing Cf-Access-Authenticated-User-Email header.")
        return email

    def _extract_jwt_token(self, ci_headers: Mapping[str, str]) -> str:
        token = ci_headers.get("cf-access-jwt-assertion", "").strip()
        if token:
            return token
        raw_cookie = ci_headers.get("cookie", "")
        if raw_cookie:
            jar = http.cookies.SimpleCookie()
            try:
                jar.load(raw_cookie)
            except http.cookies.CookieError:
                return ""
            morsel = jar.get("CF_Authorization")
            if morsel is not None and morsel.value.strip():
                return morsel.value.strip()
        return ""

    def _verify_cf_jwt(self, ci_headers: Mapping[str, str]) -> str:
        assert self._jwks is not None
        assert self._cf_audience is not None
        assert self._cf_issuer is not None
        pyjwt = _PYJWT
        assert pyjwt is not None

        token = self._extract_jwt_token(ci_headers)
        if not token:
            raise AuthError(403, "Missing Cloudflare Access JWT assertion.")

        try:
            unverified_header = pyjwt.module.get_unverified_header(token)
        except Exception as exc:
            raise AuthError(403, f"Malformed Cloudflare Access JWT header: {exc}") from exc

        if unverified_header.get("alg") != "RS256":
            raise AuthError(403, "Unsupported Cloudflare Access JWT algorithm.")
        kid = str(unverified_header.get("kid") or "")
        if not kid:
            raise AuthError(403, "Cloudflare Access JWT missing key id (kid).")

        pub_key = self._jwks.get_key(kid)
        if pub_key is None:
            raise AuthError(403, "Unknown Cloudflare Access signing key.")

        now = self._wall_clock()
        try:
            claims = pyjwt.module.decode(
                token,
                key=pub_key,
                algorithms=["RS256"],
                audience=self._cf_audience,
                issuer=self._cf_issuer,
                options={
                    "require": ["exp", "iss", "aud", "email"],
                    "verify_exp": False,
                    "verify_nbf": False,
                },
            )
        except Exception as exc:
            raise AuthError(403, f"Invalid Cloudflare Access JWT: {exc}") from exc

        exp = claims.get("exp")
        if not isinstance(exp, (int, float)) or now >= float(exp):
            raise AuthError(403, "Cloudflare Access JWT has expired.")
        nbf = claims.get("nbf")
        if nbf is not None and (not isinstance(nbf, (int, float)) or now < float(nbf)):
            raise AuthError(403, "Cloudflare Access JWT is not yet valid.")

        email = str(claims.get("email") or "").strip().lower()
        if not email or "@" not in email:
            raise AuthError(403, "Cloudflare Access JWT missing valid email claim.")

        header_email = ci_headers.get("cf-access-authenticated-user-email", "").strip().lower()
        if header_email and header_email != email:
            raise AuthError(403, "Cloudflare Access email header does not match JWT email claim.")
        return email
