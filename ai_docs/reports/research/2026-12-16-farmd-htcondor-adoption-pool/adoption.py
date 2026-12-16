#!/usr/bin/env python3
"""Real-pool proof for #3138 htcondor-submit-adoption (farmd a09d1bd64).

Reuses the disposable pool beside this file (`pool.py`: hardened
IDTOKENS, shared ports,
CCB, sibling job containers through a host launcher) and adds two
shims between farmd and the real tools:

- condor_submit can really submit and then lose the answer, submit
  and hold before losing it, or fail without submitting. The
  unconfirmed records farmd adopts are therefore the ones its own
  submit path wrote, never hand-edited state. The one exception is
  the scheduler-protocol case, where the recorded cluster is pointed
  at a held job carrying no FarmdJobId, since a schedd won't produce
  that mapping on request.
- condor_q logs every invocation, so one batched query is counted
  rather than inferred.

  adoption.py loopback WORKDIR
  adoption.py client WORKDIR WANT_EPS full|cross
"""
import json, os, pathlib, re, signal, subprocess, sys, time
from collections.abc import Sequence
from typing import cast

C = pathlib.Path(__file__).resolve().parent
assert os.environ.get("FARMD"), "set FARMD to the farmd binary under test"
sys.path.insert(0, str(C))
import pool  # noqa: E402  (pool reads WORKDIR from sys.argv[2])

D = pool.D
Json = pool.Json
RESULTS: dict[str, bool] = {}

def record(name: str, ok: bool, detail: str = "") -> None:
    RESULTS[name] = bool(ok)
    print(f"{'PASS' if ok else 'FAIL'} {name} {detail}", flush=True)
    if not ok:
        raise AssertionError(f"{name}: {detail}")

def wrap_shims() -> None:
    b = D / "bin"
    if not (b / "condor_submit.real").exists():
        (b / "condor_submit").rename(b / "condor_submit.real")
        (b / "condor_q").rename(b / "condor_q.real")
        # condor_hold in the same shim shape condor_rm already has.
        for extra in ("condor_hold", "condor_release"):
            shim = (b / "condor_rm").read_text().replace("/usr/bin/condor_rm", f"/usr/bin/{extra}")
            (b / extra).write_text(shim); (b / extra).chmod(0o755)
    (b / "condor_q").write_text(f"""#!/usr/bin/python3
import json, os, sys
with open({str(D / 'condor-q.log')!r}, "a") as f: f.write(json.dumps(sys.argv[1:]) + "\\n")
os.execv({str(b / 'condor_q.real')!r}, ["condor_q"] + sys.argv[1:])
""")
    (b / "condor_submit").write_text(f"""#!/usr/bin/python3
import os, pathlib, re, subprocess, sys
D = pathlib.Path({str(D)!r})
mode = (D / "submit-mode").read_text().strip() if (D / "submit-mode").exists() else "normal"
real = str(D / "bin/condor_submit.real")
if mode == "normal":
    os.execv(real, ["condor_submit"] + sys.argv[1:])
if mode == "fail":
    print("simulated submit failure before the schedd", file=sys.stderr); sys.exit(1)
r = subprocess.run([real] + sys.argv[1:], capture_output=True, text=True)
(D / "last-submit.txt").write_text(f"rc={{r.returncode}}\\n{{r.stdout}}\\n{{r.stderr}}")
if r.returncode:
    sys.stdout.write(r.stdout); sys.stderr.write(r.stderr); sys.exit(r.returncode)
if mode == "lose-hold":
    m = re.search(r"(\\d+\\.\\d+)", r.stdout)
    assert m, r.stdout
    h = subprocess.run([str(D / "bin/condor_hold")] + [a for a in sys.argv[1:] if a not in ("-terse", "job.sub")] + [m.group(1)],
                       capture_output=True, text=True)
    (D / "last-hold.txt").write_text(f"rc={{h.returncode}}\\n{{h.stdout}}\\n{{h.stderr}}")
    assert h.returncode == 0, h.stdout + h.stderr
print("simulated lost submit answer after the schedd accepted it", file=sys.stderr)
sys.exit(1)
""")
    for f in ("condor_q", "condor_submit"):
        (b / f).chmod(0o755)

