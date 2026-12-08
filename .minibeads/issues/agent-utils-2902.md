---
title: 'summarizer-container-deploy: make the claude_session summarizer deployable in the container'
status: closed
priority: 2
issue_type: task
external_ref: gh-359
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #359 (a bot account, open); GitHub #357 (config overlay passthrough) is part (a) of this. The claude_session summarizer cannot be enabled on a run.sh or podman deployment: no way to supply the summaries config (VIBE_TALK_CONFIG and VIBE_TALK_CONFIG_OVERLAY are neither forwarded nor mounted), no claude CLI in the image, and no scoped-credential story for CLI auth.

Triage 2026-12-08: closed, folded into #2152 vibe-talk-summarizer-backend-interface. The overlay and environment details below are the part of this report #2152 must not lose.

# Design

run.sh forwards and mounts the config and overlay paths; the image gains the CLI (or a documented mount hook); auth uses a dedicated container-only config directory with a scoped long-lived credential, never the operator interactive login mounted read-write.

Fold details for #2152: GitHub #357 is the config overlay passthrough part, so VIBE_TALK_CONFIG and VIBE_TALK_CONFIG_OVERLAY must be forwarded and mounted by run.sh, overlay files named by host path must resolve inside the container, and the image and credential pieces (claude CLI present or a documented mount hook, container-only config directory) belong in the same deployment story.

# Acceptance Criteria

- A container deployment enables claude_session summaries end to end.
- Overlay files named by host path resolve inside the container.
- The credential setup never exposes the operator interactive login.
- Tests and docs cover config delivery, image contents, and credential setup.

The criteria above are the original ones, to be met under #2152; this issue is closed because it is folded there, per the resolution in Notes.

# Notes

GitHub #359 (a bot account, 2026-11-23); duplicate part: GitHub #357 (the owner, 2026-11-22).

Resolution, triage 2026-12-08: closed as folded into #2152 vibe-talk-summarizer-backend-interface, including the overlay and environment-variable details in the body above. Do not implement this separately from #2152.
