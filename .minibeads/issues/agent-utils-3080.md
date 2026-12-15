---
title: 'farmd-unit-startlimit: StartLimitIntervalSec sits in [Service], so systemd ignores the printed restart brake'
status: open
priority: 2
issue_type: bug
labels:
- farmd
created_at: 2026-12-15T07:45:31+00:00
updated_at: 2026-12-15T08:17:20+00:00
---

# Description

[spacecraft-preview] The three units `farmd unit-templates` prints put
their start-limit keys in `[Service]`, where the interval key does not
exist, so the restart brake the runbook promises is not the one systemd
applies. A worker refusing at startup — as in
#3079 farmd-doctor-state-permissions — restarts every two seconds
indefinitely instead of staying failed after ten starts in a minute.
Under #3008 job-farm-prototype. The number was verified free before
filing (no 3080 file or reference in this tree or on current main,
below the 3200 block; assembly may renumber it beside parallel lanes).

Verified in code at main (`0effcbfcb`). All three templates are one
printed string in `unit_templates`: the server carries
`StartLimitIntervalSec=60` and `StartLimitBurst=10` under `[Service]`
(`rs/farmd/src/cli.rs:771`, `rs/farmd/src/cli.rs:776`), the tunnel
`StartLimitIntervalSec=0` under `[Service]`
(`rs/farmd/src/cli.rs:785`, `rs/farmd/src/cli.rs:790`), and the worker
`StartLimitIntervalSec=60` and `StartLimitBurst=10` under `[Service]`
(`rs/farmd/src/cli.rs:799`, `rs/farmd/src/cli.rs:804`). The runbook then
states the intent as fact: the tunnel restarts "with no start limit"
and the server and worker restart "at most 10 starts in 60 s, then stay
failed" (`common/docs/farmd/OPERATIONS.md:158`).

One correction to the first report of this bug: not both keys are
ignored. `StartLimitIntervalSec=` and `StartLimitBurst=` are `[Unit]`
directives (`systemd.unit(5)`; `systemd.service(5)` only points there),
but `[Service]` still accepts the legacy `StartLimitBurst=` (and the old
`StartLimitInterval=` spelling) without complaint. Measured with
`systemd-analyze verify` on a scratch unit carrying the template's
lines, systemd 262 answered exactly one warning —
`Unknown key 'StartLimitIntervalSec' in section [Service], ignoring` —
and none for the burst, and none at all with both keys in `[Unit]`. So
the effective policy is burst 10 over the manager's default interval
(10 s unless the site changed `DefaultStartLimitIntervalSec=`), and at
`RestartSec=2` ten starts span at least 18 s: the brake cannot trip on
restart cadence alone, however long the loop runs. The tunnel's `=0` is
likewise ignored rather than disabling anything; its default limit
(5 in 10 s) is equally unreachable at `RestartSec=5`, so the tunnel
happens to behave as documented for the wrong reason, and a site
manager default could change that without anyone editing the unit.

Nothing caught it because the template tests are substring checks:
one asserts the output contains `Restart=on-failure` among other
fragments (`rs/farmd/tests/governor.rs:738`), the other a quoted socket
parent and SSH host (`rs/farmd/tests/governor.rs:1087`). A key in the
wrong section contains exactly the same substring as a key in the right
one.

# Design

Move both keys, in all three units, to `[Unit]` — the burst too, even
though the legacy `[Service]` spelling is accepted today: the documented
home is the one place a reader, a future systemd, and the structural
test below all agree on, and interval and burst should never be read
apart. Values do not change; whether 10-in-60 and an unlimited tunnel
are the right policies is a separate argument this issue does not
reopen. The operations paragraph needs no new claim once the templates
are fixed — it already describes the intended policy — but it should be
re-read against the printed units in the same change, and the changelog
must tell operators that already-installed units keep the ignored keys
until re-rendered and reloaded (`systemctl --user daemon-reload`), since
farmd installs and updates no unit itself.

The test becomes structural, not another substring: split the printed
output into its three units and their sections, and assert per unit
that `StartLimitIntervalSec` (and `StartLimitBurst` where present) is in
`[Unit]` with its intended value and that no `StartLimit` key appears in
`[Service]`. That runs hermetically, with no systemd on the test host;
`systemd-analyze verify` stays a manual check the fixer can paste, not a
suite dependency.

# Acceptance Criteria

- All three printed units carry their start-limit keys in `[Unit]` at
  the current values (server and worker 60 s / burst 10, tunnel 0), and
  no `StartLimit` key remains in any `[Service]` section.
- A structural test parses units and sections and pins the above per
  unit; it fails on the template as printed at `0effcbfcb`.
- `systemd-analyze verify` on the rendered units shows no unknown-key
  warning for them, recorded in the change (manual evidence, not a
  suite requirement).
- The operations restart-policy paragraph is re-read against the fixed
  templates and still true word for word, and the changelog names the
  re-render-and-reload step for installed units.
- Patch version bump and changelog line per `rs/farmd/AGENTS.md`.

# Notes

## Implementation note (2026-12-15, unrun)

[spacecraft-preview] Implemented in farmd 0.10.1, with #3078
farmd-credential-location and #3079 farmd-doctor-state-permissions;
left open because no test, build, or gate was run. Both keys moved to
`[Unit]` in all three units at the same values (server and worker
`StartLimitIntervalSec=60` / `StartLimitBurst=10`, tunnel
`StartLimitIntervalSec=0`, no burst); no `StartLimit` key remains in
any `[Service]`. The unrun structural test
`unit_templates_start_limits_in_unit_and_token_in_state` parses the
printed output into units, sections, and keys and pins the above per
unit, so the template as printed before this change fails it on
section alone. The operations restart paragraph was re-read: its
policy claims were already the intended ones and are now true of the
printed units, and it and the changelog name the re-render plus
`systemctl --user daemon-reload` step for installed units.

Manual evidence, with its limit named: no binary was built, so the
three units were extracted from the template string in
`rs/farmd/src/cli.rs` with placeholders substituted by existing
paths, and `systemd-analyze verify --user` (systemd 262) exited 0
with no unknown-key or any other warning for the farmd units
(unrelated ambient user-unit warnings on that host omitted). That is
the template text verified, not the binary's printed output, and no
unit was installed or started; whether a real refusing worker now
stays failed after ten starts is unproven until a standing trial.
