## Installation and library use

```sh
cargo install dagrun
```

Rust 1.85 or newer is required. The crate installs both binaries. For library
use, declare the dependency; the crate and its import name are the same word:

```toml
[dependencies]
dagrun = "0.33"
```

```rust
use dagrun::{dag_from_yaml, to_ascii};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dag = dag_from_yaml("steps: []")?;
    println!("{}", to_ascii(&dag, None));
    Ok(())
}
```

Public modules cover containment, CPU reservations, resource sizing, profile
summaries, deterministic planning, scheduling, serialization, and
visualization. The `run_dag` function is the explicit uncontained scheduler;
`run_dag_boxed` applies a caller-supplied cgroup manager when present. The
console command establishes and verifies the outer systemd scope. Enforced
containment requires Linux with cgroup v2 and a delegated systemd user scope.
`run_dag(..., combined_limit)` and `run_dag_boxed(..., combined_limit)` treat
that argument as a compatibility combined active-step and per-step-width limit.
Use `run_dag_limited(..., max_steps, max_cpus, ...)` or a boxed limited variant
to choose the two values independently. Without an externally established outer
quota, these helpers do not cap aggregate CPU bandwidth or serialize overlapping
widths. `cap_config_max_cpus` applies the same per-step cap to runner-controlled
commands without starting a run; it leaves
self-managed fixed widths unchanged so the run helpers can refuse an
over-budget command truthfully. Modeled memory packing is in the CLI
`--max-mem` path. The public library wrappers take no memory budget.
The low-level `allocate_widths(...)` helper returns
`Result<HashMap<_, _>, InfeasibleAllocationError>`; 0.15 makes an over-budget
self-managed fixed command an explicit error rather than an executable-looking
width map.

A `github-artifacts:<name>[#<owner/repo>]` profile backend runs `gh` to list
and download artifacts, and this edition resolves no identity of its own: it
reads no account and no host at all, and it doesn't use the resolver. It does
resolve the programs its sync backends spawn, though, and it still canonicalizes
them. `gh`, the `unzip` a download needs and the `git:` backend's `git` each name
the canonical first executable in a nonempty `PATH` entry or refuse by name, so they
get the nonempty-entry resolution without the resolver's identity judgment, and an
empty entry can't run the working directory's copy. The canonical target has a price
on an ordinary `PATH`: a `git`, `gh` or `unzip` that's a symlink to a dispatching
shim loses the name it dispatches on, because this edition hands the spawn the one
binary behind the symlink, and a real shim then runs the wrong tool or refuses.
Keeping an entry's file as spelled fixed that name at the generic spawns
elsewhere, and nobody should read that fix as covering this edition's sync
spawns, which still canonicalize. That spelled answer in the other edition
isn't byte-for-byte, either: pathlib drops a leading `./` (and any `.`
component) and collapses repeated slashes, apart from exactly two at the
front of an absolute entry, and a relative entry anchors to `Path.cwd()`,
the kernel's physical directory, so a process that arrived through a
symlinked working directory anchors to its target. A `..` stays in the
answer for the kernel to walk, and neither the file nor its basename moves.
A shipped resolver test there pins the yielding and walking halves, since a
symlink loop in one node, in two or as the entry itself yields to the working
copy behind it, and `linkdir/../tools`, where `linkdir` points outside the
working tree, refuses because the kernel walks the symlink before the `..`,
where folding by hand would have found a planted copy. A non-UTF-8 entry
survives as bytes here, and a relative entry counts from dagrun's own directory rather than from the fresh checkout the
child runs in. That last one is a break worth knowing about, since a relative entry
that used to find `git` beside the checkout now finds whatever stands beside the
process, or nothing. Choosing the file before the spawn also means the first
executable regular file wins, so a copy the kernel can't run shadows a
working one behind it rather than letting a search move on, while a directory, a
non-executable file, a dangling symlink, a loop or a fifo still yields. A backend
that can't resolve or start its program degrades — a download plans from the local
store and an upload warns — so the run exit stays whatever the steps earned. A slash
name stands as spelled wherever a caller can supply one, which the git backend
isn't: both editions hardcode `"git"` there, so no caller can name `./git` or
`/opt/tools/git` for a publish, and choosing that file means putting its directory
before any other nonempty `PATH` entry holding an executable `git`, not necessarily
first in `PATH`. The URL, branch and subdirectory stay the caller's explicit
configuration. This edition's version stamps are compiled in, but the git that
labels a perf row still spawns bare, and dagrun outside sync still spawns bare
names beside it — `systemctl` and `systemd-run` for its scopes, `bash` for an
unboxed step, `getconf` and `b3sum`, with `sudo` as a bare prefix when a
profiler asks for it. The profilers themselves aren't bare or as spelled,
though, and they're the exception to the slash sentence above: the preflight
canonicalizes the requested `perf` or `wprof` in both forms, a slash name
outright and a bare name after finding the first executable on `PATH`, so a
shimmed profiler loses the name it dispatches on just as a sync program does.
That search isn't sync's nonempty-entry one, either, which means an empty
entry can still find the working directory's copy before canonicalizing it.
The other edition splits the forms instead — `shutil.which` as spelled for
a bare name, `Path.resolve()` for a slash one — and its guide says so.
Dagrun's pid-namespace wrapper is stricter than the resolver
and searches absolute entries only. Only the first word of a configured command
is anyone's to resolve, so a step's own shell command searches `PATH` on its own
terms. A declared wrapper such as
`gh-team` in a nonempty entry before any other entry holding `gh` is therefore
what covers the artifacts
backend, and that wrapper needs `$GH_PACED_ACCOUNT` set to
the login it should prove, with `$GH_HOST` and `$GH_TEAM_HOST` naming the host
under one rule; an invalid or disagreeing host refuses there, in the wrapper,
since dagrun itself never reads one. A plain `gh`
standing where that first executable `gh` stands instead runs unpaced as
whichever login gh holds
active. The `git:` backend is networked git rather than a GitHub command, so it
authenticates however git's configuration says.
