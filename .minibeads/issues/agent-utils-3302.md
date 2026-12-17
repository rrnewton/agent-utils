---
title: 'vibe-talk-iphone-keyboard-glitches: controls under the iOS keyboard furniture, and send-button placement'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- ui
- owner-ui
created_at: 2026-12-17T20:11:12+00:00
updated_at: 2026-12-17T20:11:12+00:00
---

# Description

Owner report, 2026-12-16 12:38 PM ET: "there are a number of other iPhone glitches… covered by controls that iPhone pops up above its keyboard. You could research that general topic. Also our send button placement is still kind of bad on an iPhone."

It landed beside the full-width message work and got lost there. #3221 covers width only, #3224 is its gate fallout, and no December issue or commit on main at `d54e275c88` takes the iOS keyboard-controls research or the send-button placement. Older iOS issues exist and are all closed (#1504, #610, #2274), so this regression report had nowhere to land. The owner did say he'd take screenshots next time, which may be why nobody filed it, but the research he asked for doesn't need his screenshots to start.

# Design

Research the general topic first, as asked: what iOS Safari and the installed PWA each put above the keyboard (the accessory bar, autofill and suggestion strips, the dictation and emoji furniture), what `visualViewport` reports in each case, and which of our controls end up underneath. Our keyboard handling was built against the viewport shrinking, and furniture that overlays without shrinking it is precisely the case that leaves a composer visible to the code and covered to the person.

Then fix placement from evidence. The composer and its send button should sit clear of whatever iOS draws, in both Safari and the installed app, and send should be reachable with a thumb rather than merely present. Screenshots from the owner would sharpen this, so ask for them once the research names what to look at.

Browser walks can't reproduce iOS furniture, and the issue shouldn't pretend they can. Walks should assert the geometry our code controls, with the furniture cases covered by simulated viewport insets and by stills.

# Acceptance Criteria

- A short research note names what iOS draws above the keyboard in Safari and in the installed app, and what the viewport APIs report for each.
- The composer and send button stay clear of that furniture, and send placement is deliberate at iPhone width rather than inherited from the desk layout.
- Walks cover the simulated inset cases; the owner confirms on his phone before this closes.
