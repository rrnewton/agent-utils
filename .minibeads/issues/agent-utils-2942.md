---
title: 'tick-hub-partial-line-model: partial records use the capture line model so a separator in gate stdout cannot forge a clean line'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-08T18:36:08+00:00
updated_at: 2026-12-08T18:36:08+00:00
---

# Description

A timed-out capture gate publishes complete records as partial actions, but the partial path and the normal capture path do not agree on what a line is. Normal capture splits stdout on every Unicode line boundary recognized by Python `splitlines` or the Rust line splitter, including carriage returns and U+2028. The partial path cuts at the last newline but then splits only on newlines, so another separator can survive inside a partial key or value and be copied into the tick output. A downstream reader that splits the report by lines can then see the text after that separator as a new line. In particular, a planted U+2028 followed by a clean-looking fragment must never become a `CLEAN:` line.

Completeness and line splitting are separate rules, in both editions. First keep only the complete prefix, cut at the last `\n`; anything after it is a truncated tail and is refused, even when it contains another separator or ends in a bare carriage return. Then split that prefix with the same line model as normal capture: Python `splitlines`, the Rust `split_lines`. As a second defence, collapse every whitespace run in a partial key and value to one ordinary space, as the no-signal detail already does, so no whitespace separator from gate stdout reaches a partial field or title.

The runner drains must agree as well. A bare carriage return inside the complete prefix is a line boundary, so `a=1\rb=2\n` is two records, while a trailing bare carriage return with no `\n` completes nothing. Capture must therefore not translate carriage returns into newlines before the complete-prefix cut; a drain that completes and a drain whose pipe is held by an escaped descendant must give the same records for the same bytes.

# Acceptance Criteria

In both editions, a complete record containing U+2028 and a planted clean-looking fragment emits only the records the capture line model yields, as partial actions, and no line of the output re-split by that model starts with `CLEAN:`. Whitespace runs in partial keys and values are collapsed. `a=1\rb=2\n` yields two partial records and a trailing bare carriage return or truncated tail yields no extra record. Real timeout drains, including a pipe held by an escaped descendant where the edition has that path, keep the same complete prefix. No `CLEAN:` or cadence credit follows an incomplete gate, and normal capture tests still pass.

Verified on main: code landed in 08fbf8fc9; Rust tick-hub 109 tests, Python engine 53 and probes 10 pass.
