#!/usr/bin/env python3
"""Reject the names of projects that CONSUME this repository.

`agent-utils` is a reusable collection of libraries. Other repositories submodule it and use it;
they are its clients, not its subject. A reader who has never heard of a client must be able to
read this tree end to end without meeting a name they cannot resolve, and without having to work
out whether it is a dependency, a fork, or a place they are supposed to have access to.

Three narrower guards already forbade these names, but only inside PACKAGED OUTPUT -- rendered
user guides and the docstrings that ship in a wheel or a crate. That left most of the tree
uncovered, and the paths where the names actually accumulated -- `ai_docs/`, `reviews/`, dated
design records -- are exactly the ones `scripts/validate.py` maps to no checks at all. This scans
every tracked text file instead, so there is nowhere left for a client name to sit unobserved.

Two safety properties, both covered by `--self-test`:

* **An exemption must still be earned.** Every allowlisted path has to exist AND still contain a
  match. An exemption that has outlived its reason is a failure, not a quiet no-op, so the
  allowlist cannot grow into a second place where these names are tolerated.
* **Ordinary English is not a violation.** The pattern is anchored so that `thermite` and
  `hermitage` pass while `dev-hermit` and `DeepScryFoo` do not.

Commit messages are judged over the landing range, `merge-base(base, HEAD)..HEAD`, and the
run prints the base it used, that merge base and the count, because a stale remote ref
otherwise turns hundreds of already-landed messages into a lane's failures with nothing in
the output saying which range was read. `--base` wins, then `$VALIDATE_BASE` (which
validate.py sets for its children and gate.py now sets for its preflight too); either one
must name a commit that shares history with HEAD or the check fails, never skipping the
messages and never falling back to a guess. With neither set, the check picks between
`github/main` and `origin/main` by their merge bases with HEAD, so whichever ref a host
fetched last can't matter. The confidential-name checker imports this same code, so the
two guards can't judge different ranges again.

See `#86 scrub-client-names`.

The same scan refuses one company's internal tooling named in public text: its command-line client
invoked by a dotted subcommand, the company named as an organisation, and its monorepo. A live-hint
example, its test and two README passages once named all three; describe "a vendor CLI" and "a
managed runtime" instead. See `#366 public-internal-names`.

Usage:
    python3 scripts/check_client_names.py [--base REF]
    python3 scripts/check_client_names.py --self-test
    python3 scripts/check_client_names.py --drift-report

Filenames and link targets are scanned beside contents, because a
clean file under a scrubbed name still publishes that name, and so does
the target text git would publish for a link, whatever that target
happens to resolve to on this machine. A file the checker can't read
fails the check by name rather than passing as clean: a tracked file
replaced by a FIFO used to hang the scan, and an unreadable one read as
empty. A missing tracked file is a deletion and a directory is a
submodule, so those two stay skipped.

Exit codes: 0 the tree and the landing messages name no consuming
project (or the self-test passed, or the drift report printed), 1 the
check failed, 2 a bad command line, which does no work.
"""

from __future__ import annotations

import argparse
import bisect
import os
import re
import stat
import subprocess
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

#: The client projects, case-insensitively, so `deepscry-bot`, `DeepScryFoo` and `dev-hermit`
#: are all caught while `thermite` and `hermitage` are not.
#:
#: The trailing guard is `[sS]?(?![a-z])` rather than a plain `\b`, because `\b` does not sit
#: between `y` and `F`: `\bDeepScry\b` misses `DeepScryFoo` entirely, and a name glued to a
#: CamelCase suffix is exactly how one survived in a test fixture. Refusing only a LOWERCASE
#: continuation keeps `hermitage` out while still catching a CamelCase or hyphenated compound,
#: and the optional `s` keeps the plural. That guard belongs to the English word alone, though:
#: no ordinary word starts with the coined name, and a registry organisation spelled as the
#: name plus a lowercase suffix (`deepscryai/`) sat in image fixtures the shared guard waved
#: through, so the coined name refuses every continuation.
#:
#: The case-fold is SCOPED to the name with `(?i:...)` instead of being a flag on the whole
#: pattern. Under a global `re.IGNORECASE` the lookahead `[a-z]` also matches `A-Z`, which turns
#: "not followed by a lowercase letter" into "not followed by a letter" and silently reinstates
#: the CamelCase hole this trailing guard exists to close.
FORBIDDEN = re.compile(r"\b(?i:DeepScry)|\b(?i:Hermit)[sS]?(?![a-z])")

#: One company's internal tooling, in the forms that reached public text: its command-line client
#: invoked by a dotted subcommand (`meta chat.thread tail`) or named by product (`the meta slack
#: CLI`), the company named as an organisation (`Meta's`, `Meta-internal`, `Meta CLI`, `the Meta
#: codex launcher`), and its monorepo (`fbsource`, `fbcode`). The word on
#: its own stays legal, case-sensitively: it is also a keyboard key (`Meta+Enter`, `Cmd (Meta)`),
#: an HTML element (`<meta name=...>`) and the start of English words (`metadata`). A login banner
#: a log fetcher matches verbatim (`Meta authorized users only. ...`) is functional text, not
#: tool naming, and stays legal because no tool noun follows the company name.
INTERNAL = re.compile(
    # The lowercase CLI forms stay on one line ([ \t]+): over whole text, `\s+` would join a
    # code identifier at end of line (`= meta`) to the next line's attribute access.
    r"\bmeta[ \t]+[a-z][a-z0-9_-]*\.[a-z]"
    r"|\bmeta[ \t]+[a-z][a-z0-9_-]*[ \t]+CLI\b"
    # The prose company forms may wrap over a line break, as wrapped paragraphs do.
    r"|\bMeta(?:['\u2019]s\b|-[a-z]|\s+CLI\b|\s+(?:[a-z][a-z0-9_-]*\s+)?(?:launcher|client|runtime|tool)\b)"
    r"|\b(?:fbsource|fbcode)\b"
)


