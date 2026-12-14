---
title: 'lean-hook-shell-escapes: plain forms refuse, the registry does not move, and ordinary reads stay'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T02:40:16+00:00
updated_at: 2026-12-14T02:40:16+00:00
closed_at: 2026-12-14T02:40:16+00:00
---

# Description

[spacecraft-preview] The coordinator-lean hook (#2322
agentctl-coordinator-lean-headless-profile) judged several plain words
differently from Bash, GNU getopt, Git and clap. The audit probed the
real hook and the same shapes in its own directory, repository,
loopback listener and registries on `origin/main` `71679fb53` (agentctl
0.4.7): `agentctl interrupt lane --registry /other` interrupted, in
another team, a lane proved in this one, because every global is
clap-global and the registry check stood only before the subcommand; a
bare command resolved an ambient `AGENTCTL_REGISTRY` or the nearest
ancestor instead of the registry checked; `sort --out=FILE`, `tail
--fol`, `date --s`, `file -C`, `printf -v`, `uniq *`, an input
redirection from `/dev/tcp/` and `git grep -Oscript` all passed, the
writing and connecting ones doing their work; a configured extra
command matched a program of that name anywhere; and `uniq -w 5 FILE`,
`rg --pretty`, `sed -ne 1p FILE`, `agent-teams --json status` and `git
log --output-indicator-new=x` refused ordinary reads. The number was
free across 909 refs and 409 worktree heads when checked (991 unique
tips, 635 unique issue trees), with #3051 kill-pid-state-failures in
flight. Held work is excluded apart from the guide, matrix, changelog
and version copies; no `cli.rs` argument is needed on the bound below.

The bound decides the slice, and it is #2994
fleet-command-guard-hook's, as #2999 command-guard-recursive-roots
states it: an opt-in accident guard for a cooperative lane, not a Bash
or tool parser and not security. It applies here although lean is an
allow-list, because the profile's job is that a coordinator answers and
steers while a hands lane works, not that a determined model is
confined; the Bash ceiling the harness enforces is the part that holds
whatever the words mean. What ships is the simple slips, fail-closed
only where cheap and no ordinary call lost. The audit's exotic layers
are dropped, not deferred as acceptance criteria: a dynamic-word ban
over every ruled program, Git, agentctl and agent-teams (a manufactured
`$_` or ambient value becoming `-delete` or `--output`, at the price of
`rg x *.rs` and `git log "$REV"`), proving which binary a path or a
caller-chosen backend option names, and pinning a bridge, teams or
repository configuration the policy does not know. Three cheap cases
sit inside the bound although a word or a path is involved: `printf -v`
is the assignment spelling a plain assignment already refuses, the
`uniq` operand count is what decides its output file, and an extra
command's prefix is the one command the policy itself names.

# Design

`rs/agentctl/src/lean.rs`, its hook integration test, the guide's lean
paragraphs, the harness matrix wording, changelog and version copies.
Claude only, the Python edition refusing lean launches; no harness cell,
profile key, hook argument, tool list or Bash ceiling moves, and the
command guard's shared `shell_quote` and `Decision` keep their shape.

The registry is the rendered one. The settings and the hook command
name it as one absolute path, the settings carrying it as
`AGENTCTL_REGISTRY` where the lean environment already wins the
operator merge, so a bare command means the registry checked whatever
the working directory or an ambient value says. `--registry` and its
`--state` alias may stand only before the subcommand and name only that
registry, in `=` form too, and either after the verb refuses for every
allowed verb with the remedy to drop it; words after `--` are text, as
clap reads them. `--show-tokens` refuses anywhere. The other value
globals -- a custom Herdr, a term backend, a tmux binary or socket, the
cloud binaries, endpoint and session -- parse before the subcommand
instead of passing only by position after it, because a custom Herdr or
a non-default tmux socket is an ordinary team and the policy knows
neither; which binary one names is a residual below.

One GNU long-option helper reads a word as getopt does: its name before
any `=` is a nonempty prefix of the option. `sort` output and compress
program, `tail` follow and retry, `date --set` and `file --compile`
refuse abbreviated or whole, an ambiguous spelling refusing as the tool
itself would and a safe neighbour (`sort --ch`, `file --ch`) staying a
read. `file` is a ruled program refusing `-C` in a cluster, and
`printf` one refusing a leading `-v` or `-vNAME`, a format and its
arguments staying text. A tool that takes no abbreviation is matched
exact or with `=`: `rg --pre` beside `--pretty` and `--pre-glob`, and
the git options that write or name a program (`--output`, `--ext-diff`,
`--upload-pack`, `--exec`, `--open-files-in-pager`, `--textconv`,
`--filters`, `--show-signature`), so `--output-indicator-new` and
`--no-textconv` stay reads. `git grep` refuses `-O` attached, separate,
or reached in a short cluster (`-nOscript`, `-2Oscript`); a letter
taking a value ends that cluster, so `-eTODO` and `-fTODO` stay reads,
and a diff `-O` is only an order file and passes again.
An input target under `/dev/tcp/` or `/dev/udp/` refuses by name;
`/dev/stdin` stays. `GIT_OPTIONAL_LOCKS=0` joins the rendered
environment, so a status refreshes no index, and no diff has to spell
`--no-textconv`.

