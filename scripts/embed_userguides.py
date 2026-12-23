#!/usr/bin/env python3
"""Render and link standalone package documentation from shared sources.

Each tool keeps language-neutral prose in ``common/docs/<tool>/*.template.md``
and distribution-specific prose in ``common/docs/<tool>/fragments/<language>/``.
Rendered README and user-guide files live under ``common/docs``. CLI-first tools
may instead keep their authoritative assets in the owning package. Package trees
link to those committed artifacts; package builders dereference the links so
installed wheels and crates remain self-contained.  Edit templates, fragments,
or a single-language source document, then run this script.

The text report is the shape callers already read, so it doesn't move.
``--json`` names the answer ``embed-userguides/v1`` instead, stale documents
and violations included, and it answers a refusal with one
``embed-userguides-error/v1`` document carrying the same words stderr got.
Generation judges the whole tree before it writes any of it. The sources,
the link targets, every ancestor below the repository root and every
destination's shape all have to stand first, because a destination that
was a symlink used to be written through -- the file it pointed at took
the render, and the check stayed red forever -- while a FIFO hung the run
and a directory in the last link's place left the other eighty paths
refreshed behind one bare error. Writes land by rename now, so a rendered
document hard-linked to its own template can't take the template with it,
and a finished refresh has to pass its own check before it claims success.
One guard around the whole run answers an interrupt wherever it lands,
because the run records its current destination, staging name and created
directories before the syscalls that make them matter and then judges the
tree; an output that may already have begun doesn't earn a second document.

Usage:
  python3 scripts/embed_userguides.py
  python3 scripts/embed_userguides.py --check
  python3 scripts/embed_userguides.py --check --json
"""

from __future__ import annotations

import argparse
import errno
import fcntl
import json
import os
import re
import secrets
import stat
import sys
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn, TextIO

REPO_ROOT = Path(__file__).resolve().parent.parent
PLACEHOLDER = "{{DISTRIBUTION}}"
UNEXPANDED_TEMPLATE = re.compile(r"\{\{|\}\}")
MAX_REFUSAL = 2000


class _PartialRefresh(Exception):
    """A refresh that stopped partway, with the paths it already wrote.

    The preflight is what keeps this rare rather than routine, but a disk
    can still fill and a directory can still lose a permission between
    the two reads. The report names the written paths either way, since
    an error that hid them would leave the operator guessing how much of
    the tree moved.
    """

    def __init__(self, message: str, written: list[str],
                 directories: list[str] | None = None,
                 staging: str | None = None,
                 unjudged: list[str] | None = None) -> None:
        super().__init__(message)
        self.written = list(written)
        self.directories = list(directories or [])
        self.staging = staging
        self.unjudged = list(unjudged or [])


@dataclass
class _Run:
    """What one run has done, as it goes, for whoever has to report it.

    A signal arrives between bytecodes, so no single line can be the
    place the accounting happens: a rename can return and the interrupt
    land before the next line records it. The run therefore records the
    current destination, its staging name and each directory *before*
    the syscall that makes them matter, and every exit -- success, a
    failure, an interrupt in the report itself -- settles the state by
    judging the tree. ``stdout_started`` is the other half, since an
    output that may already have begun doesn't earn a second document
    glued to the first.
    """

    as_json: bool = False
    written: list[str] = field(default_factory=list)
    directories: list[str] = field(default_factory=list)
    known_directories: set[str] = field(default_factory=set)
    unjudged: list[str] = field(default_factory=list)
    current: str | None = None
    fill: bytes | str | None = None
    staging: str | None = None
    staging_left: str | None = None
    staging_fd: int | None = None
    writing: bool = False
    stdout_started: bool = False
    interrupted: bool = False
    output: str = "the report"
    reporting: str | None = None


_RUN: _Run | None = None


def _run() -> _Run:
    global _RUN
    if _RUN is None:
        _RUN = _Run()
    return _RUN


def _os_detail(exc: OSError) -> str:
    """An operating system failure without the paths it happened to use.

    Every path this script names itself is relative, while a raw
    ``OSError`` string carries the absolute destination and the random
    staging name into both shapes. The caller names the relative path;
    this keeps only what the system said.
    """
    if exc.strerror:
        return exc.strerror
    if exc.filename or exc.filename2:
        return f"error {exc.errno}" if exc.errno else "an operating system error"
    return str(exc)


def _message(exc: BaseException) -> str:
    if isinstance(exc, OSError) and (exc.filename or exc.filename2):
        return _os_detail(exc)
    return str(exc)


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Only arguments reach here with raw bytes in them, since every path
    this script names is its own, and a byte that isn't UTF-8 arrives
    surrogateescaped, which no strict JSON caller can read back. Literal
    text that already spells one of this helper's escapes gets its
    backslash escaped in turn, so a raw byte and the six characters
    naming it never publish as one argument.
    """
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if 0xD800 <= ord(char) <= 0xDFFF:
            shown.append(f"\\u{ord(char):04x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a word that isn't UTF-8 in the
    literal spelling _shown puts in the document.
    """
    data = text.encode("utf-8", "backslashreplace")
    while data:
        if fd == 1 and _RUN is not None:
            # Before the syscall, because a signal inside it leaves no
            # way to know how much landed. There won't be a second try.
            _RUN.stdout_started = True
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an exit
    the refresh already earned, in either direction. An interrupt still
    propagates, for the guard in main to turn into 130."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    if _RUN is not None:
        _RUN.output = what
    failure = _write(1, text)
    if failure is None:
        return True
    detail = (f"[Errno {failure.errno}] {failure.strerror}"
              if failure.errno is not None and failure.strerror
              else _os_detail(failure))
    _stderr(f"embed_userguides: cannot write {what} to stdout: {detail}\n")
    return False


def _stdout_unavailable() -> bool:
    """A descriptor 1 nobody can receive a verdict on, known up front.

    A broken pipe and a full disk can't be known in advance, and the
    note after the fact is the right answer for those. A closed
    descriptor can, though, and so can one whose access mode isn't
    a writable spelling -- read-only, but also the exotic mode 3
    the kernel accepts and then won't write to. The run asks before
    it does any work, so that caller doesn't get the mutation anyway.
    """
    try:
        os.fstat(1)
        flags = fcntl.fcntl(1, fcntl.F_GETFL)
    except OSError:
        return True
    return flags & os.O_ACCMODE not in (os.O_WRONLY, os.O_RDWR)


def _refusal_text(message: str) -> str:
    """A refusal as every stream carries it: shown once, then bounded,
    so one very long token in a document can't size the report."""
    shown = _shown(message)
    if len(shown) <= MAX_REFUSAL:
        return shown
    cut = MAX_REFUSAL - 3
    # An escape the helper produced doesn't get cut in half, since half
    # of one reads as characters the argument never carried.
    for index in range(max(0, cut - 5), cut):
        if shown[index] == "\\" and re.match(r"\\u[0-9a-fA-F]{4}", shown[index:]) \
                and index + 6 > cut:
            cut = index
            break
    return shown[:cut] + "..."


def _accounting(run: _Run) -> dict[str, object]:
    """The refresh accounting a failure or interrupt carries, where the
    refresh had begun. A refusal at the preflight carries none of it."""
    fields: dict[str, object] = {}
    if run.writing or run.written:
        fields["written"] = list(run.written)
    if run.directories:
        fields["created_directories"] = list(run.directories)
    if run.staging_left:
        fields["staging_file"] = run.staging_left
    if run.unjudged:
        fields["unjudged"] = list(run.unjudged)
    return fields


