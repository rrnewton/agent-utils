"""Choose the command a tool runs as the GitHub CLI, and its environment.

The order, first match wins:

1. ``AGENT_UTILS_GH``: an explicit command, split like a shell word list, for
   example ``gh`` (plain gh, no pacing) or ``/opt/tools/my-gh-wrapper``. It
   carries no added environment, because naming a command outright is already
   the explicit choice. The split keeps an explicit empty argument (``""``)
   and refuses an unbalanced quote, a trailing backslash or an empty program,
   the same reading in both editions. Winning as a choice doesn't make a bare
   program word a file, though: ``gh`` resolves to the canonical first
   executable in a nonempty ``PATH`` entry and refuses by name when no such
   entry holds it, since spawning the word itself ran the working directory's
   ``./gh`` behind an empty entry. A name carrying a slash stands exactly as
   spelled, missing or not, and every word after the first is an argument
   nobody here rewrites — this code spawns without a shell, so ``FOO=1`` in
   ``FOO=1 gh`` is the program it looks for, while a ``gh`` handed to ``env``,
   a shell or the caller's own wrapper is that program's search, not this
   resolver's.
2. The gh-paced pacing wrapper: first a build in the source checkout this
   module runs from (``target/release/gh-paced`` or
   ``target/<host>/release/gh-paced`` in its build tree), then a ``gh-paced``
   in a nonempty ``PATH`` entry. It wraps the real ``gh``:
   ``GH_PACED_REAL_GH`` when set (judged the same way, and refused by name when it might wrap gh-paced), else the first ``gh`` in a nonempty ``PATH``
   entry that might not itself wrap gh-paced (any readable file that isn't
   an ELF binary and names gh-paced anywhere in it is skipped here, marker
   or shebang or not, as is a hardlink
   to gh-paced, because pacing a wrapper again proves one account outside
   while the inner wrapper proves another), else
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
   refuses instead, naming the account. Without an account, the first plain
   ``gh`` in a nonempty ``PATH`` entry still answers as the absolute file
   the resolver judged, because gh-paced stays optional for a tool somebody
   installed alone with their own login; that route is neither paced nor
   identity-proved, and nothing here pretends otherwise. When no entry
   yields one — ``PATH`` empty, nothing but empty entries, or unset — the
   resolver refuses rather than returning a bare ``gh``, because a spawn
   would read an empty entry as the current directory and run ``./gh``.

One host rule covers every configured route, and ``gh-team`` follows the same
rule for direct ``PATH`` callers. Each nonempty value of ``GH_HOST`` and
``GH_TEAM_HOST`` has to be a hostname gh-paced would accept — dot-separated
labels with an optional port in range, an empty port or trailing dot
allowed, no scheme, path, userinfo or empty name — and it's then normalized
the way gh-paced normalizes a host (lower case, no trailing dot, a default
``:443`` dropped, any other port kept). An invalid host refuses here, naming
its variable: it can't keep travelling, because normalization itself used
to launder ``.`` into an empty host that wrappers read as github.com and
``github.com:443:443`` or ``tenant:443.`` into spellings gh-paced accepts.
Two different normalized hosts refuse too, naming both variables, since
silently preferring either one runs the same login name on a host nobody
chose. One host wins, and neither variable means github.com. The host
checks belong only to the configured routes: an explicit override is already
a choice, and the no-account route promises nothing. Trimming is ASCII
whitespace only and case folding is ASCII, in every edition and in the
shell wrappers, so a non-breaking space or a ``\\x1c`` makes a host invalid
everywhere instead of trimming away in one edition.

Every configured route returns its environment beside its argv —
``GH_PACED_ACCOUNT``, ``GH_HOST`` and ``GH_TEAM_HOST``, trimmed and
normalized — and the caller merges those pairs over its own environment for
the gh child only. Setting all three matters, because a network wrapper that
strips one host variable still leaves the other, while one that strips
everything loses the account and gets ``gh-team``'s refusal rather than a
guess. The explicit and no-account routes add nothing.

The resolver executes the file it judged. GitHub candidates found on
``PATH`` or in a checkout come back as canonical absolute paths, resolved at
resolution time, so a relative entry or a later directory change can't
redirect the child. Empty ``PATH`` entries are skipped rather than treated
as the current directory the way ``execvp`` treats them, which is why this
isn't plain ``PATH`` order: it's the first match in a nonempty entry. A
relative entry resolves from this process's directory, never from a
directory some caller later gives the child as its working directory, so one
``PATH`` names one set of programs for every call. A canonical target
does change ``argv[0]`` from ``gh`` to, say, ``gh-team``, so the wrapper
contract says a wrapper mustn't dispatch on its own name. Only the GitHub
judgement pays that price, though: :func:`program_on_path`, which the
ordinary spawns beside this resolver use for ``git``, a shell, a decoder or
a model backend, keeps the nonempty entry's file under the name that entry
spells it by, because a version manager's ``codex`` or ``git`` is routinely
a symlink to one dispatching binary and the name is the whole instruction.
The search itself doesn't loosen with the answer, since an empty, relative
or unset ``PATH`` names exactly what it named before. A non-UTF-8
``PATH`` entry or file name survives as the judged path, while a non-UTF-8
account, host or override refuses rather than dropping the identity. A file
swapped between the read and the exec remains possible; nothing here pins
the bytes.

The v1 check proves only what it can. The resolver accepts a script that
declares the contract and is shaped like one, which keeps a plain binary, a
placeholder and a passing comment from answering for a configured account. It isn't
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

from collections.abc import Iterator, Mapping
from dataclasses import dataclass
import os
from pathlib import Path
import shlex
from typing import BinaryIO, Literal

OVERRIDE_VARIABLE = "AGENT_UTILS_GH"
ACCOUNT_VARIABLE = "GH_PACED_ACCOUNT"
REAL_GH_VARIABLE = "GH_PACED_REAL_GH"
HOST_VARIABLE = "GH_HOST"
TEAM_HOST_VARIABLE = "GH_TEAM_HOST"
DEFAULT_HOSTNAME = "github.com"
WRAPPER_MARKER = "# gh-paced-wrapper/v1"

_SHELLS = frozenset({"sh", "bash", "dash", "ksh", "zsh"})
_CHUNK_BYTES = 64 * 1024
# ASCII whitespace only, spelled once for every edition: Python's strip()
# also takes \\x1c and a non-breaking space, Rust's trim() takes the space
# but not \\x1c, and bash's [:space:] follows the locale.
_ASCII_SPACE = " \t\n\x0b\x0c\r"


def _trim(value: str) -> str:
    return value.strip(_ASCII_SPACE)


class GhResolveError(RuntimeError):
    """No usable GitHub CLI command could be chosen."""


def _variable(env: Mapping[str, str], name: str) -> str:
    """An identity variable, refusing bytes that aren't UTF-8.

    Python hands those bytes back as surrogates and Rust's ``env::var``
    errors on them, which the Rust resolver used to drop with ``.ok()`` —
    a non-UTF-8 account then quietly ran plain gh. ``PATH`` and
    ``GH_PACED_REAL_GH`` name files, so they don't go through here.
    """

    value = env.get(name, "")
    try:
        value.encode("utf-8")
    except UnicodeEncodeError:
        raise GhResolveError(
            f"{name} isn't valid UTF-8, so it can't name a GitHub identity or "
            "command; fix the variable or unset it. Dropping it would run a "
            "different login, host or program than the one configured"
        ) from None
    return value


@dataclass(frozen=True)
class GhCommand:
    """The argv prefix that runs the GitHub CLI, plus its per-command environment.

    Ask :meth:`spawn_argv` first, append gh's own arguments to what
    it returns, and spawn with ``env=command.environment()``.
    ``argv`` itself is a list a caller can have cleared or rewritten
    since construction, so appending to it directly could make
    ``api`` the program. The environment lives beside the argv
    rather than in a ``/usr/bin/env`` prefix, because a planner
    ``--net-wrapper`` would then see ``env`` where it expects ``gh`` and
    proxy or pane allowlists key on the program.

    The first word is a file by the time a command exists. Explicit seams
    build this type directly — an explicit command flag and an explicit
    API transport among them — so resolving here is what keeps
    every one of them from spawning a bare name through an empty ``PATH``
    entry, including a seam added later that forgets to ask. An empty argv
    refuses too, since a caller appending ``api`` to one would otherwise
    spawn ``api``. :func:`resolve_gh` resolves against the environment it
    was handed before it gets here, so a program carrying a slash doesn't
    meet the process ``PATH`` a second time.

    Construction alone isn't the guard, though, because ``argv`` is a list
    a caller can still clear or rewrite afterwards — a cleared transport
    command ran a planted ``./api`` that way. Every spawn therefore asks
    :meth:`spawn_argv` again, cheaply and before its own arguments join
    the line.
    """

    argv: list[str]
    env: tuple[tuple[str, str], ...] = ()

    def __post_init__(self) -> None:
        object.__setattr__(self, "argv", self.spawn_argv())

    def spawn_argv(self) -> list[str]:
        """The argv to spawn, judged again at the spawn seat.

        An empty command refuses before ``api`` or ``pr`` can become the
        program, and a bare first word — which only a rewrite after
        construction can produce, since every route here resolves one —
        becomes the canonical file in a nonempty ``PATH`` entry or
        refuses by name. A program carrying a slash stands as spelled,
        so the resolver's own answers don't meet the process ``PATH`` a
        second time.
        """

        if not self.argv:
            raise GhResolveError(
                "a GitHub command names no program, so nothing here can say what to "
                "run; name an executable instead of an empty command"
            )
        return [_program_on_path(self.argv[0], canonical=True), *self.argv[1:]]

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

    This is gh-paced's own reading, including its odd corners, because
    the two have to agree on whether
    ``GH_HOST`` and ``GH_TEAM_HOST`` name one host. An empty port is no
    port, ``:443`` and ``:0443`` are the bare host spelled out, another port
    keeps its number without leading zeros, and a port too large for gh-paced's
    parser stays exactly as spelled. Normalizing is idempotent and never
    makes an invalid host valid or a nonempty one empty, as gh-paced's
    copy now reads; callers still validate first, because a refusal
    belongs where the variable is read.
    """

    host = _trim(host)
    host = "".join(chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in host)

    def bare(name: str) -> str:
        stripped = name.removesuffix(".")
        return stripped if stripped and not stripped.endswith(".") else name

    if host.endswith(":"):
        name = host[:-1]
        if name and ":" not in name:
            host = name
    name, separator, port = host.rpartition(":")
    if (
        separator
        and name
        and ":" not in name
        and port
        and all("0" <= c <= "9" for c in port)
    ):
        name = bare(name)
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
    return host if ":" in host else bare(host)


