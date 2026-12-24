# Dreaming wiki: the first measured slice

2026-12-23, for #3101 dreaming-wiki. The governing plan is
`ai_docs/plans/2026-12-14-dreaming-wiki.md`, which holds the
existing-software evaluation and the search-technology comparison. This
report is the before-and-after for the slice itself: one manual dreaming
pass over the coordinator-health cluster, measured on the plan's 30 frozen
questions.

The honest headline is small. The window did most of the work, and one
wiki page added one question. Nothing here supports nightly automation
yet, and the contamination note below is the main reason to read the gain
as an upper bound rather than a finding.

## What's measured, and what isn't

This is retrieval, not answering. No model answered anything and no
grader judged correctness, blind or otherwise, because a blind grading
run wasn't feasible in the time this slice had. Each arm gets the frozen
question verbatim as a query and returns its top five sections (or
paragraphs, in the last arm), and the score is whether a known source
file is among them, where it ranks, how many bytes those five hits cost,
and how many of them are archived, superseded or stale. A retrieval win
doesn't prove an answer would be right; it proves the right material was
in front of whoever answered, which is necessary and not sufficient.

Gold sources were chosen by reading the corpus before the arms ran, one
or two files a question: `AGENTS.md` for the ten process questions and
the version, public-remote and collection questions; the coordinator and
agentctl skills for span, cap and delegation; the rescue plan and the
harness matrix for health; the build-stamp README, the wrkslots guide and
the herdr-run skill for the rest. Two questions have no markdown source.
Workstream captures (11) and nightly baselines (29) are answered in
`scripts/workstream_check.py`'s docstring, which search doesn't index, so
recall carries 28 and those two sit in the report as a corpus gap rather
than being quietly dropped. The plan itself is excluded from every arm,
because it lists the questions and would find its own question sheet.

Contamination deserves its own paragraph. The person who wrote the wiki
page had read the frozen questions and the before numbers, chose the
cluster partly because question 28 was a miss there, and wrote headings
in the vocabulary those questions use. Closing the vocabulary gap is
exactly what dreaming is supposed to do, and it's also exactly what makes
this run an upper bound. A later run needs pages written without the
questions in view, or fresh questions.

## Numbers

The corpus was 450 markdown files and about 6.5 MB of body text before
the wiki; the window held 166 of them. Tokens are bytes over four,
roughly, and a full 30-question run took about a second with the index
warm and two seconds cold. The disposable index came to 41 MB, which is
the three units stored beside the FTS5 structure.

| Arm | Gold at 1 | Gold in top 5 | MRR | Top-5 bytes | Stale |
| --- | --- | --- | --- | --- | --- |
| Raw: FTS5 sections, everything, no wiki | 13/28 | 22/28 | 0.579 | 309,077 | 19/150 |
| Window, no wiki yet | 19/28 | 24/28 | 0.762 | 431,215 | 0/150 |
| Window plus one dreaming page | 20/28 | 25/28 | 0.798 | 411,508 | 0/150 |
| Same, paragraph units | 20/28 | 25/28 | 0.804 | 143,694 | 0/150 |

The third row accepts the wiki page as a gold source for the seven
questions its cluster covers (14-18, 28, 30). Scored against the original
files only, recall in the top five stays at 24/28 while gold-at-1 falls to
13, because the page now ranks first for its cluster and pushes the rescue
plan down a place or two. Both readings belong here: the page didn't hide
the evidence, and it did become the first thing read, which is the point
of a middle layer and the risk of one.

Three things stand out beyond the headline.

- **The window costs bytes.** Windowed sections are bigger than raw ones,
  since changelogs and archived notes have dense little sections while
  settled guides and skills have long ones. Fewer, righter hits aren't
  automatically cheaper, and paragraph units are where the token saving
  actually lives, at about a third of the bytes for the same recall.
- **Four paraphrase misses became three.** Check-only (28) arrived with
  the page. A version number as proof of latest (21), network git on a
  restricted host (24) and what a standing agent is (26) still miss,
  because no page yet uses the words the questions use. That's the
  semantic-search ceiling the plan prices at roughly 2 GB of local
  models, and it's also a to-do list for dreaming.
- **Two questions can't be answered from markdown at all.** No index
  fixes that. Either the workstream checker grows a document, or search
  learns to read script docstrings, and dreaming is what would notice.

## The dreaming pass itself

One cluster, one page: `ai_docs/wiki/coordinator-health.md`, at about 70
lines with three sources. It wasn't allowed to touch anything else, and
it didn't; the capped diff is the page plus the regenerated index line.
Claims are dated, the 2026-12-15 audit is named as an audit rather than
as current state, and the page says plainly that it doesn't claim a later
state than its sources show. No transcripts, no client names, nothing
deleted, and no claim invalidated yet, because the page is new.

## What would change the conclusion

Pages written blind to the questions, over more clusters, with the same
gold; an answering arm with blind grading for correctness and staleness;
and a local hybrid arm on a host that already has the models, judged on
whether it recovers the three remaining paraphrase misses without giving
up the window's clean stale count. Until then the supported claim is
narrow: a window plus ranked sections puts the known source in the top
five for 24 of 28 answerable questions with nothing stale beside it, and
one dreaming page added one more under conditions that flattered it.

## Reproducing it

    python3 scripts/wiki.py --today 2026-12-23 eval --exclude-wiki --all
    python3 scripts/wiki.py --today 2026-12-23 eval --exclude-wiki
    python3 scripts/wiki.py --today 2026-12-23 eval
    python3 scripts/wiki.py --today 2026-12-23 eval --para

`eval` prints the raw rows as JSON and deliberately doesn't score them,
since what counts as the right source is a judgement that belongs in a
report like this one rather than inside the tool being judged.
