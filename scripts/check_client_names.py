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

See `#86 scrub-client-names`.

The same scan refuses one company's internal tooling named in public text: its command-line client
invoked by a dotted subcommand, the company named as an organisation, and its monorepo. A live-hint
example, its test and two README passages once named all three; describe "a vendor CLI" and "a
managed runtime" instead. See `#366 public-internal-names`.

Usage:
    python3 scripts/check_client_names.py
    python3 scripts/check_client_names.py --self-test
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

#: The client projects, case-insensitively, so `deepscry-bot`, `DeepScryFoo` and `dev-hermit`
#: are all caught while `thermite` and `hermitage` are not.
#:
#: The trailing guard is `[sS]?(?![a-z])` rather than a plain `\b`, because `\b` does not sit
#: between `y` and `F`: `\bDeepScry\b` misses `DeepScryFoo` entirely, and a name glued to a
#: CamelCase suffix is exactly how one survived in a test fixture. Refusing only a LOWERCASE
#: continuation keeps `hermitage` out while still catching a CamelCase or hyphenated compound,
#: and the optional `s` keeps the plural.
#:
#: The case-fold is SCOPED to the name with `(?i:...)` instead of being a flag on the whole
#: pattern. Under a global `re.IGNORECASE` the lookahead `[a-z]` also matches `A-Z`, which turns
#: "not followed by a lowercase letter" into "not followed by a letter" and silently reinstates
#: the CamelCase hole this trailing guard exists to close.
FORBIDDEN = re.compile(r"\b(?i:DeepScry|Hermit)[sS]?(?![a-z])")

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
        done = subprocess.run(argv, cwd=root, capture_output=True, text=True, check=False, env=_clean_git_env())
        if done.returncode != 0:
            raise SystemExit(
                f"check-client-names: `{' '.join(argv)}` failed:\n{done.stderr.strip()}"
            )
        names.update(name for name in done.stdout.split("\0") if name)
    return sorted(names)


def _matches(path: Path, prose: bool = False, exempt_host: bool = False) -> tuple[list[tuple[int, str]], list[tuple[int, str]], list[tuple[int, str]]]:
    """(client hits, internal hits, host-class hits), each `(line number, line)`.

    Split by pattern, not by line: an allowlisted file that defines client
    names can still be caught carrying a hostname on the same line.
    Decoding replaces bad bytes, since every pattern is distinctive ASCII
    and one latin-1 byte must not exempt a file.
    """
    try:
        text = path.read_bytes().decode("utf-8", errors="replace")
    except OSError:
        return [], [], []
    host_patterns = [] if exempt_host else [SCRUBBED_EVERYWHERE] + ([] if prose else [CODE_ONLY])
    lines = text.split("\n")
    def collect(patterns: list[re.Pattern[str]]) -> list[tuple[int, str]]:
        found: set[tuple[int, str]] = set()
        for pattern in patterns:
            for match in pattern.finditer(text):
                number = text.count("\n", 0, match.start()) + 1
                found.add((number, lines[number - 1].strip()))
        return sorted(found)
    return collect([FORBIDDEN]), collect([INTERNAL]), collect(host_patterns)


def violations(names: list[str], root: Path) -> tuple[list[str], list[str]]:
    """Return `(hits, stale)`: forbidden occurrences, and exemptions that are no longer earned."""
    hits: list[str] = []
    exercised: set[str] = set()
    for name in names:
        if SCRUBBED_EVERYWHERE.search(name) or (not _is_prose(name) and CODE_ONLY.search(name)):
            hits.append(f"{name}: filename carries a scrubbed name")
        client, internal, host = _matches(
            root / name, prose=_is_prose(name),
            exempt_host=name == "scripts/check_client_names.py")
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
        try:
            text = (root / name).read_bytes().decode("utf-8", errors="replace")
        except OSError:
            continue
        area = _area(name)
        for cls, pattern in DRIFT_CLASSES.items():
            counts[cls][area] += len(pattern.findall(text))
    return counts


def drift_report(names: list[str], root: Path) -> str:
    """The weekly drift report: one markdown table a scheduler can post.

    Occurrences, not lines; areas match enforcement (scripts under dated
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


def _clean_git_env() -> dict[str, str]:
    """The caller's environment without git location/config variables:
    an ambient GIT_DIR must not redirect a scan or a fixture into
    somebody else's repository."""
    import os
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


