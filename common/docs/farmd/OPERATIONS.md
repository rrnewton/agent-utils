# farmd operations: enrollment, images, drain

Manual on purpose. No command moves credentials, edits `authorized_keys`,
pulls images, or installs and starts units (governor recovery only stops
its own dead scope), until this path has run once and a
ledger/uninstall design exists. Nothing here has run on a fleet yet.

## Transport choice

Shared boxes use a Unix socket carried by SSH stream-local forwarding:
`serve --listen unix:/run/user/UID/farmd/farmd.sock` (own mode-700 parent),
forwarded into an own mode-700 directory on the worker. Other local users
can neither squat nor connect, and no loopback signing oracle is exposed.
TCP loopback plus `ssh -L` is only for effectively single-user boxes: the
nonce proof is not channel binding, and a squatter who can reach the
origin can relay it (USER_GUIDE). Forced-command stdio and mTLS remain
later designs, not flags. Discovery stays absent: a fixed SSH host alias,
the pinned farmd key, and the SSH host key are the enrollment record.

Unverified per-box gates, in order: systemd user manager and
linger/logout survival; SSH forwarding and key policy (whether
`authorized_keys` restrictions, stream-local forwarding, or
certificate-only auth apply — an unrestricted key on a worker is a shell
credential and must be named as such); local versus network home/state
(flock, fsync, sockets, container storage); rootless Podman in a user
service without a login session; cgroup v2 delegation and
`systemd-run --slice-inherit`, including whether stopping a governed
worker service stops the scope it re-execed into; registry egress; bundle size against the
512 MiB wire cap and in-RAM blobs.

## Enroll a worker (manual)

1. On the server, mint one token per box (`token mint --id box1 --role
   worker`). Move it by SSH stdin, never argv or a shared filesystem;
   save mode 600. Pin `farmd identity` output out of band.
2. Write the worker config with a non-empty `allowed_submitters`, local
   state, the veto file present, and (for a donor box) a governor profile
   whose base is the machine. Keep the veto until doctor is green.
3. `farmd unit-templates` prints server, tunnel, and worker user units;
   edit absolute binary/config/state/socket paths and `PATH`, install by
   hand. The tunnel wants `BatchMode`, `ExitOnForwardFailure=yes`,
   `StreamLocalBindUnlink=yes`, server-alive, strict host keys.
4. `farmd doctor --config FILE`, then `farmd ping` with the worker token
   (claims nothing), then remove the veto and submit one small job.

Drain is the veto file, wait for the queue to empty, then stop: there is
no SIGTERM drain, so an abrupt stop abandons attempts to lease expiry.
Revocation (`token revoke`) refuses new requests at once but does not
stop a running attempt; rotation is drain, revoke, mint, restart. There
are no token expiries or capacity bindings; a leaked worker token can lie
about static capacity. Upgrade is drain, replace the binary (record its
SHA-256), restart; rollback is the previous binary. Uninstall is drain,
revoke, remove units, config, token, and state by hand.

## Image provisioning

Farmd never pulls. The operator pre-seeds each box, digest-only, into the
profile's exact storage:

```bash
podman --root <storage_root>/root --runroot <storage_root>/run \
  pull name@sha256:<64hex>
farmd doctor --config worker.json   # proves presence, rootless, limits
```

Toolchains and dependencies must be in the image or the checkout:
`--pull=never`, no network by default, two mounts. Use a versioned
profile name per image per box (config never reloads), keep the previous
digest for rollback, and budget disk for root plus attempt work; farmd
owns no cache eviction. Unproven: whether `save`/`load` archives preserve
the digest naming farmd requires, cached-digest advertisement, and
cold-cost measurement. Governed workers are host-only until container
cgroup nesting is proven by inspection, so a governed donor and a
container worker are different configs today.
