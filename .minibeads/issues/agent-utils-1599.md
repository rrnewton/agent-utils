---
title: 'image-fuse-otrunc: never silently run Git checkouts on a truncate-ignoring fuse image backend'
status: closed
priority: 1
issue_type: bug
external_ref: gh-290
created_at: 2026-11-15T17:47:04.000000000+00:00
updated_at: 2026-12-14T22:02:19+00:00
closed_at: 2026-12-14T22:02:19+00:00
---

# Description

fuse2fs (1.47.1 in the report) ignores O_TRUNC: writing 41 bytes then 6 bytes with truncation leaves a 41-byte file. Git rewrites each submodule's .git pointer file with a shorter path, so all of them corrupted and image-slot create failed. Backend selection compounds it: auto falls back to fuse silently when sudo is unavailable (resolve_backend in py/wrkslots/slotimage.py), so users hit the corruption unknowingly. Recovering a failed image create also registered a slot whose submodules were empty, with no warning.

# Design

Probe the mounted backend once per image (write long content, rewrite shorter with O_TRUNC, compare) or refuse/warn loudly when auto resolves to fuse for a slot that will hold Git checkouts, requiring an explicit opt-in until a truncate-honouring fuse2fs is detected. Print the resolved backend and the reason at create/mount. Document the fuse2fs O_TRUNC hazard in the user guide. Make recovery re-initialise or explicitly refuse empty submodule directories instead of leaving them registered silently.

# Acceptance Criteria

- Test: auto without sudo warns naming the fuse fallback (or refuses, per the chosen policy).
- Test: the backend probe detects a truncate-ignoring file system (fake/fixture) and refuses.
- Test: recovery does not leave an empty submodule directory without a named refusal.

# Notes

[watermelon-full-preview] Filed from GitHub #290 image-fuse-otrunc (https://github.com/rrnewton/agent-utils/issues/290) during Request 098 triage. Severity was flagged first in #634 github-triage-pass.

[spacecraft-preview] 2026-12-12 provision-only slice in this commit; **this issue stays
open** for the recovery clause below, not split to a new number.

Policy chosen: refuse at provision only, never on remount. `_resolve_backend` returns why `auto`
(effective preference, so `WRKSLOTS_IMAGE_BACKEND=auto` too) fell back to fuse, and `provision`
prints `wrkslots: warning: image backend auto fell back to fuse (fuse2fs) because sudo -n true
failed` to stderr; kernel and explicit-fuse provisions print nothing extra (the Design's "print the
resolved backend and reason at create/mount" is narrowed to the formerly silent fallback, since
remounts resolve a record's concrete backend on nearly every command). Every fresh fuse image --
explicit fuse included, conversion included because it provisions -- is then probed on its still-empty
root before the state image mounts: 41 bytes, 6 bytes with `O_TRUNC`, read-back compared, probe file
removed either way. A mismatch (or a probe that cannot run/clean up) refuses naming fuse2fs, the
observed bytes, and remedies (passwordless sudo, truncate-honouring fuse2fs, worktree), undoes the
mount and, only on that successful undo, removes the fresh images, record, and mount point (a failed undo leaves the remains for recovery) -- a left `provisioning` record trapped conversion, whose retry said "already image-backed" for a still-worktree slot, now covered by a conversion retry test; a create journal already tolerates no image. `mount()` re-resolving to a different backend than recorded is likewise refused/removed, and the probe writes all bytes past short `os.write`s. There is no fallback
to offer. Kernel images are not probed. Existing slots are deliberately never probed or trapped:
probing a populated checkout on remount would write into it and could block removal/recovery, so a
slot provisioned before this probe on a bad fuse2fs is **not** fixed or detected -- the user guide
says so. Rust has no provision path (fixture-gated remount of existing records, provisioning stays
Python), so its half is the mirrored `config_docs.rs` backend wording plus a comment at
`image_dispatch.rs::resolve_backend` that whoever ports provisioning ports probe and warning; no
`imagecmd.rs` change, avoiding the unlanded #2965 restore-drill-fuse-teardown rewrite.

Acceptance: (1) auto without sudo warns naming the fuse fallback -- done, tested; (2) probe detects a
truncate-ignoring file system and refuses -- done, tested by stripping `O_TRUNC` in `os.open` for the
probe file only, so a genuine file keeps its tail (no real fuse2fs 1.47.1 or real FUSE mount was run);
(3) **unmet**: recovery registering a slot whose submodules are empty, with no named refusal. That
clause was not reproduced or re-verified against the rewritten create/recover journaling in this slice
(no empty-submodule recovery path found by grep) and needs its own investigation: reproduce it against
current recover/abort-create, then re-initialise or refuse by name, or retire it with evidence.

[spacecraft-preview] 2026-12-14 recovery clause done, closing #1599 image-fuse-otrunc. Reproduced
first: a create journal with the recursive submodule hook complete, its nested leaf then emptied,
`.git` included, plain `recover` registered ACTIVE silently, because `_verify_created_checkouts`
walked only initialized submodules and that directory reads as never initialized. No journal schema
change, so existing journals are covered: both `_recover_create` branches (resume, where the rest
of the hooks first run to the recorded total, and the durable ACTIVE row, which already requires
every step) pass the journal's provisioning intent into that verification, after the clean walk so
a checkout repopulated from HEAD is judged by its restored gitlinks. Intent is recognised
conservatively, never guessed: one simple `git submodule update --init --recursive` command with no
path arguments (`-c protocol.file.allow=always`, `env -u GIT_DIR`, depth, jobs, filter and peers
included, values included), while no hook, a path subset, non-recursive, retargeted (`-C`, a
`submodule.*` `-c`), compound, best-effort, shell-expansion and unrecognised spellings keep the old
behaviour -- a script hook that initializes submodules internally is likewise not read. The check
follows indexed gitlinks recursively and expects only what Git's update would have populated:
registered (`submodule.<name>.url`, so deinit stays supported), active by its own setting or the
`submodule.active` pathspecs matched by Git, and not `update = none` unless the hook named a
procedure; a stale `.gitmodules` declaration with no gitlink is not expected. A missing one refuses
by name (`product/component/leaf`, empty or unpopulated, journal preserved, re-initialise or repair
and rerun recover), publishing no row on resume and clearing no journal beside a durable row.
Fresh create is unchanged. No Rust mirror: resuming a journal stays with the Python edition and
Rust `recover` refuses it explicitly (`recover_main_write.rs`), so whoever ports resume ports this
with it. Tested: emptied leaf on both recovery branches, the no-hook empty control, the recognised
and refused hook spellings, and `update = none` (with and without a procedure), inactive pathspec
and unregistered exclusions.
