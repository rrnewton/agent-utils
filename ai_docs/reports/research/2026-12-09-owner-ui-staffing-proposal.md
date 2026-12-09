# Owner vibe-talk backlog: staffing proposal — 2026-12-09

[vtp-030 · Muse spacecraft_v1_preview_int] For the lead and au030, from
`~/agent_scratch/owner-ui-audit-20261209.md` (mu-2884's 12-09 audit), task
`owner-ui-backlog-plan`. No code was changed. Issue state read at
`origin/main 1310852669`; deployed build checked live (below).

## Headline: do not staff 82 issues — most of the backlog is tracker debt

The audit's arithmetic checks out (parsed: 47 filed-not-landed + 37 partial
landed+deployed, plus 5 landed-not-deployed that are a separate set), and
vt-page's queue (#2625, #2830, #2798, #2648, #2672, #2714, #2812 B/C, #2842)
overlaps it only at #2812 vibe-talk-thread-card-bound-agent and #2842
thread-card-binding-discuss-visible, leaving **82 rows**. Reading every issue
against its actual landed commits, those 82 are:

- **26 vibe-talk/bridge rows with something to do** — and of those, 3 are
  verify-then-close (#2949, #2951, #2873), 5 are blocked on an owner/lead
  call (#2884, #2367, #2251, #2059, #2060), and 5 are design- or
  measure-first (#1976, #2234, #2152, and the deferred #1694/#1699). The
  straight code-and-audit queue is 13 items.
- **29 vibe-talk rows to close** (Section 2): complete-but-unclosed,
  superseded, or folded into already-filed successors.
- **27 rows that are not vibe-talk at all** (Section 3): November
  owner-request agentctl / chat-bridge / wrkslots / merge-queue / validation
  issues. Seven of those also look landed-and-unclosed.

Two audit method artifacts explain the inflation, and the lead should know
them before trusting the 47/37 framing again. First, the audit's land
detection keyed on the *newest* commit referencing an issue that touches
`vibe-talk/`, so (a) non-vibe-talk landings read as "filed, not landed", and
(b) November vibe-talk issues whose real implementation commit was earlier
than an incidental later reference read as "partial" or "filed" when they
were done — #837, #1314, #1887, #1961, #2052, #2058, #2071, #2155 and #2278
all have direct implementation commits matching acceptance. Second,
"partial" only ever meant *a referencing commit landed and the issue stayed
open*; it was never evidence of a remainder. #2870 and #2951 are misleading
in opposite directions (#2870's server read never landed at all; #2951's fix
landed under another issue's commit).

Caveat on every "close" below: complete means the landed commits and their
tests match the written acceptance criteria as inspected in git. Nothing was
re-run for this proposal, and picker/theme/loading code has moved since
November; a regression found at close time is a new issue, not a reason to
keep the November one open. Per repo rules ("close what you finish"), the
close pass should state the land commit in each issue.

## Recommended lane queues

vt-page (449) gets **nothing new**: its queue is already 8 deep, the picker
issues that might have synergised are closes, and the remaining work is
mostly server-side. The imbalance is the real finding — vt-030's queue is
roughly three times vtp-030's, so if 449 has server capacity beyond vt-page,
#2858 or #1693 are the movable L-sized pieces. That is the lead's call; the
queues below assume only the three named owners.

- **au030 vt-030 (server):** #2962 → #2820 → #2858 → #2851 → #2870 → #2286 →
  #1693 → #1695 → #1697 → #2152 (slice 1 only) → #1698, with #2843's re-audit
  inserted as soon as #2962/#2851/#2852 have landed and the already-landed
  #2849/#2850 are deployed. #2951's parallel-run verification is filler
  between any two.
- **au030 vtp-030 (page):** #2949 authorised live re-verify → #1976
  re-measurement → #2852 → #2367 / #2251 if the owner calls land that way →
  #2234 design → #2873 verify (after vt-banner-compact lands, since it edits
  the same walk). vtp-030 is otherwise held on vt-banner-compact, packaged
  and waiting on LAND NOW.
- **449 vt-page:** unchanged (#2625, #2830, #2798, #2648, #2672, #2714,
  #2812 B/C, #2842). #2234 sequences *after* its #2714 glossary-hide-terms
  rather than joining it.

**Decisions to ask now** (they unblock five rows and cost one owner message):
#2884 grace / token-change hold / horizon / caps, plus the security review
and full gate; #2367(a) follow-centring vs nothing-moves-the-row, put
alongside the in-progress huge-message reader-scroll work that touches the
same code; #2251(b) retire the separate transcripts search field or not;
#2059/#2060 close on a nod or name the tail that still matters. Separately,
#2949's last leg needs the lead's word to add one real channel on the
owner's instance (below), and #1699/#1694 should not be staffed without an
availability/deployment decision.

**Not in the 82, do not lose:** the 5 landed-not-deployed (#2849, #2850,
#2867/#2426, #2964 wording) ride the next deploy and want a live check then;
#2964's gateway ACL is the owner's action, not a lane; S92 huge-message
scroll and S94 highlight drift still have tasks but no issue numbers (audit
G1); #547 car-mode-design and #645 upstream search appear in the audit's
Slack/G5 lists but are not among the 47+37 issue rows, so they are not
staffed here — the lead should say if they belong in this program.

Sizes: S < half a day, M 1–2 days, L 3–5 days, XL over a week or
design+build. Size is the *remainder*, not the original issue. Ranking is
owner impact (visible breakage first, then recency and repeated asks)
adjusted for dependencies and blockers, so e.g. #2843 ranks where it can
actually run, not where its importance sits. Recurrence is stated only where
the audit or issue evidences it; no counts were invented.

## 1. Vibe-talk/bridge: ranked staffing order (26)

| # | Tier | Issue | One-line ask | Area | Size (remainder) | Proposed owner | Disposition / remainder | Impact evidence |
|---|---|---|---|---|---|---|---|---|
| 1 | P0 | #2962 vibe-talk-restart-reprove-serve-stale | Serve persisted copy dated during post-restart re-proving | server | M | vt-030 | filed: staff first in cache wave | Filed 2026-12-09; measured ~10min, enters 22–38s/502 vs 4–21ms settled, every deploy/restart |
| 2 | P0 | #2820 vibe-talk-paste-links-not-in-app | Mark configured paste links in messages `data-doc` so they open in reader | server | M | vt-030 | filed: staff | Filed 2026-12-05; owner mobile report, internal paste leaves app and does not load; no repeat evidence |
| 3 | P0 | #2858 vibe-talk-discord-bridge-open-threads | Bridge creates/reads native Discord threads; viewer opens forum threads | both | L | vt-030 | filed: staff, bridge then viewer | Owner 2026-11-15, filed 2026-12-06; native-thread messages currently unseen by bridge; no repeat evidence |
| 4 | P1 | #2949 vibe-talk-channel-add-slow-slack-timeout | Channel add/directory/cold enter must not wait on Slack | both | S | vtp-030 verify / vt-030 if red | partial: finish verification only — add/directory `2fb9f37a95`, cold enter #2848, cold directory #2963; live re-verify add, then close | Owner 2026-12-08 phone 20s warning; probe 12.7s, cold enter 43.0s; audit G9 re-verify owed |
| 5 | P1 | #2851 page-route-cache-answer | Non-threading `/page` answers dated from copy, upstream behind | server | M | vt-030 | filed: staff | Filed 2026-12-06; audit-found 20s client give-up path; no repeat evidence |
| 6 | P1 | #2870 vibe-talk-mention-people-read | Cache-only server read for silent/mentioned people, merged into popup | both | M | vt-030 | partial: finish — no such read landed; `778023cd4e` only widened held authors by device census and deferred this | Filed 2026-12-06 with repeated #2859 ask; silent target still unpickable |
| 7 | P1 | #1976 vibe-talk-client-perf | Standing perf lane, search typing first | page | M (re-measure) | vtp-030 | **design-first** (measure-first, rescoped) | 2026-11-20, filed P0, owner 247/254/255 “not particularly smooth… persistent optimization lane”; S55 Shift-O/E latency PARTIAL. Much landed piecemeal: #1913 search, #2276 debug instrument (closed), #2277 freezes (closed; 178 reports/16min, restyle 49,961→16 elements), #2426/#2862 sparse loading. But no perf-budget table in repo and #2282/#2059 remain open/partial — re-measure search/composer/`e`/`o` on current build before funding a standing lane. |
| 8 | P2 | #2852 documents-held-first-paint | Documents paints held copy/index before fetch | both | M | vtp-030 (both; server consult) | filed: staff | Filed 2026-12-06; 15s fetch-gated paint, previously named in #2059 S2; no owner-repeat evidence |
| 9 | P1, last | #2843 vibe-talk-decoupling-invariant-audit | Re-audit all refresh paths after eight child fixes; no code itself | both | M | vt-030 | filed: staff, last | Filed 2026-12-06; owner “prime directive”, slow Discord and Slack, audit S91 repeats complaint 2026-12-08 |
| 10 | P1 | #2884 vibe-talk-scheduled-send-and-drafts-list | Drafts list plus server-held scheduled send | both | L | vt-030 server + vtp-030 page | partial: finish L2 only; L1 `7a2d02d340` deployed, L2 blocked on owner grace/horizon/caps/token calls, security review, full gate | Owner 2026-12-07 with same-day additions; no later repeat evidence |
| 11 | P1 | #2367 vibe-talk-read-row-moves-start-stop | Read row moves at start (centring) and stop (clamp) | page | S | vtp-030 | owner-call | Filed 2026-11-27; part (b) landed `1110ad92` (0.0px vs 32px control); part (a) is a stated owner choice — follow centring (37px glide at 393×852) vs R12 nothing-moves-the-row — and reader-scroll recurred 2026-12-09 (audit Section 5, huge-message lane), so ask it with that work, don't staff blind |
| 12 | P1 | #1693 bridge-rescan-relay-cache-reads | Bridge relay poll/rescan listings from vibe-talk cache, shared budget | bridge | L | vt-030 | **staff** | 2026-11-16, owner request 105: bridges ≈29% of `conversations.history` in #1682 window. Recurred: #2328 (11-26) 570 + 128 rate-limited relay listings, rescan held 90s per limit. Dec wave (#2846 cache always on, #2847/#2848) fixed *page* reads only; bridge still lists directly on `origin/main`. |
| 13 | P2 | #2286 vibe-talk-thread-listed-whole-test-wall-clock | Remove real-time waits from cache-serve thread test | tests | M | vt-030 | finish | Filed 2026-11-26 (single red of 3,553; ~30s real retry-after vs 20s guard); Step 0 disable `cae9a40cac` 2026-12-05, still `#[ignore]` at `message_cache_serve.rs:5047`; Slice 1/2 event-waits + re-enable outstanding, so cache-serve coverage is currently missing, not red |
| 14 | P2 | #1695 bridge-directory-cache-reads | Sender/human/member lookups from cache | bridge | M | vt-030 | **staff, after #1693** | 2026-11-16; paged member enumeration (20/page) per grant, unmeasured rate. Partial enablers only: #2870 cache people-read (authors/mentions + bot mark, channel-scoped — not member completeness), #2949/#2963 are *channel* directory. Bridge still calls user-describe/members directly. |
| 15 | P2 | #2251 vibe-talk-search-current-view-scope | Search narrows to current thread/transcript, visible way out | both | M | vtp-030 | owner-call | Filed 2026-11-25; part (a) landed+deployed `0e76dc9d` per issue Resolution; part (b) — retire separate "Search transcripts" field, bar searches open day/index — explicitly waits on owner, and `#transcripts-search` still in `voice.html` today |
| 16 | P2 | #2234 vibe-talk-glossary-term-index | Tap term → mentioning messages; glossary ⊃ labels | both | L | vtp-030 | **design-first** | 2026-11-25, owner part C, wording “maybe”; no breakage. Prerequisites now met: #2156/#2233 closed, labels #1825/#2279 landed. Issue leaves mention-matching, merge and route undesigned. #2714 glossary-hide-terms touches same panel but is page/settings-only; 449's queue is 8 deep, so sequence after #2714 rather than adding to it. |
| 17 | P2 | #2152 vibe-talk-summarizer-backend-interface | Interchangeable direct/ElevenLabs/warm-harness backends | server | XL | vt-030 | **design-first** (slice it) | 2026-11-23, owner 330: outside team never had thread summaries/names working. Still real: no ElevenLabs `name_thread` on `origin/main`; #1331 warm session (tools off) and #1564 loud failure/fallback predate and don't close it. #2964 gateway 403 (since 12-08T19:46Z) is an owner ACL action per audit G5 — do not staff XL as its workaround. |
| 18 | P2 | #1697 slack-file-download-through-vibe-talk | Server fetches/caches shared file once | both | M | vt-030 | **staff** | 2026-11-16; no cache/budget, one client run per agent per file, rate unmeasured. Bridge note on `origin/main` still instructs direct `slack.file download`. #2852 Documents-held does not cover Slack attachments. Needs authorised-reader design inside the slice. |
| 19 | P2 | #2951 vibe-talk-goto-refs-seed-race | Shared process seed so parallel goto tests cannot empty short refs | tests | S | vt-030 | partial: finish verification only — shared seed in `1f11a6b4a7`, regression `1c009d0a90`; AC’s repeated full parallel runs not evidenced | Filed 2026-12-08; varying subsets failed under full load, 10/10 alone |
| 20 | P2 | #2873 vibe-talk-summarizer-health-walk-stale | Update health walk: short chip plus model in full text | tests | S | vtp-030 | filed: stale-close? Verify walk, then close | Filed 2026-12-06, red on clean main then; but `60e5c67ca5` tagged #2831 already made exactly this assertion change |
| 21 | P2 | #1698 agent-cli-slack-reads-through-vibe-talk | Rewrite agent-facing direct-Slack read recipes | bridge | S | vt-030 | **staff, last** | 2026-11-16; ad-hoc rate explicitly unmeasured. Direct user-describe/file-download recipes still in embedded userguide and chat skill. Message-read recipes can move now; file/directory ones need #1697/#1695 endpoints to point at. |
| 22 | P2 | #2865 vibe-talk-shell-terminal-view | Secure PTY/xterm Shell view through existing web front | both | XL | vt-030 | filed: staff only as dedicated security-gated lane | Owner 2026-11-24, filed 2026-12-06, defaults settled 2026-12-07; new feature, no breakage/repeat evidence |
| 23 | P3 | #2059 vibe-talk-ui-latency-architecture-review | Latency architecture note, owner review, file stages S1–S6 | page | S | lead-close | owner-call | Filed 2026-11-21; `cd9dd5b954` landed import graph + note (harness repo), no owner answers or stage filings recorded; substance since covered by #2058, #2280/#2282, #2426, cache wave #2843–#2852 (#2852 cites its S2) |
| 24 | P3 | #2060 vibe-talk-realistic-testing | Local real-shape clone + read-only live test client | tests | S | vt-030 | owner-call | Filed 2026-11-21; clone `72cd71986b`, deny-by-default test credential `1a1b473b2b`/`48a817cf29`, B5 clone proof in issue; only B4 live credential + B6 paced live run unevidenced, and the lags it targeted have since been diagnosed other ways |
| 25 | P3-stale-or-design | #1694 bridge-tail-single-ingest | One event tail per channel per host | bridge | XL | vt-030 | **design-first** | 2026-11-16; no measured cost in issue/audit. #2843 audit: vibe-talk live ingestion is **off by default** on both backends, so duplication premise is deployment-dependent. Cursor/gap/restart semantics across two processes is the riskiest piece. |
| 26 | P3-stale-or-design | #1699 slack-writes-single-writer | Bridge posts/edits/deletes/reactions + mark-read via vibe-talk | bridge | XL | vt-030 | **design-first** | 2026-11-16; no incident/count in issue or audit Section 6. Bridge still writes directly. Acceptance “refuse loudly if vibe-talk unreachable” makes chat delivery depend on vibe-talk uptime — an owner availability call, plus app-identity/receipt/reconciliation migration. |

Sequencing notes the table cannot carry:

- **Cache wave:** #2962 → #2851 (reuse #2848's miss mechanism) → #2852 in
  parallel on the page lane → deploy #2849/#2850 → close #2845–#2848 →
  #2843 re-audit last. Do not staff #2843 as a code lane; it is the audit
  that proves the invariant and files whatever it finds. #2286 pairs with
  the other two `#[ignore]`s in the same file (#2794, #2616, disabled in the
  same commit) — one slice, not three, and it matters because cache-serve
  coverage is currently missing, not red.
- **Bridge program #1693–#1699, not all seven:** the December wave covers
  #1696 and gives #1693 a reliable always-on cache, but no bridge transport,
  auth or shared budget. Do #1693 first (confirming the relay channel is
  actually in vibe-talk's cache; if not, #2328's cheap rescan-skip comes
  first), then #1695 reusing that transport, #1697 in parallel if capacity
  allows, #1698 last as each endpoint lands. Defer #1694 (live ingestion is
  off by default, so its premise is deployment-dependent) and #1699 (makes
  chat delivery depend on vibe-talk uptime — an owner availability call).
- **#1976 measure before funding:** much landed piecemeal since it was filed
  P0 (#1913, #2276's instrument, #2277, sparse loading), but there is no
  perf-budget table and S55 latency is still partial. Re-measure search
  typing, composer and `e`/`o` on the post-#2426/#2849/#2850 deploy, fold
  findings into the #2282 map, and only then decide if a standing lane is
  warranted.
- **#2152 slice it:** slice 1 is ElevenLabs thread naming plus named
  capability gaps (M); warm-harness MCP/container work waits. It is not a
  workaround for #2964's gateway 403, which is an owner ACL action.
- **#2865 shell view** needs PTY and bundle/CSP spikes and a dedicated
  security-gated lane before anyone commits the XL build; it is a new
  feature with settled defaults, not breakage, so it sits below every fix.
- **Banner overlap:** vt-banner-compact (`52813b2149`, unlanded) is not a
  duplicate of #2831 (reader hold already landed, and the compact branch
  must preserve it) or #2873 (assertion already fixed under #2831's tag).
  Land it before any #2873 verification edit.

## 2. Vibe-talk close pass (29)

Close with the land commit named; "close+file remainder" is used only where
a concrete remainder exists, and in #2280's case it is already filed.

| Tier | Issue | One-line ask | Area | Size (remainder) | Proposed owner | Disposition / remainder | Impact evidence |
|---|---|---|---|---|---|---|---|
| close | #2831 vibe-talk-summarizer-health-banner-jump | Hold reader across health-banner show/hide/resize | page | close-only | lead-close | partial: close-no-remainder-evident (`6fba1d0649`, `60e5c67ca5`) | Filed 2026-12-05; visible row-jump class, deployed; no repeat evidence |
| close | #2845 discord-all-cache-answer | Discord All/Threads from copy, upstream behind | server | close-only | lead-close | partial: close-no-remainder-evident (`57f2d260b0`; its cold-Main caveat was #2848, now landed) | Filed 2026-12-06; owner’s 20s toast/hours-old row path |
| close | #2846 serve-off-upstream-first | Delete cache off/serve modes; always open/answer, full backfill | both | close-only | lead-close | partial: close-no-remainder-evident (`6e6e771d6a`, `9619777dc2`, fix-forwards) | Filed/rescoped by owner 2026-12-06; shipped default was upstream-first |
| close | #2847 held-gates-dated-answer | Warm gated copy answers dated/named, identity gates withhold rows | server | close-only | lead-close | partial: close-no-remainder-evident (`f33700a0f1`; unrouted/Locked/shape limits outside AC) | Filed 2026-12-06; warm copy answered nothing after restart; no repeat evidence |
| close | #2848 cache-miss-at-once | Cold timeline dated-empty at once, one behind read, live publish | both | close-only | lead-close | partial: close-no-remainder-evident (`6fd1dba9da`+contract/retry chain; restart-proof case is #2962) | Filed 2026-12-06; first visits up to 90s server/20s client, echoed by #2949 |
| close | #2856 visible-vibe-talk-versions | Purposeful bumps, changelog, version in CLI/healthz/doctor/Settings | both | close-only | lead-close | partial: close-no-remainder-evident (`9ec6918b70`, `71fbafcb1a`; #2846 later bumped 0.3.0) | Owner 2026-12-06; version had never moved since 2026-10-23; no repeat evidence |
| close | #2859 vibe-talk-composer-at-autocomplete | `@` popup, recorded picks become real mentions | both | close-only | lead-close | partial: close-no-remainder-evident (`778023cd4e`, tests/stills/undo fix; silent people explicitly #2870) | Owner 2026-11-16, reported unshipped 2026-11-17, filed 2026-12-06 — repeated ask |
| close | #2869 vibe-talk-sends-not-stuck-offline | Boot-proof retry, re-ask accepted sends, offline countdown | both | close-only | lead-close | partial: close-no-remainder-evident (legs B/C `f3cf118626`, leg A server/page `ddcdad3efb`/`038f3efaad`) | Owner 2026-12-02, filed 2026-12-06; stuck send held whole thread, after earlier #2730 half |
| close | #2885 vibe-talk-dim-follows-read-state | Dimming follows read state even with thread selected in All | page | close-only | lead-close | partial: close-no-remainder-evident (`79e362a791`; mark was separate #2920) | Filed 2026-12-07; two owner symptoms minutes apart, Fold read appeared broken |
| close | #2920 vibe-talk-thread-selected-mark | Floating “Thread selected: name ×” mark, no row movement/coverage | page | close-only | lead-close | partial: close-no-remainder-evident (`2a231a7a47` plus lane/overhang/keyboard fix-forwards) | Filed 2026-12-07; invisible selection caused #2885 confusion; no repeat evidence |
| close | #2927 goto-message | Ctrl+Cmd/Alt+M modal resolving bare/mangled/link refs strictly per channel | both | close-only | lead-close | partial: close-no-remainder-evident (`b7b419d455`, walk `b900b80353`, route/contract chain; audit G10 says close/state remainder) | Filed 2026-12-08; owner malformed `(:1863):` case; no repeat evidence |
| close | #2963 vibe-talk-directory-cold-search | Bound cold directory search to one page, partial/dated, finish behind | both | close-only | lead-close | partial: close-no-remainder-evident (slices `e18c4397db`, `590e1668b1`, `d614fff98d`, `9716d9d58e`) | Filed 2026-12-09; measured 7.6–10.5s cold vs 0ms warm |
| close | #837 voice-page-jump-to-reading | Chip returns to message being read | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-03; `b79d51744e` same day implements IntersectionObserver chip, playing/paused, centred tap; `1374d80ca7` confirms chip path in later walk |
| close | #1212 settings-debug-section | Diagnostic switches under Settings Debug | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-10; `86ad8f8d10` moves Scroll trace + keyboard debug, ids/storage unchanged; audit sha was a gate fix |
| close | #1314 unread-step-keys | Shift+Up/Down steps unread only | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-11, P0 then; `40175a8207` binds keys, end hints, help, 1280×800 walk; audit sha only raised test budget |
| close | #1680 inline-reply-keyboard-clutter | One Send, no chips over reply while typing | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-15 from owner screenshot; `b391ff27cf` all three options + walks; `588c7a4927` fixed a follow-on Undo-chip regression in that regime |
| close | #1887 vibe-talk-thread-picker-overhaul | Picker: threads chronological, fixed views big at bottom | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-18 ("ugly", twice); `b76ff44553` is the exact thread-277 spec; later #2071/#2919 built on it, owner said he liked the overhaul (#2071) |
| close | #1961 vibe-talk-colour-themes | Configurable accent colour presets | both | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-20, explicitly third priority; `32fd94d230` five presets, synced picker, Discuss variable, literal inventory; theme work continued in #2155 |
| close | #2052 vibe-talk-hamburger-reader-group-right-hand | Speaker+Reader, Hide, Autoplay first, right-justified rows | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-21; `671f0c5e5f` body matches all five clauses incl. right-hand bias list |
| close | #2058 vibe-talk-reader-arrows-instant | Arrows paint at once, voice follows | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-21, multi-second arrows; `b5e0a5a072` synchronous `jumpPaint`, ticket-cancellable speech, slow-TTS/rapid/paused test; `fd5666ae63` later test race presupposes paint-before-speech |
| close | #2071 vibe-talk-thread-picker-grid-toggle | 2×2 fixed-view grid, toolbar toggle, explicit X | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-21; `15e51aee11` exact spec + browser checks; issue's own Resolution says "landed and deployed" |
| close | #2155 vibe-talk-theme-settings-pane | Separate light/dark configs, Extra dark, Custom colours | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-23; `45e7a0c25e` per-scheme Default/Custom, 13 groups, Extra dark, synced, browser tests, plus preview/premade follow-ups; open accent-picker question is already #2212 (b) |
| close | #2278 vibe-talk-all-read-replies-budget-refusal | Budget-dropped All replies retried on server schedule | server | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-26 (25 threads dropped that night); `6788dd588c` owed-thread retry with permits + test "replies an All read left out as owed arrive without another page read"; `3aebaeaeb9` reuses it for budget deadlines |
| close | #2280 vibe-talk-state-sync-audit | No page request blocks on provider; gating test | server | close-only | lead-close | close+file remainder: S1 cold first-open, already filed as #2848 cache-miss-at-once + #2426 R5c — no new issue needed | Filed 2026-11-26, owner request 381; gating test `6296c5b8a2`, S2 retry `6788dd588c`, S3 held-copy `dce61a5b44` closed out in issue; sole remainder S1 held for owner, since re-audited by #2843 and filed in the December wave |
| close | #2282 vibe-talk-client-flow-analysis | Per-trigger client flow map, blockers ranked | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-26; static survey only, and it was used: `6a40d891d3` implements its section-9 spans, #2288 cites its blockers B3/B5 and links the report in the harness repo (where acceptance put it) |
| close | #2385 vibe-talk-thread-open-layout-first | Thread shows a priced box per reply from first packets | both | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-27, owner on weak cell saw 1 of 9 replies; S-t2(a) `cabd6987` deployed, S-t1 layout route `ae182bb0`/`2f1318f0`/`d474f915` with real-router walk; issue says S-t2(b) done, "nothing small is left of S-t2(c)" |
| close | #2427 vibe-talk-windowed-default-on | Load far less context; page froze at ~80 screens | page | close-only | lead-close | close-no-remainder-evident | Filed 2026-11-27 (262 freezes/8 min in issue); owner redirected same evening — no windowed default, one incremental strategy; residency relief landed `3c5da567d0`, then #2426 R1 retired windowed, R2 islands `0b5e64b770`, #2862 closed with per-device loading setting |
| close | #833 voice-page-backstage-toggle | Per-channel hide/show trace posts | both | close-only | lead-close | **stale-close** | Filed 2026-11-03; issue note says owner *replaced* it same day with transcript design. #1886 vibe-talk-transcripts-view closed, all parts landed (traces out of Main/All/Threads, Transcripts view); #1608 agent-transcripts-timeline holds any remainder. Audit G5 lists it only as filed-not-landed. |
| close | #1696 vibe-talk-cache-bypass-reads | Placement, first and Flat reads cache-first | server | close-only | lead-close | **fold-into-#2843** | 2026-11-16. Substantially covered: #2849 placement from held rows (landed, not in audit deploy), #2848 cache-miss dated-empty + one behind read, #2846/#2847 always-on/dated warm copy; #2843 found Slack All already synthesised from copy when gates pass. Genuine remainder is already filed: #2851 `/page`, #2852 Documents, #2962 restart re-prove — verify Flat acceptance in #2843's re-audit, don't staff separately. |

## 3. Not vibe-talk: lead re-route (27)

These are in the audit's 47 because they are November owner-request issues,
not because any vibe-talk lane can do them. Forcing them onto vt-030/vtp-030
would be the wrong staffing decision, so each names the kind of lane needed.
No P0 here: nothing evidences *current* visible breakage. If the lead staffs
from this list: #2326+#2327 as one chat-observability lane (cheap, and both
are why delivery failures took hours to diagnose), then #2328 (the
rate-limit cause behind #2327), then a re-scope pass on #1975 before funding
its November design against the shepherd/manifest work, then #1690 design
only. The last seven rows are landed-and-unclosed close candidates; #850,
#1793 and #2131 are verify-then-close-or-rescope.

| # | Tier | Issue | One-line ask | Area | Size (remainder) | Proposed owner | Disposition / remainder | Impact evidence |
|---|---|---|---|---|---|---|---|---|
| 1 | P1 | #2326 agent-teams-status-held-reason | Sender sees held reason/expiry, 30min notice | chat-bridge (agent-teams) | M | lead re-route (not vt): agent-teams lane | staff elsewhere | 2026-11-26; lead chased hours; receiver knew messages held since 2026-11-24 behind owner draft, sender saw `pending`; only filing commit (older #834 held-string predates it) |
| 2 | P2 | #2327 chat-health-rescan-hold-span | Health reports gap/held-fraction, not first-to-last span | chat-bridge | S | lead re-route (not vt): agentctl chat lane | staff elsewhere | 2026-11-26; false “6.0h hold”, longest real gap 337s; still present in `health.rs` span logic |
| 3 | P1 | #2328 slack-relay-channel-shared-caller | Per-conversation cross-host Slack budget / rescan relay skip | chat-bridge | M | lead re-route (not vt): chat-subscription-slack lane | staff elsewhere | 2026-11-26; 570+128 rate-limited listings that day, owner delivery slowed not lost, relay/other Slack tools pay |
| 4 | P1 | #1975 restore-boot-recovery | Idempotent reboot restore: early bridge units, parallel revive, recovery tab, refusals | agentctl/wrkslots | L | lead re-route (not vt): agentctl restore lane | needs lead call | 2026-11-20; drill revived 5/20, bridge at +20min; wrkslots transfer/dead-mount+handoff landed, `early_units`/`revive_parallelism`/`recovery_tab` absent and units still `TimeoutStartSec=1800`, but shepherd/`record_gaps` manifest may supersede parts — re-scope first |
| 5 | P1 | #1690 pane-queue-linearize | One delivery queue per pane across registries | agentctl/chat-bridge | XL/design | lead re-route (not vt): senior agentctl queue lane | design-first | 2026-11-16; two registries interleave by lock race, each treats other's typed draft as foreign — unaddressed root behind #1683 shape, only filing commit |
| 6 | P2 | #2329 orc-restart-resume-caveats | Bounded restart confirmation, duplicate-reply guard, matrix notes | orc/agentctl | M | lead re-route (not vt): orc-integration lane | staff elsewhere | 2026-11-26; scratch-proven queued restart, background re-run, redone turn can double-post owner reply |
| 7 | P2 | #2336 wrkslots-liveness-for-orc-lanes | Orc-aware liveness probe, no attestation to remove slots | wrkslots/orc | M | lead re-route (not vt): wrkslots+orc lane | staff elsewhere | 2026-11-26; first real Orc-lane slot needed human-grade attestation, else slots pile up |
| 8 | P2 | #850 unknown-harness-mode | Drive adapter-less TUI by neutral screen rules; residual composer-gate risks | agentctl/orc | M | lead re-route (not vt): agentctl harness lane | needs lead call | 2026-11-04; core landed `c30dffa6eb`+`3946e7bfad`; Notes left no-empty-composer-gate / identical-prompt risks — unverified if still live |
| 9 | P2 | #1145 repair-notify-pair | One daemon, per-duty switches; Phase 2 fold notifier in | agentctl | L | lead re-route (not vt): agentctl daemon lane | staff elsewhere | 2026-11-09; registries with notifier only got no drain/repair; Phase 1 switches+half-duty detection landed `46d1ab0bb3`, fold-in/renaming remain |
| 10 | P2 | #1205 lane-write-sandbox | Read-only-everything-else lanes, per-project tmp TTL, 2GB guideline | wrkslots/agentctl | M | lead re-route (not vt): sandbox lane + owner figures | needs lead call | 2026-11-10; opt-in `write_sandbox` landed `d5de8e3db6`; TTL/reaper/guideline/trial wait owner-confirmed figures, default still off |
| 11 | P2 | #1225 workspace-goal-reconciler | Declared tab goal shared by watch+restore, viewer repair | agentctl | L | lead re-route (not vt): agentctl tabs lane | design-first | 2026-11-10; Phase 1 landed, headless viewer recreation absorbed by #1793; remote `agentterm -s`/declared-goal remainder needs re-scope |
| 12 | P2 | #2105 coordinator-work-state-machine | Research report: work-item states, stall timers, ETA | other (coordinator/tick-hub) | L | lead re-route (not vt): coordinator-tooling research | needs lead call | 2026-11-22; fast-track sat hours unnoticed; cannot tell from repo whether current taskgraph supersedes it |
| 13 | P2 | #2127 wrkslots-finer-grained-locks | Per-slot locks, never lock consumer state root, TLA+ order | wrkslots | XL/design | lead re-route (not vt): wrkslots core lane | design-first | 2026-11-22; one slot's heartbeat takes host-wide `config.lock`; tree only comments “#2127 must reuse this pattern” |
| 14 | P3 | #1182 wrkviz-scoped-summary-site | Site renders `summary_scopes/<scope>`, labelled, deep-linked | wrkviz | M | lead re-route (not vt): wrkviz lane | staff elsewhere | 2026-11-10; six-coordinator one-day run unshowable without full re-run; no `--summary-scope` in tree |
| 15 | P3 | #2139 python-editions-archive-and-parity-retirement | Archive Python editions with equivalence metadata, retire differentials | validation/other | XL | lead re-route (not vt): rust-primary campaign | staff elsewhere | 2026-11-22; tick-hub+planner archived; `py/agentctl,wrkslots,wrkviz,dagrun…` remain |
| 16 | P3 | #2138 wrkslots-v2-review-and-design | Independent review feeding verification-friendly Rust V2 | wrkslots | XL/design | lead re-route (not vt): wrkslots design lane | needs lead call | 2026-11-22; many stuck states; `rs/wrkslotsd` now exists, so whether V2 review is overtaken cannot tell from issue alone |
| 17 | P3 | #1793 agentctl-workspace-cultivation | Duplicates/orphans/labels/headless viewers; now only other-workspace opt-in | agentctl | M | lead re-route (not vt): agentctl tabs lane | design-first | 2026-11-17; landed `8c4563ef7a`, then narrowed 2026-12-04 by #2807 after dry-run proposed closing live seats — remainder is opt-in evidence, do not staff casually |
| 18 | P3 | #2131 rust-only-functional-check | Functional no-python3 smoke per tool | validation | S | lead re-route (not vt): validation/container lane | needs lead call | 2026-11-22; smoke landed `2620567f89`…`d377077746`; hermetic podman run pending, image pulls blocked for agents |
| 19 | P3 | #1159 inbox-backpressure-design | Per-sender upward cool-down from telemetry | agentctl | S | lead re-route (not vt): owner/lead approval | needs lead call | 2026-11-09; design recorded in comment 2026-11-12 (3+ undelivered/10min, default off), awaiting approval; no code allowed under it |
| 20 | P3 | #789 chat-reply-off-turn-guard | Flag coordinator replies to old owner threads while answering lane chatter | chat-bridge | S | lead re-route (not vt): lead/owner call | needs lead call | 2026-11-02; owner said P3 monitor-only, “cure could be worse”, no code for now |
| 21 | P3 | #734 chat-status-disagreement | Owner chat must not wait behind working/done disagreement | agentctl/chat-bridge | S | lead re-route (not vt): agentctl close-out | stale-close-candidate: landed `0e169ed0ba`+`1050e3d5e5`, Resolution in issue | 2026-11-02; 5 requests untyped 2–2.5h, then fixed |
| 22 | P3 | #807 merge-queue-donor-validators | Other hosts validate candidates, exact-SHA receipts | merge-queue | S | lead re-route (not vt): merge-queue close-out | stale-close-candidate: landed `660d22d283`, live-tested follow-up #812 `9e41c7fd93` | 2026-11-03; one consumer draining 129 PRs at local cap 2 |
| 23 | P3 | #903 queue-failed-digest | Tell agent once about failed/possibly-submitted prompts | agentctl | S | lead re-route (not vt): agentctl close-out | stale-close-candidate: landed `1e7a9e3c30`+flood fix `ddb396f192` | 2026-11-05; 4 lead requests lost, one P1 owner request |
| 24 | P3 | #1216 agentctl-effort-option | `--effort`, live `set-effort`, refusal, latency stamps | agentctl | S | lead re-route (not vt): agentctl close-out | stale-close-candidate: `dd7e5cb7a7`,`77fb8a195e`,`6a38dee985`; `effort_mismatch` now in tree | 2026-11-10; headless coordinator stuck extra-high, responsiveness |
| 25 | P3 | #1683 pane-lock-held-by-stuck-sender | Bound pane lock, recover unparseable occupied composer | agentctl/chat-bridge | S | lead re-route (not vt): agentctl close-out | stale-close-candidate: landed `99806ed8e2`+`089de1ebee` per Notes | 2026-11-15; owner messages stalled ~107min |
| 26 | P3 | #1691 agentctl-second-enter | Extra Enter ~1s after TUI delivery; placeholder attribution | agentctl | S | lead re-route (not vt): agentctl close-out | stale-close-candidate: `f13aabf384`+`6477b18d5b`+`c3ff6facb3` (both commits) | 2026-11-16; stuck placeholder prompts, drain refused for minutes |
| 27 | P3 | #1829 wrkslots-cgroup-liveness-design | Design-only nested-cgroup liveness, bounded paths | wrkslots | S | lead re-route (not vt): wrkslots close-out | stale-close-candidate: doc landed `9796b766cb` at `cgroup liveness plan`; implementation was explicitly separate | 2026-11-18; remove races, lock contention, status hangs |

## 4. Live verification on f33700a0f: S81, S87, S91

Checked 2026-12-09 against the owner's devbig030 instance
(`127.0.0.1:18090`; `current -> releases/f33700a0f`; served
`voice.16d068a57057fba491c476125750f98a.js`, matching the deploy record).
Read-only as instructed, enforced rather than promised: the browser route
handler aborted every non-GET request (in the event, only two
`POST /api/v1/freeze-report`), and only shapes, counts and timings were
recorded — no message text, names or tokens. Page loaded 150 rows in 3.53 s
with no page errors; `message_cache` available, 4,226 messages. Script and
raw JSON: `~/agent_scratch/owner-ui-backlog/live_check.py` and
`live-check.json` on devbig030.

- **S87 draft-keep — PASS.** Real browser path at 1280×800: words selected
  in a visible message (40 chars) → Quoted reply chip shown → quick reply
  opened → marker typed → click away at the top of the page. Result: quick
  reply hidden, and `#reply-text` visible (top 237, height 111) holding the
  marker — exactly #727's `ac753fef0f` behaviour, the draft back under its
  message, open and shown, not lost and not hidden. Caveat: draft *sync* was
  not tested, because writes were aborted; this proves the page behaviour
  the owner reported, not persistence.
- **S81 send wording — PARTIAL.** The ordinary Sending card in the served
  bundle is terse as approved (`Sending…`, `Sending… Slack is slow to
  confirm…`, `Posting part N of M…`, `May have posted. Check the thread,
  then Retry or Dismiss.`). But the voice spoken-yes card still carries the
  long sentence the audit flagged — "The chat service's answer was lost, so
  nobody can say whether your yes posted it. The card above says so, and the
  assistant was told." (`web/src/core/call/seams.ts` at f33700a0f, present in
  the served JS). So G7 is confirmed, narrowed to the voice card only. It is
  an S-sized wording slice for vtp-030 if the lead files it; it has no issue
  number in the 82. Note the seam sentences are deliberately fixed-length
  per that file's own comment, so the fix is a wording decision across the
  seam set, not a one-string edit. Not triggered live: provoking a lost
  send on the owner's instance is not a read-only check.