def _accounting_lines(run: _Run) -> str:
    lines = ""
    if run.written:
        lines += (f"embed_userguides: {len(run.written)} path(s) were already "
                  f"refreshed before it stopped:\n"
                  + "".join(f"  {path}\n" for path in run.written))
    elif run.writing:
        lines += "embed_userguides: no path was refreshed before it stopped\n"
    if run.directories:
        lines += (f"embed_userguides: {len(run.directories)} directory(ies) "
                  f"were created before it stopped:\n"
                  + "".join(f"  {path}\n" for path in run.directories))
    if run.staging_left:
        lines += (f"embed_userguides: a staging file couldn't be removed or confirmed gone: "
                  f"{run.staging_left}\n")
    if run.unjudged:
        lines += ("embed_userguides: whether these path(s) landed couldn't "
                  "be judged:\n"
                  + "".join(f"  {path}\n" for path in run.unjudged))
    return lines


def _error(shown: str, exit_code: int, run: _Run | None = None) -> bool:
    document: dict[str, object] = {
        "schema": "embed-userguides-error/v1",
        "message": shown,
        "exit_code": exit_code,
    }
    if run is not None:
        document.update(_accounting(run))
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool, exit_code: int = 1,
          run: _Run | None = None) -> int:
    run = _run() if run is None else run
    text = _refusal_text(message)
    # Remembered before either stream is touched, so an interrupt
    # inside this report can still say what it was reporting.
    run.reporting = text
    lines = f"embed_userguides: {text}\n" + _accounting_lines(run)
    # Stderr first, and the document last. A signal in either write
    # then leaves the words on at least one stream, and the guard in
    # main won't glue a second document to a partial first one.
    _stderr(lines)
    if as_json:
        return exit_code if _error(text, exit_code, run) else 2
    return exit_code


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        message = _refusal_text(message)
        run = _run()
        run.reporting = message
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        # Argparse only refuses unknown words at the end, so reading the
        # namespace here would let an abbreviation earn a document
        # depending on where the bad word sat. The exact scan covers a
        # line the parser refused; a line it parsed keeps args.json.
        if _json_in_argv(self.words):
            _error(message, 2, run)
        raise SystemExit(2)

TOOLS: tuple[tuple[str, str, str], ...] = (
    ("dagrun", "dagrun", "dagrun"),
    ("tick-hub", "tick_hub", "tick-hub"),
    ("pr-landing-planner", "pr_landing_planner", "pr-landing-planner"),
    ("herdr-run", "herdr_run", "herdr-run"),
)


@dataclass(frozen=True)
class Render:
    """One template/fragment pair and its rendered destination."""

    tool: str
    document: str
    language: str
    destination: str
    exemptions: tuple[str, ...] = ()

    @property
    def template(self) -> str:
        return f"common/docs/{self.tool}/{self.document}.template.md"

    @property
    def fragment(self) -> str:
        return f"common/docs/{self.tool}/fragments/{self.language}/{self.document}.md"


def _renders() -> tuple[Render, ...]:
    # herdr-run's Python distribution intentionally documents `cargo fetch` as an allowlisted
    # TARGET command. That is user-visible subject matter, not a reference to its Rust sibling.
    # Keep the Cargo-only exemption scoped to those two documents; rustc/rustup/crates.io remain
    # forbidden so the exception cannot hide an accidental sibling-implementation reference.
    rendered: list[Render] = []
    for tool, py_package, rust_crate in TOOLS:
        rendered.extend(
            (
                Render(
                    tool,
                    "README",
                    "python",
                    f"common/docs/{tool}/rendered/python/README.md",
                    ("target Cargo command",) if tool == "herdr-run" else (),
                ),
                Render(
                    tool,
                    "USER_GUIDE",
                    "python",
                    f"common/docs/{tool}/rendered/python/USER_GUIDE.md",
                    ("target Cargo command",) if tool == "herdr-run" else (),
                ),
                Render(
                    tool,
                    "README",
                    "rust",
                    f"common/docs/{tool}/rendered/rust/README.md",
                ),
                Render(
                    tool,
                    "USER_GUIDE",
                    "rust",
                    f"common/docs/{tool}/rendered/rust/USER_GUIDE.md",
                    # Catalog wrappers run under python3; that's a declared
                    # runtime dependency, not a sibling reference.
                    ("other implementation language",) if tool == "tick-hub" else (),
                ),
            )
        )
    return tuple(rendered)


RENDERS = _renders()

# These checks apply to installed-package documentation, not the suite README.
# Platform dependencies such as Git, GitHub, Graphviz, and systemd are valid to
# document; names of this source suite and unrelated products are not.
COMMON_FORBIDDEN: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("suite name", re.compile(r"agent-utils", re.IGNORECASE)),
    ("unrelated project", re.compile(r"\b(?:DeepScry|Hermit)\b", re.IGNORECASE)),
    ("source-tree docs path", re.compile(r"common/docs/", re.IGNORECASE)),
    ("source-tree script", re.compile(r"scripts/embed_userguides\.py", re.IGNORECASE)),
    ("internal incident identifier", re.compile(r"\bds-[a-z0-9]+\b", re.IGNORECASE)),
    (
        "development-history language",
        re.compile(
            r"\b(?:prototype|roadmap|formerly|previously|planned|not yet|legacy|historical|"
            r"predates?|follow-on|stub)\b",
            re.IGNORECASE,
        ),
    ),
    (
        "implementation-provenance language",
        re.compile(
            r"\b(?:ported|parity|cross-language|both builds?)\b|"
            r"\b(?:direct|generic|typed)?\s*port of\b",
            re.IGNORECASE,
        ),
    ),
)

LANGUAGE_FORBIDDEN: dict[str, tuple[tuple[str, re.Pattern[str]], ...]] = {
    "python": (
        ("other implementation language", re.compile(r"\bRust\b", re.IGNORECASE)),
        ("target Cargo command", re.compile(r"\bCargo\b", re.IGNORECASE)),
        (
            "other toolchain",
            re.compile(r"\b(?:rustc|rustup)\b|crates\.io", re.IGNORECASE),
        ),
        ("other source-tree path", re.compile(r"(?:^|[ (`])rs/", re.MULTILINE)),
    ),
    "rust": (
        (
            "other implementation language",
            re.compile(r"\bpython(?:[0-9]+(?:\.[0-9]+)*)?\b", re.IGNORECASE),
        ),
        ("other package manager", re.compile(r"\bpip\b|PyPI", re.IGNORECASE)),
        ("other source-tree path", re.compile(r"(?:^|[ (`])py/", re.MULTILINE)),
    ),
}


@dataclass(frozen=True)
class StandaloneDocument:
    """One authoritative single-language document that must remain standalone."""

    tool: str
    document: str
    language: str
    source: str
    #: Forbidden-pattern descriptions that do not apply to this document, each with a reason.
    #: The language rules assume a tool's docs only ever mention a foreign toolchain by accident,
    #: which is false when that toolchain is the tool's SUBJECT MATTER. Exemptions are per-document
    #: and named, so waiving a rule stays visible instead of becoming a hole in the rule itself.
    exemptions: tuple[str, ...] = ()


@dataclass(frozen=True)
class PackageLink:
    """One repository symlink from a package tree to an authoritative file."""

    destination: str
    target: str

    @property
    def relative_target(self) -> str:
        return os.path.relpath(self.target, start=str(Path(self.destination).parent))


