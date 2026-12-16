#!/usr/bin/env python3
"""Mixed CPU/memory partitionable shapes on two execute nodes.

A disposable hardened pool (8 CPUs and 16 GiB partitionable per execute
node, a 5s negotiator cycle): Phase A pins three shapes to each host by
label, then probes a memory waiter, a smaller job that fits beside it,
and a CPU waiter. Phase B drops the host labels. Submit adoption (#3138
htcondor-submit-adoption) isn't repeated here, because a separate run
owned that question; this pool only asks about shapes, admission, and
the queue view. Teardown runs in a finally block on both hosts, and
nothing standing is touched.

Required environment: FARMD and CONDOR_IMAGE (see mixed_shapes_pool.py),
MIXED_WORKDIR (the same absolute path on both hosts, outside any
checkout), and MIXED_REMOTE_HOST (an ssh destination for host-b).

The recorded run staged host-b through a site control plane rather than
ssh, on shared ports inside the ephemeral range. This copy uses ssh and
scp, defaults to ports below that range, and hashes the farmd binary on
both hosts, so it hasn't been re-run live in exactly this form.
REPORT.md lists the differences the author could detect. MIXED_BUSY_PATTERN, when set, is
a process pattern that makes preflight refuse on either host.
"""
import json, os, pathlib, re, shlex, shutil, signal, subprocess, sys, time
from typing import cast

Json = str | int | float | bool | None | list["Json"] | dict[str, "Json"]
Ad = dict[str, Json]

SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
C = pathlib.Path(os.environ.get("MIXED_WORKDIR") or sys.exit("set MIXED_WORKDIR, the same absolute path on both hosts"))
D = C / (sys.argv[1] if len(sys.argv) > 1 else "r1")
NODE = os.environ.get("MIXED_REMOTE_HOST") or sys.exit("set MIXED_REMOTE_HOST to an ssh destination for host-b")
UNIT = f"condormixed-{D.name}-launcher"
TIMING = os.environ.get("MIXED_BUSY_PATTERN", "")  # refuse if this work is running
SERVER_PORT = int(os.environ.get("MIXED_SERVER_PORT", "19618"))
LOCAL_PORT = int(os.environ.get("MIXED_LOCAL_PORT", "19620"))
REMOTE_PORT = int(os.environ.get("MIXED_REMOTE_PORT", "19621"))
C.mkdir(parents=True, exist_ok=True)
# ssh and systemd --user don't carry this shell's environment, and the
# hardcoded defaults that used to hide that are gone.
POOL_ENV = " ".join(f"{k}={shlex.quote(v)}" for k, v in (
    ("FARMD", os.environ.get("FARMD") or sys.exit("set FARMD")),
    ("CONDOR_IMAGE", os.environ.get("CONDOR_IMAGE") or sys.exit("set CONDOR_IMAGE")),
    ("MIXED_SERVER_PORT", str(SERVER_PORT)), ("MIXED_LOCAL_PORT", str(LOCAL_PORT)),
    ("MIXED_REMOTE_PORT", str(REMOTE_PORT))))
shutil.copy(SCRIPT_DIR / "mixed_shapes_pool.py", C / "mixed_shapes_pool.py")  # staged to host-b below
EVID: dict[str, Json] = {"run": D.name, "adoption": {}}
JOBS: dict[str, dict[str, Json]] = {}
SNAPSHOTS: dict[str, dict[str, Json]] = {}
CHECKS: list[dict[str, Json]] = []

def note(k: str, v: Json) -> None:
    EVID[k] = v; print(k, json.dumps(v)[:1200], flush=True)

def check(name: str, ok: bool, detail: str) -> None:
    CHECKS.append({"name": name, "ok": bool(ok), "detail": detail})
    print(f"CHECK {'ok' if ok else 'NO'} {name}: {detail}", flush=True)

