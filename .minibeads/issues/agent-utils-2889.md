---
title: 'agentctl-lanes-in-wrkslots-box-by-default: agentctl lanes launch inside the wrkslots box by default, with status showing boxed or unboxed'
status: open
priority: 0
issue_type: feature
labels:
- agentctl
- wrkslots
created_at: 2026-12-07T15:50:00-05:00
updated_at: 2026-12-07T15:50:00-05:00
---

# Description

[rhino-preview] A lane launched with `agentctl start --slot` already runs inside the wrkslots box today, but only when the launcher remembers to ask: `--slot` is opt-in, a lane started with a bare `--cwd` into a slot directory runs unboxed with the whole home directory writable, and `agentctl status` does not say which kind of lane it is looking at. The owner asked for the box to be the default for the team, so a sloppy lane's writes stay in its slot and the paths it was given, credentials stay hidden, and an unboxed lane is a visible exception instead of an accident of launch flags.

The box itself exists and is not the work here: `wrkslots run` and `wrkslots shell-command` build the confined view (per-slot slice limits, a fresh `/tmp`, the home directory read-only over a per-slot private layer, `home_shared` paths writable, `home_hidden` credentials masked, the wrkslots control directory read-only, everything else read-only under `protect_system`). What is missing is the launch default, the extra writable paths a working lane needs beyond the slot, and the honest reporting. A boxed lane today cannot write its per-lane scratch directory, cannot book disk space with the host booking tools, and cannot write its handoff file, because those paths sit under the read-only home view; a lane that cannot do its ordinary work will be launched unboxed instead, which defeats the default.

Per-harness reality shapes the default, and the harness support matrix already records it: Muse launches under `userns` isolation with its own shell sandbox disabled because the box is the sandbox, while Claude Code and Codex cannot launch under `userns` (their launchers fail a setuid step the box does not map) and use `root` isolation behind the terminal relay instead. Default-on therefore means a per-harness isolation default, never a silent fall back to unboxed.

# Design

The governing design is `ai_docs/plans/2026-12-07-agentctl-lanes-in-wrkslots-box.md`. In outline:

- **Launch.** `agentctl start` resolves boxing in one order: an explicit `--slot` or `--no-slot` wins, then the launch profile, then the team configuration (`slot_box.by_default` in the project agentctl configuration), then today's opt-in behaviour. With boxing on, the slot is inferred from `--cwd` when the directory lies inside a registered slot and refused by name when it does not, so a boxed launch never guesses. The pane shell is replaced by the `wrkslots shell-command` line exactly as `--slot` does today; the record and the launch spec keep the slot, project, and effective isolation so revive replays the boxed launch. The per-harness isolation default is `userns` for Muse and `root` (the relay) for Claude Code and Codex; a harness with no boxed form, a tmux session, or a missing wrkslots executable refuses the boxed start by name instead of starting unboxed.
- **The writable map.** Home stays read-only except: the slot and its Git directories, the project's blessed outputs, per-slot private directories (`.cache`, `.buck`, the seeded `.claude.json` copy), the agent's own settings and transcripts through `home_shared`, a per-lane scratch directory under the lane scratch root, the handoffs directory, the agentctl registry, the gate admission and local-pass state, and the host disk-line booking intake and claims directories. Credentials stay hidden through `home_hidden` (SSH, cloud, and Git credential files masked), so a direct `git push` from inside the box fails and network Git goes through `herdr-run`, whose pane runs outside the box. The harness install root stays read-only under `protect_system`. The dynamic paths (per-lane scratch, registry, booking directories) are computed by agentctl at launch and passed to `wrkslots shell-command` as per-launch view additions, so no configuration file hard-codes a lane name.
- **Status.** Every record gains a boxed state: `boxed` with the slot and isolation (or `project-box` with its scope), or `unboxed` with the reason (explicit opt-out, headless, remote worker, adopted pane, legacy record). `agentctl status` and `agentctl list` show it in JSON and in the human row, and a live probe verifies the pane process sits in the slot's slice, reporting a recorded-but-unverified box as such instead of claiming it.
- **Gates inside the box.** The boxed environment names the slot slice so the gate wrapper and dagrun nest their scopes inside it instead of escaping to sibling scopes, keeping the slot's limits total and letting a disk-floor stop reach the gate through the slice. Registry-writing wrkslots commands (`heartbeat`, `finish`, `write-handoff`) stay outside the box by design; the lane writes its handoff file into the writable handoffs directory and the coordinator registers it.
- **Trial before default.** One Muse lane and one Claude Code lane do real work boxed (an edit, a gate under a disk booking, a `herdr-run` command, a push to a throwaway local bare remote, a handoff), and every breakage is reported against the writable map. The Codex leg runs only if the trial's Codex lane is approved as an agentctl-launched trial lane; otherwise the shipped recipe states plainly that Codex is untested. The recipe (configuration, launch commands, status check, opt-out, known breakages) is written for the next coordinator to copy.