#: The owner rule (200), exactly: the absolute home path and FULL hostnames
#: are scrubbed everywhere in the tree, issues and dated docs included;
#: a SHORT hostname (`devbigNNN`) is fine in docs, issues and commit
#: messages, but never in code, where placeholders (`host-a`) belong.
#: A consumer's tracker prefix identifies it as surely as its name, so the
#: tree may not carry that either, issues included. The home rule is this
#: one literal path, not absolute homes in general. A host-named file
#: (`devbigNNN.json`) is prose-fine; a domain suffix is not. Case folds,
#: and underscores don't hide a host.
_HOST = r"(?<![A-Za-z0-9])devbig\d+(?![0-9])"
_EXT = r"(?:tar\.gz|jsonl?(?:\.gz)?|md|txt|toml(?:\.orig)?|rs|py|sh|log(?:\.\d+(?:\.gz)?|\.gz)?|ya?ml|service|timer|conf|lock|html|csv|tsv|png|jpe?g|gif|pdf|tar|tgz|xz|bz2|bak|db|mp4|zip|gz|diff|patch|xml|svg)"
FULL_HOST = re.compile(rf"(?i:{_HOST}\.(?!{_EXT}(?!(?:[\w-]|\.[A-Za-z0-9])))[a-z0-9-]+(?:\.[a-z0-9-]+)*)")
TRACKER = re.compile(r"(?i:(?<![A-Za-z0-9])dh-(?!(?:group\d+|x(?:25519|448)|p(?:256|384|521)|sha(?:256|384|512)|aes\d+|rsa\d+|ed25519)(?![A-Za-z0-9]))(?=[a-z0-9]{5,7}(?![A-Za-z0-9]))(?=[a-z0-9]*[a-z])(?=[a-z0-9]*\d)[a-z0-9]+(?![A-Za-z0-9]))")
SCRUBBED_EVERYWHERE = re.compile("/home/newton\\b|" + FULL_HOST.pattern + "|" + TRACKER.pattern)
CODE_ONLY = re.compile(rf"(?i:{_HOST})")

HISTORICAL = (".minibeads/", "ai_docs/", "reviews/")


def _is_prose(name: str) -> bool:
    """Markdown anywhere, plus tracker JSON. Scripts under dated docs or
    common/docs are code, and the drift areas use this same split."""
    return name.endswith(".md") or (name.startswith(HISTORICAL)
                                    and name.endswith((".json", ".jsonl", ".tsv", ".csv")))

#: Classes the weekly drift report counts, enforced or merely allowed.
DRIFT_CLASSES: dict[str, re.Pattern[str]] = {
    "short-hostnames": re.compile(rf"(?i:{_HOST}(?!\.(?!{_EXT}(?!(?:[\w-]|\.[A-Za-z0-9])))[a-z0-9-]))"),
    "full-hostnames": FULL_HOST,
    "home-paths": re.compile(r"/home/newton\b"),
    "consumer-tracker-ids": TRACKER,
    "harness-repo": re.compile(r"dev[-_]agent[-_]utils"),
    "team-labels": re.compile(r"\bau\d{3}\b"),
    "neutral-consumer-labels": re.compile(r"\bconsumer-[a-z]\b"),
    "agent-bylines": re.compile(r"\[[A-Za-z0-9_. -]*(?:preview|opus|gpt-)[A-Za-z0-9_. -]*\]"),
}


def _named(line: str) -> bool:
    """Whether a line names a client project or the internal tooling above."""
    return bool(FORBIDDEN.search(line) or INTERNAL.search(line))

#: Paths permitted to contain a client name, each because it DEFINES or TESTS the prohibition.
#: This is the whole allowlist; a file that merely mentions a client does not belong here.
ALLOWED: dict[str, str] = {
    "scripts/check_client_names.py": "states the prohibition",
    "scripts/check_python_packages.py": "forbids the names in packaged Python docs",
    "scripts/check_rust_packages.py": "forbids the names in packaged Rust docs",
    "scripts/embed_userguides.py": "forbids the names in rendered user guides",
    "py/tests/test_packaging_infrastructure.py": "proves the packaged-docs guard fires",
}


def _error_text(error: OSError) -> str:
    """An OSError without its filename, which may itself carry a name."""
    if error.errno is not None and error.strerror:
        return f"[Errno {error.errno}] {error.strerror}"
    return error.strerror or str(error)


