"""Choose the command a tool runs as the GitHub CLI, and its environment.

The order, first match wins:

1. ``AGENT_UTILS_GH``: an explicit command, split like a shell word list, for
   example ``gh`` (plain gh, no pacing) or ``/opt/tools/my-gh-wrapper``. It
   carries no added environment, because naming a command outright is already
   the explicit choice.
2. The gh-paced pacing wrapper: first a build in the source checkout this
   module runs from (``target/release/gh-paced`` or
   ``target/<host>/release/gh-paced`` in its build tree), then a ``gh-paced``
   in a nonempty ``PATH`` entry. It wraps the real ``gh``:
   ``GH_PACED_REAL_GH`` when set, else the first ``gh`` in a nonempty ``PATH``
   entry that might not itself wrap gh-paced (any readable script naming
   gh-paced is skipped here, marker or not, because pacing a wrapper again
   proves one account outside while the inner wrapper proves another), else
   gh-paced's own default. The identity has to be configured outright:
   ``GH_PACED_ACCOUNT`` names the login. There's deliberately no active-login
   fallback, because whichever login happens to be active on a shared
   machine isn't a configuration — it may be a suspended bot, or a person
   who never agreed to lend the account to a fleet of agents. Without an
   account the resolver refuses rather than guess, and it doesn't ask gh or
   GitHub who the caller might be. gh-paced then proves that login from the
   local credential store before any call.
3. ``gh`` in a nonempty ``PATH`` entry, when no gh-paced stands anywhere
   above. What that means depends on whether an account is configured,
   because a configured account is a promise the resolver shouldn't quietly
   drop. With an account, ``gh`` answers only when the first ``gh`` found is
   a script that declares the gh-paced wrapper contract (the exact marker
   line ``# gh-paced-wrapper/v1`` and the shape described in
   :func:`_declared_wrapper`), which is how the sanctioned host setup links
   ``gh-team`` as ``gh`` without necessarily installing gh-paced on ``PATH``.
   A plain ``gh``, an unmarked or unreadable script, or no ``gh`` at all
   refuses instead, naming the account. Without an account, plain ``gh``
   still answers, because gh-paced stays optional for a tool somebody
   installed alone with their own login; that route is neither paced nor
   identity-proved, and nothing here pretends otherwise.

One host rule covers every configured route, and ``gh-team`` follows the same
rule for direct ``PATH`` callers. The nonempty values of ``GH_HOST`` and
``GH_TEAM_HOST`` are each normalized the way gh-paced normalizes a host
(lower case, no trailing dot, a default ``:443`` dropped, any other port
kept). Two different normalized hosts refuse, naming both variables, since
silently preferring either one runs the same login name on a host nobody
chose. One host wins, and neither variable means github.com. The conflict
check belongs only to the configured routes: an explicit override is already
a choice, and the no-account route promises nothing. An invalid host keeps
travelling to gh-paced, which refuses it; the resolver doesn't keep a second
validator.

Every configured route returns its environment beside its argv —
``GH_PACED_ACCOUNT``, ``GH_HOST`` and ``GH_TEAM_HOST``, trimmed and
normalized — and the caller merges those pairs over its own environment for
the gh child only. Setting all three matters, because a network wrapper that
strips one host variable still leaves the other, while one that strips
everything loses the account and gets ``gh-team``'s refusal rather than a
guess. The explicit and no-account routes add nothing.

The resolver executes the file it judged. Candidates found on ``PATH`` or in
a checkout come back as canonical absolute paths, resolved at resolution
time, so a relative entry or a later directory change can't redirect the
child. Empty ``PATH`` entries are skipped rather than treated as the current
directory the way ``execvp`` treats them, which is why this isn't plain
``PATH`` order: it's the first match in a nonempty entry. A canonical target
does change ``argv[0]`` from ``gh`` to, say, ``gh-team``, so the wrapper
contract says a wrapper mustn't dispatch on its own name. A file swapped
between the read and the exec remains possible; nothing here pins the bytes.

The v1 check proves only what it can. The resolver accepts a script that
declares the contract and is shaped like one, which keeps a plain binary, a
stub and a passing comment from answering for a configured account. It isn't
a defence against whoever controls ``PATH``, because that person already
chooses the code the tool runs.

No home-directory path is assumed and nothing is built on demand.
"""

# Maintenance: the canonical source is common/gh_resolve/gh_resolve.py. Each
# tool package that calls GitHub carries an exact copy, because every tool is
# published as an independent distribution that may not import a sibling, and
# py/tests/test_gh_resolve_copies.py fails when a copy differs. The Rust
# wrkviz mirror (rs/wrkviz/src/github_metadata.rs) has no such guard, so the
# same case table is written out in both test suites on purpose.

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
import os
from pathlib import Path
import shlex

