#!/usr/bin/env python3
import json, os, pathlib, secrets, shutil, signal, socket, subprocess, sys, time
from collections.abc import Collection, Sequence
from typing import TypedDict, cast
Json = str | int | float | bool | None | list["Json"] | dict[str, "Json"]
class Attempt(TypedDict, total=False):
    worker: str
    outcome: str | None
    reason: str | None
    generation: int
class Job(TypedDict):
    id: str
    state: str
    attempts: list[Attempt]
class Answer(TypedDict, total=False):
    job: Job
    explain: str
D=pathlib.Path(sys.argv[1]).resolve()
BIN=pathlib.Path(sys.argv[2]).resolve() if len(sys.argv)>2 else pathlib.Path("rs/target/debug/farmd").resolve()
# The pin comes from the tree, not the typist: a dirty tree or a
# hash that isn't HEAD refuses before anything starts.
REPO=pathlib.Path(__file__).resolve().parents[4]
HEAD=subprocess.run(["git","-C",str(REPO),"rev-parse","HEAD"],capture_output=True,text=True,check=True).stdout.strip()
DIRTY=subprocess.run(["git","-C",str(REPO),"status","--porcelain"],capture_output=True,text=True,check=True).stdout
if DIRTY: sys.exit(f"tree isn't clean, so no commit names this farmd:\n{DIRTY}")
PIN=sys.argv[3] if len(sys.argv)>3 else HEAD
if PIN!=HEAD: sys.exit(f"pin {PIN} isn't HEAD {HEAD}")
IMG=os.environ.get("CONDOR_IMAGE","localhost/htcondor/base@sha256:b35bc44b8852dd1fc8187aaad4103b385fd392edeb05bf4b9bb509e03187e6cf")
SUF=secrets.token_hex(3)
SRV, A, B = f"srv{SUF}", f"epa{SUF}", f"epb{SUF}"
PORTS={SRV:20018, A:20020, B:20022}
procs: dict[str, subprocess.Popen[bytes]] = {}
def run(args: Sequence[str | pathlib.Path], check: bool = True, timeout: float = 300, env: dict[str, str] | None = None, cwd: str | pathlib.Path | None = None, scrub: bool = False) -> subprocess.CompletedProcess[str]:
    e={k:v for k,v in os.environ.items() if not (scrub and k.startswith("CONTAINERS_"))}; e["TMPDIR"]=str(D/"tmp")
    if env: e.update(env)
    r=subprocess.run([str(a) for a in args],capture_output=True,text=True,timeout=timeout,env=e,cwd=cwd)
    if check and r.returncode: raise RuntimeError(f"{args} rc={r.returncode}\n{r.stdout[-2000:]}\n{r.stderr[-2000:]}")
    return r
def log(*a: object) -> None: print(time.strftime("%H:%M:%S"),*a,flush=True)
def guest() -> str:
    ctx=D/"ctx"; ctx.mkdir(parents=True)
    (ctx/"guest.c").write_text(r'''
#include <stdio.h>
#include <unistd.h>
#include <stdlib.h>
#include <dirent.h>
#include <string.h>
int main(int argc,char**argv){int secs=argc>1?atoi(argv[1]):5;
 int pids=0,readable=0,family=0; DIR*d=opendir("/proc"); struct dirent*e;
 while(d&&(e=readdir(d))){if(e->d_name[0]<'0'||e->d_name[0]>'9')continue;pids++;
  char p[256]; snprintf(p,256,"/proc/%s/environ",e->d_name); FILE*f=fopen(p,"rb");
  if(f){char b[8192]; size_t n=fread(b,1,8192,f); fclose(f); if(n)readable++;
   for(size_t i=0;i+12<n;i++) if(!memcmp(b+i,"FamilySession",13)||!memcmp(b+i,"CONDOR_PRIVATE",14)) family++;}}
 sleep(secs); FILE*f=fopen("/work/out.txt","w");
 fprintf(f,"guest secs=%d pids=%d environ_readable=%d family_hits=%d\n",secs,pids,readable,family);
 fclose(f); puts("guest-log"); return 0;}
''')
    run(["cc","-O2","-o",ctx/"guest",ctx/"guest.c"])
    for w in run(["ldd",ctx/"guest"]).stdout.split():
        if w.startswith("/"):
            dst=ctx/w.lstrip("/"); dst.parent.mkdir(parents=True,exist_ok=True); shutil.copy(w,dst)
    (ctx/"Containerfile").write_text("FROM scratch\nCOPY . /\n")
    storage=D/"storage"; p: list[str | pathlib.Path] = ["podman","--root",storage/"root","--runroot",storage/"run"]
    run([*p,"build","-q","-t","localhost/pool-proof-guest",ctx],scrub=True)
    dig=run([*p,"image","inspect","localhost/pool-proof-guest","--format","{{.Digest}}"],scrub=True).stdout.strip()
    return f"localhost/pool-proof-guest@{dig}"
