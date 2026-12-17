---
title: 'vt-semver-about: vibe-talk 0.4.0, and Settings shows commit, build date and uptime'
status: closed
priority: 1
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-13T04:37:00-05:00
updated_at: 2026-12-13T05:01:35-05:00
closed_at: 2026-12-13T05:01:35-05:00
---

# Description

Owner, 2026-12-13 4:37 AM ET: "why don't we keep bumping the version using semantic version!?! We should use that + CHANGELOG for ALL agent-utils tool... show the date of that SW version and the uptime". This issue is vibe-talk's half, which the lane took as the worked example.

# Design

Vibe-talk catches up to 0.4.0 with a grouped changelog since 0.3.0, and the rule holds per land from there: a user-visible change bumps the version and adds its entry in the same commit. build.rs embeds the commit sha and date (from the environment in archives, absent honestly when it can't know), client-config carries them with the instance uptime, and Settings draws them ticking.

# Acceptance Criteria

- Settings shows the version, commit, build date and server uptime, and says so plainly when a build doesn't know its commit.
- The changelog covers the releases since 0.3.0 and gains an entry per user-visible land.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped in 61fe36b18d, cited twice in vibe-talk/CHANGELOG.md 0.4.0 under this number, with full voice_page, page_build, contract, Rust and scene 68 in light and dark on phone and desk. The repository-wide halves aren't this issue: #3018 semver-changelogs (closed, 0dbf0da57f) holds the AGENTS.md rule and the per-tool changelogs, and #3064 semver-enforcement stays open for the bump checker (f51290382e landed a slice) and its debt, such as a commit in every --version.
