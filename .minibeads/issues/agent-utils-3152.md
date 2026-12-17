---
title: 'wrkslots-redact-uid-by-default: keep the numeric user id out of status, doctor, and refusal output'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-17T05:59:52Z
updated_at: 2026-12-17T05:59:52Z
---

# Description

[galaxy mu-review61] The default JSON from `wrkslots status --format json`
isn't safe to paste into an issue, a post, or a shared log. Every active
row carries exact cgroup paths, and a process under the systemd user
manager embeds the account's numeric user id twice in each one:
`/user.slice/user-<uid>.slice/user@<uid>.service/...`. A numeric user id
isn't a credential, and it's no secret to anyone on the machine, but
status output travels a long way from the machine that produced it. The
doctor code already says consumers relay finding details into posts
(#2466 wrkslots-owner-live-stale), so the default rendering shouldn't carry the
number at all.

I checked this in code at `0ba951b4` rather than running status against a
live registry, because a live capture would put the very number in a
transcript. Both editions expose the same fields, and neither one redacts
anything on the way out.

The Python edition builds its row in `_status_record`
(`py/wrkslots/cli.py`), and that row starts life as `_record_to_obj(record)`,
which is the state serializer itself rather than a display form. So
`owner.cgroup_path` and `coordinator_lease.cgroup_path` ride along through
`_identity_to_obj`, `task_scope.cgroup_path` rides along through
`_task_scope_to_obj`, and any unknown field the record carried is copied
verbatim. `_owner_release_obj` adds `owner_release.owner.cgroup_path` when
a release exists, and `_live_owner_process` reads `/proc/<pid>/cgroup`
fresh for `owner_process.cgroup` when the owner is live past its heartbeat.
The text form prints that last one too. Doctor's quick and full JSON reuse
the same rows under `active`, and its live-owner finding embeds the cgroup
in prose.

The Rust edition reaches the same place by a shorter route.
`status_records_with_live_owned` in `rs/wrkslotsd/src/status_state.rs`
clones the stored record whole, then inserts the diagnosis fields and
`live_owner_process` beside them. `status`, the internal `parse-status`
reader, and doctor's `active` rows in `rs/wrkslotsd/src/doctor_state.rs`
all print that clone, and the Rust live-owner finding and text status line
embed the cgroup in prose just as Python does.

Status isn't the only surface, either. A journal report's `reason` in the
Python edition can name an actor cgroup, and that reason lands in both
`interrupted_journals` and a doctor finding. Refusals in both editions
interpolate exact paths: the task-scope manager check, the live-process-
in-recorded-owner-cgroup refusal, the user-manager control group that
isn't visible, unreadable member lists, transfer's control-group notes,
and the scoped validate decision's owner cgroup, among others. An OS error
interpolated into a refusal can carry `/run/user/<uid>/...` or a
`/sys/fs/cgroup/user.slice/user-<uid>.slice/...` path even where wrkslots
never formatted the number itself. A few messages print a bare numeric id
instead, such as the validation-exclusion candidate's uid and gid and the
sandbox launcher spec directory's owner.

# Design

Mask at the display boundary, and keep stored state exact. That boundary
matters more than the mask itself: `_identity_to_obj`, `_record_to_obj`,
and their Rust counterparts also write events, journals, and digests, and
the cgroup path is part of the process-generation identity proof, so a
redactor inside the state serializer would corrupt comparisons and
history. The display copy gets the mask; the record wrkslots reasons
about doesn't.

- Keep every key, and replace only the number:
  `/user.slice/user-<uid>.slice/user@<uid>.service/<slot slice>/<scope>`.
  The manager placement, the slot's own slice, and the scope unit are what
  make the path diagnostic, and all of them survive, beside the PID, start
  ticks, boot and host ids, heartbeat, and liveness verdict the row
  already carries. Omitting the fields would throw that away and break
  every reader that expects the keys.
- Match the shapes, not the caller's own id. A record read with
  `--all-machines`, a released owner, or a row written by another account
  can carry somebody else's number, so replacing `getuid()` alone leaves
  those in place. Anchor the patterns to whole components
  (`user-<digits>.slice`, `user@<digits>.service`, `/run/user/<digits>/`)
  so slot names, unit names, PIDs, and generations that merely contain
  digits aren't touched.
- Apply the redactor to the whole display row and to message text, not to
  a list of known fields. Both editions copy stored fields they don't
  understand, so a field list is a promise the next schema addition
  breaks. Recursive redaction of the rendered row, plus one shared helper
  for refusals, findings, journal reasons, and notices in each edition,
  covers unknown fields and interpolated OS errors in the same move.
- Give exact paths an explicit ask. `--show-cgroup-paths` on `status` and
  `doctor`, in the spirit of agentctl's `--show-tokens`
  (#2743 agentctl-redact-tokens-by-default), prints the stored paths
  verbatim in text and JSON for someone debugging on the machine itself.
  The internal `parse-status` reader stays redacted, since its output is
  exactly the kind that ends up in a log. Refusals elsewhere don't grow a
  flag; where a bare id isn't needed, say it relatively ("owned by
  another user", "owned by this user"), which is what the reader wanted to
  know anyway.
- Name the exceptions instead of leaving them implied. Active state,
  events, and journals keep exact identities. The liveness authority still
  receives `WRKSLOTS_OWNER_CGROUP` exact, because that's functional input
  to a configured command rather than output, but wrkslots never echoes it.
  The frozen-release journal's `operator.uid` is schema, while the
  human-readable salvage note beside it doesn't need the number when it
  already names the user and coordinator PID.

One compatibility cost is real, and the changelog should say so plainly. A
consumer that feeds a default `cgroup_path` back into `/sys/fs/cgroup`
won't find the directory any more. I found no in-tree consumer that parses
the path out of status — wrkviz, agentctl, the docs, and the skill don't
read it — but an out-of-tree one has `--show-cgroup-paths` as its
deliberate route, and the user guide and help should point at it.

# Acceptance Criteria

- [ ] A fixture record whose paths carry a distinctive fake user id
  (say 424242, never a real one) prints that number nowhere in default
  output: `status` JSON, human, partial-scan, and `--all-machines` forms,
  doctor's quick and full JSON with its findings, Rust `parse-status`,
  interrupted-journal reasons, and the refusals the inventory finds. Both
  editions get the case, and the cross differential keeps them identical.
- [ ] The fixture covers `owner`, `coordinator_lease`, `task_scope`,
  `owner_release.owner`, a live `owner_process`, an unknown stored field
  holding a cgroup path, a record from another account whose id isn't the
  caller's, and an OS error naming `/run/user/<uid>/...`. Slot names and
  unit names containing digits come through unchanged.
- [ ] The masked row is still useful: the keys don't move, the manager,
  slice, and scope components stay readable, and PID, heartbeat, and
  liveness evidence are untouched. `--show-cgroup-paths` prints the exact
  stored paths in text and JSON, and only where the flag is given.
- [ ] Nothing wrkslots stores or compares changes. State, event, and
  journal bytes and digests for the fixture are the same before and after,
  identity proofs still judge exact paths, and the liveness authority
  still receives the exact `WRKSLOTS_OWNER_CGROUP`.
- [ ] No numeric user id reaches stdout, stderr, findings, notices, or
  logs by default. The change carries a short inventory classifying each
  surface it found as display, state, or functional input, so a reviewer
  can see what was deliberately left exact and why.
- [ ] Help, the wrkslots user guide, and both editions' changelogs agree,
  including the consumer note above and the version bump the change earns.
  Existing status and doctor tests
  (`py/wrkslots/tests/test_status_cli_rust.py`,
  `test_status_state_rust.py`, `test_doctor_state_rust.py`,
  `test_owner_live_display.py`, `test_doctor_quick.py`) carry the new
  cases or name where they went.

# Notes

Filed light while a gate owned the machine, so the evidence is code
reading at `0ba951b4` only: no live status capture, no build, and no test
run. The implementing lane should confirm the refusal inventory against
its own base, since messages move between the editions as parity work
lands.