The follow-on is #2917 team-contained-writes: all agent writes contained to the team's project roots, with managed per-team registries for caches, transcripts, toolchain state, temporary files, and lane scratch, plus a nightly leak report. This issue stops at the box default and its writable map; it does not build those registries.

# Acceptance Criteria

- With the team configuration on, `agentctl start NAME --cwd SLOTDIR` (no `--slot`) launches the lane inside the slot's box, and the lane's first write probe shows the slot, the per-lane scratch directory, and the handoffs directory writable, the primary checkout and the rest of home read-only, and the masked credential paths empty.
- `agentctl start --no-slot` launches unboxed, and `agentctl status` for that lane says `unboxed` with the opt-out as the reason; a boxed lane's status says `boxed` with its slot and isolation, verified against the live pane's slice.
- A Muse lane starts boxed under `userns` isolation, accepts a send, and stops cleanly; a Claude Code lane starts boxed under `root` isolation behind the relay, accepts a send, and stops cleanly. A harness with no boxed form refuses the boxed start by name and starts nothing.
- A boxed lane runs the validation gate to a verdict under a disk booking: the booking starts, the gate runs inside the slot slice, and the booking ends with a measured draw. A disk-floor stop during the gate leaves zero gate processes running.
- A boxed lane pushes its branch to a throwaway local bare remote through `herdr-run`, and the remote shows the new commit; the same push attempted directly inside the box fails on credentials without hanging.
- A boxed lane writes its handoff file, and the coordinator registers it with `write-handoff` from outside the box; the slot shows the handoff.
- Reviving a boxed lane replays the boxed launch (same slot, same isolation), and its status still says `boxed`.
- The trial report lists every breakage found, each either fixed in this issue or named as a known limitation in the recipe; the recipe states whether the Codex leg ran or is untested.
- The harness support matrix boxed-launch row, both user guides, and the agentctl quickstart describe the default, the opt-out, and the status field in the same commit as the code.

# Notes

[rhino-preview] Filed from the owner's P0 ask: lanes boxed by default, a real-work trial on each harness, status that shows boxed or unboxed, and a copyable recipe. The design phase is read-only; implementation follows in slices (launch plumbing, the default and status fields, gate slice nesting, documents), each with the Python and Rust editions kept at parity and the harness support matrix updated in the same commit.

The box is an accident boundary for cooperative agents, not a security boundary: the user bus stays reachable, `root` isolation shares the host process view, and `home_shared` settings and Git hooks written inside the box run later outside it. The design states these limits plainly instead of implying containment it does not provide. #2917 team-contained-writes is the follow-on that narrows what the writable map must include.

[rhino-preview] Trial-run note (2026-12-07): the agentctl Rust test `restore::bind_reads_a_large_status_document_with_stderr_noise` went red once under parallel load with "Text file busy (os error 26)" and passes alone. It matches #2792 test-fake-exe-etxtbsy's mechanism statically (the test writes a fake wrkslots at `rs/agentctl/src/restore.rs:9101`, chmods it at :9109, and product code execs it via `bind_slot_owner(&SystemHost, …)` at :9110; #2792's survey already classifies `restore.rs` as kind B, fix b1). Proposal: add this test to #2792's named tests as the restore.rs kind-B instance that has now gone red in the wild. Until a main control exists (the test red on main under parallel load, or a main run on a STEP), it is recorded here plainly as a REAL RED, not a flake: passes-alone plus a named cause is two of the liaison's three criteria, and the main control is missing.

Bookkeeping note (tracker recovery at d54e275c88): this issue and its design were filed in 9b52799d10 on 2026-12-07, but that lane never landed. Its 24 commits live only on the local branches lane-2889/at-2889-impl and lane-2889/at-2889-design, both at cd54f84fff, and no commit mentioning #2889 is an ancestor of main, so #2917, #2922 and #2933 have been citing a number with no file. The text above is the lane's own, recovered verbatim, and the issue stays open at P0 because the work it describes isn't on main; the trial, the writable map and the recipe are all still owed. Whoever takes it up should start from that branch rather than from scratch, and should expect it to need rebasing, since it forked at 00f829fdc9.
