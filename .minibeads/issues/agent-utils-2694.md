---
title: 'wrkslots-eden-systemctl-no-reload: pass --no-reload to systemctl --user disable in Eden removal'
status: closed
priority: 1
issue_type: bug
assignee: mu-edenreload
labels:
- wrkslots
created_at: 2026-12-01T14:20:00-05:00
updated_at: 2026-12-01T14:20:00-05:00
---

# Description

On the shared host, every user-manager reload (`systemctl --user daemon-reload`, and the implicit reload that `systemctl --user enable`/`disable` perform) reloads systemd for every team and can lose metered runs; three unexplained reloads happened on 2026-12-01. The afternoon reloads were later attributed to the host's package-update timer (package scriptlets), not to wrkslots, but the standing rule remains: no daemon-reload and no implicit-reload systemctl verb (enable, disable, link, mask, preset, revert without --no-reload) while metered units run.

wrkslots' Eden removal path reloads implicitly. In `py/wrkslots/eden.py`, `remove_sequence` (~line 844) runs `for verb in ("stop", "disable"): runner(["systemctl", "--user", verb, unit])`. The `disable` there performs an implicit user-manager reload. Until this lands, Eden slot removals and creates are held.

Audit of every systemctl call in wrkslots (both editions):

- Python `py/wrkslots/eden.py` `remove_sequence`: `stop`, `disable`, `is-active`. Only `disable` reloads implicitly; `stop` and `is-active` do not.
- Python `py/wrkslots/sandbox.py`: `show --property=LoadState`, `start`, `set-property --runtime`. None reloads implicitly (`start` and `set-property --runtime` act on already-loaded units; `show` is read-only).
- Python `py/wrkslots/imagecmd.py`: `sudo -n systemctl set-property --runtime`, `systemctl show`. Neither reloads implicitly.
- Rust `rs/wrkslotsd/src/sandbox_exec.rs`: `systemctl --user start`, `set-property --runtime`, `show`. Neither edition contains any other `enable`/`disable`/`link`/`mask`/`preset`/`revert`/`daemon-reload` call in product code; the Rust edition has no Eden removal sequence at all (Eden removal lives only in Python).

Eden create: `provision_checkout` in `py/wrkslots/eden.py` runs `eden --config-dir <dir> clone <backing> <mount>` and never calls systemctl, so wrkslots' own create path enables no unit. Whether the `eden clone` / `eden start --if-not-running` CLI itself can trigger a user-manager reload cannot be proven from `eden --help` / `eden start --help` output (neither mentions systemctl or the user manager); that is recorded as unknown in Notes, not guessed.

Why `disable --no-reload` still satisfies #1702: `disable --no-reload` removes the enablement symlinks without reloading the manager, so the per-slot `edenfs@<escaped state dir>.service` unit can no longer be started through its enablement. The removal census that follows (`systemctl --user is-active` plus `eden list`) reads live unit activity and the daemon's mount list, not the manager's cached enablement state, so it still proves the daemon is gone. The preceding `stop` (which never reloads) still terminates a running daemon; `--no-reload` only skips the reload, not the symlink removal or the stop.

# Design

- In `remove_sequence` (`py/wrkslots/eden.py`), the `disable` invocation becomes `["systemctl", "--user", "disable", "--no-reload", unit]`; `stop` and `is-active` keep their exact argv (they do not reload, and adding the flag there would be wrong: `stop`/`is-active` do not accept the enablement semantics this flag controls, and an unneeded flag risks a usage error on the safety path).
- The failure hint in the same function names the exact argv that failed, so the `disable` hint reads `systemctl --user disable --no-reload <unit>`.
- No Rust change: the Rust edition has no enable/disable path (verified by searching `rs/wrkslotsd/src` for every implicit-reload verb); its systemctl calls are `start`/`set-property --runtime`/`show` only.
- No change to the Eden create path: it runs no systemctl verb. The eden CLI's own internal behaviour stays unknown (see Notes) and is not worked around by guessing.

# Acceptance Criteria

- `remove_sequence` disables the slot's daemon unit with the exact argv `systemctl --user disable --no-reload <unit>`; `stop` and `is-active` argv are unchanged.
- Unit tests with the existing fake runner assert the exact argv (including `--no-reload`) for the disable call, and that no `enable`/`disable`/`link`/`mask`/`preset`/`revert`/`daemon-reload` call anywhere in the removal sequence lacks `--no-reload`.
- No real systemctl, eden or sudo runs in any test or probe; focused tests run under `setpriv --no-new-privs` with `WRKSLOTS_TEST_NO_SUDO=1`.
- The focused Eden test suite passes; the gate row for the gated SHA is green or its reds are accounted.

# Notes

Filed 2026-12-01 by mu-edenreload for coordb; the number is from coordb. Related: #1702 (the unit must not restart the daemon after removal), #1423 (per-slot unit name), #2313 (never touch the default Eden instance).

Eden CLI reload behaviour: unknown. `eden --help` and `eden start --help` were read; neither mentions systemctl, the user manager, or any reload. Whether `eden clone` (which starts the per-slot daemon implicitly, per the `restart_slot_daemon` docstring in `py/wrkslots/eden.py`) or `eden start --if-not-running` internally asks the user manager to reload cannot be proven from help output, and the owner's rule forbids inspecting the Eden installation to find out. If a future reload is traced to the eden CLI itself, that is a new issue, not a guess folded into this one.

Update 2026-12-01 ~2 PM ET: the afternoon user-manager reloads were the host's package-update timer (package scriptlets), not wrkslots. The no-implicit-reload rule stays in force regardless, so this fix is still required before Eden removals and creates resume.

[spacecraft-preview] Closed after verification. Exact disable argv and
failure hint carry `--no-reload`, and no implicit-reload verb in the
sequence lacks it. Eden suite passed 143 tests under no-new-privs with
the sudo guard on. Later wrkslots gate shards were green.