def usr_env() -> dict[str, str]:
    return {"CONDOR_CONFIG": str(D / "usr/condor_config")}

def sched() -> str:
    return cast(str, json.loads((D / "backend.json").read_text())["schedd"])

def tool(name: str, *args: str | pathlib.Path, check: bool = True, cwd: pathlib.Path | None = None) -> subprocess.CompletedProcess[str]:
    r = subprocess.run([str(D / "bin" / name)] + [str(a) for a in args],
                       capture_output=True, text=True, cwd=cwd or D,
                       env={**os.environ, **usr_env(), "TMPDIR": str(D / "tmp")}, timeout=180)
    if check and r.returncode:
        raise RuntimeError(f"{name} {args} rc={r.returncode}\n{r.stdout}\n{r.stderr}")
    return r

def query(constraint: str) -> list[tuple[int, str | None]]:
    r = tool("condor_q.real", "-name", sched(), "-constraint", constraint, "-json",
             "-attributes", "ClusterId,ProcId,JobStatus,NumJobStarts,FarmdJobId")
    ads = json.loads(r.stdout) if r.stdout.strip() else []
    return sorted((a["ClusterId"], a.get("FarmdJobId")) for a in ads)

def query_procs(constraint: str) -> list[tuple[int, int, str | None]]:
    r = tool("condor_q.real", "-name", sched(), "-constraint", constraint, "-json",
             "-attributes", "ClusterId,ProcId,JobStatus,NumJobStarts,FarmdJobId")
    ads = json.loads(r.stdout) if r.stdout.strip() else []
    return sorted((a["ClusterId"], a["ProcId"], a.get("FarmdJobId")) for a in ads)

def held_job(name: str, farmd_id: str | None = None, procs: int = 1) -> int:
    p = D / "probe"; p.mkdir(exist_ok=True)
    sub = p / f"{name}.sub"
    sub.write_text("universe = vanilla\nexecutable = /bin/true\nhold = true\n"
                   "request_cpus = 1\nrequest_memory = 64\n"
                   + (f'+FarmdJobId = "{farmd_id}"\n' if farmd_id else "") + f"queue {procs}\n")
    r = tool("condor_submit.real", "-name", sched(), "-terse", sub.name, cwd=p)
    m = re.search(r"(\d+)\.(\d+)", r.stdout)
    assert m, r.stdout + r.stderr
    cluster = int(m.group(1))
    print(f"held {name} cluster={cluster} FarmdJobId={farmd_id}", flush=True)
    return cluster

def farmd(*args: str | pathlib.Path, check: bool = True) -> subprocess.CompletedProcess[str]:
    return pool.farmd(*args, check=check)

def submit(key: str, mode: str = "normal") -> subprocess.CompletedProcess[str]:
    (D / "submit-mode").write_text(mode)
    try:
        return farmd("submit", "--idempotency-key", key, "--profile", "boxed", "--class", "ci",
                     "--cpu-millicores", "1500", "--memory-bytes", "536870912",
                     "--output", "out.txt", "--require", "linux", "--require", "tier-internal",
                     check=False)
    finally:
        (D / "submit-mode").write_text("normal")

def job_id_of(r: subprocess.CompletedProcess[str]) -> str:
    m = re.search(r"job-\d+", r.stdout + r.stderr)
    assert m, r.stdout + r.stderr
    return m.group(0)

def rec(jid: str) -> dict[str, Json]:
    return cast(dict[str, Json], json.loads((D / "state/records" / f"{jid}.json").read_text()))

def status(jid: str) -> subprocess.CompletedProcess[str]:
    return farmd("status", "--job", jid, check=False)

