# tick-hub user guide

One scheduled invocation can carry many independently cadenced reminders and
freshness checks. `tick-hub` decides what is due, evaluates optional gates, and
prints a deterministic line protocol. It does not schedule itself or dispatch
the actions it emits.

## Installation and library use

```sh
cargo install tick-hub
```

Rust 1.85 or newer is required. Common health-check wrappers run under python3, and a missing interpreter reads as NO_RESULT rather than healthy. For library use, declare the dependency and
import the crate as `tick_hub`:

```toml
[dependencies]
tick-hub = "0.2"
```

```rust
use tick_hub::{config_from_yaml, config_to_json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = config_from_yaml("reminders: []\n")?;
    println!("{}", config_to_json(&config)?);
    Ok(())
}
```

Public modules expose the validated model, cadence state, line emitters,
filesystem and subprocess probes, and the deterministic `run_tick` engine.
Implement `GateRunner` and `FileAgeProbe` to inject controlled boundaries.

## Planning without a tick

`plan` lists what is due, and nothing more:

```sh
tick-hub plan --config ops.yaml --state host.yaml --now 3600
```

It accepts the tick inputs `--config`, `--state`, `--fired-state`, and
`--now`, loads them read only, and prints the
`[tick-hub: NAME · SCHEDULE]` header of every reminder due and runnable at
that clock, one per line in config order. No gate or health check runs, no
health, state, verdict, or summary line prints, and no state is written: an
existing fired-state file keeps its exact bytes and a missing one stays
missing. That missing case means nothing has fired, so every cadence is due.
`--flush` is refused rather than ignored, as are the other tick-only options
(`--current-tick-min`, `--report-pending`, `--no-header`).

A disabled ops-state prints nothing. A due reminder whose `requires_flags`
are missing or untruthy is not runnable and is excluded, with no suppressed
record. Due and runnable is a planning verdict, not a prediction: a gate may
still be quiet or fail, and deadline and `after`-edge skips belong to
execution, so a listed reminder can still be skipped when the tick runs.

The library form is `plan_due(config, state, now, fired)`. It carries the
ops-state and fired map beside the config because the config alone holds no
last-fired epochs, master switch, or flags; an empty fired map is
never-fired for every reminder. It takes no gate runner or file-age probe
and borrows the fired map shared, so it cannot run a gate or write state.

## Rust toolchain age catalog check

`rust-toolchain-age` reads `toolchain.channel` from `toolchain_file`
(`rust-toolchain.toml`), compares its release date against the current stable
release manifest at `dist_url` (default `https://static.rust-lang.org/dist`),
and relays `HEALTH:` plus `ACTION: rust-toolchain-age` when the lag exceeds
`max_lag_days` (default `90`). Unpinned channels or unreadable manifests exit
75 (`NO_RESULT`).

`plan --json` prints one `tick-hub-plan/v1` document carrying the config path,
the clock it judged at and the due headers in config order, while
`history --json` keeps every field it already had and gains the
`tick-hub-history/v1` schema beside them. A reader or tick whose report would
not write returns 1, without persisting cadence.

## Configuration

Configuration is strict JSON or YAML with reminders, common checks, and freshness checks:

```yaml
description: routine maintenance heartbeat
reminders:
  - name: refresh_cache
    cadence_secs: 3600
    requires_flags: [maintenance_enabled]
    gate:
      cmd: test -f /srv/cache/stale
      when: success
      capture: false
      parallel: false
    emit:
      kind: action
      skill: refresh-cache
      fields: {priority: normal}
      title: refresh the shared cache
  - name: heartbeat_note
    cadence_secs: 0
    emit:
      kind: note
      title: heartbeat evaluated
health_checks:
  - name: newest_snapshot
    glob: /srv/snapshots/*.tar.zst
    threshold_secs: 86400
    detail: newest data snapshot
```

## Common health checks

`checks:` activates proven host checkers by name, one line each, and the
loader expands every entry into the reminder the engine already runs.
Cadence, deadlines, ordering, no-result handling, and fired-state stay in
tick-hub, so a catalog entry can't get weaker semantics than a hand-written
gate. Every wrapper exits 0 to fire, 1 when healthy, and 75 when it couldn't
check, which the engine renders as `NO_RESULT`. A checker that couldn't check
must not read healthy.