def _valid_hostname(host: str) -> bool:
    """Whether *host* is a hostname gh-paced would accept, empty port aside.

    This mirrors ``valid_hostname`` in ``rs/gh-paced/src/identity.rs``,
    with one spelling added that normalization has always taken: a single
    trailing colon, as in ``github.com:``. Everything else invalid stays
    invalid, including the spellings normalization used to launder —
    ``.`` and ``:443`` (no name at all), ``github.com:443:443``,
    ``tenant:443.``, ``github.com..``, userinfo, a scheme, a path, and a
    port of 0 or past 65535 however many digits spell it. A trailing dot
    on the name and leading zeros on the port are fine, as they are for
    gh-paced.
    """

    host = _trim(host)
    # Only an empty port: `x.example:8443:` keeps its second colon and
    # stays invalid, as gh-paced reads it. Stripping one colon blindly
    # made that spelling valid here, unnormalized in the resolvers and
    # normalized in bash, which is three answers to one question.
    if host.endswith(":") and ":" not in host[:-1]:
        host = host[:-1]
    name, separator, port = host.rpartition(":")
    if not separator or not port or not all("0" <= c <= "9" for c in port):
        name, port = host, ""
    if port:
        digits = port.lstrip("0") or "0"
        if len(digits) > 5 or not 1 <= int(digits) <= 65535:
            return False
    name = name.removesuffix(".")
    return bool(name) and len(name) <= 253 and all(
        label
        and len(label) <= 63
        and not label.startswith("-")
        and not label.endswith("-")
        and all(c.isascii() and (c.isalnum() or c == "-") for c in label)
        for label in name.split(".")
    )