A word carries two shape bits beside its text, an unquoted expansion and
an unquoted glob, and only `uniq` reads them. Its option values are
counted as values, attached, separate, clustered and abbreviated, so
`uniq -w 5 FILE` and `uniq --skip-fields 1 FILE` are reads, a second
operand still refuses, and a glob or an unquoted expansion refuses
because it can supply that output operand; a quoted variable or pattern
is one word and stays. Nothing else reads the shape: `cat *.md`, `ls
~/x`, `find . -name '*.rs'`, `git -C "$REPO" log -1` and `rg x *.rs`
are unchanged.

An extra command's prefix must equal the configured words exactly, a
program of that name in another directory, bare or under `./` refusing
with the configured command as the remedy, and its trailing arguments
stay the operator's choice. `agent-teams` parses the globals its own
parser extracts, leading `--json` and `--state-dir` included, and pins
none of them. A sed cluster may end in its expression or carry it
attached. A bare slash command is decided rather than accidental:
`send --queue-only --raw-slash` takes the send terms already proved, an
own lane or `--to-children` and never the manager, with agentctl's own
proved-sender check (#2838 agentctl-model-failure-idle) still to pass.
A present `timeout` or `run_in_background` of the wrong type is hook
input that cannot be read, like a missing command; null is the absent
field, and Claude Code's ceiling holds either way.

Agentctl 0.5.2, the patch from this base, in every copy; the bump is
rechecked against whatever lands first.

# Acceptance Criteria

- Plain writing forms refuse and their ordinary neighbours pass in one
  table: the `sort`, `tail`, `date` and `file` abbreviations with
  `--ch` reads, `file -C` and `-cC`, `uniq` glob, unquoted expansion and
  output operand beside its value options and quoted forms, `printf -v`
  and `-vNAME` beside a format, `/dev/tcp/` and `/dev/udp/` beside
  `/dev/stdin`, and `git grep -O` attached, separate and clustered,
  `--textconv`, `--filters`, `--show-signature`, `--ext-diff` and
  `--output` beside `--no-textconv`, `--output-indicator-new`,
  `-eTODO`, `-fTODO`, a diff order file and a sorted branch list.
- A foreign or own registry after `interrupt`, `status` or `chat`, a
  foreign `--state` before it, and `--show-tokens` in either place
  refuse; the own registry and alias, a custom Herdr and a tmux backend
  and socket before the subcommand pass, as does message text after
  `--`. The real hook refuses an interrupt naming another registry
  after the verb. The rendered settings and hook carry one absolute
  `AGENTCTL_REGISTRY` for a relative registry and `GIT_OPTIONAL_LOCKS=0`,
  and an operator value for either loses.
- The configured extra command passes exact and refuses by basename
  elsewhere, bare and under `./`, naming the configured command;
  leading and trailing `agent-teams --json` pass; a queued bare slash
  command passes to an own lane and the children and refuses to a
  stranger and the manager.
- `uniq -w 5`, `rg --pretty`, `sed -ne 1p` and an attached expression
  pass, and an untyped `timeout` or `run_in_background` is unreadable
  input where null passes. The guide and matrix say what the hook proves
  about the words typed and name the residuals, with no cell moved.

# Notes

[spacecraft-preview] Resolution: the lean hook reads the plainly
spelled forms as Bash, GNU getopt, Git and clap read them, the rendered
registry is the one a bare command and the hook both mean, an extra
command is exact and a bare slash command takes the proved send terms,
while the ordinary reads a prefix table refused stay reads.

Residuals, named rather than hidden, and accepted under the bound above
rather than a queue of spellings to model. What an expansion or a glob
becomes, the `uniq` operand count excepted: an ambient or manufactured
value can name an option no typed word spelt, and the team environment
is the operator's, `BASH_ENV`, aliases, functions and a `PATH` program
included. Which binary a path-qualified suite tool or a caller-chosen
backend, socket, endpoint or binary option names; a snapshot command
and a custom Herdr are the ordinary calls that buys. Configuration the
policy does not know: another bridge's `--bridge-state`, a `profiles
--cwd`, a teams file, routes or state directory (a send still proves
its sender against that state), and the textconv, filter, external-diff
and fsmonitor drivers a repository configures, or a ripgrep
configuration naming a preprocessor, when no typed word names the
option; read-only agentctl verbs may also take their own locks or
refresh their own records. Reads are not confined, a token in a registry
file included, so `--show-tokens` refusing stops only the convenient
spelling. Short is bounded, not cheap: a wide `rg`, `cat /dev/zero` and
a following tail burn the whole ceiling and then die, a recursive-walk
bound being the command guard's slice. Not claimed as escapes, from the
audit's own probes: a reflog expire form Git calls ambiguous, a branch
list and force-delete form that is a usage error, `rg
--search-zip=true`, and a `sort` compress program no temporary forced
to run.