STANDALONE_DOCUMENTS: tuple[StandaloneDocument, ...] = (
    StandaloneDocument(
        tool="agent-queue",
        document="README",
        language="rust",
        source="common/docs/agent-queue/README.md",
    ),
    StandaloneDocument(
        tool="term-backend",
        document="README",
        language="rust",
        source="common/docs/term-backend/README.md",
    ),
    StandaloneDocument(
        tool="agent-harness",
        document="README",
        language="rust",
        source="common/docs/agent-harness/README.md",
    ),
    StandaloneDocument(
        tool="chat-subscription",
        document="README",
        language="rust",
        source="common/docs/chat-subscription/README.md",
    ),
    StandaloneDocument(
        tool="chat-subscription-plugin",
        document="README",
        language="rust",
        source="common/docs/chat-subscription-plugin/README.md",
    ),
    # agentctl keeps its operator reference as package-owned CLI assets. The
    # shared core guide is checked under both language rules; Chat is an extension.
    *(StandaloneDocument(tool="agentctl", document=document, language=language,
        source=f"py/agentctl/{document}.md",
        # This shared guide must identify which distribution supplies each
        # capability; implementation names are its explicit subject matter.
        exemptions=("other implementation language",) if document == "USER_GUIDE" else ())
      for document in ("README", "USER_GUIDE", "QUICKSTART") for language in ("python", "rust")),
    StandaloneDocument(tool="agentctl", document="CHAT_USER_GUIDE", language="python",
        source="py/agentctl/CHAT_USER_GUIDE.md"),
    # The quickstart is shared byte-for-byte by both herdr-run packages, so it is linted under
    # both rule sets and must name neither edition's toolchain.
    StandaloneDocument(
        tool="herdr-run",
        document="QUICKSTART",
        language="python",
        source="common/docs/herdr-run/QUICKSTART.md",
    ),
    StandaloneDocument(
        tool="herdr-run",
        document="QUICKSTART",
        language="rust",
        source="common/docs/herdr-run/QUICKSTART.md",
    ),
    # The generated `.herdr-run.yaml` is shared byte-for-byte by both herdr-run packages, so it
    # is linted under both rule sets. It documents `cargo` as an allowlisted TARGET program, which
    # is subject matter rather than a reference to a sibling implementation.
    StandaloneDocument(
        tool="herdr-run",
        document="CONFIG_TEMPLATE",
        language="python",
        source="common/docs/herdr-run/CONFIG_TEMPLATE.yaml",
        exemptions=("target Cargo command",),
    ),
    StandaloneDocument(
        tool="herdr-run",
        document="CONFIG_TEMPLATE",
        language="rust",
        source="common/docs/herdr-run/CONFIG_TEMPLATE.yaml",
    ),
    StandaloneDocument(
        tool="wrkviz",
        document="README",
        language="python",
        source="common/docs/wrkviz/README.md",
    ),
    StandaloneDocument(
        tool="wrkviz",
        document="USER_GUIDE",
        language="python",
        source="common/docs/wrkviz/USER_GUIDE.md",
    ),
    StandaloneDocument(
        tool="wrkslots",
        document="README",
        language="python",
        source="common/docs/wrkslots/README.md",
        # `validate-cargo-*` is a managed directory spelling in wrkslots' public
        # lifecycle contract, not a command for another implementation language.
        exemptions=("target Cargo command",),
    ),
    StandaloneDocument(
        tool="wrkslots",
        document="USER_GUIDE",
        language="python",
        source="common/docs/wrkslots/USER_GUIDE.md",
        exemptions=("target Cargo command",),
    ),
    StandaloneDocument(
        tool="parallel-experiment-runner",
        document="README",
        language="python",
        source="common/docs/parallel-experiment-runner/README.md",
        exemptions=("sibling package",),
    ),
    StandaloneDocument(
        tool="parallel-experiment-runner",
        document="USER_GUIDE",
        language="python",
        source="common/docs/parallel-experiment-runner/USER_GUIDE.md",
        exemptions=("sibling package",),
    ),
    StandaloneDocument(
        tool="run-agent-prompt",
        document="README",
        language="python",
        source="common/docs/run-agent-prompt/README.md",
    ),
    StandaloneDocument(
        tool="run-agent-prompt",
        document="USER_GUIDE",
        language="python",
        source="common/docs/run-agent-prompt/USER_GUIDE.md",
    ),
    StandaloneDocument(
        tool="run-agent-prompt",
        document="QUICKSTART",
        language="python",
        source="common/docs/run-agent-prompt/QUICKSTART.md",
    ),
    StandaloneDocument(
        tool="agent-scratch",
        document="README",
        language="python",
        source="common/docs/agent-scratch/README.md",
        # agentctl is the warning transport this tool must name.
        exemptions=("sibling package",),
    ),
    StandaloneDocument(
        tool="agent-scratch",
        document="USER_GUIDE",
        language="python",
        source="common/docs/agent-scratch/USER_GUIDE.md",
        # agentctl is the warning transport this tool must name.
        exemptions=("sibling package",),
    ),
    StandaloneDocument(
        tool="agent-scratch",
        document="QUICKSTART",
        language="python",
        source="common/docs/agent-scratch/QUICKSTART.md",
        # agentctl is the warning transport this tool must name.
        exemptions=("sibling package",),
    ),
)


