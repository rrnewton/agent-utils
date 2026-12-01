---
title: 'wrkslots-configurable-validate-root: a configurable root for validation slots outside the project tree'
status: open
priority: 2
issue_type: feature
assignee: mu-validateroot
created_at: 2026-12-01T17:46:00-05:00
updated_at: 2026-12-01T17:46:00-05:00
---

# Description

[watermelon-full-preview] Validation slots are bound to the project tree: `_validate_slots_directory` in `py/wrkslots/cli.py` returns `<managed worktrees root>/validate` in every layout. A consumer whose validation launcher places every fresh validation checkout and build tree on a dedicated scratch filesystem (a different filesystem from the project filesystem) cannot use that binding: its prospective-slot proof expects the created slot at `<validate_root>/<slot>` with its checkout at `<validate_root>/<slot>/checkout`, and the provider's hardcoded root refuses every fresh validation before admission ("classification does not bind the requested validation slot"). Only the provider knows where it created the slot, so no consumer-side change can substitute.

The root needed is the parent of every validation slot directory. Registry, control state and create journals do not move — they stay under the project's `worktrees/` control directory exactly as today. Only slot storage moves.

# Design

Add an optional project-config key `validate_root` to `.wrkslots.yml` (the existing `Config` file, `CONFIG_NAME`), following the `eden_mount_root` precedent:

- `Config.validate_root: Path | None = None`, validated at load like `configuration.eden_mount_root` — a canonical absolute path, refused by name otherwise (`configuration.validate_root must be a canonical absolute path: ...`).
- Default (key absent): exactly today's behaviour, `_managed_worktrees_root(config) / "validate"`. No existing project sees any change.
- When set: `_validate_slots_directory(config)` returns it, and it is the single source every caller derives from. Layout under the root: slot directory `<validate_root>/<slot>`, its checkout named `checkout` at `<validate_root>/<slot>/checkout`, and a consumer-owned sibling `<validate_root>/<slot>/cargo-home` created by the consumer inside the slot root after create.
- The consumer pre-creates the empty slot root (0700) before invoking create, so create must accept a pre-existing empty slot directory at that exact path.
- The extra `cargo-home/` child must never be reported as a storage inconsistency or directory-without-row finding.
- Direct/image layout: if `validate_root` is set while a direct worktrees image also applies, refuse the configuration by name at load (no silent precedence), unless a composition is explicitly defined. The consumer does not use the image layout.
- Callers that inherit the configured root unchanged-in-shape: `_slot_roots`, `_cleanup_fs_anchor`, `_refresh_worktrees_bind_mounts` (direct-layout bind), `_validation_exclusion_doctor_findings`, `_is_validate_storage_entry`, `_historical_slot_candidates` (legacy candidates must keep resolving), `_eden_known_config_dirs`, `_validation_recovery_target`, and `_assert_absent_validate_rows_storage`.
- Call sites needing more than the inherited value, because they spell containment or frozen location independently: `_validation_recovery_target` must admit the absolute scratch forms (`<validate_root>/<slot>/checkout`, `<validate_root>/<slot>/cargo-home`) instead of forcing them through a project-relative check, and its frozen branch must also admit `<validate_root>/<slot>/checkout` when the root is configured; the create-journal classifier must emit `requested.slot_path` and journal-row `slot_path` for validate slots under the configured root, with checkout rows as absolute in-slot paths there, while legacy rows keep their project-relative spelling. Create and status results must name validate checkouts by their absolute scratch path (legacy rows keep today's spelling).
- Python/Rust parity (house rule): the Rust edition (`rs/wrkslotsd`) mirrors every path above that exists there (config validation, slot resolution, stored-path admission, validation recovery) or refuses by name; a path one edition handles, the other must handle or refuse by name.
- Reader skew: config-only, nothing new persisted. The new key is listed in `ignorable_keys` so an older wrkslots warns and ignores it instead of refusing. Default behaviour stays byte-identical, so existing projects and pinned older readers see no change.

# Acceptance Criteria

Provider side, with a fixture project whose `.wrkslots.yml` sets `validate_root` to a temp directory outside the project root:

1. `create` of a validate slot lands its checkout at `<validate_root>/<slot>/checkout` (accepting a pre-created empty slot root), and the create result's checkout path is that absolute path; agent slots are unaffected.
2. `classify-create-journals` for that slot reports `requested.slot_path == <validate_root>/<slot>`; an interrupted scratch create classifies with the scratch `slot_path` and absolute in-slot checkout paths, and a legacy interrupted create still classifies with its legacy paths in the same run.
3. `status` names the scratch checkout absolutely; `remove` and `remove-validate-batch` remove it by slot identity.
4. `recover` accepts a scratch frozen checkout (`--frozen-validate-checkout <validate_root>/<slot>/checkout`), a scratch ownerless checkout/cargo batch, and `--ownerless-validate-cargo-home <validate_root>/<slot>/cargo-home` with `--completed-record` still project-relative; each refuses a path outside both roots by name.
5. An extra consumer-owned `cargo-home/` child inside the slot root produces no storage-inconsistency row.
6. Config refusal is by name for a relative `validate_root`, and for `validate_root` combined with a direct worktrees image if no composition is defined.
7. With the key absent, the existing suite passes unchanged (byte-identical legacy paths everywhere above).

# Notes

Requirement source (read-only, consumer-owned): the consumer's `REQUIREMENT-coordb-validate-root.md`, sha256 `de1a1ebd292d1cad2e696f3b9ec3aa3f65547d314577205827e980935cde4377` (full path held in the lane's Step 0 note to the coordinator; redacted here per the no-client-names rule). The key (`validate_root`, `Path | None`, `eden_mount_root` precedent), the default byte-identical behaviour, the layout `<validate_root>/<slot>/checkout`, the pre-created empty 0700 slot root, the consumer-owned `<slot>/cargo-home` child, the refusal by name for a relative root or root + direct worktrees image, the call sites (at main; their line numbers are from an older pin, locators only), and the 7 provider acceptance items above all come from that file. Registry, control state and create journals do not move.

Consumer side, named so the landing can be judged sufficient: the consumer's repinned first-test line (guard, refusal, and checkout suites) goes green on the 168 bind-family tests (122 direct + 46 downstream) against the landed pin, with the one keep-one test still asserting the by-name refusal against a legacy-shaped provider answer. The consumer sets `validate_root` in its own `.wrkslots.yml` as its own follow-up commit (not this issue's work).
