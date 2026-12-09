# dirsize: related work

This comparison is about **subtree size reporting**: how large a directory tree is, and
what else a tool says about it. It covers public, open-source tools and was written in
2026-12 from their public documentation. No code was copied from any of them, and no
walker crate is used: the workspace lockfile had none, so the walk is `std` threads over
a directory queue.

| Project | Relevant capability | Relationship to dirsize |
| --- | --- | --- |
| [dust](https://github.com/bootandy/dust) | A tree view of the largest entries, sized in parallel. | Built for looking at a tree, not for one auditable row per subtree. Sizes only: no oldest or newest time in the row. |
| [dua](https://github.com/Byron/dua-cli) | Parallel size aggregation with an interactive browser and deletion. | Much more tool than an audit needs, and centred on sizes and cleanup rather than a stable text or JSON row with both time extremes. |
| [diskus](https://github.com/sharkdp/diskus) | A deliberately small parallel `du` that prints one total. | The closest in spirit and size. That one total is the limit: no times, no counts, no per-entry errors. |
| [gdu](https://github.com/dundee/gdu) | Fast parallel analysis in Go, interactive, with export and deletion. | Again size and cleanup first. dirsize borrows neither its browser nor its deletion. |
| GNU `du` | Summarised or per-directory usage, apparent size with `-b`, hard links counted once unless `-l`, symlinks not followed unless `-L`, and `--time` for the last modification of any file in a directory. | The nearest existing answer, and the reason to be precise: `--time` gives the newest time beside a size, but there is no oldest time, no JSON, no named incomplete row, and the directory entries themselves are in the size. |

## How dirsize differs

- **Both extremes.** Every row has total bytes, the newest modification time and the
  oldest, so a live cache and an abandoned one of the same size read differently.
- **A stated contract, not filesystem leakage.** Directories add no bytes or times,
  symlinks count by `lstat` and are never followed, a multi-link file counts once per
  subtree, sparse files count their apparent size, and unreadable entries are named and
  mark the row incomplete with a nonzero exit.
- **Stable under parallelism.** Std threads walk directories from one queue; the merge
  is deterministic, so `--threads 1` and many threads give identical text and JSON.
- **No browser and no deletion.** Finding a candidate is dirsize's whole job; removing
  it stays with the operator and the tools above.
- **Per-child rows without a browser.** `--children DEPTH` nests the same auditable
  row for each entry under its parent, for a scratch or disk audit to consume as JSON;
  it is a stated number of levels, not an interactive tree or a largest-entries view.
