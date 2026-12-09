---
title: 'visible-vibe-talk-versions: vibe-talk versions are bumped on purpose and visible everywhere the owner looks'
status: closed
priority: 0
issue_type: feature
labels:
- vibe-talk
created_at: 2026-12-06T13:38:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

The owner asked (2026-12-06): "When we make major changes in Vibe Code [vibe-talk], make a clear version bump and tell me what the new version is. Then I can tell my OSS team to 'upgrade to latest vibe talk and make sure it's at least X.Y.Z' to make sure I get exactly those features."

Today that sentence cannot be said. The crate version has been 0.1.0 since 2026-10-23 and has never been bumped, so every deployment reports the same number no matter which features it carries. `vibe-talk --version` and `/healthz` already print the crate version, but the version means nothing while it never moves, `vibe-talk doctor` does not name the build it checked, and the page never shows the server version at all: the client-config answer carries a `version` field and the page discards it. There is no changelog, so even a reader who notices a version cannot learn what it contains.

# Design

**Versioning policy (semver while below 1.0).** MINOR for a feature or behaviour change the owner would notice — user interface, sync model, defaults, a removed setting. PATCH for fixes. A removed setting is a MINOR bump and its changelog entry carries an upgrade note saying what to do instead. The bump rides in the change that earns it, or in a follow-up bump commit landed right after a batch; a feature is not done until the version says it exists. The rule is written where contributors will stand when they bump: the changelog's header states it in short form, and the contributor documentation states it in full with the places the version is visible.

**First bump: 0.2.0 is the current main.** The changelog is backfilled from the work closed since 0.1.0 (2026-10-23), grouped coarsely — one short paragraph per area with the issues it covers and a one-line "what you get" in owner terms, not an exhaustive list. Each version in the changelog has a date, its issues, and that line.

**Next bump reserved, not claimed: 0.3.0.** The decoupling set (#2845, #2846 deleting the mode, #2848, full history by default) is named in the changelog's Upcoming section with a "what you get" line each, marked unreleased. No version number moves until that work lands; its bump rides in its own change.

**The version is visible in three places, all reading the one crate version.** `vibe-talk --version` prints it. `/healthz` reports it. The page shows it as one quiet line in Settings, in the Server section beside the host the page is talking to — drawn from the `version` the client-config answer already sends, so no new endpoint exists for it. `vibe-talk doctor` opens its output with the same line, so a pre-flight check names the build it checked. A server too old to send a version leaves the Settings line empty rather than guessing. The line follows the page's standing UI rules: short status text rather than a sentence, one line, its height reserved so its arrival moves nothing already on screen.

**One source, pinned by test.** The crate manifest is the single source of the version. A deterministic test (no wall clock) asserts that `--version`, `/healthz`, the client-config answer, the doctor output and the Settings line all agree with it, and that the changelog's newest released heading equals it — so a bump that forgets the changelog, or a surface that stops following the manifest, goes red.

**No tags yet.** Release tags need their own tooling (#2857). Until then the version lives in the crate manifest and the changelog, and nothing in this issue creates or pushes a tag.

# Acceptance Criteria

- The crate version is 0.2.0, and the lockfile agrees.
- `vibe-talk --version` prints `vibe-talk 0.2.0`; `/healthz` reports `"version": "0.2.0"`; the client-config answer reports the same; `vibe-talk doctor` output opens with `vibe-talk 0.2.0`.
- Settings shows `vibe-talk 0.2.0` in its Server section on phone and desktop, in light and dark, without moving anything already drawn when the line arrives; before sign-in completes, and against a server that sends no version, the line is empty and nothing claims a version.
- A deterministic test asserts every surface above agrees with the crate manifest version, and that the changelog's newest released heading equals it. The test reads no clock and runs no server beyond the test harness.
- The changelog exists: a policy header (MINOR/PATCH rule, removed-setting upgrade notes, bump-rides-in-the-change rule); an Upcoming section naming the 0.3.0 decoupling set as unreleased; 0.2.0 dated, with a "what you get" line and coarse per-area paragraphs backfilled from the issues closed since 0.1.0; 0.1.0 dated 2026-10-23.
- The contributor documentation states the bump rule, the semver rule, and where the version is visible.
- Focused checks pass: the version test, the page build test, and the touched page test slices; a Settings still (phone and desktop) shows the line. No tag is created or pushed.

# Notes

Owner request, 2026-12-06; the number was pre-assigned. The point of the number is the owner's sentence to his team — "make sure it's at least X.Y.Z" — so the version must move exactly when owner-noticeable behaviour does, and must be checkable in the three places a person actually looks: the command line, the health endpoint, and the page in their hand. A version that moves on every commit would be as useless as one that never moves; the MINOR/PATCH rule is what keeps "at least X.Y.Z" a statement about features.

Related: #2857 (release-tag tooling; tags wait for it), #2845, #2846 and #2848 (the decoupling set reserved as 0.3.0 in Upcoming). The page-build hash the Settings screen already shows is a different fact — which page script this tab runs — and stays where it is; the version line names the server build, and the two together answer "what am I running" completely.

Resolution (2026-12-09 close pass): `9ec6918b70`, `71fbafcb1a` — versions are bumped on purpose with a changelog and shown in the CLI, healthz, doctor and Settings; #2846 serve-off-upstream-first later bumped 0.3.0. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
