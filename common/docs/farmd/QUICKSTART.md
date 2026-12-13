# farmd quickstart

Work stays on the box that wanted it, even when another box is idle. `farmd`
is the slice 1 answer in miniature: a queue server plus pull workers that
only dial out and claim a whole run only when the local box says yes, with
fenced leases, durable logs, and declared artifacts back. It is a loopback
prototype — no root, no second machine, no TLS — that proves
the queue, claim, and evidence contracts before any of those are attempted.
Jobs name a worker-configured profile, never a command, and the code they
run is trusted: submit rights are trust in commit authors, not a sandbox.

The fastest honest look is the bundled demo, which starts one server and two
workers under a directory you name, spreads eight synthetic jobs, collects
every output, and prints counts and wall time:

```bash
rs/farmd/install.sh            # or: rs/farmd/install.sh            # or: cargo build --release -p farmd --manifest-path rs/Cargo.toml
rs/farmd/demo.sh rs/target/release/farmd "$(mktemp -d)"
```

By hand, the same farm is four pieces. Mint tokens (only hashes are stored;
save each token mode 600), start the server, configure a worker, submit:

```bash
S=~/farm-state
(umask 077; farmd token mint --state $S --id me --role submitter > me.token)
(umask 077; farmd token mint --state $S --id w1 --role worker > w1.token)
KEY=$(farmd identity --state $S)   # public key every client pins
farmd serve --state $S --listen 127.0.0.1:7411
farmd worker --config w1.json --server 127.0.0.1:7411 --server-key "$KEY" --token-file w1.token
farmd submit --server 127.0.0.1:7411 --server-key "$KEY" --token-file me.token \
  --idempotency-key run-1 --profile check --class ci --output out.txt
farmd queue --explain --server 127.0.0.1:7411 --server-key "$KEY" --token-file me.token
farmd wait --job job-000001 --server 127.0.0.1:7411 --server-key "$KEY" --token-file me.token
farmd collect --job job-000001 --out collected \
  --server 127.0.0.1:7411 --server-key "$KEY" --token-file me.token
```

A worker config is strict JSON. The veto file is local admission in slice 1:
while it exists the worker claims nothing, whatever the farm wants.

```json
{"state_dir": "w1-state", "slots": 2, "cpus": 4, "memory_bytes": 8000000000,
 "disk_bytes": 20000000000, "labels": ["linux"], "veto_file": "w1.veto",
 "profiles": {"check": {"argv": ["/opt/check", "{checkout}", "{work}"],
                        "classes": ["ci", "batch"]}}}
```

For an exact commit, add a git bundle; the worker verifies its hash, then
HEAD, tree, and cleanliness, and a mismatch is could-not-run, never a
failure:

```bash
git bundle create run.bundle HEAD
farmd submit ... --bundle run.bundle \
  --commit "$(git rev-parse HEAD)" --tree "$(git rev-parse 'HEAD^{tree}')"
```

The same six client verbs also run on HTCondor, picked by one config file
(`--backend-config FILE` instead of the reference options), with the
execute box running only its own configured profiles through
`farmd htcondor wrapper`. One real container job on a loopback
IDTOKENS pool, keyless execute box:

```bash
rs/farmd/install.sh
python3 rs/farmd/htcondor-demo.py ~/.local/bin/farmd "$(mktemp -d)" /path/to/condor
```

common/docs/farmd/HTCONDOR.md has the wiring, data path, and gaps
(intended-network CCB first).

## What to know next

- Every connection starts with the server signing a fresh client nonce;
  the client verifies the pinned `--server-key` before sending any token,
  so a squatted port gets neither token nor command.
- A non-loopback, non-Unix `--listen` or `--server` refuses by name. Loopback
  or the own mode-700 socket is the security boundary; the token proves
  identity plumbing, not network safety.
- Killing a worker mid-job lets its lease expire and another worker retry;
  a report from the dead attempt's fencing generation is rejected and
  recorded.
- A profile may run in one ephemeral digest-pinned container per attempt
  (`executor` in the worker config; the profile network, none by default,
  no runtime socket, only `/work` and
  `/checkout`); `farmd doctor --config w1.json` reports the runtime and
  every gap without starting anything. farmd never pulls an image.
- `farmd userguide` has every default, verb, refusal, and non-claim.
