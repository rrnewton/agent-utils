# farmd

A single-binary job farm prototype behind one scheduler trait: a
pull-worker reference queue (workers only dial out, fenced leases, git
bundles by content hash, declared artifacts, optional digest-pinned
rootless containers), or HTCondor answering the same client CLI
(`--backend-config`; see `common/docs/farmd/HTCONDOR.md`).

```bash
rs/farmd/install.sh
~/.local/share/farmd/demo.sh ~/.local/bin/farmd "$(mktemp -d)"
~/.local/bin/farmd quickstart
```

Also bundled: `container-demo.sh` (one real digest-pinned rootless
container job; image must already be local, farmd never pulls),
`bundle-demo.sh` (two jobs, one stored bundle; have/want skips bytes
the reference server already has for that submitter), and
`htcondor-demo.py` (one container job on a loopback IDTOKENS pool).

Honest scope: loopback or Unix socket, optionally forwarded by SSH
stream-local units (`farmd unit-templates`), and one loopback HTCondor
job. That is WAN-shaped trusted transport, not public WAN safety. No
mTLS, enrollment automation, untrusted donors, quorum/checker, signed
releases or HA yet. See `common/docs/farmd/OSS_HANDOFF.md` for proofs,
threat model and gaps.

```bash
~/.local/share/farmd/bundle-demo.sh ~/.local/bin/farmd "$(mktemp -d)"
~/.local/share/farmd/container-demo.sh ~/.local/bin/farmd "$(mktemp -d)" name@sha256:DIGEST
```
