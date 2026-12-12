---
title: 'agentctl-bind-guard: an agent-run bind refuses when the agent already has an active chat binding'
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

The owner's request, verbatim:

> "Work with agent utils team to make this more robust in the future. I think the bind command when executed by an agent such as you should error if the agent is already bound to a thread and require deleting the existing binding first with a reminder to the agent to only do this if the user has requested it."

What happened on a consumer team's chat bridge on 2026-12-03/05: the owner bound a new thread to an agent, and three minutes later another agent ran `agentctl chat open-thread` against the same agent. A second thread was bound with no warning, moving the conversation off the owner's thread. That agent ended with four active bindings.

On main today, `chat open-thread` binds unconditionally: `open_bound_thread` in `rs/agentctl/src/chat_runtime.rs` posts the root message and then appends the binding, with no check for an existing active binding for the agent. The bridge's own `!@NAME` handling has the same shape per agent (it only suppresses a duplicate binding for the same thread), but that path is the owner's: admission requires a permanent owner sender before any `!` command runs. There is also no command that lists an agent's bindings, and no CLI command that ends one, so an agent cannot check first and cannot carry out the owner's requested two-step flow.

# Design

Fail closed on caller identity. The bind restriction applies to every caller not positively proven to be the owner's own path. Two owner paths are unrestricted:

- The bridge's `!@NAME` handling, proved by the provider sender id against the bridge's permanent owners at admission.
- A CLI caller passing the approve-style terminal proof: stdin and stdout are terminals, stdin is the process's controlling terminal in its foreground group, `AGENTCTL_AGENT` is unset, no coding-agent harness is an ancestor, and no registered agent's pinned harness is an ancestor of the process. This is the fact set the console already requires of the owner at a terminal.

Every other caller is restricted, including a proved agent, an unproved shell, and callers reached through pane runners, `setsid`, or service units. Identity claims never prove anything: the sender header is attribution, not authentication, and `AGENTCTL_AGENT` is taken on trust for display only. The verdict is computed from process and terminal facts behind one function, so the delivery-lag work in #2834 agentctl-idle-lane-delivery-lag can adopt or replace the same proof surface.

Restricted bind paths — `chat open-thread`, the one agent-runnable bind path — refuse with exit 1 when the target agent already has an active binding. The refusal lists each blocking binding (thread id, channel, when it opened, who opened it), prints the exact end command for it, and carries the owner's reminder: end a binding only if the user has asked for that. The guard runs before the root message is posted and re-checks under the bridge state lock, so a refused open posts nothing and writes nothing, and two concurrent opens cannot both pass. A binding blocks when its generation token is the target agent's token or its stored name is the target's name, so a binding stranded under a pre-rename name and a name-reused binding both block.

Supporting commands:

- `agentctl chat bindings <agent>` lists the agent's active bindings read-only (`--all` adds ended ones, `--json` prints schema `agentctl-chat-bindings/v1`). With no bridge named it lists every bridge registered for discovery in the registry. A bindings file it cannot read fails the command naming the path; it never reports "none" from an unreadable file.
- `agentctl chat unbind --bridge-state DIR --thread THREAD` ends exactly one active binding durably, posts an `[agentctl] ` notice in the thread, and records who ended it. Any caller may run it: the safety property is the two explicit steps, the per-thread exactness, the notice the owner sees, and the recorded actor. Its help carries the same reminder as the refusal: end a binding only if the user asked.
- The owner's `!@NAME` acknowledgement lists the agent's other active bindings when it creates a new one, so a second binding is visible to the owner at creation time.

Bindings gain one advisory field, `opened_by` (`owner-bang`, `owner-terminal`, `agent:<name>`, or `unproved-caller`), recorded so the refusal and the listing can say who opened a binding. It is optional with a serde default and the `agentctl-chat-bindings/v1` schema string is unchanged. Older readers ignore it: the binding struct at each pinned older build (92f74222, b57dbf07, fd1ea8dc, all at `rs/agentctl/src/chat_runtime/bang.rs` line 61) carries no `deny_unknown_fields`, so a new document deserializes under every older reader. An older writer rewriting the file drops the field; the guard never reads it, so the loss degrades one listing line to "not recorded" and nothing else. Bindings written before the field list their opener as not recorded.

