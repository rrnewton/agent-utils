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
scans any readable file that isn't a plausible ELF binary, shebang or not, since a
spawn retries a file with no exec format through a shell once gh-paced gets it. Each
spawn judges the command again before gh's own arguments join the line, because a
command's `argv` is a list a caller can clear after construction. Only the first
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
says, and this edition still spawns bare `git` there; the empty-`PATH` claim
isn't tree-wide.
