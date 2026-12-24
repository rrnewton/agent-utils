# Wiki search: related work

Checked 2026-12-23 against upstream READMEs and documentation. The
canonical evaluation lives in
`ai_docs/plans/2026-12-14-dreaming-wiki.md`, with the measured comparison
over 30 frozen questions; this page is the index a reader of the wiki
finds first, and it doesn't restate the plan's numbers where they'd drift.

The short answer is that we reused the serious parts. SQLite's FTS5
module ranks, ripgrep covers exact patterns and machines without FTS5,
git stores and reviews plain markdown, and `scripts/wiki.py` owns only
this repository's paragraph, section and article units, its dates, and
its sliding window.

| System | What it does well | Why it isn't the search here |
| --- | --- | --- |
| [zk](https://github.com/zk-org/zk) | Plain-text Zettelkasten CLI, front matter, links, full-text match | Its unit is the note, and the window has no expression in its filters |
| [QMD](https://github.com/tobi/qmd) | Local BM25, embeddings and re-ranking for agents, JSON output | Closest candidate; needs Node 22 and about 2 GB of models for a 4/28 ceiling |
| [Tantivy](https://github.com/quickwit-oss/tantivy) | Excellent Rust search library | A crate to maintain, for ranking FTS5 already gives at this size |
| [Basic Memory](https://github.com/basicmachines-co/basic-memory) | Markdown knowledge graph, semantic search, MCP | A memory product with its own schema, sync and optional cloud |
| [mdBook](https://github.com/rust-lang/mdBook), [Quartz](https://github.com/jackyzha0/quartz) | Publishing markdown as a book or a garden | Renderers rather than query tools an agent can run in a checkout |
| [SilverBullet](https://github.com/silverbulletmd/silverbullet), [Gollum](https://github.com/gollum/gollum) | Wiki servers over markdown or git | Hosting this corpus doesn't justify, and git review becomes an export |
| [Foam](https://github.com/foambubble/foam), [Obsidian](https://help.obsidian.md/cli) | Reading and editing the same files nicely | An editor or a desktop application, neither headless |
| [sqlite-utils](https://github.com/simonw/sqlite-utils) | Configuring FTS against a table | A dependency to save three SQL statements the standard library speaks |

Semantic search deserves its own sentence, because it's the one capability
keyword search genuinely lacks. QMD is the only candidate that offers it
locally and first-class for agents, and the plan names the measured
trigger for adopting it: a local hybrid arm recovering most of the four
paraphrase misses without losing the window's zero stale hits. Until a
host has the models, that arm is unmeasured, and the corpus isn't going
to a hosted embedding service to settle the question.

The debt has other deletion triggers too, all in the plan. A corpus an
order of magnitude bigger earns Tantivy a second look, a human-facing
wiki is Quartz rendering the same files, and window rules that simplify
to "everything recent" might make zk the smaller answer.
