---
title: 'vibe-talk-channel-add-state: a refused channel add reads like a success, and a conflict says "Already added" while the list lacks it'
status: closed
priority: 1
issue_type: bug
labels:
- vibe-talk
- vibe-talk-page
- owner-ui
created_at: 2026-12-04T16:55:00-05:00
updated_at: 2026-12-05T02:25:00-05:00
closed_at: 2026-12-05T02:25:00-05:00
---

# Description

The owner, 2026-12-04 4:41 PM ET: "I added a new channel ... when I went back to my channel list it was not there ... tried to add it again, it said it was already added and a minute later it did appear ... there should be a clear source of Truth on this and it should update promptly when we add. It seems like there may be a bug in the client State handling."

The server's access log for that add shows three `POST /api/v1/channels` in 53 seconds: two answered 502 `channel_unreadable` (the probe of the new Slack channel was rate-limited), then one answered 200, after which the owner opened the channel from the bar's picker eight seconds later.

What the page showed at each step (main 93471c01c):

- A refused add (`view/settings/directory.ts` `addEntry`, the catch) puts the row back to a plain "Add" and writes the error's status-line text, `HTTP 502 channel_unreadable: <detail>` (`core/api/client.ts`). The detail for a rate-limited probe is the startup check's remedy for an operator ("Wait and try again. The client already waited the time the provider asked for, and at startup the probe goes on waiting for up to VIBE_TALK_STARTUP_PROBE_WAIT_SECONDS ..."). Nothing says the channel was not added, and nothing offers to try again. The add form (`view/settings/channels.ts` `addChannel`) shows the same text.
- A successful add takes the answer's channel list at once (`adoptChannelList` refills both pickers), but the row then reads "Already added", the label for a channel that was on the list long before. Right after the reader's own add it reads as "that was already done".
- Any 409 (`channel_already_present`, `channel_is_configured`, `provider_namespace_shared`, a provider binding conflict) marks the row tracked and says `"X" is already in the channel list.` without reading the list again, so the row says "Already added" while the picker lacks the channel. A page test pins that behaviour.
- On the server, `add_channel` answers every unreadable probe diagnosis, a rate limit included, with 502 `channel_unreadable` and the startup check's remedy.

# Design

- One source of truth: the server. A successful add applies the answer's list at once (unchanged). A failed add never marks anything as added on the page.
- A failed add says so in plain words: `"X" was not added.`, the reason, and `Try again.`; the directory row's button becomes "Try again". The words are web/src/present/settings's, and the wording function falls back to a "not added" sentence for any 4xx or 5xx code it does not know, so an older open page still says the channel was not added when a newer server answers with a new code.
- A rate-limited add retries once by itself, as a send does (`#2614`): the row says `"X" was not added yet: <Service> is busy. Retrying in N s.` with a Cancel, N from the answer's `Retry-After`; the one retry goes out when the wait ends; if it fails too, the failure words with "Try again". Cancel stops the retry and leaves "Try again". The wait runs on the page's injected clock, so tests drive it without sleeping.
- A 409 reads the server's list again (`GET /api/v1/channels`, adopted) and the directory page for the current search, which the server marks from its own list. The row says "Already added" only when that read has the channel and the picker knows it; otherwise the failure words.
- A row added in this page reads "Added", not "Already added".
- An add's answer is drawn only on the list it was made from: one that arrives after Settings switched service draws nothing there and arms no retry, and the retry always names the service the add was made for. Leaving the list (Browse closed, Settings left) stops a waiting retry, which then reads not added with Try again; a retry never goes unseen.
- An add whose answer never came back whole (the connection dropped, the page stopped waiting, a proxy answered) may still have been finished by the server: the list is read again, Added if it is there, otherwise "may not have been added; check the channel list". A 409 that the list cannot be read again to confirm says it could not be confirmed.
- Server: the check of a channel being added is a one-try read, so a rate limit ended it at once however short. A person is waiting, so the add waits out a short limit ONCE (as long as the service asked, at least 250 ms, and only when that, a second check and the answer fit in 30 s with 5 s kept back), then checks once more; never a loop. No lock is held while it waits: the first attempt is undone and its channel-lifecycle lock released before the wait, and the add runs again from the top after it, so it answers from the list as it is then (another add or a removal meanwhile included) and never registers a channel twice.
- Server: a rate-limited probe (or registration read) of a channel being added, still limited after that, answers 503 `channel_check_rate_limited`, with a `Retry-After` header carrying the wait the provider asked for and a sentence for the reader: the service is limiting reads, the channel could not be checked, it was not added, try again. Every other unreadable diagnosis keeps 502 `channel_unreadable`.
- Rules: vibe-talk/docs/ui-rules.md applies; the walk follows owner rule 185 (real router, fixtures serving the provider side) and owner rule 346 (condition waits only).

# Acceptance Criteria

- After a successful add the channel list updates at once from the server's answer; no poll is waited on.
- A failed add (for example 502 `channel_unreadable` or 503 `channel_check_rate_limited`) never leaves the page believing the channel is added; a second add never says "already added" while the list lacks it; the failure is shown plainly with "try again".
- A rate-limited add retries once by itself with a visible countdown and a Cancel: 503 then 200 lands with no click; 503 then 503 ends at "Try again"; Cancel stops the retry. Timing comes from an injected clock, never a wall-clock sleep.
- An answer with a code the page does not know (any 4xx or 5xx) still says the channel was not added.
- Each is pinned by a test that is red on main: page unit tests (refused add, auto-retry paths, unknown code, 409 with and without the channel on the server's list, success), a server test for the rate-limited add, and one browser walk through the real router with a fake Slack Web API serving the provider side (rate-limited probes, then a readable one).
- The screenshot matrix (light and dark, phone and desktop, keyboard open and closed) is in the evidence, with the Browse row in each state: adding, retrying, not added with Try again, Added, Already added.

# Notes

Filed 2026-12-04 by cl-chanadd. Owner UI, fast track (P1); plan approved by the liaison with the server change and the auto-retry. The root cause, the directory read spending the provider's rate limit just before the add's check, is follow-up #2799, not part of this change. The add now waits out a short rate limit once before it answers (the liaison, 2026-12-04), so a limit of a few seconds no longer refuses it at all. Access-log reconstruction (read in place, UTC): directory reads 21:39:23 to 21:39:32 (one took 8180 ms); POST 21:39:36 502; Settings reopened 21:39:57; POST 21:40:22 502; POST 21:40:29 200; the new channel opened from the bar 21:40:37.

## Resolution

[claude-opus-5-5, cl-flaketriage] Closed 2026-12-05. Landed on main as 100472a4e and 4f4f94ad4 (two commits). All 22 changed files are byte-identical to the gated a51680b03. Gate run 1796435622104254432-a60f3ee9: pass, 268 steps, nothing failed, incomplete or known-red. An earlier gate, on 8c19724dd, failed `vibe-talk.test.unit` (`page_build::the_page_build_suite_passes`); the gate on a51680b03 then passed. Deployed as release 4f4f94ad, live at 9:36 PM ET 2026-12-04. The owner's first page load on that release was at 1:54 AM ET 2026-12-05, with a clean log.
