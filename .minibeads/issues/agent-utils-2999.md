---
title: 'command-guard-recursive-roots: refuse recursive walks of configured protected roots'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-11T19:55:00-05:00
updated_at: 2026-12-11T19:55:00-05:00
---

# Description

A follow-up case for #2994 fleet-command-guard-hook, deliberately not folded
into it: a recursive content search or walk rooted somewhere far larger than
the lane's own work. `grep -r`, `rg`, `ugrep -r`, `find`, `bfs`, and `du`
(`-s` included: it suppresses output, not the walk), rooted at the
filesystem root, a home directory, a configured data or shared-scratch
root, or another team's ignored tree, can run for a very long time,
hammer shared storage, and read far
outside the lane's remit. The same command rooted at the caller's own lane
folder is ordinary work.

Public code cannot hard-code host, user, or team paths, so this cannot be a
string list in the guard. It needs configuration and derivation first, which
is why it is its own issue.

# Design

- The opt-in guard profile (or a fleet config it names) declares
  `protected_roots` and `allowed_roots`, absolute directories. A protected
  root covers its whole tree, judged per protected root so precedence
  cannot be had by accident: a walk properly above one is refused, a
  proved traversal-depth limit below aside, however allowed or own the
  walk root is, because it still walks that tree; a walk at or under
  one passes only when an allowed root or the caller's own folder is
  itself at or under that protected root and the walk is at or under
  it. So an allowed or own ancestor of a protected root exempts
  nothing inside it, an allowed root equal to it or a configured
  subtree of it does, and overlapping protected roots must each be
  exempted. A merely named or deeper subtree is no pass (an immediate
  child can be nearly the whole tree, and a depth count proves
  nothing), so a subtree a fleet wants walked is configured by path. The
  filesystem root and the agent's home are derivable defaults an opt-in
  profile may take, with that meaning stated where it takes them: taking
  `/` allows recursive walks only in the lane's own folder and the
  configured allowed roots. Data, shared-scratch and other-team trees are
  configuration only, never literals in this repository.
- The caller's own folder is derived, not configured per lane: the agent's
  registered working directory and slot, plus its own scratch, from the
  registry record the hook already reads. It exempts a walk only under
  the precedence above: a protected root inside the lane's own folder
  stays protected.
- Recognise the walkers and every root shell-aware, reusing the #2994 scan,
  with each tool's operand grammar proved by tests (a search pattern, an
  option's value and a `find` expression are not roots; `rg --files` and
  `-e`/`-f` forms move the pattern): `grep -r`/`-R` and long forms, `rg`
  (recursive by default), `ugrep -r`, `find`/`bfs`, and `du` in every
  form -- `-s`/`--summarize`, `--max-depth` and `-S` bound what `du`
  prints, never what it traverses, so none of them is a pass. Neither is
  a prune: `-prune`, `--exclude-dir`, `-g` negations and honoured ignore
  files each exclude something while leaving the rest of a protected
  tree to walk, and the guard cannot prove the remainder small. The one
  possible exception is a traversal-depth limit the tool itself enforces
  (`find`/`bfs -maxdepth`, `rg --max-depth`, proved per tool; not `du`'s
  reporting depth) at or under a configured limit, and with no limit
  configured there is no exception. Its precedence is stated, not
  emergent: an effective depth at or under the limit is the fleet's
  consent to that bounded traversal, so it passes the root against
  every protected root -- properly above one, at or under one, and
  overlapping ones alike -- and an allowed or own root is then
  neither needed nor consulted; past the limit, or with none
  configured, ordinary precedence decides, so depth never narrows a
  pass an allowed root already gives. It supplies neither a root nor
  a cwd, though: a default or relative root with no usable cwd still
  blocks and a dynamic root stays a residual. The effective depth is
  the tool's own, checked against GNU `find` and `rg`: the last
  occurrence wins, in any position the tool takes it globally (a
  `find` expression included), `rg`'s `-d` and `--maxdepth` counting
  as the same option, so a small depth before a large one is no
  exception and a dynamic or invalid last one is none either, rather
  than an earlier literal being revived; `bfs` is proved before coding.
