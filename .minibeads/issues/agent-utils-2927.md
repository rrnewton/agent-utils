---
title: 'goto-message: a keystroke opens a modal to jump to a message by its number'
status: closed
priority: 1
issue_type: feature
created_at: 2026-12-08T05:07:39.704742613+00:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Owner (verbatim): "sometimes agents do make message references but format them wrong e.g. '(:1863):'. I just want a keystroke (maybe Ctl-Cmd-m) that pops up a little modal and lets me paste in a message number to jump to that message."

Short references render as links only when written in the exact rendered forms (`:email:1863`, `:thread:60`, `:msg:12`). A malformed one such as `(:1863):` stays plain text: not clickable, and the page offers no way to act on the number by hand. There is no "go to message" affordance at all: no key, no button, no field anywhere accepts a message number.

## What is wanted

One keystroke — Ctrl+Cmd+M on a Mac, Ctrl+Alt+M off a Mac — opens a small modal with one field. The reader pastes or types what they have, presses Enter, and the page jumps to that message: the same in-place landing a short-reference link gives (expanded, highlighted, thread context), with Back returning to where the reader was. A dedicated button in the bar does the same for pointer users and carries the hover hint naming the key (`#2107 vibe-talk-shortcut-hover-hints` rules).

The field is forgiving about form (owner: "lets me paste in a message number"; the motivating case is a reference an agent formatted wrong):

- a bare number: `1863`, with optional thousands separators (`1,863`)
- the mangled forms agents produce: `(:1863):`, `:1863`, `#1863`
- the well-formed short references: `:email:1863`, `:thread:60`, `:msg:12`
- the drawn forms as they appear in copied text: `🧵60`, a thread slug (`🧵…/slug`), `✉️1863`
- a whole message link pasted in: a Slack message link, a Discord message link, or a vibe-talk deep link (`?m=…`)

`:issue:123` is recognised and answered with words, not a jump: an issue number is not a message number, and the modal says so. Input that resolves to nothing stays in the open modal with a plain saying; the page does not move.

Numbers resolve against the channel on screen, strictly in that channel: a number that exists only on another bridge is not silently borrowed (the renderer's unique-across-channels fallback is for prose already written, not for a number typed here). A pasted link names its own channel and jumps there when this server reads that channel; otherwise the modal says the channel is not read here.

## Shortcut conflicts

Ctrl+Cmd+M: unassigned in Chrome, Safari, and Firefox on macOS (Cmd+M alone minimises; the added Ctrl makes a different chord the page receives). Ctrl+Alt+M: unassigned in Chrome and Firefox on Windows and Linux; on Windows keyboard layouts where Ctrl+Alt types as AltGr, the chord is taken at the window before the character types, so the modal opens instead of a `µ` landing in a draft — the same trade the page already makes for its from-anywhere chords. No existing page binding uses M with modifiers. If a browser is later found to keep either chord, the button and the list of keys carry the same action, and the chord can move without redesign.

# Design

Three pieces, reusing what exists:

1. A pure client parser (new `foundation/gotoref.ts`): pasted text → a typed reading — `{kind: "message"|"thread"|"issue", n}`, a thread slug, a direct message reference (from a recognised link's parts), or nothing recognised. It normalises whitespace and one layer of wrapping punctuation, so `(:1863):` reads as message 1863. Link recognition of Slack/Discord/vibe-talk shapes stays server-side (`message_links::recognize`); the parser only hands a whole URL through.
2. A server resolve route, because the short-reference tables live server-side only: `GET /api/v1/channels/{id}/short-refs/resolve?kind=message|thread&n=1863`, `?slug=…`, or `?url=…`. It answers the resolved reference (`service`, `channel`, `message`, `thread`) from a strict per-channel lookup (new `ShortRefs::thread_in` / `message_in`, never the cross-channel fallback), or 404 with plain words the modal shows verbatim. ReadScope-gated like every read, with an unauthorised-read test; contract regenerated and committed.
3. The modal and its jump: the response builds the same `MessageLinkRef` a tapped short reference builds, and the jump goes through the existing machinery (`jumpToShortRef` / `jumpToMessageLink`): in-place expansion, highlight, thread drilling, and Back levels that return to the reader's place. The modal is a dialog with one labelled field, Enter to jump, Esc to close (focus returns to where it was), `role="alert"` for the unresolved saying. The key joins the keymap (from-anywhere, like search's modified chord), the list of keys, `aria-keyshortcuts`, and the hover hint on the new bar button.

# Acceptance Criteria

- Ctrl+Cmd+M (Mac) / Ctrl+Alt+M (elsewhere) opens the modal from anywhere — a message box, Settings, a menu — with the field focused; Esc closes it and returns focus; the chord is in the list of keys, and the bar button's hover hint names it.
- Each accepted form above jumps to the right message: red tests first prove main has no such jump, then green. `(:1863):` lands on the same message `:email:1863` names in that channel.
- The landing matches a tapped short reference: message expanded and highlighted, its thread context shown, one Back returns to the pre-jump place.
- Unresolved input (unknown number, `:issue:N`, unrecognised text, a link to an unread channel) leaves the modal open with plain words and moves nothing.
- A number that exists only in another channel does not resolve here (strict per-channel; tested).
- The resolve route is ReadScope-gated: an unauthenticated read is refused (tested server-side).
- Phone and desktop stills show the modal open, light and dark, alongside the landing.

# Notes

Related: `#1565 vibe-talk-short-ref-links` (short references as links), `#1796 vibe-talk-bare-short-refs-render`, `#1915 vibe-talk-short-refs-per-channel` (per-channel tables this resolves against), `#1585 linked-message-always-expanded` (the landing state), `#2107 vibe-talk-shortcut-hover-hints` (hint rules for the new button). This issue is the manual counterpart to those: the references agents write stay as they are; the reader gains a way to act on a number whatever shape it arrived in.

Resolution (2026-12-09 close pass): `b7b419d455`, `b900b80353` — Ctrl+Cmd+M / Ctrl+Alt+M opens a modal resolving bare, mangled and link references strictly per channel, with the server resolve route, contract and browser walk. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