def scanned_texts(path: Path, name: str,
                  checker: str) -> tuple[str | None, str | None]:
    """`(contents, link text)` for `name`, each None where there's none.

    Missing is a deletion and a directory is a submodule; everything else
    has to be readable, because "couldn't read it" answering clean is the
    one answer a checker shouldn't give. The open doesn't block, so a
    tracked file replaced by a FIFO refuses by name instead of hanging
    the gate, and bad bytes decode as replacements, since every pattern
    the checkers look for is distinctive ASCII and one latin-1 byte must
    not exempt a file.

    A link answers for its target text beside whatever it resolves to,
    and the two stay separate texts rather than one glued together. Git
    would publish that target text as the link's blob whether the target
    is a clean file outside the tree, ignored generated output that's
    present during the run, something under `.git/`, an empty directory,
    or nothing at all, so the same committed link can't change verdicts
    with whatever happens to exist on the machine. Only a regular file
    has contents beside it: a link to a directory or a dangling link
    carries the target text alone. Keeping them apart also leaves the
    contents' line numbers true and stops a pattern from wrapping over
    a boundary that isn't in either text.
    """
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None, None
    except OSError as error:
        raise SystemExit(f"{checker}: {name}: can't be scanned: {_error_text(error)}")
    if stat.S_ISDIR(info.st_mode):
        return None, None
    link: str | None = None
    if stat.S_ISLNK(info.st_mode):
        try:
            link = os.readlink(path)
            target = path.stat()
        except FileNotFoundError:
            return None, link  # dangling, unless the link itself just went
        except OSError as error:
            raise SystemExit(f"{checker}: {name}: can't be scanned: {_error_text(error)}")
        if stat.S_ISDIR(target.st_mode):
            return None, link
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError:
        return None, link
    except OSError as error:
        raise SystemExit(f"{checker}: {name}: can't be scanned: {_error_text(error)}")
    try:
        opened = os.fstat(descriptor)
        if stat.S_ISDIR(opened.st_mode):
            return None, link
        if not stat.S_ISREG(opened.st_mode):
            raise SystemExit(
                f"{checker}: {name}: not a regular file, so it can't be scanned")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 1 << 20):
            chunks.append(chunk)
    except OSError as error:
        raise SystemExit(f"{checker}: {name}: can't be scanned: {_error_text(error)}")
    finally:
        os.close(descriptor)
    return b"".join(chunks).decode("utf-8", errors="replace"), link


def repo_files(root: Path = REPO_ROOT) -> list[str]:
    """Every tracked file, PLUS untracked files git is not ignoring.

    Untracked matters: this runs before a commit, and a brand-new file is the most likely place
    for a client name to arrive. Scanning only the index would wave through the one case the
    guard exists to stop -- as it did to this very script, which was untracked when first run.
    """
    names: set[str] = set()
    for argv in (
        ("git", "ls-files", "-z"),
        ("git", "ls-files", "--others", "--exclude-standard", "-z"),
    ):
        try:
            done = _git(*argv[1:], root=root)
        except LandingRangeError as error:
            raise SystemExit(f"check-client-names: {error}")
        if done.returncode != 0:
            raise SystemExit(
                f"check-client-names: `{' '.join(argv)}` failed:\n{done.stderr.strip()}"
            )
        names.update(name for name in done.stdout.split("\0") if name)
    return sorted(names)


def _carries_scrubbed(text: str, name: str) -> bool:
    """Whether a filename or a link target carries a scrubbed name.

    The link's own name decides prose against code, as it does for the
    contents, so a short hostname is fine in a markdown link and banned
    in a script's. Neither text earns an exemption: an allowlisted path
    is permitted to define the prohibition in its contents, not to
    publish a name in the blob git stores for a link.
    """
    return bool(FORBIDDEN.search(text) or INTERNAL.search(text)
                or SCRUBBED_EVERYWHERE.search(text)
                or (not _is_prose(name) and CODE_ONLY.search(text)))


def _matches(text: str, prose: bool = False,
             exempt_host: bool = False) -> tuple[list[tuple[int, str]], list[tuple[int, str]], list[tuple[int, str]]]:
    """(client hits, internal hits, host-class hits), each `(line number, line)`.

    Split by pattern, not by line: an allowlisted file that defines client
    names can still be caught carrying a hostname on the same line.
    """
    host_patterns = [] if exempt_host else [SCRUBBED_EVERYWHERE] + ([] if prose else [CODE_ONLY])
    lines = text.split("\n")
    starts = [0]
    for line in lines[:-1]:
        starts.append(starts[-1] + len(line) + 1)
    def collect(patterns: list[re.Pattern[str]]) -> list[tuple[int, str]]:
        found: set[tuple[int, str]] = set()
        for pattern in patterns:
            for match in pattern.finditer(text):
                number = bisect.bisect_right(starts, match.start())
                found.add((number, lines[number - 1].strip()))
        return sorted(found)
    return collect([FORBIDDEN]), collect([INTERNAL]), collect(host_patterns)


