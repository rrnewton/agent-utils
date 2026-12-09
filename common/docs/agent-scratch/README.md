# agent-scratch

TTL scratch reservations for coding agents. Each reservation is one
btrfs subvolume in a dedicated image, with a purpose, owner, lane,
one-paragraph README, expiry, and qgroup quota. The reaper warns the
owner before expiry and never auto-deletes unreadable, unowned,
incomplete, or foreign entries.

Install with `python3 -m pip install agent-scratch`. Python 3.10 or
newer, btrfs tools, sudo, `agentctl`, and a human-installed root helper
are required. Run `agent-scratch init --print-install` first; the tool
installs no privileged text itself.

```sh
agent-scratch create build-a --purpose 'build cache' --owner agent-a \
  --lane lane-a --readme 'Disposable cache for one build.'
agent-scratch list --format json
agent-scratch reap
```

Defaults are 3d and 16GiB, with 30d and 128GiB maxima per grant, no
overcommit, and cumulative lane and lifetime caps. Work only in the
`work/` path `create` prints. Run `agent-scratch quickstart` or
`agent-scratch --userguide` for the operator contract and its limits.
