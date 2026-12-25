---
title: 'strict-disk-cli: the checker reads the configuration wrkslots reads, and a crash becomes a gap'
status: closed
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- cli
- validation
created_at: 2026-12-24T02:44:51+00:00
updated_at: 2026-12-25T05:07:13+00:00
closed_at: 2026-12-25T05:07:13+00:00
---

# Description

[galaxy-preview mu-shadow] The strict-disk checker is the next light CLI
slice, and the lead finding is that it judged a configuration nobody
had written. It hardcoded `worktrees/slots` and `worktrees/.slots-image`
and read the first `worktrees_image` section it could find with a regex,
so a direct layout read as unmounted with every slot plain, a configured
`worktrees_dir` or a flat layout pointed it at the wrong directories, and
a `.wrkslots.local.yml` that scoped the image to another machine changed
nothing at all. A checker whose whole job is refusing false health
shouldn't manufacture either kind of error.

Probing the old code over fixtures found the rest quickly. The machine
scope was a substring test, so a host whose name prefixes a listed one
counted as listed, and the block form of `machines` wasn't read at all.
Any mount over a slot counted as an image mount, tmpfs included, a
coordinator-only profile file passed, `build_cache_root: none` became a
relative directory named none, and a symlinked project root found none
of its own mounts because the mount table only carries real paths. On
the line itself, `--team noequals` traced back after the host probes had
already run, `--te a=/root --i -1` parsed by abbreviation and then traced
back in `time.sleep`, a second `--io` silently won, help listed three
bare option names, and a missing systemctl or a FIFO where a config
belongs crashed or hung a check the scheduler then couldn't tell apart
from one it never ran.

## Why this slice, and the number

A fresh survey picked it, and the survey read assignments rather than
the repository alone. Across 702 local branches with a delta since
Dec 18 the checker, its skill and its tests have no overlapping branch
at all, and the real selector prices the slice at 49 steps. The tick
delivery template is cheaper at 35 but its argv belongs to a timer, the
namespace init is protocol at 70, the profile report is 62 with four
recent branches carrying its shipped dagrun code, and the vibe-talk
local clone lands near 300.

The number came from the assigned survey starting at 3422. It covered
2,220 refs, 17,327 commit messages and 666 worktrees, beside 24,316
agentctl files covering the records, purposes and pending, in-flight
and processed queues, 11,904 scratch notes and 21,976 lane directory
names. #3422 log-archive-cli was the only spent number in the range, and
#3423 appeared only where that slice said the next survey wants it or
later. Main moved during the survey, so the recheck ran again at
7e3e3a1be34c before the claim went into the coordinators' queues. A full
scratch walk still isn't practical, since those cold trees run to about
120 GB, so the scope is where assignments actually live. The next survey
wants #3424 or later, checked fresh.

## What changes

- The checker reads the keys it judges the way wrkslots reads them. That
  means the configured `worktrees_dir` and `layout`, the machine identity
  with `WRKSLOTS_MACHINE` first and absent or `auto` meaning the short
  host name, the image section in either layout, and the local override
  with its version floor, its allowlist and its regular-file rule. The
  script can't import wrkslots' YAML reader, because the skill travels
  without the package, so its own parser reads those keys exactly and
  fails closed on a form it can't read, while other sections keep
  whatever shape wrkslots allows them. Comments and strings still can't
  configure anything, a duplicate key refuses, JSON configurations work,
  and whether Git tracks the override stays unjudged rather than implied,
  since those semantics are easy to copy wrong and a wrong copy would
  manufacture gaps on healthy teams. A cold review then found the parser
  still crashing where wrkslots reads happily: `0755` is documented YAML
  for 755 but Python's base-0 reader refuses a leading zero, a number
  with thousands of digits trips the integer-string limit in a judged
  key, in the version floor and on the command line alike, and a flow
  value nested a few hundred deep raised RecursionError. Decimal, hex
  and octal now read the way wrkslots' reader takes them, every
  conversion carries a digit bound before it, nesting has an explicit
  bound, and an empty flow entry doesn't vanish, so `[host-a,,]` isn't a
  scope nobody wrote. Three judged keys also follow wrkslots now that
  didn't: neither configuration file may be a symlink, the image has to
  live outside the slots it mounts -- judged on real paths, before the
  machine scope -- and every mapping on the way to an allowlisted
  override leaf has to be a mapping on both sides of the merge, because
  absent and null aren't the same answer. The review's smaller fidelity
  notes landed too: a byte order mark strips, `.inf` is a float, and the
  machine has to be a name wrkslots accepts.