OVERRIDE_VARIABLE = "AGENT_UTILS_GH"
ACCOUNT_VARIABLE = "GH_PACED_ACCOUNT"
REAL_GH_VARIABLE = "GH_PACED_REAL_GH"
HOST_VARIABLE = "GH_HOST"
TEAM_HOST_VARIABLE = "GH_TEAM_HOST"
DEFAULT_HOSTNAME = "github.com"
WRAPPER_MARKER = "# gh-paced-wrapper/v1"

_SHELLS = frozenset({"sh", "bash", "dash", "ksh", "zsh"})
_HEAD_BYTES = 64 * 1024


class GhResolveError(RuntimeError):
    """No usable GitHub CLI command could be chosen."""


@dataclass(frozen=True)
class GhCommand:
    """The argv prefix that runs the GitHub CLI, plus its per-command environment.

    Append gh's own arguments to ``argv`` and spawn with
    ``env=command.environment()``. The environment lives beside the argv
    rather than in a ``/usr/bin/env`` prefix, because a planner
    ``--net-wrapper`` would then see ``env`` where it expects ``gh`` and
    proxy or pane allowlists key on the program.
    """

    argv: list[str]
    env: tuple[tuple[str, str], ...] = ()

    def environment(self, base: Mapping[str, str] | None = None) -> dict[str, str]:
        """*base* (the process environment by default) with this command's pairs over it."""

        merged = dict(os.environ if base is None else base)
        merged.update(self.env)
        return merged


def source_root() -> Path | None:
    """The source checkout this module runs from, or None when installed."""

    root = Path(__file__).resolve().parents[2]
    if (root / "rs" / "gh-paced" / "Cargo.toml").is_file():
        return root
    return None


def normalize_hostname(host: str) -> str:
    """A hostname in the form gh-paced compares: lower case, no trailing dot.

    This mirrors ``normalize_hostname`` in ``rs/gh-paced/src/identity.rs``,
    including its odd corners, because the two have to agree on whether
    ``GH_HOST`` and ``GH_TEAM_HOST`` name one host. An empty port is no
    port, ``:443`` and ``:0443`` are the bare host spelled out, another port
    keeps its number without leading zeros, and a port too large for gh-paced's
    parser stays exactly as spelled.
    """

    host = host.strip()
    host = "".join(chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in host)
    if host.endswith(":"):
        host = host[:-1]
    name, separator, port = host.rpartition(":")
    if separator and port and all("0" <= c <= "9" for c in port):
        name = name.removesuffix(".")
        # Never int() the whole port: Python refuses a digit string past
        # a few thousand places with ValueError, so a caller spelling a
        # 5,000-digit port got a crash where gh-paced's parser simply
        # keeps the spelling for its own refusal. Leading zeros don't
        # change the number, and ten significant digits settle the rest.
        digits = port.lstrip("0") or "0"
        if len(digits) > 10 or int(digits) > 0xFFFFFFFF:
            return f"{name}:{port}"
        number = int(digits)
        return name if number == 443 else f"{name}:{number}"
    return host.removesuffix(".")


def _shown_host(host: str) -> str:
    """A normalized host as a refusal may show it, or ``<invalid host>``.

    Only a hostname keeps its spelling, which is the rule gh-paced's own
    refusals follow: ``GH_HOST=user:secret@tenant`` used to put the
    secret in the conflict error, and the variable's name beside
    ``<invalid host>`` locates the problem just as well. This judges the
    display only. An invalid host still travels to gh-paced when nothing
    disagrees with it, because the resolver doesn't keep a second
    validator for the decision itself.
    """

    name, separator, port = host.rpartition(":")
    if not separator or not port or not all("0" <= c <= "9" for c in port):
        name, port = host, ""
    if port and (len(port) > 5 or not 1 <= int(port) <= 65535):
        return "<invalid host>"
    labels = name.split(".")
    if (
        not name
        or len(name) > 253
        or any(
            not label
            or len(label) > 63
            or label.startswith("-")
            or label.endswith("-")
            or not all(c.isascii() and (c.isalnum() or c == "-") for c in label)
            for label in labels
        )
    ):
        return "<invalid host>"
    return host


def _configured_host(env: Mapping[str, str]) -> str:
    """The one host ``GH_HOST`` and ``GH_TEAM_HOST`` agree on, or a refusal."""

    named = [
        (variable, normalize_hostname(env.get(variable, "")))
        for variable in (HOST_VARIABLE, TEAM_HOST_VARIABLE)
        if env.get(variable, "").strip()
    ]
    if len({host for _, host in named}) > 1:
        spellings = " and ".join(
            f"{variable}={_shown_host(host)}" for variable, host in named
        )
        raise GhResolveError(
            f"{spellings} name different GitHub hosts, so nothing here can say which "
            "one the configured account runs on; set them to the same host or unset one. "
            "Preferring either silently would run the same login name on a host nobody chose"
        )
    return named[0][1] if named else DEFAULT_HOSTNAME