def wait_job(jid: str) -> dict[str, Json]:
    r = farmd("wait", "--job", jid, "--timeout-ms", "240000", check=False)
    print(f"wait {jid} rc={r.returncode} {r.stdout[-1200:]} {r.stderr[-500:]}", flush=True)
    return cast(dict[str, Json], json.loads(r.stdout)) if r.stdout.strip().startswith("{") else {}

def constraint(ids: Sequence[str], clusters: Sequence[tuple[Json, int]] = ()) -> str:
    """The constraint farmd generates, spelled the same way."""
    c = "member(FarmdJobId, {%s})" % ", ".join(f'"{i}"' for i in ids)
    for cluster, proc in clusters:
        c += f" || (ClusterId == {cluster} && ProcId == {proc})"
    return c

def wait_workers(want: int) -> None:
    deadline = time.time() + 120
    while True:
        r = farmd("queue", check=False)
        workers = json.loads(r.stdout).get("workers", []) if r.returncode == 0 else []
        print(f"workers={[w.get('id') for w in workers]}", flush=True)
        if len(workers) >= want:
            break
        if time.time() > deadline:
            raise RuntimeError(f"ads {len(workers)}/{want}: {r.stdout} {r.stderr}")
        time.sleep(3)
    st = tool("condor_status", "-schedd", "-af", "Name", check=False)
    print("schedd ads:", st.stdout, st.stderr, flush=True)
    cfg = json.loads((D / "backend.json").read_text())
    cfg["schedd"] = st.stdout.split()[0]
    (D / "backend.json").write_text(json.dumps(cfg))
    v = tool("condor_q.real", "-version", check=False)
    print("condor version:", (v.stdout + v.stderr).strip(), flush=True)

def matrix() -> dict[str, int]:
    a = held_job("probe-a", "probe-a")
    b = held_job("probe-b", "probe-b")
    dup = held_job("probe-a2", "probe-a")
    noid = held_job("probe-noid")
    other = held_job("probe-other", "probe-other")
    cases = [
        ("member-single", constraint(["probe-b"]), [(b, "probe-b")]),
        ("member-set-excludes-noid-and-other", constraint(["probe-b", "probe-absent"]), [(b, "probe-b")]),
        ("member-duplicates-both-returned", constraint(["probe-a"]),
         sorted([(a, "probe-a"), (dup, "probe-a")])),
        # The load-bearing one: FarmdJobId is undefined on the held
        # job, so member() is undefined there. Whether the cluster
        # clause still surfaces it decides scheduler-protocol.
        ("member-or-cluster-noid", constraint(["probe-b"], [(noid, 0)]),
         sorted([(b, "probe-b"), (noid, None)])),
        ("member-or-cluster-other", constraint(["probe-b"], [(other, 0)]),
         sorted([(b, "probe-b"), (other, "probe-other")])),
        ("member-or-two-clusters", constraint(["probe-absent"], [(noid, 0), (other, 0)]),
         sorted([(noid, None), (other, "probe-other")])),
        ("member-absent", constraint(["probe-absent"]), []),
        ("member-or-wrong-proc", constraint(["probe-absent"], [(noid, 7)]), []),
    ]
    for name, c, want in cases:
        got = query(c)
        record(f"constraint/{name}", got == want, f"{c} -> {got} want {want}")
    # A nonzero proc: farmd submits one proc per cluster, but the
    # cluster clause spells ProcId, so a real schedd should judge
    # the nonzero spelling too rather than only the wrong one.
    multi = held_job("probe-multi", procs=2)
    c = constraint(["probe-absent"], [(multi, 1)])
    got_procs = query_procs(c)
    record("constraint/member-or-nonzero-proc", got_procs == [(multi, 1, None)],
           f"{c} -> {got_procs} want [({multi}, 1, None)]")
    return {"a": a, "b": b, "dup": dup, "noid": noid, "other": other}

