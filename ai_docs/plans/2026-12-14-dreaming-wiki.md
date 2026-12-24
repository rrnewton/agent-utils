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

Code is debt, so this section decides what we reuse. It was written before
the measurement below, although the FTS5 arms ran through a prototype of
the eventual tool, so code existed before those numbers whatever order the
commits landed in. The recommendation is reuse, with a thin owned gap:
SQLite's FTS5 module does the ranking, ripgrep stays the zero-index
fallback, and we write only what no candidate knows about — this
repository's units, dates and sliding window. No off-the-shelf wiki or
notes tool fits the contract closely enough that adopting it would delete
that gap. In each case the units, dates and window would still be ours to
write beside a new runtime, although nobody measured a wrapper against the
whole tool, so that comparison stays a judgement rather than a number.

The contract each candidate was judged against: paragraph, section and
article units with a heading trail (a note-level hit still costs the
reader the whole note, which is the token problem this plan exists to
fix); plain markdown in git, offline, with no server and no model
download; a default sliding window derived from live-issue citations,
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
  that moves with live issues and links still needs our collector in
  front of it. The install still matters, at its real price rather than
  an inflated one. QMD's README documents an embedding-only path with no
  expansion or reranking model, about 300 MB; the roughly 2 GB figure is
  the full hybrid's three GGUF models. It needs Node 22 or Bun, and this
  host ships Node 16, but `scripts/with-node22` provisions the pinned 22
  rather than leaving it absent. Native `node-llama-cpp` and restricted
  egress remain real costs, and re-ranking would make output a function
  of a model version, which the eval's stable-output rule doesn't want
  yet. Adoption may still lose on runtime and disk, just not on a
  sevenfold price. The trigger below tries a phrase boost in FTS5 first,
  then adopts QMD only for the misses that survive it.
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

The frozen 30 questions below were run, verbatim, against the corpus at
`a1f7b93aad18`, the base the first slice branched from (450 markdown files
across `ai_docs/`, `common/docs/`, `skills/` and `AGENTS.md` with this plan
excluded, because it lists the questions and would otherwise find its own
question sheet; about 6.5 MB of body text). The gold map, scorer and every
arm live in `scripts/wiki_eval.py`, and the eval report names the exact
checkouts and commands, so these numbers reproduce rather than resting on
scratch. Two questions have no markdown source at all -- their answers live
in a script docstring -- so recall carries 28. Scoring is file-level: any
section of a gold file in the top five counts, whether or not that section
answers the question. Cost is the bytes of the top five hits, with tokens
at roughly four bytes each.

| Arm | Docs | Gold at 1 | Gold in top 5 | MRR | Top-5 bytes | Stale hits |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep, any content word | 450 | -- | 28/28 anywhere | -- | 23,081,561 total output | unfiltered |
| ripgrep, every content word | 450 | -- | 15/28, 5 questions empty | -- | 13.7 files a question | unfiltered |
| FTS5 sections, everything | 450 | 13/28 | 21/28 | 0.574 | 435,026 (~109k tok) | 18/150 |
| FTS5 sections, simple filter | 265 | 18/28 | 24/28 | 0.744 | 483,477 (~121k tok) | 0/150 |
| FTS5 sections, window without its link hop | 158 | 19/28 | 25/28 | 0.775 | 518,629 (~130k tok) | 0/150 |
| FTS5 sections, full window | 165 | 19/28 | 24/28 | 0.768 | 518,645 (~130k tok) | 0/150 |
| FTS5 paragraphs, full window | 165 | 17/28 | 24/28 | 0.732 | 110,398 (~28k tok) | 0/150 |

Ripgrep frames the problem rather than losing a contest. A skilled agent
picks distinctive terms and does far better than either mechanical arm, and
there's no skilled-terms baseline here, but mechanically the choice is
stark: any-word matching finds every known source buried in about 254 files
and three quarters of a megabyte of lines a question, while every-word
matching loses half the answers. Ranking is what an index buys.

The ablation is the part that changes the conclusion, and a cold review had
to ask for it. The simple filter drops only archived, superseded and stale
material, changelogs, rendered copies and transient stubs, for 265
documents, 24/28 in the top five, 18 at first, MRR 0.744 and 483,477 bytes.
The full window gives the same 24/28, one more at first, MRR 0.768, and
more bytes at 518,645. Its link hop actually costs a question on this set,
pulling in seven documents and pushing question 26's gold file to sixth,
which is why the window without the hop reaches 25/28. So the citations,
dates and links that justify owning a collector haven't yet earned anything
measurable. The window stays because it defines what's current as the wiki
grows and cited material should be reachable, and deleting a rule over one
in-sample question would be overfitting of another kind, but nobody should
say the window did most of the work. Exclusions and ranking did.