```yaml
checks:
  - {use: btrfs-metadata, mount: /data}
  - {use: disk-free, path: /data, action_gb: 250, pressure_gb: 200, error_gb: 100}
  - {use: eden-checkouts, max: 5}
  - {use: git-hooks-drift, repo: ~/work/team, ref: origin/main, hooks: [pre-push, pre-commit]}
  - {use: git-ref-sync, repo: ~/work/team, local_ref: main, remote_ref: origin/main, fetch: true}
  - {use: home-litter, allowlist: ~/.config/home-allowlist.txt, allowed: [work, Desktop]}
  - {use: bridge-health, registry: ~/work/team/.agentctl, bridge_state: ~/.local/state/bridge}
  - {use: agent-watch, registry: ~/work/team/.agentctl}
  - {use: slot-orphans, project_root: ~/work/team}
  - {use: vibe-talk-ready, url: "https://host.example:8422/readyz"}
  - use: disk-nested-images
    checker: ~/work/tools/skills/strict-disk-usage/scripts/check.py
    teams: {team: ~/work/team}
```

`btrfs-metadata` requires an explicit mount and warns at 75% by default, hourly, because a filesystem can
die of metadata exhaustion with data space to spare. `disk-free` checks free
bytes and free percent on a required `path` against `action_gb` (default 250),
optional `pressure_gb`, `error_gb` (default 100), and optional `min_free_pct`,
relaying a `HEALTH:` line plus `ACTION: disk-pressure` (and `ERROR:` below the
error floor). `eden-checkouts` counts
live `fuse.edenfs` mounts without touching the daemon, since asking Eden can
start one. `git-hooks-drift` hashes installed git hooks against a ref's
`source_dir` (default `scripts/git-hooks`), emitting `ACTION: git-hooks-drift`
when any hook is missing or modified and `NO_RESULT` when baselines cannot be
read. `git-ref-sync` compares `local_ref` against `remote_ref` (optionally
fetching first), reporting ahead/behind commit counts, divergence, and optional
`max_lag_hours` promotion staleness. `home-litter` scans top-level entries in
`home` (default `~`) against an `allowlist` file and/or inline `allowed` names
plus optional `dot_prefixes`, emitting `ACTION: home-litter` on unexpected
entries. `systemd-timer-health` checks matching systemd user timers under
`unit_dir` (default `~/.config/systemd/user`) for active state, recent
successful service runs within `max_age_secs`, and existing `ExecStart=`
binaries. `status-file-stall` monitors status files from a JSON `manifest`
and/or `glob`, skipping files whose last non-empty line matches
`terminal_regex` or whose optional `exempt_cmd` exits zero (busy elsewhere),
and relaying `ACTION: lane-stalled` for quiet non-terminal files past
`threshold_secs`. `git-submodule-pin` verifies that a submodule checkout's
`HEAD` matches its superproject gitlink at `ref` (default `HEAD`).
`git-pack-count` counts `.git/objects/pack/*.pack` files across configured
`repos` and/or `glob` paths, relaying `NOTE:` above `warn_packs` and `ERROR:` +
`ACTION: git-pack-count` above `error_packs`. `symlink-dir-sync` checks that
every entry in `source_dir` appears in `target_dir` and flags dangling symlinks
as `ACTION:` (or `NOTE:` with `severity: note`). `bridge-health` treats only the documented down and degraded exits
as verdicts, while `agent-watch` and `slot-orphans` surface any failing pass,
could-not-check included. `vibe-talk-ready` wants `/readyz`, never `/healthz`,
because healthz is process liveness and passes while views answer 503.

`disk-nested-images` reports rather than enforces. The checker always exits
0, so the wrapper validates its JSON shape and requested teams before judging
gaps. It takes an explicit `top_coordinator` for the one named temporary
exception; there is no role guess, and sub-coordinators get slots like every
lane. Unknown names, unknown parameters, and bad thresholds refuse by name,
and `name` or `cadence_secs` may override the defaults on any entry.
Agent queues, services-current, and file freshness wait: the watcher already
owns queues and turnover rows, and freshness has `health_checks:` already.