def main() -> str:
    # preflight: refuse rather than adapt
    if D.exists() and any(D.iterdir()): sys.exit("workdir not fresh")
    for n,p in PORTS.items():
        with socket.socket() as s:
            try: s.bind(("127.0.0.1",p))
            except OSError: sys.exit(f"port {p} busy")
        r=run(["podman","ps","-a","--filter",f"name=farmd-condor-{n}","--format","{{.Names}}"],check=False)
        if r.stdout.strip(): sys.exit(f"container exists {n}")
    global OWNED; D.mkdir(parents=True); OWNED=True; D.chmod(0o700); (D/"tmp").mkdir()
    log("farmd commit",PIN,"binary",BIN)
    image=guest(); log("guest",image,"nodes",SRV,A,B)
    root=D/"pool"
    for name,tier,label in [(A,"internal","host-a"),(B,"approved-only","host-b")]:
        (D/f"{name}.json").write_text(json.dumps({
            "state_dir":str(D/f"{name}-wstate"),"slots":4,"cpus":4,
            "memory_bytes":8589934592,"disk_bytes":8000000000,
            "labels":["linux",label],"data_tier":tier,"veto_file":str(root/name/"veto"),
            "profiles":{p:{"argv":["/guest",str(secs)],"classes":["ci","backfill"],
                "executor":{"kind":"podman","image":image,"pids":32,"storage_root":str(D/"storage")}}
                for p,secs in (("quick",3),("long",600))}}))
    (D/"pool.json").write_text(json.dumps({
        "domain":"pool.invalid","operator_user":os.environ["USER"],"submitter":"me",
        "condor_image":IMG,"farmd_binary":str(BIN),"state_root":str(root),
        "server":{"name":SRV,"address":"127.0.0.1","port":PORTS[SRV]},
        "nodes":[{"name":A,"address":"127.0.0.1","port":PORTS[A],"worker_config":f"{A}.json"},
                 {"name":B,"address":"127.0.0.1","port":PORTS[B],"worker_config":f"{B}.json"}],
        "token_lifetime_secs":7200,"upload_quota_bytes":1048576,"upload_quota_files":8,
        "capacity_staleness_secs":120}))
    text=run([BIN,"htcondor","pool-templates","--config",D/"pool.json"]).stdout
    (D/"templates.txt").write_text(text)
    # split mechanically on file markers
    units: dict[str, str] = {}
    for chunk in text.split("\n# ===== ")[1:]:
        head,_,body=chunk.partition("\n")
        path=head.split("  (")[0].strip()
        if path.startswith("~/.config"):
            units[pathlib.Path(path).name]=body; continue
        f=pathlib.Path(path); f.parent.mkdir(parents=True,exist_ok=True); f.write_text(body)
        if "mode 755" in head: f.chmod(0o755)
    # Host fact, not template: farmd clears tool environments, and this
    # host's Condor image lives in agent Podman storage.
    cenv="".join(f"export {k}={v}\n" for k,v in os.environ.items() if k.startswith("CONTAINERS_"))
    for f in (root/"bin").iterdir():
        f.write_text(f.read_text().replace("#!/bin/sh\n","#!/bin/sh\n"+cenv,1))
    for name in (A,B): shutil.copy(D/f"{name}.json", root/name/"worker.json")
    # parse every config, no network, no daemon
    for name in (SRV,A,B,"usr"):
        cfg=root/name/"condor_config"
        r=run(["podman","run","--rm","--pull=never","--network=none","--userns=keep-id",
               "-v",f"{root}:{root}:Z","-e",f"CONDOR_CONFIG={cfg}",
               "--entrypoint","/usr/bin/condor_config_val",IMG,"DAEMON_LIST"],check=False)
        log("config_val",name,r.returncode,r.stdout.strip(),r.stderr.strip()[-200:]); assert r.returncode==0, (name,r.stdout,r.stderr)
        # also ask for our knobs
        for k in ("STARTD_CRON_AUTOPUBLISH","COLLECTOR_REQUIREMENTS","SLOT_TYPE_1_START","WANT_VACATE"):
            r2=run(["podman","run","--rm","--pull=never","--network=none","--userns=keep-id",
                   "-v",f"{root}:{root}:Z","-e",f"CONDOR_CONFIG={cfg}",
                   "--entrypoint","/usr/bin/condor_config_val",IMG,k],check=False)
            log(" ",k,r2.returncode,r2.stdout.strip()[:160])
    run([root/"mint-tokens"],timeout=300)
    log("tokens minted")
    def start(name: str, args: Sequence[str]) -> None:
        procs[name]=subprocess.Popen([str(a) for a in args],stdout=open(D/f"{name}.out","wb"),
            stderr=subprocess.STDOUT,start_new_session=True,env={**os.environ,"TMPDIR":str(D/"tmp")})
        log("started",name,procs[name].pid)
    def execstart(unit: str) -> list[str]:
        # run ExecStartPre first, as systemd would
        for l in units[unit].splitlines():
            pass
        body=units[unit]
        import shlex as _s
        pre=[]; grab=False
        for l in body.splitlines():
            if l.startswith("ExecStartPre="): grab=True; l=l[13:]
            elif grab and not l.startswith(" "): break
            if grab: pre.append(l.rstrip("\\").strip())
        if pre: run(_s.split(" ".join(pre)))
        lines=[]; grab=False
        for l in body.splitlines():
            if l.startswith("ExecStart="): grab=True; l=l[10:]
            elif grab and not l.startswith(" "): break
            if grab: lines.append(l.rstrip("\\").strip())
        import shlex; return shlex.split(" ".join(lines))
    for name in (A,B): start(f"launcher-{name}",execstart(f"farmd-launcher-{name}.service"))
    start(SRV,execstart(f"farmd-condor-{SRV}.service"))
    for name in (A,B): start(name,execstart(f"farmd-condor-{name}.service"))
    backend=root/"backend.json"
    def farmd(*args: str | pathlib.Path, check: bool = True, timeout: float = 300) -> subprocess.CompletedProcess[str]:
        return run([BIN,*args,"--backend-config",backend],check=check,timeout=timeout)
    def wait_ready(deadline: float = 420) -> dict[str, Json]:
        t0=time.time()
        while time.time()-t0<deadline:
            r=run([BIN,"htcondor","pool-check","--backend-config",backend],check=False,timeout=120)
            log("pool-check",r.returncode,r.stdout.strip()[-400:],r.stderr.strip()[-200:])
            if r.returncode==0: return cast("dict[str, Json]", json.loads(r.stdout))
            time.sleep(10)
        raise RuntimeError("pool never ready")
    print("READY",json.dumps(wait_ready()),flush=True)
    r=run([root/"bin/condor_status","-schedd","-af","Name"],env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
    name=r.stdout.split()[0]; log("schedd",name)
    bcfg=cast("dict[str, Json]", json.loads(backend.read_text())); bcfg["schedd"]=name; backend.write_text(json.dumps(bcfg))
    def submit(key: str, profile: str = "quick", cls: str = "ci", cpus: int = 1, extra: tuple[str, ...] = ()) -> subprocess.CompletedProcess[str]:
        r=farmd("submit","--idempotency-key",key,"--profile",profile,"--class",cls,
                "--cpus",str(cpus),"--memory-bytes","536870912","--output","out.txt",
                "--timeout-secs","900",*extra,check=False)
        log("submit",key,r.returncode,r.stdout.strip()[-500:],r.stderr.strip()[-300:])
        return r
    def jobid(r: subprocess.CompletedProcess[str]) -> str: return cast(Answer, json.loads(r.stdout))["job"]["id"]
    def status(j: str) -> Answer: return cast(Answer, json.loads(farmd("status","--job",j).stdout))
    def wait_job(j: str, states: Collection[str], deadline: float = 600) -> Answer:
        t0=time.time()
        while time.time()-t0<deadline:
            st=status(j); log("job",j,st["job"]["state"],st.get("explain","")[:200],
                [(a.get("worker"),a.get("outcome")) for a in st["job"]["attempts"]])
            if st["job"]["state"] in states: return st
            time.sleep(10)
        raise RuntimeError(f"{j} never {states}")
    # undecided leaves no record
    r=submit("undecided"); assert r.returncode!=0 and "classification-undecided" in r.stderr; assert not list((root/SRV/"farmd-state").rglob("job-*.json")) if (root/SRV/"farmd-state").exists() else True
    # internal only on A
    j=jobid(submit("internal1",extra=("--classification","internal-only")))
    st=wait_job(j,{"succeeded","failed","could_not_run"})
    assert st["job"]["state"]=="succeeded" and st["job"]["attempts"][-1]["worker"]==A, st
    out=D/"collected1"; farmd("collect","--job",j,"--out",out)
    log("internal out",(out/"out.txt").read_text())
    # approved pinned to B by label
    j=jobid(submit("approved1",extra=("--classification","external-approved","--approval-ref","a"*64,"--require","host-b")))
    st=wait_job(j,{"succeeded","failed","could_not_run"})
    assert st["job"]["state"]=="succeeded" and st["job"]["attempts"][-1]["worker"]==B, st
    log("approved ok on",B)
    # veto A: job stays idle with no starts, then clear
    (root/A/"veto").write_text("veto\n"); time.sleep(45)
    j=jobid(submit("vetoed1",extra=("--classification","internal-only")))
    time.sleep(70); st=status(j); log("vetoed job",st["job"]["state"],st["job"]["attempts"],st.get("explain"))
    assert not st["job"]["attempts"], st
    (root/A/"veto").unlink()
    st=wait_job(j,{"succeeded","failed"}); assert st["job"]["state"]=="succeeded"
    log("veto cleared, job ran")
    # reclaim: long backfill holding A, then primary needs host
    jb=jobid(submit("backfill1",profile="long",cls="backfill",cpus=4,extra=("--classification","internal-only","--max-attempts","1")))
    st=wait_job(jb,{"running"},deadline=420); log("backfill running",st["job"]["attempts"])
    # Checked listing, identity by recorded ID: a name pattern or a
    # count could pass over the wrong container entirely.
    def guests() -> str:
        return run(["podman","--root",D/"storage/root","--runroot",D/"storage/run","ps","-a","--no-trunc","--format","{{.ID}} {{.Names}}"],scrub=True).stdout
    rows=[]
    for _ in range(60):
        rows=[l.split() for l in guests().splitlines() if f"farmd-{jb}-" in l]
        if rows: break
        time.sleep(2)
    assert len(rows)==1 and len(rows[0][0])==64, rows
    backfill_id=rows[0][0]; log("backfill container",rows[0])
    jp=jobid(submit("primary1",cpus=4,extra=("--classification","internal-only")))
    st=wait_job(jp,{"succeeded","failed","could_not_run"},deadline=900)
    log("primary",st["job"]["state"],st["job"]["attempts"])
    assert st["job"]["state"]=="succeeded" and len(st["job"]["attempts"])==1, st
    time.sleep(5)
    after=guests(); log("containers after primary",repr(after))
    assert backfill_id not in after, (backfill_id,after)
    assert not after.strip(), after
    # The evicted record settles too: the launch client waits for the
    # aborted result before exiting, so the starter transfers it
    # rather than holding the job on a missing file.
    stb=wait_job(jb,{"failed","could_not_run","cancelled"},deadline=600)
    log("backfill final",stb["job"]["state"],stb["job"]["attempts"],stb.get("explain"))
    assert stb["job"]["attempts"] and stb["job"]["attempts"][-1].get("outcome"), stb
    # Exit-75, asserted: the ad still advertises `quick` (profiles
    # are static in the condor config), while the worker config the
    # wrapper reads no longer has it. That's config drift, not a
    # race, so the job matches, exits 75 on every start, and each
    # reason has to ride +FailureFiles onto its own attempt. The
    # two-second poll watches every generation; ingest closes one
    # generation from the spool, so a poll that slept past two
    # starts couldn't claim this.
    wcfg=cast("dict[str, Json]", json.loads((root/A/"worker.json").read_text())); wcfg["profiles"]={"other": cast("dict[str, Json]", wcfg["profiles"])["quick"]}
    (root/A/"worker.json").write_text(json.dumps(wcfg))
    j=jobid(submit("fault1",extra=("--classification","internal-only","--max-attempts","3")))
    t0=time.time()
    while True:
        st=status(j)
        if st["job"]["state"] in {"could_not_run","failed","succeeded"}: break
        assert time.time()-t0<900, st
        time.sleep(2)
    log("exit75 final",st["job"]["state"],[(a.get("generation"),a.get("outcome"),a.get("reason")) for a in st["job"]["attempts"]])
    assert st["job"]["state"]=="could_not_run" and len(st["job"]["attempts"])==3, st
    assert all("profile-absent" in (a.get("reason") or "") for a in st["job"]["attempts"]), st
    print("EXIT75 OK three profile-absent reasons",flush=True)
    return "ok"
RESULT: str | None = None; OWNED = False; ERROR: BaseException | None = None
try:
    RESULT=main()
except BaseException as e:  # keep the real reason, preflight included
    ERROR=e
left=guests=[]
if OWNED:
    for name,p in reversed(list(procs.items())):
        try: os.killpg(p.pid,signal.SIGTERM)
        except Exception: pass
    # Wait for the groups to actually go, bounded, rather than
    # sleeping a round number and killing whatever's still working.
    t0=time.time()
    while time.time()-t0<60 and any(p.poll() is None for p in procs.values()): time.sleep(.2)
    for name,p in procs.items():
        if p.poll() is None:
            try: os.killpg(p.pid,signal.SIGKILL)
            except Exception: pass
    for p in procs.values():
        try: p.wait(timeout=30)
        except Exception: pass
    r=run(["podman","ps","-a","--format","{{.Names}}"])
    left=[n for n in r.stdout.splitlines() if SUF in n]
    r=run(["podman","--root",D/"storage/root","--runroot",D/"storage/run","ps","-a","--format","{{.Names}}"],scrub=True)
    guests=[n for n in r.stdout.splitlines() if n.strip()]
    print("teardown left",left,guests,flush=True)
    for n in left: subprocess.run(["podman","rm","-f",n],capture_output=True)
    for n in guests: subprocess.run(["podman","--root",str(D/"storage/root"),"--runroot",str(D/"storage/run"),"rm","-f",n],capture_output=True,env={k:v for k,v in os.environ.items() if not k.startswith("CONTAINERS_")})
if ERROR is not None: raise ERROR
assert not left and not guests, (left,guests)
assert RESULT=="ok"
print("PROOF OK farmd",PIN,flush=True)