# Acceptance Criteria

- An agent-run `chat open-thread` against an agent with one active binding exits nonzero, names that binding and the exact `chat unbind` command, and posts no root message and writes no binding. The same command after that binding ends succeeds and binds the new thread.
- A caller passing the owner terminal proof binds without restriction, and a `!@NAME` bind stays unrestricted, with the acknowledgement listing the agent's other active bindings.
- Forged callers land on the restricted side: a forged human sender header in the message text, `AGENTCTL_AGENT` spoofed to any value, `AGENTCTL_AGENT` unset inside a harness tree, and pane-runner, `setsid`, and service-unit shaped callers all refuse exactly as a proved agent does. Tests inject caller facts; no verdict depends on elapsed time.
- `chat bindings` lists active bindings oldest first with thread, opened time, and opener; `--all` adds ended bindings with reasons; an unreadable bindings file exits nonzero naming the path.
- `chat unbind` ends one binding durably with one `[agentctl] ` notice, records the actor, exits nonzero for a thread with no active binding, and later messages in the thread route to the coordinator.
- A legacy bindings document without `opened_by` and a new document with it both deserialize, including under a mirror of the pinned older struct shape.

# Notes

P1, owner-requested. The rename half of the same incident class is #2818 agentctl-rename-binding-guard; the two land as one design because the token check at admission is what makes the rename scan's unchecked-bridge reporting safe.

Cleanup of bindings that already exist is the owner's call: this change ships the listing that makes them visible and the unbind command that ends them, and ends none by itself.

Related: #2744 agentctl-chat-binding-follows-token-not-name proposes the same token-follow choice and a coordinator unbind command; this issue's `chat unbind` is that command, and its token resolution at admission is that issue's follow option. The no-silent-stall notice work in #2744 remains separate, in its own scope.

A grep for the bindings file and record names under `py/` on main returned no matches, so no Python-edition mirror of the binding record appears necessary; that is UNVERIFIED beyond the grep and is rechecked when the change is written.

[spacecraft-preview] Delivered with #2818 agentctl-rename-binding-guard, adapted to what
landed first. #2713 agentctl-chat-one-thread-per-agent means an owner's open already ends
the agent's other direct threads, so the `!@NAME` acknowledgement names the threads this
open replaced rather than other still-active bindings, and a restricted caller is refused
before replacement could displace anything (former generation tokens included). Scoped
`!who` keeps the binding's stored name and token, so a vanished or name-reused thread
answers bound-missing instead of widening to the global chart. Notices are stored with the
interim lead and posted as `[agentctl chat bridge] NOTICE` by the central bang flush.
Python recheck: the Python edition has no chat binding path, but its rename is interactive
core, so the rename guard is mirrored there (see #2818); the chat commands stay Rust-only.
Unverified: no live bridge or registry was touched; tests use scratch state only.

[spacecraft-preview] Review fix: CLI and owner binds hold the registry chat-binding lock
before bridge state and refuse or defer on a rename journal; the dead sweep decides fresh
under both locks and defers on a journal. Unbind ends an exact row with a durable notice.
`chat bindings --json` uses normal token redaction and names unchecked bridges. Agy is a
harness ancestor in both editions, and any `AGENTCLOUD_SESSION_ID` fails the owner proof.

[spacecraft-preview] Delta review fix: the dead-binding sweep tries the registry
`.chat_binding.lock` and then its bridge state lock, and defers to a later owner-loop round
when either is busy, so one bridge's admission batch cannot stop delivery, replies, or
health in the others. Binds and renames still wait for the serialisation they need, and a
deferral is logged once per episode.

[spacecraft-preview] Log-bound fix, superseding the episode sentence above: a sweep
deferral logs at most once per 600-second repeat, however its reason flips among the
registry lock, the bridge state lock, and a rename journal and however many short busy
batches a success separates. The reminder names every reason the standing episode showed,
so a journal behind busy locks is not masked while it stands.