def _configured_host(env: Mapping[str, str]) -> str:
    """The one host ``GH_HOST`` and ``GH_TEAM_HOST`` agree on, or a refusal.

    An invalid value refuses whichever variable carries it and whether or
    not the other variable names a host, so the two orders of the same
    environment can't disagree. The refusal doesn't echo the value:
    ``GH_HOST=user:secret@tenant`` put the secret in an error once, and
    the variable's name locates the problem just as well.
    """

    named: list[tuple[str, str]] = []
    for variable in (HOST_VARIABLE, TEAM_HOST_VARIABLE):
        raw = _trim(_variable(env, variable))
        if not raw:
            continue
        if not _valid_hostname(raw):
            raise GhResolveError(
                f"{variable}=<invalid host> isn't a hostname (a host name with an "
                "optional port, and no scheme, path, userinfo or empty name), so "
                "the configured account has no host to run on; set it to a "
                "hostname or unset it. An empty or laundered host isn't "
                "github.com"
            )
        named.append((variable, normalize_hostname(raw)))
    if len({host for _, host in named}) > 1:
        spellings = " and ".join(f"{variable}={host}" for variable, host in named)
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


def _plausible_elf(head: bytes, length: int) -> bool:
    """Whether *head* is the header of an ELF executable or shared object.

    Magic alone isn't enough: a file opening with the four ELF bytes and
    a newline is a shell script to the ``ENOEXEC`` fallback, which ran it
    in a probe, so only a header whose class, encoding, type and
    program-header table all agree — the table inside a file of *length*
    bytes included — earns the skip. Anything this reading can't vouch
    for gets scanned instead, which costs a read.

    The skip is a heuristic, not a proof that the kernel could load
    the file or that no script stands behind the header. This reading
    doesn't check the machine against the host, the identification
    padding or the program headers themselves, and a crafted header
    that satisfies every field here — a foreign machine, a newline
    in the padding, one zeroed in-file program header — in front of
    a shell script passed it in a probe: the kernel answered
    ``ENOEXEC``, gh-paced's pre-exec spawn retried it through
    ``/bin/sh``, and
    the script ran the pacer under its inner account. Checking the
    padding wouldn't close that class, since another ``/bin/sh``
    needn't reject binary input the way bash does, and checking the
    machine against the host wouldn't either: the same craft
    carrying the host's own machine in the wrong encoding passed
    this reading, met ``ENOEXEC`` and ran its script through the
    shell in the same probe, while a
    compiled wrapper is a genuine ELF anyway. Replicating each
    kernel's whole reading — compat classes, ``binfmt_misc`` and a
    host where ELF isn't the native format included — isn't a cheap
    check, so this doesn't pretend to be one.
    The polyglot therefore sits with the hostile-configuration
    limits, beside a pacer copy and a symlink alias, rather than
    with the accidental wrappers this scan stops.
    """

    if len(head) < 52 or head[:4] != b"\x7fELF":
        return False
    elf_class, data = head[4], head[5]
    if elf_class not in (1, 2) or data not in (1, 2) or head[6] != 1:
        return False
    order: Literal["little", "big"] = "little" if data == 1 else "big"

    def number(at: int, size: int) -> int:
        return int.from_bytes(head[at : at + size], order)

    if number(16, 2) not in (2, 3) or number(18, 2) == 0 or number(20, 4) != 1:
        return False
    if elf_class == 2:
        if len(head) < 64:
            return False
        ehsize, phentsize, phnum = number(52, 2), number(54, 2), number(56, 2)
        phoff, entry = number(32, 8), number(24, 8)
        want_ehsize, want_phentsize = 64, 56
    else:
        ehsize, phentsize, phnum = number(40, 2), number(42, 2), number(44, 2)
        phoff, entry = number(28, 4), number(24, 4)
        want_ehsize, want_phentsize = 52, 32
    return (
        ehsize == want_ehsize
        and phentsize == want_phentsize
        and phnum not in (0, 0xFFFF)
        and phoff != 0
        and entry != 0
        and phoff + phnum * phentsize <= length
    )


