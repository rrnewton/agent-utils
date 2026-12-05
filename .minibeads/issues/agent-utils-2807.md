---
title: 'agentctl-tabs-orphan-closes-live-seats: tabs --dry-run proposed closing two live agent tabs and panes in another workspace'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- watch
- herdr
created_at: 2026-12-04T23:55:00-05:00
updated_at: 2026-12-05T06:25:00-05:00
closed_at: 2026-12-05T06:25:00-05:00
---

# Description

[claude-opus-5-5] On 2026-12-04 a neighbouring team's lead ran `agentctl tabs --dry-run` on their registry during an hourly pass. Nothing was applied.

- The census came back truncated (`census_truncated: true`).
- The plan proposed `CloseTab` ("orphan tab, no live pane") for two LIVE review-seat tabs. Both were registered, working, and had one live pane each.
- It also proposed `ClosePane` for three shells in a Herdr workspace outside the registry's own workspace.
- Had `--apply` run, it would have killed two live agents and touched another workspace.

`tabs::plan` is one planner with several entry points:
- `agentctl tabs` (the listing);
- `tabs --apply`, the hygiene pass at the end of `restore`, and the `agentctl watch` daemon (all through `restore::hygiene_pass`).

Closes are on by default (`tab_hygiene`, `close_bare_shells`). The defects, all on main:

- **Orphan from negative evidence.** A tab is an orphan when it is in the tab order and the census `pane list` shows no pane in it.
  - No record's `tab_id` is consulted, and no `pane get` is done for a record's pane.
  - The census's completeness never reaches the planner. The truncation flag is only reported, and unreadable records are dropped silently.
  - The apply re-check for an orphan reads the same `pane list` that missed the pane.
- **No ClosePane re-check.** ClosePane has no close-time re-check at all.
- **No workspace confinement.** The "managed" set is any workspace holding a verified claim, a viewer claim, or a duplicate label. A viewer claim and a duplicate can each be made by a cwd match alone.
- **Unproven stale-tail viewer close.** The planner closes a headless tail record's viewer tab whenever that tab shows any pane. Tab ids are recycled after a reboot, so this can close a live seat now holding the old id. It skips the proof that `ensure_headless_viewer_with_close` runs.
- **`ensure` trusts the pane list.** `ensure_headless_viewer_with_close` proves "one pane" from the same `pane list` that can miss a pane.
- **Restore's tidy acts in any workspace.** On every non-dry-run restore, it closes any unclaimed idle shell whose tab label equals a resumed lane's name, in any workspace. It checks no cwd, composer or workspace, and `tab_hygiene=false` does not gate it.
- **Restore's viewer recreate ignores `close_bare_shells`.** It reaches `ensure` with closing always allowed.

# Design

**Own workspace.**
- The registry's `workspace` policy label (profiles.json) must resolve to exactly one Herdr workspace, and that workspace must hold at least one verified claim of ours (a record's pane or viewer claim, verified by workspace or terminal; never by cwd).
- With no policy, a label matching zero or two workspaces, no verified claim, or a disagreement with the designated coordinator's verified workspace, there is a listing only: no actions, and the reason is reported.
- Every action stays inside the own workspace: ClosePane, CloseTab, RenameTab, tab moves and viewer creation. Nothing outside it is managed or probed. Its rows read `keep (outside the registry's workspace)`.
- A viewer claim no longer verifies on a cwd match alone.

**Foreign duplicates are reported, never acted on.**
- A pane outside the own workspace whose tab label is a registered agent's name and whose cwd is related to that agent's cwd is listed under `outside_findings` in the `tabs` output.
- In the watch health file it is an `ok: true` hygiene finding row carrying a `duplicate` object.
- Watch sends the coordinator ONE notice the first time each duplicate is seen. The notifier is gated like `alert()` (the notify duty, check-only mode), and each notice has its own message id.
  - The dedupe is kept in the health file's existing `alerted` map, under a `duplicate-notice:` key prefix. A key is recorded only after a successful send.
  - A key is removed only when a successful read no longer shows the duplicate: that workspace's own reads, or the global pane list lacking its pane.
  - No repeats while a duplicate persists, and none across a watch restart.
- The one-shot `tabs --apply` and restore-end passes only list duplicates.
- A daily report can read these findings from the health file.

