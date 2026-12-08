---
title: 'minibeads-mb-sync-herdr-run: mb-sync GitHub flush defaults to a nonexistent herdr-run path and herdr-run refuses git -C push'
status: open
priority: 1
issue_type: task
created_at: 2026-12-08T11:25:16.707236471+00:00
updated_at: 2026-12-08T11:25:16.707236471+00:00
---

# Description

Reported by a consuming team's lead via the outgoing coordinator 2026-12-08. minibeads mb-sync's GitHub flush is broken on hosts whose only agent-utils is the installed suite: MB_HERDR_RUN defaults to a path inside one consumer's internal agent-utils checkout, which does not exist there (herdr-run is on PATH from the installed release; agent-utils launchers now live in rs/bin/). On one host the Rust launcher path also needed rustc. The flush runs git -C <dir> push through herdr-run, which may refuse git global options (-C allowed only for fetch). Effect: a consuming team's tracker sits 23+ commits ahead of GitHub on a detached HEAD; GitHub reads of its private tracker repository hang through herdr-run (likely a private-repo credential prompt). Nothing was pushed or edited. Fix: resolve herdr-run from PATH / the installed suite release instead of a hardcoded consumer-internal checkout path, allow the exact git push form mb-sync needs through herdr-run (or run the push without -C), and fail closed (nonzero, named cause) instead of hanging on a credential prompt. Which account may push the consuming tracker repository is the owner's decision, tracked separately; do not push until the owner answers.

# Acceptance Criteria

mb-sync flush works on a host with only the installed suite (herdr-run on PATH): correct herdr-run resolution with a test, git push form accepted by herdr-run or reworked to an accepted form, credential failure is a fast named refusal (no hang), and a dry-run/flush test covers the path. Owner's push-account decision recorded before any real push.
