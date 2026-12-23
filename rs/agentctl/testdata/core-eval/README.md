# Old-record fixtures for the core eval

These registries weren't written by hand. Each one is what a released
`agentctl` left behind when `scripts/agentctl_core_eval.py` ran it for real
in the core eval's clean environment, against the same fake stream-json
`claude`, and then killed its wrapper in the middle of a turn. The eval
reads them back with today's binary, because section 8.3 of the lifecycle
design wants pre-assignment records to keep working in place: no migration
demanded, no assignment field invented, and an archived lane that stays
stopped and revivable instead of becoming finished.

That distinction is the whole point of keeping them. A record typed out
from today's shape with fields deleted would only test somebody's guess
about an old version.

## Which three, and what else was there

The capturing host held 30 services snapshots under
`~/.local/state/agentctl/services/snapshots/*/bin/agentctl` on 2026-12-23.
Ordered by each snapshot's own `built_at`, with the version each binary
printed for `--version`, they run from 0.1.0 on 2026-12-08 to 0.49.5 on
2026-12-22. The fixtures are the first, the fifteenth and the last, which
is the oldest, the middle and the current snapshot rather than three
versions chosen because they looked interesting.

| # | Built | Version | Snapshot |
|---|---|---|---|
| 1 | 2026-12-08 | 0.1.0 | `72ebca11c0d9` |
| 2 | 2026-12-08 | 0.1.0 | `db0f7488ce40` |
| 3 | 2026-12-08 | 0.1.0 | `5d0b8a4fb1dc` |
| 4 | 2026-12-09 | 0.1.0 | `6b9592cb2845` |
| 5 | 2026-12-09 | 0.2.0 | `d03f544f0d24` |
| 6 | 2026-12-09 | 0.2.0 | `19752304a072` |
| 7 | 2026-12-11 | 0.2.0 | `643f02ee5c2c` |
| 8 | 2026-12-12 | 0.2.0 | `e18f423b963a` |
| 9 | 2026-12-12 | 0.2.0 | `bbf2613ad0f8` |
| 10 | 2026-12-12 | 0.2.0 | `d84943916408` |
| 11 | 2026-12-12 | 0.2.0 | `2f7ce702c943` |
| 12 | 2026-12-12 | 0.2.0 | `484e85be7bf0` |
| 13 | 2026-12-13 | 0.2.0 | `7f174175789c` |
| 14 | 2026-12-13 | 0.2.0 | `75532e414079` |
| 15 | 2026-12-14 | 0.5.2 | `28d7a5e5c2de` |
| 16 | 2026-12-15 | 0.10.0 | `4cfeb681c214` |
| 17 | 2026-12-15 | 0.14.1 | `2d2242218354` |
| 18 | 2026-12-15 | 0.14.2 | `0effcbfcb78e` |
| 19 | 2026-12-15 | 0.16.0 | `ae4ca19c8b83` |
| 20 | 2026-12-15 | 0.20.7 | `a563cde7fed5` |
| 21 | 2026-12-16 | 0.28.0 | `d1ebf696c5cb` |
| 22 | 2026-12-17 | 0.31.0 | `0ba951b43784` |
| 23 | 2026-12-17 | 0.38.0 | `a449f06f985c` |
| 24 | 2026-12-17 | 0.39.0 | `42a121b6cfc6` |
| 25 | 2026-12-18 | 0.41.0 | `8f0e83fb38d3` |
| 26 | 2026-12-19 | 0.42.0 | `896802aa1a81` |
| 27 | 2026-12-20 | 0.42.0 | `53ea06374924` |
| 28 | 2026-12-20 | 0.42.1 | `7b7021057d54` |
| 29 | 2026-12-21 | 0.43.0 | `ded54b4715de` |
| 30 | 2026-12-22 | 0.49.5 | `6e8c7e864db2` |

Two limits follow from that table, and nobody should read more into these
fixtures than they carry. They span two weeks, so there's no
pre-layout-2 registry here and nothing from before the services snapshots
started. All three records also say `"schema": 1`, so what actually
changed between them is smaller than the version numbers suggest: 0.5.2
gained the identity, direct-report, viewer and watcher lock files, and
0.49.5 gained `slot_path` and `slot_checkout_alias` on the record and its
launch spec.

## What's in a fixture

`registry/` is the headless walk. A standing `worker` answered prompts,
took one queued behind a held turn and delivered it when the turn ended,
and still holds four processed queue entries and one pending prompt, since
the capture queued a last prompt behind a second held turn and then sent
SIGKILL to the wrapper and the fake harness. The event index still says
`last_seq` 30 beside 32 events, which is exactly the state a crash leaves.
A `reviewer` said `DONE:` in prose, an operator stopped it anyway, and its
archived generation and lineage are here with two processed entries.

