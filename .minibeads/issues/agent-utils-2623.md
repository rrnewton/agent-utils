---
title: 'vibe-talk-autoplay-back-to-previous-message: after Autoplay advances, Back returns to the last chunk of the message just read'
status: open
priority: 1
issue_type: feature
assignee: mu-readback
labels:
- vibe-talk
- ui
created_at: 2026-11-30T19:27:25-05:00
updated_at: 2026-11-30T19:27:25-05:00
---

# Description

The owner (2026-11-30): "When I want to respond towards the end of a message ... the reader finishes on that message before I manage to. It then proceeds to read the next message. Auto archiving the last one ... if folding of read messages is turned on, it's folded as well and the reader jumps forward an arbitrary number of messages ... It effectively disappears and becomes unreachable for me. What I would like is for the left right navigation arrows to remember where I came from and if I press back arrow when the autoplay mode has jumped to the next message, it should go right back to the last chunk of the previous message as though they were a single giant connected message."

Today's behaviour, named so it is replaced and not drifted from: Autoplay (`#886 voice-page-autoplay`, commit e7709ea8b) advances only forward — `createAutoplay.nextAfter` in `vibe-talk/web/src/view/voice/autoplay.ts`, asked in `vibe-talk/web/src/view/voice/read-aloud.ts` before the finished message is archived via `dismissMessages`, finds the next unread row below and keeps no history of where the read came from. The reader's Back (`stepReading(-1)` in `read-aloud.ts`, the small left arrow `read-prev` and the matching key, `#376 read-aloud-blocks`; big arrows `stepSection`, `#627 scrubber-thumb-arrows`) steps only inside the current read's own segments via `jumpReading`, clamped to that read: Back on chunk 1 restarts chunk 1 of the new message and can never reach the previous one. The natural-end finish (`#1035 read-next-finish`, commits e93484631 and 4517c28a1) shares the same forward-only end path. The finished message is then archived (Done) and, under Fold read (`#221 read-modes`, `#432 read-mode-unify`), hidden as a folded read-run member (`placeInReadRun` in `vibe-talk/web/src/view/channel/readrunlines.ts`), so it is unreachable exactly as the owner describes.

# Design

- Keep a short autoplay trail: each time Autoplay (or the natural-end finish with Autoplay on) advances from a finished message to the next, record the finished message's identity and its last chunk (its final segment index), newest last, capped by a small page constant so a long sitting holds a short walk back, not the whole history.
- Back at the start of a read — the small left arrow (`read-prev` click in `readcontrols.ts`) and its key (`stepReading(-1)` in `read-aloud.ts`) while the reader is on chunk 1 — pops the trail instead of restarting chunk 1: the previous message is made reachable again and read from its last chunk, as though the two messages were one connected stream. Repeated Back walks further back along the trail; Back with an empty trail keeps today's behaviour (restart chunk 1). Forward inside a message is unchanged; the big (section) arrows are unchanged.
- Reachability holds even when the previous message was archived and folded: the landing unfolds it in place (the read-run open path), scrolls it into view and puts the reader on that chunk. It stays archived (Done) but visible while focused; un-archiving is not part of this change. The landing goes through the one shared focus/stay entry point owned by `#2617` (`landOnTarget(id, origin)` in mu-jumpstay's module, once named) so there is a single code path that places a row and holds it in place — this lane writes no second hold of its own.
- Back is the reader's act: the return never marks anything read, never archives anything, and never auto-advances; nothing resumes playing or jumps again until the reader presses play (rule 370; ui-rules R12). A reader-started read, Stop and Hang up keep their `#886` behaviour; a halted read never enters the trail.
- Stacking: this change touches the same arrows as `#2624` (nested chunk navigator) in `read-aloud.ts` and lands after it (rebase onto its landed change, run its walks), and after `#2617` names the shared entry point. Planned files: `vibe-talk/web/src/view/voice/autoplay.ts` (the trail), `vibe-talk/web/src/view/voice/read-aloud.ts` (Back at chunk 1 pops the trail; end paths push), `vibe-talk/web/src/app/main.js` (wiring: unfold + shared landing + read the last chunk), `vibe-talk/tests/js/page/read-aloud.mjs` and `vibe-talk/tests/js/page/fixture.mjs` (the trail cap's `TUNING_BANDS` entry in the same commit, if a new constant is introduced).

# Acceptance Criteria

- Walk with Autoplay ON and Fold read ON, local fixtures only: a message ends, is archived and folded, Autoplay starts the next; Back from chunk 1 of the new message lands on the LAST chunk of the previous message; the folded row is visible in place, the reader's row moves at most 0.5 px after landing (R11/R12, rule 370), and the Back itself reads nothing and archives nothing (0 read-state writes attributable to the Back).
- A two-step trail leg: two advances, then two Backs return through both previous messages' last chunks in reverse order; Back past the trail's start restarts chunk 1 as today. Negatives on main's page: Back stays inside the new message, or the folded previous message is unreachable.
- UI matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open) for the returned-to state; BUILD.txt with the tree and the bundle fingerprint; a fresh advisory design-review subagent on the stills (ui-rules R1–R17), with findings fixed or answered.
- All `tests/js` pass (`node --test 'tests/js/**/*.test.mjs'`, fail counts checked); tests wait on events or conditions only (rule 346); the `#2624` navigator's walks still pass on the stacked tree.

# Notes

Owner request 2026-11-30 via liaison 1355, lane 1; number pre-assigned by coordb. Coordinated lanes on the same reader code: mu-chunknav `#2624` (lands first; this change stacks on it), mu-jumpstay `#2617`/`#2620` (owns the shared focus/stay entry point this change must call), mu-replydot `#2618`, cl-loading (gap count), mu-pinarchive `#2613`, mu-autoretry `#2614`. DRY rule (liaison 1367): one shared code path makes a message focused/targeted and holds it in place; nothing arms the hold outside that module.
