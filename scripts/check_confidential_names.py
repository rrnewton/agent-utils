#!/usr/bin/env python3
"""Refuse confidential names in the public tree without naming them.

One confidential model codename reached this public tree in a prompt
glossary, two code comments and two issue files (#2068
public-tree-confidential-name). Removing it once is not enough: nothing
stopped it being typed, and the guard that stops it cannot list it either,
because this file is public too.

So the names live here only as salted SHA-256 digests of their lowercased
tokens. The scan splits every tracked file (plus untracked, unignored
files, for the same reason `check_client_names.py` does) into tokens on
non-alphanumerics and hashes each token the same way, so a bare use, a
capitalised use, and a hyphen-joined use (`muse-<name>-x`) all match,
while an ordinary word that merely contains the letters as part of a
longer token does not. Commit messages in the landing range are scanned
the same way: a message is not a file, and a clean tree with a naming
message would still publish the name. The range itself comes from
`check_client_names.landing_range`, so both name guards honour `--base`
and `$VALIDATE_BASE`, print the base, merge base and count they judged,
pick a comparable remote main when nobody named one, and fail rather
than skip the messages when no base can be judged. This checker used to
ignore `$VALIDATE_BASE`, take whichever remote main resolved first and
pass in silence when none did, which both judged stale ranges and let a
bogus base wave a naming commit through.

An optional private names file outside the repository (one name per
line, `#` comments) adds digests in memory for local runs:
`--extra-names FILE` or `$AGENT_UTILS_CONFIDENTIAL_NAMES`. The file is
never printed and never committed.

Honest limit: a short name's digest is brute-forceable, salt or not. This
is a tripwire against accidents -- the way the codename arrived -- not
secrecy against a determined reader. Adding a name means computing its
digest locally (`digest_of` below) and pasting only the hex.

Usage:
    python3 scripts/check_confidential_names.py [--base REF] [--extra-names FILE]
    python3 scripts/check_confidential_names.py --self-test

Filenames and link targets are scanned beside contents, whatever a
link resolves to on this machine, and a hit shows the path with the
matched token replaced, since printing it back would publish the name
in the log. The base gets the same treatment in the range and error
lines, because a branch name can arrive through `$VALIDATE_BASE` or a
ticket that nobody typed beside the check. One bad byte no longer
exempts a file, and a file the checker can't read fails by name rather
than passing as clean. A named private file has to earn its place
too: one alphanumeric token per line, at least one of them, outside
the repository, because a
hyphen-joined line could never match the token scan it was meant to
feed.

Exit codes: 0 no file, filename, link target or landing message
matches a digest (or the self-test passed), 1 the check failed, 2 a
bad command line, which does no work.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import stat
import subprocess
import sys
from pathlib import Path

# Also loaded by path in tests, not only through its own directory.
sys.path.insert(0, str(Path(__file__).resolve().parent))

from check_client_names import (  # noqa: E402
    LandingRangeError,
    _error_text,
    _git,
    clean_git_env,
    landing_range,
    scanned_texts,
)  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parent.parent

#: Salt for the digests. Not a secret: it keeps the committed hex from
#: being a bare hash of a name that any precomputed table already holds.
SALT = "agent-utils-confidential-names-v1"

#: Salted SHA-256 digests of lowercased confidential tokens. The names
#: themselves never appear in this repository. One digest per name; a
#: hyphen-joined or capitalised use needs no extra entry, because tokens
#: are lowercased and split before hashing.
DIGESTS: frozenset[str] = frozenset(
    {
        "80db231bf6552a7786b1ccc395e1ef969dd11f40487637013325f27e9932baaf",
    }
)

TOKEN_SPLIT = re.compile(r"[^A-Za-z0-9]+")
ENV_EXTRA_NAMES = "AGENT_UTILS_CONFIDENTIAL_NAMES"


def digest_of(token: str) -> str:
    """The committed form of one confidential token."""
    return hashlib.sha256(f"{SALT}:{token.lower()}".encode()).hexdigest()


def tokens_of(text: str) -> list[str]:
    """Lowercased alphanumeric tokens of `text`, in order."""
    return [token.lower() for token in TOKEN_SPLIT.split(text) if token]


def matched_digests(text: str, digests: frozenset[str]) -> set[str]:
    """Which confidential digests `text` contains, token by token."""
    return {digest_of(token) for token in set(tokens_of(text))} & digests


def _shown(name: str, digests: frozenset[str]) -> str:
    """Text with every matched token replaced, so no output names it."""
    return re.sub(
        r"[A-Za-z0-9]+",
        lambda match: ("<confidential>" if digest_of(match.group(0)) in digests
                       else match.group(0)),
        name,
    )


def file_hits(names: list[str], root: Path, digests: frozenset[str]) -> list[str]:
    """`path:line: matches confidential digest <prefix>` lines, naming nothing."""
    hits: list[str] = []
    for name in names:
        shown = _shown(name, digests)
        for digest in sorted(matched_digests(name, digests)):
            hits.append(f"{shown}: filename matches confidential digest {digest[:12]}")
        text, link = scanned_texts(root / name, shown, "check-confidential-names")
        # The target git would publish, judged beside the contents and
        # never shown: a clean file outside the tree, ignored output
        # present during the run and an empty directory all used to wave
        # the token in that text through.
        for digest in sorted(matched_digests(link or "", digests)):
            hits.append(f"{shown}: link target matches confidential digest {digest[:12]}")
        if text is None:
            continue
        for number, line in enumerate(text.splitlines(), start=1):
            for digest in sorted(matched_digests(line, digests)):
                hits.append(f"{shown}:{number}: matches confidential digest {digest[:12]}")
    return hits


def message_hits(messages: tuple[tuple[str, str], ...] | list[tuple[str, str]], digests: frozenset[str]) -> list[str]:
    """`commit <sha>: message matches ...` lines, naming nothing."""
    hits: list[str] = []
    for sha, message in messages:
        for digest in sorted(matched_digests(message, digests)):
            hits.append(f"commit {sha[:12]}: message matches confidential digest {digest[:12]}")
    return hits


def extra_digests(path: Path | None) -> frozenset[str]:
    """Digests from a private names file (never printed), or none.

    A named file is the caller's word, so it has to be a readable regular
    file outside the repository holding at least one name, and every
    name has to be the one alphanumeric token the scan can match. The
    old reader hashed whole lines, which meant a hyphen-joined name was
    accepted and then could never fire, while an empty or comments-only
    file quietly added nothing. Errors name the line number and never
    the line, the path, or a name.
    """
    if path is None:
        return frozenset()
    try:
        info = path.stat()
    except OSError as error:
        raise SystemExit(
            f"check-confidential-names: cannot read extra-names file: {_error_text(error)}")
    if not stat.S_ISREG(info.st_mode):
        raise SystemExit(
            "check-confidential-names: the extra-names file is not a regular file")
    resolved = path.resolve()
    if resolved == REPO_ROOT or REPO_ROOT in resolved.parents:
        raise SystemExit(
            "check-confidential-names: the extra-names file lives inside the "
            "repository; keep private names outside it")
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as error:
        raise SystemExit(
            f"check-confidential-names: cannot read extra-names file: {_error_text(error)}")
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise SystemExit(
                "check-confidential-names: the extra-names file is not a regular file")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 1 << 20):
            chunks.append(chunk)
    except OSError as error:
        raise SystemExit(
            f"check-confidential-names: cannot read extra-names file: {_error_text(error)}")
    finally:
        os.close(descriptor)
    try:
        lines = b"".join(chunks).decode("utf-8").splitlines()
    except UnicodeDecodeError:
        raise SystemExit(
            "check-confidential-names: the extra-names file is not UTF-8 text")
    found: set[str] = set()
    for number, raw in enumerate(lines, start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if re.fullmatch(r"[A-Za-z0-9]+", line) is None:
            raise SystemExit(
                f"check-confidential-names: extra-names line {number} is not one "
                "alphanumeric token, so the scan could never match it; name "
                "the token itself")
        found.add(digest_of(line))
    if not found:
        raise SystemExit(
            "check-confidential-names: the extra-names file holds no names")
    return frozenset(found)


def repo_files() -> list[str]:
    """Every tracked file, PLUS untracked files git is not ignoring.

    Untracked matters: this runs before a commit, and a brand-new file is
    the most likely place for a confidential name to arrive.
    """
    names: set[str] = set()
    for argv in (
        ("git", "ls-files", "-z"),
        ("git", "ls-files", "--others", "--exclude-standard", "-z"),
    ):
        try:
            done = _git(*argv[1:])
        except LandingRangeError as error:
            raise SystemExit(f"check-confidential-names: {error}")
        if done.returncode != 0:
            raise SystemExit(
                f"check-confidential-names: `{' '.join(argv)}` failed:\n{done.stderr.strip()}"
            )
        names.update(name for name in done.stdout.split("\0") if name)
    return sorted(names)


def self_test() -> int:
    """Check the guard itself with a SYNTHETIC name, never a real one."""
    import tempfile

    failures: list[str] = []

    def expect(condition: bool, why: str) -> None:
        if not condition:
            failures.append(why)

    synthetic = "syntheticname"
    digests = frozenset({digest_of(synthetic)})
    expect(bool(matched_digests(f"try {synthetic} here", digests)), "must catch a bare use")
    expect(bool(matched_digests(f"muse-{synthetic}-summarizer", digests)), "must catch a hyphen-joined use")
    expect(bool(matched_digests(synthetic.capitalize(), digests)), "must catch a capitalised use")
    expect(bool(matched_digests(synthetic.upper(), digests)), "must catch an upper-case use")
    expect(not matched_digests(f"{synthetic}x", digests), "must pass a longer token containing the letters")
    expect(not matched_digests("synthetic name", digests), "must pass the split words on their own")
    expect(not matched_digests("nothing to see", digests), "must pass clean text")
    expect(
        bool(message_hits([("a" * 40, f"all about {synthetic}")], digests)),
        "must catch the name in a commit message",
    )
    expect(
        not message_hits([("a" * 40, "a clean message")], digests),
        "must pass a clean commit message",
    )

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        (root / "clean.md").write_text("nothing to see\n", encoding="utf-8")
        (root / "dirty.md").write_text(f"use muse-{synthetic}-1.0\n", encoding="utf-8")
        hits = file_hits(["clean.md", "dirty.md"], root, digests)
        expect(
            len(hits) == 1 and hits[0].startswith("dirty.md:1:"),
            f"one dirty file must be reported, got {hits}",
        )
        expect(synthetic not in " ".join(hits), "a hit must never print the name itself")
        extra = root / "private-names.txt"
        extra.write_text(f"# local only\n{synthetic}\n", encoding="utf-8")
        expect(extra_digests(extra) == digests, "a private names file must add its digests")
        # The shared landing range, from this checker's side: a stale
        # github/main beside a fresh origin/main, a naming message that
        # already landed behind the branch point, and then a new one.
        repo = root / "repo"; repo.mkdir()
        git_env = {**clean_git_env(), "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
                   "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
        def _run(*a: str) -> str:
            return subprocess.run(("git", *a), cwd=repo, env=git_env, capture_output=True,
                                  text=True, check=True).stdout.strip()
        def _commit(message: str) -> str:
            _run("commit", "-q", "--allow-empty", "-m", message)
            return _run("rev-parse", "HEAD")
        def _refuses(explicit: str | None = None) -> bool:
            try:
                landing_range(explicit, root=repo)
            except LandingRangeError:
                return True
            return False
        _run("init", "-q", "-b", "main")
        stale_sha = _commit("old main")
        historical = _commit(f"about {synthetic}")
        branch_point = _commit("branch point")
        main_tip = _commit("main moves on")
        _run("checkout", "-q", "-b", "lane", branch_point)
        lane_sha = _commit("lane work")
        _saved = os.environ.pop("VALIDATE_BASE", None)
        try:
            expect(_refuses(), "no comparable candidate fails closed, not unscanned")
            _run("update-ref", "refs/remotes/github/main", stale_sha)
            _run("update-ref", "refs/remotes/origin/main", main_tip)
            got = landing_range(None, root=repo)
            expect(got.base == "origin/main" and got.merge_base == branch_point
                   and [s for s, _m in got.messages] == [lane_sha]
                   and not message_hits(got.messages, digests),
                   "a stale github/main can't pull the landed naming commit in")
            expect(got.describe("check-confidential-names") ==
                   f"check-confidential-names: commit messages base=origin/main "
                   f"({main_tip[:12]}) merge-base={branch_point[:12]} count=1",
                   "the range line names base, merge base and count")
            os.environ["VALIDATE_BASE"] = "github/main"
            expect(historical in [s for s, _m in landing_range(None, root=repo).messages],
                   "$VALIDATE_BASE is honoured exactly, stale or not")
            os.environ["VALIDATE_BASE"] = "poisoned-bogus"
            expect(_refuses() and landing_range("origin/main", root=repo).merge_base == branch_point,
                   "a poisoned $VALIDATE_BASE fails closed and --base beats it")
            os.environ.pop("VALIDATE_BASE")
            new_bad = _commit(f"also about {synthetic}")
            got = landing_range(None, root=repo)
            expect([h.split()[1].rstrip(":") for h in message_hits(got.messages, digests)]
                   == [new_bad[:12]]
                   and historical not in [s for s, _m in got.messages],
                   "a new naming message fails while the landed one stays out")
            expect(_refuses("bogus"), "a bogus --base fails closed, never in silence")
        finally:
            os.environ.pop("VALIDATE_BASE", None)
            if _saved is not None:
                os.environ["VALIDATE_BASE"] = _saved
    expect(extra_digests(None) == frozenset(), "no private file means no extra digests")

    for failure in failures:
        print(f"FAIL  {failure}", file=sys.stderr)
    if failures:
        print(f"\n{len(failures)} self-test failure(s)", file=sys.stderr)
        return 1
    print("check-confidential-names --self-test: PASSED (20 controls)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--self-test", action="store_true", help="check the guard offline, then exit")
    parser.add_argument(
        "--base",
        default=None,
        help="landing-range base ref for the commit-message scan "
        "(default $VALIDATE_BASE, else the github/main or origin/main whose "
        "merge base with HEAD descends from the other's; a base that can't be "
        "judged fails the check)",
    )
    parser.add_argument(
        "--extra-names",
        default=None,
        help="private file outside the repository with one extra confidential "
        f"name per line (default: ${ENV_EXTRA_NAMES} when set)",
    )
    args = parser.parse_args(argv)

    if args.self_test and (args.base is not None or args.extra_names is not None):
        named = "--base" if args.base is not None else "--extra-names"
        parser.error(f"{named} only applies to the check itself, not --self-test; "
                     "a line that contradicts itself does no work")
    if args.self_test:
        return self_test()

    # An empty named file counts as named, as an empty --base does: it is
    # a mistake to report rather than a default to guess around.
    extra_path = (args.extra_names if args.extra_names is not None
                  else os.environ.get(ENV_EXTRA_NAMES))
    if extra_path is not None and not extra_path:
        source = "--extra-names" if args.extra_names is not None else f"${ENV_EXTRA_NAMES}"
        print(f"check-confidential-names: FAIL {source} is empty; name a private "
              "file outside the repository, or leave it unset", file=sys.stderr)
        return 1
    digests = DIGESTS | extra_digests(Path(extra_path) if extra_path else None)

    # The range first, and printed either way, as the client checker does:
    # hashing every token in the tree is the expensive half of this check.
    # The digests are known by now, so the base is scrubbed before
    # `landing_range` quotes it, and both finished lines are scrubbed
    # again for whatever else they name. An unknown argument isn't
    # scrubbed on top of this: the caller's own argv is already in the
    # calling log, while a base can arrive from the environment.
    try:
        landing = landing_range(args.base,
                                shown=lambda name: _shown(name, digests))
    except LandingRangeError as error:
        print(_shown(f"check-confidential-names: FAIL {error}", digests),
              file=sys.stderr)
        return 1
    print(_shown(landing.describe("check-confidential-names"), digests),
          flush=True)
    names = repo_files()
    hits = file_hits(names, REPO_ROOT, digests)
    hits += message_hits(landing.messages, digests)

    if hits:
        print("check-confidential-names: FAIL", file=sys.stderr)
        for hit in hits:
            print(f"  {hit}", file=sys.stderr)
        print(
            "\n  A confidential name (see #2068 public-tree-confidential-name) must not\n"
            "  appear in this public tree, in any file or commit message. Refer to it\n"
            "  only as \"the model codename\"; the guard knows it by digest alone.",
            file=sys.stderr,
        )
        return 1

    print(f"check-confidential-names: ok - {len(names)} files and {len(landing.messages)} "
          "commit message(s) name no confidential name")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
