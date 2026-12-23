# dirsize user guide

`dirsize PATH...` reports, for each requested subtree, its total bytes and the newest
and oldest modification times in it. That is the disk-audit question a size-only tool
cannot answer: a large subtree touched yesterday is a live cache, and the same bytes
untouched for a year are a candidate for deletion.

## Installing

From an agent-utils checkout, run the tracked launcher `common/bin/dirsize`
(`./bin/dirsize` once `./setup` has wired `./bin`). It builds the Rust edition
through Cargo on first use, verifies the source before running it, and logs the
engine on stderr; `./setup rs` prebuilds it with the other Rust launchers.
There is no Python edition and no per-tool engine variable: the generic
`DAGRUN_ENGINE` / `AGENT_UTILS_ENGINE` overrides are the only engine
environment, and an explicit Python request refuses by name (absent mirror)
rather than falling back. To call it elsewhere by name, build it directly and
copy `rs/target/release/dirsize` into a directory on your `PATH`:

```bash
common/bin/dirsize quickstart
python3 scripts/build_stamped.py dirsize
```

There are no run-time dependencies, no configuration and no project to find, so nothing
is discovered by walking up from the current directory. The paths on the command line
are the whole request, relative to where you're standing, and the walk only reads
directory entries and metadata: it creates, changes and deletes nothing, which is why
there's no dry run to ask for. `dirsize --help` and `dirsize --version` work as usual,
and the version names the commit the binary was built from where one is recorded.

`quickstart`, `userguide` and `help` are commands only as the very first word. After a
flag or another path they're paths already, so `dirsize --json help` scans a directory
called `help`, while that same directory standing first needs `./help`. A path that
begins with `-` goes after `--`, and a path that isn't UTF-8 scans like any other.

## Usage

```bash
dirsize ~/.cache ~/build
dirsize --json /srv/a /srv/b
dirsize --threads 4 .
dirsize --children 1 ~/scratch
dirsize one-file.txt a-symlink
```

- `PATH...` — one or more subtrees, reported in request order. Rows are independent:
  overlapping subtrees are each scanned on their own, so a file under two requested
  paths counts in both. A requested file or symlink reports itself; a requested path
  that does not exist is an incomplete row naming it, not a clean zero.
- `--json` — one JSON array, one object per path (fields below) instead of text rows,
  and nothing else on stdout. The flag stands before or after the paths. An incomplete
  scan stays rows at exit status 1, because the rows are the report; a usage error
  prints one `dirsize-error/v1` document instead, as below. The guide text itself isn't
  a report and a guide can't take the flag, so `dirsize quickstart --json` is that error
  document, while `--help` and `--version` stay text beside it.
- `--threads N` — worker threads per subtree, 1 to 256; the available parallelism by
  default. Subtrees are scanned one at a time, each in parallel. The thread count never
  changes the result: the merge is sums, minima and maxima, hard links deduplicated by
  device and inode, and errors sorted by path then message.
- `--children DEPTH` — also report each directory's immediate children, recursing
  DEPTH levels, 0 to 16; see "Per-child rows" below. 0, the default, reports only the
  requested paths, with the same text and JSON as without the flag.

A text row states the path, bytes, newest and oldest times in UTC ISO 8601 with their
epoch seconds (`none` when there are no counted entries), the counts, and `INCOMPLETE`
when errors follow it, one named entry per line. Child rows follow their parent,
indented two spaces per level, each with its own errors.

## What counts

These rules are the contract. There are no options to change them: no follow-symlinks
mode and no allocated-block mode. They apply to every row, child rows included.

| Entry | Bytes | Times | Count |
| --- | --- | --- | --- |
| Regular file | Apparent size (`lstat` length) | Its modification time | `files` |
| Symlink | Its own link size (target path length) | Its own modification time | `symlinks` |
| Directory | None | None | `dirs` |
| Fifo, socket, device | None | None | `others` |

- **Symlinks are never followed**, including a requested symlink and a symlink to a
  directory. A loop cannot hang the walk, and a broken link counts like any other link.
