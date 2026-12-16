# farmd HTCondor submit adoption, judged by a real pool

[galaxy_preview_int] 2026-12-16. This directory is the evidence behind
the adoption claims in `common/docs/farmd/HTCONDOR.md` for #3138
htcondor-submit-adoption: the scripts that built the disposable pool
and asked it the questions, and the logs those runs printed. The code
under test is `a09d1bd648c5`, farmd 0.25.0 in that stack's numbering.
HTCondor was 26.1.0 in both runs, and each log records the version the
schedd's own tool answered with rather than the one the script expected.

## What ran

`pool.py` builds the pool and nothing else. The server and each execute
node are separate Podman containers with separate state, IDTOKENS with
authentication, encryption, and integrity required, shared ports, and
CCB; execute nodes are keyless, and a job runs in a sibling container
through a host launcher, so the job container never sees a Podman
socket. `adoption.py` puts two shims between farmd and the real tools.
The `condor_submit` shim can really submit and then lose the answer,
submit and hold before losing it, or fail without submitting, which is
why the unconfirmed records farmd adopts are records its own submit
path wrote. The `condor_q` shim logs every invocation with its
arguments, so "one batched query" is counted at the shim rather than
inferred from timing. The one hand-made mapping is in the protocol
scenario, where the script points a recorded cluster at a real held job
carrying no `FarmdJobId`, because farmd never submits such a job and a
schedd won't produce that mapping on request. The ad itself is real,
and the script restores the record afterwards.

Two runs are recorded here:

- `loopback.log` (38 of 38 assertions) is the full scenario set on
  loopback with three execute nodes. The scripts have changed since
  that run in one respect only: they now carry the type annotations
  this repository requires, including casts that narrow the JSON
  documents they read — the callers keep their own missing-key
  behaviour, so a key that raised still raises and one that took a
  default still does — and one reused local got its own name. Nothing
  the scripts submit, assert, or record changed with that, though the
  typed copy hasn't been re-run live. Reproduce it with
  `FARMD=<farmd binary> CONDOR_IMAGE=<htcondor 26.1.0 image> python3
  adoption.py loopback <fresh workdir>`; the scripts pull nothing, and
  the pool stops on exit.
- `cross-host.log` (16 of 16) is the earlier run with the server on one
  host and the execute node on a second over direct IPv6 through CCB.
  It predates the adopt-on-repeat and nonzero-proc cases, and its
  driver was host-specific staging — copy the prepared execute node,
  guest image, and binary across, start the launcher as a user unit,
  then run `adoption.py client … cross` — so the driver isn't kept
  here, though the log shows the staging commands it ran. The adopted
  job ran to success on the second host with its output collected back,
  and teardown left no containers or listeners on either box.

## What the pool actually settled

The constraint cases come first in both logs, each with the exact
constraint sent and the ads that came back. A job carrying no
`FarmdJobId` has that attribute undefined, and the recorded-cluster
clause still surfaces it, which is the case `scheduler-protocol`
depends on. Duplicates carrying one id both come back, a wrong proc
matches nothing, a nonzero proc matches its own ad, and an absent id
is an empty answer rather than an error.

Adoption itself ran through farmd's own client verbs, and the repeat
path is worth calling out because the first version of this proof
didn't exercise it live. A lost-but-landed submit, held so it couldn't
finish and purge first, met no farmd call at all until the same
idempotency key repeated; the submit verb's own pre-lock query adopted
it, answered duplicate with the cluster persisted, and the schedd still
held exactly one job carrying that id afterwards. The other paths
adopted on read, on cancel, and inside `queue`, where the counted
single `condor_q` named a confirmed record's cluster beside both ids —
a mixed batch, not a queue of one kind. While two jobs carried one id,
the record refused as `scheduler-ambiguous-submission` with no cluster
persisted, and it adopted once the extra was removed. A zero-match
repeat refused as `scheduler-submit-unconfirmed` with nothing
resubmitted, and a recorded cluster naming nobody, or somebody else,
refused as `scheduler-protocol` rather than looking gone.

## What this doesn't prove

- **Mid-transaction death stays unobserved.** The shim lost the answer
  after `condor_submit` had finished, which is the state farmd has to
  recover from, but nobody killed the client before the reply. How a
  transaction settles then is still an open question, and it needs a
  tracking issue of its own when this stack assembles; closing #3138
  htcondor-submit-adoption shouldn't be what loses it.
- **Two ads at one cluster.proc stay fake-only.** A real schedd won't
  produce them, so that branch of the classifier rests on the fake
  schedd in `rs/farmd/tests/htcondor.rs`. "Duplicates both come back"
  above means two clusters carrying one id, which isn't the same case.
- **Scale wasn't asked.** The largest batch held two records, so
  constraint length, schedd load, and timeout behaviour at a real
  queue's size are unmeasured.
- The restart count, transfer timing, and holds in the guide weren't
  part of these runs and still owe their own demo.

## Redactions

The logs are edited, and only for names. Host names became
`host-a.example.invalid` and `host-b.example.invalid`, IPv6 addresses
became `<ipv6>`, scratch and home paths became `$SCRATCH` and `$HOME`,
the user and uid are placeholders, a deployment name became
`farmd-pool`, and the host-control commands in the cross-host log read
as `remote-exec` and `remote-copy`. The loopback header also lost a
documentation-tip hash that assembly rewrote away; the code hash beside
it is the provenance that matters. Assertions, constraints, cluster
numbers, timings, and tool output are otherwise as printed. No token,
password, or key material appears in either log; pool credentials were
throwaway and stayed in the work directories.