def sh(*a: str | pathlib.Path, check_rc: bool = True) -> subprocess.CompletedProcess[str]:
    print("+", " ".join(str(x) for x in a), flush=True)
    r = subprocess.run([str(x) for x in a], text=True)
    if check_rc and r.returncode: raise SystemExit(f"rc={r.returncode}: {a}")
    return r

def remote(cmd: str, check_rc: bool = True) -> subprocess.CompletedProcess[str]:
    return sh("ssh", NODE, "sh", "-c", shlex.quote(cmd), check_rc=check_rc)

def remote_cap(cmd: str) -> subprocess.CompletedProcess[str]:
    r = subprocess.run(["ssh", NODE, "sh", "-c", shlex.quote(cmd)],
                       capture_output=True, text=True)
    print(r.stdout, r.stderr, flush=True)
    return r

# --- preflight: timing, my ports/containers/units, siblings ---------------
if TIMING:
    r = subprocess.run(["sh", "-c", f"ps -u $USER -o pid,etime,cmd | grep -E '{TIMING}' | grep -v grep"],
                       capture_output=True, text=True)
    if r.stdout.strip(): raise SystemExit(f"BUSY PATTERN ACTIVE locally:\n{r.stdout}")
r = subprocess.run(["sh", "-c", f"ss -ltn | grep -E ':({SERVER_PORT}|{LOCAL_PORT}|{REMOTE_PORT}) '; "
                    "podman ps -a --filter name=condormixed --format '{{.Names}} {{.Status}}'; "
                    f"systemctl --user is-active {UNIT} 2>/dev/null"],
                   capture_output=True, text=True)
print("host-a preflight (ports/containers/unit, empty is clean):", repr(r.stdout), flush=True)
if any(p in r.stdout for p in (f":{SERVER_PORT}", f":{LOCAL_PORT}", "condormixed")) or r.stdout.strip().strip() == "active" or "\nactive" in r.stdout:
    raise SystemExit("my port/container/unit busy on host-a")
# `is-active` exits 4 for a clean, inactive unit, so the probe can't let
# that status become its own: the recorded run had a filesystem print after
# it, and dropping that print is what exposed the exit code. The trailing
# `true` keeps the compound command at 0 (ssh itself still reports 255 if
# it can't connect), and an active unit is refused from the output instead,
# the way the local side does it.
probe = remote_cap(
    "date -Is; date +%s.%N; "
    f"ps -u $USER -o pid,etime,cmd | grep -E \"{TIMING or 'a^'}\" | grep -v grep; "
    f"echo --ports; ss -ltn | grep -E ':({SERVER_PORT}|{LOCAL_PORT}|{REMOTE_PORT}) '; "
    "echo --containers; podman ps -a --filter name=condormixed --format '{{.Names}} {{.Status}}'; "
    f"systemctl --user is-active {UNIT} 2>/dev/null; true")
busy = TIMING and re.search(TIMING, probe.stdout)
if (probe.returncode or busy or f":{REMOTE_PORT}" in probe.stdout
        or "condormixed" in probe.stdout or "active" in probe.stdout.splitlines()):
    raise SystemExit(f"host-b preflight refused rc={probe.returncode}")
note("preflight_local_epoch", time.time())

sys.path.insert(0, str(SCRIPT_DIR)); sys.argv = ["mixed_shapes_pool.py", "x", str(D)]
import mixed_shapes_pool as pool
USR = D / "usr/condor_config"
SCHEDD: str | None = None

def tool(name: str, *args: str, check_rc: bool = True) -> subprocess.CompletedProcess[str]:
    return pool.run([D / f"bin/{name}", *args], check=check_rc,
                    env={"CONDOR_CONFIG": str(USR)})

def tool_json(name: str, *args: str) -> list[Ad]:
    r = tool(name, *args)
    return cast(list[Ad], json.loads(r.stdout)) if r.stdout.strip() else []

def text(ad: Ad, key: str) -> str:
    v = ad.get(key); return v if isinstance(v, str) else ""

