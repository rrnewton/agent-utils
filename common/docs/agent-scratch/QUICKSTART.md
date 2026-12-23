# agent-scratch quickstart

`agent-scratch` makes scratch a reservation with a lifetime: one btrfs
subvolume, a named owner, a purpose, a README, a quota, and an expiry.

A human first runs `agent-scratch init --print-install`, installs the
root helper, configuration, and sudoers text, then provisions with
`agent-scratch init --apply`. The tool installs none of those itself.

```sh
agent-scratch create build-a --purpose 'build cache' --owner agent-a \
  --lane lane-a --readme 'Disposable cache for one build.'
agent-scratch list --json
agent-scratch renew build-a --ttl 3d
agent-scratch reap
```

Work in the printed `work/` path. Defaults are 3d and 16GiB. Warnings
arrive at 24h and 1h where the grant reaches them. `reap` is a dry run
unless `--apply` is given. Problem entries are reported, never
auto-deleted. Every report takes `--json`, refusals included, and `release` and `reap`
accept `--dry-run` for the default spelled out. Run
`agent-scratch userguide` for the full contract.