def _package_links() -> tuple[PackageLink, ...]:
    links: list[PackageLink] = []
    for tool, py_package, rust_crate in TOOLS:
        links.extend(
            (
                PackageLink(
                    f"py/{py_package}/README.md",
                    f"common/docs/{tool}/rendered/python/README.md",
                ),
                PackageLink(
                    f"py/{py_package}/USER_GUIDE.md",
                    f"common/docs/{tool}/rendered/python/USER_GUIDE.md",
                ),
                PackageLink(
                    f"rs/{rust_crate}/README.md",
                    f"common/docs/{tool}/rendered/rust/README.md",
                ),
                PackageLink(
                    f"rs/{rust_crate}/src/embedded_userguide.md",
                    f"common/docs/{tool}/rendered/rust/USER_GUIDE.md",
                ),
                PackageLink(f"py/{py_package}/LICENSE", "LICENSE"),
                PackageLink(f"rs/{rust_crate}/LICENSE", "LICENSE"),
            )
        )
    links.extend(
        (
            PackageLink("rs/agent-queue/README.md", "common/docs/agent-queue/README.md"),
            PackageLink("rs/agent-queue/LICENSE", "LICENSE"),
            PackageLink(
                "rs/term-backend/README.md",
                "common/docs/term-backend/README.md",
            ),
            PackageLink("rs/term-backend/LICENSE", "LICENSE"),
            PackageLink(
                "rs/agent-harness/README.md",
                "common/docs/agent-harness/README.md",
            ),
            PackageLink("rs/agent-harness/LICENSE", "LICENSE"),
            PackageLink(
                "rs/chat-subscription/README.md",
                "common/docs/chat-subscription/README.md",
            ),
            PackageLink("rs/chat-subscription/LICENSE", "LICENSE"),
            PackageLink(
                "rs/chat-subscription-plugin/README.md",
                "common/docs/chat-subscription-plugin/README.md",
            ),
            PackageLink("rs/chat-subscription-plugin/LICENSE", "LICENSE"),
            PackageLink("py/agentctl/LICENSE", "LICENSE"),
            PackageLink("py/agentctl/AGENT_USER_GUIDE.md", "py/agentctl/USER_GUIDE.md"),
            PackageLink("py/agentctl/FOREIGN_USER_GUIDE.md", "py/agentctl/USER_GUIDE.md"),
            PackageLink("py/agentctl/AGENTCTL_SKILL.md", "skills/agentctl/SKILL.md"),
            PackageLink("rs/agentctl/LICENSE", "LICENSE"),
            PackageLink("rs/agentctl/README.md", "py/agentctl/README.md"),
            PackageLink("rs/agentctl/src/embedded_userguide.md", "py/agentctl/USER_GUIDE.md"),
            PackageLink("rs/agentctl/src/embedded_agent_userguide.md", "py/agentctl/USER_GUIDE.md"),
            PackageLink("rs/agentctl/src/embedded_quickstart.md", "py/agentctl/QUICKSTART.md"),
            PackageLink("rs/agentctl/src/embedded_agentctl_skill.md", "skills/agentctl/SKILL.md"),
            PackageLink(
                "rs/herdr-run/src/config_template.yaml",
                "common/docs/herdr-run/CONFIG_TEMPLATE.yaml",
            ),
            PackageLink(
                "py/herdr_run/config_template.yaml",
                "common/docs/herdr-run/CONFIG_TEMPLATE.yaml",
            ),
            PackageLink(
                "rs/herdr-run/src/embedded_quickstart.md",
                "common/docs/herdr-run/QUICKSTART.md",
            ),
            PackageLink(
                "py/herdr_run/QUICKSTART.md",
                "common/docs/herdr-run/QUICKSTART.md",
            ),
            PackageLink(
                "py/wrkviz/README.md",
                "common/docs/wrkviz/README.md",
            ),
            PackageLink(
                "py/wrkviz/USER_GUIDE.md",
                "common/docs/wrkviz/USER_GUIDE.md",
            ),
            PackageLink("py/wrkviz/LICENSE", "LICENSE"),
            PackageLink(
                "py/wrkslots/README.md",
                "common/docs/wrkslots/README.md",
            ),
            PackageLink(
                "py/wrkslots/USER_GUIDE.md",
                "common/docs/wrkslots/USER_GUIDE.md",
            ),
            PackageLink("py/wrkslots/LICENSE", "LICENSE"),
            PackageLink(
                "py/parallel_experiment_runner/README.md",
                "common/docs/parallel-experiment-runner/README.md",
            ),
            PackageLink(
                "py/parallel_experiment_runner/USER_GUIDE.md",
                "common/docs/parallel-experiment-runner/USER_GUIDE.md",
            ),
            PackageLink("py/parallel_experiment_runner/LICENSE", "LICENSE"),
            PackageLink(
                "py/run_agent_prompt/README.md",
                "common/docs/run-agent-prompt/README.md",
            ),
            PackageLink(
                "py/run_agent_prompt/USER_GUIDE.md",
                "common/docs/run-agent-prompt/USER_GUIDE.md",
            ),
            PackageLink(
                "py/run_agent_prompt/QUICKSTART.md",
                "common/docs/run-agent-prompt/QUICKSTART.md",
            ),
            PackageLink("py/run_agent_prompt/LICENSE", "LICENSE"),
            PackageLink(
                "py/agent_scratch/README.md",
                "common/docs/agent-scratch/README.md",
            ),
            PackageLink(
                "py/agent_scratch/USER_GUIDE.md",
                "common/docs/agent-scratch/USER_GUIDE.md",
            ),
            PackageLink(
                "py/agent_scratch/QUICKSTART.md",
                "common/docs/agent-scratch/QUICKSTART.md",
            ),
            PackageLink("py/agent_scratch/LICENSE", "LICENSE"),
        )
    )
    return tuple(links)


PACKAGE_LINKS = _package_links()


def _token(text: str) -> str:
    """One matched token in quotes, bounded: an incident identifier can
    be as long as the document that carries it."""
    return repr(text if len(text) <= 120 else text[:117] + "...")


def _all_paths() -> list[str]:
    """Every path a check or a refresh reads or writes."""
    return ([item.template for item in RENDERS]
            + [item.fragment for item in RENDERS]
            + [item.destination for item in RENDERS]
            + [item.source for item in STANDALONE_DOCUMENTS]
            + [item.destination for item in PACKAGE_LINKS]
            + [item.target for item in PACKAGE_LINKS])


def _judge_ancestors(paths: Sequence[str], *, before_writing: bool = True,
                     unreadable: list[str] | None = None) -> None:
    """Refuse an ancestor below the root that isn't a plain directory.

    A rendered directory that was a symlink used to take the whole
    refresh outside the repository, and the check then passed over the
    outside tree as though it were this one. A missing ancestor is fine,
    since generation creates it; an existing one has to be a directory
    in its own right. The root itself isn't judged, because the script
    resolves it and a checkout may legitimately be reached through a
    link.

    Only a judgement before the writing may claim nothing was written,
    since one beside a later publish doesn't know that. The check also
    hands in a list for ancestors it can't even judge -- a parent
    without execute permission -- because the destinations below one
    are unjudged rather than a reason to lose the rest of the report.
    Generation passes no list, and it refuses there, since it can't
    judge what it would replace.
    """
    claim = "; nothing was written" if before_writing else ""
    names: set[str] = set()
    for relative in paths:
        parent = Path(relative).parent
        while str(parent) != ".":
            names.add(parent.as_posix())
            parent = parent.parent
    # Shallow first, so a file standing where a directory belongs is
    # the refusal, rather than a "not a directory" about its children.
    for name in sorted(names, key=lambda name: (name.count("/"), name)):
        _judge_directory(name, claim, unreadable)


def _judge_directory(name: str, claim: str = "",
                     unreadable: list[str] | None = None) -> None:
    """One ancestor below the root, on the terms _judge_ancestors sets.

    It stands alone because the mkdir loop needs exactly this much
    between a directory returning and its chmod. Judging the whole
    destination there would ask about a child below a directory a
    restrictive umask just made unsearchable, while judging nothing
    would let a swapped symlink take the chmod outside.
    """
    try:
        found = os.lstat(REPO_ROOT / name)
    except FileNotFoundError:
        return
    except OSError as exc:
        if unreadable is not None and exc.errno in (errno.EACCES, errno.EPERM):
            unreadable.append(name)
            return
        raise OSError(f"cannot judge {name}: {_os_detail(exc)}") from exc
    if stat.S_ISLNK(found.st_mode):
        raise ValueError(
            f"{name} is a symlink, so the documents below it "
            f"wouldn't be this repository's{claim}")
    if not stat.S_ISDIR(found.st_mode):
        raise ValueError(
            f"{name} is not a directory, so nothing below it can "
            f"stand{claim}")


def _regular_bytes(path: Path, *, follow: bool) -> bytes | None:
    """A regular file's bytes, or None where no regular file stands.

    The open doesn't block and the descriptor is judged after it, so a
    FIFO that arrived between the caller's lstat and this open can't
    hang the run the way a plain read did.
    """
    flags = os.O_RDONLY | os.O_NONBLOCK | (0 if follow else os.O_NOFOLLOW)
    try:
        fd = os.open(path, flags)
    except OSError as exc:
        # No file, a directory, a link this read won't follow and a
        # dangling one are all "no regular file here"; a permission
        # refusal isn't, since the bytes exist and matter.
        if exc.errno in (errno.ENOENT, errno.EISDIR, errno.ENOTDIR, errno.ELOOP, errno.ENXIO):
            return None
        raise
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return None
        chunks: list[bytes] = []
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                return b"".join(chunks)
            chunks.append(chunk)
    finally:
        os.close(fd)


def _read(relative: str) -> str:
    try:
        data = _regular_bytes(REPO_ROOT / relative, follow=True)
    except OSError as exc:
        raise OSError(f"cannot read {relative}: {_os_detail(exc)}") from exc
    if data is None:
        raise FileNotFoundError(f"documentation file missing: {relative}")
    try:
        return data.decode("utf-8")
    except UnicodeError as exc:
        raise ValueError(f"{relative} is not UTF-8: {exc}") from exc


