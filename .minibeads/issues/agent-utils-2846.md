---
title: 'serve-off-upstream-first: delete the mode — the cache is always open and always answers'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Found by the #2843 decoupling-invariant audit, and rescoped by the owner (2026-12-06): "remove those options to simplify. That pass-through mode has the worst of all worlds: the server is still a point of failure, and latency is bad. Make one GOOD default path where the server ALWAYS has its copy and ALWAYS answers from that cache."

Today decoupled reads require `[message_cache] serve = true` (shipped default false, vibe-talk/src/config.rs:383), a cache table with `enabled = true`, and a write-scope caller (`may_serve`, vibe-talk/src/ops.rs:571-573). With serving off, no cache table, or a read-scope token, timeline reads skip the stand-in entirely and await upstream directly (vibe-talk/src/ops.rs:1762, :1870-1880), so first-row latency is upstream latency. The prime directive (refresh proportional to client-server round trip, independent of upstream) cannot hold only for operators who opted in.

This issue deletes the mode: `[message_cache] enabled` and `serve` are removed; the cache is always open and always answers. `backfill = "full"` becomes the shipped default (it stays a setting; `max_days` and `max_megabytes` keep their bounds).

What the full default costs a fresh small deployment, from the live cache's measured ~4,376 bytes per message all-in (77.8e6 for 17,757 messages): about 43.8 MB of disk per 10,000 messages (the measured 4,376 bytes per message), bounded by the shipped `max_megabytes` ceiling (256 MB, roughly 58,000 messages) with the oldest rows trimmed past it. Provider quota: the deep walk reads 100-row pages plus one read per thread found, paced at 6 reads a minute per provider by default and capped further by the provider backfill budgets (Slack 20/min, Discord 30/min), re-walking the hot stretch hourly, the recent stretch daily, and the whole history on a 72-hour cycle. A small channel's history is therefore on the order of an hour of background reads; the recurring re-walk is the steady price of a copy that stays proven.

# Design

Design first, reviewed before code (this issue is server and auth-adjacent and gates first; no focused land). The design note covers: every read of `enabled`, `serve` and `may_serve` and what each branch becomes; the read-scope security design; config compatibility; and the full-backfill default above. The direction is accepted with these rulings:

- Security: the behind refresh is server-owned maintenance under a Refresher grant, at background budget priority, bounded by the schedule, single-flight and the provider budget; a read caller mints no grant. The tests must show a read-scope caller cannot steer what is fetched beyond the channels its token can read, a stream of read calls cannot make the refresh run more often than the schedule, and nothing a read caller triggers writes anything visible to it beyond its scope.
- The owner's ERASE control stays, with no "off" state: erase wipes the copy and the server starts refilling at once (dated empty answers meanwhile, per #2848). An old sidecar off marker is honoured as an erase at startup, then cleared.
- A deployment with no `storage.path` gets an ephemeral in-memory cache (status says so), so the invariant holds within the process.
- Config: `enabled = false` is refused at startup by name (an operator may mean "never store on disk", a privacy intent that must not be silently overridden; the error names the setting and says to delete the line or use erase). `serve = false` is warned and ignored. True values are warned and ignored; an absent table means defaults. All of it goes in the CHANGELOG's 0.3.0 upgrade notes.
- Sequencing: #2848 cache-miss-at-once lands before or with this, never this alone; two gated changes, #2848 first.

# Acceptance Criteria

- No config can select pass-through behaviour: `enabled`/`serve` are gone from the resolved config, the cache opens on every deployment that can hold one, and every page read that the copy can answer is answered from it at once (load-invariant tests: fake upstream never answers; upstream completions before first render: 0).
- Old configs: `enabled = false` refuses startup naming the setting (delete the line, or use erase); `serve = false` and the true values are accepted with one warning each; no table means the defaults (full backfill).
- Read scope: a read-token read answers from the copy; its behind refresh fills under the server's Refresher grant (never a caller grant) at background budget priority. A stream of read calls starts no more refreshes than the schedule allows (counts asserted), fetches nothing beyond the channels the token can read, and writes nothing visible to it beyond its scope. TestRead behaviour is unchanged.
- Backfill: a fresh deployment with no `[message_cache]` table walks older history by default (backfill reads counted > 0), and filling past a small `max_megabytes` keeps the file at or under the ceiling plus WAL slack (byte count asserted).
- Erase wipes the copy and refilling starts at once with dated empty answers meanwhile; there is no off state to switch to, and an old off marker erases once at startup and clears.
- Diagnostics and access lines keep saying where each answer came from (`served_from`), and client-config carries the cache status on every deployment.

# Notes

## Decisions recorded at implementation

Coordinator rulings (2026-12-08), design note v8 approved after cold review
(D1–D6, R1–R4, V3-1..4, W1/W2, X1/X2, Y1/Y2, Z1/Z2 closed):

1. `PUT {enabled:false}` performs ERASE and answers the fresh status;
   `{enabled:true}` re-attempts the troubled side (Try again). No off state.
2. Status shape: `enabled`/`serve` removed; `ephemeral` and `erase_pending`
   added, each omitted when false. Breaking at 0.3.0; page and server land
   in one wave (the page ships in the binary).
3. An explicit `message_cache.path` without `storage.path` opens the file
   cache; its sidecar lives beside the cache file, with single-candidate
   discovery/adoption (held PathLock) carrying a waiting erase across a
   path change.
4. Foreground fills run under the server's Refresher grant for all scopes;
   TestRead is served from the copy but mints no claim and no fill.
5. Trouble rule: startup trouble degrades to an in-memory (ephemeral) copy
   with the reason in status; a Locked file stays cacheless instead, so a
   second instance never keeps a divergent copy. Erase is pending-first
   and crash-safe; a pending-write failure answers 500
   `message_cache_erase_unsaved` and the erase must be retried before a
   restart.
6. `SearchRefusal::ServeOff` is kept as a variant and never constructed;
   `config_disabled`/`switched_off` reasons and the
   `message_cache_not_enabled` refusal are retired.

From the #2843 audit, V2, paths P1-P5, P7-P8, P13-P14. Related: #384 cache-serve (serving shipped off), #622 cache-first-reads, #1227 poll-storm-stale-thread, #2848 cache-miss-at-once (sequencing). Deployment configs are unverified; the code default is the violation. The security part (read-scope funding) needs its own design review and a cold reviewer before code.

Resolution (2026-12-09 close pass): `6e6e771d6a`, `9619777dc2` — the cache off/serve mode is deleted: the copy is always open and always answers, with full backfill (plus fix-forwards). Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