def _identity_env(account: str, hostname: str) -> tuple[tuple[str, str], ...]:
    return (
        (ACCOUNT_VARIABLE, account),
        (HOST_VARIABLE, hostname),
        (TEAM_HOST_VARIABLE, hostname),
    )


def _executable(path: Path) -> bool:
    return path.is_file() and os.access(path, os.X_OK)


def _canonical(path: Path) -> Path | None:
    """The canonical absolute target of an executable, or None when it can't be named.

    Falling back to the path as spelled would hand back the relative or
    symlinked name the judgement didn't cover, so a candidate that won't
    canonicalize doesn't answer at all.
    """

    if not _executable(path):
        return None
    try:
        resolved = path.resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    return resolved if _executable(resolved) else None


def _built_gh_paced(root: Path) -> Path | None:
    target = root / "rs" / "target"
    candidates = [target / "release" / "gh-paced"]
    if target.is_dir():
        candidates += sorted(target.glob("*/release/gh-paced"))
    for candidate in candidates:
        resolved = _canonical(candidate)
        if resolved is not None:
            return resolved
    return None


def _read_head(path: Path) -> bytes | None:
    try:
        with path.open("rb") as handle:
            return handle.read(_HEAD_BYTES)
    except OSError:
        return None


def _might_wrap_gh_paced(path: Path) -> bool:
    """True for a readable script that names gh-paced anywhere, comments included.

    This broad check answers only "don't wrap this again" when the resolver
    chooses the real gh. Skipping a script whose whole body is a comment
    costs a candidate, while wrapping an unmarked custom wrapper proves one
    account outside and lets the inner wrapper drop those tokens and prove
    whatever account it hard-codes. Trusting a script to answer alone is
    the strict question, and :func:`_declared_wrapper` asks it. A file
    nobody can read proves neither thing: execute-only is how a real binary
    can stand, while a script in that state can't even be run by its
    interpreter.
    """

    head = _read_head(path)
    return head is not None and head.startswith(b"#!") and b"gh-paced" in head


def _shell_shebang(line: str) -> bool:
    if not line.startswith("#!"):
        return False
    words = line[2:].split()
    if not words:
        return False
    program = words[0].rsplit("/", 1)[-1]
    if program == "env":
        # `env -S bash -e` and `env NAME=value bash` both reach a shell;
        # options and assignments stand before it.
        rest = [w for w in words[1:] if not w.startswith("-") and "=" not in w]
        if not rest:
            return False
        program = rest[0].rsplit("/", 1)[-1]
    return program in _SHELLS


def _code_part(line: str) -> str:
    """A shell line up to its comment, honouring quotes well enough for a wrapper.

    A ``#`` starts a comment only outside quotes and at a word boundary, so
    ``x=1 # gh-paced`` names gh-paced in a comment while
    ``paced=".../gh-paced#x"`` doesn't. This isn't a shell parser and
    doesn't need to be one: it only keeps a comment from satisfying a check
    about code.
    """

    quote = ""
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = ""
        elif char in "'\"":
            quote = char
        elif char == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index]
    return line


def _declared_wrapper(path: Path) -> bool:
    """True for a script that declares the v1 wrapper contract and is shaped like one.

    The shape is a shell shebang, the exact marker line
    ``# gh-paced-wrapper/v1``, gh-paced named in code, and a non-comment
    ``exec`` line carrying ``--account``, ``--hostname``, a standalone
    ``--`` and ``"$@"``. The marker covers what a shape can't show: read the
    account and the host from the environment rather than hard-coding them,
    apply the one host rule to ``GH_HOST`` and ``GH_TEAM_HOST``, drop the
    ambient token variables, pin ``GH_PATH`` to itself, exec gh-paced, and
    don't dispatch on ``argv[0]``.

    Any script can copy a marker, and a dead exec after ``exit 0`` still
    passes, so this doesn't prove the wrapper paces anything. It keeps a
    plain binary, a stub and a passing comment from answering for a
    configured account. Probing the candidate would mean executing the
    unjudged script, and a hash of the shipped ``gh-team`` would break on
    version skew, so neither buys more.
    """

    head = _read_head(path)
    if head is None:
        return False
    lines = head.decode("utf-8", errors="replace").splitlines()
    if not lines or not _shell_shebang(lines[0]):
        return False
    if not any(line.strip() == WRAPPER_MARKER for line in lines[1:]):
        return False
    code = [_code_part(line).strip() for line in lines[1:]]
    code = [line for line in code if line]
    if not any("gh-paced" in line for line in code):
        return False
    for line in code:
        words = [word.removesuffix(";") for word in line.split()]
        if not words or words[0] != "exec":
            continue
        rest = words[1:]
        if (
            any(w == "--account" or w.startswith("--account=") for w in rest)
            and any(w == "--hostname" or w.startswith("--hostname=") for w in rest)
            and "--" in rest
            and '"$@"' in rest
        ):
            return True
    return False