def _git(*argv: str, root: Path = REPO_ROOT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(("git", *argv), cwd=root, capture_output=True, text=True,
                          check=False, env=_clean_git_env())


def landing_messages(explicit: str | None, root: Path = REPO_ROOT) -> tuple[str, list[tuple[str, str]]] | None:
    """Messages in merge-base(base, HEAD)..HEAD, as the confidential
    checker scans them; None when no base resolves."""
    import os
    explicit = explicit or os.environ.get("VALIDATE_BASE")
    candidates = [explicit] if explicit else ["origin/main"]
    base = next((c for c in candidates if c and _git("rev-parse", "--verify", c, root=root).returncode == 0), None)
    if base is None:
        return ("unresolvable:" + str(explicit), []) if explicit else None
    mb = _git("merge-base", base, "HEAD", root=root)
    if mb.returncode != 0 or not mb.stdout.strip():
        return ("unresolvable:" + str(explicit or base), [])
    listed = _git("rev-list", f"{mb.stdout.strip() or base}..HEAD", root=root)
    if listed.returncode != 0:
        return ("unresolvable:" + str(explicit or base), [])
    out = []
    for sha in listed.stdout.splitlines():
        shown = _git("log", "-1", "--format=%B", sha, root=root)
        if shown.returncode == 0:
            out.append((sha, shown.stdout))
    return base, out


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
        env = {**_clean_git_env(), "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
        def _run(*a: str) -> None:
            subprocess.run(("git", *a), cwd=repo, env=env, capture_output=True, check=True)
        _run("init", "-q"); _run("commit", "-q", "--allow-empty", "-m", "base")
        _run("commit", "-q", "--allow-empty", "-m", "#86 x: devbig999.com")
        landed = landing_messages("HEAD~1", root=repo)
        expect(landed is not None and len(landed[1]) == 1
               and bool(commit_message_violations(landed[1][0][1])), "landing range fixture")
        bogus = landing_messages("bogus", root=repo)
        expect(bogus is not None and bogus[0].startswith("unresolvable:"), "explicit base fails closed")
        tree = subprocess.run(("git", "mktree"), cwd=repo, env=env, input="",
                              capture_output=True, text=True, check=True).stdout.strip()
        orphan_sha = subprocess.run(("git", "commit-tree", tree, "-m", "orphan"), cwd=repo,
                                    env=env, capture_output=True, text=True, check=True).stdout.strip()
        orphan = landing_messages(orphan_sha, root=repo)
        expect(orphan is not None and orphan[0].startswith("unresolvable:"),
               "a real orphan base fails closed, not open")
        import os as _os2
        _saved = _os2.environ.pop("VALIDATE_BASE", None)
        try:
            expect(landing_messages(None, root=repo) is None, "absent default base means not scanned")
        finally:
            if _saved is not None:
                _os2.environ["VALIDATE_BASE"] = _saved
        (repo / "tracked.txt").write_text("x", encoding="utf-8")
        _os2.environ["GIT_DIR"] = str(root / "elsewhere" / ".git")
        try:
            expect("tracked.txt" in repo_files(root=repo),
                   "repo_files judges its own root under an ambient GIT_DIR")
        finally:
            _os2.environ.pop("GIT_DIR", None)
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
    print("check-client-names --self-test: PASSED (52 controls)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--self-test", action="store_true", help="check the guard offline, then exit")
    parser.add_argument("--base", default=None,
                        help="landing-range base for the commit-message scan (default $VALIDATE_BASE, then origin/main)")
    parser.add_argument("--drift-report", action="store_true",
                        help="print the weekly markdown drift table (allowed classes included), then exit")
    args = parser.parse_args(argv)

    if args.self_test and args.drift_report:
        parser.error("--self-test and --drift-report are mutually exclusive")
    if args.self_test:
        return self_test()
    names = repo_files()
    if args.drift_report:
        print(drift_report(names, REPO_ROOT), end="")
        return 0
    hits, stale = violations(names, REPO_ROOT)
    landing = landing_messages(args.base)
    if landing is None:
        print("check-client-names: commit messages not scanned (no base ref resolves)", file=sys.stderr)
    elif landing[0].startswith("unresolvable:"):
        print(f"check-client-names: FAIL explicit base {landing[0][13:]} does not resolve", file=sys.stderr)
        return 1
    if landing is not None:
        _base, messages = landing
        hits += [f"commit {sha[:12]}: {n} banned form(s) in the message"
                 for sha, text in messages if (n := commit_message_violations(text))]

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

    print(f"check-client-names: ok — {len(names)} files name no consuming project")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