`pinned-registry/` exists because of a defect. Every one of these binaries
accepted `start --mode headless --pinned`, exited 0, and wrote no `pinned`
key at all, in the record or in status, so a headless lane couldn't be the
persistent lane the flag promised. A pane start in the same clean
environment refused with exit 75, there being no Herdr, but it retained
its `launch_failed` record, and that record does carry `"pinned": true`.
That's the only pinned record any of them writes here, and the fixtures
keep it rather than pretending the headless flag worked.

`home/.claude/` holds the transcripts the fake harness wrote, so `history`
points at a file that exists once the eval stages the fixture. The
manifest carries the binary's version, commit and sha256, every command
the capture ran with its exit and stderr, what the capture observed, the
redaction counts, and a hash and mode for every file, plus the directories
and their modes, since git keeps neither empty directories nor modes and
agentctl refuses a registry other people can write to.

## Redaction

The capture rewrites identity as text, consistently, in paths and
contents alike. The capture root becomes `/core-eval-fixture`, sender
headers become `[from fixture@fixture-host via agentctl]`, session and
input uuids and the boot id become sequential fixture uuids, pids go
wherever they sat, including inside agent tokens and queue ids, and the
executable device and inode, process start ticks, lineage line ids and
argument digests follow. One real value maps to one fixture value
everywhere, a token keeps its timestamp, and the capture proves that every
JSON and JSONL file kept its parsed shape, keys in order and leaf types
included. It then refuses the fixture if the capturing root, host, user or
home directory, or a local absolute path, or a sender that isn't the
fixture's, survived anywhere, manifest included.

What stayed is what a reader of an old registry needs: formatting, key
order, float spellings, real capture timestamps, the binary's own commit
in the event log, the prompts, and every field the binary chose to write
or leave out. The capture timestamps are 2026-12-23, not the snapshot
dates, because that's when these binaries ran. The one thing git can't
keep is the dead control socket, and the manifest names it as omitted;
today's binary removes a stale socket itself, so inventing one at staging
time would only teach the eval to forgive a mutation.

## What won't run

- **No old pane ever launched.** The clean environment has neither Herdr
  nor tmux, and linking the host's tmux in wouldn't have helped, because
  these binaries resolve an interactive harness from fixed install
  locations rather than PATH. A pane walk would have launched whatever
  real harness the capturing host had, or none. Both starts are recorded
  in each manifest with their exit 75 refusals. The tmux attempt retained
  the same `launch_failed` shape with tmux in the backend field, so the
  fixtures keep one pinned pane record and name that refusal instead of
  carrying a second copy.
- **Doctor won't run over the pane registry today either.** It exits 69
  with `Herdr executable not found: herdr`, so the eval lists and statuses
  the pinned record and asserts that refusal by name. The headless
  registry in the same fixture does doctor, exiting 1 with
  `wrapper-not-running` as its only finding.
- **The two older binaries couldn't doctor their own registry.** At
  capture time 0.1.0 and 0.5.2 both exited 69 over a purely headless
  registry because Herdr wasn't installed, while 0.49.5 reported it clean.
  Each manifest records that exit, and today's doctor reading all three is
  a real change in behaviour rather than a fixture that was smoothed out.
- **There's no assignment field to read as unknown.** `assignment` is
  still an unrecognized subcommand, so the eval asserts the absence of an
  assignment key at any depth of every answer about these records. An
  explicit unknown can only be asserted once the field ships.
- **Nothing here covers enabling reporting in place, a live old wrapper,
  approvals, slots or chat.** The wrapper is dead on purpose, since reading
  what a crash left is the case an upgrade actually meets.

## Reading and recapturing

The ordinary eval stages each fixture under its own root, repoints the
placeholder, and runs `list`, `status`, `tail`, `doctor`, `history` and
`revive --archived --dry-run` against the headless registry, then `list`,
`status` and the refused `doctor` against the pinned one. It hashes the
staged tree before and after, and a read that rewrites or removes a
captured file fails the eval, while an empty lock file today's binary
takes out gets named in the receipt. In the run that shipped these
fixtures nothing was added at all.

Capturing is the same script, so the clean environment and the fake can't
drift away from the eval that reads the result:

```sh
python3 scripts/agentctl_core_eval.py \
    --agentctl ~/.local/state/agentctl/services/snapshots/72ebca11c0d9/bin/agentctl \
    --root ~/agent_scratch/s10c1 \
    --capture-old-record rs/agentctl/testdata/core-eval/0.1.0 \
    --snapshot-built-at 2026-12-08T16:05:48Z
```

The root has to be short, since Linux caps a Unix socket path at 108
bytes, and it has to be one the capture may keep. Never point a capture at
a real registry: it starts agents and kills a wrapper, which is only safe
in the disposable root it built itself.
