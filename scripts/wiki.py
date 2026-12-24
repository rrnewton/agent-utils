#!/usr/bin/env python3
"""Search this repository's wiki and docs by paragraph, section or article.

Markdown in git is the truth and this tool is a derived view over it
(#3101 dreaming-wiki, first slice). SQLite's FTS5 module does the ranking,
because writing a search engine isn't the job; what's owned here is only
what no existing tool knows about, which is this repository's units, its
dates and its sliding window. The governing plan,
``ai_docs/plans/2026-12-14-dreaming-wiki.md``, carries the
competitor-by-competitor reasons and the triggers for adopting something
bigger later.

The default scope is the window, not the graveyard. Settled material is
always in -- ``AGENTS.md``, ``ai_docs/AGENTS.md``, ``common/docs/`` and
``skills/`` are current by definition -- while ``ai_docs/`` is windowed:
wiki pages updated or linked within 90 days, plans an open issue still
cites, reports from the last 45 days, reference a windowed wiki page links
to, and one hop of links from any of those. Archived and superseded
material is never in the window, not even when something links to it;
``--all`` is one flag away.

Usage:
    python3 scripts/wiki.py search "how does a routine change land"
    python3 scripts/wiki.py search --para --since 2026-12-01 "health sweep"
    python3 scripts/wiki.py search --all --article "team restore"
    python3 scripts/wiki.py index          # regenerate ai_docs/wiki/INDEX.md
    python3 scripts/wiki.py quickstart

Exit 0 with hits, 1 with none, 2 for a usage error or a Python build
without FTS5 (the refusal names ripgrep, which needs no index at all).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sqlite3
import subprocess
import sys
from dataclasses import dataclass
from datetime import date, timedelta
from pathlib import Path

WIKI_WINDOW_DAYS = 90
REPORT_WINDOW_DAYS = 45
CORPUS_DIRS = ("ai_docs", "common/docs", "skills")
CORPUS_FILES = ("AGENTS.md",)
#: The layers that are current by definition, so the window never drops them.
SETTLED_PREFIXES = ("common/docs/", "skills/")
SETTLED_FILES = frozenset({"AGENTS.md", "ai_docs/AGENTS.md"})
#: Status values that keep a document out of the default window.
HELD_BACK = frozenset({"archived", "superseded", "stale"})
INDEX_SCHEMA = "1"

_STOPWORDS = frozenset(
    "a an and are as at be by can could did do does for from has have how "
    "i if in into is it its may must never no not of on or our should so "
    "than that the their them then there these they this to was we what "
    "when where which who why will with would you your".split()
)
_HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
_FENCE = re.compile(r"^(\s*)(```+|~~~+)")
_DATED = re.compile(r"(20\d{2})-(\d{2})-(\d{2})")
_COMPACT_DATED = re.compile(r"(?<![0-9])(20\d{2})(\d{2})(\d{2})(?![0-9])")
_MD_LINK = re.compile(r"\]\(\s*<?([^)\s>]+)")
_BARE_PATH = re.compile(r"(?:ai_docs|common/docs|skills)/[\w./-]+\.md")
_WORD = re.compile(r"[^\W_]+", re.UNICODE)


@dataclass(frozen=True)
class Doc:
    """One markdown file: where it is, how old it is, and what it says."""

    path: str
    date: date
    status: str
    title: str
    body: str
    links: frozenset[str]
    front_matter: dict[str, object]
    content_hash: str


@dataclass(frozen=True)
class Unit:
    kind: str  # para, section or article
    ordinal: int
    trail: tuple[str, ...]
    text: str


# ---------------------------------------------------------------- front matter

def parse_front_matter(text: str) -> tuple[dict[str, object], str]:
    """Read the small YAML subset this repository writes, and return the body.

    Scalars, inline lists and ``- item`` lists are all the wiki schema and
    the issue tracker use. Anything richer would need a YAML dependency to
    read three fields, so a line this doesn't understand is ignored rather
    than guessed at.
    """
    if not text.startswith("---\n"):
        return {}, text
    end = text.find("\n---\n", 4)
    if end < 0:
        # A file that opens a block and never closes it hasn't got front
        # matter; it's got a horizontal rule at the top.
        return {}, text
    block, body = text[4:end], text[end + 5:]
    fields: dict[str, object] = {}
    current: str | None = None
    for line in block.splitlines():
        item = re.match(r"^\s+-\s+(.*)$", line) or re.match(r"^-\s+(.*)$", line)
        if item and current is not None:
            existing = fields.get(current)
            values = existing if isinstance(existing, list) else []
            values.append(_scalar(item.group(1)))
            fields[current] = values
            continue
        pair = re.match(r"^([A-Za-z_][\w-]*):\s*(.*)$", line)
        if not pair:
            current = None
            continue
        key, raw = pair.group(1), pair.group(2).strip()
        current = key
        if raw.startswith("[") and raw.endswith("]"):
            inner = raw[1:-1].strip()
            fields[key] = [_scalar(part) for part in inner.split(",")] if inner else []
        elif raw:
            fields[key] = _scalar(raw)
        else:
            fields[key] = []
    return fields, body


def _scalar(raw: str) -> str:
    value = raw.strip()
    if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
        return value[1:-1]
    return value


def _field(fields: dict[str, object], key: str) -> str | None:
    value = fields.get(key)
    return value if isinstance(value, str) and value else None


def _list_field(fields: dict[str, object], key: str) -> list[str]:
    value = fields.get(key)
    if isinstance(value, list):
        return [item for item in value if isinstance(item, str)]
    return [value] if isinstance(value, str) and value else []


# ------------------------------------------------------------------- splitting

def _lines_with_fences(body: str) -> list[tuple[str, bool]]:
    """Each line, flagged when it's inside a fenced code block or is a fence."""
    out: list[tuple[str, bool]] = []
    fence: str | None = None
    for line in body.splitlines():
        match = _FENCE.match(line)
        if fence is None and match:
            fence = match.group(2)[:3]
            out.append((line, True))
        elif fence is not None:
            out.append((line, True))
            if match and match.group(2)[:3] == fence:
                fence = None
        else:
            out.append((line, False))
    return out