Zero stale hits aren't a finding either. The window excludes those statuses
by construction, and "stale" means only the partition or a declared status,
not age. The numbers are in-sample as well: the changelog exclusion came
from seeing this measurement, and the heading weight and stopword list were
never held out. Paragraphs match sections on recall for about a fifth of
the bytes, while missing a different question, which matters for how the
tool should be used even though sections stay the default unit a reader can
act on. Nested sections also spend top-five slots on a repeated file for 25
of 30 questions, so the token cost is worse than the ranking suggests.

### What semantic search would add, and what it costs

Embeddings weren't measured, and the reason is concrete rather than
procedural. No local model existed on this host on 2026-12-23: no QMD,
Ollama or Hugging Face cache, and no sentence-transformers, torch or
numpy in the Python here. Downloading even the embedding-only model onto
tight disk through restricted egress to answer a planning question pays
the cost under discussion, and sending the corpus to a hosted embedding
service isn't on the table at all -- transcripts aside, the working docs
aren't ours to upload for an experiment.

The four misses aren't all paraphrase, which is where the first draft
overclaimed. Two are vocabulary gaps: a version number as proof a binary is
latest (question 21, gold ranked 40th, and the source never says "latest")
and network git on a restricted host (24, 26th, never "restricted"). The
other two have their exact terms in the gold file. What a standing agent is
(26) ranks sixth, and what check-only promises (28, with check, only,
watcher and state all present) ranks 25th, so that's OR-ranking losing the
phrase rather than missing the words. A phrase boost in FTS5, through a
phrase or NEAR clause beside the OR terms, might recover those without any
model at all.

Semantic search's honest ceiling is therefore four questions, and only two
of them are plainly its to claim. That's real. At about 300 MB for QMD's
embedding-only path, with Node 22 provisioned by `scripts/with-node22`, it
also isn't the purchase the first draft priced, although a native runtime,
re-embedding whenever the model changes, and output that moves with model
versions still count against it. Dreaming attacks the vocabulary pair from
the other side, since a wiki page written in the words people ask with is
findable by keyword.

Per tool, semantic value breaks down this way. QMD is the only candidate
whose semantic search is local, first-class and built for agents --
embedding model, re-ranker and query expansion all on device -- so it's
the adoption trigger named below, at the install cost above and with an
index to keep fresh. Basic Memory offers semantic and hybrid search too,
but beside its own schema, watcher and optional cloud, and the local
install still pulls models through PyPI; adopting it for embeddings
means adopting a memory product. zk, Tantivy, sqlite-utils, mdBook,
Quartz and this plan's FTS5 are keyword systems, differing in ranking
and runtime rather than kind, and none of them would find the two
vocabulary misses either, although a phrase boost might find the other
pair. SilverBullet, Gollum, Foam and Obsidian keep
search inside a server or an editor, so semantic plugins there don't
help a headless agent or an eval. Privacy follows the same lines: local
keyword and local embeddings both keep the corpus here, hosted anything
doesn't, and offline use is free for FTS5 while QMD is offline only after
its models arrive.

The trigger stays measured, and it goes cheapest first. A later eval run
adds the phrase-boost arm in FTS5 before any model enters the picture,
judged on questions 26 and 28 and on what it does to everything else. Only
then, on a host that already has the model, does a local embedding-only QMD
arm get judged on what survives; if it recovers most of the remaining
misses without wrecking ranking inside the top five, QMD earns adoption for
retrieval and we keep only the collector. Zero stale hits isn't part of the
test, since exclusions give that to any arm by construction. Until then,
semantic search is a two-question vocabulary claim, four at the very most,
at about 300 MB, and the cheaper work is a phrase boost and the wiki pages
that close the vocabulary gap.


So the build case is narrow, and it's worth saying plainly what it
isn't. We aren't writing a search engine, a wiki, a renderer or a sync
layer. FTS5 ranks, git stores and reviews, markdown is the truth, and
the index is built in memory per query. What we own is a
standard-library Python tool: splitting markdown into the three units,
reading dates and status the way this repository writes them, computing
the window from citations and links, enforcing the wiki schema, and
printing stable rows, plus a separate evaluator carrying the gold map so
the tool doesn't judge itself. Both are repository infrastructure beside
`scripts/workstream_check.py`,
not installable tools, because they only know how to read this
repository; they carry no version of their own.

