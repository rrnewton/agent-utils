---
title: 'masked-paths-fail-closed: a mask refuses a cwd inside it, proves its namespace and is never dropped by a Python relaunch'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- profiles
created_at: 2026-12-13T19:21:25+00:00
updated_at: 2026-12-13T19:21:25+00:00
closed_at: 2026-12-13T19:21:25+00:00
---

# Description

[spacecraft-preview] Under the still open #2163
agentctl-profile-masked-paths, whose harness trials and profile
enablement remain and which this does not close. The substance is
`rs/agentctl/src/masked.rs`, the pane entry proof in
`rs/agentctl/src/client.rs`, one call in
`rs/agentctl/src/subagents/headless.rs` and the Python relaunch guard in
`py/agentctl/revive.py`, plus tests, harness-matrix prose, changelog and
version copies. No new flag, config key, namespace kind or harness
support, and no matrix cell moves. The threat model stays #2163's own:
accidental plugin and tool defaults by the owner's own agents, not a
same-uid adversary.

The mask's promise -- setup failure refuses the launch rather than
launching unmasked, a launched agent cannot see or enter those paths --
was false on ordinary paths. Nothing refused a working directory under
a masked path at launch: `path_is_masked` had one caller, the watch
census. A pane is created in the record's cwd, or a reused pane keeps
whatever cwd its shell had, and the headless wrapper wraps a command
spawned in that cwd; a bind mount does not move an existing cwd dentry.
Probed in the audit and again against the real base `masked.rs`, a
process starting in the mask read the secret and its whole subtree
relatively, and from a subdirectory the subdirectory itself stayed
fully readable even though `..` then landed in the empty mount. The
plausible form is #2163's scenario inverted -- mask the large checkout,
put a lane worktree or a reused pane inside it, or point a profile at a
cwd its own mask covers -- and the harness, its MCP children and every
tool inherited the open dentry while the launch reported success.

The Python edition relaunched masked records unmasked. It refused
`--masked-paths` and a masked profile only in the `start` branch; the
relaunch choke point `revive.py:_policy` never looked at
`record.masked_paths` or `record.masked_paths_override`, and
`_refuse_rust_only_launch` -- written precisely so a legacy record that
never reaches the profile refresh is not launched unguarded, covering
strict-MCP, command guard, no-MCP and lean -- omitted
`selected.masked_paths`. A Rust-launched masked agent, or one whose
profile gained masks since launch, revived, restarted or swept by
`revive-all` through that edition got a fresh pane with no namespace,
while status went on reporting its declared and effective masks; the new
test planned such a record on the base with no refusal at all. The
matrix sentence "the Python edition refuses the key explicitly rather
than launching unmasked" was true only of `start`.

The pane proof proved a mount point, not the mask. It accepted any
`mountinfo` line whose field 5 equalled the declared spelling: not
read-only, not the topmost mount there, not an empty source, and no
check that the shell's mount namespace had changed or even that the
typed line ran. A masked path that is already a mount point -- the
motivating large checkout is exactly the kind of path that is a FUSE,
Eden or NFS mount -- satisfied it before the line executed, and if
`exec unshare ...` could not execute at all, missing from the pane
shell's `PATH`, an interactive shell stays alive at its prompt
(observed in the audit) and the harness line typed next ran unmasked
under a passed proof. If `unshare` ran and setup failed the shell died
and it was only a slow refusal; the fail-open needed the pre-existing
mount plus the exec failure, both ordinary on the hosts this is for.
The headless path has no proof, but there a failed script exits the
spawn, so it is the pane proof that needed binding to the namespace.

The spellings an owner most plausibly writes made a correct launch
fail. Validation deduplicated exact strings and rejected `.` and `..`,
but kept symlinks, trailing and doubled slashes, backslashes and
control characters. The mount covered the canonical target, but
`mountinfo` names the target and escapes only as the kernel does
(`\040`, `\011`, `\012`, `\134`), while the proof escaped spaces alone
and compared the declared spelling: probed false for a symlink, a
trailing slash and a backslash alike. The pane shell was correctly
masked, the proof never passed, and the launch refused only after the
full startup timeout with "inspect the pane for the namespace error"
when there was no namespace error to inspect. A tab or newline was
typed literally into the pane line, where a tab is completion and a
newline splits the line inside quotes. Nested and non-directory masks
failed by mount order or opaquely: `[parent, parent/child]` failed
because the child no longer exists once the parent is empty while the
reverse order worked, canonical aliases of one directory mounted twice,
a file or a path that does not exist yet was a bare `mount` exit 32
naming neither `masked_paths` nor a directory requirement, and `/`
passed validation and would empty the world the rest of the script
needs.

