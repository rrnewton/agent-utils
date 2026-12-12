---
title: 'wrkslots-git-cat-file-compat: every-object commit listing works on git 2.43, without cat-file --filter'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-12T09:54:56+00:00
updated_at: 2026-12-12T09:54:56+00:00
---

# Description

Four sites listed every commit object with `git cat-file
--batch-all-objects --unordered --batch-check=%(objectname)
--filter=object:type=commit`: `_GitVcs.commit_object_ids`, the fresh
submodule private-history scan, nested-repository judging, and the
Rust edition's submodule private history. `cat-file --filter` is
newer than gits wrkslots must run on -- git 2.43 refuses it as an
unknown option -- so audit, removal and nested judging failed there
outright. They were the only `--filter=object:type=` sites in the
tree; a `fetch --filter=tree:0` elsewhere is legitimate on 2.43 and
out of scope.

# Design

No version probe and no fallback branch: all four use the compatible
pattern `_list_commits` already relied on, `--batch-all-objects
--unordered --batch-check=%(objecttype) %(objectname)`, and filter
`commit` client-side in one process, with the same repository,
environment, runner and timeout each site had. One Python parser
(`_ALL_OBJECTS_ARGS` plus `_parse_commit_objects`) is shared by the
three Python sites and mirrored in Rust (`parse_commit_objects`).
The fresh removal scan is not deduplicated into
`vcs.commit_object_ids()`, which may be the audit cache; nested
judging is not routed through `_run`, which would lose its fence,
budget and config scrubbing.

Type first is load-bearing: a missing or corrupt object is emitted
as `<oid> missing` ignoring the custom format, so validating the
second field as a SHA refuses it, where oid-first plus a type test
would silently drop it. Blank lines only are ignored; every other
line must be exactly a known object type and a 40-hex name, else
the site fails closed in its own idiom (`Refusal`, the nested
`refuse(...)`, a Rust `Err` -- deliberately tightening the Rust
site, whose malformed lines were silently dropped). Commits keep
output order, unspecified before and after; tags, trees and blobs
are excluded by type and never peeled, so an annotated tag's commit
counts on its own line and a tag to a blob contributes nothing.
`--batch-all-objects` enumerates only present objects, so absent
ref or reflog objects stay the existing unresolvable handling.
Nested judging rebuilds its commit string with the trailing newline
the concatenated `^negatives` rev-list stdin requires, and an empty
store stays empty. Downstream stdin is still commit-only; the cost
moves to stdout, roughly 48 bytes per object of every type captured
whole, with no output cap added.

Pre-existing and not fixed here: success-with-stderr at three sites
(an unusable pack index silently omitted at exit 0; only
`_list_commits` refuses), the Rust single-threaded stdin write
before `wait_with_output`, and the 40-hex assumption throughout.

# Acceptance Criteria

- A PATH shim whose git rejects `cat-file --filter` with exit 129
  (scoped to `cat-file`, logging every `--batch-all-objects` call so
  no test is vacuous) covers all four sites: `commit_object_ids`
  over reachable and dangling commits, an annotated tag to a commit,
  a tag to a blob, trees and blobs, one commit both loose and
  packed, and an empty repository; the fresh submodule scan keeping
  exactly its dangling tip; a clean nested clone with an annotated
  tag judged disposable, then refusing by name once a dangling
  commit is added; and Rust remove counting the side commits plus
  one unreferenced dangling commit, slot kept.
- Parser units in both editions: order preserved, blank lines
  ignored, `<sha> missing`, garbage, an unknown type, an extra
  field and a malformed SHA all refuse.
- `git grep --filter=object` is empty.

# Notes

[spacecraft-preview] Delivered for #3007 wrkslots-git-cat-file-compat
(GitHub 386). The Python shim tests were recorded red on the
unpatched tree (`error: unknown option 'filter'` at each site) and
green after, with the whole `test_audit_cost.py` green; the Rust
parser unit was compiled and run standalone, and the Rust
differential is left to the landing gate, no cold build having been
run in the lane. A shim proves the flag is gone, not that a real
2.43 accepts the rest; `--batch-all-objects`, `--unordered` and
`%(objecttype)` long predate 2.43 and `_list_commits` already
relied on them, but no real-2.43 run was done.