`cadence_secs: 0` means every tick. A positive cadence means the reminder is
due when at least that many seconds have elapsed since its last evaluation.
Names must be non-empty and unique within reminders or health checks. Reminder
names are fired-state keys and therefore cannot contain whitespace or `=`, or
start with the reserved `__tick_hub_internal__.` namespace.
Unknown fields, wrong types, negative cadences or thresholds, reserved `<<`
mapping keys, and duplicate mapping keys are errors.

`depends_on` names other reminders in the same configuration. Unknown,
duplicate, self-referential, or cyclic dependency edges are errors. Every due
gate still runs. If a dependency exits 75 (`NO_RESULT`) or fails to complete
and the dependent gate is otherwise quiet, the dependent emits its own `NO_RESULT` as unevaluable and
does not consume cadence. A dependent that finds a real problem still emits it
verbatim; dependency metadata never suppresses a finding. Empty output or an
intentional zero selection does not imply `NO_RESULT`: only exit 75 carries
that meaning, and an execution error is incomplete coverage, never a pass.

A tick may declare a whole-tick budget with the top-level `deadline_secs`,
accounted in declared bounds rather than measured wall time. Each reminder
declares its worst case with `max_duration_secs`. In execution order, a
reminder starts only when its bound fits the budget that remains; otherwise
it emits a `SKIPPED:` record naming it and keeps its cadence, so the next
tick offers it again. A reminder with no declared bound charges nothing
against the budget. Gates that set `parallel: true` run serially in a tick
whose configuration declares a deadline or ordering edges, because each
start decision needs the remaining budget and the prerequisite outcomes
first.

`after` declares typed same-tick ordering edges:

```yaml
  - name: publish_report
    after:
      - name: refresh_cache
        require_success: true
```

The engine runs prerequisites first and breaks ties by configuration order.
Unknown, duplicate, self-referential, or cyclic edges are errors. An edge
whose prerequisite is absent this tick (not due, or flag-suppressed)
imposes nothing. A skipped prerequisite skips every reminder that runs
after it, transitively, and each skip names the dependent and the
prerequisite. With `require_success: true`, the prerequisite must also have
determined a verdict in this tick without an execution error and without
`NO_RESULT`, or the dependent is skipped the same way; an ordering-only
edge runs after its prerequisite whatever verdict it reached. `after` is
distinct from `depends_on`: `depends_on` never changes whether or when a
gate runs, while `after` orders execution and can skip a dependent.

An action emit requires a non-empty `skill`; its `fields` values are strings.
A note emit uses `title` as its text.

## One tick

```sh
tick-hub tick --config ops.yaml
```

This is a dry run: it evaluates the tick and prints records without writing the
advanced fired-state. Add `--flush` to persist it:

```sh
tick-hub tick --config ops.yaml --flush
```

The default fired-state path is `./.tick-hub/state`. Override it with
`--fired-state FILE` or `TICK_HUB_STATE`. `--now EPOCH` pins the non-negative
clock value for reproducible tests. `--current-tick-min N` requires a positive
cadence. Both numeric flags are bounded to signed 64-bit values. `--no-header`
suppresses the explanatory standard-error banner so standard output contains
only protocol lines.

The same atomic file also carries `__tick_hub_internal__.*` retry diagnostics
and optional scheduler driver timestamps.
These keys are managed by tick-hub, are never cadence timestamps, and are
pruned when their reminder is removed. In particular, unresolved template
rendering stores a consecutive count and first-failure epoch. Passing
`--driver NAME` (or setting `TICK_HUB_DRIVER`) records the driver's last-seen
epoch on `--flush` and emits an `ERROR:` whenever a different driver touched
the same fired-state within `--driver-window-secs` (default 7200), catching
accidental double-driving across cron, systemd timers, or agent schedules. As
with cadence, these updates become durable only with `--flush`; dry runs report
what would happen without mutating the file.

## Output records