def _might_wrap_gh_paced(path: Path) -> bool:
    """True for a readable file that names gh-paced anywhere, comments included.

    This broad check answers only "don't wrap this again" when the resolver
    chooses the real gh. Skipping a file whose whole body is a comment
    costs a candidate, while wrapping an unmarked custom wrapper proves one
    account outside and lets the inner wrapper drop those tokens and prove
    whatever account it hard-codes. Trusting a script to answer alone is
    the strict question, and :func:`_declared_wrapper` asks it, shebang
    included.

    The scan streams the whole readable file, keeping enough overlap
    that a mention straddling a chunk boundary still counts: a wrapper
    with 70,000 bytes of comment before its hardcoded account used to
    become ``--real-gh`` when only the first 64 KiB were read. A read
    that fails counts too, the first one included, because the unread
    rest could name anything; Python retries an interrupted read itself.
    Only a plausible ELF header (:func:`_plausible_elf`) skips the scan,
    since reading a large real binary on every call would be the price
    otherwise. A copy of the pacer binary and a crafted ELF header in
    front of a script both stay stated limits of that skip, since the
    header fields agreeing isn't the kernel agreeing to load the file.
    Everything else is scanned, because the kernel isn't the only
    reader: gh-paced's pre-exec Rust spawn retries an ``ENOEXEC`` file
    through ``/bin/sh``
    even though Python's own spawn raises for one, so deleting the
    shebang, or opening with a BOM, a blank line, a space, bare ELF
    magic, or another format's magic, still leaves a script the shell
    runs once gh-paced gets it. Scanning a non-ELF binary can therefore
    skip one that merely carries the word, and that's the safe direction
    on a Linux host, where such a file reaches a shell or a
    ``binfmt_misc`` handler rather than loading. A file nobody can open
    proves neither thing: execute-only is how a real binary can stand,
    while a script in that state can't be read by its interpreter or by
    the shell fallback.
    """

    try:
        handle = path.open("rb")
    except OSError:
        return False
    with handle:
        try:
            length = os.fstat(handle.fileno()).st_size
            tail = handle.read(64)
            if _plausible_elf(tail, length):
                return False
            while True:
                chunk = handle.read(_CHUNK_BYTES)
                data = tail + chunk
                if b"gh-paced" in data:
                    return True
                if not chunk:
                    return False
                tail = data[-(len(b"gh-paced") - 1) :]
        except OSError:
            return True


