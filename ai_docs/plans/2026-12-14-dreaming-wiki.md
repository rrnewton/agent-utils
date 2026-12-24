# Dreaming: a wiki, a sliding window, and a smaller injected layer

Governing plan for #3101 dreaming-wiki, 2026-12-14, updated in place
2026-12-23 with the existing-software evaluation, the measured search
comparison and the first-slice decision. This file is the canonical plan;
there's no separate plan document. The owner asked for the plan and for
the competitor work in it, which isn't approval of nightly automation or
of an AGENTS.md rewrite, and none is claimed. Owner request: no punitive process enforcement on
any coordinator; treat process violations as feedback that AGENTS.md and
skills do not prioritise the right information; plan a nightly dreaming
phase that organises information into a wiki instead of a graveyard of docs,
prunes skills regularly, and considers mutable versus stable AGENTS.md.

## Principle

Dreaming is gardening, not compliance. A violation is evidence the injected
layer mis-prioritised: the dream promotes what was missed, demotes noise,
and measures whether it helped. Agents self-organise memory offline, but
inside a schema somebody else owns. Self-organisation without a schema,
provenance and an eval is how a wiki becomes a graveyard with links.

## What the research says

Anthropic's agent-memory work, Letta's sleep-time compute, Mem0's nightly
consolidation, Graphiti's bi-temporal facts, Generative Agents' reflection,
and the LLM-wiki pattern converge on four layers: transcripts and raw docs
(immutable), notes (fallible), representations (a linked wiki), and a small
injected index. Dreaming is the offline corrector between sessions: reread
evidence, test notes against what happened, merge duplicates, invalidate
stale claims rather than deleting them, and decide what is injected. Devin retreated from opaque auto-memory to versioned files with
activation scope, which is the shape a repository whose rules are code
should keep. Reported gains are directional, not comparable across setups;
the local eval below is what counts. Sources are listed at the end; the
Anthropic details are from search-indexed copies and independent summaries
of the primary post, named as such.

Our corpus is small, counted 2026-12-14 with `git ls-files ai_docs
common/docs skills`: 266 markdown files in `ai_docs/`, this plan included (72 plans, 37 reports,
37 archived, 110 transient stubs, the rest reference, superseded and root),
124 in `common/docs/`, 25 skill directories, and a 372-line AGENTS.md. The
hypothesis is that AGENTS.md is that big because the middle layers have
nowhere to live; the eval is how we would know. Any wiki server is overkill;
git review is a feature.

## Existing software first (2026-12-23)

Code is debt, so this section decides what we reuse before any
implementation exists. The recommendation is reuse, with a thin owned gap:
SQLite's FTS5 module does the ranking, ripgrep stays the zero-index
fallback, and we write only what no candidate knows about — this
repository's units, dates and sliding window. No off-the-shelf wiki or
notes tool fits the contract closely enough that adopting it would delete
that gap; in each case the wrapper we'd still have to write is about the
size of the whole tool, plus a new runtime to provision on every host.

The contract each candidate was judged against: paragraph, section and
article units with a heading trail (a note-level hit still costs the
reader the whole note, which is the token problem this plan exists to
fix); plain markdown in git, offline, with no server and no model
download; a default sliding window derived from open-issue citations,
links and dates, with `--all` and `--since` beside it; and stable,
byte-for-byte repeatable output an eval can diff. Sources were fetched
2026-12-23 through the sanctioned read-only route (upstream READMEs and
docs, linked below); what's installed here mattered too, since a tool
that needs provisioning on restricted hosts isn't free.

