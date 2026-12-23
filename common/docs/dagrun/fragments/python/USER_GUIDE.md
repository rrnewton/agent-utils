## Installation and library use

```sh
python3 -m pip install dagrun
```

Python 3.10 or newer is required. Installation provides both console commands,
the typed `dagrun` package, and this guide as package data. The distribution and
the import name are the same word.

```python
from dagrun import DagConfig, Step, to_ascii

dag = DagConfig(steps=(Step("build", "app", "compile", "make build"),))
print(to_ascii(dag))
```

The package also exports strict JSON/YAML conversion, resource sizing,
pluggable containment and metrics protocols, plan construction, and profile
analysis. The `run_dag` library function is an explicit process-group-only
scheduler unless the caller supplies an enabled `CgroupManager`. Use the
console command on Linux with cgroup v2 and a delegated systemd user scope when
the package should establish and verify containment for you.

`run_dag(..., jobs=N)` treats `N` as a compatibility combined active-step and
per-step-width limit unless `core_budget` is supplied. Use
`run_dag_limited(..., max_steps=S, max_cpus=P)` for explicit independent
limits; the former `cpu_jobs=P` keyword remains a compatibility alias. A
pre-0.13 outer-fan-out-only library caller should migrate to the limited API and
choose both values deliberately. These library calls do not establish an outer
CPU quota: without caller-supplied containment, `max_cpus` caps individual
runner-controlled widths but does not cap aggregate bandwidth or serialize
overlapping widths. `run_dag_limited(..., max_mem_bytes=B)` adds modeled
in-run memory packing, with no outer cgroup established by the call. `run_dag`
has no such keyword.
The low-level `allocate_widths(...)` helper raises
`InfeasibleAllocationError` when a self-managed fixed command width exceeds
its core budget; 0.15 makes that refusal explicit instead of returning a
fictitious executable width.

A `github-artifacts:<name>[#<owner/repo>]` profile backend needs a GitHub
account configured outright whenever gh-paced is available, because whichever
login happens to be active on a shared machine isn't a configuration. Set
`$GH_PACED_ACCOUNT` to the login whose stored credential the backend should use;
`$GH_HOST` and `$GH_TEAM_HOST` name the host it's stored for under one rule,
each validated and normalized, a disagreement or an invalid host such as `.`
refusing, and neither meaning github.com. Gh-paced then proves that login from
the local credential store before it lists or downloads anything, and a missing
login refuses rather than falling back to the active account. An explicit
`$AGENT_UTILS_GH` wins as a choice and carries no added environment, although a
bare first word still has to resolve to the canonical first executable in a
nonempty `PATH` entry or refuse by name, since naming a program isn't a reason
to let a spawn read an empty entry as the current directory. A bare
`$GH_PACED_REAL_GH` resolves the same way before it's judged, and that judgment
scans any readable file that isn't a plausible ELF binary, shebang or not, since
gh-paced's pre-exec spawn retries a file with no exec format through a shell once
it gets it. Only a header whose class, encoding, type and program-header table
all agree skips the scan, and that skip is a heuristic rather than a proof the
kernel could load the file. A crafted header satisfying every checked field —
for example a foreign machine, a newline in the identification bytes, and one
zeroed in-file program header — in front of a shell script skips the scan too;
the kernel answers `ENOEXEC`, gh-paced's pre-exec spawn retries the file through
`/bin/sh`, and the script runs under whatever account it names. It belongs with
the hostile-configuration limits beside a pacer copy and a symlink alias, not
with the accidental wrappers the scan stops. Every Python *GitHub* transport judges its `GhCommand` again
at the spawn seat, this artifacts backend included, before gh's own arguments join the line, because a
command's `argv` is a list a caller can clear after construction. The other
Python spawns in this area carry no `GhCommand` at all. Only the first
word is the program, so the `gh` inside `env FOO=1 gh` or a caller's own
wrapper still searches `PATH` on its own terms, and the override and
no-account routes read no host at all, whatever ambient variables travel with
them. With an
account configured but no gh-paced anywhere, `gh` answers only when the first
one in a nonempty `PATH` entry declares the `# gh-paced-wrapper/v1` contract, so
a plain `gh` refuses naming the account and its remedies; without an account,
plain `gh` still answers for a tool installed alone, neither paced nor
identity-proved. A resolver refusal degrades the backend rather than failing
the run, so dagrun's run exit doesn't move. The `git:` backend is networked git
rather than a GitHub command, so it authenticates however git's configuration
says, and it carries no `GhCommand`. It resolves git in this parent process to the
first executable in a nonempty `PATH` entry, under the name that entry spells it by,
and it refuses by name when no such entry holds one. Keeping the file as spelled
matters on an ordinary `PATH`, not only an empty, relative or unset one: a `git`
that's a symlink to a dispatching shim starts as `git` in `argv[0]`, where the
canonical target this guide first described started it under the shim's own name and
the shim ran the wrong tool or refused. A relative entry is anchored to the parent's
directory before it comes back, without resolving symlinks or folding `..` away, so
the child's checkout can't choose the program after all. As spelled isn't
byte-for-byte, though: pathlib drops a leading `./` (and any `.` component)
and collapses repeated slashes, apart from exactly two at the front of an
absolute entry, and the anchor is `Path.cwd()`, the kernel's physical
directory, so a process that arrived through a symlinked working directory
anchors to its target. A `..` stays in the answer for the kernel to walk, and
neither the file nor its basename moves. The other edition's sync
resolver still canonicalizes, so its `gh`, `git` and `unzip` still lose a shim's
name, and its profiler preflight canonicalizes `perf` and `wprof` in both
forms beside them; the shim fix doesn't cover every spawn. Only the
gh-judgment seats in this edition ask for the canonical file explicitly — a `GhCommand` at construction and at
the spawn, `$AGENT_UTILS_GH`, a configured or discovered real gh, gh-paced, and the
wrapper or plain gh — because the spawn there has to run the file that was judged.