- **Directories contribute nothing but traversal.** The requested directory and every
  subdirectory seen count in `dirs`, even an unreadable one, but their sizes and times
  are excluded, so creating or touching a directory does not make a subtree look live
  and platform directory sizes do not leak into the total.
- **Hard links count once per subtree.** A regular file with more than one name is
  deduplicated by device and inode; extra names appear in `duplicate_hardlinks` and add
  no bytes, time or file count. A name outside the subtree does not matter: the file
  still counts once here.
- **Sparse files count their apparent size**, not their allocated blocks. This answers
  "how large is it", not "how many blocks would deletion free"; a block-accounting mode
  is future work, not a silent reinterpretation of `bytes`.
- **Unreadable entries are named.** A directory that cannot be listed, an entry that
  cannot be stat-ed, or one that vanishes mid-walk goes into `errors` with its path and
  the operating-system error, marks the row `incomplete`, and makes the exit status 1.
  The totals are then a lower bound over what was read, never a clean total. Entries
  that change during the walk are read as they are found; there is no snapshot.
- **An empty tree** (a directory with no counted entries under it) is 0 bytes, both
  times null, and `dirs` still counts the directories seen.
- **Times** are modification times, not access or creation times. JSON gives
  `epoch_seconds`, `nanoseconds` within that second, and the UTC `iso8601` rendering,
  whose fractional part appears only when the nanoseconds are nonzero.

## JSON output

```json
[
  {
    "path": "/srv/data",
    "bytes": 123456,
    "newest_mtime": {"epoch_seconds": 1796724000, "nanoseconds": 0, "iso8601": "2026-12-08T10:00:00Z"},
    "oldest_mtime": {"epoch_seconds": 1704067200, "nanoseconds": 0, "iso8601": "2024-01-01T00:00:00Z"},
    "files": 42,
    "symlinks": 1,
    "dirs": 7,
    "others": 0,
    "duplicate_hardlinks": 0,
    "incomplete": false,
    "errors": []
  }
]
```

`newest_mtime` and `oldest_mtime` are null for an empty tree. `errors` holds
`{"path", "error"}` objects sorted by path then message. Paths are printed as walked,
with any non-UTF-8 bytes replaced in the rendering.

The array is the stable surface, so it gains no wrapper and no schema field: `--children`
nests rows of the same shape inside it, and a consumer that doesn't ask for children sees
no change at all. The new document is the one that carries a version. A command line the
parser won't accept — an unknown flag, a value that isn't a number, a flag left without
its value — or one the scan refuses, such as no path or a thread count outside its range,
prints this document on stdout and keeps the words on stderr:

```json
{"schema": "dirsize-error/v1", "command": null,
 "error": "--threads 0: give 1 to 256", "exit_code": 2}
```

`command` is null for the scan, which isn't a named command, and names `quickstart`,
`userguide` or `help` only when the broken line began with one of them. Only the exact
`--json` earns that document, and only before `--`, after which the same word is a path.
Without the flag nothing changes: prose on stderr, stdout empty, exit status 2.

## Per-child rows

`--children 1` adds one row per immediate entry of each requested directory --
directories, files, symlinks, others such as fifos, hidden entries included -- and `--children 2` expands
the child directories in turn, up to 16 levels. A child row is not a summary of a
different kind: it is exactly the row that child would get if requested on its own,
with its bytes, newest and oldest times, counts, `incomplete` and named `errors`, so
an unreadable child is an incomplete row naming the entry, and the exit status is 1.
Children are sorted by path, scanned one at a time, each directory in parallel with
`--threads`; the thread count never changes the result. Each node is scanned over its
own subtree, and children partition the tree, so the cost is up to one extra pass per
depth level rather than a rescan of the whole tree per child -- which is also why the
depth is capped: request a deeper subtree directly instead of listing everything.
For a root of many small entries `--threads 1` avoids starting workers per child.