def _physical_lines(handle: BinaryIO) -> Iterator[str]:
    """Script lines split on LF alone, one trailing CR dropped.

    CRLF is a plausible script and both editions accept it, while a
    CR-only or U+2028-separated file is one long line to a shell, so it's
    one here too. Python's ``splitlines`` accepted all of them and Rust's
    ``lines()`` didn't.
    """

    for raw in handle:
        line = raw.decode("utf-8", errors="replace")
        if line.endswith("\n"):
            line = line[:-1].removesuffix("\r")
        yield line


def _continues(line: str) -> bool:
    """Whether a backslash at the end of *line* joins it to the next line.

    Inside single quotes a backslash is literal and inside a comment the
    newline ends the comment whatever precedes it, so neither continues.
    """

    quote = ""
    index = 0
    while index < len(line):
        char = line[index]
        if quote == "'":
            if char == "'":
                quote = ""
        elif char == "\\":
            if index == len(line) - 1:
                return True
            index += 1
        elif quote:
            if char == quote:
                quote = ""
        elif char in "'\"":
            quote = char
        elif char == "#" and (index == 0 or line[index - 1] in " \t"):
            return False
        index += 1
    return False


def _logical_lines(handle: BinaryIO) -> Iterator[str]:
    """Physical lines with backslash continuations joined, as a shell reads them."""

    line = None
    for physical in _physical_lines(handle):
        line = physical if line is None else line + physical
        if _continues(line):
            # The shell removes the backslash and the newline and puts
            # nothing in their place.
            line = line[:-1]
            continue
        yield line
        line = None
    if line is not None:
        yield line


def _words(line: str) -> list[str]:
    """Words split on spaces and tabs, the shell's default IFS whitespace here."""

    return [word for word in line.replace("\t", " ").split(" ") if word]


def _assignment(word: str) -> bool:
    name, separator, _ = word.partition("=")
    if not separator or not name:
        return False
    first = name[0]
    return (first.isascii() and first.isalpha() or first == "_") and all(
        c.isascii() and (c.isalnum() or c == "_") for c in name
    )


def _env_program(words: list[str]) -> str | None:
    """The program an ``env`` option list runs, or None for a shape env refuses.

    ``env -i bash``, ``env -u FOO bash``, ``env -S bash -e``,
    ``env NAME=value bash`` and ``env -- bash`` all reach a shell, so the
    check reads env's own options instead of skipping anything that starts
    with a dash and then mistaking ``FOO`` for the program. An option env
    doesn't take, or one missing its value, names no shell.
    """

    index = 0
    while index < len(words):
        word = words[index]
        if word == "--":
            index += 1
            break
        if word == "-":
            index += 1
            continue
        if word.startswith("--"):
            name, separator, _ = word.partition("=")
            if name in ("--ignore-environment", "--debug") and not separator:
                index += 1
            elif name == "--split-string":
                if separator:
                    words = [word.split("=", 1)[1], *words[index + 1 :]]
                    index = 0
                else:
                    index += 1
            elif name in ("--unset", "--chdir"):
                index += 1 if separator else 2
            else:
                return None
            continue
        if word.startswith("-") and len(word) > 1:
            rest = word[1:]
            consumed = 1
            while rest:
                option, rest = rest[0], rest[1:]
                if option in "iv":
                    continue
                if option == "S":
                    if rest:
                        words = [rest, *words[index + 1 :]]
                        index, consumed, rest = 0, 0, ""
                    break
                if option in "uC":
                    if not rest:
                        consumed = 2
                    rest = ""
                    break
                return None
            index += consumed
            continue
        break
    while index < len(words) and _assignment(words[index]):
        index += 1
    return words[index] if index < len(words) else None


