---
title: 'timeout-handler-fileno: a test hanging under system capture loses its timeout to UnsupportedOperation'
status: open
priority: 1
issue_type: bug
assignee: mu-validate
labels:
- validate
created_at: 2026-12-29T03:53:36+00:00
updated_at: 2026-12-29T03:53:36+00:00
---

# Description

[galaxy-preview mu-validate] The per-test timeout handler in
`scripts/run_pytest_shard.py` dumps every thread before it raises, which is
the whole value of bounding a hang rather than just ending it. It dumped
through `sys.stderr`, though, and `faulthandler` needs a descriptor.
System capture hasn't got one, so the handler itself raised
`io.UnsupportedOperation: fileno` and the failure lost both the timeout's
name and the stack.

I reproduced that on main (`7618b95725`) rather than inferring it. A test
hanging under `capsys` fails with `UnsupportedOperation` at line 369 even
under the default fd capture, and any hang does the same under
`--capture=sys`. Fd capture and `capfd` work, because pytest redirects
descriptor 2 itself and the replacement stream still has one, which is why
the existing self-test never saw this: it hangs a plain test under the
default capture, the one shape that can't hit the defect.

The consequence isn't a shard that hangs forever, since the handler's own
exception still ends the test. It's a red that misnames itself. A gate
reader gets a fileno error in the sharder instead of a named test exceeding
its bound with the stack that says where, so the hang looks like validation
tooling breaking and the evidence needed to fix the test isn't there.

# Design

`_dump_hang_traceback` tries the real stderr first, then the current one,
and lets every failure fall through to the raise. The order matters twice.
Real stderr still lands in fd capture, because descriptor 2 is what pytest
redirected, so the dump keeps arriving where readers already look for it;
and a dump that can't run at all — no real stderr, a closed descriptor —
mustn't replace the timeout, since naming the hang is worth more than the
stack.

The self-test now hangs a test under `capsys` in its ordinary run and runs
the plain hang again under `--capture=sys`. Both assert the named timeout,
a thread dump, and no `UnsupportedOperation`, because asserting the
exception alone would pass with the stack quietly dropped.

One limit stays. Under `tee-sys` the dump goes to the real stderr rather
than through the tee, so a parent capturing the process still sees it while
pytest's own captured-output section may not repeat it. That's the right
trade for a hang, and it's worth saying plainly rather than implying the
dump lands in every section.

# Acceptance Criteria

- A test hanging under `capsys`, and one hanging under `--capture=sys`,
  each fail as a named per-test timeout with a thread dump.
- A missing or unusable stderr still raises the timeout.
- The existing bound, marker override and quick-test behaviour don't move.

# Notes

[galaxy-preview mu-validate] Number surveyed across 2,147 local and remote
refs on 2026-12-29: 3497 was the highest real issue, 3486 and 3488 belong
to in-flight branches, and 9999 is a fixture rather than a claim on the
range. This issue takes 3498.
