---
title: 'vibe-talk-short-pairing-code: a short single-use pairing code beside the link, in one sign-in box'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
- auth
- ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner request, 2026-10-31 18:01 ET, recovered by the December dropped-directives audit: generate both a pairing code and a pairing link, with one box for either the token or the temporary code. The private backlog specified the code fully before the ask got lost behind a refactor gate that has long since lifted: eight characters, an unambiguous alphabet, single use, five minutes, and sign-in merged into one box.

None of that exists on main at `d54e275c88`. `vibe-talk/src/pairing.rs:71` still mints `CODE_BYTES = 32`, which is 43 base64url characters, the page hard-codes that shape, and the sign-in form still shows a "Pairing link or code" box above a separate "Write token" box. Pasting a whole link into the installed app does work, since that predated the ask, but an agent still can't send a short code over its own channel. Neighbours aren't it: #369 is the old one-time link, and #1780 documents the link without adding a code.

# Design

Mint the short code beside the existing link, never instead of it. The server stores only a hash of the code with its expiry and a single-use marker, compares in constant time, and rate-limits guesses per instance and per source, because eight characters is a small space and the short life only helps if guessing is capped. Redeeming a code, a link, or a write token all end in the same paired session, and the sign-in form shows one box that accepts any of them and says which kind it took. The CLI and Settings print both the code and the link, with the expiry stated in plain words.

This is authentication, so it gates normally before landing rather than riding the focused owner-UI path.

# Acceptance Criteria

- A minted code is eight characters from an unambiguous alphabet (no `0`/`O`, `1`/`l`/`I`), works once, and stops working after five minutes; a second redemption and an expired redemption both refuse by name.
- Guessing is rate-limited, and a test proves a burst of wrong codes gets cut off without locking out a valid link.
- Sign-in has one box; a code, a whole pairing link, and a write token each pair the device, walked in a browser on phone and desk sizes.
- Existing links and tokens keep working, and the setup docs describe the code.