def _shell_shebang(line: str) -> bool:
    if not line.startswith("#!"):
        return False
    words = _words(line[2:])
    if not words:
        return False
    program = words[0].rsplit("/", 1)[-1]
    if program == "env":
        found = _env_program(words[1:])
        if found is None:
            return False
        program = found.rsplit("/", 1)[-1]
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


def _exec_arguments(words: list[str]) -> list[str] | None:
    """The program and arguments an ``exec`` line runs, or None for a bad shape.

    Bash's ``exec`` takes ``-c``, ``-l``, ``-a name`` and ``--``, and the
    ``--`` that ends exec's own options can't be the separator the
    contract asks gh-paced's arguments for.
    """

    index = 1
    while index < len(words):
        word = words[index]
        if word == "--":
            index += 1
            break
        if word.startswith("-") and len(word) > 1 and not word.startswith("--"):
            rest = word[1:]
            consumed = 1
            while rest:
                option, rest = rest[0], rest[1:]
                if option in "cl":
                    continue
                if option == "a":
                    if not rest:
                        consumed = 2
                    rest = ""
                    break
                return None
            index += consumed
            continue
        break
    return words[index:] if index < len(words) else None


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

    The whole readable script is read, line by line, because a wrapper
    isn't obliged to put its exec in the first 64 KiB. Any script can copy
    a marker, and a dead exec after ``exit 0`` still passes, so this
    doesn't prove the wrapper paces anything. It keeps a plain binary, a
    placeholder and a passing comment from answering for a configured account.
    Probing the candidate would mean executing the unjudged script, and a
    hash of the shipped ``gh-team`` would break on version skew, so neither
    buys more.
    """

    try:
        handle = path.open("rb")
    except OSError:
        return False
    marker = named = execs = False
    with handle:
        try:
            lines = _logical_lines(handle)
            shebang = next(lines, None)
            if shebang is None or not _shell_shebang(shebang):
                return False
            for line in lines:
                if line.strip(" \t") == WRAPPER_MARKER:
                    marker = True
                code = _code_part(line).strip(" \t")
                if not code:
                    continue
                named = named or "gh-paced" in code
                words = [word.removesuffix(";") for word in _words(code)]
                if not words or words[0] != "exec":
                    continue
                arguments = _exec_arguments(words)
                if arguments is None or len(arguments) < 2:
                    continue
                rest = arguments[1:]
                execs = execs or (
                    any(w == "--account" or w.startswith("--account=") for w in rest)
                    and any(w == "--hostname" or w.startswith("--hostname=") for w in rest)
                    and "--" in rest
                    and '"$@"' in rest
                )
        except OSError:
            return False
    return marker and named and execs


def _on_path(program: str, env: Mapping[str, str]) -> Path | None:
    """The canonical first executable *program* in a nonempty PATH entry, if any."""

    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        resolved = _canonical(Path(directory) / program)
        if resolved is not None:
            return resolved
    return None


def _spelled_on_path(program: str, env: Mapping[str, str]) -> Path | None:
    """The first executable *program* in a nonempty PATH entry, under its own name.

    The search is :func:`_on_path`'s — empty entries skipped, a regular
    file this user can execute, the first one winning — and only the
    answer differs. A symlink stays a symlink, so a dispatching shim
    still sees ``codex`` or ``git`` in ``argv[0]`` rather than the name
    of the one binary every tool points at. Nothing is judged about the
    file's contents here, which is why this reading can keep the name
    where the GitHub judgement can't.

    A relative entry is anchored to this process's directory before it
    comes back, without resolving any symlink or folding a ``..`` away
    by hand. Returning ``tools/git`` as it stands would let the child's
    working directory choose the program after all, which is the hole
    resolving in this process closed; the kernel still walks the
    symlinks and the ``..`` itself, so anchoring names the same file the
    entry named. An explicit ``.`` anchors the same way, because
    somebody who wrote it chose this directory. The anchor is read only
    once a relative candidate has been found, so a working directory
    that went away still leaves an absolute entry free to answer.
    """

    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        candidate = Path(directory) / program
        if not _executable(candidate):
            continue
        if candidate.is_absolute():
            return candidate
        try:
            return Path.cwd() / candidate
        except OSError:
            # The directory this relative entry counted from is gone, so
            # nothing here can name its file. A later entry may still
            # answer, exactly as one holding no executable would.
            continue
    return None


def _same_file(left: Path, right: Path) -> bool:
    """Whether two paths name one file, by device and inode.

    Canonical path equality catches a symlink chain and misses a hardlink,
    and a hardlink to gh-paced handed back as the real gh would pace the
    pacer.
    """

    try:
        one, other = left.stat(), right.stat()
    except OSError:
        return False
    return (one.st_dev, one.st_ino) == (other.st_dev, other.st_ino)


def program_on_path(program: str, env: Mapping[str, str] | None = None) -> str:
    """*program* as a file to execute, never through an empty ``PATH`` entry.

    A name carrying a slash stands as spelled, since a spawn doesn't
    search for it. A bare name resolves to the first executable in a
    nonempty entry, under the name that entry spells it by, and a name
    no nonempty entry holds refuses: handing the bare name to a spawn
    would let an empty entry (or an unset ``PATH``'s system default)
    run the working directory's file, which is how a planner ran
    ``./gh`` and ``./git`` while the resolver beside it refused to.
    The ordinary spawns next to this resolver — ``git`` stamps,
    fetches and backends, workspace initializers, the ``zstd`` decoder,
    model backends, and the planner's wrappers and shell — all use this
    reading, and a program that one of them has already resolved to a
    slash-carrying name passes through it unchanged.

    Keeping the entry's name is what makes those spawns ordinary again.
    A canonical target turned every symlink in a version manager's shim
    directory into the one binary behind them, so ``codex``, ``git``,
    ``hg`` and ``zstd`` all started under the shim's own name and a
    dispatching shim ran the wrong tool or refused, on a ``PATH`` with
    nothing empty, relative or unset about it. Only a GitHub command
    still comes back canonical, because only there was a file judged
    that the spawn then has to run.

    Resolution happens in this process, so a relative entry counts from
    this process's directory even when the child later runs somewhere
    else. The alternative would let ``PATH=tools`` name one ``gh`` and a
    different ``git`` inside whichever clone ``--git-dir`` happened to
    point at.

    One limit comes with choosing the file before the spawn. The first
    executable regular file wins whether or not the kernel can run it,
    so a shebangless ``codex`` or one whose interpreter is missing
    shadows a working ``codex`` behind it and the spawn answers with an
    exec-format or missing-file error, where a bare ``execvp`` search
    moved on to the next entry. Reading the head of the file wouldn't
    close that honestly — an execute-only binary can't be read, a
    ``binfmt_misc`` handler runs formats no header here would vouch for,
    and a foreign ELF passes every field a cheap check asks about — and
    retrying would mean every spawn seat learning to ask for the next
    candidate after a failure that may equally have been a vanished
    working directory. A directory, a non-executable file, a dangling
    symlink or a fifo still yields to the next entry, as it always did.
    """

    return _program_on_path(program, env, canonical=False)


def _program_on_path(
    program: str, env: Mapping[str, str] | None = None, *, canonical: bool
) -> str:
    """*program* from a nonempty entry, canonical only for a GitHub command.

    The GitHub seats in this module ask for the canonical target,
    because the resolver judges that file — a wrapper's shape, a
    hardlink to gh-paced, a script that might wrap it — and then has to
    run the file it judged rather than a name that could be pointed
    somewhere else in between. Everything else about the two readings
    is one search, so an empty entry can't mean one thing for ``gh``
    and another for the ``git`` beside it.
    """

    if not program:
        raise GhResolveError(
            "an empty program name isn't a file to run; name an executable instead"
        )
    if "/" in program:
        return program
    environment = os.environ if env is None else env
    resolved = (
        _on_path(program, environment)
        if canonical
        else _spelled_on_path(program, environment)
    )
    if resolved is None:
        raise GhResolveError(
            f"{program} isn't in a nonempty PATH entry, so nothing here can name the "
            f"file to run; install it or put its directory on PATH. The bare name "
            f"isn't spawned instead, because an empty PATH entry would run the "
            f"working directory's ./{program}"
        )
    return str(resolved)


def _real_gh(env: Mapping[str, str], paced: Path) -> str | None:
    configured = _trim(env.get(REAL_GH_VARIABLE, ""))
    if configured:
        # A bare name becomes a file first. Judging Path("gh") read the
        # working directory's ./gh while gh-paced would have searched
        # PATH for the word it was handed, so the judged file and the
        # executed one weren't the same file at all. A name carrying a
        # slash stands as spelled, missing included, so gh-paced's own
        # missing-gh refusal still answers for that one.
        try:
            configured = _program_on_path(configured, env, canonical=True)
        except GhResolveError as error:
            raise GhResolveError(f"{REAL_GH_VARIABLE}: {error}") from error
        # A configured file meets the same judgement a PATH candidate
        # does. A hardlink to gh-paced, or a script that might wrap it,
        # refuses by name rather than being skipped, because somebody
        # named this one outright.
        judged = _canonical(Path(configured))
        if judged is not None and (_same_file(judged, paced) or _might_wrap_gh_paced(judged)):
            raise GhResolveError(
                f"{REAL_GH_VARIABLE} names gh-paced itself or a file that might wrap "
                "it (a hardlink counts, since identity is device and inode), and "
                "pacing a wrapper again proves one account outside while the inner "
                "one proves another; point it at the real GitHub CLI or unset it"
            )
        return configured
    for directory in env.get("PATH", "").split(os.pathsep):
        if not directory:
            continue
        resolved = _canonical(Path(directory) / "gh")
        if resolved is None or _same_file(resolved, paced) or _might_wrap_gh_paced(resolved):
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
    override = _trim(_variable(environment, OVERRIDE_VARIABLE))
    if override:
        try:
            command = shlex.split(override)
        except ValueError as error:
            # Callers catch GhResolveError, and shlex leaking its own
            # ValueError for an unbalanced quote crashed them instead.
            raise GhResolveError(
                f"{OVERRIDE_VARIABLE} isn't a shell word list ({error}); fix its "
                "quoting or unset it"
            ) from error
        if not command or not command[0]:
            raise GhResolveError(f"{OVERRIDE_VARIABLE} names no command")
        # The choice wins outright — no wrapper shape, account or host
        # gets a say — but the file naming still has to be honest. Only
        # the first word is the program this code spawns, and it resolves
        # against the PATH of the environment handed in, so GhCommand
        # doesn't read the process PATH for it a second time. Quoting has
        # already done its work by then (``"my gh"`` is one bare name with
        # a space in it), and with no shell in sight an env-style
        # ``FOO=1 gh`` looks for a program called ``FOO=1`` rather than
        # treating the assignment as one. Everything after the first word
        # belongs to that program: ``env FOO=1 gh`` and ``bash -c ...``
        # search PATH again on their own terms, exactly as a wrapper
        # script's insides do.
        try:
            command[0] = _program_on_path(command[0], environment, canonical=True)
        except GhResolveError as error:
            raise GhResolveError(f"{OVERRIDE_VARIABLE}: {error}") from error
        return GhCommand(command)
    account = _trim(_variable(environment, ACCOUNT_VARIABLE))

    checkout = root if root is not None else (source_root() if use_source_root else None)
    paced = _built_gh_paced(checkout) if checkout is not None else None
    if paced is None:
        paced = _on_path("gh-paced", environment)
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
        if candidate is not None:
            return GhCommand([str(candidate)])
        # Never a bare "gh": a spawn reads an empty PATH entry as the
        # current directory and an unset PATH as a system default, so the
        # name the resolver judged nothing for would run ./gh or a gh
        # nobody put on PATH.
        raise GhResolveError(
            "no GitHub CLI is available: gh-paced isn't built in this checkout or "
            "installed in a nonempty PATH entry, and no nonempty PATH entry holds "
            f"a gh this user can execute; install one or set {OVERRIDE_VARIABLE} "
            "to an explicit command. A bare gh isn't returned, because a spawn "
            "would run the current directory's"
        )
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
    "program_on_path",
    "resolve_gh",
    "source_root",
]