def _regular_file(relative: str) -> bool:
    """Whether a regular file stands there, named where it can't be judged.

    ``is_file`` raises where a parent has lost execute permission, and
    the raw error's filename is absolute, so stripping it downstream
    used to leave a bare "Permission denied" about no source at all.
    The script names the relative path here, the way every other
    judgement does.
    """
    try:
        return (REPO_ROOT / relative).is_file()
    except OSError as exc:
        raise OSError(f"cannot judge {relative}: {_os_detail(exc)}") from exc


def _render(item: Render) -> str:
    if not _regular_file(item.template):
        raise FileNotFoundError(f"documentation template missing: {item.template}")
    if not _regular_file(item.fragment):
        raise FileNotFoundError(f"documentation fragment missing: {item.fragment}")

    template = _read(item.template)
    count = template.count(PLACEHOLDER)
    if count != 1:
        raise ValueError(f"{item.template}: expected exactly one {PLACEHOLDER}, found {count}")
    fragment = _read(item.fragment).strip()
    return template.replace(PLACEHOLDER, fragment).rstrip() + "\n"


def _lint(item: Render | StandaloneDocument, text: str) -> list[str]:
    errors: list[str] = []
    template_match = UNEXPANDED_TEMPLATE.search(text)
    if template_match is not None:
        line = text.count("\n", 0, template_match.start()) + 1
        errors.append(f"unexpanded template syntax at line {line}")
    exemptions = getattr(item, "exemptions", ())
    language_text = text
    if item.language == "python" and item.tool == "dagrun":
        for value in ("cargo-build", "cargo-test", "cargo-nextest"):
            language_text = language_text.replace(value, " " * len(value))
    if item.tool == "run-agent-prompt":
        # The default config path is part of this command's standalone
        # interface; exempt that exact path, not other suite references.
        for value in (
            "~/.config/agent-utils/run-agent-prompt.toml",
            "agent-utils/run-agent-prompt.toml",
        ):
            language_text = language_text.replace(value, " " * len(value))
    for description, pattern in COMMON_FORBIDDEN + LANGUAGE_FORBIDDEN[item.language]:
        if description in exemptions:
            continue
        match = pattern.search(language_text)
        if match is not None:
            line = text.count("\n", 0, match.start()) + 1
            errors.append(f"{description} at line {line}: {_token(match.group(0))}")
    for tool, py_package, rust_crate in TOOLS:
        if "sibling package" in exemptions:
            break
        if tool == item.tool:
            continue
        sibling = re.compile(
            rf"(?:{re.escape(tool)}|{re.escape(py_package)}|{re.escape(rust_crate)})",
            re.IGNORECASE,
        )
        match = sibling.search(text)
        if match is not None:
            line = text.count("\n", 0, match.start()) + 1
            errors.append(f"sibling package at line {line}: {_token(match.group(0))}")
    return errors


def _expected() -> tuple[tuple[Render, str], ...]:
    expected: list[tuple[Render, str]] = []
    for item in RENDERS:
        text = _render(item)
        errors = _lint(item, text)
        if errors:
            details = "\n".join(f"  - {error}" for error in errors)
            raise ValueError(f"{item.template} + {item.fragment} is not standalone:\n{details}")
        expected.append((item, text))
    return tuple(expected)


def _standalone_expected() -> tuple[tuple[StandaloneDocument, str], ...]:
    expected: list[tuple[StandaloneDocument, str]] = []
    for item in STANDALONE_DOCUMENTS:
        if not _regular_file(item.source):
            raise FileNotFoundError(f"documentation source missing: {item.source}")
        text = _read(item.source)
        errors = _lint(item, text)
        if errors:
            details = "\n".join(f"  - {error}" for error in errors)
            raise ValueError(f"{item.source} is not standalone:\n{details}")
        expected.append((item, text))
    return tuple(expected)


def _shape(relative: str) -> str:
    """What stands at one destination, without following anything."""
    try:
        found = os.lstat(REPO_ROOT / relative)
    except FileNotFoundError:
        return "absent"
    except OSError as exc:
        raise OSError(f"cannot judge {relative}: {_os_detail(exc)}") from exc
    if stat.S_ISREG(found.st_mode):
        return "regular"
    if stat.S_ISLNK(found.st_mode):
        return "link"
    if stat.S_ISDIR(found.st_mode):
        return "directory"
    return "special"


def _rendered_current(item: Render, wanted: str) -> bool:
    try:
        data = _regular_bytes(REPO_ROOT / item.destination, follow=False)
    except OSError as exc:
        raise OSError(
            f"cannot read {item.destination}: {_os_detail(exc)}") from exc
    return data is not None and data == wanted.encode("utf-8")


def _link_current_text(item: PackageLink) -> bool:
    """Whether the link itself already says the right thing.

    The target may be a render this same refresh hasn't written yet, so
    target existence isn't part of whether the link needs replacing;
    _link_is_current is the stricter question the check asks.
    """
    destination = REPO_ROOT / item.destination
    try:
        return destination.is_symlink() and os.readlink(destination) == item.relative_target
    except OSError as exc:
        raise OSError(
            f"cannot judge {item.destination}: {_os_detail(exc)}") from exc


def _judge_destination(relative: str, kind: str) -> None:
    shape = _shape(relative)
    if shape == "directory":
        raise IsADirectoryError(
            f"{kind} destination is a directory: {relative}; nothing was written")
    if shape == "special":
        raise ValueError(
            f"{kind} destination is not a regular file or a symlink: "
            f"{relative}; nothing was written")


def _judge_writable(relative: str) -> None:
    """The nearest existing ancestor has to take the write.

    A read-only directory in the last link's parent used to stop the
    refresh with sixty-one links already made, which is exactly the
    partial tree the preflight exists to prevent.
    """
    parent = Path(relative).parent
    while str(parent) != ".":
        try:
            standing = (REPO_ROOT / parent).exists()
        except OSError as exc:
            raise OSError(
                f"cannot judge {parent.as_posix()}: {_os_detail(exc)}") from exc
        if standing:
            break
        parent = parent.parent
    where = REPO_ROOT if str(parent) == "." else REPO_ROOT / parent
    if not os.access(where, os.W_OK | os.X_OK):
        name = "the repository root" if str(parent) == "." else parent.as_posix()
        raise PermissionError(
            f"{name} isn't writable, so {relative} can't be refreshed; "
            f"nothing was written")


def _preflight(rendered: tuple[tuple[Render, str], ...]) -> tuple[list[str], list[str]]:
    """Judge every destination, and name the ones that need a write.

    Nothing here writes. A link whose target this refresh won't produce
    has to point at a regular file that already stands, because linking
    to a missing LICENSE used to report eighty-one paths refreshed, a
    check that stayed red, and a second refresh of zero.
    """
    produced = {item.destination for item, _text in rendered}
    for link in PACKAGE_LINKS:
        if link.target not in produced and not _regular_file(link.target):
            raise FileNotFoundError(
                f"package link target missing or not a regular file: "
                f"{link.target} (for {link.destination}); nothing was written")
    documents: list[str] = []
    for item, wanted in rendered:
        _judge_destination(item.destination, "rendered document")
        if not _rendered_current(item, wanted):
            _judge_writable(item.destination)
            documents.append(item.destination)
    links: list[str] = []
    for link in PACKAGE_LINKS:
        _judge_destination(link.destination, "package link")
        if not _link_current_text(link):
            _judge_writable(link.destination)
            links.append(link.destination)
    return documents, links


