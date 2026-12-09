# dirsize

Reports total bytes and the newest and oldest modification times per subtree, so a disk
audit can tell a live cache from an abandoned one of the same size. The walk is `std`
threads over a directory queue, with a deterministic merge: symlinks are not followed,
hard links count once per subtree, directories contribute no bytes or times, and
unreadable entries are named and mark the row incomplete. `--children DEPTH` nests a
full row per entry under its parent, which stays authoritative for hard links.

```bash
common/bin/dirsize ~/.cache ~/build  # tracked launcher; builds through Cargo on first use
dirsize --children 1 ~/scratch
dirsize --json --threads 4 /srv/a /srv/b
```

The operator documentation is `dirsize quickstart` and `dirsize userguide`, also in
[`common/docs/dirsize/`](../../common/docs/dirsize/QUICKSTART.md); for comparison with
dust, dua, diskus, gdu and `du`, see
[`RELATED_WORK.md`](../../common/docs/dirsize/RELATED_WORK.md).