def num(ad: Ad, key: str) -> float:
    v = ad.get(key); return float(v) if isinstance(v, int | float) and not isinstance(v, bool) else 0.0

SLOT_ATTRS = ("Name,FarmNode,Cpus,Memory,Disk,TotalCpus,TotalMemory,TotalDisk,"
              "State,Activity,SlotType,DynamicSlot,PartitionableSlot,SlotWeight,"
              "AuthenticatedIdentity,MyAddress,RemoteUser")
Q_ATTRS = ("ClusterId,ProcId,FarmdJobId,JobStatus,RequestCpus,RequestMemory,"
           "RequestDisk,RemoteHost,LastRemoteHost,MachineAttrFarmNode0,"
           "NumJobStarts,QDate,JobStartDate,CompletionDate,ExitCode,Rank,Requirements")

def slots() -> list[Ad]:
    return tool_json("condor_status", "-slot", "-json", "-attributes", SLOT_ATTRS)

def queue_ads() -> list[Ad]:
    args = (["-name", SCHEDD] if SCHEDD else []) + ["-json", "-attributes", Q_ATTRS]
    return tool_json("condor_q", *args)

def snapshot(label: str) -> tuple[list[Ad], list[Ad]]:
    s, q = slots(), queue_ads()
    SNAPSHOTS[label] = {"epoch": time.time(), "slots": cast(Json, s), "queue": cast(Json, q)}
    print(f"--- snapshot {label} epoch={num(SNAPSHOTS[label], 'epoch'):.1f}")
    for a in sorted(s, key=lambda x: text(x, "Name")):
        print(f"  SLOT {a.get('Name')} node={a.get('FarmNode')} cpus={a.get('Cpus')} "
              f"mem={a.get('Memory')} disk={a.get('Disk')} state={a.get('State')}/{a.get('Activity')} "
              f"dyn={a.get('DynamicSlot')} part={a.get('PartitionableSlot')} weight={a.get('SlotWeight')}")
    for a in sorted(q, key=lambda x: num(x, "ClusterId")):
        print(f"  JOB {a.get('ClusterId')}.{a.get('ProcId')} id={a.get('FarmdJobId')} "
              f"status={a.get('JobStatus')} req={a.get('RequestCpus')}c/{a.get('RequestMemory')}MiB "
              f"remote={a.get('RemoteHost')} last={a.get('LastRemoteHost')} starts={a.get('NumJobStarts')}")
    return s, q

def farm_status(q: list[Ad]) -> dict[str, Ad]:
    # by the coordinator's recorded cluster, so the adoption twin
    # carrying job-000001 can't impersonate the real job here either
    out: dict[str, Ad] = {}
    for jid, j in JOBS.items():
        for a in q:
            if (a.get("ClusterId"), a.get("ProcId")) == (j.get("cluster"), j.get("proc_id")):
                out[jid] = a
    return out

def wait_status(ids: list[str], want: int, timeout: float = 180, label: str = "") -> tuple[dict[str, Json], float]:
    t0 = time.time()
    while True:
        q = queue_ads(); st = farm_status(q)
        got = {i: st.get(i, {}).get("JobStatus") for i in ids}
        print(f"wait {label} {time.time()-t0:.0f}s {got}", flush=True)
        if all(v == want for v in got.values()): return got, time.time() - t0
        if time.time() - t0 > timeout:
            print(f"wait {label} TIMEOUT want={want} got={got}", flush=True); return got, time.time() - t0
        time.sleep(3)