def violations(names: list[str], root: Path) -> tuple[list[str], list[str]]:
    """Return `(hits, stale)`: forbidden occurrences, and exemptions that are no longer earned."""
    hits: list[str] = []
    exercised: set[str] = set()
    for name in names:
        if _carries_scrubbed(name, name):
            hits.append(f"{name}: filename carries a scrubbed name")
        text, link = scanned_texts(root / name, name, "check-client-names")
        if link is not None and _carries_scrubbed(link, name):
            # The target itself isn't shown: it can hold newlines and
            # other controls, and the reader doesn't need it to fix the
            # link. The client hits below stay contents-only, so a link
            # also can't exercise a path's exemption on its behalf.
            hits.append(f"{name}: link target carries a scrubbed name")
        client, internal, host = (
            _matches(text, prose=_is_prose(name),
                     exempt_host=name == "scripts/check_client_names.py")
            if text is not None else ([], [], []))
        if name in ALLOWED and client:
            exercised.add(name)
            client = []
        if name == "scripts/check_client_names.py":
            internal = []  # only this file defines the internal patterns
        hits.extend(f"{name}:{n}: {l}" for n, l in sorted(set(client) | set(internal) | set(host)))
    stale = [
        f"{name}: exempt to {reason}, but it no longer contains a client name"
        for name, reason in sorted(ALLOWED.items())
        if name not in exercised
    ]
    return hits, stale


def _area(name: str) -> str:
    if name.startswith(".minibeads/") and _is_prose(name):
        return "issues"
    if name.startswith(("ai_docs/", "reviews/")) and _is_prose(name):
        return "dated-docs"
    return "prose" if _is_prose(name) else "code"


def drift_counts(names: list[str], root: Path) -> dict[str, dict[str, int]]:
    """Occurrences per drift class per area, historical areas included."""
    counts = {cls: {"code": 0, "prose": 0, "issues": 0, "dated-docs": 0} for cls in DRIFT_CLASSES}
    for name in names:
        text, link = scanned_texts(root / name, name, "check-client-names")
        if text is None and link is None:
            continue
        area = _area(name)
        for cls, pattern in DRIFT_CLASSES.items():
            counts[cls][area] += (len(pattern.findall(name))
                                  + len(pattern.findall(text or ""))
                                  + len(pattern.findall(link or "")))
    return counts


def drift_report(names: list[str], root: Path) -> str:
    """The weekly drift report: one markdown table a scheduler can post.

    Occurrences in filenames, link targets and contents, not lines;
    areas match enforcement (scripts under dated
    docs are code), and the checker itself is counted, so its own pattern
    definitions show up rather than hiding behind a clean zero. The weekly
    CI job posts this table; short hostnames may grow in prose and issues,
    never in code.
    """
    counts = drift_counts(names, root)
    rows = ["| Class | Code | Prose | Issues | Dated docs |", "|---|---|---|---|---|"]
    for cls, by_area in counts.items():
        rows.append(
            f"| {cls} | {by_area['code']} | {by_area['prose']} "
            f"| {by_area['issues']} | {by_area['dated-docs']} |"
        )
    return ("# Project-name drift\n\nOccurrences per class; code includes the checker "
            "itself, whose patterns and fixtures are the scrubbed-class remainder.\n\n"
            + "\n".join(rows) + "\n")


def commit_message_violations(text: str) -> int:
    """Count banned forms in a message, never printing them. Short
    hostnames are fine; everything the tree bans otherwise applies,
    internal tooling included."""
    return sum(len(p.findall(text)) for p in (FORBIDDEN, INTERNAL, SCRUBBED_EVERYWHERE))