The child runs in the fresh checkout, so resolving in the parent is what stops an
empty entry from running a `./git` the fetched checkout planted for the add, commit
and push after checkout. A relative entry counts from the parent's directory rather
than from that checkout, which is a break worth knowing about: an entry that used to
find git beside the checkout now finds whatever stands beside the process, or
nothing. A slash name stands as spelled at these resolver seats wherever a
caller can supply one, which the
git backend isn't: both editions hardcode `"git"` there, so no caller can name
`./git` or `/opt/tools/git` for a publish, and choosing that file means putting its
directory before any other nonempty `PATH` entry holding an executable `git`, not
necessarily first in `PATH`. The URL, branch and subdirectory stay the caller's
explicit configuration. The old bare-git limit is retired. Dagrun's git stamps
resolve the same spelled way its git backend does — both version stamps and
`_git_sha`, which labels a perf row from the caller's own directory and answers
`unknown` when no nonempty entry holds git. One limit comes with choosing the file
before the spawn, stamps and sync git alike. The first executable regular file wins
whether or not the kernel can run it, so a shebangless `git` answers `ENOEXEC` and
one whose interpreter is missing answers `ENOENT`, shadowing a working copy behind
it where a bare `execvp` search moved on; a stamp answers `unknown` for that failure
and the backend degrades on it. A directory, a non-executable file, a dangling
symlink, a loop or a fifo still yields to the next entry. A shipped resolver
test pins that loop and the `..` walk rather than leaving them to a probe,
since a loop in one node, in two or as the entry itself yields to the working
copy behind it, `..` stays in relative and absolute answers, and
`linkdir/../tools`, where `linkdir` points outside the working tree, refuses
because the kernel walks the symlink before the `..`, where folding by hand
would have found a planted copy. Dagrun outside sync and
those stamps still spawns bare names. `systemctl`,
`systemd-run` and `ps` serve its scopes, `bash` runs an unboxed step, `sudo` is
a bare prefix, and `b3sum` comes through `shutil.which`, which keeps a shim's
name. The profilers split by form, and neither form goes through the
nonempty-entry resolver: a bare `perf` or `wprof` comes back from
`shutil.which` as spelled, empty entry as the working directory included,
while a slash name goes through `Path.resolve()` and canonicalizes, so a
shimmed profiler named by path loses the name it dispatches on. The other
edition doesn't split them at all, since its preflight canonicalizes both
forms. Dagrun's pid-namespace wrapper is stricter than the resolver and
searches absolute entries only. Other tools keep bare-`git` version stamps
altogether, so the empty-`PATH` claim still isn't tree-wide.
