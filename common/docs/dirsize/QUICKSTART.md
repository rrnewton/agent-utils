# dirsize quickstart

A disk audit needs three facts per subtree: how large it is, when anything in it last
changed, and how old its oldest entry is. Size alone cannot tell a live cache from an
abandoned one. `dirsize` reports all three, in parallel, without following symlinks.

From an agent-utils checkout, run the tracked launcher (it builds the Rust
edition through Cargo on first use and logs the engine it ran; there is no
Python edition, so an explicit Python engine request refuses). `./setup rs`
prebuilds it with the other Rust launchers:

```bash
common/bin/dirsize quickstart
# or, once ./setup has wired ./bin:  ./bin/dirsize quickstart
```

Ask about a few subtrees at once (written `dirsize` below for the launcher above):

```bash
dirsize ~/.cache ~/build /srv/data
# /home/you/.cache: 123456 bytes, newest 2026-12-08T10:00:00Z (epoch 1796724000), oldest 2024-01-01T00:00:00Z (epoch 1704067200), files 42, symlinks 1, dirs 7, others 0, duplicate hardlinks 0
```

Add `--json` for one object per requested path, in request order, with nothing else on
stdout, or `--threads N` to set the worker count (the available parallelism by default;
the result is identical for every count). Exit status 1 means some row is incomplete: an
unreadable entry is named, never silently skipped, and the totals are a lower bound
rather than a clean total. Status 2 means the command line itself was wrong, and a
`--json` caller gets one `dirsize-error/v1` document there instead of having to parse the
words on stderr. There's no configuration and no project to find, so the paths you name
are the whole request, and the walk only reads.

To audit what is inside a root -- one row per scratch entry, say -- add
`--children 1` (up to 16 levels). Each immediate child gets its own full row under its
parent, indented in text and nested in a `children` array in JSON, and the parent row
stays authoritative: a hard-linked file named under two children counts once in the
parent and once in each child, so child bytes can sum to more than the parent.

```bash
dirsize --children 1 ~/scratch
dirsize --json --children 1 ~/scratch > audit.json
```

## What to know next

- Symlinks are never followed. A link counts by its own `lstat`: its link size and its
  own modification time, so a loop or a broken link is ordinary.
- Directories contribute no bytes and no times, so touching a directory does not make a
  subtree look live. A multi-link file counts once per subtree.
- Sizes are apparent sizes, not allocated blocks, so a sparse file counts in full.
- An empty tree is 0 bytes with no times.
- `quickstart`, `userguide` and `help` are commands only as the first word. After a
  flag they're paths, so use `./help` for a directory of that name standing first.
- `dirsize userguide` gives every rule, the JSON fields and the exit statuses.
