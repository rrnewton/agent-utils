#!/usr/bin/env python3
"""Score wiki search against the plan's frozen questions (#3101 dreaming-wiki).

The gold map and the scorer live here, committed, because numbers whose
judgement lived only in somebody's scratch directory aren't reproducible
however carefully the report describes them. They don't live in
``wiki.py``: the tool being judged shouldn't carry its own answers. This
script imports the tool, runs every retrieval arm over one named corpus
checkout, and prints the scored numbers as JSON.

Both the plan and the eval report are excluded from every arm. The plan
lists the questions verbatim, so it would find its own question sheet, and
the report is a recent report about retrieval, so it would otherwise sit
in the window and change the rows it exists to explain. Corpus and code
are separate checkouts on purpose: point ``--root`` at the tree being
measured (a detached worktree at the named commit does nicely) while
running this script from the tree whose search code should judge it.

    python3 scripts/wiki_eval.py --root /path/to/base --today 2026-12-23 --ripgrep
    python3 scripts/wiki_eval.py --root /path/to/after --today 2026-12-23 --wiki

Scoring is file-level, which the report says plainly: any section of a
gold file in the top five counts, whether or not that section answers
the question. Timing fields will move between runs; nothing else should.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from collections import Counter
from dataclasses import dataclass
from datetime import date
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import wiki  # noqa: E402

PLAN = "ai_docs/plans/2026-12-14-dreaming-wiki.md"
REPORT = "ai_docs/reports/measurements/2026-12-23-dreaming-wiki-eval.md"

_A = "AGENTS.md"
_C = "skills/agent-utils-coordinator/SKILL.md"
_S = "skills/agentctl/SKILL.md"
_R = "ai_docs/plans/2026-12-14-agentctl-rescue-agent.md"
_M = "common/docs/agentctl/harness-support-matrix.md"

#: Known source files a question, chosen by reading the corpus before any
#: arm ran. Empty means no markdown source exists, and those questions
#: stay visible in the output rather than shrinking the denominator
#: quietly.
GOLD: dict[int, tuple[str, ...]] = {
    1: (_A,), 2: (_A,), 3: (_A,), 4: (_A,), 5: (_A,), 6: (_A,),
    7: (_A, "ai_docs/AGENTS.md"), 8: (_A, "ai_docs/AGENTS.md"),
    9: (_A, _S), 10: (_A, _M), 11: (), 12: (_C, _S), 13: (_C, _S),
    14: (_R, _M), 15: (_R, _M), 16: (_R,), 17: (_R,), 18: (_R,),
    19: (_S, _C), 20: (_A,), 21: ("common/docs/build-stamp/README.md",),
    22: ("common/docs/wrkslots/USER_GUIDE.md", "common/docs/wrkslots/README.md"),
    23: (_A,), 24: (_A, "skills/herdr-run/SKILL.md"), 25: (_A,), 26: (_M,),
    27: (_C, _S), 28: (_R,), 29: (), 30: (_R,),
}

#: The one dreaming page, accepted as a source only for the questions its
#: cluster covers, and only in the arms that say so. The original-gold
#: rows beside them show what the page pushed down.
_PAGE = "ai_docs/wiki/coordinator-health.md"
WIKI_ACCEPTED: dict[int, tuple[str, ...]] = {
    question: (_PAGE,) for question in (14, 15, 16, 17, 18, 28, 30)
}


def frozen_questions(root: Path) -> list[str]:
    """The 30 questions, read from the corpus's plan so they can't drift."""
    text = (root / PLAN).read_text(encoding="utf-8")
    marker = "Frozen questions, first set"
    if marker not in text:
        raise SystemExit(f"can't find the frozen questions in {root / PLAN}")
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


@dataclass(frozen=True)
class Row:
    question: int
    hits: list[wiki.Hit]


def score(rows: list[Row], extra: dict[int, tuple[str, ...]] | None = None) -> dict[str, object]:
    """File-level recall, MRR, bytes and stale hits over the top five.

    "Stale" means only the partition or a declared status -- archived,
    superseded or stale -- never age, so a window that excludes those
    statuses by construction scores zero whether or not its answers are
    actually current. The duplicate counts say how often nested sections
    spend several of the five slots on one file.
    """
    gold = {q: paths + (extra or {}).get(q, ()) for q, paths in GOLD.items()}
    answerable = [r for r in rows if gold[r.question]]
    first = in_top = 0
    reciprocal = 0.0
    misses = []
    for row in answerable:
        ranks = [i + 1 for i, h in enumerate(row.hits) if h.path in gold[row.question]]
        if ranks and ranks[0] == 1:
            first += 1
        if ranks:
            in_top += 1
            reciprocal += 1 / ranks[0]
        else:
            misses.append(row.question)
    hits = [h for row in rows for h in row.hits]
    return {
        "answerable": len(answerable),
        "gold_at_1": first,
        "gold_in_top_5": in_top,
        "mrr": round(reciprocal / len(answerable), 3) if answerable else None,
        "top_5_bytes": sum(len(h.text.encode()) for h in hits),
        "stale_hits": f"{sum(h.status in wiki.HELD_BACK for h in hits)}/{len(hits)}",
        "misses": misses,
        "distinct_docs_in_top_5": sum(len({h.path for h in r.hits}) for r in rows),
        "questions_with_a_repeated_file": sum(
            len({h.path for h in r.hits}) < len(r.hits) for r in rows),
    }


def _ripgrep(root: Path, questions: list[str], exclude_wiki: bool) -> dict[str, object]:
    """The two mechanical baselines, on the same terms as the FTS5 arms.

    A skilled agent picking distinctive terms beats both, which the plan
    admits; these frame what ranking buys over unranked matching, and
    ``--sort path`` keeps the file order from depending on scheduling.
    """
    globs = ["-g", "*.md", "-g", f"!{PLAN}", "-g", f"!{REPORT}"]
    if exclude_wiki:
        globs += ["-g", "!ai_docs/wiki/**"]
    places = ["ai_docs", "common/docs", "skills", "AGENTS.md"]

    def run(argv: list[str]) -> str:
        done = subprocess.run(argv, cwd=root, capture_output=True, text=True,
                              check=False)
        if done.returncode not in (0, 1):
            raise SystemExit(f"ripgrep failed: {done.stderr.strip()}")
        return done.stdout

    started = time.time()
    anywhere = top_five_files = total_bytes = total_files = 0
    answerable = 0
    for number, question in enumerate(questions, 1):
        pattern = "|".join(re.escape(t) for t in wiki.query_terms(question))
        out = run(["rg", "-i", "-n", "--no-heading", "--sort", "path",
                   *globs, pattern, *places])
        files: list[str] = []
        for line in out.splitlines():
            name = line.split(":", 1)[0]
            if name not in files:
                files.append(name)
        total_bytes += len(out.encode())
        total_files += len(files)
        if GOLD[number]:
            answerable += 1
            positions = [files.index(g) + 1 for g in GOLD[number] if g in files]
            anywhere += bool(positions)
            top_five_files += bool(positions) and min(positions) <= 5
    any_word: dict[str, object] = {
        "gold_anywhere": anywhere, "gold_in_first_5_files": top_five_files,
        "answerable": answerable, "total_output_bytes": total_bytes,
        "mean_files_a_question": round(total_files / len(questions), 1),
        "seconds": round(time.time() - started, 2),
    }
    started = time.time()
    found = empty = files_total = 0
    for number, question in enumerate(questions, 1):
        sets: set[str] | None = None
        for term in wiki.query_terms(question):
            out = run(["rg", "-i", "-l", *globs, "--fixed-strings", term, *places])
            current = set(out.splitlines())
            sets = current if sets is None else sets & current
        files_total += len(sets or set())
        empty += not sets
        if GOLD[number]:
            found += bool(set(GOLD[number]) & (sets or set()))
    return {
        "ripgrep_any_word": any_word,
        "ripgrep_every_word": {
            "gold": found, "answerable": answerable, "empty_questions": empty,
            "mean_files_a_question": round(files_total / len(questions), 1),
            "seconds": round(time.time() - started, 2),
        },
    }


def evaluate(root: Path, today: date, *, include_wiki: bool,
             ripgrep: bool) -> dict[str, object]:
    questions = frozen_questions(root)
    docs = wiki.load_corpus(root)
    for path in (PLAN, REPORT):
        docs.pop(path, None)
    if not include_wiki:
        docs = {p: d for p, d in docs.items() if not p.startswith("ai_docs/wiki/")}
    scope = wiki.window(docs, wiki.cited_plans(root), today)
    simple = {p for p, d in docs.items() if not wiki.excluded_from_window(p, d)}
    no_hop = {p for p, r in scope.items() if not r.startswith("linked from")}
    indexes = {kind: wiki.build_index(docs, kind) for kind in ("section", "para")}

    def rows(kind: str, allowed: set[str] | None, limit: int = 5) -> list[Row]:
        return [Row(n, wiki.search(indexes[kind], docs, q, kind=kind,
                                   allowed=allowed, since=None, limit=limit))
                for n, q in enumerate(questions, 1)]

    arms: dict[str, object] = {}
    if include_wiki:
        specs = [
            ("window_sections", "section", WIKI_ACCEPTED),
            ("window_sections_original_gold", "section", None),
            ("window_paragraphs", "para", WIKI_ACCEPTED),
            ("window_paragraphs_original_gold", "para", None),
        ]
        for name, kind, extra in specs:
            arms[name] = {"docs": len(scope), **score(rows(kind, set(scope)), extra)}
    else:
        for name, kind, allowed in [
            ("raw_sections", "section", None),
            ("simple_filter_sections", "section", simple),
            ("window_minus_link_hop_sections", "section", no_hop),
            ("window_sections", "section", set(scope)),
            ("window_paragraphs", "para", set(scope)),
        ]:
            arms[name] = {
                "docs": len(docs) if allowed is None else len(allowed),
                **score(rows(kind, allowed)),
            }
    # Where the window's misses actually rank, since "out of the top five"
    # hides the difference between seventh and never.
    deep = rows("section", set(scope), limit=0)
    gold_ranks = {
        str(row.question): next(
            (i + 1 for i, h in enumerate(row.hits) if h.path in GOLD[row.question]),
            None)
        for row in deep if GOLD[row.question]
    }
    for connection in indexes.values():
        connection.close()
    result: dict[str, object] = {
        "corpus_docs": len(docs),
        "corpus_body_bytes": sum(len(d.body.encode()) for d in docs.values()),
        "window_docs": len(scope),
        "window_reasons": dict(sorted(Counter(
            r.split(" from ")[0] if r.startswith("linked from") else r
            for r in scope.values()).items())),
        "simple_filter_docs": len(simple),
        "arms": arms,
        "window_gold_ranks_original_gold": gold_ranks,
        "unanswerable": [q for q, paths in GOLD.items() if not paths],
    }
    if ripgrep:
        result.update(_ripgrep(root, questions, not include_wiki))
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="wiki_eval",
        description="Score wiki search against the plan's 30 frozen questions "
                    "over one corpus checkout, printing JSON. The plan and "
                    "the eval report are always excluded from the corpus.")
    parser.add_argument("--root", type=Path, default=None,
                        help="corpus checkout to measure (default: this script's "
                             "repository); point it at a detached worktree at "
                             "the named commit to reproduce a report")
    parser.add_argument("--today", default="2026-12-23", metavar="YYYY-MM-DD",
                        help="judge the window as of this date (default: "
                             "2026-12-23, the first slice's date)")
    parser.add_argument("--wiki", action="store_true",
                        help="the after arms: keep ai_docs/wiki/ in the corpus "
                             "and score the dreaming page as a source for its "
                             "cluster, beside the original-gold rows")
    parser.add_argument("--ripgrep", action="store_true",
                        help="also run the mechanical ripgrep baselines, which "
                             "need rg on PATH")
    args = parser.parse_args(argv)
    root: Path = args.root or Path(__file__).resolve().parent.parent
    try:
        result = evaluate(root, date.fromisoformat(args.today),
                          include_wiki=args.wiki, ripgrep=args.ripgrep)
    except wiki.NoFts5 as error:
        print(f"wiki_eval: {error}", file=sys.stderr)
        return 2
    print(json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
