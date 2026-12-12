---
title: 'agentctl-headless-viewer-heal: watch and repair recreate a headless agent''s dead console viewer and report it'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- watch
- headless
created_at: 2026-12-04T14:03:11-05:00
updated_at: 2026-12-12T07:26:37-08:00
---

# Description

A running headless agent's recorded viewer tab fell back to a bare shell: the tab existed, but its pane no longer ran `agentctl console NAME`. Nothing healed or reported it. The watch's tab hygiene counted the viewer as alive because the recorded tab id was present, so it took no action and emitted no finding. The proof that a viewer is live (#2214: the pane provably runs `agentctl console NAME` or `agentctl tail NAME --follow` for this registry, an idle shell is dead, an unreadable or just-created pane is unproven) ran only inside `restore`. `agentctl repair NAME` refused the record ("repair requires a persistent turn-runner session") because headless records use the `harness-wrapper` adapter, not `turn-runner`, although its help says it recreates the terminal presentation of a live headless runner. The only fix was to type `agentctl console NAME` into the pane by hand.

# Design

- The watch's hygiene pass proves every running headless record's recorded viewer with the #2214 proof. A proven-dead viewer is recreated there: the console is typed into the recorded tab's own idle pane when that pane is ours and alone, otherwise a fresh console tab is created and recorded through the existing ensure path. A just-created or unproven pane is never touched, and another agent's viewer is never closed.
- Each pass emits a `headless_viewer` finding per affected agent: `recreated` (healthy, with the dead reason it healed), `dead` (report-only passes), or `failed` (with the reason), carrying the per-agent viewer row. A live viewer emits no finding. An unproven viewer emits a could-not-check row that never alerts. The coordinator alert therefore names a dead or failed viewer, and a `--once` pass fails on it.
- The viewer report runs even when no repair may happen: under `--check-only`, and when the tab-hygiene duty is off, the pass reports a dead viewer report-only and writes nothing to Herdr.
- The tab planner counts a viewer as alive only when its recorded tab holds a pane that is not an idle shell, so a bare-shell viewer yields a viewer-creation action instead of silence. The pane census probes a viewer-claimed pane's idle-shell state inside its existing census budget; a viewer pane the budget never reaches stays unproven, so nothing is typed into it and no dead alert is raised for it.
- The hygiene pass never heals one agent twice in a pass: the viewer proof path heals agents that name a viewer tab, and the planner's viewer-creation action keeps the ensure path only for agents that name none, with its failures reported as findings instead of discarded.
- `agentctl repair NAME` on a headless `harness-wrapper` record recreates that agent's viewer and reports `live` or `recreated`; a record naming no viewer tab refuses naming that, and an unproven viewer refuses with the proof's reason and is left untouched. The turn-runner path is unchanged, and the command's help names what repair does for each record kind.
- The user guide states who keeps each Herdr invariant: tab order and closing proven bare shells, headless console viewers, and cloud `agentterm` viewers.

# Acceptance Criteria

- Test, shown failing on the pre-fix tree: a running headless agent whose recorded viewer pane is an idle shell gets exactly one console command typed into that same pane by one watch pass, plus a `headless_viewer` finding reporting `recreated`; no tab is closed and the record still names the same tab.
- Test: the same viewer under `--check-only`, and with the tab-hygiene duty off, produces a `dead` finding and no typed command.
- Test: a viewer pane the census budget never probed stays unproven: no typed command and no failing finding.
- Test: a viewer provably running the agent's console produces no finding and no Herdr writes.
- Test: `agentctl repair` on a headless record recreates a dead viewer, returns `live` for a live one without typing, and never answers with the turn-runner refusal.
- Test: the tab planner no longer counts an idle-shell viewer pane as alive, and still counts a non-idle viewer pane as alive.
- No harness process is started or restarted by any of this; the console is a client of the running session.

# Notes

Related: #2214 (restore proves and recreates headless viewers), #1973 (the headless start path ensures the console tab), #1971 (scheduled tab hygiene), #1879 (console is the paved view). Cloud `agentterm -s` viewer panes for cloud records are the follow-up #2793; today only a manual viewer command is printed for them.

Settled while implementing: healing is watch-only among hygiene passes, so a timer-only registry's dead viewer stays unhealed by its timer pass until `repair`, `restore`, the wrapper, or a watch pass; a pin reports a dead viewer without healing it; a duty-off dead viewer alerts through the ordinary hourly dedupe and check-only never alerts; an unproven viewer is never a failing finding or an alert, although a `--once` pass still exits 1 because not every check passed; and Python refuses the harness-wrapper repair class by name as Rust-only.

[spacecraft-preview] Bookkeeping, 2026-12-12: implemented in this stack, but left open pending the green gate. The first acceptance criterion asks for its test shown failing on the pre-fix tree, and no pre-fix evidence is recorded in this issue or in the delivering commit bodies, so closure waits for that evidence to be recorded alongside the green gate rather than being claimed here.