def submit(tag: str, profile: str, millicores: int, mem_mib: int, label: str | None = None) -> str:
    args = ["submit", "--idempotency-key", f"mixed-{D.name}-{tag}", "--profile", profile,
            "--class", "ci", "--cpu-millicores", str(millicores),
            "--memory-bytes", str(mem_mib * 1024 * 1024), "--output", "out.txt",
            "--require", "linux", "--require", "tier-internal"]
    if label: args += ["--require", label]
    t0 = time.time(); job = json.loads(pool.farmd(*args).stdout); t1 = time.time()
    jid = cast(str, job["job"]["id"])
    rec = json.loads((D / f"state/records/{jid}.json").read_text())
    JOBS[jid] = {"tag": tag, "profile": profile, "millicores": millicores,
                         "mem_mib": mem_mib, "label": label, "cluster": rec["cluster"],
                         "proc_id": rec["proc_id"], "submit_epoch": t0,
                         "submit_tool_secs": round(t1 - t0, 2),
                         "job_sub": (D / f"state/spool/{jid}/job.sub").read_text()}
    print(f"SUBMIT {tag} {jid} cluster={rec['cluster']} {profile} {millicores}m/"
          f"{mem_mib}MiB label={label} tool={t1-t0:.1f}s", flush=True)
    return jid

def collect(jid: str) -> None:
    # farmd wait itself reconciles; long timeout, jobs are bounded
    r = pool.farmd("wait", "--job", jid, "--timeout-ms", "420000", check=False)
    print("wait", jid, r.returncode, (r.stdout or r.stderr)[:600], flush=True)
    if r.returncode: return
    done = json.loads(r.stdout)
    out = D / "collected" / jid
    pool.farmd("collect", "--job", jid, "--out", out, check=False)
    txt = (out / "out.txt").read_text() if (out / "out.txt").exists() else ""
    att = done["job"]["attempts"][-1] if done["job"]["attempts"] else {}
    JOBS[jid].update(state=done["job"]["state"], worker=att.get("worker"),
                             attempts=len(done["job"]["attempts"]), out=txt.strip(),
                             explain=done.get("explain"))
    print(f"DONE {JOBS[jid]['tag']} {jid} {done['job']['state']} "
          f"worker={att.get('worker')} out={txt.strip()}", flush=True)

# --- stage host-b (ssh for control only; Condor speaks directly) ------
tar = C / f"guest-{D.name}.tar"
if not tar.exists():
    env = {k: v for k, v in os.environ.items() if not k.startswith("CONTAINERS_")}
    subprocess.run(["podman", "--root", str(D / "storage/root"), "--runroot",
                    str(D / "storage/run"), "save", "-o", str(tar),
                    "localhost/condor-mixed-guest"], check=True, env=env)
print("local farmd", subprocess.run(["sha256sum", str(pool.BIN)], capture_output=True, text=True).stdout, flush=True)
remote(f"mkdir -p {D} {D}/tmp && chmod 700 {C} {D}")
for src, dst in [(D / "ep-b", D), (D / "eps.json", D), (D / "launcher-wrapper.py", D),
                 (D / "ep-b-worker.json", D), (C / "mixed_shapes_pool.py", C), (tar, C)]:
    sh("scp", "-r", f"{src}", f"{NODE}:{dst}/")
remote(f"""set -e; chmod 700 {D}/ep-b/tokens.d; chmod 600 {D}/ep-b/tokens.d/tok
echo keyless-passwords=$(ls {D}/ep-b/passwords.d | wc -l)
podman image inspect {pool.IMG} >/dev/null
env -u CONTAINERS_STORAGE_CONF -u CONTAINERS_CONF_OVERRIDE podman --root {D}/storage/root --runroot {D}/storage/run load -i {tar}
python3 -c 'import json,subprocess,os; e={{k:v for k,v in os.environ.items() if not k.startswith("CONTAINERS_")}}; d=subprocess.run(["podman","--root","{D}/storage/root","--runroot","{D}/storage/run","images","--format","{{{{.Digest}}}}"],env=e,capture_output=True,text=True,check=True).stdout.split(); assert len(d)==1,d; w=json.load(open("{D}/ep-b-worker.json")); [p["executor"].update(image="localhost/condor-mixed-guest@"+d[0]) for p in w["profiles"].values()]; json.dump(w,open("{D}/ep-b-worker.json","w")); print("guest digest on host-b",d[0])'
sha256sum {pool.BIN}; {pool.BIN} --version""")