**Complete census or no closes.** The census reads the own workspace (a scoped `pane list`, cross-checked against the global one). It is incomplete, and proposes no ClosePane or CloseTab, when any of these happens:
- the registered names or any record cannot be read;
- the probe budget runs out;
- the scoped read fails, or the scoped and global pane lists disagree;
- the CLI tab list fails, or it disagrees with the socket tab list;
- a census `pane get` fails;
- any registered record's pane is absent from the census and its `pane get` answers anything other than found-with-a-tab or `pane_not_found`. This applies whatever the record's workspace or tab fields say, and these reads count against the budget.

Each incomplete pass writes a finding naming the reasons. The census budget and probe rotation are injectable, so tests use no wall clock.

**Orphan proof.** A tab T closes only if every one of these holds:
- T is listed in the own workspace, and the census is complete.
- No pane in T appears in any pane-list read.
- A registered record names T as its seat tab, and every record naming T, or whose pane resolves to T, answers `pane_not_found`.
- No record names T as a viewer.
- T has aged past the grace period.
- A fresh `tab get T` reports `pane_count: 0`, no `agent_status`, and the own workspace. A missing field or an error blocks the close.

A tab that no record of ours names is reported, not closed.

**Close-time re-checks.** These run right before each action, from sources other than the census pane list. Stable reads come first and volatile reads last.
- ClosePane: reload the registry, so no record names the pane; a fresh `pane get` (own workspace, same tab and terminal); a fresh idle-shell proof; an empty composer on a fresh screen read.
- CloseTab: reload the registry and apply the record rules again; a fresh scoped pane list; the tab still listed; a fresh `tab get` as the last read.
- RenameTab: reload the registry, and no other record names the tab or its pane. A viewer-tab rename also needs the pane to run `agentctl tail|console NAME`; a bare idle shell no longer counts.
- A failed registry reload blocks the action.
- A target that fails is skipped with a finding.
- Hygiene refuses every close through a client that snapshots reads.
- Herdr has no conditional close: a pane created between the last read and the close call dies with it. This residual window is documented.

**Viewer replacement.**
- The planner no longer closes a stale tail viewer itself. It emits only viewer creation in the own workspace.
- Its closing is allowed only with `close_bare_shells`, when the recorded viewer tab is in the own workspace, and on a non-snapshotting client.
- Inside `ensure_headless_viewer_inner`, before closing the recorded viewer tab:
  - the registry is reloaded, and no other record may name the tab or its pane (a failed reload means no close);
  - a fresh `pane get` of the proven pane must show it still in that tab;
  - the last read, `tab get`, must report `pane_count: 1`, no `agent_status`, and the workspace `ensure` was given.
  This covers every caller: start, the headless wrapper's tick, restore's viewer recreate and hygiene.
- The in-place viewer recreate does the same registry check before typing into the recorded pane.
- Restore's viewer recreate passes `close_bare_shells` (with the `tab_hygiene` duty) as its closing permission, so the stopgap switch covers every close path.

**Restore's tidy.**
- Its renames and closes run only with the `tab_hygiene` duty on, and its closes also need `close_bare_shells`.
- It is confined to the own workspace and reads only the scoped pane list.
- It does nothing if any record cannot be read.
- A duplicate needs the label AND a related cwd.
- Each close gets the ClosePane re-check above.
- The "no record names it" check also keeps a duplicate shell that shares the resumed lane's own tab.
- `report["tidy"]` stays an array. A skip or refusal is a row in it with `action` `skipped` or `kept` and a `reason`.

**Persisted formats: none change.**
- `tab-hygiene.json` stays `agentctl-tab-hygiene/v1`.
- The health file keeps its schema and keys. It gains only finding rows and `alerted` entries, which older readers treat as inert.
- Records are only read.
- New keys appear only in the `tabs` output: `own_workspace`, `census_complete`, `census_incomplete`, `outside_findings`.

**New `ManagedApi` methods, all with fail-closed defaults:**
- `tab_info`, which parses `tab get`;
- `panes_in_workspace`;
- `snapshots_reads`.

# Acceptance Criteria

All tests are deterministic: backend fakes, injected clocks, an injected census budget and rotation, and no sleeps. Each case below is red on main. The red commit carries only tests and seams, with no behaviour change.

