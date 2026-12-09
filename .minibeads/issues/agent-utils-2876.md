---
title: 'agentctl-codex-start-brief-not-submitted: a Codex start brief is filed possibly submitted while visible as a user turn, or stranded in the composer after repeated Enter presses'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-06T12:00:00-08:00
updated_at: 2026-12-08T16:49:00-08:00
---

# Description

Two Codex lanes started with briefs of about 6.0 and 4.5 KB never took their first
prompt (Codex v0.173.0). Two Claude lanes started in the same minutes with the same
form took their briefs and went straight to work. Redacted copies of the start
outputs and pane reads are the evidence; no other team's sessions or paths were read.

Case A (submitted but idle): `agentctl start` returned rc 76, outcome
`possibly_submitted`, "prompt left the composer without visible submission evidence
after 1 Enter key press(es); outcome is unknown". The pane showed the banner, then
the whole brief as a submitted user message, then blank lines and no model output;
status stayed `idle` across three reads over about 3 minutes. The brief was filed in
`failed/` although it is visible in the thread as a user turn, so the coordinator
cannot tell from the outcome whether the lane has its brief (it does) or whether a
resend would duplicate it (it would).

Case B (stranded): `agentctl start` returned rc 75, outcome `pending`,
"stranded_prompt: prompt is still staged in the codex composer after 17 Enter key
press(es) over 60.7s; it was NOT submitted and is left visible so it is never typed
twice". A later `agentctl drain` returned rc 75 again ("stranded (pass 2)"). The
pane showed the brief text sitting in the composer under a status footer
(`<model> <effort> · ~/<workspace>`) and a `⚠ 1 warning · f2 to view` hint row;
status `idle`, pending 1. Enter presses accumulate across mechanisms (the verified
submission's repeated key, the second-Enter pass, stranded flushes per drain pass,
the watcher backstop) with no shared budget and no terminal filing: a pure stranded
prompt — still staged, not lost — is flushed on every pass without bound, unlike a
lost paste, which files after a bounded number of passes.

