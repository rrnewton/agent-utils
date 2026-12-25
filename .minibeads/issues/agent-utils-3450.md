---
title: 'big-picture-skill: a read-only skill answers what a topic means, with its tiers kept apart'
status: closed
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- skills
- vibe-talk
created_at: 2026-12-25T13:05:03.011778535+00:00
updated_at: 2026-12-25T16:25:03.503560421+00:00
closed_at: 2026-12-25T16:25:03.503560310+00:00
claimed_at: 2026-12-25T13:05:28.779293215+00:00
claimed_until: 2026-12-27T13:05:28.779174907+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase two of #3449 big-picture-glossary-program, and the first slice this lane builds beside #3447 daily-understanding-metric. It touches skills and docs rather than vibe-talk code, so the two slices can gate in either order.

Assembling a big picture by hand takes a lane most of a morning, because the evidence sits in a plan, an issue whose body and timestamp disagree, a gate ledger, a farm report that disclaims its own gate claim, and live instances nobody had compared. An agent that reads only the newest document will repeat something stale with complete confidence. There's no Big Picture skill today; vibe-talk-history and vibe-talk-recap are the communications skills that exist.

# Design

`skills/big-picture/SKILL.md` holds the evidence contract, not a second copy of vibe-talk's machinery. Fetch before believing anything, read the remote-tracking ref when a checkout is behind, bracket windows by the landing heads at or before each edge, since committer dates miss overnight stacks, scope the live surfaces and the topic's reach before gathering, take the cheap checks first since ancestry and an exact-tree ledger row often settle a live question, and only then read wiki, plans, issues, code and ledgers in authority order, with the owner's own messages for intent where those are authorised. Landed code, a gated tree, live enabling and unverified claims stay apart wherever the distinction matters, because a farm run isn't a gate and a gate isn't a deploy.

The answer is semantic prose with links inside the sentences that lean on them. Discuss already provides the navigation index, so an expensive answer that's merely the pane with more words has failed. A dated opening says when the evidence was fetched and which main commit it read, open questions come with their owners, and a missing Daily summary gets said in plain words.

Where the code at the fetched ref carries a metric report command, the skill quotes the aggregate fields its documentation exposes rather than the document whole, and it doesn't recount records in prose. Where no such command exists yet, it says there's no metric to report. The catalogue entry goes in `skills/README.md` under shared practice, beside the history and recap skills it composes with; a vibe-talk communications page can wait, because creating one would put this slice in another lane's tree for a link. Setup doesn't link shared-practice skills today, so landing alone won't make this discoverable in a harness; that's a follow-on for the setup flow, named here rather than assumed.

# Acceptance Criteria

- The skill and its catalogue entry land, read-only throughout: it enables no channel, runs no gate, moves no read state, and coins no glossary entries.
- A three-topic eval runs for real, covering a tracker that lags the code, work that landed but isn't live, and a window where nothing changed. Every load-bearing claim carries a pinned link, a host-local path or command with its time, or an explicit unverified mark, the tiers stay apart, and the answer admits what it couldn't verify.
- Gaps the eval exposes, where the glossary or planning conventions should have answered, go on #3449 rather than into the skill as private definitions.
