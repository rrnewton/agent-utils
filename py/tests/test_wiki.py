"""Wiki search over the repository corpus (#3101 dreaming-wiki, first slice).

The plan names the tests that have to exist before any claim: unit
splitting, front-matter and filename dates, window membership, FTS5
absence, and a query whose answer is known. Everything runs against a
fixture repository in a temp directory, because a test that reads the real
corpus would go red the next time somebody edits a document, and that's
not a bug in the search.
"""

from __future__ import annotations

import json
import sqlite3
import subprocess
import sys
from datetime import date
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
WIKI = REPO_ROOT / "scripts" / "wiki.py"
sys.path.insert(0, str(REPO_ROOT / "scripts"))

import wiki  # noqa: E402
import wiki_eval  # noqa: E402

TODAY = "2026-12-23"


def _write(root: Path, path: str, text: str) -> None:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")


@pytest.fixture()
def repo(tmp_path: Path) -> Path:
    _write(tmp_path, "AGENTS.md", "# Rules\n\n## Landing\n\nRoutine changes land direct.\n")
    _write(tmp_path, "ai_docs/AGENTS.md", "# ai_docs\n\nDated names.\n")
    _write(tmp_path, "ai_docs/wiki/SCHEMA.md", "# Schema\n\nOne page per topic.\n")
    _write(tmp_path, "ai_docs/wiki/RELATED_WORK.md", "# Related\n\nOther tools.\n")
    _write(tmp_path, "ai_docs/wiki/INDEX.md", "not generated yet\n")
    _write(tmp_path, "ai_docs/wiki/health-sweep.md",
           "---\nstatus: current\nupdated: 2026-12-20\n"
           "sources: [ai_docs/plans/2026-12-14-rescue.md, ai_docs/reference/notes.md]\n"
           "supersedes: []\n---\n\n# Health\n\n## Sweep\n\n"
           "The hourly health sweep is notify-only. It links an "
           "[old episode](../archived/2026-10-01-old.md) it must not revive.\n")
    _write(tmp_path, "ai_docs/wiki/stale-page.md",
           "---\nstatus: stale\nupdated: 2026-12-22\n"
           "sources: [ai_docs/plans/2026-12-14-rescue.md]\nsupersedes: []\n"
           "---\n\n# Stale\n\nZebra crossings everywhere.\n")
    _write(tmp_path, "ai_docs/plans/2026-12-14-rescue.md",
           "# Rescue\n\n## Proof\n\nA proof bundle comes before any restart.\n")
    _write(tmp_path, "ai_docs/plans/2026-08-01-uncited.md",
           "# Uncited\n\nZebra plan nobody cites.\n")
    _write(tmp_path, "ai_docs/reference/notes.md", "# Notes\n\nReference the wiki links.\n")
    _write(tmp_path, "ai_docs/reports/research/2026-12-10-recent.md",
           "# Recent\n\nA recent report about sweeps.\n")
    _write(tmp_path, "ai_docs/reports/research/2026-09-01-old.md",
           "# Old report\n\nZebra report from September.\n")
    _write(tmp_path, "ai_docs/archived/2026-10-01-old.md",
           "# Old\n\nThe health sweep used to restart people.\n")
    _write(tmp_path, "ai_docs/transient/2026-12-01-stub.md",
           "# Stub\n\nMoved. Health sweep.\n")
    _write(tmp_path, "common/docs/tool/CHANGELOG.md",
           "# Changelog\n\n## [0.1.0] - 2026-12-22\n\nThe health sweep changed.\n")
    _write(tmp_path, "common/docs/tool/README.md", "# Tool\n\nSettled documentation.\n")
    _write(tmp_path, ".minibeads/issues/x-1.md",
           "---\ntitle: 'rescue: a thing'\nstatus: open\n---\n\n"
           "Plan: `ai_docs/plans/2026-12-14-rescue.md`.\n")
    _write(tmp_path, ".minibeads/issues/x-2.md",
           "---\ntitle: 'old: a thing'\nstatus: closed\n---\n\n"
           "Plan: `ai_docs/plans/2026-08-01-uncited.md`.\n")
    return tmp_path