def _on_path(program: str, env: Mapping[str, str]) -> Path | None:
    """The canonical first executable *program* in a nonempty PATH entry, if any."""

    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        resolved = _canonical(Path(directory) / program)
        if resolved is not None:
            return resolved
    return None


def _real_gh(env: Mapping[str, str], paced: Path) -> str | None:
    configured = env.get(REAL_GH_VARIABLE, "").strip()
    if configured:
        return configured
    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        resolved = _canonical(Path(directory) / "gh")
        if resolved is None or resolved == paced or _might_wrap_gh_paced(resolved):
            continue
        return str(resolved)
    return None


def resolve_gh(
    env: Mapping[str, str] | None = None,
    *,
    root: Path | None = None,
    use_source_root: bool = True,
) -> GhCommand:
    """Return the command that runs the GitHub CLI; append gh's own arguments.

    ``root`` names the source checkout to look for a gh-paced build in; by
    default it is the checkout this module runs from, if any. Tests pass
    ``use_source_root=False`` to ignore that checkout.
    """

    environment = os.environ if env is None else env
    override = environment.get(OVERRIDE_VARIABLE, "").strip()
    if override:
        command = shlex.split(override)
        if not command:
            raise GhResolveError(f"{OVERRIDE_VARIABLE} names no command")
        return GhCommand(command)

    checkout = root if root is not None else (source_root() if use_source_root else None)
    paced = _built_gh_paced(checkout) if checkout is not None else None
    if paced is None:
        paced = _on_path("gh-paced", environment)
    account = environment.get(ACCOUNT_VARIABLE, "").strip()
    if paced is not None:
        if not account:
            raise GhResolveError(
                f"gh-paced is available ({paced}) but no GitHub account is configured; set "
                f"{ACCOUNT_VARIABLE} to the login this tool should run as (and {HOST_VARIABLE} "
                f"or {TEAM_HOST_VARIABLE} when it isn't stored for {DEFAULT_HOSTNAME}), or set "
                f"{OVERRIDE_VARIABLE} to an explicit wrapper. The active gh login isn't used, "
                "because it isn't a configuration"
            )
        hostname = _configured_host(environment)
        real = _real_gh(environment, paced)
        return GhCommand(
            [
                str(paced),
                "--account",
                account,
                "--hostname",
                hostname,
                *(["--real-gh", real] if real else []),
                "--",
            ],
            _identity_env(account, hostname),
        )

    candidate = _on_path("gh", environment)
    if not account:
        # The absolute file when there's one, so the child can't be
        # redirected by an empty entry or a directory change; the bare name
        # only when there's nothing to find, where the spawn's own error is
        # the honest one.
        return GhCommand([str(candidate)] if candidate is not None else ["gh"])
    hostname = _configured_host(environment)
    if candidate is not None and _declared_wrapper(candidate):
        return GhCommand([str(candidate)], _identity_env(account, hostname))
    raise GhResolveError(
        f"{ACCOUNT_VARIABLE} configures the GitHub account {account}, but gh-paced isn't "
        "built in this checkout or installed in a nonempty PATH entry, and the first gh "
        f"in a nonempty PATH entry isn't a declared gh-paced wrapper (a shell script "
        f"carrying the {WRAPPER_MARKER!r} marker and an exec line that hands gh-paced the "
        "account and host), so nothing here can prove that login; build or install "
        "gh-paced, put a wrapper like gh-team first as gh, add the marker to a custom "
        f"wrapper that really meets the contract, or set {OVERRIDE_VARIABLE} to an "
        "explicit command. A plain gh isn't used instead, because it would run as "
        "whichever login happens to be active"
    )


__all__ = [
    "ACCOUNT_VARIABLE",
    "DEFAULT_HOSTNAME",
    "GhCommand",
    "GhResolveError",
    "HOST_VARIABLE",
    "OVERRIDE_VARIABLE",
    "REAL_GH_VARIABLE",
    "TEAM_HOST_VARIABLE",
    "WRAPPER_MARKER",
    "normalize_hostname",
    "resolve_gh",
    "source_root",
]