def lost(moniker: str, key: str, mode: str = "lose") -> str:
    r = submit(key, mode)
    jid = job_id_of(r)
    print(f"{moniker}: submit rc={r.returncode} {r.stdout} {r.stderr} record={rec(jid)['cluster']} err={rec(jid)['submit_error']}", flush=True)
    record(f"{moniker}/unconfirmed-record", r.returncode != 0 and rec(jid)["cluster"] is None
           and "scheduler-submit-unconfirmed" in r.stdout + r.stderr, jid)
    return jid

def scenarios(clusters: dict[str, int]) -> None:
    # 1. A lost submit whose job landed adopts on read, then runs.
    j1 = lost("adopt-read", "adopt-1")
    r = status(j1)
    print("status j1", r.returncode, r.stdout[-800:], r.stderr, flush=True)
    record("adopt-read/cluster-persisted", r.returncode == 0 and rec(j1)["cluster"] is not None
           and rec(j1)["submit_error"] is None, f"cluster={rec(j1)['cluster']}")
    done = wait_job(j1)
    record("adopt-read/succeeded", pool.obj(done.get("job", {})).get("state") == "succeeded", str(done)[-500:])
    out = D / "collected"
    farmd("collect", "--job", j1, "--out", out)
    print("out.txt:", (out / "out.txt").read_text(), flush=True)
    # A repeat of the adopted key is a duplicate, not a second job.
    r = submit("adopt-1")
    record("adopt-read/repeat-duplicate", r.returncode == 0 and json.loads(r.stdout).get("duplicate") is True,
           r.stdout[-400:])

    # 2. Adoption on repeat itself, which no earlier run exercised:
    # the submit verb has its own pre-lock fingerprint window, so a
    # repeat of a lost-but-landed submit isn't the read path warmed
    # over. The job is held so it can't finish and purge before the
    # repeat asks, and nothing reads the record in between -- the
    # repeat is the first farmd call that can adopt it.
    jr = lost("adopt-repeat", "repeat-1", mode="lose-hold")
    (D / "condor-q.log").write_text("")
    r = submit("repeat-1")
    print("repeat adopt", r.returncode, r.stdout[-800:], r.stderr, flush=True)
    calls = [json.loads(x) for x in (D / "condor-q.log").read_text().splitlines() if x.strip()]
    body = json.loads(r.stdout) if r.returncode == 0 else {}
    record("adopt-repeat/duplicate-with-cluster",
           r.returncode == 0 and body.get("duplicate") is True
           and body.get("job", {}).get("id") == jr
           and rec(jr)["cluster"] is not None and rec(jr)["submit_error"] is None,
           f"cluster={rec(jr)['cluster']} duplicate={body.get('duplicate')}")
    c = calls[0][calls[0].index("-constraint") + 1] if calls else ""
    record("adopt-repeat/one-batched-query", len(calls) == 1 and f'"{jr}"' in c,
           f"{len(calls)} calls constraint={c}")
    record("adopt-repeat/nothing-resubmitted",
           query_procs(constraint([jr])) == [(rec(jr)["cluster"], 0, jr)],
           f"{query_procs(constraint([jr]))}")
    tool("condor_release", "-name", sched(), f"{rec(jr)['cluster']}.0")
    d = wait_job(jr)
    record("adopt-repeat/succeeded", pool.obj(d.get("job", {})).get("state") == "succeeded")

    # 3. One batched condor_q for the queue, counted at the shim. The
    # second job of the pair is another lost submit, so the batch has
    # to adopt as well as reconcile.
    r = submit("batch-1"); j2 = job_id_of(r)
    j3 = lost("batch", "batch-2")
    (D / "condor-q.log").write_text("")
    r = farmd("queue", check=False)
    calls = [json.loads(x) for x in (D / "condor-q.log").read_text().splitlines() if x.strip()]
    print(f"queue rc={r.returncode} condor_q calls={calls}", flush=True)
    record("batch/one-condor-q", r.returncode == 0 and len(calls) == 1, f"{len(calls)} calls")
    c = calls[0][calls[0].index("-constraint") + 1] if calls else ""
    record("batch/constraint-names-ids-and-cluster",
           f'"{j2}"' in c and f'"{j3}"' in c and f"ClusterId == {rec(j2)['cluster']}" in c, c)
    record("batch/adopted-in-queue", rec(j3)["cluster"] is not None, f"cluster={rec(j3)['cluster']}")
    for j in (j2, j3):
        d = wait_job(j)
        record(f"batch/{j}-succeeded", pool.obj(d.get("job", {})).get("state") == "succeeded")

    # 4. Zero matches refuses a repeat and resubmits nothing.
    j4 = lost("zero-match", "zero-1", mode="fail")
    before = query(constraint([j4]))
    r = submit("zero-1")
    print("repeat zero", r.returncode, r.stdout, r.stderr, flush=True)
    record("zero-match/repeat-refused", r.returncode != 0
           and "scheduler-submit-unconfirmed" in r.stdout + r.stderr
           and "simulated submit failure" in r.stdout + r.stderr)
    record("zero-match/nothing-resubmitted", before == [] and query(constraint([j4])) == []
           and rec(j4)["cluster"] is None)
    r = status(j4)
    record("zero-match/status-names-it", r.returncode == 0 and "not confirmed" in r.stdout, r.stdout[-400:])

    # 5. Two jobs carrying one FarmdJobId refuse by name, then the
    # same record adopts once the extra is removed.
    j5 = lost("ambiguous", "amb-1")
    extra = held_job("amb-extra", j5)
    r = status(j5)
    print("ambiguous status", r.returncode, r.stdout, r.stderr, flush=True)
    record("ambiguous/refused", r.returncode != 0 and "scheduler-ambiguous-submission" in r.stdout + r.stderr
           and rec(j5)["cluster"] is None)
    tool("condor_rm", "-name", sched(), f"{extra}.0")
    time.sleep(2)
    r = status(j5)
    record("ambiguous/adopts-after-removal", r.returncode == 0 and rec(j5)["cluster"] is not None,
           r.stdout[-400:] + r.stderr)
    d = wait_job(j5)
    record("ambiguous/succeeded", pool.obj(d.get("job", {})).get("state") == "succeeded")

    # 6. A recorded cluster naming no FarmdJobId is scheduler-protocol,
    # not gone. This is the one hand-pointed mapping, since a schedd
    # won't produce it on request; the ad itself is real.
    r = submit("proto-1"); j6 = job_id_of(r); real_cluster = rec(j6)["cluster"]
    p = D / "state/records" / f"{j6}.json"
    v = rec(j6); v["cluster"] = clusters["noid"]; p.write_text(json.dumps(v, indent=1))
    r = status(j6)
    print("protocol status", r.returncode, r.stdout, r.stderr, flush=True)
    record("protocol/noid-cluster-refused", r.returncode != 0
           and "scheduler-protocol" in r.stdout + r.stderr)
    v = rec(j6); v["cluster"] = clusters["other"]; p.write_text(json.dumps(v, indent=1))
    r = status(j6)
    record("protocol/other-cluster-refused", r.returncode != 0
           and "scheduler-protocol" in r.stdout + r.stderr, r.stdout + r.stderr)
    v = rec(j6); v["cluster"] = real_cluster; p.write_text(json.dumps(v, indent=1))
    d = wait_job(j6)
    record("protocol/succeeded-once-restored", pool.obj(d.get("job", {})).get("state") == "succeeded")

    # 7. Cancel adopts first: a lost submit held in the queue gets
    # really removed instead of refused.
    j7 = lost("adopt-cancel", "cancel-1", mode="lose-hold")
    r = farmd("cancel", "--job", j7, check=False)
    print("cancel", r.returncode, r.stdout[-800:], r.stderr, flush=True)
    record("adopt-cancel/cancelled", r.returncode == 0 and rec(j7)["cluster"] is not None
           and pool.obj(rec(j7)["job"])["state"] == "cancelled")
    q = query(constraint([j7], [(rec(j7)["cluster"], 0)]))
    print("cancelled job in schedd:", q, flush=True)

    queue = farmd("queue", check=False)
    print("final queue rc", queue.returncode, queue.stdout[-1500:], queue.stderr, flush=True)
    # j4 stays unconfirmed forever by design, so the queue has to
    # carry it beside the terminal jobs rather than fail on it.
    record("final-queue", queue.returncode == 0)