def _run(repo: Path, *words: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(WIKI), "--root", str(repo), "--today", TODAY,
         *words],
        capture_output=True, text=True, check=False)


# ------------------------------------------------------------------- splitting

def test_units_keep_fences_whole_and_carry_trails() -> None:
    body = ("# Title\n\nIntro.\n\n## A\n\nOne.\n\n### B\n\nTwo.\n\n## C\n\n"
            "```\ncode\n\n# not a heading\n```\n")
    units = wiki.split_units(body)
    paras = [u for u in units if u.kind == "para"]
    assert [u.trail for u in paras] == [
        ("Title",), ("Title", "A"), ("Title", "A", "B"), ("Title", "C")]
    # The blank line inside the fence doesn't split it, and the hash inside
    # it doesn't open a section.
    assert paras[-1].text == "```\ncode\n\n# not a heading\n```"
    sections = [u for u in units if u.kind == "section"]
    # Title and intro as the preamble, then A with B inside it, B alone, C.
    assert [u.trail for u in sections] == [
        ("Title",), ("Title", "A"), ("Title", "A", "B"), ("Title", "C")]
    assert "### B" in sections[1].text
    assert [u.kind for u in units].count("article") == 1


def test_a_document_with_no_headings_still_has_units() -> None:
    units = wiki.split_units("Just a paragraph.\n\nAnd another.\n")
    assert [(u.kind, u.trail) for u in units] == [
        ("para", ()), ("para", ()), ("section", ()), ("article", ())]


# ----------------------------------------------------------------------- dates

def test_front_matter_beats_filename_and_status_falls_back(repo: Path) -> None:
    _write(repo, "ai_docs/wiki/dated-page.md",
           "---\nstatus: current\nupdated: 2026-12-01\nsources:\n"
           "  - ai_docs/plans/2026-12-14-rescue.md\nsupersedes: []\n---\n\n# D\n\nBody.\n")
    docs = wiki.load_corpus(repo)
    assert docs["ai_docs/wiki/dated-page.md"].date.isoformat() == "2026-12-01"
    assert docs["ai_docs/wiki/health-sweep.md"].status == "current"
    # Filename next, then a dated directory, and the partition gives status.
    assert docs["ai_docs/plans/2026-12-14-rescue.md"].date.isoformat() == "2026-12-14"
    assert docs["ai_docs/archived/2026-10-01-old.md"].status == "archived"
    _write(repo, "ai_docs/plans/2026-11-07-series/README.md", "# Series\n\nBody.\n")
    docs = wiki.load_corpus(repo)
    assert docs["ai_docs/plans/2026-11-07-series/README.md"].date.isoformat() == "2026-11-07"


def test_unclosed_front_matter_is_just_body() -> None:
    fields, body = wiki.parse_front_matter("---\nstatus: current\n\n# Title\n")
    assert fields == {} and "# Title" in body


# ---------------------------------------------------------------------- window

def test_window_membership(repo: Path) -> None:
    run = _run(repo, "window", "--json")
    assert run.returncode == 0, run.stderr
    scope = json.loads(run.stdout)
    assert scope["AGENTS.md"] == "settled"
    assert scope["ai_docs/wiki/health-sweep.md"] == "wiki"
    assert scope["ai_docs/plans/2026-12-14-rescue.md"] == "plan a live issue cites"
    assert scope["ai_docs/reports/research/2026-12-10-recent.md"] == "recent report"
    assert "ai_docs/reference/notes.md" in scope
    assert "ai_docs/wiki/SCHEMA.md" in scope
    for absent in (
        "ai_docs/plans/2026-08-01-uncited.md",       # only a closed issue cites it
        "ai_docs/reports/research/2026-09-01-old.md",
        "ai_docs/archived/2026-10-01-old.md",        # linked, and still out
        "ai_docs/wiki/stale-page.md",
        "ai_docs/transient/2026-12-01-stub.md",
        "common/docs/tool/CHANGELOG.md",
    ):
        assert absent not in scope, absent