- **Truncated census:** it proposes and applies no ClosePane or CloseTab, and the listing names the reason.
- **Live seat missed by every pane list:** a registered seat whose pane every pane list misses, with its record's pane found, is never closed, in the listing or in apply. The same holds when the record has no `tab_id`. When its `pane get` answers neither found nor `pane_not_found`, no orphan closes at all.
- **Tab with no record:** a tab that no record names, missed by every pane list, whose `tab get` reports a pane and an agent status, is never closed.
- **Legacy record:** a record with no workspace or tab fields whose live pane sits in a tab a dead record names keeps that tab open.
- **Another workspace:** nothing is closed, renamed or moved there, in the listing or in apply, including a workspace "managed" only by a cwd-matched viewer claim. A duplicate there is reported in the listing and in the watch health file. The former second-workspace duplicate test is inverted to "reported, not acted on".
- **A target that changes between plan and act is skipped:**
  - a ClosePane whose pane gained a process, gained a record, or moved workspace;
  - a CloseTab whose record pane came back, whose tab gained a record, or whose `tab get` shows a pane or an agent status.
- **Recycled viewer id:** a viewer tab id now holding a live seat is never closed.
- **`ensure` with a missed pane:** an agent-labelled viewer tab whose pane list shows one pane while `tab get` reports two is not closed by `ensure`. Neither is one with an agent status, another workspace, an error, a missing field, or another record naming the tab.
- **No rename of a bare shell:** a recycled viewer tab holding an idle shell is not renamed.
- **Restore's viewer recreate** does not close with `close_bare_shells` off.
- **Restore's tidy never closes:**
  - a matching idle shell in a FOREIGN workspace;
  - a shell with composer text;
  - a shell a record claims;
  - any shell while `tab_hygiene` is off.
- **Resolving the own workspace:**
  - zero or two matching workspaces, no policy, no verified claim, or a disagreement with the coordinator each mean no action, with the reason reported;
  - one test per incompleteness reason.
- **Duplicate notices:** one per duplicate. None while it persists or across a restart. A failed send is retried. A notice is sent again after the key is removed. Each notice has its own message id. Nothing is sent with the notify duty off.

# Notes

- Reported 2026-12-04 by a neighbouring team's lead, on a snapshot older than #2741. Nothing was applied.
- Until this lands, the affected registries carry `duties.tab_hygiene=false`.
- The likely trigger: on that snapshot the listing read the tab order after a census of 60 s or more, and assumed every orphan's grace had elapsed. This is not verified. The fix does not depend on the mechanism.
- Herdr's `tab get` reports `pane_count`, `agent_status` and `workspace_id`, checked with one read-only call on the implementing lane's own tab.
- Related:
  - #1918 (closed): a tab created during the census was closed as an orphan.
  - #1793 (open, narrowed here): workspace cultivation.
  - #2741 (closed): dry-run wording.
  - #1973 and #2214: viewer ensure and recreate.
- Python edition: no hygiene logic; Rust only.

## Resolution

[claude-opus-5-5, cl-tabsafe] Closed 2026-12-05. Landed on main as 8a78d1b7c (the red tests and seams) and 6390a464e (the fix) with `land-main --replay-base 8ab211885`, from the gated 23ecda524. The landed diff is byte-identical to the gated diff (8ab211885..23ecda524). Rust agentctl only: 8 files under rs/agentctl plus py/agentctl/USER_GUIDE.md.

- Gate run 1796467594941853928-4017809f: 66 steps, no incomplete or known-red step. Every agentctl step passed.
- One step failed: `repository.check.wrkslots-debug-test`. Its 1200 s CPU budget cut it while 260 tests had passed and 0 had failed. That is #2811, in a component this change does not touch. The landing used a step waiver for it (the liaison, 2026-12-05).
- Every acceptance case has a test that is red on main, with one exception: the no-rename case (`a_bare_shell_in_a_viewer_tab_is_neither_renamed_nor_closed`) passes on main. On main the cwd-matched viewer pane counts as claimed and is never probed. The test stays as a regression test for the path without the cwd claim.
- The pure planner tests call new API, so they are fix-only.
- Residuals:
  - When the plan-time `pane get` reports no terminal, the close-time terminal comparison is skipped (fail open). This holds for hygiene and for restore's tidy. The tab, workspace, idle-shell, composer and record checks still apply. Follow-up #2823: fail closed, skipping the close and reporting it.
  - A re-check narrows the window between the last read and the close, but cannot remove it. Herdr has no conditional close.
  - The duplicate notifier's send-error branch (no key recorded, so the next pass retries) is correct by reading. It is tested only with a coordinator that cannot hear.
  - The tidy's rename branch carries the plan-time terminal but does not compare it. A rename is not destructive.
- Live: the fix takes effect with the next services turnover. The stopgap `duties.tab_hygiene=false` in the affected registries is removed in a separate step.