Every standard-output line begins with a stable record type (the reminder
header's is `[tick-hub:`):

```text
HEALTH: newest_snapshot ok age_secs=120 threshold_secs=86400 detail="newest data snapshot"
NOTE: ops-state enabled=true tick_frequency_min=30 flags=maintenance_enabled=true
[tick-hub: refresh_cache · every 3600s]
ACTION: refresh-cache priority=normal title="refresh the shared cache"
NOTE: emitted 1 instruction(s) this tick
```

- `[tick-hub: NAME · SCHEDULE]` opens every group of records one reminder
  writes (its `ACTION:` or `NOTE:`, or its `ERROR:`, `NO_RESULT:` and
  `NO-SIGNAL` records, or its `CLEAN:` or `SUPPRESSED:` line), so a record
  forwarded to an agent always says which reminder sent it. `HEALTH:` lines
  name their check and carry no header. SCHEDULE is `every tick`, `every Ns`, or
  `every Ns at +Ms` for a phased cadence. The `actualize-tick-frequency` action
  opens with `[tick-hub: ops-state · every tick]`. The header is always written;
  nothing turns it off.
- `HEALTH:` reports the newest file matching a glob as `ok`, `stale`, or
  `missing`.
- `ACTION:` names one caller-defined handler and carries ordered `key=value`
  fields plus a quoted title.
- `NOTE:` is informational and requires no dispatch.
- `ERROR:` means a gate or its configured emission could not complete; that
  reminder is retried later.
- `NO_RESULT:` means a gate could not determine its condition, or a quiet
  dependent is unevaluable because such a gate is its declared dependency. It
  is neither a pass nor a failure and does not consume cadence.
- `SKIPPED:` means a due reminder did not run this tick: its declared bound
  exceeded the remaining tick budget, a prerequisite was skipped, or a
  prerequisite it required to succeed did not. It does not consume cadence.

If a fired reminder cannot render because a `{placeholder}` is unresolved,
tick-hub emits an `ERROR:` and a counted `NO-SIGNAL` action and retries the
reminder on the next tick without consuming cadence. The third consecutive
render failure, and every consecutive failure after it, adds another
`NO-SIGNAL` action carrying the count and first-failure epoch; it does not
replace or suppress the original records. Any later evaluated outcome that is
not a render failure clears that reminder's internal failure streak.

Consumers should dispatch only the record types they understand and retain
unknown fields for forward compatibility.

## Shell gates and captured values

A due reminder may run one shell gate. `when` selects the fire condition:

| Value | Fire when |
|---|---|
| `success` | The command exits zero. |
| `failure` | The command exits nonzero. |
| `nonempty` | Standard output contains non-whitespace text. |
| `always` | The command completed, regardless of status. |

With `capture: true`, lines in the form `key=value` become action fields.
Configured field values and titles may fill `{key}` placeholders from both
configured and captured fields. Only those templates are scanned: a captured
value is literal data, copied as written even when it contains braces.

With `relay: true` (mutually exclusive with `capture`), the gate command speaks
the record protocol directly. Each non-empty standard-output line that is a
valid `HEALTH:`, `ACTION:`, `NOTE:`, or `ERROR:` record is relayed verbatim
under the reminder's header, and each relayed `ACTION:` increments the tick's
instruction count. Any non-protocol stdout lines are collapsed into a single
`ERROR:` record without consuming cadence. Empty stdout is quiet (emitting
`CLEAN:` under `--report-pending` and consuming cadence). Under the default
`when: success`, a non-zero exit (other than 75, which always means
`NO_RESULT`) reports a gate error and `NO-SIGNAL` rather than reading quiet;
set `when: always` for commands whose non-zero exit accompanies relayed
records. A relay reminder may omit `emit:`.

```yaml
- name: queue_depth
  gate:
    cmd: printf 'count=12\n'
    when: always
    capture: true
  emit:
    kind: action
    skill: drain-queue
    title: drain {count} queued items
```

Captured values override same-named configured fields. A failed-to-start gate
emits `ERROR:` and does not consume the reminder's cadence. A timed-out
`capture: true` gate first emits one partial `ACTION:` (`outcome=PARTIAL`,
with `gate`, `key`, and `value`) per complete newline-terminated `key=value`
record it published, duplicates included, refusing any truncated trailing line
and keeping static literal configured fields; the `ERROR:` and `NO-SIGNAL`
records still follow, coverage is incomplete (never `CLEAN:`, cadence
unconsumed, a quiet dependent unevaluable), and `capture: false` emits no
partial records. Gate commands execute through `bash` and should be treated as
trusted config.

Gates run one at a time unless at least two due gates explicitly set
`parallel: true`. The production runner starts those permitted gates together
before the serial pass and still reports every result in configuration order.
Leave the field false unless the command can safely overlap every other due
gate: commands that update shared state, acquire the same lock, or depend on
another gate's side effects must remain serial.

## Per-host state and flags

An optional state file supplies a master switch, desired scheduler cadence,
label, and scalar flags:

```yaml
enabled: true
tick_frequency_min: 15
label: worker-a
flags:
  maintenance_enabled: true
  region: west
```

```sh
tick-hub tick --config ops.yaml --state host.yaml --current-tick-min 30
tick-hub state --state host.yaml --current-tick-min 30
```

All names in `requires_flags` must be present and truthy. A suppressed reminder
does not consume its cadence. When `enabled` is false, health and state records
still print but reminders do not run. If `--current-tick-min` differs from the
desired value, the state contributes an `actualize-tick-frequency` action.

## Inspect and convert

```sh
tick-hub list --config ops.yaml
tick-hub json --config ops.yaml > ops.json
tick-hub yaml --config ops.json > ops.yaml
```

Both encodings map to the same validated model. The conversion commands are
useful for validation and canonicalization.

## JSON, and where it isn't

`list --json` and `state --json` print one versioned document on standard
output and nothing else. The list document (`tick-hub-list/v1`) carries the
config path as given beside the canonical config the `json` command prints,
taken from that serializer rather than re-described. The state document
(`tick-hub-state/v1`) carries the typed state, the running cadence you
passed, and the protocol lines exactly as text prints them, so an
`actualize-tick-frequency` action can't be re-derived differently by whoever
reads it. Text output didn't move anywhere.

A refused line that asked for `--json` answers one `tick-hub-error/v1`
document at exit 2, with the words still on standard error, whether the
parser refused the line or an input did. Only the exact flag counts: a path
spelled `--json`, `--json=true` and anything behind `--` stay text, and the
flag stands after the command.

`tick` itself refuses `--json` before any gate runs, and that's deliberate.
A tick streams its line protocol and flushes each line as gates finish,
because callers run it under a time bound that kills it; one document at the
end would lose exactly what a killed tick had already determined. Parse the
lines, which are the stable contract, and ask the readers for JSON. The
conversion commands already print one encoding, and the catalog and guides
are text to read or copy, so they refuse the flag by name too.

Nothing is discovered, either. `--config` always names the reminder set,
because each manager owns its own and a tick runs the shell gates that file
declares, so walking up from the current directory could let a checkout
choose whose gates run. An empty path refuses rather than meaning a default:
`--fired-state=` used to persist to the default state, and `--state=` used to
read as no state at all. Help, `--version` and the hidden `--userguide` alias
stand alone, since half a command line shouldn't succeed; `userguide` is the
command to type.

## Command summary

| Command | Purpose |
|---|---|
| `tick` | Evaluate one heartbeat; write cadence state only with `--flush`. Pass `--run-log FILE` (or `TICK_HUB_RUN_LOG`) to append a JSONL run record. |
| `plan` | List due reminder headers only; runs no gates and writes no state. |
| `history` | Summarize and list recent ticks from the JSONL run log (`--hours N`, `--limit N`, `--json`). |
| `state` | Validate and render a per-host state file. |
| `list` | List configured reminders and health checks. |
| `json` / `yaml` | Validate and convert configuration. |
| `catalog` | List the common health checks you can activate by name. |
| `quickstart` | Print a runnable introduction. |
| `userguide` | Print this guide. |

Every command's `--help` stands alone beside its command, and the top level
supports `--version`. Exit 0 means a tick ran (its `ERROR:` lines included)
or a reader printed, and 2 is a bad line, config or state, or a fired-state
that would not persist.

## Operational guidance

Run exactly one scheduler entry at a cadence no slower than the shortest
important reminder. Use `--flush` in that real scheduler entry, but omit it in
manual previews. Keep the state file on persistent storage and do not run two
flushing invocations against the same file concurrently. Keep action handlers
idempotent: an interrupted process may emit an action before its state write.

## License

MIT