- A missing root is per tool, never "the cwd" by assumption: `find`/`bfs`
  and `du` default to the cwd, `grep -r` with no operand walks the cwd
  even when piped, and `rg` with no path reads a piped or redirected
  stdin instead (each proved, `ugrep` included, before it is coded).
  An explicit `-` is per tool too, never stdin by assumption: `grep`
  and `rg` read stdin, but GNU `find` and `du` take it as a literal
  relative pathname (checked against the real tools: a directory so
  named is judged, a missing one walks nothing), `bfs` and `ugrep`
  are proved before coding, and an option value such as `du
  --files0-from=-` is that option's grammar, not an operand.
  `du --files0-from=F` (a GNU abbreviation, attached or separate, the
  last one winning -- checked against GNU `du`) takes its roots from
  `F`, so it has no default cwd root and `F` itself is no root, and an
  operand beside it is GNU's error, which walks nothing. A literal
  regular `F` is read under a fixed size and record bound and its
  NUL-terminated records judged as the roots they are (a final
  unterminated record counts, an empty one walks nothing, a `-`
  record is a literal pathname, and a relative record is relative to
  the cwd, not to `F`); past the bound, a non-UTF-8 record, `F` as `-`
  (roots on stdin the hook cannot see) or a dynamic `F` blocks rather
  than passing unjudged, while a missing, directory or unreadable
  regular `F` is `du`'s own error and walks nothing. Any other
  existing non-regular `F` blocks, judged by metadata and never
  opened: GNU `du` really reads its roots from a FIFO, `/dev/stdin`
  and an fd path (checked), so those roots are as unseen as `-`'s,
  and opening a FIFO to find out could block the hook itself. The
  metadata follows a symlink, as `du` does (checked): a link to a
  regular file is read under the same bounds, to a directory or an
  unreadable file is `du`'s error, a dangling link is missing, and a
  link to a FIFO, fd, device or socket blocks unopened -- the roots
  inside stay lexical, so a symlink root is still the named residual
  below. Only a proved regular `F` is opened, at most one byte past
  the size bound so growth since the stat cannot slip it; a missing
  or permission error there is `du`'s own error, any other read error
  blocks, and at the size or record bound the records are judged
  where past either, or a non-UTF-8 record anywhere, blocks. The
  file can of course change between hook and tool; that is the accident guard's named
  limit, not a race it claims to win. The cwd
  is the hook input's, resolved for relative roots too, and a default
  or relative root with no usable cwd blocks rather than passing
  unjudged. A `cd` earlier in the same command moves it only where
  every path reaching the walk proves the same cwd, for a literal
  target no `CDPATH` can move (absolute, `./` or `../`): `cd X &&
  walk` is in `X` and a failed `cd` changes nothing, whatever its
  target: `cd X || walk`, `cd "$D" || walk`, a bare `cd`, `cd -` and
  a `CDPATH`-susceptible name all leave the `||` path in the old cwd,
  while their success path is `X` only for the literal form and
  unknown for the rest (one exception, from Bash's own help: an
  effective `-P` with `-e` can change directory and still fail to
  determine it, so its failed path is unknown too; `!` swaps which
  branch is which, and `time` changes neither). But `cd X; walk`, a
  conditional `cd` joined back in (`test && cd X; walk`, `cd X || cd
  Y && walk`, either side of an `if` after its `fi`, a loop body),
  and anything after a proved branch rejoins make it unknown -- a
  stat proves neither success nor failure, so none is guessed at.
  Subshells and pipeline components are scoped and leak no `cd` to
  the parent; an unknown cwd blocks a default or relative root, while
  an absolute root is still judged. `cd` is not the only spelling
  that moves it (checked against the real Bash): a quoted or escaped
  name (`'cd'`, `c\d`), an assignment prefix, `time`, and
  `builtin`/`command` in any chain (`command builtin cd`, `builtin
  command cd`), `builtin --`, `command --` and repeated or combined
  `command -p` included, move the shell just as `cd` does, as do the
  same prefixes on `pushd` and `popd`, while a `-v`/`-V` anywhere in
  a `command` cluster runs nothing and an external `env cd` moves no
  shell; cd's own `-L`/`-P`/`-e`, combined or repeated, and `--` are
  options, not the target, and `pushd` takes `--` too. Order is part
  of that grammar, not a bag of prefixes (checked against the real
  Bash): the `time` keyword stands only at a pipeline's start or in
  a compound (a component's `time` is the external tool), takes one
  `[-p] [--]` in that order and
  may repeat or mix with `!` (`time -p -p cd` and `time -- -p cd` run
  a command named `-p`), assignments and redirections follow it
  (`time a=1 cd`, `time >out cd`) where either before it makes it the
  external tool, which moves no shell (`a=1 time cd`, `>out time
  cd`, as `command time cd`); `command -p` repeats or combines but
  its `--` ends its options (`command -- -p cd` runs `-p`), `builtin`
  takes `--` and no `-p`, an assignment before `command` is a prefix
  where one after it is a command name (`command a=1 cd` moves
  nothing), and digits are a descriptor only with the redirection
  attached (`2>err cd`, never `2 >err cd` or `'2'>err cd`). A prefix
  this order does not prove is no `cd` at all, rather than a guessed
  one.
  `pushd DIR` for a literal target no `CDPATH` can move is a `cd` for
  every rule above, proved and failed paths included; `pushd -n` and
  `popd -n` change the stack and not the cwd. Everything else that
  can move it -- `popd`, a bare `pushd`, a `+N`/`-N` rotation -- reads
  a directory stack the scan was not given and does not model, even
  where an earlier `pushd` in the same command looks as if it settles
  it (an inherited stack, a `-n`, a failed push and a conditional
  each break that), so its success path is unknown and its failed
  `||` path the old cwd, exactly as a dynamic `cd` or `pushd`.
- File or directory is not lexical: a literal root is stat'ed (metadata
  only) at hook time. An existing regular file is no walk for any of
  these tools and passes; a directory is judged; a root that does not
  exist walks nothing and passes; anything else (a glob or dynamic word
  the scan cannot resolve to one literal path) is a named residual, not
  guessed at. Root judgement is otherwise lexical after normalising `.`,
  `..` and repeated separators: the stat answers the type only, so a
  symlink into a protected tree stays a named residual, as in #2994.
