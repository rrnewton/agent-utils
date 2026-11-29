---
title: 'read-start-keys-on-port-only: the read start watch of #2527 hears scroll keys on the list only, so a scroll key with focus on the body scrolls the list unheard'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T05:53:00-05:00
updated_at: 2026-11-29T05:53:00-05:00
---

# Description

`#2527` (read-start-follow-after-reader-scroll) cancels a read's start-follow when the reader scrolls between Read and the read's start. Its watch (`watchStartScroll` in `vibe-talk/web/src/view/voice/read-aloud.ts`, with `createStartScrollWatch` in `view/voice/followscroll.ts`) takes the reader's hand from a wheel, a touch drag, a press on the scrollbar, and the scroll keys. The key listener sits on `#scroll-area` itself.

- At a desk, focus is often on the page's body: a click on blank page or a header leaves it there. PageDown, PageUp, Space and the arrows then still scroll the list, but no keydown reaches `#scroll-area`.
- So the watch never sees the reader's hand. The scroll counts as the page's, and the read's start-follow takes the list back from the reader.
- The scroll keeper had the same gap. `#2545` (scrollkeep-own-write-window) closes it there with one document-level key path, `isReaderScrollKey` in `view/channel/scrollkeep.ts`. A scroll key counts when it is not typed into a field, and focus is on the list, inside it, or on the body.

# Design

- After `#2545` lands, the read start watch hears keys on the document (capture phase) through `isReaderScrollKey`, so both watches share one key path.
- It takes its document listener off when the watch moves to another area.
- A walk step at a desk: press Read, put focus on the body, press PageDown before the read starts. The read must not follow; the reader's place stands.

# Acceptance Criteria

- At a desk, with focus on the body, a scroll key between Read and the read's start cancels the start-follow. A walk step checks it, and it fails before the change.
- Space on a focused button outside the list does not count as the reader's scroll.
- One key path: the read start watch uses `isReaderScrollKey`.

# Notes

Filed by cl-flaketriage at coordb's request, 2026-11-29; the number is coordb's. Found in the liaison's review (1251) of `#2545`.

Related: `#2527`, `#2545`.