- A mount has to be the image it claims to be. The direct layout expects
  the btrfs image at the slots directory with no mount over a slot, the
  bind layout expects every slot bound from that same loop device, and
  the loop's backing file has to be the configured image, since the right
  mount point holding another team's image isn't proof. Per-slot ext4
  images count whether a kernel loop or fuse2fs serves them, while an
  Eden FUSE mount and a tmpfs don't. The slots and control directories
  themselves get an existence and symlink judgement, component by
  component below the root, because a missing slots directory used to
  list as a team with no slots and nothing wrong; the broken directory
  is a gap beside the mount proof rather than a refusal of the whole
  configuration, and nothing lists through a link. Each slot entry is
  judged the same way, so a symlinked slot -- dangling, or pointing at
  a file, or walking out of a direct image onto home -- is named
  instead of compliant, and an entry nobody could inspect isn't a
  proved slot. Agents are attributed by the configured slots directory under the longest matching real root, so a
  path that merely contains the old hardcoded spelling isn't a slot.
- The whole line is judged before any host probe runs. At least one team
  is required, names and real roots are unique, `unattributed` stays
  reserved for agents outside every team whatever a caller calls theirs,
  only exact spellings count, no scalar repeats, `--io` is plain decimal seconds from 0 to
  3600, and `--top-coordinator` needs its `NAME=CWD` shape instead of
  silently exempting nobody. Help can't hide a bad option beside it, and
  it finally names defaults, bounds, exit codes and examples.
- JSON stays the only shape, and `--json` names that same document. The
  callers that schedule this checker already judge its JSON without a
  flag, so a human default would break them silently rather than
  politely. A report still exits 0 however many gaps it names. A bad
  line prints one `strict-disk-error/v1` document with the same words on
  stderr and exits 2, an answer that can't be written exits 2, and a
  signal earns 130 or 143 including while a final document is blocked on
  a full stdout pipe, because the refusal document sits inside the same
  protected region as the report.
- Anything the checker can't check becomes a named gap. Documents are
  regular files read with a bound, so a FIFO refuses instead of hanging
  and an oversized config doesn't size the checker's memory. Systemctl,
  pgrep and Eden probes carry timeouts, storage.conf is read from its
  `[storage]` section, and an I/O sample with a missing cgroup, an
  unreadable counter or a counter that went backwards says it's
  incomplete instead of reading as quiet.

## What deliberately didn't change

There's no `adv`, no `-C` and no tutorial command, because this is one
read-only script inside a skill and the skill is its guide. The report
keeps its teams and gaps shape with additive checks, the top-coordinator
proof didn't move, I/O sampling stays opt-in, and the checker still
reports rather than enforces. Two I/O limits stay stated in the help and
the skill: deleted cgroup scopes vanish between samples, and direct home
writes include loop writeback. A direct slot also isn't proved to be a
subvolume rather than a plain directory inside the image; a plain
directory at least spends the image's bytes under its cap, so the mount
and its backing are proved and wrkslots' own doctor owns the subvolume,
while a symlink is where that reasoning stops. A read-only image mount
still reads compliant, which is true for encapsulation and matches
wrkslots' own classification. The digit and nesting bounds are tighter
than wrkslots' own limits, so a 65-digit size or a flow value nested 33
deep gaps here where wrkslots would load it; that's the stated price of
a parser that fails closed rather than guessing. The skill no longer
claims host mounts, or units enabled and ordered first, since the
checker proves neither.

## Evidence

The file runs 97 cases over local fixtures. Of the first 51, 49 failed
against the old code, though a few of those reach seams the old script
didn't have rather than judging its behaviour, and 42 of the 46 cases
the cold review added failed against the reviewed tip -- the rest are
guards for spellings that already worked. The pipe cases wait on a marker written
from inside the checker just before the blocked write, so a hot machine
changes which equivalent moment a signal lands in and not the outcome.
Nothing here proves a live host: the mount tables, loop backings and
process trees are fixtures, and whoever lands this still owes one real
run against a team in each layout. The selected 49-step plan is the
farm's, held until a cold review says READY at the tip.

## Resolution

[galaxy-preview] The slice landed in
`85846f3518c67d8d0d3a740c5a1e38cb9ce65dd3`. The one admitted gate is the
landing credit, not any standalone farm: run `1798172592296439842-dec2c309`
passed 143 of 143 selected steps on `c19cd94f59d55c3a4c545c4ff9a735f06ef3c37a`
(tree `ccf92c466ba889d00477915b35df138383ed7060`) over
`78cea9617ff1aadad0cb3cd902e292479fd32560`, with no failed, aborted or
runtime-skipped step and nothing waived. The gated tip itself then landed on
main as `c19cd94f59d5`. In that gate `test_strict_disk_checker.py` passed 97
cases inside `python.tick-hub.test`, which passed whole.

What stays unverified is live proof, and it's still owed: one real run against
a team in each layout. The fixtures build their own mount tables, loop backings
and process trees, so the gate says the checker reads the configuration
wrkslots reads and turns a crash into a gap on fixture evidence, and it doesn't
say a live host agreed. This issue closes because the change it's about is
delivered and gated.
