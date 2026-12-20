---
title: 'package-cap-reprofile: rust agentctl package OOMs at learned 7.5 GiB'
status: open
priority: 1
issue_type: bug
created_at: 2026-12-20T09:40:00+00:00
updated_at: 2026-12-20T09:40:00+00:00
---

# Description

[galaxy-preview storage030] `rust-packages.rust.agentctl` keeps reaching
NO_RESULT at a learned memory cap of about 7.5 GiB, with four `oom_kill`
events and its peak at the cap. It did so inside the catalog gate
`1797748786633432242-f3eea1eb` in 151 seconds, and again in rerun
`1797748082985737544-897e93c3` beside that gate in 149 seconds. The series
didn't change agentctl code or dependencies; its Cargo.lock diff only moves
tick-hub's version.

A learned-cap breach isn't a code failure, but repeating it leaves the
package unmeasured and pushes landings toward waivers. The profile needs an
honest re-measurement that lets the cap rise where the work genuinely needs
memory, without teaching the profiler that contention or an OOM is a pass.
Record the sole exclusive result on `cdc31b27` here when it lands; a different
failure isn't this cap problem and needs its own diagnosis.