procs = {}
try:
    knobs = ["NEGOTIATOR_INTERVAL", "NEGOTIATOR_MIN_INTERVAL", "NEGOTIATOR_CYCLE_DELAY",
             "CLAIM_WORKLIFE", "CLAIM_PARTITIONABLE_LEFTOVERS",
             "MODIFY_REQUEST_EXPR_REQUESTCPUS", "MODIFY_REQUEST_EXPR_REQUESTMEMORY",
             "MODIFY_REQUEST_EXPR_REQUESTDISK", "SLOT_WEIGHT", "ALLOW_PSLOT_PREEMPTION",
             "CONSUMPTION_POLICY", "NEGOTIATOR_DEPTH_FIRST"]
    r = pool.run(pool.pod(D / "server/condor_config") +
                 ["; ".join(f'echo "{k}=$(condor_config_val {k} 2>&1)"' for k in knobs)], check=False)
    note("knobs", r.stdout.strip())

    procs["server"] = pool.start_node("server"); time.sleep(3)
    # launcher as a systemd user unit on both hosts (x5/x6 lesson)
    print(subprocess.run(["sh", "-c",
        f"systemd-run --user --unit={UNIT} --collect sh -c "
        f"'exec env {POOL_ENV} python3 {C}/mixed_shapes_pool.py launcher {D} >>{D}/launcher-a.log 2>&1'; sleep 1; "
        f"systemctl --user show {UNIT} -p ActiveState -p ControlGroup --no-pager; "
        f"cat {D}/launcher-a.log"], capture_output=True, text=True).stdout, flush=True)
    procs["ep-a"] = pool.start_node("ep-a")
    remote(f"""systemd-run --user --unit={UNIT} --collect sh -c 'exec env {POOL_ENV} python3 {C}/mixed_shapes_pool.py launcher {D} >>{D}/launcher.log 2>&1'
sleep 1; systemctl --user show {UNIT} -p ActiveState -p ControlGroup --no-pager; cat {D}/launcher.log""")
    remote(f"""setsid -f sh -c 'echo $$ >{D}/ep.pid; exec env {POOL_ENV} python3 {C}/mixed_shapes_pool.py run-node {D} ep-b' </dev/null >>{D}/ep.log 2>&1
sleep 5; cat {D}/ep.log; podman ps --format '{{{{.Names}}}} {{{{.Status}}}}' | grep condormixed; ss -ltn | grep -E '{REMOTE_PORT}|{SERVER_PORT}'""")

    deadline = time.time() + 120
    while True:
        rr = pool.farmd("queue", check=False)
        workers = []
        if rr.returncode == 0:
            try: workers = json.loads(rr.stdout).get("workers", [])
            except Exception: pass
        print("queue workers=", [(w.get("id"), w.get("ad", {}).get("cpus"),
              w.get("ad", {}).get("memory_bytes"), w.get("ad", {}).get("labels")) for w in workers], flush=True)
        if len(workers) >= 2:
            EVID["initial_workers"] = workers; break
        if time.time() > deadline: raise RuntimeError(f"ads: {rr.stdout} {rr.stderr}")
        time.sleep(3)
    schedd_ads = tool("condor_status", "-schedd", "-af", "Name", check_rc=False)
    SCHEDD = schedd_ads.stdout.split()[0]
    cfg = json.loads((D / "backend.json").read_text()); cfg["schedd"] = SCHEDD
    (D / "backend.json").write_text(json.dumps(cfg))
    note("schedd", SCHEDD)
    snapshot("empty")

    # Phase A: per EP 7c/13312MiB of 8c/16384 (4c/1024 + 1c/8192 + 2c/4096)
    a = []
    for host, label in (("a", "host-a"), ("b", "host-b")):
        a.append(submit(f"p1{host}-cpu", "long", 3500, 1024, label))
        a.append(submit(f"p1{host}-mem", "long", 500, 8192, label))
        a.append(submit(f"p1{host}-mid", "long", 1500, 4096, label))
    got, secs = wait_status(a, 2, label="A-running")
    check("A-six-running", all(v == 2 for v in got.values()),
          f"statuses {got} after {secs:.0f}s of polling")
    snapshot("A-running")

    # 1c/4096 cannot fit 1c/3072 leftover; 1c/2048 can
    waiters = [submit("p1a-memwait", "quick", 500, 4096, "host-a"),
               submit("p1b-memwait", "quick", 500, 4096, "host-b")]
    time.sleep(14)  # several 5s cycles
    s, q = snapshot("A-memwaiters")
    st = farm_status(q)
    check("A-memwaiters-idle", all(st[i]["JobStatus"] == 1 for i in waiters),
          f"waiter statuses {[st[i]['JobStatus'] for i in waiters]} beside 3072MiB leftovers")
    fits = [submit("p1a-fit", "medium", 500, 2048, "host-a"),
            submit("p1b-fit", "medium", 500, 2048, "host-b")]
    got, secs = wait_status(fits, 2, timeout=120, label="A-fit-running")
    s, q = snapshot("A-full")
    st = farm_status(q)
    check("A-fit-runs-past-waiter",
          all(st[i]["JobStatus"] == 2 for i in fits) and all(st[i]["JobStatus"] == 1 for i in waiters),
          f"fit {[st[i]['JobStatus'] for i in fits]} waiters {[st[i]['JobStatus'] for i in waiters]}")
    pslots = [x for x in s if not x.get("DynamicSlot")]
    check("A-pslot-leftovers",
          sorted((x.get("FarmNode"), x.get("Cpus"), x.get("Memory")) for x in pslots)
          == [("ep-a", 0, 1024), ("ep-b", 0, 1024)],
          f"{[(x.get('Name'), x.get('Cpus'), x.get('Memory'), x.get('Disk')) for x in pslots]}")
    cpuwait = submit("a-cpuwait", "quick", 500, 512)
    time.sleep(12)
    s, q = snapshot("A-cpuwaiter")
    st = farm_status(q)
    running = [i for i in a + fits if st[i]["JobStatus"] == 2]
    check("A-eight-concurrent-cpuwait-idle", len(running) == 8 and st[cpuwait]["JobStatus"] == 1,
          f"{len(running)} running, cpuwait (1c/512, memory fits) status={st[cpuwait]['JobStatus']}")
    rr = pool.farmd("queue", check=False)
    EVID["queue_A"] = json.loads(rr.stdout) if rr.returncode == 0 else rr.stderr
    print("farmd queue workers during A:", json.dumps(
        EVID["queue_A"].get("workers") if isinstance(EVID["queue_A"], dict) else EVID["queue_A"])[:1600], flush=True)
    remote_cap(f"echo ---host-b-connections; ss -tn state established | grep -E '{SERVER_PORT}|{REMOTE_PORT}'; "
               "echo ---host-b-containers; podman ps --format '{{.Names}} {{.Status}}'; "
               f"echo ---host-b-job-containers; env -u CONTAINERS_STORAGE_CONF -u CONTAINERS_CONF_OVERRIDE podman --root {D}/storage/root --runroot {D}/storage/run ps --format '{{{{.ID}}}} {{{{.Names}}}} {{{{.Status}}}}'")
    print(subprocess.run(["sh", "-c",
        f"echo ---host-a-connections; ss -tn state established | grep -E '{SERVER_PORT}|{LOCAL_PORT}|{REMOTE_PORT}'; "
        "echo ---host-a-containers; podman ps --format '{{.Names}} {{.Status}}'; "
        f"echo ---host-a-job-containers; env -u CONTAINERS_STORAGE_CONF -u CONTAINERS_CONF_OVERRIDE podman --root {D}/storage/root --runroot {D}/storage/run ps --format '{{{{.ID}}}} {{{{.Names}}}} {{{{.Status}}}}'"],
        capture_output=True, text=True).stdout, flush=True)

    snapshot("A-before-collect")

    for jid in a + fits + waiters + [cpuwait]:
        collect(jid)
    snapshot("A-done")

    # Phase B: no host label. 11 Condor CPUs, one EP holds 8; 1100MiB
    # tests memory quantization against the d-slot ad.
    b = [submit("b-cpu1", "medium", 3500, 1100),
         submit("b-cpu2", "medium", 3500, 1024),
         submit("b-mem", "medium", 500, 8192),
         submit("b-mid", "medium", 1500, 4096)]
    got, secs = wait_status(b, 2, timeout=150, label="B-running")
    s, q = snapshot("B-running")
    st = farm_status(q)
    hosts = sorted({text(st[i], "RemoteHost").split("@")[-1] for i in b})
    check("B-four-concurrent-both-hosts",
          all(st[i]["JobStatus"] == 2 for i in b) and len(hosts) == 2,
          f"remote hosts {[(JOBS[i]['tag'], st[i].get('RemoteHost')) for i in b]}")
    for jid in b:
        collect(jid)
    snapshot("B-done")
    ok = [j for j in JOBS.values() if j.get("state") == "succeeded"]
    check("all-farmd-succeeded", len(ok) == len(JOBS),
          f"{len(ok)}/{len(JOBS)} succeeded; "
          f"workers {[(j['tag'], j.get('worker'), j.get('attempts')) for j in JOBS.values()]}")
