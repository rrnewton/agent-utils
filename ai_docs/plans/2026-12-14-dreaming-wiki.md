# Dreaming: a wiki, a sliding window, and a smaller injected layer

Governing plan for #3101 dreaming-wiki, 2026-12-14. A proposal until
the owner has seen it; no approval is claimed. Owner request: no punitive process enforcement on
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
   is the truth. zk is the best
   off-the-shelf alternative if writing a few hundred lines is refused, at
   note rather than paragraph granularity.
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
No nightly automation, no AGENTS.md rewrite, and no code beyond the search
tool until the owner has seen this plan.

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