`$TMPDIR` decided whether masking worked, and the source leaked: bare
`mktemp -d` meant a profile or shell `TMPDIR` that is missing,
unsearchable or itself under a mask refused an otherwise good launch,
probed on the base. The mode-555 directory was never removed, one per
pane entry and per headless spawn, restart loops included, and its host
path sat in the masked process's own `mountinfo`, owned by the same
uid, so the empty read-only cover was one `chmod` on the source away
from content appearing in every mask at once. That last part is
accident-adjacent, not disclosure; the leak and the dependence were the
ordinary costs. The good news bound the claim: on the audit host the
nested namespaces held against `/proc/<pid>/root` and a nested
unmount, and direct access read empty with the real uid, although
supplementary groups were gone.

# Design

`prepare_masked_paths` in `masked.rs`, called at launch and never at
profile load. Declared lists stay declared in profiles, records and
status -- a path may not exist on the host that merely reads them, and
the same-pane equality check keeps comparing declared to declared.
Preparation revalidates, then per entry canonicalizes with a refusal
naming `masked_paths`, the entry and the OS error, requires a
directory, refuses `/`, refuses a canonical form carrying ASCII
controls or not UTF-8, which a symlink could smuggle in, then
deduplicates and drops any path under another prepared path, so no
survivor nests and order is irrelevant. ASCII controls are also refused
in `validate_masked_paths`, so a Rust profile says so at load.
`client.rs` prepares before typing anything; `headless.rs` prepares
before `wrap_command` and maps the error through `fail`, so a file,
missing or root mask refuses by name before a tab waits out a timeout
or a wrapper spawns. `masked_shell_line` and `wrap_command` keep their
signatures and document that they take prepared paths.

The script refuses its own cwd first. Before `mktemp` it captures
`pwd -P`, whose failure exits nonzero, and per prepared mask a quoted
`case` guard prints a `masked_paths` refusal naming the mask to stderr
and exits nonzero; quoting keeps glob characters and a quote in a path
literal, and the trailing slash in the pattern allows the parent and a
sibling prefix while refusing the mask and everything under it. This
one place covers a fresh pane, a reused pane, a slot box and the actual
headless cwd, with no caller needing to know which cwd the shell really
has, and closes the inherited-dentry hole rather than checking the
recorded cwd and hoping. `path_is_masked` stays for the watch census.
The empty source is one explicit `mktemp -d
/tmp/agentctl-mask.XXXXXXXX`, removed with `rmdir` after the last
remount and still chained, so a failure refuses and the bind mounts
stay empty: no `$TMPDIR`, no leak, no host path to make writable again.

The proof binds to the namespace. `enter_masked_namespace` reads the
pane process state and `/proc/<shell_pid>/ns/mnt` before typing,
refusing by name if either cannot be read, then requires the same shell
pid, a different mount-namespace identity, the shell alone in the
foreground, and cover. The `mountinfo` parser moves into `masked.rs` as
`mountinfo_covers`: full kernel escaping, backslash first, and the last
line naming a mount point must carry the exact `ro` option in field 6,
so a pre-existing read-write checkout mount, or an overmount that
buried the mask, no longer counts. Prepared paths are canonical, so
symlink and slash spellings need no special case. Emptiness and the
source are not proved from `mountinfo`; a changed namespace plus
topmost read-only plus a script that exits on any failed step is the
proof. A line that cannot execute at all still costs the full timeout,
but it can no longer pass.

Python refuses by name on every interactive relaunch. In
`revive.py:_policy`, before any profile work, an explicit override
decides -- nonempty refuses naming the Rust edition, `[]` is the
recorded unmask and stays allowed -- and otherwise a nonempty
`record.masked_paths` refuses. In `_refuse_rust_only_launch`,
`selected.masked_paths` refuses when the override is `None`, catching
masks a profile gained since launch on both the refresh and legacy
branches that already call it. A same-pane Python restart of a masked
agent refuses too, although the pane may in fact still be masked: this
edition cannot prove that, and the remedy it names is the Rust edition,
as with lean and guard.

Matrix prose for #2163 agentctl-profile-masked-paths only -- a cwd under
a mask refuses, masks must be existing directories and are
canonicalized, Python refuses relaunches as well as starts, and
supplementary groups are not carried -- plus the changelog. No matrix
cell moves, no CLI help change is needed because the help already
promises a refused launch when a mask cannot be set up, and no guide
names `masked_paths`.

# Acceptance Criteria

- Preparation canonicalizes a symlink, a trailing slash and a doubled
  slash to one entry, drops a child under its parent in either order,
  keeps a sibling prefix, and refuses by name a file, a missing path
  with its OS error, `/`, a declared tab and a relative path, and a
  control or non-UTF-8 canonical form behind a clean symlink; a tab,
  newline or NUL is refused at profile validation.
