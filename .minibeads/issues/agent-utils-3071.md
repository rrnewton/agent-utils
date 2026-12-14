---
title: 'watch-settings-migration: the warning names a new home and no command moves the settings there'
status: closed
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-14T22:25:26+00:00
updated_at: 2026-12-14T22:25:26+00:00
closed_at: 2026-12-14T22:25:26+00:00
---

# Description

[spacecraft-preview] Since #1145 repair-notify-pair the watch settings
(`duties`, `herdr_unit`, `timers`, `bare_shell_grace_seconds`,
`close_bare_shells`) live in `REGISTRY/watch.json` (schema
`agentctl-watch/v1`), and the same keys in `restore.json` still work with a
warning on every watch pass saying their home is now `watch.json` and to
move them there. No supported command made that move. An operator who
followed the warning hand-edited two live configuration files, with nothing
judging the pair, no backup, and a key set in both files refused by every
pass until the edit was finished and right. The number was verified free by
the coordinator before this lane started.

Reading the consumers found the larger half. `restore` used the plain
`restore.json` load and ignored `watch.json`, as its help and the guide
said, but restore itself starts `herdr_unit` when Herdr is down and follows
the `tab_hygiene` duty, the bare-shell switch and the grace in its
dead-named-tab sweep, its tidy, its headless-viewer closes and its closing
hygiene pass. So a registry that moved its settings, by hand or by a fresh
install, already booted differently: no Herdr unit was started and a duty
turned off in `watch.json` came back on for the restore. A migration
command alone would have made that the supported path. `kill-pid` already
read both files, `tabs` and `watch` already took the effective
configuration, and team verify reloads it for its watch check.

# Design

`agentctl restore --migrate-watch-settings`, because the siblings already
decide the shape: `restore --migrate-reports` and `restore --write-agents`
are restore modes that preview unless `--apply`, and `restore` is Rust-only,
the Python edition refusing it whole. Not `doctor`, which compares records
with live Herdr and would need the same work in both editions, and not a new
top-level verb beside three restore modes. It restores nothing, conflicts
with the other restore modes, and a preview does not auto-migrate the
registry layout.

Both files and the pair the move would leave are judged before anything is
written, in a preview as on an apply. The typed parses decide schema,
unknown `watch.json` keys, types and repeated known keys, and the effective
validation decides what the values may name, so a corrupt or unusable file
refuses even when nothing would move. A key in both files with differing
JSON values refuses naming every such key and writes nothing. A key in both
with one value is a copy to drop: that is the crash window below, and the
only way out of a pair every load refuses. Values move as raw JSON, so a
partial `duties` object is not expanded to defaults, an explicit
`herdr_unit: null` moves as a setting, and a key this build does not know,
at the top of `restore.json` or inside a timer, is kept. Every other key
keeps its value in both files; formatting and key order do not survive a
rewrite, and the backup holds the originals. An absent `restore.json`, and
one holding no watch key, change nothing and back nothing up.

An apply backs every file that stands up under
`REGISTRY/backups/watch-settings-<unix seconds>/`, the directory `redact`
already keeps backups in, private, synced, a taken name taking a suffix.
It then proves both files still hold the bytes it judged, writes
`watch.json` atomically, proves `restore.json` unchanged again, trims it
atomically, and loads the finished pair before claiming the move. That
order leaves a crash with a setting in both files with one value, never in
neither, and a rerun finishes it without rewriting `watch.json`. Between
the two writes a watch pass can refuse the doubled keys; its next pass reads
the finished pair. The report is `{registry, apply, source, destination,
backup, moved | would_move, duplicates_removed | would_remove_duplicates}`,
exit 0, or 75 on a refusal, as an unusable restore configuration already
exits.

Restore, restore-teams and the team driver take the effective configuration
(`RestoreConfig::load_for_watch`, whose warning now names the command and
whose both-files refusal names what it does with an identical or a differing
copy). The shepherd spawns the restore command, so it inherits this. A
`watch.json` that cannot be read therefore refuses a restore as a broken
`restore.json` does, a restore-teams registry becoming its 75 error row
while the rest run, rather than closing tabs under defaults an operator
turned off. The plain load stays for the readers that mean `restore.json`
alone, such as the scheduled units and the coordinator designation.

The Python edition gets the stub wording only, because its `restore` surface
is that refusal; its tab-gardening read already mirrors the effective
rejections. Help for `restore` and `watch`, the user guide, the matrix
restore note and the changelog move with it. Agentctl 0.8.0, the minor a
user-visible feature earns below 1.0, in every copy; the bump is rechecked
against whatever lands first.

# Acceptance Criteria

- A preview names the keys it would move and the identical copies it would
  drop and writes no file, backup or layout change; an apply moves all five
  keys with their raw values, keeps disjoint `watch.json` keys and every
  other `restore.json` key known or not, backs the original bytes up
  private, and a rerun changes nothing and backs nothing up.
- Differing values in both files, a corrupt, wrong-schema, unknown-key,
  unknown-duty, unusable-unit, unusable-timer or repeated-key file refuse in
  a preview and on an apply with both files byte-identical and no backup; a
  corrupt `watch.json` refuses even when nothing would move, and an absent
  registry file is a no-op.
- The crash state, every key in both files with one value, finishes on a
  rerun without rewriting `watch.json`.
- A restore and a restore-teams run read `herdr_unit`, the tab duty, the
  bare-shell switch and the grace from `watch.json`; the cross case moves a
  registry through the real command and then proves the boot that follows
  skips the hygiene its duty turns off, the Python edition refusing each
  restore call by name.
- The warning, help, guide, matrix and changelog name the command, the
  0.8.0 floor and the residuals, with no harness cell moved.

# Notes

[spacecraft-preview] Resolution: `restore --migrate-watch-settings` is the
supported move the warning names, and restore reads the settings where they
now live, so following the warning changes no boot. No live registry was
hand-edited or moved by this lane; the fallback and its warning stand until
an operator runs the command.

Residuals, named rather than hidden. Run it only after every agentctl that
restores a registry is at 0.8.0 or later: an older restore ignores
`watch.json`, so it starts no `herdr_unit` and follows the default duties,
and no marker can fix a build already deployed. The effective load also
judges `timers`, which restore does not use, so an unusable timer in
`watch.json` refuses a boot where the plain load let it run; one judged
configuration is the price of not inventing a third, restore-only reading.
There is no configuration lock in this codebase, watch, tabs and
`--write-agents` included, so the byte rechecks bound a concurrent hand
edit to the window between a recheck and its rename rather than excluding
it, and two applies at once judge one pair and write one outcome or refuse.
An atomic rename replaces a linked configuration file itself, as the sibling
writes do, leaving the link's target unchanged. Backup retention is the
operator's, as it is for `redact`. Team verify and the manifest keep their
plain load beside verify's effective reload, because neither restores.
