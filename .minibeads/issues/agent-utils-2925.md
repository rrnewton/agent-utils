---
title: 'agentctl-composer-detect-recap-block: fix composer detection for idle Claude panes, with and without a recap block'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Reported 2026-12-07, raised to P1 the same evening because it blocks delivery to Claude lanes. In the neighbourhood of #2924 agentctl-live-effort-switch-verified. Area: agentctl daemons and tabs, with #2924 agentctl-live-effort-switch-verified.

agentctl drain refuses a queued prompt with "pane ... does not show a recognisable claude composer after 15s" while the Claude Code pane shows a normal idle composer: `❯` between the two rules, with a bypass-permissions footer that also shows an agents item. The only unusual content above it was Claude Code's idle `※ recap: ...` block, and Escape did not help. The first suspect was that the composer detector does not tolerate the recap block.

Update the same evening: it bites without the recap block too. One lane on one host shows a plain idle Claude composer (`❯`, bypass footer), yet every send since that evening pended with the same refusal, four task messages in all, delivered by hand. Its partner chat bridge was stuck the same way: a no-reply "thanks, closed" message pending since that evening.

Extra asks:

- (a) fix the composer probe; the likely cause is a recent Claude Code UI change, not the recap block;
- (b) a documented way for a chat bridge to close a no-reply request without posting;
- (c) watch-agents labels alerts by the sender's role; today it calls a partner message "the owner's chat messages".

Fix the detector with a fixture of a pane carrying the recap block, and update the harness support matrix if detection rules change.

# Acceptance Criteria

- A test covers the named behaviour: an idle Claude composer is recognised with the `※ recap:` block above it, using a fixture of a pane carrying the recap block.
- A test covers the named behaviour without the recap block: a plain idle Claude composer is recognised, and queued prompts are no longer refused with the 15-second composer error.
- A chat bridge has a documented way to close a no-reply request without posting, and a test covers the named behaviour.
- watch-agents labels alerts by the sender's role, and a test covers the named behaviour.
- The harness support matrix is updated if detection rules change.