The debt has deletion triggers, written down so a later reader can act
on them. If a phrase boost leaves semantic misses that a local embedding-only
arm recovers, adopt QMD for retrieval and keep only the window
collector. If the corpus grows an order of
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
   clearly, naming ripgrep. The index is built in memory for one unit kind
   per query -- about a third of a second at this corpus size, where a
   persistent copy cost about 43 MB a checkout with no eviction -- so
   markdown in git is the only state. Repository hygiene runs
   `wiki.py check` on every change, and it validates slug, front matter,
   status, updated, sources and supersedes plus INDEX.md drift. The existing-software section above supersedes this
   plan's first guess that zk was the best off-the-shelf alternative:
   QMD is closer, and the measured trigger for adopting it is stated
   there.
3. **Sliding window as a view, not a move.** Keep the explicit archived
   partition. The search default scope is the window, and INDEX.md isn't
   it: the index lists every current wiki page, windowed or not, since a
   page nobody has linked lately is still the page on its topic. Settled
   material is always in, because it's current by definition and a window
   that dropped it would search almost nothing until the wiki grew. That
   means `AGENTS.md`, `ai_docs/AGENTS.md`, `common/docs/` and `skills/`,
   and settled material was 122 of the 165 windowed files when this was
   measured, so it isn't a footnote. The window governs `ai_docs/`:
   wiki pages updated within 90 days or linked recently from material
   already in, plans a live (open or in-progress) issue still cites,
   reports from the last 45 days with a future date never counting as
   recent, reference a windowed wiki page links to, and one hop of links
   from those seeds only. Archived, superseded and stale material never
   enters, not even through a link and including a path a page's
   `supersedes:` names, and neither do transient stubs, changelogs or
   rendered copies; all of it is one `--all` away. Two layers are
   currently vacuous rather than covered, and saying so beats claiming
   every layer has a rule: `ai_docs/README.md` has no window rule and
   isn't in unless a seed links it, and `reference/` holds only a README,
   so its rule admitted nothing in the measured corpus. A file archives
   when its episode ends or a wiki page supersedes it; age alone only
   leaves the window.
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
Retrieval over the frozen questions, 28 of them answerable from markdown
and scored at file level: raw FTS5 sections put the known source file in
the top five for 21/28 with 18 stale hits in 150, a simple exclusion filter
reached 24/28, the full window also reached 24/28 for more bytes, and one
manual dreaming page over coordinator health made it 25/28. The window's
zero stale hits are true by construction, its numbers are in-sample, and
the page's author had read the questions, so that last step is an upper
bound. No model answered anything. Nightly automation and an AGENTS.md
rewrite aren't supported by this; a phrase-boost arm and blind pages over
more clusters are the next evidence worth having.

Changelogs and rendered guides deserve a note of their own, since they sit
in settled territory and stay out anyway. A changelog's file date is recent
while its entries are history, and its dense little sections out-ranked the
current answer in the measurement above -- which is where the exclusion came
from, hence the in-sample caution -- while a rendered guide is a generated
copy of a template that's already in. Everything else the first slice had to
decide is in the design above now, rather than recorded here as an
interpretation a reader could miss.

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

## Schema and search, as specified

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

`SCHEMA.md` owns that shape, and `INDEX.md` lists every current page
rather than the window: one line a page, generated, never hand-edited, with
repository hygiene checking the schema and the index on every change.
Search is one standard-library Python tool, FTS5 probed at start and refused
clearly naming ripgrep when absent. Units are paragraph (blank-line block,
code fences whole), section (heading to next heading of same or higher
level) and article. The index is built in memory for one unit kind per
query, because a persistent copy cost about 43 MB a checkout with no
eviction for a rebuild of about a third of a second; if the corpus grows
enough that the rebuild hurts, a bounded index earns a look with its
eviction rule designed at the same time. Default scope is the window;
`--all` adds archived and superseded, `--since` reads the same date the row
prints. Output is stable: path, heading trail, date, status, unit text, in
rank then path order, so two runs on one tree agree byte for byte. The
evaluator is a separate script carrying the gold map and scorer, since the
tool shouldn't judge itself. Tests cover unit splitting, front-matter and
filename dates, window membership including the hop, supersedes, unwindowed
linkers, live issues and future dates, schema breaks, FTS5 absence, and a
query whose answer is known.
