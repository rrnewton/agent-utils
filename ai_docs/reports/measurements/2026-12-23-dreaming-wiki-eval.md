# Dreaming wiki: the first measured slice

2026-12-23, for #3101 dreaming-wiki, corrected after a cold review the
same day. The governing plan is
`ai_docs/plans/2026-12-14-dreaming-wiki.md`, which holds the
existing-software evaluation and the search-technology comparison. This
report is the before-and-after for the slice itself: one manual dreaming
pass over the coordinator-health cluster, measured on the plan's 30 frozen
questions.

The honest headline is smaller than the first draft of this report had it.
A simple exclusion filter does nearly everything the sliding window does,
the citations, dates and links that justify owning a collector haven't yet
earned anything measurable, and one wiki page added one question under
conditions that flattered it. Nothing here supports nightly automation.

## What's measured, and what isn't

This is retrieval, not answering. No model answered anything and no grader
judged correctness, blind or otherwise. Each arm gets the frozen question
verbatim as a query and returns its top five sections (or paragraphs), and
the score is whether a known source file is among them.

Scoring is file-level, and that flatters every arm. Any section of a gold
file counts, whether or not that section answers the question: question
15's first gold hit is the rescue plan's disposable drill runbook,
question 17's is its notify-week measurement, and question 26's first gold
section, sixth overall, doesn't contain "standing agent" at all. So a
retrieval win doesn't even prove the right material was in front of whoever
answered. It proves the right file was.

"Stale" means only the partition or a declared status -- archived,
superseded or stale -- never age. The window excludes those statuses by
construction, so its zero stale hits are tautological rather than a
finding, and the tables keep the column only to show what the raw arm let
through. Nested sections cost real tokens too: in the window arm, 25 of 30
questions spend top-five slots on a repeated file, often a parent beside
its own child, for 103 distinct documents in 150 hits.

Gold sources were chosen by reading the corpus before the arms ran, one or
two files a question. Two questions have no markdown source, since
workstream captures (11) and nightly baselines (29) are answered in a
script docstring search doesn't index, so recall carries 28 and those two
stay visible as a corpus gap. The gold map and scorer are committed in
`scripts/wiki_eval.py`, separately from the tool being judged.

Contamination isn't only the wiki page, although that's the worst of it.
The page's author had read the questions and the before numbers, chose the
cluster partly because question 28 missed there, and wrote headings in the
vocabulary the questions use, so the page's step is an upper bound. The
window's numbers are in-sample too: the changelog exclusion came from
seeing changelogs out-rank current answers in this very measurement, and
the heading weight and stopword list were never held out. Read 24/28 with
the same caution as 25/28.

## The ablation

The before corpus is `a1f7b93aad18`, the base the slice branched from:
450 markdown files with the plan excluded, about 6.5 MB of body text. The
after corpus is `a4689f76e8`, the commit carrying the code fixes, at 454
files with the plan and this report excluded. Both runs judge the window
as of 2026-12-23 and use the fixed window rules with BM25 statistics per
unit kind, so these numbers supersede the first draft's, where one FTS
table held all three kinds together and the eval wasn't reproducible from
anything committed. Tokens are bytes over four, roughly.

| Arm | Docs | Gold at 1 | Gold in top 5 | MRR | Top-5 bytes | Stale |
| --- | --- | --- | --- | --- | --- | --- |
| FTS5 sections, everything | 450 | 13/28 | 21/28 | 0.574 | 435,026 | 18/150 |
| Simple filter only | 265 | 18/28 | 24/28 | 0.744 | 483,477 | 0/150 |
| Window without its link hop | 158 | 19/28 | 25/28 | 0.775 | 518,629 | 0/150 |
| Full window | 165 | 19/28 | 24/28 | 0.768 | 518,645 | 0/150 |
| Full window, paragraphs | 165 | 17/28 | 24/28 | 0.732 | 110,398 | 0/150 |
| Window plus one dreaming page | 168 | 20/28 | 25/28 | 0.804 | 499,223 | 0/150 |
| Same, paragraph units | 168 | 19/28 | 25/28 | 0.786 | 102,086 | 0/150 |