The parent row stays authoritative. Hard links are deduplicated within each child
and again over the whole requested subtree for the parent, so a file with names under
two children counts once in the parent and once in each of those children: child
bytes can sum to more than the parent, and a child total is not a share of it. With
no cross-child hard links and a tree that does not change during the walk, the
immediate children do sum to the parent's bytes. There is no snapshot, as ever: a
tree changing mid-walk can make parent and child rows disagree.

In JSON the rows nest, in the same array and the same row shape. This is an additive,
optional key: consumers that do not ask for children see no change, and consumers that
read the parent fields can ignore it.

```json
[
  {
    "path": "/srv/scratch",
    "bytes": 18,
    "newest_mtime": {"epoch_seconds": 1700000000, "nanoseconds": 0, "iso8601": "2023-11-14T22:13:20Z"},
    "oldest_mtime": {"epoch_seconds": 1000000000, "nanoseconds": 0, "iso8601": "2001-09-09T01:46:40Z"},
    "files": 3, "symlinks": 0, "dirs": 3, "others": 0, "duplicate_hardlinks": 0,
    "incomplete": false, "errors": [],
    "children": [
      {"path": "/srv/scratch/a.txt", "bytes": 5,
       "newest_mtime": {"epoch_seconds": 1000000000, "nanoseconds": 0, "iso8601": "2001-09-09T01:46:40Z"},
       "oldest_mtime": {"epoch_seconds": 1000000000, "nanoseconds": 0, "iso8601": "2001-09-09T01:46:40Z"},
       "files": 1, "symlinks": 0, "dirs": 0, "others": 0, "duplicate_hardlinks": 0,
       "incomplete": false, "errors": []},
      {"path": "/srv/scratch/sub", "bytes": 13,
       "newest_mtime": {"epoch_seconds": 1700000000, "nanoseconds": 0, "iso8601": "2023-11-14T22:13:20Z"},
       "oldest_mtime": {"epoch_seconds": 1200000000, "nanoseconds": 0, "iso8601": "2008-01-10T21:20:00Z"},
       "files": 2, "symlinks": 0, "dirs": 2, "others": 0, "duplicate_hardlinks": 0,
       "incomplete": false, "errors": []}
    ]
  }
]
```

`children` is present, possibly empty, on a directory row that still had depth
to expand -- an empty or unreadable directory gives `[]`, the unreadable one with
`incomplete` and its error named. It is absent when the depth is exhausted, the row
is a file, symlink, other or missing path, or children were not requested. Absence
therefore never means "empty".

## Scratch and audit integration

There is no scratch command, TTL or deletion policy in dirsize: it supplies the facts
and the audit owns the policy. One `--children 1` run replaces enumerating a scratch
root in the caller and requesting every entry separately:

```bash
dirsize --json --children 1 ~/scratch > audit.json   # exit 1: some row is incomplete; the JSON is still written
# Report-only candidates for a 30-day TTL: complete entries last touched before the cutoff.
cutoff=$(( $(date +%s) - 30*24*3600 ))
jq -r --argjson cutoff "$cutoff" '
  .[].children[]?
  | select(.incomplete | not)
  | select(.newest_mtime != null and .newest_mtime.epoch_seconds < $cutoff)
  | [.path, .bytes, .newest_mtime.iso8601] | @tsv' audit.json
```

Three rules for that consumer. An incomplete row is never a candidate, however old
its readable part looks: its newest time is a lower bound, so report it separately
for a human. A null `newest_mtime` is an empty entry, which the example leaves out
rather than guessing a policy for. And the parent row is not in `.children`, so the
scratch root itself is never a candidate for its own audit. What happens to a
candidate -- a report, a warning, a later deletion by something else -- is the
consumer's decision; `bytes` on the candidate rows can overstate what deletion
would free when hard links cross children, as above.

## Exit statuses

| Status | Meaning |
| --- | --- |
| 0 | Every row is complete. |
| 1 | At least one row is incomplete; its errors are named in the output. |
| 2 | Usage error: no path, an unknown flag, a missing or malformed value, `--threads` outside 1 to 256, or `--children` outside 0 to 16. Under `--json` stdout carries one `dirsize-error/v1` document; otherwise stdout is empty. |