- **S91 channel-add / incremental loading — PARTIAL, by constraint.** What
  read-only can prove, passes: `GET /api/v1/channel-directory?q=&limit=50`
  answered in 1.123 s and 1.528 s with `partial: true` and 20 → 39 entries
  (filling behind, no 20 s client give-up, against 2.2–10.7 s directory
  reads in #2949's log evidence), and Settings → Browse showed first rows
  in 0.11 s warm, 25 rows with 24 Add buttons. What it cannot prove is the
  owner's actual complaint: the add probe (was 12.7 s) and the cold enter
  read (was 43.0 s) both require adding a real channel, a write on the
  owner's instance that this task forbade. #2949 therefore stays
  "finish verification only" at rank 4, and needs the lead's word for one
  authorised live add — or acceptance of the fake-upstream browser walk
  plus these timings as sufficient. `as_of_ms` was null on both directory
  answers (fresh walk), worth a glance during that verification.

## Unverified / limits

No tests, builds or gates were run for the classification (disk rule, and
the task is a proposal); "complete" is commit-vs-acceptance inspection.
Evidence-only acceptance items were not all traced (e.g. #2058 before/after
CPU numbers, #1961 deferred screenshots, #2155 research report). The #2059
note and #2282 report live outside this checkout; #2282's completion rests
on two in-repo citations. Unknown: current bridge call rates after
2026-11-26, whether vibe-talk caches the relay channel, current client-perf
numbers, deployed live-ingestion setting, whether #2060's live credential
was issued, and for Section 3 whether #850's residuals, #2105 vs the current
taskgraph, #2138 vs `wrkslotsd`, and #1975 vs the shepherd are superseded.
Sizes are lane guesses from issue scope, not estimates from the code.

## Ask of the lead

Agree or amend: (1) the Section 2 close pass and Section 3's seven closes,
(2) the lane queues above, in particular whether vt-030's overload moves
#2858 or #1693 to 449, (3) the owner decisions and the authorised #2949
live add, (4) issue numbers for S92/S94 and for the S81 voice-card wording
if it is to be fixed, and (5) whether #547/#645 join this program. au030
files tasks per item once the order is agreed; nothing here is staffed yet.