def split_units(body: str) -> list[Unit]:
    """Split a body into paragraph, section and article units.

    A paragraph is a blank-line block with code fences kept whole, and a
    heading isn't a paragraph -- it's the trail the paragraphs under it
    carry. A section runs from its heading to the next heading of the same
    or a higher level, so it includes its own subsections; text before the
    first heading is a preamble section with an empty trail. The article
    is the whole body. Ordinals follow document order within each kind, so
    ranking ties break the same way on every run.
    """
    lines = _lines_with_fences(body)
    headings: list[tuple[int, int, str]] = []  # line index, level, title
    for index, (line, fenced) in enumerate(lines):
        match = None if fenced else _HEADING.match(line)
        if match:
            headings.append((index, len(match.group(1)), match.group(2)))

    def trail_at(index: int) -> tuple[str, ...]:
        stack: list[tuple[int, str]] = []
        for at, level, title in headings:
            if at > index:
                break
            while stack and stack[-1][0] >= level:
                stack.pop()
            stack.append((level, title))
        return tuple(title for _, title in stack)

    units: list[Unit] = []
    # Paragraphs.
    block: list[str] = []
    block_at = 0
    ordinal = 0

    def flush_block() -> None:
        nonlocal ordinal, block
        text = "\n".join(block).strip()
        block = []
        if text:
            units.append(Unit("para", ordinal, trail_at(block_at), text))
            ordinal += 1

    heading_lines = {at for at, _, _ in headings}
    for index, (line, fenced) in enumerate(lines):
        if index in heading_lines:
            flush_block()
            continue
        if not line.strip() and not fenced:
            flush_block()
            continue
        if not block:
            block_at = index
        block.append(line)
    flush_block()

    # Sections.
    starts: list[tuple[int, int]] = []  # line index, level (0 for preamble)
    # The preamble is everything before the first section: a title and the
    # introduction under it, which often carries the document's whole point.
    section_starts = [at for at, level, _ in headings
                      if level > 1 or not any(l > 1 for _, l, _ in headings)]
    first = section_starts[0] if section_starts else len(lines)
    if any(line.strip() for line, _ in lines[:first]):
        starts.append((0, 0))
    deeper = any(level > 1 for _, level, _ in headings)
    starts.extend((at, level) for at, level, _ in headings
                  if level > 1 or not deeper)
    for position, (at, level) in enumerate(starts):
        stop = len(lines)
        if level == 0:
            stop = first
        else:
            for later_at, later_level, _ in headings:
                if later_at > at and later_level <= level:
                    stop = later_at
                    break
        text = "\n".join(line for line, _ in lines[at:stop]).strip()
        if text:
            trail = trail_at(at) if level else tuple(
                title for h_at, h_level, title in headings if h_at < first and h_level == 1)[:1]
            units.append(Unit("section", position, trail, text))

    # The article.
    whole = body.strip()
    if whole:
        title = next((t for _, level, t in headings if level == 1), None)
        units.append(Unit("article", 0, (title,) if title else (), whole))
    return units


