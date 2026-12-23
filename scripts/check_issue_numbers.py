#!/usr/bin/env python3
"""Refuse a change that files an issue under a number main already owns.

Lanes file issues from stale views of main, and each takes the next free
number it can see. Twice in one day that gave two different issues the same
number: the second landing then either failed late or silently replaced the
first issue's file. This check compares the issue files a change touches
against the target main (the first of `github/main`, `origin/main` that
resolves, or `--base`): filing issue N under a slug main does not already
have for N is refused, naming both slugs; editing issue N under its existing
slug passes. A change that fields two files for the same new number is
refused the same way.

One deliberate exception: renaming the SAME issue. A rename keeps the file
path and the `created_at` stamped at filing, changing only the title slug;
a collision is a different issue written from a stale view, with its own
`created_at`. A slug change at the same path with the same `created_at` as
main is therefore the same issue renamed and passes; a missing or different
`created_at` proves nothing and is refused as before (fail closed).

`mb create` cannot reserve numbers atomically today (it takes the highest
number in the local checkout); that belongs to the minibeads tool and is
tracked as a follow-up (#951's notes). This landing guard is the half that
needs no shared service: it runs in every gate, cheaply, before anything
lands.

Usage:
    python3 scripts/check_issue_numbers.py [--base REF]
    python3 scripts/check_issue_numbers.py --self-test

A named base has to name a commit that shares history with HEAD, empty
included, because `--base=` used to fall through to a remote ref nobody
asked for. The checker judges this repository whatever git variables
the caller exported, a touched issue it can't read fails by name
instead of reading as a deletion, and a number the base itself files
twice is reported rather than settled by whichever file came last.
Paths ride through `-z` whole, newline and bytes that aren't UTF-8
included, and base blobs are read by the object name the listing gave,
so an odd filename can't hide an issue or break the batch framing it
would otherwise be typed into.

Exit codes: 0 no touched number collides with the base (or the
self-test passed), 1 the check failed, 2 a bad command line, which
does no work.
"""

from __future__ import annotations

import argparse
import os
import re
import stat
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
ISSUES = ".minibeads/issues"

#: `.minibeads/issues/<prefix>-<N>.md` with a purely numeric N. The hex-suffixed
#: legacy files (agent-utils-f0a72c.md) are not in the numeric space. The
#: prefix may hold anything a filename may, a newline and bytes that
#: aren't UTF-8 included, while `\Z` keeps a name that merely ends in
#: `.md` before a trailing newline out of the space.
ISSUE_FILE = re.compile(r"\A\.minibeads/issues/.+-(\d+)\.md\Z", re.DOTALL)
SLUG = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
TITLE = re.compile(r"^title:\s*'(.*)'\s*$|^title:\s*\"(.*)\"\s*$|^title:\s*(\S.*)$")
BASE_CANDIDATES = ("github/main", "origin/main")


def slug_of(text: str) -> str | None:
    """The issue's slug: the `<slug>:` prefix of its title, or None."""

    for line in text.splitlines()[:20]:
        match = TITLE.match(line.strip()) if line.startswith("title:") else None
        if match is None:
            continue
        title = next(group for group in match.groups() if group is not None)
        candidate, colon, _rest = title.partition(":")
        if colon and SLUG.match(candidate):
            return candidate
        return None
    return None


def created_of(text: str) -> str | None:
    """The `created_at` stamped at filing, or None when absent or empty."""

    for line in text.splitlines()[:20]:
        if not line.startswith("created_at:"):
            continue
        value = line.partition(":")[2].strip().strip("'\"")
        return value or None
    return None


def violations(
    changed: dict[str, tuple[str | None, str | None]],
    base_files: dict[int, tuple[str, str | None, str | None]],
) -> list[str]:
    """Collision lines for one change.

    `changed` maps each touched issue path to `(slug, created_at)` (either is
    None when the file is gone or the field does not parse); `base_files` maps
    every issue number on the target main to `(path, slug, created_at)`.
    """

    hits: list[str] = []
    by_number: dict[int, list[tuple[str, str | None, str | None]]] = {}
    for path, identity in sorted(changed.items()):
        match = ISSUE_FILE.match(path)
        if match is None:
            continue
        by_number.setdefault(int(match.group(1)), []).append((path, identity[0], identity[1]))
    for number, present in sorted(by_number.items()):
        base = base_files.get(number)
        if base is not None:
            base_path, base_slug, base_created = base
            for path, slug, created in present:
                # Same file, same filing stamp, only the slug moved: a rename
                # of the same issue, not a second issue taking the number.
                renamed = (
                    path == base_path
                    and slug is not None
                    and created is not None
                    and created == base_created
                )
                if slug != base_slug and not renamed:
                    hits.append(
                        f"{path}: files issue #{number} as {slug!r}, but the target "
                        f"main already files #{number} as {base_slug!r} in {base_path}; "
                        "renumber this issue, or edit the existing one under its slug"
                    )
        slugs = {slug for _path, slug, _created in present}
        if len(present) > 1 and len(slugs) > 1:
            named = ", ".join(f"{path} as {slug!r}" for path, slug, _created in present)
            hits.append(f"one change files issue #{number} twice: {named}")
    return hits