def _make_directories(run: _Run, relative: str) -> None:
    """The destination's directories, judged before and after each one.

    Judging first is what keeps a swapped ancestor honest: the mkdir
    used to create the missing child outside the repository through a
    symlink that arrived after the preflight, and only then did the run
    refuse. The judgement belongs before *each* directory, though, and
    again on the directory itself before its chmod, because a swap in
    the instant a mkdir returns is still a window the run can close by
    looking -- only the instant before the rename stays accepted.

    Each directory the run creates then gets an explicit 0755, rather
    than whatever a restrictive umask left it. A umask judgement in
    the preflight would have refused environments the script can
    perfectly well work in, and it's 0755 because that's what the
    ordinary tree already has, beside documents the script already
    makes 0644 -- a private directory around a world-readable document
    wouldn't be privacy, just a surprise. That mode is the whole
    decision, so a setgid, group-writable parent doesn't pass either
    bit down: these are ordinary tracked documents, and git doesn't
    record a directory's mode. Directories that already stand keep
    the mode they stand with, another actor's included.
    """
    _judge_ancestors([relative], before_writing=False)
    names: list[str] = []
    parent = Path(relative).parent
    while str(parent) != ".":
        names.append(parent.as_posix())
        parent = parent.parent
    for name in reversed(names):
        _judge_ancestors([relative], before_writing=False)
        try:
            os.lstat(REPO_ROOT / name)
            continue
        except FileNotFoundError:
            pass
        except OSError as exc:
            raise OSError(f"cannot judge {name}: {_os_detail(exc)}") from exc
        # Recorded before the mkdir, so a signal on either side of it
        # leaves the settle step a name to judge rather than a guess.
        # An ordinary refusal is different, because it's knowledge:
        # a failed mkdir didn't make the directory, however well a
        # moved permission hides the name from the settle step, so
        # only an interrupt leaves the name there. A name an earlier
        # publish already earned isn't this attempt's to take back.
        recorded = name not in run.directories
        if recorded:
            run.directories.append(name)
        try:
            os.mkdir(REPO_ROOT / name, 0o755)
        except FileExistsError:
            # Something else made it between the judgement and here.
            # It isn't this run's to claim, and judging it now is what
            # says whether anything may be built below it.
            if recorded:
                run.directories.remove(name)
            _judge_directory(name)
            continue
        except OSError as exc:
            if recorded:
                run.directories.remove(name)
            raise OSError(
                f"cannot create directory {name}: {_os_detail(exc)}") from exc
        run.known_directories.add(name)
        _judge_directory(name)
        try:
            os.chmod(REPO_ROOT / name, 0o755)
        except OSError as exc:
            raise OSError(
                f"cannot set the mode of directory {name}: "
                f"{_os_detail(exc)}") from exc
    _judge_ancestors([relative], before_writing=False)