def client(want: int, mode: str) -> None:
    wait_workers(want)
    clusters = matrix()
    if mode == "full":
        scenarios(clusters)
    else:
        j1 = lost("cross-adopt", "cross-1")
        r = status(j1)
        record("cross-adopt/cluster-persisted", r.returncode == 0 and rec(j1)["cluster"] is not None,
               f"cluster={rec(j1)['cluster']} {r.stdout[-400:]}")
        (D / "condor-q.log").write_text("")
        q = farmd("queue", check=False)
        calls = [x for x in (D / "condor-q.log").read_text().splitlines() if x.strip()]
        record("cross-adopt/one-condor-q", q.returncode == 0 and len(calls) == 1, f"{calls}")
        done = wait_job(j1)
        worker = pool.obj(pool.arr(pool.obj(done.get("job", {})).get("attempts", [{}]))[-1]).get("worker")
        record("cross-adopt/succeeded", pool.obj(done.get("job", {})).get("state") == "succeeded", f"worker={worker}")
        out = D / "collected"; farmd("collect", "--job", j1, "--out", out)
        print("out.txt:", (out / "out.txt").read_text(), flush=True)
        j2 = lost("cross-cancel", "cross-2", mode="lose-hold")
        r = farmd("cancel", "--job", j2, check=False)
        record("cross-cancel/cancelled", r.returncode == 0 and pool.obj(rec(j2)["job"])["state"] == "cancelled",
               r.stdout[-400:] + r.stderr)
        z = lost("cross-zero", "cross-3", mode="fail")
        r = submit("cross-3")
        record("cross-zero/refused", r.returncode != 0 and "scheduler-submit-unconfirmed" in r.stdout + r.stderr
               and query(constraint([z])) == [])
    print("RESULTS", json.dumps(RESULTS), flush=True)
    print(f"RESULT {mode} {sum(RESULTS.values())}/{len(RESULTS)} passed", flush=True)

if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "client":
        wrap_shims(); client(int(sys.argv[3]), sys.argv[4])
    elif cmd == "loopback":
        pool.prepare(); wrap_shims()
        procs = {}
        try:
            procs["launcher"] = subprocess.Popen(
                [sys.executable, str(C / "pool.py"), "launcher", str(D)],
                stdout=open(D / "launcher.log", "wb"), stderr=subprocess.STDOUT,
                start_new_session=True, env={**os.environ})
            procs["server"] = pool.start_node("server"); time.sleep(3)
            for n, *_ in pool.EPS: procs[n] = pool.start_node(n)
            client(3, "full")
        finally:
            for n, p in procs.items():
                if p.poll() is None:
                    try: os.killpg(p.pid, signal.SIGTERM)
                    except ProcessLookupError: pass
            for p in procs.values():
                try: p.wait(timeout=20)
                except subprocess.TimeoutExpired: os.killpg(p.pid, signal.SIGKILL); p.wait()
            print(subprocess.run(["podman", "ps", "-a", "--filter", f"name=farmd-pool-{D.name}",
                                  "--format", "{{.Names}} {{.Status}}"],
                                 capture_output=True, text=True).stdout)
    else:
        raise SystemExit(cmd)
