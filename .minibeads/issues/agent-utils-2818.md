---
title: 'agentctl-rename-binding-guard: rename refuses or moves chat bindings instead of stranding them on the old name'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-05T16:56:02-05:00
updated_at: 2026-12-11T23:36:44-08:00
closed_at: 2026-12-11T23:36:44-08:00
---

# Description

On 2026-12-03/05, on a consumer team's chat bridge, an agent was renamed with `agentctl rename OLD NEW --keep-alias 14d`. The output only warned that chat bindings naming the old name were not changed, in the `external_references` line every rename returns ("wrkslots slots, chat bindings and scheduled prompts that name 'OLD' are not changed by agentctl", `rs/agentctl/src/subagents.rs`). The owner's later messages in the bound thread went to the wrong place, and the owner ended that binding by hand.

The mechanism on main: rename never reads bridge state. A binding stores the agent's name and generation token (`rs/agentctl/src/chat_runtime/bang.rs`), admission stamps both onto each request, and delivery resolves only the stored name — the token is recorded on the request and never checked. After a rename the binding still names the old name, and whatever that name resolves to at delivery time receives the owner's thread messages. The one token-aware reader, the bridge's dead-binding sweep, follows a rename by token only to decide whether the bound generation is still running; it never re-points a live binding.

# Design

`agentctl rename OLD NEW` scans for active chat bindings before it writes its rename journal, across every bridge registered for discovery in the registry plus any bridge named with a repeatable `--bridge-state`. A binding matches when its generation token is the renamed agent's token or its stored name is the old name. A bridge whose bindings cannot be read refuses the rename, naming the path.

- With matched bindings and no flag, rename refuses with exit 1, listing each binding (thread, bridge, opened time, opener) and the two ways through. Nothing is renamed and no journal is written. `--keep-alias` does not waive the refusal: the alias resolves sends only while it lives, and the binding file would strand again at expiry.
- `--move-bindings` carries the bindings to the new name inside the rename journal: the journal records the chosen action and the scanned bridge states as optional keys (the `keep_alias_until` pattern), and completion rewrites each matched binding's stored name, token unchanged, and posts an `[agentctl] ` rename notice in each affected thread. Matching by token and deterministic notice ids make the step idempotent, so a crash-and-rerun finishes the move without posting twice.
- `--end-bindings` ends each matched binding with reason `renamed` and posts an `[agentctl] ` notice in each thread saying later messages go to the coordinator.
- The result reports what happened to bindings, replacing today's blanket warning. Bridges the scan could not check — bridge states not registered for discovery — are listed prominently in the output as unchecked, never folded into a claim that no bindings exist.

In the same change, admission resolves a bound thread by token: the bridge finds the agent whose token or former tokens answer to the binding's stored token and routes to that agent's current name. When the agent holding the stored name is a different generation, the request routes to the coordinator and the dead-binding sweep ends the binding, instead of delivering to whoever now holds the old name. This token check is what makes report-as-unchecked safe for undiscovered bridges, and it also carries a renamed agent's thread correctly for any binding an older build still holds under the old name. The file rewrite stays necessary: older bridges route by name, and `chat bindings` (#2839 agentctl-bind-guard) should report the truth.

Reader skew: the journal's new keys are optional and written only when a binding action was chosen, so a plain rename's journal is byte-identical to today's; the journal parser already ignores keys it does not know (`rs/agentctl/src/subagents.rs`, `RenameJournal::parse`). An older build finishing a new journal would ignore the binding action and complete the rename without the move; the token check at admission covers updated bridges in that window, and rename flags should be used only after the services reading the registry are upgraded. Notice bodies reuse the existing bang-post record unchanged.

# Acceptance Criteria

- Rename of an agent with an active binding refuses, names each affected thread and both flags, and leaves the registry and bindings untouched.
- Rename with `--move-bindings` renames the agent, rewrites each binding to the new name with the same token, posts one `[agentctl] ` notice per thread, and a later owner message in the thread is delivered to the renamed agent.
- Rename with `--end-bindings` ends each binding with reason `renamed`, posts one `[agentctl] ` notice per thread, and a later message in the thread routes to the coordinator.
- A renamed agent's old thread is rerouted or refused by token, never delivered to whoever now holds the old name: with the binding file still naming the old name, admission targets the renamed agent by token; with the old name re-registered under a fresh token, admission does not target the new holder.
- An interrupted rename rerun completes the binding move exactly once: one notice per thread, binding state identical after a second application.
- Rename with no matched bindings succeeds and its output prominently lists any unchecked bridges; a plain rename's journal carries neither new key, and a journal without the new keys still parses.

# Notes

P1, owner-requested, one design with #2839 agentctl-bind-guard (the bind guard, `chat bindings`, and `chat unbind`). The token-at-admission check lands in the same change, not later: it is the condition under which reporting undiscovered bridges as unchecked is safe.

Related: #2744 agentctl-chat-binding-follows-token-not-name covers the successor-carries-the-token stall and picks the same follow-by-token behaviour; #2809 chat-bridge-rename-strands-requests covers listing and retiring the requests such stalls leave behind. This issue covers preventing the strand at rename time.

[spacecraft-preview] Delivered with #2839 agentctl-bind-guard, in both editions for rename:
the Python edition's rename scans, refuses (exit 1), and moves or ends bindings inside the
shared journal with the identical deterministic notices, because rename is differential
lockstep and a Python rename must not strand a Rust bridge's bindings. Matching covers the
current and former generation tokens plus the old name, and a name-only matched binding
moves too. The dead-binding sweep judges by token first, so a renamed agent whose old name
was reused is not unbound by the new holder. Bridges not registered for discovery cannot be
enumerated: the result lists `bridges/` entries discovery could not inspect as unchecked
(also on standard error) and states that unregistered bridges were not checked. Notices
post as `[agentctl chat bridge] NOTICE` through the central flush. Unverified: no live
bridge or registry was touched; tests and the identity differential use scratch state only.

[spacecraft-preview] Review fix, superseding the matching sentence above: a nonempty
generation token is a binding's identity, so rename owns current/former-token rows and
legacy empty-token rows naming OLD, never another generation naming OLD. One registry
`.chat-binding.lock` serialises binds, the dead sweep, and both renames (chat-binding,
then sorted names, identity, queue/pane, then one bridge state lock); a crashed rename's
journal defers binds and sweep endings. Journals carry a chosen action even when empty,
explicit scope, and exact scanned rows; notices are durable on their row, so chained and
crashed renames notice only their own row. Skipped registry/index bridges are unchecked,
and `{}` is corrupt in both editions.

[spacecraft-preview] Delta review fix, superseding the lock name above: the fixed lock is
`.chat_binding.lock` in both editions, because no agent name holds an underscore and
`.chat-binding.lock` is a layout-1 agent's own lifecycle lock, which a rename from or into
that standing agent would have waited on itself for. A rename notice's operation id also
names its journal beside the row and body, so a repeated A-to-B move posts its own notice
while a crash rerun under the same journal keeps one identity.