def _stage(run: _Run, relative: str) -> Path:
    """One fresh staging file in the destination's own directory.

    The run picks the name and records it before the open, where
    ``mkstemp`` chose one the run only learned afterwards, so an
    interrupt on the next line left a staging file nobody could name.
    The descriptor stays open for the caller to write through, too,
    since reopening by name gave the file's mode -- and a restrictive
    umask -- a vote on whether an ordinary refresh could proceed.
    """
    for _attempt in range(100):
        candidate = (Path(relative).parent
                     / f".{Path(relative).name}.{secrets.token_hex(6)}.tmp"
                     ).as_posix()
        if os.path.lexists(REPO_ROOT / candidate):
            continue
        run.staging = candidate
        run.staging_left = None
        try:
            run.staging_fd = os.open(
                REPO_ROOT / candidate,
                os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        except FileExistsError:
            run.staging = None
            continue
        except OSError:
            # The open refused, so it made nothing. Leaving the name
            # for the settle step would let a parent that lost execute
            # permission turn "can't confirm" into a staging file
            # that never existed; only an interrupt keeps the hedge.
            run.staging = None
            raise
        return REPO_ROOT / candidate
    raise OSError("no free staging name beside it")


def _publish(relative: str, fill: bytes | str) -> None:
    """Land one destination by rename, inside its own directory.

    Rename is what makes a symlink destination safe -- the link goes,
    not the file it named -- and it's what keeps a hard-linked template
    whole, since the render gets an inode of its own. Nothing here
    records success, though: settling the run judges the destination
    afterwards, which is true on either side of any syscall a signal
    chooses, and cleanup there is best effort beside the original
    failure rather than a second error that replaces it.
    """
    run = _run()
    if run.current is None:
        run.current = relative
        run.fill = fill
    destination = REPO_ROOT / relative
    try:
        _make_directories(run, relative)
        try:
            staging = _stage(run, relative)
            fd = run.staging_fd
            assert fd is not None
            if isinstance(fill, bytes):
                try:
                    found = os.lstat(destination)
                    # Permission bits alone. Generated prose doesn't need
                    # setuid, setgid or sticky, and a plain write wouldn't
                    # have kept them either.
                    mode = (stat.S_IMODE(found.st_mode) & 0o777
                            if stat.S_ISREG(found.st_mode) else None)
                except FileNotFoundError:
                    mode = None
                data = fill
                while data:
                    count = os.write(fd, data)
                    if count <= 0:
                        raise OSError("the write made no progress")
                    data = data[count:]
                # A generated document is an ordinary tracked file, and 0644
                # is what git records for one that isn't executable.
                os.fchmod(fd, 0o644 if mode is None else mode)
                os.close(fd)
                run.staging_fd = None
            else:
                os.close(fd)
                run.staging_fd = None
                candidate = run.staging
                try:
                    os.unlink(staging)
                except FileNotFoundError:
                    run.staging = None
                    raise
                # The name is known absent here, and it's recorded
                # again before the symlink that may remake it. A
                # refused symlink therefore names no staging file,
                # while a signal inside either syscall still leaves
                # the settle step its hedge.
                run.staging = None
                run.staging = candidate
                try:
                    os.symlink(fill, staging)
                except OSError:
                    run.staging = None
                    raise
            os.replace(staging, destination)
        except OSError as exc:
            raise OSError(
                f"cannot refresh {relative}: {_os_detail(exc)}") from exc
    except BaseException:
        _settle(run)
        raise


def _kept(run: _Run, step: Callable[[_Run], None]) -> None:
    """One settle step, finished even where a signal landed inside it.

    The interrupt is remembered for the caller to answer 130 with, but
    it doesn't get to leave the accounting half-judged, since the
    accounting is the whole point of answering at all.
    """
    try:
        step(run)
    except KeyboardInterrupt:
        run.interrupted = True
        try:
            step(run)
        except KeyboardInterrupt:
            run.interrupted = True


def _close_staging(run: _Run) -> None:
    if run.staging_fd is not None:
        try:
            os.close(run.staging_fd)
        except OSError:
            pass
        run.staging_fd = None


def _judge_current(run: _Run) -> None:
    """Whether the current destination landed, asked of the tree.

    This is what makes an interrupt after the rename name the path, and
    one before it not. The preflight only sends destinations here that
    weren't already current, so a destination that now holds exactly
    what the run meant to put there is work this run did. A destination
    that can't be judged at all -- its parent lost execute permission
    on the way -- is named as unjudged rather than guessed either way.
    """
    relative, fill = run.current, run.fill
    if relative is None:
        return
    landed: bool | None
    try:
        if isinstance(fill, bytes):
            landed = _regular_bytes(REPO_ROOT / relative, follow=False) == fill
        elif isinstance(fill, str):
            found = os.lstat(REPO_ROOT / relative)
            landed = stat.S_ISLNK(found.st_mode) \
                and os.readlink(REPO_ROOT / relative) == fill
        else:
            landed = False
    except FileNotFoundError:
        landed = False
    except OSError:
        landed = None
    if landed and relative not in run.written:
        run.written.append(relative)
    if landed is None and relative not in run.unjudged \
            and relative not in run.written:
        run.unjudged.append(relative)
    if landed is not None and relative in run.unjudged:
        run.unjudged.remove(relative)
    run.current = None
    run.fill = None


def _remove_staging(run: _Run) -> None:
    """Staging cleanup as best effort, with the original failure kept.

    A parent that lost write permission is exactly the partial case the
    report exists for, and its cleanup used to replace a disk-full
    error with its own permission error, or turn a 130 into exit 1. A
    staging file that wouldn't go rides along in the report by its
    relative name instead.
    """
    if run.staging is None:
        return
    try:
        os.unlink(REPO_ROOT / run.staging)
    except FileNotFoundError:
        run.staging_left = None
    except OSError:
        run.staging_left = run.staging
    else:
        run.staging_left = None
    run.staging = None


def _judge_directories(run: _Run) -> None:
    """The directory claims the tree still earns, with known work kept.

    A name only an interrupt left pending is judged here: missing
    means the mkdir didn't make it, and unjudgeable keeps the hedge.
    A directory whose mkdir returned is known work, though, so an
    external actor deleting it afterwards doesn't take the claim
    back -- the paths written below it stay in the report too.
    """
    kept: list[str] = []
    for name in run.directories:
        try:
            found = os.lstat(REPO_ROOT / name)
        except FileNotFoundError:
            if name in run.known_directories:
                kept.append(name)
            continue  # Recorded before a mkdir that didn't make it.
        except OSError:
            kept.append(name)  # It can't be judged now, either way.
            continue
        kept.append(name)
        run.known_directories.add(name)
        if stat.S_ISDIR(found.st_mode) and stat.S_IMODE(found.st_mode) != 0o755:
            # An interrupt between the mkdir and its chmod shouldn't
            # leave a directory the next run can't fill.
            try:
                os.chmod(REPO_ROOT / name, 0o755)
            except OSError:
                pass
    run.directories = kept


def _settle(run: _Run) -> None:
    """The tree as it stands, folded back into the run. Idempotent, so
    the publish, the refresh and the guard in main may all ask."""
    for step in (_close_staging, _judge_current, _remove_staging,
                 _judge_directories):
        _kept(run, step)


def _link_judgement(item: PackageLink) -> str:
    """``current``, ``stale`` or ``unjudged`` for one package link."""
    destination = REPO_ROOT / item.destination
    target = REPO_ROOT / item.target
    try:
        found = os.lstat(destination)
        if not stat.S_ISLNK(found.st_mode):
            return "stale"
        if os.readlink(destination) != item.relative_target:
            return "stale"
        wanted = os.stat(target)
        if not stat.S_ISREG(wanted.st_mode):
            return "stale"
        reached = os.stat(destination)
    except OSError as exc:
        return "unjudged" if exc.errno in (errno.EACCES, errno.EPERM) else "stale"
    return ("current" if (wanted.st_dev, wanted.st_ino)
            == (reached.st_dev, reached.st_ino) else "stale")


def _link_is_current(item: PackageLink) -> bool:
    return _link_judgement(item) == "current"


def generate(written: list[str] | None = None) -> list[str]:
    """Render every package document and return the written paths.

    ``written``, where a caller passes one, fills as the refresh goes,
    so an interrupt can name what already landed.
    """
    global _RUN
    # The guard starts before the run exists, because a signal in
    # this prologue used to leak a run nobody would ever clear.
    own = False
    try:
        own = _RUN is None
        run = _run()
        if written is not None:
            run.written = written
        return _generate(run)
    finally:
        try:
            if own:
                _RUN = None
        except KeyboardInterrupt:
            if own:
                _RUN = None
            raise


def _generate(run: _Run) -> list[str]:
    _judge_ancestors(_all_paths())
    rendered = _expected()
    _standalone_expected()
    documents, links = _preflight(rendered)
    wanted = dict((item.destination, text) for item, text in rendered)
    by_destination = {item.destination: item for item in PACKAGE_LINKS}
    work: list[tuple[str, bytes | str]] = (
        [(relative, wanted[relative].encode("utf-8"))
         for relative in documents]
        + [(relative, by_destination[relative].relative_target)
           for relative in links])
    # The writing begins here, and so does the accounting a failure
    # carries. A refusal above this line wrote nothing and names no
    # written paths, because there was no refresh to account for.
    run.writing = True
    try:
        for relative, fill in work:
            run.current = relative
            run.fill = fill
            run.staging_left = None
            _publish(relative, fill)
            _settle(run)
            if run.interrupted:
                raise KeyboardInterrupt
            if run.unjudged:
                # Continuing past a destination the run can't judge
                # would only bury it, and the next staging name would
                # take the place of the one that couldn't be confirmed.
                raise OSError("cannot judge whether "
                              f"{run.unjudged[-1]} landed")
            if run.staging_left:
                raise OSError("a staging file couldn't be removed or "
                              f"confirmed gone beside {relative}")
        stale, lint_errors = check()
        if stale or lint_errors:
            # The refresh and the check judge the same tree, so a
            # disagreement means the tree moved under the run, or this
            # script has a bug a success line would hide. Either way it
            # isn't a success.
            names = ", ".join((stale + lint_errors)[:5])
            raise ValueError(
                f"the refresh finished but its own check still finds "
                f"{len(stale)} stale path(s) and {len(lint_errors)} "
                f"violation(s): {names}")
    except KeyboardInterrupt:
        _settle(run)
        raise
    except (OSError, ValueError) as exc:
        _settle(run)
        if run.interrupted:
            # A signal landed in the cleanup for this failure. The run
            # was stopped, so it's 130, and the failure it was cleaning
            # up after travels with it rather than being replaced.
            run.reporting = _message(exc)
            raise KeyboardInterrupt from exc
        raise _PartialRefresh(_message(exc), run.written, run.directories,
                              run.staging_left, run.unjudged) from exc
    return run.written


def _check() -> tuple[list[str], list[str], list[str]]:
    """Stale destinations, lint failures, and the unjudged subset.

    A render the check can't read -- mode 0000, a parent without
    execute permission -- used to abort the whole report, where bytes
    that aren't UTF-8 didn't. It's counted stale here, because current
    is a claim the check can only make about bytes it read, and it's
    also named as unjudged, because a refresh won't simply repair it:
    generation refuses where it can't judge what it would replace.
    Sources keep aborting the check, since without them there's
    nothing to judge a destination against.
    """
    _judge_ancestors(_all_paths(), unreadable=[])
    stale: list[str] = []
    lint_errors: list[str] = []
    unjudged: list[str] = []
    for render, wanted in _expected():
        try:
            data = _regular_bytes(REPO_ROOT / render.destination, follow=False)
        except OSError:
            stale.append(render.destination)
            unjudged.append(render.destination)
            continue
        if data is None:
            stale.append(render.destination)
            continue
        try:
            actual = data.decode("utf-8")
        except UnicodeError:
            # Bytes that aren't UTF-8 can't be the render, and they can't
            # be linted either. The document is simply stale, where the
            # old check aborted the whole report over an unnamed codec
            # error and said nothing about the other eighty paths.
            stale.append(render.destination)
            continue
        if actual != wanted:
            stale.append(render.destination)
        for error in _lint(render, actual):
            lint_errors.append(f"{render.destination}: {error}")
    _standalone_expected()
    for link in PACKAGE_LINKS:
        judgement = _link_judgement(link)
        if judgement != "current":
            stale.append(link.destination)
        if judgement == "unjudged":
            unjudged.append(link.destination)
    return stale, lint_errors, unjudged


def check() -> tuple[list[str], list[str]]:
    """Return stale destinations and standalone-lint failures."""
    stale, lint_errors, _unjudged = _check()
    return stale, lint_errors


def _counts() -> dict[str, object]:
    return {"paired_documents": len(RENDERS),
            "single_language_documents": len(STANDALONE_DOCUMENTS),
            "package_links": len(PACKAGE_LINKS)}


def _interrupted(run: _Run) -> int:
    """One interrupt, wherever it landed, with the tree as it stands.

    The guard around the whole run comes here: the parser, the help,
    the preflight, a publish, the accounting, the self-check and every
    reporting path took their turns tracebacking or losing what had
    landed, because each had handling of its own or none. Settling
    first is what names the paths, directories and staging file
    truly, and an output that may already have begun gets the words
    on stderr rather than a second document.
    """
    try:
        _settle(run)
    except KeyboardInterrupt:
        try:
            _settle(run)
        except KeyboardInterrupt:
            pass
    run.interrupted = True
    if run.stdout_started:
        try:
            _stderr(f"embed_userguides: interrupted while writing "
                    f"{run.output}, so there's no second document\n"
                    + _accounting_lines(run))
        except KeyboardInterrupt:
            pass
        return 130
    if run.reporting:
        message = ("interrupted while reporting a failure, so there's "
                   f"no verdict: {run.reporting}")
    elif run.writing:
        message = ("interrupted, so there's no verdict; run --check "
                   "before you retry")
    else:
        message = "interrupted, so there's no verdict and nothing was written"
    try:
        _fail(message, run.as_json, 130, run)
        # An interrupt keeps its exit even where a full stdout can't
        # take the document, since the stderr accounting already
        # landed. A plain failure there still belongs to the output,
        # and _fail's other callers keep its 2.
        return 130
    except KeyboardInterrupt:
        try:
            _stderr("embed_userguides: interrupted while writing the "
                    "report, so there's no second document\n"
                    + _accounting_lines(run))
        except KeyboardInterrupt:
            pass
        return 130


def main(argv: Sequence[str] | None = None) -> int:
    global _RUN
    try:
        previous = _RUN
        words: list[str] = []
        run: _Run | None = None
        words = list(sys.argv[1:]) if argv is None else list(argv)
        # The exact scan stands until a finished parse can keep an
        # abbreviation too, so a signal inside the parser still answers
        # in the shape the line plainly asked for.
        run = _Run(as_json=_json_in_argv(words))
        _RUN = run
        try:
            return _main(words, run)
        except KeyboardInterrupt:
            return _interrupted(run)
        finally:
            try:
                _RUN = previous
            except KeyboardInterrupt:
                _RUN = previous
                raise
    except KeyboardInterrupt:
        # A signal before the run existed, or in the cleanup after a
        # verdict. Either way there's one answer and it's 130, with
        # whatever accounting the run had gathered by then, and the
        # guard restores what it found: a fresh run left installed
        # here made a later library refresh write one path and then
        # raise a signal nobody sent.
        restore = locals()["previous"] if "previous" in locals() else _RUN
        found = locals().get("run")
        if not isinstance(found, _Run):
            words = list(sys.argv[1:]) if argv is None else list(argv)
            found = _Run(as_json=_json_in_argv(words))
        _RUN = found
        try:
            return _interrupted(found)
        finally:
            try:
                _RUN = restore
            except KeyboardInterrupt:
                _RUN = restore
                raise


def _main(words: list[str], run: _Run) -> int:
    parser = _Parser(
        prog="embed_userguides.py",
        description="Render standalone package READMEs and user guides from "
                    "shared templates, and link each package tree to the "
                    "committed artifacts. With no flag it refreshes what "
                    "moved, by rename, after judging the whole tree; a "
                    "bad source, a missing link target, a symlinked "
                    "directory or a destination that isn't a regular file "
                    "or a symlink refuses before anything is written.",
        epilog="The text report keeps the shape callers already read. "
               "--json names the answer embed-userguides/v1, stale "
               "documents and violations included, and answers a refusal "
               "with one embed-userguides-error/v1 document carrying the "
               "same words stderr got, beside the paths, created "
               "directories and any staging file a refresh left where one "
               "stopped partway. A render the check can't read counts as "
               "stale and is named as unjudged, with the rest of the "
               "report intact, and a closed stdout refuses before any "
               "work. Exit 0 means "
               "the documents are current, or the refresh finished and "
               "passed its own check; exit 1 means documents are stale, "
               "a rule was broken, or the tree refused the refresh; "
               "exit 2 is a bad command line or output that can't be "
               "written. An interrupt exits 130 and names what landed.\n\n"
               "Examples:\n"
               "  embed_userguides.py --check\n"
               "  embed_userguides.py\n"
               "  embed_userguides.py --check --json\n",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    parser.add_argument(
        "--check",
        action="store_true",
        help="verify every generated document and standalone-language rule; do not write",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="print one embed-userguides/v1 document, stale documents and "
             "violations included, and answer a refusal with one "
             "embed-userguides-error/v1 document",
    )
    args = parser.parse_args(words)
    as_json = bool(args.json)
    run.as_json = as_json
    if _stdout_unavailable():
        _stderr("embed_userguides: stdout is closed or isn't writable, "
                "so nothing was checked or written\n")
        return 2
    written = run.written
    try:
        if bool(args.check):
            stale, lint_errors, unjudged = _check()
            if as_json:
                document: dict[str, object] = {
                    "schema": "embed-userguides/v1",
                    "ok": not stale and not lint_errors,
                    "command": "check", **_counts(),
                    "stale": stale, "violations": lint_errors}
                if unjudged:
                    document["unjudged"] = unjudged
                if not _stdout(json.dumps(document, sort_keys=True,
                                          allow_nan=False) + "\n",
                               "the check document"):
                    return 2
                return 0 if document["ok"] else 1
            if stale or lint_errors:
                lines = ""
                if stale:
                    lines += ("embed_userguides: stale or missing generated "
                              "document(s):\n"
                              + "".join(f"  {path}\n" for path in stale))
                if lint_errors:
                    lines += ("embed_userguides: standalone-document "
                              "violation(s):\n"
                              + "".join(f"  {error}\n" for error in lint_errors))
                if unjudged:
                    lines += ("embed_userguides: path(s) that couldn't be "
                              "read or judged, counted stale above:\n"
                              + "".join(f"  {path}\n" for path in unjudged))
                _stderr(lines)
                return 1
            text = (f"embed_userguides: {len(RENDERS)} paired documents and "
                    f"{len(STANDALONE_DOCUMENTS)} single-language documents are "
                    f"current, standalone, and linked through "
                    f"{len(PACKAGE_LINKS)} package paths\n")
            return 0 if _stdout(text, "the check report") else 2
        generate(written)
        # The report sits inside the same handling, because a signal
        # partway through it used to leave as a traceback over a
        # finished refresh. The guard in main settles the run and puts
        # the accounting on stderr instead of a second document.
        if as_json:
            published = _stdout(
                json.dumps({"schema": "embed-userguides/v1", "ok": True,
                            "command": "generate", **_counts(),
                            "written": written},
                           sort_keys=True, allow_nan=False) + "\n",
                "the refresh document")
        else:
            published = _stdout(
                f"embed_userguides: refreshed {len(written)} rendered "
                f"files and package links:\n"
                + "".join(f"  {path}\n" for path in written),
                "the refresh report")
        if not published:
            _stderr("embed_userguides: the refresh itself finished and "
                    "passed its check; only the report didn't land\n")
            return 2
        return 0
    except _PartialRefresh as error:
        return _fail(str(error), as_json, 1, run)
    except (OSError, ValueError) as error:
        return _fail(_message(error), as_json, 1, run)


if __name__ == "__main__":
    raise SystemExit(main())
