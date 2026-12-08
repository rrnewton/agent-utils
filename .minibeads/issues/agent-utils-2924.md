---
title: 'agentctl-live-effort-switch-verified: set effort, ultracode and native goals on running lanes and verify what the harness observes'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T12:55:00+00:00
updated_at: 2026-12-08T12:55:00+00:00
---

# Description

Raised by the owner directly, 2026-12-07: the goal-active marker is what agentctl should check for before it claims delivered or goal set. It was first filed at lower priority from a request to make it easier to automate dynamic switching of effort level. Area: agentctl daemons and tabs. Related: #1216 agentctl-effort-option.

Effort:

1. One command that sets effort and ultracode on a running Claude lane through the harness's own control (the `/effort` UI).
2. It verifies by reading what the harness reports (the pane footer or equivalent) and exits nonzero unless the running state equals the request.
3. `agentctl status` distinguishes recorded effort from observed running effort, and never labels a recorded value "effective" until it is observed.
4. Profiles can carry ultracode on or off for new lanes.

Trigger: `set-effort NAME max` recorded max, restart returned exit code 75, and status showed effective effort max while the harness ran xhigh.

Native goal, same class: on Claude lanes `agentctl goal` returns "delivery: delivered" but only sends the text as a message, with no native `/goal`. It must type the harness's own `/goal` and verify the pane shows "Goal set" and "/goal active", or refuse clearly ("native goal unsupported for this harness"). It must never report success on mere delivery.

Check the harness support matrix. This lands on a normal, path-selected gate, not a focused land. Provide an owner-visible note when it lands.

# Acceptance Criteria

- For a Claude lane, `agentctl goal` types `/goal`, then reads the pane and requires both the `Goal set: <text>` echo and the footer marker `◎ /goal active` before exit 0. Otherwise it exits nonzero naming what it saw.
- `agentctl status` shows goal state only as observed in the pane.
- set-effort is verified the same way: observed footer effort and ultracode, not recorded intent, and it exits nonzero unless the running state equals the request.
- `agentctl status` distinguishes recorded effort from observed running effort, and no recorded value is labelled effective until observed.
- Profiles can carry ultracode on or off for new lanes, and a test covers the named behaviour.
- An unsupported native goal is refused clearly, never reported as success on mere delivery.
- The harness support matrix is checked, the change lands on a normal path-selected gate, and an owner-visible note is provided when it lands.