- Refusal names the rule and the remedy (root the walk at your own folder
  or a configured allowed root, or bound the traversal where the profile
  allows one), the lane coordinator for a false positive, and never
  echoes the command. Accident guard, not security: variables, globs,
  scripts, other interpreters, symlinks and dynamically built roots are
  residuals, named.
- Per-harness support follows #2994: Claude first through the same hook;
  Muse and Codex only when their scoped routes land.

# Acceptance Criteria

- Each named walker at `/`, home and a configured protected root, at an
  ancestor of one, and at an unallowed descendant (an immediate child
  included) is refused, `-prune`/`--exclude-dir`/ignore forms and
  `du -s`/`--max-depth=0` included; the same walkers under the lane's own
  folder and at a configured allowed root pass, as does a proved
  traversal-depth limit only where one is configured. Precedence is
  tested both ways: an allowed and an own ancestor of a protected root
  refuse at the ancestor, at the protected root and under it, an
  allowed root equal to it and a configured subtree pass there, and
  overlapping protected roots need each exemption. Depth precedence
  is tested at an ancestor, at and under overlapping protected roots
  with no allowed root, past the limit under an allowed one, with no
  limit configured, with an unknown cwd, and with repeated depths
  both ways (small then large, large then small, a dynamic last one,
  `rg -d`/`--maxdepth`, a `find` depth after its expression).
- A default root is tested per tool against the hook cwd, piped stdin
  and an explicit `-` included (stdin for `grep`/`rg`, a literal
  directory so named and a missing one for `find`/`du`), with no cwd
  and every `cd` shape above: proved `&&` and failed `||`, sequential,
  conditional, rejoined, dynamic (its failed `||` path in the old
  cwd, `-P -e` excepted) and subshell forms, and the other spellings
  that move it: quoted and escaped names, `builtin`/`command`
  chains (and `--`/`-p`), an assignment prefix and `time`, `!`
  swapping the branches, `pushd` and `popd`, `command -v` and `env
  cd` moving nothing, and the prefix order both ways (`time -p --`,
  `time a=1` and `time >out` move it; `time -p -p`, `time -- -p`,
  `a=1 time`, `>out time`, `command time`, `command -- -p`,
  `builtin -p`, `command a=1`, `2 >err` and `'2'>err` do not),
  `pushd DIR` proved and failed, `-n` changing no cwd, and `popd`, a
  bare or rotating `pushd` unknown. `du --files0-from` is tested with
  a protected and an allowed record, a relative and a `-` record, an
  abbreviation and a repeated option, no default root in a protected
  cwd, an operand beside it, `-`, a dynamic and a missing file, a
  FIFO, an fd path, a directory and an unreadable regular file, the
  size and record bounds at and past, a non-UTF-8 record, and a
  symlink to each of a regular file, a directory, a FIFO and nothing
  (the FIFO cases with no writer, so an open would hang the test). A relative
  root, several roots with one protected, and a pattern that looks like
  a path are covered. An existing single file (for `rg`, `grep -r`,
  `find` and `du` alike), a nonexistent root, quoted discussion of these
  commands, and the mandated `2>&1` form pass.
- No host, user, or team path appears in code, tests, or docs: protected roots
  in tests are temporary directories.
- Opt-in off launches exactly as before; the harness matrix is updated in the
  same commit as any per-harness change.

# Notes

[spacecraft-preview] Filed 2026-12-11 ET from a fleet lead's case relayed by
the coordinator, as its own issue because configurable protected roots and
own-folder derivation are design work #2994 fleet-command-guard-hook should
not absorb mid-review.