# ---------------------------------------------------------------------- corpus

def _git_dates(root: Path) -> dict[str, date]:
    """The last commit date per corpus path, from one ``git log`` pass.

    A checkout that isn't a git repository, or a git that isn't there, just
    means undated files fall back to their modification time. Search
    shouldn't refuse to work over a tarball.
    """
    try:
        run = subprocess.run(
            ["git", "-C", str(root), "log", "--format=@%cs", "--name-only",
             "--", *CORPUS_DIRS, *CORPUS_FILES],
            capture_output=True, text=True, timeout=60, check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return {}
    if run.returncode != 0:
        return {}
    dates: dict[str, date] = {}
    current: date | None = None
    for line in run.stdout.splitlines():
        if line.startswith("@"):
            try:
                current = date.fromisoformat(line[1:].strip())
            except ValueError:
                current = None
        elif line.strip() and current is not None:
            dates.setdefault(line.strip(), current)
    return dates


def _path_date(path: str) -> date | None:
    """The date a filename carries, else the dated directory holding it."""
    parts = path.split("/")
    for part in [parts[-1], *reversed(parts[:-1])]:
        for pattern in (_DATED, _COMPACT_DATED):
            match = pattern.search(part)
            if match:
                try:
                    return date(*(int(p) for p in match.groups()))
                except ValueError:
                    continue
    return None


def _status(path: str, fields: dict[str, object]) -> str:
    declared = _field(fields, "status")
    if declared:
        return declared
    if "/archived/" in f"/{path}":
        return "archived"
    if "/superseded/" in f"/{path}":
        return "superseded"
    return "current"


def _resolve_link(source: str, target: str) -> str | None:
    """A markdown link target as a repository path, or None when it isn't one."""
    target = target.split("#", 1)[0]
    if not target.endswith(".md") or "://" in target or target.startswith(("mailto:", "/")):
        return None
    base = Path(source).parent
    joined = Path(os.path.normpath(base / target))
    text = joined.as_posix()
    return None if text.startswith("../") else text


def load_corpus(root: Path) -> dict[str, Doc]:
    """Every markdown document in scope, keyed by repository-relative path.

    The filesystem is read rather than ``git ls-files``, because a page the
    dream just wrote and hasn't committed yet is exactly the page someone
    will search for.
    """
    paths: list[str] = []
    for name in CORPUS_DIRS:
        directory = root / name
        if directory.is_dir():
            paths.extend(
                p.relative_to(root).as_posix()
                for p in sorted(directory.rglob("*.md"))
                if p.is_file() and not p.is_symlink()
            )
    paths.extend(name for name in CORPUS_FILES if (root / name).is_file())
    git_dates: dict[str, date] | None = None
    docs: dict[str, Doc] = {}
    for path in sorted(set(paths)):
        raw = (root / path).read_bytes()
        text = raw.decode("utf-8", "replace")
        fields, body = parse_front_matter(text)
        declared = _field(fields, "updated") or _field(fields, "date")
        when: date | None = None
        if declared:
            try:
                when = date.fromisoformat(declared[:10])
            except ValueError:
                when = None
        when = when or _path_date(path)
        if when is None:
            if git_dates is None:
                git_dates = _git_dates(root)
            when = git_dates.get(path)
        if when is None:
            when = date.fromtimestamp((root / path).stat().st_mtime)
        links = {p for t in _MD_LINK.findall(body) if (p := _resolve_link(path, t))}
        links.update(_BARE_PATH.findall(body))
        for key in ("sources", "supersedes"):
            for item in _list_field(fields, key):
                links.update(_BARE_PATH.findall(item))
                if (resolved := _resolve_link(path, item)) is not None:
                    links.add(resolved)
        title = next(
            (m.group(2) for line, fenced in _lines_with_fences(body)
             if not fenced and (m := _HEADING.match(line)) and len(m.group(1)) == 1),
            Path(path).stem,
        )
        docs[path] = Doc(
            path=path, date=when, status=_status(path, fields), title=title,
            body=body, links=frozenset(links), front_matter=fields,
            content_hash=hashlib.sha256(raw).hexdigest(),
        )
    return docs


def cited_plans(root: Path) -> set[str]:
    """Plans an open issue still cites, read from the local issue tracker."""
    issues = root / ".minibeads" / "issues"
    cited: set[str] = set()
    if not issues.is_dir():
        return cited
    for issue in sorted(issues.glob("*.md")):
        text = issue.read_text(encoding="utf-8", errors="replace")
        fields, _ = parse_front_matter(text)
        if _field(fields, "status") != "open":
            continue
        cited.update(p for p in _BARE_PATH.findall(text) if p.startswith("ai_docs/plans/"))
    return cited


def window(docs: dict[str, Doc], cited: set[str], today: date) -> dict[str, str]:
    """The default scope, each path with the rule that let it in.

    One hop of links, not the closure, because the closure of a well-linked
    corpus is the corpus. Held-back material -- archived, superseded, a
    wiki page marked stale -- never enters, whatever links to it, and the
    redirect stubs in ``ai_docs/transient/`` stay out too: they exist so old
    links keep working, and as search results they're noise with a date.
    Changelogs and rendered guides stay out for neighbouring reasons. A
    changelog's file date is recent while its entries are history, and its
    dense little sections out-rank the current answer they describe the
    change to; a rendered guide is a generated copy of a template that's
    already in. All of them remain one ``--all`` away.
    """
    reasons: dict[str, str] = {}

    def admit(path: str, reason: str) -> None:
        doc = docs.get(path)
        if doc is None or doc.status in HELD_BACK or path.startswith("ai_docs/transient/"):
            return
        if Path(path).name == "CHANGELOG.md" or "/rendered/" in path:
            return
        reasons.setdefault(path, reason)

    for path in docs:
        if path in SETTLED_FILES or path.startswith(SETTLED_PREFIXES):
            admit(path, "settled")
    wiki_recent = today - timedelta(days=WIKI_WINDOW_DAYS)
    linked_recently = {
        target
        for doc in docs.values() if doc.date >= wiki_recent and doc.status not in HELD_BACK
        for target in doc.links
    }
    for path, doc in docs.items():
        if path.startswith("ai_docs/wiki/") and Path(path).name not in ("SCHEMA.md", "INDEX.md", "RELATED_WORK.md"):
            if doc.date >= wiki_recent or path in linked_recently:
                admit(path, "wiki")
        elif path.startswith("ai_docs/plans/") and path in cited:
            admit(path, "plan an open issue cites")
        elif path.startswith("ai_docs/reports/"):
            if doc.date >= today - timedelta(days=REPORT_WINDOW_DAYS):
                admit(path, "recent report")
    # The schema explains the layer itself, so it rides with any wiki at all.
    if any(p.startswith("ai_docs/wiki/") for p in reasons):
        admit("ai_docs/wiki/SCHEMA.md", "wiki schema")
        admit("ai_docs/wiki/RELATED_WORK.md", "wiki schema")
    for path in list(reasons):
        if path.startswith("ai_docs/wiki/"):
            for target in docs[path].links:
                if target.startswith("ai_docs/reference/"):
                    admit(target, "reference a wiki page links to")
    for path in list(reasons):
        # Settled pages link all over history; the hop is for the windowed
        # seeds, whose citations are the point of the exercise.
        if reasons[path] == "settled":
            continue
        for target in sorted(docs[path].links):
            admit(target, f"linked from {path}")
    return dict(sorted(reasons.items()))


# ----------------------------------------------------------------------- index

class NoFts5(Exception):
    """This Python build's SQLite hasn't got the full-text module."""


def probe_fts5(connection: sqlite3.Connection) -> None:
    try:
        connection.execute("CREATE VIRTUAL TABLE IF NOT EXISTS _fts5_probe USING fts5(x)")
        connection.execute("DROP TABLE _fts5_probe")
    except sqlite3.OperationalError as error:
        raise NoFts5(
            "this Python build's SQLite has no FTS5 module, so wiki search "
            "can't rank anything. Use ripgrep instead, which needs no index: "
            "rg -n 'your terms' ai_docs common/docs skills AGENTS.md "
            f"(SQLite said: {error})"
        ) from error


def default_db(root: Path) -> Path:
    cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    key = hashlib.sha256(str(root.resolve()).encode()).hexdigest()[:16]
    return cache / "agent-utils-wiki" / f"{key}.sqlite"


def open_index(db_path: Path, docs: dict[str, Doc]) -> sqlite3.Connection:
    """The disposable index, refreshed for exactly the hashes that moved."""
    db_path.parent.mkdir(parents=True, exist_ok=True)
    connection = sqlite3.connect(db_path, timeout=10)
    probe_fts5(connection)
    connection.executescript(
        """
        CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
        CREATE TABLE IF NOT EXISTS files (path TEXT PRIMARY KEY, hash TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS units (
            id INTEGER PRIMARY KEY, path TEXT NOT NULL, kind TEXT NOT NULL,
            ordinal INTEGER NOT NULL, trail TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS units_path ON units(path);
        """
    )
    row = connection.execute("SELECT value FROM meta WHERE key = 'schema'").fetchone()
    if row is None or row[0] != INDEX_SCHEMA:
        connection.executescript(
            "DROP TABLE IF EXISTS units_fts; DELETE FROM units; DELETE FROM files;"
        )
        connection.execute(
            "CREATE VIRTUAL TABLE units_fts USING fts5(heading, body, "
            "tokenize='porter unicode61')"
        )
        connection.execute(
            "INSERT OR REPLACE INTO meta VALUES ('schema', ?)", (INDEX_SCHEMA,)
        )
    stored = dict(connection.execute("SELECT path, hash FROM files").fetchall())
    changed = [p for p, d in docs.items() if stored.get(p) != d.content_hash]
    gone = [p for p in stored if p not in docs]
    with connection:
        for path in sorted(gone + changed):
            ids = [r[0] for r in connection.execute(
                "SELECT id FROM units WHERE path = ?", (path,))]
            connection.executemany("DELETE FROM units_fts WHERE rowid = ?",
                                   [(i,) for i in ids])
            connection.execute("DELETE FROM units WHERE path = ?", (path,))
            connection.execute("DELETE FROM files WHERE path = ?", (path,))
        for path in sorted(changed):
            doc = docs[path]
            connection.execute("INSERT INTO files VALUES (?, ?)", (path, doc.content_hash))
            for unit in split_units(doc.body):
                cursor = connection.execute(
                    "INSERT INTO units (path, kind, ordinal, trail) "
                    "VALUES (?, ?, ?, ?)",
                    (path, unit.kind, unit.ordinal,
                     json.dumps(list(unit.trail))),
                )
                connection.execute(
                    "INSERT INTO units_fts (rowid, heading, body) VALUES (?, ?, ?)",
                    (cursor.lastrowid, " ".join(unit.trail), unit.text),
                )
    return connection


@dataclass(frozen=True)
class Hit:
    path: str
    trail: tuple[str, ...]
    date: date
    status: str
    kind: str
    rank: float
    text: str


def fts_query(query: str) -> str | None:
    """Plain words in, an FTS5 expression out.

    Terms are ORed and BM25 does the rest, because a real question --
    "how does a routine change land here" -- contains words no single
    section holds together, and an AND would answer it with silence.
    Common glue words are dropped unless the query is nothing else.
    Quoting each term means punctuation in the question can't smuggle in
    FTS5 operators; ripgrep is there for anyone who wants a real pattern.
    """
    words = [w.lower() for w in _WORD.findall(query)]
    terms = [w for w in words if w not in _STOPWORDS] or words
    unique = list(dict.fromkeys(terms))
    if not unique:
        return None
    return " OR ".join(f'"{term}"' for term in unique)


def search(connection: sqlite3.Connection, docs: dict[str, Doc], query: str, *,
           kind: str, allowed: set[str] | None, since: date | None,
           limit: int) -> list[Hit]:
    expression = fts_query(query)
    if expression is None:
        return []
    rows = connection.execute(
        "SELECT u.path, u.trail, units_fts.body, u.ordinal, bm25(units_fts, 5.0, 1.0) "
        "FROM units_fts JOIN units u ON u.id = units_fts.rowid "
        "WHERE units_fts MATCH ? AND u.kind = ?",
        (expression, kind),
    ).fetchall()
    hits: list[tuple[float, str, int, Hit]] = []
    for path, trail, text, ordinal, rank in rows:
        doc = docs.get(path)
        if doc is None:
            continue
        if allowed is not None and path not in allowed:
            continue
        if since is not None and doc.date < since:
            continue
        hit = Hit(path, tuple(json.loads(trail)), doc.date, doc.status,
                  kind, float(rank), text)
        # Rank first, then path and document order, so two runs on one tree
        # agree byte for byte even when BM25 ties.
        hits.append((float(rank), path, int(ordinal), hit))
    hits.sort(key=lambda item: item[:3])
    found = [hit for *_, hit in hits]
    return found[:limit] if limit > 0 else found


# ------------------------------------------------------------------------- cli

QUICKSTART = """\
wiki -- search this repository's docs by the piece you actually need

The problem isn't finding a file, it's paying for the whole file when one
section answers the question, and not knowing whether that section is
current. This searches paragraphs, sections or whole articles over the
wiki, the settled docs, the skills and the recent working docs, and every
hit says where it came from, under which headings, how old it is and what
state it's in.

    python3 scripts/wiki.py search "how does a routine change land"
    python3 scripts/wiki.py search --para "health sweep"
    python3 scripts/wiki.py search --since 2026-12-01 "slot heartbeat"
    python3 scripts/wiki.py search --all "team restore"   # archived too

Four things to know:

1. The default scope is a sliding window, so old and archived material
   doesn't compete with current answers. `--all` removes the window;
   the `window` command lists what's in it and why.
2. Sections are the default unit. `--para` is tighter, `--article` is the
   whole document, and queries are plain words or a whole question.
3. The index is disposable and lives in your cache directory, keyed by
   content hash. Delete it whenever you like; markdown in git is the truth.
4. There's no dependency beyond Python's standard library. If a build
   hasn't got SQLite FTS5, the tool says so and points at ripgrep.

`userguide` has the window rules and the output contract in full.
"""

USERGUIDE = """\
wiki -- the complete reference

WHAT IT SEARCHES
  AGENTS.md, ai_docs/, common/docs/ and skills/, markdown only, read from
  the filesystem so an uncommitted page is findable. The issue tracker
  isn't corpus; open issues only vote on which plans stay in the window.

UNITS
  --section (default)  a heading to the next heading of the same or a
                       higher level, subsections included; text before
                       the first heading is a preamble section
  --para               a blank-line block, code fences kept whole
  --article            the whole document body
  Front matter never appears in a unit. It supplies the date and status.

THE WINDOW
  Settled material is always in: AGENTS.md, ai_docs/AGENTS.md,
  common/docs/ and skills/. The ai_docs/ layers are windowed -- wiki pages
  updated or linked within 90 days, plans an open issue still cites,
  reports from the last 45 days, reference a windowed wiki page links to,
  and one hop of links from those seeds. Archived, superseded and stale
  material never enters, not even through a link, and neither do the
  redirect stubs in ai_docs/transient/, changelogs (recent file,
  historical entries) and rendered guides (generated copies of templates
  already in). `--all` searches everything.
  `wiki.py window` prints each admitted path with the rule that let it in,
  which is how you check the dream's idea of current against your own.

DATES AND STATUS
  Front matter first (`updated`, then `date`; `status` as declared), else
  the dated filename or directory, else the last commit touching the
  file, else the modification time for a file git hasn't seen. Status
  falls back to the partition: archived under archived/, superseded
  under superseded/, current otherwise. `--since` reads the same date
  the row prints, so the two can't disagree.

QUERIES AND RANKING
  Plain words, or a whole question. Terms are ORed, glue words dropped,
  and SQLite FTS5's BM25 ranks the units, with heading matches weighted
  above body matches and a Porter stemmer so "land" finds "landing".
  Punctuation can't inject FTS5 operators; use ripgrep for real patterns.

OUTPUT
  One block per hit, `path | heading > trail | date | status` and then
  the unit text, in rank order with ties broken by path and document
  order. Two runs on one tree agree byte for byte. `--json` prints the
  same rows with the rank included, for scripts and for the eval.

COMMANDS
  search   the search above; exit 1 when nothing matches
  window   list the default scope and the rule behind each path
  index    regenerate ai_docs/wiki/INDEX.md, one line per current page;
           `--check` instead fails when the committed index has drifted
  eval     run the frozen questions from the plan and print the raw rows
           the eval report scores (see the report for what they mean)
  quickstart, userguide

OPTIONS THAT APPLY EVERYWHERE
  --root PATH    the repository to read (default: this script's repository)
  --today DATE   judge the window as of this date, for repeatable runs
  --db PATH      put the disposable index here instead of the cache directory
"""


def _print_hits(hits: list[Hit], as_json: bool) -> None:
    if as_json:
        print(json.dumps(
            [{"path": h.path, "heading_trail": list(h.trail),
              "date": h.date.isoformat(), "status": h.status, "kind": h.kind,
              "rank": h.rank, "text": h.text} for h in hits],
            indent=2, ensure_ascii=False))
        return
    for number, hit in enumerate(hits):
        if number:
            print("\n---\n")
        print(f"{hit.path} | {' > '.join(hit.trail) or '-'} | "
              f"{hit.date.isoformat()} | {hit.status}\n")
        print(hit.text)


def render_index(docs: dict[str, Doc], today: date) -> str:
    """INDEX.md: one line per current wiki page, generated, never hand-edited."""
    lines = [
        "# Wiki index",
        "",
        "Generated by `python3 scripts/wiki.py index`. Don't hand-edit it;",
        "edit the page, then regenerate. One line per current page, in path",
        "order, so the diff of a dreaming pass shows exactly what moved.",
        "",
    ]
    pages = [d for p, d in sorted(docs.items())
             if p.startswith("ai_docs/wiki/")
             and Path(p).name not in ("SCHEMA.md", "INDEX.md", "RELATED_WORK.md")
             and d.status == "current"]
    for doc in pages:
        sources = len(_list_field(doc.front_matter, "sources"))
        lines.append(
            f"- [{doc.title}]({Path(doc.path).name}) -- updated "
            f"{doc.date.isoformat()}, {sources} source{'s' if sources != 1 else ''}"
        )
    if not pages:
        lines.append("No current pages yet.")
    _ = today  # The index lists current pages, windowed or not; see SCHEMA.md.
    return "\n".join(lines) + "\n"


def frozen_questions(root: Path) -> list[str]:
    """The 30 questions, read from the plan so they can't drift separately."""
    plan = root / "ai_docs/plans/2026-12-14-dreaming-wiki.md"
    text = plan.read_text(encoding="utf-8")
    marker = "Frozen questions, first set"
    if marker not in text:
        raise SystemExit(f"can't find the frozen questions in {plan}")
    questions = []
    for line in text.split(marker, 1)[1].splitlines():
        match = re.match(r"^(\d+)\.\s+(.*\S)\s*$", line)
        if match:
            questions.append(match.group(2))
            if len(questions) == 30:
                break
        elif questions and line.startswith("## "):
            break
    if len(questions) != 30:
        raise SystemExit(f"the plan should hold 30 frozen questions, found {len(questions)}")
    return questions


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="wiki",
        description="Search this repository's wiki and docs by paragraph, "
                    "section or article, over a sliding window by default. "
                    "Run `quickstart` first if you haven't used it.",
    )
    parser.add_argument("--root", type=Path, default=None,
                        help="repository to read (default: the one holding this script)")
    parser.add_argument("--today", default=None, metavar="YYYY-MM-DD",
                        help="judge the window as of this date (default: today); "
                             "the eval pins it so runs are repeatable")
    parser.add_argument("--db", type=Path, default=None,
                        help="disposable index path (default: under "
                             "$XDG_CACHE_HOME/agent-utils-wiki/)")
    sub = parser.add_subparsers(dest="command", required=True)

    find = sub.add_parser("search", help="search the window, or everything with --all",
                          description="Print matching units, best first, each with its "
                                      "path, heading trail, date and status. Exit 1 "
                                      "when nothing matches.")
    units = find.add_mutually_exclusive_group()
    units.add_argument("--para", action="store_true",
                       help="paragraph units: blank-line blocks, fences whole")
    units.add_argument("--section", action="store_true",
                       help="section units (the default): a heading and all under it")
    units.add_argument("--article", action="store_true",
                       help="whole documents")
    find.add_argument("--since", metavar="YYYY-MM-DD", default=None,
                      help="only documents dated on or after this date, reading "
                           "the same date each row prints")
    find.add_argument("--all", action="store_true", dest="everything",
                      help="search archived, superseded, stale and out-of-window "
                           "material too, instead of the default window")
    find.add_argument("--limit", type=int, default=10, metavar="N",
                      help="most hits to print (default 10; 0 means no limit)")
    find.add_argument("--json", action="store_true",
                      help="print rows as JSON, rank included")
    find.add_argument("query", nargs="+",
                      help="plain words, or a whole question in quotes")

    listing = sub.add_parser("window", help="list the default scope and why each path is in")
    listing.add_argument("--json", action="store_true", help="print the map as JSON")

    index = sub.add_parser("index", help="regenerate ai_docs/wiki/INDEX.md")
    index.add_argument("--check", action="store_true",
                       help="fail, writing nothing, when the committed index "
                            "doesn't match the current pages")

    evaluate = sub.add_parser(
        "eval", help="run the plan's 30 frozen questions and print raw rows",
        description="Retrieval only: for each frozen question, the top hits "
                    "as JSON. Scoring lives in the eval report, because what "
                    "counts as the right source is a judgement this tool "
                    "shouldn't bake in.")
    evaluate.add_argument("--all", action="store_true", dest="everything",
                          help="the raw arm: no window at all")
    evaluate.add_argument("--limit", type=int, default=5, metavar="N",
                          help="hits per question (default 5)")
    evaluate.add_argument("--para", action="store_true",
                          help="paragraph units instead of sections, which is "
                               "the token-cost arm of the comparison")
    evaluate.add_argument("--exclude-wiki", action="store_true",
                          help="drop ai_docs/wiki/ as well, which is the corpus "
                               "as it stood before any dreaming pass")
    sub.add_parser("quickstart", help="one screen to get started")
    sub.add_parser("userguide", help="the window rules and output contract in full")

    args = parser.parse_args(argv)
    if args.command == "quickstart":
        print(QUICKSTART, end="")
        return 0
    if args.command == "userguide":
        print(USERGUIDE, end="")
        return 0
    root: Path = args.root or Path(__file__).resolve().parent.parent
    try:
        today = date.fromisoformat(args.today) if args.today else date.today()
        since = date.fromisoformat(args.since) if getattr(args, "since", None) else None
    except ValueError as error:
        parser.error(f"dates are YYYY-MM-DD: {error}")
    docs = load_corpus(root)
    if getattr(args, "exclude_wiki", False):
        docs = {p: d for p, d in docs.items() if not p.startswith("ai_docs/wiki/")}
    if args.command == "eval":
        # The plan lists the questions verbatim, so leaving it in would let
        # the eval find its own question sheet and call that retrieval.
        docs.pop("ai_docs/plans/2026-12-14-dreaming-wiki.md", None)
    scope = window(docs, cited_plans(root), today)

    if args.command == "window":
        if args.json:
            print(json.dumps(scope, indent=2, sort_keys=True))
        else:
            for path, reason in scope.items():
                print(f"{path}\t{reason}")
        return 0
    if args.command == "index":
        rendered = render_index(docs, today)
        target = root / "ai_docs/wiki/INDEX.md"
        if args.check:
            current = target.read_text(encoding="utf-8") if target.is_file() else ""
            if current != rendered:
                print("ai_docs/wiki/INDEX.md has drifted; run "
                      "`python3 scripts/wiki.py index`", file=sys.stderr)
                return 1
            return 0
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(rendered, encoding="utf-8")
        print(f"wrote {target.relative_to(root)}")
        return 0

    try:
        connection = open_index(args.db or default_db(root), docs)
    except NoFts5 as error:
        print(f"wiki: {error}", file=sys.stderr)
        return 2
    try:
        allowed = None if args.everything else set(scope)
        if args.command == "eval":
            rows = []
            for number, question in enumerate(frozen_questions(root), 1):
                hits = search(connection, docs, question,
                              kind="para" if args.para else "section",
                              allowed=allowed, since=None, limit=args.limit)
                rows.append({
                    "question": number, "text": question,
                    "hits": [{"path": h.path, "heading_trail": list(h.trail),
                              "date": h.date.isoformat(), "status": h.status,
                              "bytes": len(h.text.encode())} for h in hits],
                })
            print(json.dumps(rows, indent=2, ensure_ascii=False))
            return 0
        kind = "para" if args.para else "article" if args.article else "section"
        hits = search(connection, docs, " ".join(args.query), kind=kind,
                      allowed=allowed, since=since, limit=args.limit)
        _print_hits(hits, args.json)
        return 0 if hits else 1
    finally:
        connection.close()


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except BrokenPipeError:
        os.dup2(os.open(os.devnull, os.O_WRONLY), sys.stdout.fileno())
        raise SystemExit(0) from None