def test_an_old_wiki_page_stays_in_while_something_recent_links_it(repo: Path) -> None:
    _write(repo, "ai_docs/wiki/old-page.md",
           "---\nstatus: current\nupdated: 2026-01-01\n"
           "sources: [AGENTS.md]\nsupersedes: []\n"
           "---\n\n# Old page\n\nStill cited.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert "ai_docs/wiki/old-page.md" not in scope
    # A transient stub and a recent plan nobody cites are both recent
    # files, and neither is in the window, so neither revives the page.
    _write(repo, "ai_docs/transient/2026-12-01-stub.md",
           "# Stub\n\nMoved to `ai_docs/wiki/old-page.md`.\n")
    _write(repo, "ai_docs/plans/2026-12-20-uncited-recent.md",
           "# Uncited\n\nSee `ai_docs/wiki/old-page.md`.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert "ai_docs/wiki/old-page.md" not in scope
    _write(repo, "ai_docs/reports/research/2026-12-10-recent.md",
           "# Recent\n\nSee `ai_docs/wiki/old-page.md`.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert scope["ai_docs/wiki/old-page.md"] == "wiki"


def test_the_link_hop_is_one_deep_and_supersedes_stays_out(repo: Path) -> None:
    # Reference notes ride in on the wiki page's citation, and their own
    # links must not hop again. The same goes for a plan a recent report
    # pulls in: its links are the second hop.
    _write(repo, "ai_docs/reference/notes.md",
           "# Notes\n\nSee `ai_docs/plans/2026-08-01-uncited.md`.\n")
    _write(repo, "ai_docs/plans/2026-08-02-second.md",
           "# Second\n\nTwo hops from anything windowed.\n")
    _write(repo, "ai_docs/plans/2026-08-03-first.md",
           "# First\n\nSee `ai_docs/plans/2026-08-02-second.md`.\n")
    _write(repo, "ai_docs/reports/research/2026-12-10-recent.md",
           "# Recent\n\nSee `ai_docs/plans/2026-08-03-first.md`.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert "ai_docs/reference/notes.md" in scope
    assert "ai_docs/plans/2026-08-03-first.md" in scope
    assert "ai_docs/plans/2026-08-01-uncited.md" not in scope
    assert "ai_docs/plans/2026-08-02-second.md" not in scope
    # A page superseding the rescue plan takes it out even though a live
    # issue still cites it and the page links it in prose, since the plan
    # hasn't been moved yet and shouldn't compete with its replacement.
    _write(repo, "ai_docs/wiki/health-sweep.md",
           "---\nstatus: current\nupdated: 2026-12-20\nsources: [AGENTS.md]\n"
           "supersedes: [ai_docs/plans/2026-12-14-rescue.md]\n---\n\n"
           "# Health\n\nReplaces `ai_docs/plans/2026-12-14-rescue.md`.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert "ai_docs/plans/2026-12-14-rescue.md" not in scope


def test_in_progress_issues_cite_and_future_dates_arent_recent(repo: Path) -> None:
    _write(repo, ".minibeads/issues/x-3.md",
           "---\ntitle: 'uncited: now live'\nstatus: in_progress\n---\n\n"
           "Plan: `ai_docs/plans/2026-08-01-uncited.md`.\n")
    _write(repo, "ai_docs/reports/research/2099-01-01-future.md",
           "# Future\n\nZebra report from tomorrow, forever.\n")
    _write(repo, "ai_docs/wiki/future-page.md",
           "---\nstatus: current\nupdated: 2099-01-01\nsources: [AGENTS.md]\n"
           "supersedes: []\n---\n\n# Future page\n\nNot yet.\n")
    scope = json.loads(_run(repo, "window", "--json").stdout)
    assert scope["ai_docs/plans/2026-08-01-uncited.md"] == "plan a live issue cites"
    assert "ai_docs/reports/research/2099-01-01-future.md" not in scope
    assert "ai_docs/wiki/future-page.md" not in scope


# ---------------------------------------------------------------------- search

def test_a_query_whose_answer_is_known(repo: Path) -> None:
    run = _run(repo, "search", "--json", "hourly health sweep notify-only")
    assert run.returncode == 0, run.stderr
    hits = json.loads(run.stdout)
    assert hits[0]["path"] == "ai_docs/wiki/health-sweep.md"
    assert hits[0]["heading_trail"] == ["Health", "Sweep"]
    assert hits[0]["date"] == "2026-12-20" and hits[0]["status"] == "current"
    # The archived claim and the changelog don't compete by default.
    assert all(h["status"] == "current" for h in hits)
    assert not any("CHANGELOG" in h["path"] for h in hits)


def test_all_and_since_and_units(repo: Path) -> None:
    everything = json.loads(_run(repo, "search", "--json", "--all", "health sweep").stdout)
    assert any(h["status"] == "archived" for h in everything)
    recent = json.loads(
        _run(repo, "search", "--json", "--all", "--since", "2026-12-01", "health").stdout)
    assert recent and all(h["date"] >= "2026-12-01" for h in recent)
    paras = json.loads(_run(repo, "search", "--json", "--para", "proof bundle").stdout)
    assert paras[0]["kind"] == "para" and "##" not in paras[0]["text"]
    articles = json.loads(
        _run(repo, "search", "--json", "--article", "proof bundle").stdout)
    assert articles[0]["path"] == "ai_docs/plans/2026-12-14-rescue.md"


def test_output_is_stable_and_no_hit_is_one(repo: Path) -> None:
    first = _run(repo, "search", "health sweep")
    second = _run(repo, "search", "health sweep")
    assert first.stdout == second.stdout and first.returncode == 0
    assert _run(repo, "search", "qqqzzz").returncode == 1
    # Punctuation in a question can't smuggle in FTS5 operators.
    assert _run(repo, "search", 'health " OR * (sweep').returncode == 0


def test_search_sees_edits_because_the_index_is_rebuilt(repo: Path) -> None:
    assert _run(repo, "search", "notify-only").returncode == 0
    _write(repo, "ai_docs/wiki/health-sweep.md",
           "---\nstatus: current\nupdated: 2026-12-21\n"
           "sources: [AGENTS.md]\nsupersedes: []\n"
           "---\n\n# Health\n\nNow about kangaroos.\n")
    hits = json.loads(_run(repo, "search", "--json", "kangaroos").stdout)
    assert hits and hits[0]["path"] == "ai_docs/wiki/health-sweep.md"
    assert _run(repo, "search", "notify-only").returncode == 1


def test_missing_fts5_refuses_and_names_ripgrep() -> None:
    connection = sqlite3.connect(":memory:")

    class NoModule:
        def execute(self, *args: object) -> None:
            raise sqlite3.OperationalError("no such module: fts5")

    connection.close()
    with pytest.raises(wiki.NoFts5, match="ripgrep"):
        wiki.probe_fts5(NoModule())  # type: ignore[arg-type]


# ------------------------------------------------------------------ index page

def test_index_page_is_generated_and_checked(repo: Path) -> None:
    assert _run(repo, "index").returncode == 0
    text = (repo / "ai_docs/wiki/INDEX.md").read_text(encoding="utf-8")
    assert "[Health](health-sweep.md)" in text and "stale-page" not in text
    assert _run(repo, "check").returncode == 0
    (repo / "ai_docs/wiki/INDEX.md").write_text(text + "hand edit\n", encoding="utf-8")
    drifted = _run(repo, "check")
    assert drifted.returncode == 1 and "drifted" in drifted.stderr


def test_help_and_quickstart_say_what_it_does(repo: Path) -> None:
    assert "sliding window" in _run(repo, "--help").stdout
    assert "search --para" in _run(repo, "quickstart").stdout
    assert "THE WINDOW" in _run(repo, "userguide").stdout
    assert "default 10" in _run(repo, "search", "--help").stdout


def test_check_rejects_every_silent_schema_break(repo: Path) -> None:
    assert _run(repo, "index").returncode == 0
    assert wiki.check_wiki(repo) == []
    good = ("---\nstatus: current\nupdated: 2026-12-20\nsources: [AGENTS.md]\n"
            "supersedes: []\n---\n\n# Health\n\nBody.\n")
    cases = [
        # The motivating case: a typo'd status enters the window but
        # vanishes from INDEX.md unless something refuses it.
        (good.replace("current", "currentt"), "status 'currentt'"),
        # A blank field parses as an empty list. It isn't missing, so the
        # scalar check has to refuse it or the page slips out of the index
        # while search treats it as current. Lists are the same break.
        (good.replace("status: current", "status:"), "status is a non-empty scalar"),
        (good.replace("status: current", "status: [current]"),
         "status is a non-empty scalar"),
        (good.replace("updated: 2026-12-20", "updated:"),
         "updated is a non-empty scalar"),
        (good.replace("updated: 2026-12-20", "updated: [2026-12-20]"),
         "updated is a non-empty scalar"),
        (good.replace("2026-12-20", "last week"), "isn't YYYY-MM-DD"),
        (good.replace("[AGENTS.md]", "[]"), "sources is empty"),
        (good.replace("AGENTS.md", "ai_docs/plans/nope.md"), "doesn't exist"),
        (good.replace("supersedes: []\n", ""), "missing supersedes"),
        (good.replace("status:", "statuss:"), "unknown front-matter field statuss"),
        (good.replace("# Health\n", ""), "no level-one title"),
        ("# Health\n\nNo front matter at all.\n", "no closed front-matter"),
    ]
    for text, expected in cases:
        _write(repo, "ai_docs/wiki/health-sweep.md", text)
        errors = wiki.check_wiki(repo)
        assert any(expected in e for e in errors), (expected, errors)
    _write(repo, "ai_docs/wiki/health-sweep.md", good)
    _write(repo, "ai_docs/wiki/One.md", good)
    assert any("slug" in e for e in wiki.check_wiki(repo))


def test_the_eval_scores_files_and_excludes_its_own_paperwork(repo: Path) -> None:
    questions = "\n".join(
        f"{n}. How do routine changes land direct?" for n in range(1, 31))
    _write(repo, wiki_eval.PLAN,
           f"# Plan\n\nFrozen questions, first set:\n\n{questions}\n")
    _write(repo, wiki_eval.REPORT, "# Eval\n\nRoutine changes land direct.\n")
    result = wiki_eval.evaluate(repo, date(2026, 12, 23),
                                include_wiki=False, ripgrep=False)
    docs = wiki.load_corpus(repo)
    # The plan and the report are out, as is the wiki in the before arms,
    # so the report can't change the rows it explains.
    assert result["corpus_docs"] == len([
        p for p in docs if p not in (wiki_eval.PLAN, wiki_eval.REPORT)
        and not p.startswith("ai_docs/wiki/")])
    arms = result["arms"]
    assert isinstance(arms, dict)
    assert set(arms) == {"raw_sections", "simple_filter_sections",
                         "window_minus_link_hop_sections", "window_sections",
                         "window_paragraphs"}
    assert result["unanswerable"] == [11, 29]
    # Scoring is file-level: a gold file's wrong section still counts,
    # and "stale" is a declared status rather than an old date.
    hit = wiki.Hit("AGENTS.md", ("Unrelated",), date(2020, 1, 1),
                   "current", "section", -1.0, "nothing about landing")
    scored = wiki_eval.score([wiki_eval.Row(1, [hit])])
    assert scored["gold_in_top_5"] == 1 and scored["stale_hits"] == "0/1"