- The wrapped command with its cwd at the mask and under it exits
  nonzero naming `masked_paths` and the mask, runs nothing and never
  prints the secret, while the parent and a sibling-prefix cwd run; a
  mask carrying glob characters and a quote stays literal beside the
  neighbour a bare pattern would have matched. The typed pane line
  itself, quoting layers included, replaces a shell outside the mask
  inside it and refuses a shell inside it.
- `[parent, child]` prepared launches and the parent reads empty. The
  existing hermetic end-to-end proof keeps the real uid and the empty
  listing under a missing `$TMPDIR`, its real mount table satisfies
  `mountinfo_covers`, and the one `/tmp/agentctl-mask.*` source that
  table names is already gone from the host; the script shape puts the
  cwd guard before `mktemp` and the `rmdir` after the remount.
- `mountinfo_covers` over canned text: escaped space, backslash, tab
  and newline, a pre-existing read-write line alone and an option merely
  starting with `ro` refused, read-write buried under a later read-only
  line accepted, and read-only buried under a later read-write line
  refused.
- Python: a record with `masked_paths`, one with only a nonempty
  override, and one whose profile gained masks on the refresh and the
  legacy branch alike each refuse revive naming the Rust edition, with
  nothing launched or closed; an explicit empty override over recorded
  masks and over a masked profile still plans on both branches.
- The fake-backend masked-start test keeps proving backend refusal: its
  profile now names a real scratch directory and the assertion names
  the unavailable backend, while a missing path is asserted separately
  in `masked.rs`. No Herdr is needed for any of this; the
  namespace-identity half of the pane proof is exercised only by the
  parser tests, the real pane line and code reading, and this record
  says so.

# Notes

[spacecraft-preview] Resolution: masks are prepared at a Rust launch,
the namespace script refuses its own cwd inside a mask and removes its
one explicit empty source, the pane proof requires the same shell in a
changed mount namespace with a read-only topmost mount at every mask,
and Python refuses masked records, overrides and newly masked profiles
on interactive relaunch; agentctl 0.3.22 in every copy. #2163
agentctl-profile-masked-paths stays open.

Residuals, named rather than hidden. This is not a same-uid security
boundary: the agent keeps its real uid, the host pid namespace and every
same-user service, so `systemd-run --user`, cron, dbus, another
agentctl or Herdr pane or an already-running daemon all read the path
outside the namespace, and #2163 agentctl-profile-masked-paths already
records a shared per-user harness daemon agentctl cannot cover. The
audit cases show `/proc/<pid>/root` and a nested unmount refused on
that host, but the slice stops accidental defaults, which is the stated
problem; real confinement is slot isolation's job. Supplementary groups
are lost, documented and not fixed: unprivileged user namespaces cannot
map them without a setuid helper and subgid ranges, so group-readable
workspaces or credentials fail inside a mask where they worked outside.

Agentcloud silently drops masks: its branch refuses `--slot` but not a
nonempty override or a masked profile, and records empty lists, on
another node where the declared local path may mean nothing or something
else. Refusing there wants the profile read before the branch and its
own tests, a named follow-up not smuggled into this slice. Adopt
likewise records no masks for an already running, necessarily unmasked
harness; its next fresh-tab relaunch does apply the profile's. A Rust
same-pane restart does not re-enter or re-prove a pane launched masked
with exactly the recorded paths, so a pane that started inside its mask
before this change, or holds another inherited directory descriptor,
keeps it until a fresh tab; inherited open descriptors other than cwd
are not audited or closed on any path, and a cwd reaching the mask
through a bind-mount alias names that alias to `pwd -P`, not the
prepared path.

The watch census still flags a working mask: a masked process that
changes into the empty mount has a cwd under the declared path, so it is
noticed once per process with text saying masking is not enabled for
the session yet. Distinguishing the empty mount from the real directory
wants the census to read each pid's namespace and `mountinfo`;
`mountinfo_covers` landing here is what makes that a small later slice.
A mask replaced between preparation and mount, a symlink swapped or a
directory renamed over, covers whatever is there when `mount` runs;
preparation reads the host's view of a slot-boxed pane; a directory
created under a mask afterwards is hidden by the parent mount, but a
new sibling the owner meant to include is not masked until relaunch, and
a headless wrapper's internal restart reuses the prepared command it
was configured with. A pending Python revive journal for an
already-launched candidate does not pass `_policy` again, so completing
its bookkeeping is left as is unless its profile refresh now refuses a
masked profile. A host that refuses unprivileged user namespaces
already failed closed and still does, and a pane line that cannot
execute costs the full timeout before refusing.