def _clean_git_env() -> dict[str, str]:
    """The caller's environment without git location/config variables."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


def _error_text(error: OSError) -> str:
    if error.errno is not None and error.strerror:
        return f"[Errno {error.errno}] {error.strerror}"
    return error.strerror or str(error)


def _git(*argv: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    try:
        raw = subprocess.run(
            ("git", *argv), cwd=REPO_ROOT, capture_output=True, check=False,
            env=_clean_git_env(),
        )
    except OSError as error:
        raise SystemExit(f"check-issue-numbers: git can't run: {_error_text(error)}")
    done = subprocess.CompletedProcess(
        raw.args, raw.returncode,
        raw.stdout.decode("utf-8", errors="surrogateescape"),
        raw.stderr.decode("utf-8", errors="replace"))
    if check and done.returncode != 0:
        raise SystemExit(
            f"check-issue-numbers: `git {' '.join(argv)}` failed:\n{done.stderr.strip()}"
        )
    return done


def _commit(ref: str) -> str | None:
    """The commit `ref` names, or None for a tree, a blob, an empty
    string, or a name git would read as an option."""
    if not ref or ref.startswith("-"):
        return None
    done = _git("rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False)
    sha = done.stdout.strip()
    return sha if done.returncode == 0 and sha else None


def resolve_base(explicit: str | None) -> str:
    if explicit is not None:
        if _commit(explicit) is not None:
            return explicit
        raise SystemExit(
            f"check-issue-numbers: --base {explicit!r} doesn't name a commit; "
            "pass a base that resolves, such as a freshly fetched origin/main")
    for candidate in BASE_CANDIDATES:
        if _commit(candidate) is not None:
            return candidate
    raise SystemExit(
        "check-issue-numbers: no base ref resolves (tried "
        + ", ".join(BASE_CANDIDATES)
        + "); pass --base REF so collisions are judged against a real target main"
    )


def base_issue_files(
    base: str, numbers: set[int] | None = None
) -> dict[int, tuple[str, str | None, str | None]]:
    """Issue files on `base`, optionally only the `numbers` the change touches.

    One `git show` per file cost ~830 forks and the gate's inner memory cap:
    read every wanted blob through one `git cat-file --batch` process.
    """

    # The listing carries each blob's object name beside its path, and
    # the batch below is fed those names alone. Typing `<base>:<path>`
    # into a newline-framed batch couldn't survive the paths `-z` had
    # just delivered whole: a path that isn't UTF-8 died on the encode,
    # and a newline in one would have split it into two requests.
    listing = _git("ls-tree", "-r", "-z", base, "--", ISSUES).stdout
    wanted: list[tuple[int, str, str]] = []
    for entry in listing.split("\0"):
        if not entry:
            continue
        meta, tab, path = entry.partition("\t")
        fields = meta.split()
        if not tab or len(fields) != 3 or not re.fullmatch(r"[0-9a-f]+", fields[2]):
            raise SystemExit(
                "check-issue-numbers: git ls-tree answered with an entry "
                "this checker can't read, so the base can't be judged")
        match = ISSUE_FILE.match(path)
        if match is None:
            continue
        number = int(match.group(1))
        if numbers is not None and number not in numbers:
            continue
        wanted.append((number, path, fields[2]))
    by_number: dict[int, list[str]] = {}
    for number, path, _oid in wanted:
        by_number.setdefault(number, []).append(path)
    for number, paths in sorted(by_number.items()):
        if len(paths) > 1:
            raise SystemExit(
                f"check-issue-numbers: the base itself files issue #{number} "
                f"twice ({', '.join(paths)}), so a collision with it can't be "
                "judged; renumber one of them on main first")
    if not wanted:
        return {}
    proc = subprocess.Popen(
        ("git", "cat-file", "--batch"),
        cwd=REPO_ROOT,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        env=_clean_git_env(),
    )
    assert proc.stdin is not None and proc.stdout is not None
    out: dict[int, tuple[str, str | None, str | None]] = {}
    for number, path, oid in wanted:
        proc.stdin.write(f"{oid}\n".encode("ascii"))
        proc.stdin.flush()
        header = proc.stdout.readline().decode("utf-8", "replace").split()
        if len(header) < 3 or header[1] != "blob":
            raise SystemExit(f"check-issue-numbers: cannot read {base}:{path}")
        size = int(header[2])
        text = proc.stdout.read(size).decode("utf-8", "replace")
        proc.stdout.read(1)  # the newline cat-file appends after each object
        out[number] = (path, slug_of(text), created_of(text))
    proc.stdin.close()
    proc.wait()
    return out


def _issue_text(path: Path, name: str) -> str | None:
    """A touched issue's text, or None where the change deleted it.

    A deletion claims no number, but a directory, a FIFO or an
    unreadable file at an issue path isn't a deletion, and reading it
    as one let the number through unjudged. Bad bytes decode as
    replacements rather than tracebacking, since the title and the
    filing stamp are ASCII either way.
    """
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    except OSError as error:
        raise SystemExit(
            f"check-issue-numbers: {name}: can't be read: {_error_text(error)}")
    if stat.S_ISLNK(info.st_mode):
        try:
            path.stat()
        except FileNotFoundError:
            raise SystemExit(
                f"check-issue-numbers: {name}: a dangling link, so the issue "
                "it files can't be judged")
        except OSError as error:
            raise SystemExit(
                f"check-issue-numbers: {name}: can't be read: {_error_text(error)}")
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise SystemExit(
            f"check-issue-numbers: {name}: can't be read: {_error_text(error)}")
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise SystemExit(
                f"check-issue-numbers: {name}: not a regular file, so the "
                "issue it files can't be judged")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 1 << 20):
            chunks.append(chunk)
    except OSError as error:
        raise SystemExit(
            f"check-issue-numbers: {name}: can't be read: {_error_text(error)}")
    finally:
        os.close(descriptor)
    return b"".join(chunks).decode("utf-8", errors="replace")


def changed_issue_files(base: str) -> dict[str, tuple[str | None, str | None]]:
    found = _git("merge-base", base, "HEAD", check=False)
    merge_base = found.stdout.strip()
    if found.returncode != 0 or not merge_base:
        raise SystemExit(
            f"check-issue-numbers: base {base!r} shares no history with "
            "HEAD, so there's no change to judge")
    changed: dict[str, str | None] = {}
    for argv in (
        ("diff", "--no-renames", "-z", "--name-only", f"{merge_base}...HEAD"),
        ("diff", "--no-renames", "-z", "--name-only", "HEAD"),
        ("ls-files", "--others", "--exclude-standard", "-z"),
    ):
        for path in _git(*argv).stdout.split("\0"):
            if ISSUE_FILE.match(path):
                changed.setdefault(path, "")
    out: dict[str, tuple[str | None, str | None]] = {}
    for path in changed:
        # A deletion (or the old side of an in-change rename) claims no number:
        # it leaves the number free, it does not file under it.
        text = _issue_text(REPO_ROOT / path, path)
        if text is not None:
            out[path] = (slug_of(text), created_of(text))
    return out


def self_test() -> int:
    """Check the guard itself: pure slug/violation cases plus one temp git repo."""

    failures: list[str] = []

    def expect(condition: bool, why: str) -> None:
        if not condition:
            failures.append(why)

    expect(slug_of("title: 'my-slug: a thing'\n") == "my-slug", "slug parses from a quoted title")
    expect(slug_of("title: 'two words: a thing'\n") is None, "a non-slug title has no slug")
    expect(slug_of("no title here\n") is None, "a missing title has no slug")

    filed = "2026-01-01T00:00:00+00:00"
    other = "2026-01-02T00:00:00+00:00"
    base: dict[int, tuple[str, str | None, str | None]] = {
        951: (".minibeads/issues/agent-utils-951.md", "slug-b", filed)
    }
    added: dict[str, tuple[str | None, str | None]] = {
        ".minibeads/issues/agent-utils-951.md": ("slug-a", other)
    }
    hits = violations(added, base)
    expect(len(hits) == 1 and "'slug-a'" in hits[0] and "'slug-b'" in hits[0],
           f"adding N under a new slug is refused naming both slugs, got {hits}")
    expect(violations({".minibeads/issues/agent-utils-951.md": ("slug-b", other)}, base) == [],
           "editing N under its existing slug passes")
    expect(violations({".minibeads/issues/agent-utils-951.md": ("slug-a", filed)}, base) == [],
           "renaming N (same file, same created_at) passes")
    expect(len(violations({".minibeads/issues/agent-utils-951.md": ("slug-a", other)}, base)) == 1,
           "a new slug with a different created_at is still refused")
    expect(len(violations({".minibeads/issues/agent-utils-951.md": ("slug-a", None)}, base)) == 1,
           "a new slug with no created_at is refused (fail closed)")
    expect(violations({".minibeads/issues/agent-utils-952.md": ("slug-a", other)}, base) == [],
           "a fresh number passes")
    both: dict[str, tuple[str | None, str | None]] = {
        ".minibeads/issues/agent-utils-960.md": ("one-slug", filed),
        ".minibeads/issues/other-960.md": ("two-slugs", filed),
    }
    expect(len(violations(both, base)) == 1, "one change filing N twice under two slugs is refused")
    expect(len(violations({".minibeads/issues/agent-utils-951.md": (None, filed)}, base)) == 1,
           "an unparseable slug for an owned number is refused")

    import tempfile

    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        env_note = "temp repo"
        del env_note

        def git(*argv: str) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                ("git", *argv), cwd=root, capture_output=True, text=True, check=True,
                env=_clean_git_env(),
            )

        git("init", "-q", "-b", "main")
        git("config", "user.email", "check@example.invalid")
        git("config", "user.name", "check")
        issues = root / ".minibeads" / "issues"
        issues.mkdir(parents=True)
        (issues / "agent-utils-951.md").write_text(
            "---\ntitle: 'slug-b: the first filing'\ncreated_at: 2026-01-01T00:00:00+00:00\n---\n",
            encoding="utf-8",
        )
        git("add", ".")
        git("commit", "-q", "-m", "base")
        git("switch", "-q", "-c", "lane")
        (issues / "agent-utils-951.md").write_text(
            "---\ntitle: 'slug-a: a different issue'\ncreated_at: 2026-01-02T00:00:00+00:00\n---\n",
            encoding="utf-8",
        )
        git("add", ".")
        git("commit", "-q", "-m", "colliding lane")

        global REPO_ROOT
        saved = REPO_ROOT
        try:
            REPO_ROOT = root
            files = base_issue_files("main")
            expect(files.get(951, (None, None, None))[1] == "slug-b", f"base slug read, got {files}")
            changed = changed_issue_files("main")
            expect(changed.get(".minibeads/issues/agent-utils-951.md")
                   == ("slug-a", "2026-01-02T00:00:00+00:00"),
                   f"changed identity read, got {changed}")
            expect(len(violations(changed, files)) == 1, "temp-repo collision is refused")
            (issues / "agent-utils-951.md").write_text(
                "---\ntitle: 'slug-b: edited under its slug'\n"
                "created_at: 2026-01-01T00:00:00+00:00\n---\n",
                encoding="utf-8",
            )
            changed = changed_issue_files("main")
            expect(violations(changed, files) == [], "temp-repo same-slug edit passes")
            (issues / "agent-utils-951.md").write_text(
                "---\ntitle: 'slug-c: renamed in place'\n"
                "created_at: 2026-01-01T00:00:00+00:00\n---\n",
                encoding="utf-8",
            )
            changed = changed_issue_files("main")
            expect(violations(changed, files) == [], "temp-repo rename of the same issue passes")
        finally:
            REPO_ROOT = saved

    for failure in failures:
        print(f"FAIL  {failure}", file=sys.stderr)
    if failures:
        print(f"\n{len(failures)} self-test failure(s)", file=sys.stderr)
        return 1
    print("check-issue-numbers --self-test: PASSED")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--base", default=None,
                        help="target main ref (default: first of github/main, origin/main)")
    parser.add_argument("--self-test", action="store_true", help="check the guard offline, then exit")
    args = parser.parse_args(argv)
    if args.self_test and args.base is not None:
        parser.error("--base only applies to the check itself, not --self-test; "
                     "a line that contradicts itself does no work")
    if args.self_test:
        return self_test()

    base = resolve_base(args.base)
    changed = changed_issue_files(base)
    numbers = {
        int(match.group(1))
        for path in changed
        if (match := ISSUE_FILE.match(path)) is not None
    }
    hits = violations(changed, base_issue_files(base, numbers))
    if hits:
        print("check-issue-numbers: FAIL", file=sys.stderr)
        for hit in hits:
            print(f"  {hit}", file=sys.stderr)
        print(
            "\n  Two lanes took the same issue number from stale views of main. Renumber the\n"
            "  new issue (and its slug references), or edit the existing issue under the slug\n"
            "  main already has for that number. Renaming that same issue (same file, same\n"
            "  created_at, new slug) passes. See #951 mb-id-collision-guard.",
            file=sys.stderr,
        )
        return 1
    print(f"check-issue-numbers: ok — no issue number collides with {base}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
