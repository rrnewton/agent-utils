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
cargo build --release --manifest-path rs/Cargo.toml -p dirsize
```

There are no run-time dependencies and no configuration. `dirsize --help` and
`dirsize --version` work as usual; `quickstart` and `userguide` print the embedded
guides, so a directory literally named `quickstart` or `userguide` needs a path such as
`./quickstart`.

## Usage

```bash
dirsize ~/.cache ~/build
dirsize --json /srv/a /srv/b
dirsize --threads 4 .
dirsize one-file.txt a-symlink
```

- `PATH...` — one or more subtrees, reported in request order. Rows are independent:
  overlapping subtrees are each scanned on their own, so a file under two requested
  paths counts in both. A requested file or symlink reports itself; a requested path
  that does not exist is an incomplete row naming it, not a clean zero.
- `--json` — one JSON array, one object per path (fields below) instead of text rows.
- `--threads N` — worker threads per subtree, 1 to 256; the available parallelism by
  default. Subtrees are scanned one at a time, each in parallel. The thread count never
  changes the result: the merge is sums, minima and maxima, hard links deduplicated by
  device and inode, and errors sorted by path then message.

A text row states the path, bytes, newest and oldest times in UTC ISO 8601 with their
epoch seconds (`none` when there are no counted entries), the counts, and `INCOMPLETE`
when errors follow it, one named entry per line.

## What counts

These rules are the contract. There are no options to change them: no follow-symlinks
mode, no allocated-block mode and no per-child breakdown.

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

## Exit statuses

| Status | Meaning |
| --- | --- |
| 0 | Every row is complete. |
| 1 | At least one row is incomplete; its errors are named in the output. |
| 2 | Usage error: no path, an unknown flag, or `--threads` outside 1 to 256. |
