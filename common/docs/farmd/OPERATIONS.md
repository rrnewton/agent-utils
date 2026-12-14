# farmd operations: enrollment, images, drain

Manual on purpose. No command moves credentials, edits `authorized_keys`,
pulls images, or installs and starts units (governor recovery only stops
its own dead scope), until this runbook has run as written and a
ledger/uninstall design exists. One bounded second-machine trial has
run (farmd 0.2.0, 4/4 jobs over an existing interactive SSH master,
with the departures in OSS_HANDOFF.md); nothing here has run on a
fleet, and that trial is not this runbook proven. A remote passive
0.2.0 install since 2026-12-13 is also reported, at 38 jobs with its
identical/differed/failed breakdown unreconciled; it is an old binary
installed by hand, not this runbook, an upgrade, or a watcher proven.

## Transport choice

Shared boxes use a Unix socket carried by SSH stream-local forwarding:
`farmd serve --state DIR --listen unix:/run/user/UID/farmd/farmd.sock`
(substitute the state directory and UID; own mode-700 parent),
forwarded into an own mode-700 directory on the worker. Other local users
can neither squat nor connect, and no loopback signing oracle is exposed.
TCP loopback plus `ssh -L` is only for effectively single-user boxes: the
nonce proof is not channel binding, and a squatter who can reach the
origin can relay it (USER_GUIDE). Forced-command stdio and mTLS remain
later designs, not flags. Discovery stays absent: a fixed SSH host alias,
the pinned farmd key, and the SSH host key are the enrollment record.

Unverified per-box gates, in order: systemd user manager and
linger/logout survival; SSH key policy beyond that one trial (whether
`authorized_keys` restrictions, stream-local forwarding, or
certificate-only auth apply — an unrestricted key on a worker is a shell
credential and must be named as such); local versus network home/state
(flock, fsync, sockets, container storage); rootless Podman in a user
service without a login session; cgroup v2 delegation and
`systemd-run --slice-inherit`, including whether stopping a governed
worker service stops the scope it re-execed into; registry egress; bundle size against the
512 MiB wire cap and in-RAM blobs.

## Mint tokens without truncating one

Only token hashes are stored, so never redirect a mint straight at its
destination: the shell truncates that file before mint can refuse an
existing ID, and the original token is then unrecoverable. Use the
`mint_token` helper in QUICKSTART.md (also `farmd quickstart`), which
refuses an existing destination, including a dangling symlink, and
renames a fresh temporary file only on success. Set its `STATE` to the
server state directory in use; the value there is the unit-template
default. If a token file is lost, the token cannot be recovered from
its hash: drain the worker, revoke that ID, mint a new token, and
restart the client with the new file.

## Enroll a worker (manual)

1. On the server, mint one token per box with that helper. Move a
   worker token by SSH stdin, never argv or a shared filesystem; save it
   mode 600 on the worker. Pin `farmd identity --state "$STATE"` output
   out of band.
2. Write the worker config with a non-empty `allowed_submitters`, local
   state, the veto file present, and (for a donor box) a governor profile
   whose base is the machine. Worker totals are asserted in config, not
   detected, so set values the machine can really give. Keep the veto
   until doctor and ping pass.
3. `farmd unit-templates` prints server, tunnel, and worker user units;
   edit absolute binary/config/state/socket paths and `PATH`, install by
   hand. The tunnel wants `BatchMode`, `ExitOnForwardFailure=yes`,
   `StreamLocalBindUnlink=yes`, server-alive, strict host keys. Do not
   trust that option alone: in the second-machine trial, which used SSH
   reverse forwarding, it left a stale socket on the remote (worker)
   box. The printed tunnel runs the other way — on the worker, `-L`
   binds the worker-side `--socket` path (default `%t/farmd/farmd.sock`)
   and forwards to `--remote-socket` on the server — and as printed it
   has no unlink step, only the `install -d` `ExecStartPre`. The
   operator must add one before the `ssh` bind: a second
   `ExecStartPre=/usr/bin/rm -f "<worker-side --socket path>"` in the
   worker's tunnel unit, the left side of `-L`, substituted if
   `--socket` was changed. Never `rm` the right side:
   `--remote-socket` (default `/run/user/UID/farmd/farmd.sock`) is the
   server's live listening socket on the server box, even where the
   two defaults spell the same path on different machines. The state
   directory must be mode 700; farmd refuses a mode-755 one by name.
4. `farmd doctor --config FILE`, then `farmd ping --server
   unix:/abs/path --server-key HEX --token-file FILE` with the worker
   token (claims nothing; substitute the forwarded socket, pinned key,
   and token file), then remove the veto and submit one small job.

Drain is the veto file, wait for running attempts to finish, then stop;
queued jobs remain queued. There is no SIGTERM drain or config reload, so
an abrupt stop abandons attempts to lease expiry. Revocation
(`farmd token revoke --state DIR --id ID`) refuses new requests at once
but does not stop a running attempt; rotation is drain, revoke, mint,
restart. There are no token expiries or capacity bindings; a leaked
worker token can lie about static capacity. Upgrade after a drain: record
the old commit, keep a copy of the old binary, install the same new commit
on the server and every worker, and restart them together. Rollback is the
previous commit and binary. There is no state migration command, so do not
assume an older binary can read a newer state directory. Uninstall is
drain, revoke, remove units, config, token, and state by hand.

## Image provisioning

The shipped worker never pulls or prunes (the image-GC policy module is
unwired: no runtime adapter, pull path, or worker pass calls it). The
operator pre-seeds a real image, by name and exact digest for the worker
architecture, into the profile's storage (the runtime default when no
`storage_root` is set; this form is for a profile that sets one). No
image is chosen for the reader here:

```bash
# Set STORAGE_ROOT to the profile storage_root, IMAGE to name@sha256:64hex,
# and WORKER_CONFIG to the worker config path first.
: "${STORAGE_ROOT:?}" "${IMAGE:?}" "${WORKER_CONFIG:?}"
podman --root "$STORAGE_ROOT/root" --runroot "$STORAGE_ROOT/run" \
  pull "$IMAGE"
# Doctor inspects the runtime and image and names the gaps it can see.
farmd doctor --config "$WORKER_CONFIG"
```

Toolchains and dependencies must be in the image or the checkout:
`--pull=never`, no network by default, two host bind mounts (`/work`
writable, `/checkout` read-only), a read-only image root, and a bounded
tmpfs `/tmp`. A container job must declare CPU and at least 8 MiB of
memory, and ungoverned container disk has no hard quota (a governed
`/work` is a sized ext4 image, below). Use a versioned
profile name per image per box (config never reloads), keep the previous
digest for rollback, and budget disk for root plus attempt work;
bundle-cache eviction is wired, image GC is not. Archive seeding has a
measured trap: OCI `save`/`load` changed the manifest digest in both
recorded trials (the config id was preserved), and saving by digest
reference made the remote `podman load` refuse outright. So save by
tag, re-record the digest the remote box actually has, and judge
equivalence by config id plus archive hash — or pull from a registry
by digest, as above. Do not carry one box's digest into another box's
profile on faith. Cached-digest advertisement and cold-cost
measurement remain unproven. A governed donor may run host profiles and Podman
`network: "none"` profiles in one config (`--cgroups=split` inside the
job cgroup, payload memory the declaration minus 128 MiB); Docker,
`oci-runner`, and `egress`/`host` containers refuse, `CONTAINER_HOST`
must be unset, and `doctor` names split support and the reserve before
a box is trusted with it. Split on other Podman/crun versions, a cold
store's runtime peak, and fuse2fs build performance are per-box trials,
not claims.