Case C (foreign draft in the composer; a second case of the same defect class, not
start-specific): a coordinator pane sits idle at a finished turn with an unsubmitted
message typed by the owner in its composer (the text is owner data and is not copied
here; the screen was described, not captured). Its status lists 9 failed entries
over about five days, every one "agent-prompt outcome is unknown; prompt may have
been submitted: prompt left the composer without visible submission evidence after
1 Enter key press(es); outcome is unknown" — Case A's exact error string, repeated
for every later delivery. A non-empty composer holding someone else's text makes
every delivery file possibly submitted forever: no terminal state per sender, no
notice that the composer is the blocker, and each attempt presses Enter into a
composer holding text agentctl did not type. The verified-submission baseline does
refuse a composer holding a solid draft it cannot claim ("composer already holds
unsubmitted text; refusing to append to it", `rs/agentctl/src/submission.rs`), so
the evidence path reached typing and an Enter with the foreign draft present —
the draft read as empty/faint to the baseline checks (a faint-rendered solid reads
as no draft), or the delivery took a path whose evidence check then found the
prompt gone from the composer with nothing corroborating submission. Which, per
harness, is to be named from fixtures; the contract fix below does not wait on it:
foreign composer content is detected before typing by every signal (solid text,
draft recognition, unattributed paste placeholders), never appended to, and never
Entered.

#1553 codex-footer-composer (closed) did not regress. Its fix `edb2c5457` (read
Codex 0.169's two-row footer as footer, not a composer draft) is intact on main: the
status-row shape rule and the two-row boundary are present in
`rs/agentctl/src/harness/codex.rs`, the only later changes to that file are
`8a0d30a5b` (a multi-paragraph draft's paragraphs stay composer text) and
`447ae1193` (transcript proof), and neither case shows the symptom of #1553 codex-footer-composer (a send
refused because the footer was quoted as unsubmitted text). Case B's footer matches
the status-row shape and the composer correctly holds the real brief. What failed is
downstream of #1553 codex-footer-composer: its explicitly deferred second symptom (a submit key that does
not submit, assigned to the backstop of #1560 harness-agnostic-stuck-paste-backstop) now has a terminal-state gap — presses
happen, nothing submits, nothing files — and Case A's first-prompt printed evidence
missed a user turn that is on screen, with the transcript proof not rescuing it
before filing. Why Enter does not submit in Case B's warning-footer state, and why
the rollout proof did not fire in Case A (first-prompt session capture order and the
rollout match's exact full-text equality are the candidates), are to be named from
fixtures in this change, not assumed.

This lands on the definite-state contract of #2874
agentctl-send-pending-no-recipient and follows it: a Codex start brief
ends `delivered` with its evidence class, or `failed` with a reason and a resend
decision — never an ambiguous `possibly_submitted` for a brief visible in the
thread, and never an unbounded stranded pending. Case C is the same contract at
the composer boundary: a foreign draft is a permanent blocked class with a
terminal, sender-told ending, not a repeatable ambiguous filing.

# Design

- A start brief is a send, judged by the states of #2874
  agentctl-send-pending-no-recipient. `agentctl start` reports the
  brief's definite state in its status output (delivered + evidence class, failed +
  reason + resend decision, pending/held + blocked class) instead of only
  propagating the send error, so a coordinator decides from the start result alone:
  rc 0 only when the brief is delivered; rc 75/76 keep their classes but name the
  brief state, the recipient, and the resend decision.
- Submitted-but-idle is delivered, with turn-start reported separately. A user turn
  proven on screen (the brief's fingerprint in an input region above an
  empty/placeholder composer) or in the rollout counts as printed evidence for a
  first prompt, banner screens included. On an ambiguous first submission, the
  held-session capture runs before the transcript proof is judged (today capture
  runs after the brief send), and the rollout match accepts the read-back
  fingerprint (head/middle/tail, whitespace-collapsed) in a user-role entry at or
  after the claim, instead of requiring exact full-text equality. A brief delivered
  with no working transition by the working-timeout events ends the start as
  delivered with a `turn_not_started` notice (resend: do not resend — the brief is
  in the thread; the named actions are a follow-up nudge as a new message or a lane
  restart), never as possibly submitted.
- Stranded Enter-ineffective filings are bounded and terminal. Enter presses are
  counted on the item across every mechanism (submission key repeats, second
  Enter, stranded flushes, watcher backstop) under one budget; stranded passes are
  bounded like lost-paste passes. At the bound, with the composer still holding
  the exact staged text, the item files `failed: stranded_composer`
  (`reached_target: no` — staged text is not a submitted turn) with the screen
  class recorded (warning/dialog/queue-hint/composer class from the fixture
  taxonomy). The resend decision is `resend_same_id`: withdraw the staged text
  with a verified composer clear, then re-queue; when withdrawal cannot be proven,
  the decision names the operator action (submit or clear in the pane) instead of
  inviting a blind resend that would merge with the staged copy.
- Foreign draft (Case C): before typing, any composer content not attributable to
  agentctl's typed-prompt records or to this prompt — solid text, a recognised
  draft, or paste placeholders beyond those recorded before the paste, faint
  renderings included — refuses the delivery untyped as `foreign_draft`. Nothing
  is appended to a foreign draft and no Enter is pressed into it, on any harness
  path (verified submission, native prompt, Muse editor). If foreign text appears
  after our paste is staged (the human-race window), our staged text is withdrawn
  with proof the foreign text is preserved, or the item files unproven with
  `resend_same_id`; Enter is never pressed on merged text. As a permanent class of #2874 agentctl-send-pending-no-recipient, `foreign_draft` files `failed` after the bounded settled passes
  (`reached_target: no`, resend decision `resend_same_id` once the composer
  clears), and the sender and coordinator are told the composer holds text
  agentctl did not type, with the operator hint (submit or clear it in the pane) —
  including when the blocked agent is the coordinator itself, whose senders are
  told directly. Later sends while the draft persists end in the same definite
  failure, never in repeated possibly-submitted filings.
- Fixtures first: reproduce all three shapes in scratch lanes and capture the
  frames (banner + first user turn + idle; composer + warning footer with Enter
  ineffective; idle pane whose composer holds a foreign draft, solid and
  faint/placeholder renderings), redacted to what the tests need. Name the
  Enter-ineffective cause and the Case C baseline bypass from that evidence (a
  blocking state the classifier misses, a paste-placeholder interaction, a
  submit-key choice, a faint-solid draft read) and fix the classifier/submit path
  for the named causes; an unrecognised blocking screen files `dialog_blocked`
  under the permanent classes of #2874
  agentctl-send-pending-no-recipient rather than pressing Enter at it.
- Both editions share the Codex reader, submission, and filing changes; the
  harness support matrix is updated in the same change if any Codex cell changes.
  Agentctl core is touched, so the change gates with a full validate before
  landing, after #2874 agentctl-send-pending-no-recipient and #2875
  agentctl-misroute-quarantine-busy-target.

# Acceptance Criteria

- Case A fixture: a first brief visible as a user turn with no model output ends
  the start delivered (evidence: printed or transcript) with a `turn_not_started`
  notice and `resend: do_not_resend`; nothing is filed possibly submitted, and a
  follow-up send to the lane is delivered normally.
- Case A transcript path: an ambiguous first submission whose rollout records the
  brief as a user turn (context-wrapped text included, matched by fingerprint) is
  delivered (transcript), with the session captured before the proof is judged.
- Case B fixture: a brief staged in the composer with Enter ineffective files
  `failed: stranded_composer` at the shared press/pass bound (counted in events,
  no wall-clock budget), naming the screen class; total Enter presses across
  mechanisms never exceed the budget. Same-id resend withdraws the staged copy
  with a verified clear and delivers, or reports the operator action when
  withdrawal is unproven; the brief is never typed twice.
- `agentctl start` output names the brief's definite state and resend decision in
  both start cases; a coordinator needs no queue-directory read to act.
- Case C fixture: a delivery to an idle pane whose composer holds a foreign draft
  (solid and faint/placeholder forms) types nothing, presses no Enter, leaves the
  draft byte-identical on screen, and files `failed: foreign_draft` at the bound
  with sender and coordinator told; a second send while the draft persists ends
  the same way with no possibly-submitted filing; after the draft is cleared, the
  same-id resend delivers. Foreign text appearing after our paste is staged
  withdraws only our text (foreign text proven preserved) or files unproven —
  Enter is never pressed on merged text.
- Regressions of #1553 codex-footer-composer stay green: idle panes with two-row footers (with and without
  thread title, warning hint included) accept sends, a real unsubmitted draft
  still refuses before typing, and the multi-paragraph draft case still reads as
  composer text.
- The named causes for both cases are recorded in this issue's resolution with
  their fixture evidence; cross/differential tests for the Codex submission path
  pass in both editions.

# Notes

Filed from redacted evidence copies supplied by the reporting team (start outputs,
pane reads over about 3 minutes, a summary report; and, for Case C, delivery-field
status lines plus a screen description whose owner-typed composer text was
deliberately not copied); that team's sessions, registry, and paths were not read,
nothing on the Case C host was touched, and no agent, host, or person is named
here. The Case B pane read itself was not among the copies (the summary describes
the composer and footer); the fixture capture in Design replaces it. Depends on #2874
agentctl-send-pending-no-recipient (states, notices, resend decisions) and #2875 agentctl-misroute-quarantine-busy-target
(verdict evidence); related: #1553 codex-footer-composer (closed, not regressed),
#1560 harness-agnostic-stuck-paste-backstop (open; the press budget spans its
mechanism), #896 chat-receipt-needs-evidence (Case A's error class).