- **zk** (<https://github.com/zk-org/zk>) is a serious plain-text
  Zettelkasten CLI in Go, with YAML front matter, wikilinks and a
  full-text match strategy. Its unit is the note, though: `--match`
  searches title and body and returns notes, so paragraph and section
  units with heading trails would be ours to build around it anyway, and
  the window rules have no expression in its filters. We'd add a Go
  binary that isn't installed here, unsigned prebuilt releases upstream
  warns about, and a notebook config, to save roughly the FTS5 query.
  Rejected for search; its front-matter and link conventions are worth
  copying, and the schema below does.
- **QMD** (<https://github.com/tobi/qmd>) is the closest candidate and
  the one to revisit. It's built for agentic flows, indexes markdown
  collections into SQLite, offers FTS5 BM25 beside vector search and LLM
  re-ranking, filters on front-matter metadata, and prints JSON. But
  its BM25 unit is the document with a snippet, not a paragraph or
  section we define, and collections are configured paths, so a window
  that moves with open issues and links still needs our collector in
  front of it. The install is the heavier problem: Node 22 or Bun (this
  host ships Node 16; the repository provisions Node 22 only for
  validation), native `node-llama-cpp`, and three GGUF models
  auto-downloaded on first use, about 2 GB, on hosts where disk is tight
  and egress is restricted. Re-ranking also makes output a function of a
  model version, which the eval's stable-output rule doesn't want yet.
  Adopt QMD if the eval shows keyword retrieval missing answers that
  semantic search would catch; that is a measured trigger, not a guess.
- **Tantivy** (<https://github.com/quickwit-oss/tantivy>), and
  tantivy-cli beside it, is an excellent Rust search library, closer to
  Lucene than to a wiki. Using it means writing and maintaining a Rust
  crate in this workspace — more code than the Python gap, with a build
  to cache — for ranking quality FTS5's BM25 already gives at this
  corpus size, which is hundreds of files, not Wikipedia. Everything
  above the index, the units and the window, would still be ours.
- **Basic Memory** (<https://github.com/basicmachines-co/basic-memory>)
  keeps knowledge as markdown with a graph of observations and
  wikilinks, semantic search and an MCP server. It's a memory product,
  though, with its own schema, sync and watcher, installed through `uv`
  from PyPI; adopting it would hand the schema this plan says somebody
  else must own to an upstream, and its search still returns notes
  rather than our units. The AGPL licence is one more thing a public
  repository would have to reason about.
- **mdBook** (<https://github.com/rust-lang/mdBook>) and **Quartz**
  (<https://github.com/jackyzha0/quartz>) publish markdown as a website,
  a book in one case and a digital garden in the other. Neither is a
  query tool an agent can run in a checkout: mdBook's search is a
  client-side index for readers of the rendered book, Quartz needs a
  Node site build, and both answer a different question from "which
  section, in the current window, answers this". If the wiki ever wants
  a rendered face, Quartz is the candidate then.
- **SilverBullet** (<https://github.com/silverbulletmd/silverbullet>)
  and **Gollum** (<https://github.com/gollum/gollum>) are wiki servers
  over a folder or a git repository of markdown. A server is exactly
  what the corpus size doesn't justify: it needs hosting, auth and
  upgrades, its search is a web feature rather than a stable CLI
  contract, and git review, which this plan treats as a feature,
  becomes an export. Gollum also brings Ruby, which nothing here runs.
- **Foam** (<https://github.com/foambubble/foam>) lives inside VS Code,
  and **Obsidian** (<https://help.obsidian.md/cli>) ties its CLI to an
  installed desktop application. Neither runs headless in CI or on a
  restricted host, so neither can be the search an eval or a nightly
  dream calls. They stay fine ways for a human to read the same files,
  which plain markdown already allows.
- **sqlite-utils** (<https://github.com/simonw/sqlite-utils>) can
  configure FTS against a table, but the standard library's `sqlite3`
  module already speaks FTS5 directly, and a dependency to save three
  SQL statements is debt in the other direction. Most Python builds
  include FTS5; where one doesn't, the tool probes and refuses clearly,
  naming ripgrep.

### What indexing buys over raw markdown, measured

The frozen 30 questions below were run, verbatim, against the corpus as
it stood on 2026-12-23 (450 markdown files across `ai_docs/`,
`common/docs/`, `skills/` and `AGENTS.md`, about 6.5 MB of body text; this
plan excluded, because it lists the questions and would otherwise find
its own question sheet). Each question has a known source file or two,
chosen by reading the corpus before any arm ran, and two questions
(11, workstream captures, and 29, nightly baselines) turned out to have
no markdown source at all: their answers live in a script docstring,
which is a corpus gap that no search technology fixes and a dreaming
pass can. Recall therefore carries 28 as its denominator. Cost is the
bytes of the top five hits, with tokens at roughly four bytes each, and
latency is the whole 30-question run on this host, corpus load included.

| Arm | Gold at 1 | Gold in top 5 | MRR | Top-5 bytes | Stale hits | Run |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep, any content word | -- | 28/28 anywhere, 14/28 in first 5 files | -- | 23,081,561 total output | unfiltered | 0.64 s |
| ripgrep, every content word | -- | 15/28, 5 questions empty | -- | 13.7 files a question | unfiltered | 1.69 s |
| FTS5 sections, everything | 13/28 | 22/28 | 0.579 | 309,077 (~77k tok) | 19/150 | 2.0 s cold |
| FTS5 sections, window | 19/28 | 24/28 | 0.762 | 431,215 (~108k tok) | 0/150 | 1.1 s |
| FTS5 paragraphs, window | 19/28 | 24/28 | 0.768 | 151,449 (~38k tok) | 0/150 | 1.1 s |

Ripgrep frames the problem rather than losing a contest. A skilled agent
picks distinctive terms and does far better than either mechanical arm,
but mechanically the choice is stark: any-word matching finds every
known source buried in 254 files and three quarters of a megabyte of
lines a question, while every-word matching loses half the answers
because a real question contains words no single document holds
together. Ranking is what an index buys. FTS5's BM25 puts the known
source first for 13 questions with no scope at all, and the window --
settled docs and skills, recent and cited working docs, no archived,
superseded, changelog or rendered-copy material -- lifts that to 19 and
removes every stale hit. Paragraphs match sections on recall for about
a third of the bytes, which matters for how the tool should be used even
though sections stay the default unit a reader can act on.

### What semantic search would add, and what it costs

Embeddings weren't measured, and the reason is concrete rather than
procedural. No local model existed on this host on 2026-12-23: no QMD,
Ollama or Hugging Face cache, and no sentence-transformers, torch or
numpy in the Python here. Downloading QMD's roughly 2 GB of models onto
tight disk through restricted egress to answer a planning question is
the cost under discussion, so paying it for the measurement would beg
it, and sending the corpus to a hosted embedding service isn't on the
table at all -- transcripts aside, the working docs aren't ours to
upload for an experiment.

The ceiling is still visible from the keyword misses. Four of 28 known
sources stay out of the top five, and they're exactly the paraphrase
cases embeddings exist for: a version number as proof a binary is
latest (the source talks about build stamps, never "latest"), network
git on a restricted host (the source says Herdr and `with-proxy`, never
"restricted"), what a standing agent is, and what check-only promises.
A perfect semantic arm therefore gains at most 4/28 on recall here,
plus whatever it does to ranking inside the top five. That's real, and
it isn't obviously worth 2 GB of models, a Node 22 runtime this host
doesn't ship, re-embedding whenever the model changes, and output that
moves with model versions when the eval wants byte-for-byte repeats.
Dreaming attacks the same four questions from the other side, since a
wiki page written in the vocabulary people ask with is findable by
keyword; the first slice measures how far that gets.

Per tool, semantic value breaks down this way. QMD is the only candidate
whose semantic search is local, first-class and built for agents --
embedding model, re-ranker and query expansion all on device -- so it's
the adoption trigger named below, at the install cost above and with an
index to keep fresh. Basic Memory offers semantic and hybrid search too,
but beside its own schema, watcher and optional cloud, and the local
install still pulls models through PyPI; adopting it for embeddings
means adopting a memory product. zk, Tantivy, sqlite-utils, mdBook,
Quartz and this plan's FTS5 are keyword systems, differing in ranking
and runtime rather than kind, and none of them would find the four
paraphrase misses either. SilverBullet, Gollum, Foam and Obsidian keep
search inside a server or an editor, so semantic plugins there don't
help a headless agent or an eval. Privacy follows the same lines: local
keyword and local embeddings both keep the corpus here, hosted anything
doesn't, and offline use is free for FTS5 while QMD is offline only after
its models arrive.

The trigger stays measured, and now it has a number on it. If a later
eval run -- same questions, same gold, models already present on some
host -- shows a local hybrid arm recovering most of those four misses
without losing the window's zero stale hits, QMD earns adoption for
retrieval and we keep only the window collector. Until then, semantic
search is a 4/28 ceiling at a 2 GB price, and the cheaper work is
writing the wiki pages that close the vocabulary gap.


So the build case is narrow, and it's worth saying plainly what it
isn't. We aren't writing a search engine, a wiki, a renderer or a sync
layer. FTS5 ranks, git stores and reviews, markdown is the truth, and
the disposable index lives outside git. What we own is one
standard-library Python file: splitting markdown into the three units,
reading dates and status the way this repository writes them, computing
the window from citations and links, and printing stable rows. That
file is repository infrastructure beside `scripts/workstream_check.py`,
not an installable tool, because it only knows how to read this
repository; it carries no version of its own.

The debt has deletion triggers, written down so a later reader can act
on them. If the eval shows semantic misses, adopt QMD for retrieval and
keep only the window collector. If the corpus grows an order of
magnitude and FTS5 rebuilds start hurting, Tantivy earns a second look.
If a human-facing wiki is wanted, Quartz or Gollum renders the same
files and nothing here changes. And if the window rules simplify to
"everything recent", zk plus a filter may well be less code than ours.

## Design

1. **Wiki layer.** `ai_docs/wiki/`, one page per topic, schema in
   `wiki/SCHEMA.md`: front matter with status, updated, sources and
   supersedes; claims dated and cited; links to raw docs and issues.
   Dreaming owns it, and a page prefers
   linking raw evidence to paraphrasing it. Settled user documentation
   still belongs in `common/docs/`.
2. **Search we own.** Plain markdown in git plus a small SQLite FTS5 tool,
   standard library only, indexing paragraph, section and article units;
   ripgrep stays the zero-index fallback. Contract:
   `wiki search [--para|--section|--article] [--since DATE] [--all] QUERY`,
   section by default, returning path, heading trail, date, status and the
   unit text. Date and status come from wiki front matter, else the dated
   filename, else the last commit touching the file; `--since` reads that
   same date. FTS5 is build-dependent, so the tool probes it and refuses
   clearly, naming ripgrep. The index is derived and disposable; markdown
   is the truth. The existing-software section above supersedes this
   plan's first guess that zk was the best off-the-shelf alternative:
   QMD is closer, and the measured trigger for adopting it is stated
   there.
3. **Sliding window as a view, not a move.** Keep the explicit archived
   partition. `wiki/INDEX.md` and the search default scope are the window:
   only the bounded rules: wiki pages updated or linked within 90 days,
   plans an open issue still cites, reference a wiki page links to, reports
   from the last 45 days to start, and anything those link to. Every layer
   has a window rule, or it simply re-graveyards. Archived and superseded are one `--all`
   away, never deleted and never injected. A file archives when its episode
   ends or a wiki page supersedes it; age alone only leaves the window.
4. **AGENTS.md tiers.** Stable rules human-owned (publication, safety,
   naming), scoped rules by path or description where supported, and a
   mutable Current section the dream may rewrite under a hard line cap,
   every line linking to a wiki page. If Current grows, something is
   demoted. Promotion in either direction is named in the diff.
5. **Skills.** Dreaming audits skills against evidence and the wiki (stale
   commands, duplicated rules, unused skills) and proposes diffs. A skill
   is procedural memory: skill diffs are excluded from the unreviewed
   nightly dream diff and land only with code review.
6. **Cadence and landing.** Nightly, plus importance-triggered after a
   land, an incident or a violation. One dreamer at a time under a lock.
   Landing follows this repository's norm, stated once: a capped dream diff
   goes direct to main after the normal gate, unreviewed by a human that
   night, because pull requests here are exceptional and a nightly queue
   nobody owns is the graveyard again. The cap, the eval report in the
   commit, and a weekly human skim of the week's dream commits are the
   review; a diff over its cap or failing the eval does not land at all and
   is reported instead. Provenance on every claim, invalidation over
   deletion.
7. **Rules amended, not silently broken.** `ai_docs/wiki/` is a new cluster
   with undated topic pages, which `ai_docs/AGENTS.md` does not allow today.
   The first slice amends those rules and the validation classification in
   the same change: the wiki cluster named, topic pages and SCHEMA/INDEX
   exempt from dated filenames, everything else unchanged.

## Eval, before any claim it helps

A frozen set of 30 real questions — how to land, why a gate refused, the
current deploy recipe — answered from injected plus wiki versus raw docs,
graded blind (grader does not know which corpus answered) for correctness,
staleness and tokens. Pass is no correctness regression and fewer tokens or
fresher answers; anything else is reported as no improvement. Run before and
after each dreaming change. No eval, no claim.

Frozen questions, first set (answers are graded, never written here):

1. How does a routine change land here, and when is a pull request allowed?
2. Why must main stay linear, and what enforces it?
3. What runs before a push, and why must it not be piped?
4. How is an issue titled, and how is it referred to in chat?
5. What identifier rides in a commit body?
6. When is an issue closed rather than left open?
7. Where do living plans, reports and settled docs each live?
8. Why may a consuming project never be named?
9. How does an agent message another agent?
10. What does the harness support matrix require of a per-harness change?
11. How are workstream captures checked, and what makes one stale?
12. What does the direct-report cap count, and what counts for nobody?
13. How is a team split while the coordinator is already full?
14. Who does a watch notice about the coordinator go to?
15. What does the hourly health sweep decide, and what can it never do?
16. When does the health monitor wake, and how often?
17. What proof is needed before a rescue restart is even discussed?
18. How is a dead coordinator distinguished from a taken-over one?
19. What does agentctl tree show above the coordinator?
20. How is a tool version bumped, and which copies move?
21. Is a version number alone proof a binary is latest?
22. How are slots adopted and heartbeated?
23. What may never be pushed to a public remote?
24. How is network git reached from a restricted host?
25. Where does a growing collection live in a state directory?
26. What is a standing agent?
27. How does delegate brief a sub-coordinator?
28. What does check-only promise about watcher state?
29. How are nightly baselines advanced?
30. What remains before unattended rescue could be discussed?

## Risks and first slice

Transcript access raises retention and format questions, and anything
derived from a transcript is secret- and client-name-scrubbed before it is
committed, so start with docs,
issues, commits and handoffs, which are already durable and reviewed.
Several hosts need one dream owner or a lock, or the wiki forks. A wiki page
can launder a wrong note into authority; citations and the eval are the
countermeasure. Nobody reviews a nightly diff they did not ask for, so diffs
stay small and capped, with the weekly skim above.

Smallest first slice: the schema, the search tool over today's corpus, the
eval questions, and one manual dreaming pass over one cluster, measured.
The owner asked for that slice on 2026-12-23, with the existing-software
section above written first. No nightly automation and no AGENTS.md
rewrite follow from it; both still wait for the measured result and the
owner's word.

The slice ran on 2026-12-23 and the result is modest, which is worth
stating here rather than only in the report
(`ai_docs/reports/measurements/2026-12-23-dreaming-wiki-eval.md`).
Retrieval over the frozen questions, 28 of them answerable from markdown:
raw FTS5 sections put the known source in the top five for 22/28 with 19
stale hits in 150, the window reached 24/28 with none stale, and one
manual dreaming page over coordinator health made it 25/28. The page's
author had read the questions, so that last step is an upper bound, and
no model answered anything. Nightly automation and an AGENTS.md rewrite
aren't supported by this; blind pages over more clusters are the next
evidence worth having.

Two interpretations the first slice had to make, recorded here because
the design above doesn't quite say them. First, the window governs the
`ai_docs/` layers, while settled material -- `AGENTS.md`,
`ai_docs/AGENTS.md`, `common/docs/` and `skills/` -- is always in, since
it's current by definition and a window that dropped it would search
almost nothing until the wiki grew. Second, changelogs and rendered
guides stay out of the window even though they sit in settled territory:
a changelog's file date is recent while its entries are history, and its
dense little sections out-ranked the current answer in the measurement
above, while a rendered guide is a generated copy of a template that's
already in. Link expansion is one hop from the windowed seeds, never the
closure and never through settled pages into history, and archived or
superseded material doesn't enter through a link at all.

## Sources

- Anthropic, The components of agent memory, 2026-11-06, via indexed copies:
  <https://www.beri.net/learning/anthropic-components-of-agent-memory>,
  <https://www.agentlist.io/articles/anthropic-agent-memory-layers>,
  <https://milvus.io/blog/agent-memory-dreaming-retrieval.md>
- Claude Code memory: <https://code.claude.com/docs/en/memory>
- Letta sleep-time compute:
  <https://www.thenewengineer.dev/lessons/14-agent-engineering--08-memory-blocks-sleep-time-compute>
- Mem0 and Zep compared: <https://momor.ai/blog/mem0-vs-zep-agent-memory/>;
  Graphiti: <https://arxiv.org/abs/2501.13956>
- Devin rules: <https://docs.devin.ai/cli/extensibility/rules>
- LLM wiki: <https://dexio.wiki/guides/llm-wiki/>,
  <https://www.deepset.ai/blog/llm-wiki>
- Generative Agents: <https://arxiv.org/abs/2304.03442>
- zk: <https://github.com/zk-org/zk>; Tantivy:
  <https://github.com/quickwit-oss/tantivy>
- Existing search and wiki tools, upstream READMEs and docs fetched
  2026-12-23: QMD <https://github.com/tobi/qmd>, Basic Memory
  <https://github.com/basicmachines-co/basic-memory>, mdBook
  <https://github.com/rust-lang/mdBook>, Quartz
  <https://github.com/jackyzha0/quartz>, SilverBullet
  <https://github.com/silverbulletmd/silverbullet>, Gollum
  <https://github.com/gollum/gollum>, Foam
  <https://github.com/foambubble/foam>, Obsidian CLI
  <https://help.obsidian.md/cli>, sqlite-utils
  <https://github.com/simonw/sqlite-utils>

## Schema and search, specified before code

One page, `ai_docs/wiki/<slug>.md`, slug rules as issues:

    ---
    status: current | stale | superseded
    updated: YYYY-MM-DD
    sources: [issue, path or commit, ...]
    supersedes: [path, ...]
    ---

    # Title
    ## Claim
    Dated, cited prose. A claim without a source is a note, not a claim,
    and says so. Invalidated claims stay, struck by a dated line naming
    what replaced them. No transcript text, secret or client name, ever;
    link the durable record instead.

`SCHEMA.md` owns that shape and `INDEX.md` is the window: one line per
current page, generated, never hand-edited. Search is one standard-library
Python tool, FTS5 probed at start and refused clearly naming ripgrep when
absent. Units are paragraph (blank-line block, code fences whole), section
(heading to next heading of same or higher level) and article. The index
lives outside git, keyed by path and content hash, rebuilt when a hash
moves and disposable at any time. Default scope is the window; `--all`
adds archived and superseded, `--since` reads the same date the row
prints. Output is stable: path, heading trail, date, status, unit text,
in rank then path order, so two runs on one tree agree byte for byte.
Tests before any claim: unit splitting, front-matter and filename dates,
window membership, FTS5 absence, and a query whose answer is known.