def clean_git_env() -> dict[str, str]:
    """The caller's environment without git location/config variables:
    an ambient GIT_DIR must not redirect a scan or a fixture into
    somebody else's repository."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


def _git(*argv: str, root: Path = REPO_ROOT) -> subprocess.CompletedProcess[str]:
    """Git with a clean environment, its bytes decoded losslessly.

    Paths keep their raw bytes through surrogateescape, so a name that
    isn't UTF-8 can still be opened, and a commit message with a bad
    byte reaches the patterns instead of crashing the decode.
    """
    try:
        done = subprocess.run(("git", *argv), cwd=root, capture_output=True,
                              check=False, env=clean_git_env())
    except OSError as error:
        raise LandingRangeError(f"git can't run: {_error_text(error)}")
    return subprocess.CompletedProcess(
        done.args, done.returncode,
        done.stdout.decode("utf-8", errors="surrogateescape"),
        done.stderr.decode("utf-8", errors="replace"))


#: The remote mains a checker may judge against when nobody named a base,
#: in tie-break order only: `landing_range` picks between them by history,
#: never by which one happens to come first here.
BASE_CANDIDATES = ("github/main", "origin/main")


class LandingRangeError(Exception):
    """The landing range can't be known, so the messages can't be judged."""


@dataclass(frozen=True)
class LandingRange:
    """The commits a name checker judges, and how it chose them."""

    base: str
    base_sha: str
    merge_base: str
    messages: tuple[tuple[str, str], ...]

    def describe(self, checker: str) -> str:
        """The one line every run prints, green or red.

        A stale base reads as a large count beside an old merge base, which
        a bare list of offending commits never showed. Short shas are
        enough to look up and keep the line to one line.
        """
        return (f"{checker}: commit messages base={self.base} ({self.base_sha[:12]}) "
                f"merge-base={self.merge_base[:12]} count={len(self.messages)}")


def _commit_sha(ref: str, root: Path) -> str | None:
    """The commit `ref` names, or None. A tree, a blob, an empty string and
    a name git would read as an option all count as naming nothing."""
    if not ref or ref.startswith("-"):
        return None
    done = _git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", root=root)
    sha = done.stdout.strip()
    return sha if done.returncode == 0 and sha else None


def _merge_base(a: str, b: str, root: Path) -> str | None:
    done = _git("merge-base", a, b, root=root)
    sha = done.stdout.strip()
    return sha if done.returncode == 0 and sha else None


def _is_ancestor(a: str, b: str, root: Path) -> bool:
    return _git("merge-base", "--is-ancestor", a, b, root=root).returncode == 0


def _range_from(base: str, base_sha: str, merge_base: str, head: str,
                root: Path) -> LandingRange:
    listed = _git("rev-list", f"{merge_base}..{head}", root=root)
    if listed.returncode != 0:
        raise LandingRangeError(f"git rev-list {merge_base[:12]}..HEAD failed")
    messages = []
    for sha in listed.stdout.splitlines():
        shown = _git("log", "-1", "--format=%B", sha, root=root)
        if shown.returncode != 0:
            raise LandingRangeError(f"the message of commit {sha[:12]} can't be read")
        messages.append((sha, shown.stdout))
    return LandingRange(base, base_sha, merge_base, tuple(messages))


def landing_range(explicit: str | None, root: Path = REPO_ROOT,
                  shown: Callable[[str], str] | None = None) -> LandingRange:
    """Messages in `merge-base(base, HEAD)..HEAD`, for both name checkers.

    `--base` wins, then `$VALIDATE_BASE`. A named base is the caller's
    word, so it must resolve to a commit that shares history with HEAD:
    anything else raises LandingRangeError, because falling back to a
    remote ref would judge a range nobody asked for and skipping the
    messages would pass a naming commit in silence. An empty named base
    counts as named, since `--base=` and a poisoned `$VALIDATE_BASE=` are
    mistakes to report rather than defaults to guess around.

    With no named base, every candidate that resolves and shares history
    with HEAD is comparable, and the winner is the one whose merge base
    with HEAD descends from the others'. That merge base is all the range
    depends on, so a stale `github/main` beside a fresh `origin/main`
    gives the same answer as the reverse, and neither one can pull
    already-landed commits in behind the branch point. Candidates that
    share a merge base tie and the earlier one is named. No comparable
    candidate, or merge bases that don't compare (HEAD merges histories
    the candidates each see half of), also raises: the caller names a
    base instead of the checker inventing one.

    `shown` rewrites a base name wherever this function puts one where
    somebody could print it, the range it returns and the errors it
    raises included, while git still sees the name as supplied. The
    confidential checker passes its token scrub there: a branch name can
    arrive through `$VALIDATE_BASE` or a ticket that nobody typed beside
    the check, so the log mustn't publish what the scan would refuse in
    a file. Scrubbing before the name is quoted matters, because the
    escape in a repr can glue a letter onto the token and hide it from
    a scrub of the finished line.
    """
    show: Callable[[str], str] = shown if shown is not None else lambda name: name
    head = _commit_sha("HEAD", root)
    if head is None:
        raise LandingRangeError("HEAD doesn't name a commit")
    named = explicit if explicit is not None else os.environ.get("VALIDATE_BASE")
    if named is not None:
        source = "--base" if explicit is not None else "$VALIDATE_BASE"
        base_sha = _commit_sha(named, root)
        if base_sha is None:
            raise LandingRangeError(
                f"{source} {show(named)!r} doesn't name a commit; pass a base that "
                "resolves, such as a freshly fetched origin/main")
        merge_base = _merge_base(base_sha, head, root)
        if merge_base is None:
            raise LandingRangeError(
                f"{source} {show(named)!r} shares no history with HEAD, so there's "
                "no landing range to judge")
        return _range_from(show(named), base_sha, merge_base, head, root)

    comparable: list[tuple[str, str, str]] = []
    for candidate in BASE_CANDIDATES:
        candidate_sha = _commit_sha(candidate, root)
        if candidate_sha is None:
            continue
        candidate_merge_base = _merge_base(candidate_sha, head, root)
        if candidate_merge_base is not None:
            comparable.append((candidate, candidate_sha, candidate_merge_base))
    if not comparable:
        raise LandingRangeError(
            "no base candidate resolves and shares history with HEAD (tried "
            + ", ".join(show(name) for name in BASE_CANDIDATES)
            + "); pass --base REF so the messages are judged against a real main")
    # Keep a candidate only when no other merge base descends from its own.
    maximal = [entry for entry in comparable
               if not any(other[2] != entry[2] and _is_ancestor(entry[2], other[2], root)
                          for other in comparable)]
    if len({entry[2] for entry in maximal}) != 1:
        raise LandingRangeError(
            "the base candidates give merge bases that don't compare ("
            + ", ".join(f"{show(name)} at {mb[:12]}" for name, _sha, mb in maximal)
            + "); pass --base REF to say which main this lands on")
    base, base_sha, merge_base = maximal[0]
    return _range_from(show(base), base_sha, merge_base, head, root)


def self_test() -> int:
    """Check the guard itself. A throwaway git repository, no network, no build."""
    import tempfile

    failures: list[str] = []

    def expect(condition: bool, why: str) -> None:
        if not condition:
            failures.append(why)

    # The pattern is the part that has to be right.
    expect(bool(FORBIDDEN.search("the DeepScry workspace")), "must catch a bare client name")
    expect(bool(FORBIDDEN.search("dev-hermit")), "must catch a name inside a hyphenated identifier")
    expect(bool(FORBIDDEN.search("DeepScryFoo")), "must catch a name inside CamelCase")
    expect(bool(FORBIDDEN.search("HERMIT")), "must be case-insensitive")
    expect(not FORBIDDEN.search("thermite"), "must not fire on a word merely containing the letters")
    expect(not FORBIDDEN.search("hermitage"), "must not fire on an unrelated English word")
    expect(bool(FORBIDDEN.search("Hermits")), "must catch the plural")
    expect(bool(FORBIDDEN.search("deepscry-bot")), "must catch a name before a hyphen")
    expect(bool(FORBIDDEN.search("ghcr.io/deepscryai/validate")), "must catch a lowercase suffix")
    expect(bool(FORBIDDEN.search("deepscry2")), "must catch a digit suffix")
    expect(not FORBIDDEN.search("hermitages"), "must not fire on an English plural")

    # The internal-tooling forms, and the ordinary uses of the same word that must pass.
    expect(_named("-- /opt/bin/meta chat.thread tail --id=1"), "must catch the CLI by subcommand")
    expect(_named("what the meta slack CLI exposes"), "must catch the lowercase product CLI")
    expect(_named("the Meta codex launcher's setuid step"), "must catch the company before a tool")
    expect(_named("these are Meta CLI budgets"), "must catch the CLI named in prose")
    expect(_named("Meta's managed runtime aborts"), "must catch the company as an owner")
    expect(_named("a Meta-specific example"), "must catch the company in a compound")
    expect(_named("local fbsource only"), "must catch the monorepo")
    expect(not _named('page.keyboard.press("Meta+Enter")'), "must pass the keyboard key")
    expect(not _named("the same with Cmd (Meta), each"), "must pass the key named in prose")
    expect(not _named('<meta name="viewport" content="width=device-width">'), "must pass HTML")
    expect(not _named("metadata.json and meta mode"), "must pass ordinary English")
    expect(
        not _named("Meta authorized users only. Usage is subject to monitoring and recording."),
        "must pass a login banner a log fetcher matches verbatim",
    )
    expect(
        not _named("metas[agent_id] = meta\n        snapshots.append(snapshot)"),
        "must pass code whose lines end and start with lookalikes",
    )

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        (root / "scripts").mkdir()
        (root / "clean.md").write_text("nothing to see\n", encoding="utf-8")
        (root / "dirty.md").write_text("built for Hermit\n", encoding="utf-8")
        (root / "wrapped.md").write_text("the Meta codex\nlauncher refused\n", encoding="utf-8")
        (root / "scripts/check_client_names.py").write_text("DeepScry|Hermit\n", encoding="utf-8")
        (root / "host.rs").write_text(
            'a = "devbig999"\nb = "host_devbig998"\nc = "DEVbig997"\n', encoding="utf-8")
        (root / "tracker.rs").write_text("// dh-abc12\n// dh-2048 dh-group14\n", encoding="utf-8")
        (root / "home.rs").write_text('p = "/home/newton/x"\n', encoding="utf-8")
        (root / "full.md").write_text("devbig999.com\ndevbig998.json devbig998.jsonl devbig998.tar.gz\ndevbig996\ndevbig999.json.evil.com\n", encoding="utf-8")
        (root / ".minibeads").mkdir()
        (root / ".minibeads/issue.md").write_text("measured on devbig999 [opus 5.5]\n", encoding="utf-8")
        (root / "ai_docs").mkdir()
        (root / "ai_docs/probe.py").write_text('H="devbig999"\n', encoding="utf-8")
        hh, _ = violations(["host.rs"], root)
        expect(len(hh) == 3, f"short/glued/case hosts banned in code, got {hh}")
        th, _ = violations(["tracker.rs"], root)
        expect(len(th) == 1 and "dh-abc12" in th[0], f"tracker banned, crypto spellings pass, got {th}")
        expect(len(violations(["home.rs"], root)[0]) == 1, "home path banned alone")
        fh, _ = violations(["full.md"], root)
        expect(len(fh) == 2, f"domains banned, host files/short pass prose, got {fh}")
        expect(not violations([".minibeads/issue.md"], root)[0], "short host fine in issues")
        expect(bool(violations(["ai_docs/probe.py"], root)[0]), "dated-doc script is code")
        counts = drift_counts(["host.rs", ".minibeads/issue.md"], root)
        expect(counts["short-hostnames"]["code"] == 3 and counts["short-hostnames"]["issues"] == 1,
               f"drift occurrences, got {counts['short-hostnames']}")
        expect(counts["agent-bylines"]["issues"] == 1, "bylines with spaces counted")
        expect(not commit_message_violations("measured on devbig999"), "short host ok in commits")
        expect(bool(commit_message_violations("devbig999.example.com")), "full host never in commits")
        expect(bool(commit_message_violations("the meta slack CLI")), "internal tooling banned in commits")
        expect(bool(commit_message_violations("#86 slug: devbig999.com")), "issue-ref lines are scanned")
        expect(not commit_message_violations("dh-group14 dh-x25519 dh-2048"), "crypto spellings pass")
        (root / "bad.py").write_bytes(b"\xe9 devbig999.com\n")
        expect(bool(violations(["bad.py"], root)[0]), "bad UTF-8 does not exempt a file")
        expect(bool(violations(["devbig999.py"], root)[0]), "filenames are scanned")
        (root / "scripts/check_python_packages.py").write_text("Hermit devbig999.com\n", encoding="utf-8")
        ah, _ = violations(["scripts/check_python_packages.py"], root)
        expect(bool(ah), f"allowlisted line still cannot carry a hostname, got {ah}")
        (root / ".minibeads/t.md").write_text("dh-abc12\n", encoding="utf-8")
        expect(bool(violations([".minibeads/t.md"], root)[0]), "tracker ids banned in issues")
        (root / "suffix.rs").write_text("// dh-abc12_overrides\n// dh-sha256 dh-p256\n", encoding="utf-8")
        expect(len(violations(["suffix.rs"], root)[0]) == 1, "underscore suffix caught, crypto passes")
        (root / "files.md").write_text("devbig999.png devbig999.log.1 devbig999.sh devbig999.csv\n", encoding="utf-8")
        expect(not violations(["files.md"], root)[0], "host-named files pass prose")
        (root / "scripts/check_rust_packages.py").write_text("Hermit\n", encoding="utf-8")
        expect(not violations(["scripts/check_rust_packages.py"], root)[0], "client-only guard stays clean")
        (root / "scripts/check_rust_packages.py").write_text("Hermit the meta slack CLI\n", encoding="utf-8")
        expect(bool(violations(["scripts/check_rust_packages.py"], root)[0]), "guards not exempt for internal")
        repo = root / "repo"; repo.mkdir()
        env = {**clean_git_env(), "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
        def _run(*a: str) -> str:
            return subprocess.run(("git", *a), cwd=repo, env=env, capture_output=True,
                                  text=True, check=True).stdout.strip()
        def _commit(message: str) -> str:
            _run("commit", "-q", "--allow-empty", "-m", message)
            return _run("rev-parse", "HEAD")
        def _ref(name: str, sha: str) -> None:
            _run("update-ref", f"refs/remotes/{name}", sha)
        def _refuses(explicit: str | None = None, where: Path | None = None) -> bool:
            try:
                landing_range(explicit, root=where or repo)
            except LandingRangeError:
                return True
            return False
        # A bad message that already landed, a branch point after it, a main
        # that moved on, and one clean lane commit. A stale remote ref sits
        # before the bad commit, which is how a lane used to inherit it.
        _run("init", "-q", "-b", "main")
        stale_sha = _commit("old main")
        historical = _commit("#86 x: devbig999.com")
        branch_point = _commit("branch point")
        main_tip = _commit("main moves on")
        _run("checkout", "-q", "-b", "lane", branch_point)
        lane_sha = _commit("lane work")
        tree = subprocess.run(("git", "mktree"), cwd=repo, env=env, input="",
                              capture_output=True, text=True, check=True).stdout.strip()
        orphan_sha = subprocess.run(("git", "commit-tree", tree, "-m", "orphan"), cwd=repo,
                                    env=env, capture_output=True, text=True, check=True).stdout.strip()
        _saved = os.environ.pop("VALIDATE_BASE", None)
        try:
            expect(_refuses(), "no comparable candidate fails closed, not unscanned")
            _ref("github/main", stale_sha); _ref("origin/main", main_tip)
            got = landing_range(None, root=repo)
            expect(got.base == "origin/main" and got.merge_base == branch_point
                   and [s for s, _m in got.messages] == [lane_sha]
                   and not any(commit_message_violations(m) for _s, m in got.messages),
                   f"a stale github/main can't pull landed commits in, got {got}")
            expect(got.describe("check-client-names") ==
                   f"check-client-names: commit messages base=origin/main ({main_tip[:12]}) "
                   f"merge-base={branch_point[:12]} count=1",
                   f"the range line names base, merge base and count, got {got.describe('x')}")
            os.environ["VALIDATE_BASE"] = "github/main"
            named = landing_range(None, root=repo)
            expect(named.base == "github/main" and named.merge_base == stale_sha
                   and historical in [s for s, _m in named.messages],
                   "$VALIDATE_BASE is honoured exactly, stale or not")
            os.environ["VALIDATE_BASE"] = "poisoned-bogus"
            expect(_refuses(), "a poisoned $VALIDATE_BASE fails closed, with no fallback")
            expect(landing_range("origin/main", root=repo).merge_base == branch_point,
                   "--base beats a poisoned $VALIDATE_BASE")
            os.environ["VALIDATE_BASE"] = ""
            expect(_refuses(), "an empty $VALIDATE_BASE is a named base, not a default")
            os.environ.pop("VALIDATE_BASE")
            _ref("github/main", main_tip); _ref("origin/main", stale_sha)
            expect(landing_range(None, root=repo).base == "github/main",
                   "the reverse stale ref gives the same range")
            _ref("github/main", orphan_sha); _ref("origin/main", main_tip)
            expect(landing_range(None, root=repo).base == "origin/main",
                   "a candidate sharing no history isn't comparable")
            new_bad = _commit("#86 x: also devbig999.com")
            got = landing_range(None, root=repo)
            expect([s for s, m in got.messages if commit_message_violations(m)] == [new_bad]
                   and historical not in [s for s, _m in got.messages],
                   f"a new bad message fails while the landed one stays out, got {got}")
            expect(_refuses("bogus") and _refuses(orphan_sha) and _refuses("")
                   and _refuses("HEAD^{tree}"),
                   "a named base must name a commit sharing history with HEAD")
            # HEAD merges two histories and each candidate sees half of it,
            # so their merge bases don't compare and neither may be guessed.
            merged = root / "merged"; merged.mkdir()
            def _run2(*a: str) -> str:
                return subprocess.run(("git", *a), cwd=merged, env=env, capture_output=True,
                                      text=True, check=True).stdout.strip()
            _run2("init", "-q", "-b", "main")
            _run2("commit", "-q", "--allow-empty", "-m", "root")
            root_sha = _run2("rev-parse", "HEAD")
            _run2("checkout", "-q", "-b", "one"); _run2("commit", "-q", "--allow-empty", "-m", "one")
            _run2("update-ref", "refs/remotes/github/main", _run2("rev-parse", "HEAD"))
            _run2("checkout", "-q", "-b", "two", root_sha)
            _run2("commit", "-q", "--allow-empty", "-m", "two")
            _run2("update-ref", "refs/remotes/origin/main", _run2("rev-parse", "HEAD"))
            _run2("merge", "-q", "--no-edit", "one")
            expect(_refuses(where=merged), "incomparable merge bases fail closed")
        finally:
            os.environ.pop("VALIDATE_BASE", None)
            if _saved is not None:
                os.environ["VALIDATE_BASE"] = _saved
        (repo / "tracked.txt").write_text("x", encoding="utf-8")
        os.environ["GIT_DIR"] = str(root / "elsewhere" / ".git")
        try:
            expect("tracked.txt" in repo_files(root=repo),
                   "repo_files judges its own root under an ambient GIT_DIR")
        finally:
            os.environ.pop("GIT_DIR", None)
        hits, stale = violations(
            ["clean.md", "dirty.md", "wrapped.md", "scripts/check_client_names.py"], root
        )
        expect(len(hits) == 2 and hits[0].startswith("dirty.md:1:"), f"two unexempt hits, got {hits}")
        expect(
            any(h.startswith("wrapped.md:1:") for h in hits),
            f"a form wrapped over a line break must be reported, got {hits}",
        )
        expect(
            not any(h.startswith("scripts/check_client_names.py") for h in hits),
            "an allowlisted path must not be reported as a violation",
        )
        # Every other allowlisted path is absent from this fixture, so all of them read as stale.
        expect(
            any(s.startswith("py/tests/test_packaging_infrastructure.py") for s in stale),
            f"an exemption with no remaining match must be reported stale, got {stale}",
        )
        expect(
            not any(s.startswith("scripts/check_client_names.py") for s in stale),
            "an exemption that IS still exercised must not be reported stale",
        )

    for failure in failures:
        print(f"FAIL  {failure}", file=sys.stderr)
    if failures:
        print(f"\n{len(failures)} self-test failure(s)", file=sys.stderr)
        return 1
    print("check-client-names --self-test: PASSED (63 controls)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--self-test", action="store_true", help="check the guard offline, then exit")
    parser.add_argument("--base", default=None,
                        help="landing-range base for the commit-message scan (default $VALIDATE_BASE, else the "
                        "github/main or origin/main whose merge base with HEAD descends from the "
                        "other's; a base that can't be judged fails the check)")
    parser.add_argument("--drift-report", action="store_true",
                        help="print the weekly markdown drift table (allowed classes included), then exit")
    args = parser.parse_args(argv)

    if args.self_test and args.drift_report:
        parser.error("--self-test and --drift-report are mutually exclusive")
    if args.base is not None and (args.self_test or args.drift_report):
        mode = "--self-test" if args.self_test else "--drift-report"
        parser.error(f"--base only applies to the check itself, not {mode}; "
                     "a line that contradicts itself does no work")
    if args.self_test:
        return self_test()
    names = repo_files()
    if args.drift_report:
        print(drift_report(names, REPO_ROOT), end="")
        return 0
    # The range first, and printed either way: a bad base shouldn't cost a
    # tree scan, and a red run has to say which commits it judged.
    try:
        landing = landing_range(args.base)
    except LandingRangeError as error:
        print(f"check-client-names: FAIL {error}", file=sys.stderr)
        return 1
    print(landing.describe("check-client-names"), flush=True)
    hits, stale = violations(names, REPO_ROOT)
    hits += [f"commit {sha[:12]}: {n} banned form(s) in the message"
             for sha, text in landing.messages if (n := commit_message_violations(text))]

    if hits or stale:
        print("check-client-names: FAIL", file=sys.stderr)
        for hit in hits:
            print(f"  {hit}", file=sys.stderr)
        if hits:
            print(
                "\n  agent-utils is a reusable library; the projects that consume it are not its\n"
                "  subject. Describe the BEHAVIOUR instead of naming the client, or use a neutral\n"
                "  label. See `#86 scrub-client-names`. Internal tooling is described the same\n"
                "  way: a vendor CLI, a managed runtime, a private repository.",
                file=sys.stderr,
            )
        for entry in stale:
            print(f"  {entry}", file=sys.stderr)
        if stale:
            print(
                "\n  Remove the exemption from ALLOWED: it no longer protects anything.",
                file=sys.stderr,
            )
        return 1

    print(f"check-client-names: ok — {len(names)} files and {len(landing.messages)} "
          "commit message(s) name no consuming project")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
