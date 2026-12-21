---
title: 'lean-chat-guides: a lean coordinator can read chat quickstart and userguide'
status: open
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-18T23:30:00Z
updated_at: 2026-12-18T23:30:00Z
---

# Description

[galaxy-preview] The lean hook in `rs/agentctl/src/lean.rs` allows
`chat sent|thread|help|status|health`, plus top-level `quickstart` and
`userguide`, but it refuses `chat quickstart` and `chat userguide`.
Both only print embedded text and exit, so a liaison shouldn't need its
hands lane to read the bridge guide.

Add `quickstart` and `userguide` to the chat match in `check_agentctl`,
with allowed tests beside the existing chat cases. `chat health` needs
no code change: it's already allowed, and a refusal there means the
shell shape, a foreign `--registry`, or an older hook binary rather
than the allowlist.

This omission wasn't the liaison refusal that prompted the trace.
Their team found and fixed that guard in its own folder; this issue
keeps only the genuine lean-hook gap.