The simple filter drops only archived, superseded and stale material,
changelogs, rendered copies and transient stubs, and it gets 24/28 for
fewer bytes than the full window. The window's citations, dates and links
buy one more gold file at first place and a little MRR, and its link hop
actually costs a question here, pulling in seven documents and pushing
question 26's gold file to sixth. That isn't a reason to delete the hop on
one in-sample question -- the window defines what's current and cited
material should be reachable -- but it is a reason to stop claiming the
collector earned its keep in this eval. It hasn't yet. What the eval does
support is exclusions plus ranking, and paragraph units, which match
sections on recall for about a fifth of the bytes while missing a different
question (4, where sections miss 24).

The page rows accept the wiki page as a gold source for the seven questions
its cluster covers (14-18, 28, 30). Against the original files only,
recall stays at 24/28 while gold-at-1 falls to 13, because the page now
ranks first for its cluster. Both readings belong here: the page didn't
hide the evidence, and it did become the first thing read, which is the
point of a middle layer and the risk of one.

## The four misses

Two are paraphrase and two aren't, which changes what semantic search could
claim. A version number as proof of latest (21, gold ranked 40th; the
source never says "latest") and network git on a restricted host (24, 26th;
the source never says "restricted") are vocabulary gaps. What a standing
agent is (26, 6th) and check-only (28, 25th) have their exact terms in the
gold file and lose on OR-ranking rather than vocabulary. A phrase boost in
FTS5 might recover those without any model, so the plan's trigger tries
that cheaper arm first. QMD's embedding-only path then costs about 300 MB,
not the full hybrid's 2 GB, with Node 22 provisioned by
`scripts/with-node22`.

The index itself is built in memory per query now, in about a third of a
second for one unit kind. The persistent copy cost about 43 MB a checkout
under the cache directory with nothing evicting it, which was a strange
trade in a plan that counts disk against QMD.

## The dreaming pass itself

One cluster, one page: `ai_docs/wiki/coordinator-health.md`, at 92 lines with three sources, plus the regenerated index line. Claims are
dated, the 2026-12-15 audit is named as an audit rather than as current
state, and the page says plainly that it doesn't claim a later state than
its sources show. No transcripts, no client names, and nothing deleted.
Repository hygiene now runs `scripts/wiki.py check` on every change, so the
schema and the generated index are enforced rather than manual.

The sequence deserves honest wording too. The competitor section was written
first, but the FTS5 arms ran through a prototype of `wiki.py`, so code
existed before the measurement whatever order the commits landed in.

## What would change the conclusion

Pages written blind to the questions, over more clusters, with fresh
questions where possible; a phrase-boost arm before any model; a local
embedding-only arm on a host that already has the model, judged on the
misses that survive; and an answering arm with blind grading, since
file-level retrieval can't speak for correctness. Until then the supported
claim is narrow. Exclusions and ranking put the known source file in the
top five for 24 of 28 answerable questions, the full window hasn't beaten
the simple filter in any way that matters yet, and one dreaming page added
one question under flattering conditions.

## Reproducing it

The corpus and the code are separate checkouts, and the evaluator excludes
the plan and this report from every arm, so running it at the tip doesn't
let the report change the rows it explains:

    git worktree add --detach ~/agent_scratch/dream-base a1f7b93aad18
    git worktree add --detach ~/agent_scratch/dream-after a4689f76e8
    python3 scripts/wiki_eval.py --root ~/agent_scratch/dream-base --today 2026-12-23 --ripgrep
    python3 scripts/wiki_eval.py --root ~/agent_scratch/dream-after --today 2026-12-23 --wiki

`scripts/wiki_eval.py` carries the gold map and the scorer and prints every
arm as JSON, including misses, gold ranks past the top five, duplicate
counts and the window's reasons. Timing fields move between runs; nothing
else should.