finally:
    (C / f"{D.name}-evidence.json").write_text(json.dumps({**EVID, "jobs": JOBS, "snapshots": SNAPSHOTS, "checks": CHECKS}, indent=1, default=str))
    remote(f"""echo ---teardown-host-b; podman stop condormixed-{D.name}-ep-b 2>/dev/null || true
systemctl --user stop {UNIT} 2>/dev/null || true; sleep 2
podman ps -a --filter name=condormixed --format '{{{{.Names}}}} {{{{.Status}}}}'; echo containers-end; env -u CONTAINERS_STORAGE_CONF -u CONTAINERS_CONF_OVERRIDE podman --root {D}/storage/root --runroot {D}/storage/run ps -a --format '{{{{.Names}}}} {{{{.Status}}}}'; echo job-containers-end
systemctl --user list-units 'condormixed*' --no-pager; ss -ltn | grep -E ':({SERVER_PORT}|{LOCAL_PORT}|{REMOTE_PORT}) '; echo ports-end
ps -u $USER -o pid,etime,comm | grep -i condormixed; echo procs-end
tail -5 {D}/launcher.log""", check_rc=False)
    for p in procs.values():
        if p.poll() is None:
            try: os.killpg(p.pid, signal.SIGTERM)
            except ProcessLookupError: pass
    for p in procs.values():
        try: p.wait(timeout=25)
        except subprocess.TimeoutExpired: os.killpg(p.pid, signal.SIGKILL); p.wait()
    print(subprocess.run(["sh", "-c",
        f"systemctl --user stop {UNIT} 2>/dev/null; sleep 2; echo ---teardown-host-a; "
        "podman ps -a --filter name=condormixed --format '{{.Names}} {{.Status}}'; echo containers-end; "
        f"env -u CONTAINERS_STORAGE_CONF -u CONTAINERS_CONF_OVERRIDE podman --root {D}/storage/root --runroot {D}/storage/run ps -a --format '{{{{.Names}}}} {{{{.Status}}}}'; echo job-containers-end; "
        "systemctl --user list-units 'condormixed*' --no-pager; "
        f"ss -ltn | grep -E ':({SERVER_PORT}|{LOCAL_PORT}|{REMOTE_PORT}) '; echo ports-end; "
        "ps -u $USER -o pid,etime,comm | grep -i condormixed; echo procs-end"],
        capture_output=True, text=True).stdout, flush=True)
    print("EVIDENCE", C / f"{D.name}-evidence.json", flush=True)
