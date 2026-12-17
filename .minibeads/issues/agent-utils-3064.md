---
title: 'semver-enforcement: changed tool code bumps version and changelog'
status: open
priority: 1
issue_type: feature
created_at: 2026-12-14T22:30:00+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Hygiene check: changed tool code => higher semver (patch basically every
commit) + changelog entry, editions agree, counted No-Version-Bump trailer.
Short instruction early in root and each product AGENTS.md. Later slices:
commit in --version for every binary, catch-up bumps per stale tool, DAG
wiring if not in slice 1.

Held order assumed above own held: agent-teams 0.3 (>0.2), wrkslots 0.12 (>0.11.1), wrkviz 0.2 (>0.1.1); vibe-talk owner/au030 held, not touched.
Stack bumps all stale tools except agentctl/farmd (current), merge-queue (1 since), vibe-talk (owner/au030 exclusion).

Debt: installed Python unknown; vibe-talk unstamped, owner-held.

# Notes

[spacecraft-preview] f51290382e carried more than slice 1, so the checker,
the DAG job, the AGENTS.md lines and most of the stamps are all on main.
scripts/check_tool_versions.py judges each commit in the range (bump, editions
agreeing, a new changelog heading, counted No-Version-Bump trailers), the root
AGENTS.md opens with the rule, and the check has plainly held since, with
agentctl at 0.38.0 and vibe-talk at 0.11.5. Vibe-talk's catch-up also landed
separately as 61fe36b18d, so half the debt line here is stale.

What remains:

- vibe-talk --version prints only the semver. The commit and build date are in
  the binary and Settings shows them (src/build_info.rs), but version_line() in
  src/main.rs doesn't mention them.
- An installed Python tool still reports "unknown": py/*/cli.py reads an
  environment variable or asks git, and gives up outside a checkout.
- The chat subscription plugins carry a version and no commit, and a plain
  Cargo build of farmd names none either.
- rs/build-stamp isn't in the checker's TOOLS and no tool's source_prefixes
  include it, so changing the library every Rust binary links bumps nothing.
