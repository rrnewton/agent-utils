# dirsize quickstart

A disk audit needs three facts per subtree: how large it is, when anything in it last
changed, and how old its oldest entry is. Size alone cannot tell a live cache from an
abandoned one. `dirsize` reports all three, in parallel, without following symlinks.

Build it from this repository (it has no run-time dependencies):

```bash
cargo build --release --manifest-path rs/Cargo.toml -p dirsize
```

Ask about a few subtrees at once:

```bash
dirsize ~/.cache ~/build /srv/data
# /home/you/.cache: 123456 bytes, newest 2026-12-08T10:00:00Z (epoch 1796724000), oldest 2024-01-01T00:00:00Z (epoch 1704067200), files 42, symlinks 1, dirs 7, others 0, duplicate hardlinks 0
```

Add `--json` for one object per requested path, in request order, or `--threads N` to
set the worker count (the available parallelism by default; the result is identical for
every count). Exit status 1 means some row is incomplete: an unreadable entry is named,
never silently skipped, and the totals are a lower bound rather than a clean total.

## What to know next

- Symlinks are never followed. A link counts by its own `lstat`: its link size and its
  own modification time, so a loop or a broken link is ordinary.
- Directories contribute no bytes and no times, so touching a directory does not make a
  subtree look live. A multi-link file counts once per subtree.
- Sizes are apparent sizes, not allocated blocks, so a sparse file counts in full.
- An empty tree is 0 bytes with no times.
- `dirsize userguide` gives every rule, the JSON fields and the exit statuses.
