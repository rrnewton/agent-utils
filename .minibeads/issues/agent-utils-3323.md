---
title: 'wrkslots-offline-removal: removal refuses on a proxy 403 even after a verified local bundle'
status: open
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-18T01:00:00+00:00
updated_at: 2026-12-18T01:00:00+00:00
---

# Description

Removing vt-2858 refused with exit 3 after wrkslots had already written and verified its local salvage bundle. The failing step was `git ls-remote https://github.com/rrnewton/minibeads`, which returned a proxy CONNECT 403. The slot stayed intact, and three audit-deletable slots are blocked the same way while the host sits at its slot cap.

No supported route exists today. The local minibeads module holds the exact gitlink, but wrkslots judges publication at the source's GitHub remote by design. Caller GIT_CONFIG_COUNT insteadOf can't reach network Git, because the tool strips every GIT_* variable and nulls global config; current main carries caller rewrites and proxies only into create and unpushed probes. With-proxy is already the wrapper in use and returns the same 403. Herdr-run admits git but not wrkslots, and offline create exists without offline removal.

# Design

Extend transport-unavailable handling to removal when a verified local bundle already covers the work. The refusal should stay for identity and authority failures, since only an absent connection qualifies. Removal should record that publication couldn't be judged at the remote, name the verified bundle, and preserve every other check: handoff, liveness, processes, mounts, Git cleanliness and salvage.

# Acceptance Criteria

- A removal whose bundle verifies and whose only network failure is transport-unavailable completes, recording the offline basis.
- Authentication, repository-not-found and other authority failures still refuse.
- Tests cover a submodule publication check failing with CONNECT 403 after salvage.

# Notes

Found while retiring released slots on devbig030. Vt-2858, vt-2858-viewer and vt-2864 were audit-deletable twice, clean and released, with patch-equivalent commits.

## Resolution in progress

[galaxy mu-shadow] Local archiving already existed, but only behind an explicit `--salvage-archive-root`. A transport failure now uses the default root beside the registry after the outage repeats without redirects, and deletion re-verifies the exact bundle against the current checkout. Authentication, host identity, inventory disagreement, a shallow checkout, and a remote that answers when asked again still refuse.
