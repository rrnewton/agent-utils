---
title: 'vibe-talk-nested-chunk-navigator: nested chunks with thin group outlines; small arrows step inner chunks, big arrows jump to the first chunk of the next or previous group'
status: closed
priority: 1
issue_type: feature
assignee: mu-chunknav
labels:
- vibe-talk
- ui
created_at: 2026-11-30T17:43:00-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-02T17:00:00-05:00
---

# Description

The owner (2026-11-30 5:25 PM ET), verbatim excerpt: "The larger arrows are very unclear ... we should use a visual style that shows nested chunks with thin outer lines drawn around the inner chunks that we navigate. Pressing the small left right arrows should always navigate the inner chunks. Pressing the big arrows should always jump to the first little chunk of the next big chunk group."

The rule replaced is `#627 scrubber-thumb-arrows` as revised by `#2266 vibe-talk-doc-reader-navigator-campaign`: the fat arrows step to section starts (`stepSection` in `vibe-talk/web/src/view/voice/read-aloud.ts`, over `readSectionStarts` in `vibe-talk/web/src/core/speech/read-steering.ts` for message reads and the payload section tree for document reads), the thin arrows step one small chunk, and fat Previous goes to the current section's start first, then to the previous section's start (two presses to leave a section). The strip is a flat timeline with no nesting, and the document navigator shows a sections row over a current-section chunks row.

# Design

- Nested visual: every small chunk is boxed, and a thin outer outline wraps each big group of inner chunks, in the read timeline for message reads and in the document navigator's chunk row. Spacing stays on the page's 4/8 scale; no new page constant (if one appears, it gets a `TUNING_BANDS` entry in `vibe-talk/tests/js/page/fixture.mjs` in the same commit).
- Small left and right arrows always step one inner chunk, crossing group borders; the counter keeps "k of K" over the small chunks.
- Big right always jumps to the first small chunk of the next group; big left always jumps to the first small chunk of the previous group (never the current group's start). At the first group big left is disabled, at the last group big right is disabled, and a disabled press asks for nothing.
- Groups are the groups the read already has: for a document, its sections; for a message read, the section starts the fat arrows already use. A one-group read shows one outline and both big arrows disabled.

# Acceptance Criteria

- Walks for the small and big arrows in both directions at group edges, the first and last group, and a one-group message; the counter reads "k of K" over small chunks throughout; negatives on main's page (the old current-start landing and the missing outlines).
- The UI matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open), BUILD.txt with the tree and the bundle fingerprint, and a fresh advisory design review on the stills.
- All `tests/js` pass (`node --test 'tests/js/**/*.test.mjs'`, with the pipe status and fail counts checked); tests wait on events or conditions only. Local fixtures only, never the live page.

# Notes

Owner-UI fast-track. Stacked first on the shared read-aloud owner; the autoplay back-arrow lane rebases onto this change and runs these walks. Find what the big arrows do today and name it in the commit: `#627` as revised by `#2266`, above.

The document-surface dark/Discuss/keyboard screenshot gap is a pre-existing failure of the documents-read browser screenshots on main, filed as `#2656 vibe-talk-documents-read-browser-screenshots-channel-cell`; it does not block this change.

## Resolution

2026-12-02: closed. Landed on main as 108b8cf8f (nested read chunks in outlined groups; small arrows step inner chunks, big arrows jump to the first chunk of the next or previous group), 0bfdb813c (browser walks for nested groups) and 5e82ec1c2 (group gaps on the 4px scale). The change is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified).
