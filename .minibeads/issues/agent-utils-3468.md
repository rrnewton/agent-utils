---
title: 'system-search-tools: search and agent tools include infrastructure only when asked'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
created_at: 2026-12-25T22:08:52.657464119+00:00
updated_at: 2026-12-26T02:53:25.955637000+00:00
---

# Description

[galaxy-preview mu-bigprogram] Slice three of #3453. Search partitions transcripts after the merge cut everything to the limit, so classed hits consume slots, and no agent tool excludes them except by accident.

Include-system plumbing runs through search, the MCP schemas, REST query structs and the cache-only CLI, because the tool CLI builds REST requests rather than calling the executor. Discuss follow-up tools strip the flag, or the model could undo always-excluded through the back door.

# Design

Explicit asks stay explicit: reading a message by id, fetching a document by key and manual read-aloud aren't filtered. The owner-prompts CLI must not be filtered at all, since an owner reply in a definition thread is intent no server has surfaced yet.

One flag, spelled in `system_threads.rs` so the surfaces can't drift: REST query structs take `include_system=true` or `include_system=false` (a bool, never `=1`, because the generated tool CLI spells a manifest boolean `true`), MCP offers a boolean `include_system` argument defaulting to false, and the CLI says `--include-system` throughout. The generated tool subcommands get that from the manifest, while the hand-written cache-only commands and the server `search-server` take the same standalone flag wherever this slice filters them; `prompts` takes no such flag. The Discuss follow-up tools don't offer the argument and strip it if it arrives.

This slice flips `system_messages_supported` on, and no earlier slice may. By here the raw surfaces (#3470), Discuss, Daily and documents (#3467) and search and the tools all honour the flag, so the claim finally means something; flipped any earlier, the server would say it understands system messages while search still returned them unasked. It's true whether or not a store is configured, since #3470's title-only classifier honours the flag either way.

# Acceptance Criteria

- Search slots aren't consumed by hidden hits, and the flag returns them.
- Every agent tool is checked, including the three counting paths.
- The prompts CLI still shows an owner reply in a system thread.
- The capability turns true in this slice and no earlier one, with and without a store configured.

# Notes

## Cold review fold, 2026-12-25 ET: `/page` is already filtered, and the CLI and MCP disagree

[galaxy-preview] This issue's premise isn't quite the tree it will start from. One route behind a tool didn't wait, because `GET /api/v1/channels/{id}/page` is both the page's history walk and the manifest's `read_page`, and #3470 system-raw-surfaces had to filter the history walk. Filtering it there was probably right. The divergence it left behind belongs here by name rather than as something this slice finds.

The generated tool CLI builds REST requests, so its `read_page` now hides system traffic by default, and the manifest offers no `include_system` argument for a caller to ask for it with. The route itself does take `include_system=true` or `include_system=false`, in the settled spelling, so the plumbing this slice owes the CLI is the manifest argument rather than a new filter. MCP went the other way entirely. Its `run_page` calls `ops::page` directly instead of going through the route, and the internal read stays unfiltered on purpose for catchup and recap, so MCP's `read_page` still returns everything, system traffic included, whatever anybody asked for.

Transcripts widen the same split, and they're the part the flag won't close on its own. The route's excluded set always holds transcripts, so the CLI's `read_page` lost agent transcript roots that MCP's still carries, and `include_system=true` doesn't bring them back. This slice should decide what each tool owes a transcript and pin it in the every-tool check, instead of letting the answer fall out of which door a caller happened to use.

One MCP change in #3470 system-raw-surfaces isn't a read filter and doesn't need redoing: `mark_read` goes through the dismissal guard and reports what dismissal kept, offers no flag, and hides nothing. Everything else above stands, the capability included.
