#!/usr/bin/env python3
# Disposable loopback proof for governed placement (#3186).
#
# First run at 61578ef983 died before readiness: the governed
# launcher wrote cpu.weight.idle, which this kernel doesn't offer.
# The pin is now 38e1840f1ba9 (cpu.idle, bookkeeping units, ClassAd
# precedence with required-mode evaluation; farm 300/300, delta READY). The hash above names what the author read; the
# driver itself takes its pin from the tree, compares the binary
# against an expected hash, and refuses any other. Read
# CHECKLIST.md first, especially the release gates and section 5.
#
# Three staging facts change what a run may claim, and the code names
# each one where it bites. Steady-state reclaim can't match, since
# governed START already mirrors the launcher's shared-base and
# shared-disk terms, so reclaim runs through disk config drift and
# only under an explicit acknowledgement below. A running governor
# heals its fact in a second and the heartbeat heals the snapshot in
# ten, so the broken-file legs stop the launcher and hand-refresh
# the other file to isolate the one under test. Condor governed work
# doesn't mount an ext4 image either, whatever disk_quota says, so
# disk here is admission accounting and the mount check in teardown
# should find nothing.
#
# Usage, once the coordinator window in CHECKLIST.md is granted:
#   PLACEMENT_PROOF_REVIEWED=<full pin> \
#   PLACEMENT_PROOF_BINARY_SHA256=<sha256 of BIN from that tree> \
#   PLACEMENT_PROOF_DISK_FLOOR_BYTES=<bytes> \
#   PLACEMENT_PROOF_RECLAIM_DRIFT=1 PLACEMENT_PROOF_REPO=<tree> \
#   python3 driver.py WORKDIR BIN PIN
# The drift variable says a person accepted that trigger for the
# reclaim cases; without it the driver refuses rather than passing
# drift off as ordinary memory reclaim. The accounted leg further
# down exists but stays off, and this command leaves
# PLACEMENT_PROOF_ACCOUNTED unset: the driver refuses if it's set at
# all, because raw request carving is still owed and turning the leg
# on would expand the claim in the window meant to settle the
# narrower list. Enabling it takes a code change and a new review.
import copy, fcntl, hashlib, json, os, pathlib, secrets, shlex, shutil, signal
import socket, subprocess, sys, threading, time
from collections.abc import Callable, Collection, Sequence
from types import FrameType
from typing import NoReturn, TypedDict, TypeVar, cast
Json = str | int | float | bool | None | list["Json"] | dict[str, "Json"]
Ad = dict[str, Json]  # a condor_status or condor_q ad, as -json renders it
ClassAd = dict[str, str | int | bool | None]  # a fixture ad for classad_eval; None is absent
T = TypeVar("T"); U = TypeVar("U")
class Attempt(TypedDict, total=False):
    worker: str
    outcome: str | None
    reason: str | None
    generation: int
class Job(TypedDict, total=False):
    id: str
    state: str
    attempts: list[Attempt]
    evictions: int
class Answer(TypedDict, total=False):
    job: Job
    explain: str
class Scope(TypedDict, total=False):
    unit: str
    pid: int
    cgroup: str
    boot_id: str
class State(TypedDict, total=False):
    scope: Scope
    scopes: list[Scope]
    binary_sha256: str
    governor_lock: pathlib.Path
    root: pathlib.Path
    launcher_stopped: bool
class ExecutorBase(TypedDict):
    kind: str
class Executor(ExecutorBase, total=False):
    image: str
    pids: int
    storage_root: str
class Profile(TypedDict):
    argv: list[str]
    classes: list[str]
    placements: list[str]
    executor: Executor
class Probe(TypedDict):
    kind: str
    path: str
class Oversubscription(TypedDict):
    foreground_cpu_milli: int
    foreground_memory_milli: int
    background_memory_milli: int
class BackgroundBase(TypedDict):
    concurrency: int
class Background(BackgroundBase, total=False):
    memory_cap_bytes: int
    memory_cap_percent: int
class GovernorBase(TypedDict):
    preset: str
    probe: Probe
    cpu_floor_percent: int
    cpu_ceiling_percent: int
    memory_floor_percent: int
    memory_ceiling_percent: int
    idle_after_secs: int
    ramp_step_percent: int
    ramp_interval_secs: int
    external_cpu_block_percent: int
    host_memory_reserve_percent: int
    probe_max_age_secs: int
    disk_quota: str
    oversubscription: Oversubscription
class Governor(GovernorBase, total=False):
    background: Background
class WorkerBase(TypedDict):
    state_dir: str
    slots: int
    cpus: int
    memory_bytes: int
    disk_bytes: int
    labels: list[str]
    data_tier: str
    veto_file: str
    profiles: dict[str, Profile]
class Worker(WorkerBase, total=False):
    governor: Governor
class Server(TypedDict):
    name: str
    address: str
    port: int
class Node(TypedDict):
    name: str
    address: str
    port: int
    worker_config: str
class EphemeralPorts(TypedDict):
    low: int
    high: int
class Pool(TypedDict):
    domain: str
    operator_user: str
    submitter: str
    condor_image: str
    farmd_binary: str
    state_root: str
    server: Server
    nodes: list[Node]
    ephemeral_ports: EphemeralPorts
    token_lifetime_secs: int
    upload_quota_bytes: int
    upload_quota_files: int
    capacity_staleness_secs: int
class UnitCommands(TypedDict, total=False):
    ExecStart: list[str]
    ExecStartPre: list[list[str]]
class SubmitKw(TypedDict, total=False):
    cls: str
    placement: str
    millicores: int
    memory: int
    disk: int
D=pathlib.Path(sys.argv[1]).resolve()
BIN=pathlib.Path(sys.argv[2]).resolve()
PIN=sys.argv[3]
REPO=pathlib.Path(os.environ["PLACEMENT_PROOF_REPO"]).resolve()
HEAD=subprocess.run(["git","-C",str(REPO),"rev-parse","HEAD"],capture_output=True,text=True,check=True).stdout.strip()
DIRTY=subprocess.run(["git","-C",str(REPO),"status","--porcelain"],capture_output=True,text=True,check=True).stdout
if DIRTY: sys.exit(f"tree isn't clean, so no commit names this farmd:\n{DIRTY}")
if PIN!=HEAD: sys.exit(f"pin {PIN} isn't HEAD {HEAD}")
# The review gate isn't mechanical, so a person names it. An operator
# who hasn't seen READY FOR LIVE on this exact pin has nothing honest
# to put here, which is the point.
if os.environ.get("PLACEMENT_PROOF_REVIEWED")!=PIN:
    sys.exit("PLACEMENT_PROOF_REVIEWED must name the pin the cold review cleared for live")
# Governed START mirrors launcher admission, so a foreground job that
# needs reclaim in steady state simply never matches. Drift in
# disk_bytes is the deterministic route this driver has, and it
# isn't the same claim as memory reclaim on a standing pool.
if os.environ.get("PLACEMENT_PROOF_RECLAIM_DRIFT")!="1":
    sys.exit("PLACEMENT_PROOF_RECLAIM_DRIFT=1 must acknowledge that reclaim is triggered by disk config drift, because steady-state reclaim can't reach the launcher")
# Refuse the variable rather than the value, so nobody has to guess
# which spelling counts as on. The leg below stays as readable dead
# code for its own later window; it isn't a switch this run has.
if "PLACEMENT_PROOF_ACCOUNTED" in os.environ:
    sys.exit("PLACEMENT_PROOF_ACCOUNTED must stay unset: the accounted leg exists but stays off in this window, since raw request carving is still owed")
ACCOUNTED=False
IMG=os.environ.get("CONDOR_IMAGE","localhost/htcondor/base@sha256:b35bc44b8852dd1fc8187aaad4103b385fd392edeb05bf4b9bb509e03187e6cf")
SUF=secrets.token_hex(3)
SRV, A, B = f"srv{SUF}", f"epa{SUF}", f"epb{SUF}"
# The background port is the node's plus 1000, so it gets preflighted
# and teardown-checked like every other port.
PORTS={SRV:20018, A:20020, f"{A}-bg":21020, B:20022}
GIB=1<<30; MIB=1<<20; DISK=256*MIB; ENVELOPE_DISK=8000000000
procs: dict[str, subprocess.Popen[bytes]] = {}
STATE: State = {}  # what teardown needs, filled as the run earns it
def record_scope(scope: Scope) -> Scope:
    # Every scope the run sees, not just the latest. The driver
    # restarts the launcher more than once, and teardown checking
    # only the last record wouldn't be checking the governor.
    STATE["scope"]=scope
    scopes=STATE.setdefault("scopes",[])
    assert isinstance(scopes,list)
    key=(scope.get("unit"),scope.get("pid"),scope.get("cgroup"),scope.get("boot_id"))
    if key not in [(s.get("unit"),s.get("pid"),s.get("cgroup"),s.get("boot_id")) for s in scopes]:
        scopes.append(scope.copy())
    return scope
def run(args: Sequence[str | pathlib.Path], check: bool = True, timeout: float = 300, env: dict[str, str | None] | None = None, cwd: str | pathlib.Path | None = None, scrub: bool = False) -> subprocess.CompletedProcess[str]:
    e={k:v for k,v in os.environ.items() if not (scrub and k.startswith("CONTAINERS_"))}; e["TMPDIR"]=str(D/"tmp")
    for k,v in (env or {}).items():
        if v is None: e.pop(k,None)
        else: e[k]=v
    r=subprocess.run([str(a) for a in args],capture_output=True,text=True,timeout=timeout,env=e,cwd=cwd)
    if check and r.returncode: raise RuntimeError(f"{args} rc={r.returncode}\n{r.stdout[-2000:]}\n{r.stderr[-2000:]}")
    return r
def log(*a: object) -> None: print(time.strftime("%H:%M:%S"),*a,flush=True)
def wait_until(what: str, fn: Callable[[], T | None], deadline: float = 420, poll: float = 5) -> T:
    # Conditions with generous deadlines, never a sleep that assumes a
    # quiet machine. Cron periods and negotiation are real here.
    t0=time.time(); last: T | None = None
    while time.time()-t0<deadline:
        last=fn()
        if last: return last
        time.sleep(poll)
    raise RuntimeError(f"{what} never held; last={last!r}")
def write_json(path: pathlib.Path, value: object) -> None:
    path.parent.mkdir(parents=True,exist_ok=True)
    tmp=path.with_name(path.name+".driver-tmp"); tmp.write_text(json.dumps(value)); tmp.replace(path)
def read_json(path: pathlib.Path) -> dict[str, Json]:
    return cast(dict[str, Json], json.loads(path.read_text()))
def meminfo(key: str) -> int:
    for line in pathlib.Path("/proc/meminfo").read_text().splitlines():
        if line.startswith(key): return int(line.split()[1])*1024
    raise RuntimeError(f"/proc/meminfo has no {key}")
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
 fprintf(f,"guest secs=%d pids=%d environ_readable=%d family_hits=%d nice=%d\n",secs,pids,readable,family,nice(0));
 fclose(f); puts("guest-log"); return 0;}
''')
    run(["cc","-O2","-o",ctx/"guest",ctx/"guest.c"])
    for w in run(["ldd",ctx/"guest"]).stdout.split():
        if w.startswith("/"):
            dst=ctx/w.lstrip("/"); dst.parent.mkdir(parents=True,exist_ok=True); shutil.copy(w,dst)
    (ctx/"Containerfile").write_text("FROM scratch\nCOPY . /\n")
    storage=D/"storage"; p: list[str | pathlib.Path] = ["podman","--root",storage/"root","--runroot",storage/"run"]
    run([*p,"build","-q","-t","localhost/placement-proof-guest",ctx],scrub=True)
    dig=run([*p,"image","inspect","localhost/placement-proof-guest","--format","{{.Digest}}"],scrub=True).stdout.strip()
    return f"localhost/placement-proof-guest@{dig}"
def split_templates(text: str) -> tuple[dict[str, str], dict[str, str], dict[str, str]]:
    files: dict[str, str] = {}; units: dict[str, str] = {}; modes: dict[str, str] = {}
    for chunk in text.split("\n# ===== ")[1:]:
        head,_,body=chunk.partition("\n")
        path=head.split("  (")[0].strip(); modes[path]=head
        if path.startswith("~/.config"): units[pathlib.Path(path).name]=body
        else: files[path]=body
    return files,units,modes
def classad_check(files: dict[str, str], root: pathlib.Path, srv: str, a: str, pool_cfg: Pool, worker: Worker) -> None:
    # A real evaluator, because string assertions can't see operator
    # precedence: ClassAd's ?: binds tighter than *, and the first live
    # run watched a 1000-millicore job judge as a million while every
    # exact-clause assertion passed (fixed in 196f9cae). The
    # expressions and static Farm attributes come verbatim from the
    # generated configs, capacity terms carry the names and shapes the
    # startd cron renders, and their values come from this driver's
    # pool and worker config. Jobs mirror submit, exact declarations
    # beside rounded requests, with background requests decoupled.
    # This isn't the negotiator or collector, though: classad_eval has
    # read a regexp as true that the live collector matched nothing
    # with, so the collector cases judge the generated [.] form in
    # the evaluator only. A cron rename alone also escapes here, since
    # the fixtures supply the terms; a START rename doesn't, because
    # the true cases would stop matching.
    present=run(["podman","image","exists",IMG],check=False)
    if present.returncode:
        sys.exit(f"pinned Condor image isn't present, so classad_eval can't run: {IMG} "
                 f"(podman image exists rc={present.returncode} {present.stderr.strip()[-300:]})")
    def expr(text: str, key: str) -> str:
        found=[l.partition(" = ")[2] for l in text.splitlines() if l.startswith(key+" = ")]
        assert len(found)==1 and found[0],(key,found); return found[0]
    def static(text: str) -> ClassAd:
        keys=("FarmNode","FarmDataTier","FarmProfiles","FarmLabels","FarmGoverned","FarmPlacement")
        out: ClassAd = {}
        for line in text.splitlines():
            key,sep,val=line.partition(" = ")
            if sep and key in keys:
                out[key]=cast(str, json.loads(val)) if val.startswith('"') else {"True":True,"False":False}[val]
        assert out.get("FarmNode")==a and out.get("FarmGoverned") is True,out; return out
    fg_text=files[f"{root}/{a}/condor_config"]; bg_text=files[f"{root}/{a}-bg/condor_config"]
    srv_text=files[f"{root}/{srv}/condor_config"]
    fg_start=expr(fg_text,"SLOT_TYPE_1_START"); bg_start=expr(bg_text,"SLOT_TYPE_1_START")
    collector_req=expr(srv_text,"COLLECTOR_REQUIREMENTS")
    log("classad foreground START",fg_start); log("classad collector requirements",collector_req)
    fg_static,bg_static=static(fg_text),static(bg_text)
    domain=pool_cfg["domain"]; staleness=pool_cfg["capacity_staleness_secs"]
    other=[n["name"] for n in pool_cfg["nodes"] if n["name"]!=a][0]
    gov=worker["governor"]; over=gov["oversubscription"]; bg_cfg=gov["background"]
    factors=(over["foreground_cpu_milli"],over["foreground_memory_milli"],over["background_memory_milli"])
    assert factors==(1000,1000,1000),f"fixture arithmetic assumes the driver's raw factors, not {factors}"
    cpus=worker["cpus"]*1000; band_cpu=cpus*gov["cpu_floor_percent"]//100
    band_mem=worker["memory_bytes"]*gov["memory_floor_percent"]//100
    cap=bg_cfg.get("memory_cap_bytes")
    if cap is None: cap=worker["memory_bytes"]*bg_cfg["memory_cap_percent"]//100
    conc=bg_cfg["concurrency"]; slots=worker["slots"]; disk_env=worker["disk_bytes"]
    assert band_cpu%1000==0 and band_mem%MIB==0 and band_mem<worker["memory_bytes"],(band_cpu,band_mem)
    assert slots>=2 and conc>=2 and disk_env>DISK and band_mem>512*MIB and cap>512*MIB,(slots,conc,disk_env,band_mem,cap)
    # The clock margins have to outlast the container timeout that
    # contains them, or a slow podman start on a hot machine flips a
    # case that says nothing about the expression: a fixture stamped
    # now+60 stopped being future 30 seconds into its own startup,
    # and fresh cases expired 60 seconds before their timeout did.
    # FarmCapacityObserved therefore travels as an offset until
    # evaluate stamps it, right before the bounded container starts.
    # Fresh cases carry 25 of START's 30 skew seconds in hand, the
    # future case sits at +300, and the timeout ends inside both
    # windows, so a container that's too slow fails as a timeout
    # rather than as a precedence finding.
    assert "(time() - FarmCapacityObserved) >= -30" in fg_start,fg_start
    assert "(time() - FarmCapacityObserved) >= -30" in bg_start,bg_start
    fresh_skew=25; eval_timeout=min(120,staleness+fresh_skew-15)
    assert 30<=eval_timeout<staleness+fresh_skew and eval_timeout<300-30,(eval_timeout,staleness)
    fixtures=D/"classad-check"; fixtures.mkdir(); seen=[]
    def evaluate(name: str, expression: str, my: ClassAd, target: ClassAd, want: str) -> None:
        def ad(attrs: ClassAd) -> str:
            # classad_eval wants the bracket form, not the cron's bare
            # assignments, and None means the attribute is absent.
            lines=[]
            for k,v in attrs.items():
                if v is None: continue
                rendered=json.dumps(v) if isinstance(v,str) else "True" if v is True else "False" if v is False else str(v)
                lines.append(f"{k} = {rendered};\n")
            return "[\n"+"".join(lines)+"]\n"
        # The offset becomes a stamp only now, so the margins above
        # run from the container's start and not from whenever the
        # case happened to build its fixture.
        my=dict(my); observed=my.get("FarmCapacityObserved")
        if isinstance(observed,int): my["FarmCapacityObserved"]=int(time.time())+observed
        mine=fixtures/f"{name}.my.ad"; theirs=fixtures/f"{name}.target.ad"
        mine.write_text(ad(my)); theirs.write_text(ad(target))
        try:
            r=run(["podman","run","--rm","--pull=never","--network=none","--userns=keep-id",
                   "-v",f"{fixtures}:{fixtures}:ro,Z","--entrypoint","/usr/bin/classad_eval",IMG,
                   "-file",mine,"-target-file",theirs,"-quiet",expression],check=False,timeout=eval_timeout)
        except subprocess.TimeoutExpired:
            sys.exit(f"classad case {name} didn't finish in {eval_timeout}s, inside its clock "
                     "window: that's container startup on this host, not an expression answer")
        got=r.stdout.strip()
        assert r.returncode==0 and got==want,(name,want,got,r.returncode,r.stderr,expression,mine,theirs)
        seen.append(name); log("classad",name,got)
    def capacity(**overrides: str | int | bool | None) -> ClassAd:
        now=int(time.time())
        terms: ClassAd = {"FarmGovernorSchema":1,"FarmPreset":gov["preset"],"FarmBand":"active",
            "FarmBandSource":"governor","FarmBandCpuMillicores":band_cpu,"FarmBandMemoryBytes":band_mem,
            "FarmBandMaxCpuMillicores":cpus,"FarmBandMaxMemoryBytes":worker["memory_bytes"],
            "FarmBandObservedAt":now,"FarmCpuPercent":gov["cpu_floor_percent"],
            "FarmMemoryPercent":gov["memory_floor_percent"],"FarmForegroundCpuMilli":factors[0],
            "FarmForegroundMemoryMilli":factors[1],"FarmBackgroundMemoryMilli":factors[2],
            "FarmBaseCpuMillicores":cpus,"FarmBaseMemoryBytes":worker["memory_bytes"],
            "FarmBackgroundConcurrency":conc,"FarmMemoryShedding":False,"FarmExternalCpuPercent":0,
            "FarmDiskQuota":gov["disk_quota"],"FarmSoakMemoryCapBytes":cap,
            "FarmDeclaredCpuMillicores":0,"FarmDeclaredMemoryBytes":0,"FarmDeclaredBackgroundBytes":0,
            "FarmDeclaredDiskBytes":0,"FarmDeclaredSlots":0,"FarmDeclaredBackgroundSlots":0,
            "FarmEnvelopeDiskBytes":worker["disk_bytes"],"FarmCapacityObserved":fresh_skew,"FarmVetoed":False,
            "FarmEnvelopeCpus":worker["cpus"],"FarmEnvelopeMemoryMiB":worker["memory_bytes"]>>20,
            "FarmEnvelopeDiskKiB":worker["disk_bytes"]>>10,"FarmSlots":worker["slots"]}
        return {**terms,**overrides}
    def ceil(x: int, y: int) -> int: return -(-x//y)
    def governed(cpu: int = 1000, mem: int = 512*MIB, disk: int = DISK, cls: str = "ci") -> ClassAd:
        return {"FarmClass":cls,"FarmPlacement":"foreground","FarmClassification":"internal-only",
            "RequestCpus":ceil(cpu,1000),"RequestMemory":ceil(mem,MIB),"RequestDisk":ceil(disk,1024),
            "FarmCpuMillicores":cpu,"FarmMemoryBytes":mem,"FarmDiskBytes":disk}
    def background(mem: int = 512*MIB, disk: int = DISK) -> ClassAd:
        # Requests are bookkeeping here, as submit writes them; the
        # exact memory against the cap is the only memory bound.
        return {"FarmClass":"batch","FarmPlacement":"background","FarmClassification":"internal-only",
            "RequestCpus":1,"RequestMemory":128,"RequestDisk":1024,
            "FarmCpuMillicores":1000,"FarmMemoryBytes":mem,"FarmDiskBytes":disk}
    def fg(name: str, want: str, cap_terms: ClassAd | None = None, job: ClassAd | None = None) -> None:
        evaluate(name,fg_start,{**fg_static,**(capacity() if cap_terms is None else cap_terms)},
                 governed() if job is None else job,want)
    def bg(name: str, want: str, cap_terms: ClassAd | None = None, job: ClassAd | None = None) -> None:
        evaluate(name,bg_start,{**bg_static,**(capacity() if cap_terms is None else cap_terms)},
                 background() if job is None else job,want)
    # Exact declarations at the configured factor of 1000, then each
    # band edge on its own. RequestCpus for a job just past the band
    # stays inside the envelope, so the band term settles the case.
    fg("exact-governed","true")
    fg("at-band-factor-1000","true",job=governed(band_cpu,band_mem))
    fg("past-band-cpu","false",job=governed(band_cpu+1))
    fg("past-band-memory","false",job=governed(1000,band_mem+1))
    # Fallbacks, both sides of the edge: a raw RequestCpus would let
    # the past-band job through, and a conversion applied twice would
    # refuse the one at the band. Disk rides along at the band, since
    # the envelope's KiB term already refuses a larger RequestDisk.
    fg("missing-cpu-fallback-at-band","true",
       job={**governed(),"FarmCpuMillicores":None,"RequestCpus":band_cpu//1000})
    fg("missing-cpu-fallback-past-band","false",
       job={**governed(),"FarmCpuMillicores":None,"RequestCpus":band_cpu//1000+1})
    fg("missing-memory-disk-fallback-at-band","true",
       job={**governed(1000,band_mem),"FarmMemoryBytes":None,"FarmDiskBytes":None})
    fg("missing-memory-fallback-past-band","false",
       job={**governed(),"FarmMemoryBytes":None,"RequestMemory":band_mem//MIB+1})
    # Discounting needs a declared resident, because on an empty
    # node a job past the discounted edge rounds to a RequestCpus the
    # envelope refuses anyway. Half the band resident with a factor
    # of 2000 puts the edge inside the envelope, where ceiling
    # division is what separates the pair. The refused benchmark
    # wears the admitted ci job's exact numbers.
    def discounted_cpu() -> ClassAd: return capacity(FarmDeclaredCpuMillicores=band_cpu//2,FarmForegroundCpuMilli=2000)
    fg("discounted-cpu-at-boundary","true",discounted_cpu(),governed(band_cpu))
    fg("discounted-cpu-past-boundary","false",discounted_cpu(),governed(band_cpu+1))
    fg("benchmark-never-discounts","false",discounted_cpu(),governed(band_cpu,cls="benchmark"))
    fg("benchmark-raw-at-boundary","true",discounted_cpu(),governed(band_cpu//2,cls="benchmark"))
    def discounted_mem() -> ClassAd: return capacity(FarmDeclaredMemoryBytes=band_mem//2,FarmForegroundMemoryMilli=2000)
    fg("discounted-memory-at-boundary","true",discounted_mem(),governed(1000,band_mem))
    fg("discounted-memory-past-boundary","false",discounted_mem(),governed(1000,band_mem+1))
    # At or below 1000 the price is raw, zero included: 999 through
    # the discount formula would inflate the job past the band, and
    # zero would divide by it.
    fg("factor-999-raw-at-band","true",capacity(FarmForegroundCpuMilli=999),governed(band_cpu))
    fg("factor-zero-raw-at-band","true",capacity(FarmForegroundCpuMilli=0),governed(band_cpu))
    # The partitionable slot the live run matches against carries
    # NumDynamicSlots, which no cron term supplies, so absent in
    # every case above it short-circuited the one term that governs
    # it. Zero is what the live ad showed, and the pair around
    # FarmSlots separates < from <=. Declared slots and the veto get
    # the same treatment, since each is a term the live run would
    # otherwise exercise for the first time.
    fg("dynamic-slots-none","true",capacity(NumDynamicSlots=0))
    fg("dynamic-slots-last-place","true",capacity(NumDynamicSlots=slots-1))
    fg("dynamic-slots-full","false",capacity(NumDynamicSlots=slots))
    fg("declared-slots-last-place","true",capacity(FarmDeclaredSlots=slots-1))
    fg("declared-slots-full","false",capacity(FarmDeclaredSlots=slots))
    fg("foreground-vetoed","false",capacity(FarmVetoed=True))
    # Shared disk needs a declared resident, as discounting does:
    # on an empty node the envelope's KiB term already refuses a
    # request past the whole disk. A resident leaving exactly one
    # DISK puts the edge well inside the envelope, where the exact
    # declaration separates the pair.
    def disk_full() -> ClassAd: return capacity(FarmDeclaredDiskBytes=disk_env-DISK)
    fg("disk-at-shared-boundary","true",disk_full())
    fg("disk-past-shared-boundary","false",disk_full(),governed(disk=DISK+1))
    # The shared base counts background residents the band doesn't,
    # but it can't bind at this config's own numbers, since band
    # plus cap stays under the base. Lowering the base to the band
    # beside a background resident is what isolates it: the job
    # fits the band on both sides of the edge, so only the base term
    # moves.
    def base_edge() -> ClassAd: return capacity(FarmBaseMemoryBytes=band_mem,FarmDeclaredBackgroundBytes=512*MIB)
    fg("shared-base-at-boundary","true",base_edge(),governed(1000,band_mem-512*MIB))
    fg("shared-base-past-boundary","false",base_edge(),governed(1000,band_mem-512*MIB+1))
    # ClassAd integers wrap silently at i64, so a declaration at the
    # spec's own 2^55 bound used to account negative at a factor of
    # 2000 and pass the band. Past 2^53 the value stays raw now, and
    # the ordinary request beside it keeps the envelope from
    # settling the case first. Background is the reachable spelling,
    # since its requests are decoupled; this one is hand-shaped.
    fg("wrap-foreground-2pow55","false",capacity(FarmForegroundMemoryMilli=2000),
       {**governed(),"FarmMemoryBytes":1<<55})
    # Stale in both directions, then absence. These are offsets, as
    # evaluate stamps them: stale stays stale however long startup
    # takes, and +300 stays future past the timeout containing it.
    # A missing timestamp leaves the expression undefined, while no
    # capacity at all is plain false, because =?= against False
    # settles it. Both match nothing, and the check keeps them
    # distinct anyway.
    fg("stale-capacity","false",capacity(FarmCapacityObserved=-staleness-30))
    fg("future-capacity","false",capacity(FarmCapacityObserved=300))
    fg("absent-capacity-observed","undefined",capacity(FarmCapacityObserved=None))
    fg("absent-capacity","false",{})
    # Background has no band term, so the cap is the bound. The cron
    # publishes an explicit zero where the cap is off now, so refusal
    # there is arithmetic rather than whether HTCondor drops a cron
    # attribute that vanished; an absent cap stays undefined beside
    # it, for a fact that never rendered at all. The fixture supplies
    # both spellings, though, so this judges START and not the cron's
    # publication, which the live ad checks own.
    bg("background-cap-present","true")
    bg("background-at-cap","true",job=background(cap))
    bg("background-past-cap","false",job=background(cap+1))
    bg("background-cap-explicit-zero","false",capacity(FarmSoakMemoryCapBytes=0))
    bg("background-cap-absent","undefined",capacity(FarmSoakMemoryCapBytes=None))
    # One resident is what separates < concurrency from < 1, since
    # zero and full alone can't. A concurrency of zero is nobody
    # rather than everybody now, since <= 0 || used to read the
    # corrupt value as unlimited, and a negative one refuses too.
    bg("background-concurrency-one-resident","true",capacity(FarmDeclaredBackgroundSlots=1))
    bg("background-concurrency-full","false",capacity(FarmDeclaredBackgroundSlots=conc))
    bg("background-concurrency-zero","false",capacity(FarmBackgroundConcurrency=0))
    bg("background-concurrency-negative","false",capacity(FarmBackgroundConcurrency=-1))
    bg("background-vetoed","false",capacity(FarmVetoed=True))
    bg("background-discounted-at-cap","true",capacity(FarmBackgroundMemoryMilli=2000),background(2*cap))
    bg("background-discounted-past-cap","false",capacity(FarmBackgroundMemoryMilli=2000),background(2*cap+1))
    # The reachable wrap: requests are decoupled here, so nothing
    # stands between a 2^55 declaration and the cap.
    bg("background-wrap-2pow55","false",capacity(FarmBackgroundMemoryMilli=2000),background(1<<55))
    # Shared base and shared disk, isolated as the foreground pairs
    # are. The base sits at the cap beside a foreground resident, so
    # the job fits the cap on both sides of the edge, and the disk
    # resident leaves exactly one DISK.
    def bg_base_edge() -> ClassAd: return capacity(FarmBaseMemoryBytes=cap,FarmDeclaredMemoryBytes=512*MIB)
    bg("background-shared-base-at-boundary","true",bg_base_edge(),background(cap-512*MIB))
    bg("background-shared-base-past-boundary","false",bg_base_edge(),background(cap-512*MIB+1))
    bg("background-disk-at-shared-boundary","true",disk_full())
    bg("background-disk-past-shared-boundary","false",disk_full(),background(disk=DISK+1))
    # Identity plus name, in the spelling the collector actually
    # sees. Live ads append the real host -- the run's own ad read
    # slot1@<node>.pool.invalid@host.example -- and
    # the regexp's (@.*)?$ tail exists for that suffix, so a case
    # stopping at the domain wouldn't notice the tail going away.
    # A dot past the domain is a different name and refuses, an
    # unknown identity publishes nothing, and the three fixed
    # clauses each get a case. An absent identity passes by design,
    # since the collector needs that clause for its own ads, and the
    # foreign name beside it shows how wide the clause is: it's safe
    # only while the collector stamps identity on network updates,
    # which this evaluator can't judge.
    host=[l.partition(" = ")[2] for l in srv_text.splitlines() if l.startswith("FULL_HOSTNAME = ")][0]
    def collector(name: str, want: str, identity: str | None, ad_name: str) -> None:
        evaluate(name,collector_req,{"Name":host},
                 {"AuthenticatedIdentity":identity,"Name":ad_name},want)
    collector("collector-node-allowed","true",f"{a}@{domain}",f"slot1@{a}.{domain}")
    collector("collector-live-name-allowed","true",f"{a}@{domain}",
              f"slot1@{a}.{domain}@host.example")
    collector("collector-background-allowed","true",f"{a}-bg@{domain}",f"slot1_2@{a}-bg.{domain}")
    collector("collector-background-live-name-allowed","true",f"{a}-bg@{domain}",
              f"slot1_2@{a}-bg.{domain}@host.example")
    collector("collector-family-allowed","true","condor@family",f"{srv}.{domain}")
    collector("collector-condor-domain-allowed","true",f"condor@{domain}",f"{srv}.{domain}")
    collector("collector-undefined-identity","true",None,f"slot1@{a}.{domain}")
    collector("collector-undefined-identity-foreign-name","true",None,"slot1@mallory.evil.example")
    collector("collector-other-node-name-refused","false",f"{a}@{domain}",f"slot1@{other}.{domain}")
    collector("collector-unknown-identity-refused","false",f"mallory@{domain}",f"slot1@{a}.{domain}")
    collector("collector-suffix-spoof-refused","false",f"{a}@{domain}",f"slot1@{a}.{domain}.evil")
    log("classad check ok",len(seen),"cases in",fixtures)
def _stop(signum: int, frame: FrameType | None) -> NoReturn: raise KeyboardInterrupt(f"signal {signum}")
signal.signal(signal.SIGTERM,_stop); signal.signal(signal.SIGINT,_stop)
def main() -> str:
    # preflight: refuse rather than adapt
    if D.exists() and any(D.iterdir()): sys.exit("workdir not fresh")
    if not BIN.is_file() or not os.access(BIN,os.X_OK): sys.exit(f"farmd binary isn't executable: {BIN}")
    # A clean tree at the pin says nothing about where BIN came from,
    # so the operator names the hash taken right after building it
    # from that tree, and the driver compares before creating the
    # workdir or starting anything. Logging a hash nobody checks
    # isn't a gate.
    expected=os.environ.get("PLACEMENT_PROOF_BINARY_SHA256","").strip().lower()
    if len(expected)!=64 or any(c not in "0123456789abcdef" for c in expected):
        sys.exit("PLACEMENT_PROOF_BINARY_SHA256 must name the expected sha256 of the farmd binary built from the pinned clean tree")
    digest=hashlib.sha256()
    with open(BIN,"rb") as binary:
        for chunk in iter(lambda: binary.read(1<<20),b""): digest.update(chunk)
    binary_sha256=digest.hexdigest()
    if binary_sha256!=expected:
        sys.exit(f"farmd binary sha256 {binary_sha256} isn't the expected {expected}")
    STATE["binary_sha256"]=binary_sha256
    version=run([BIN,"--version"],check=False).stdout.strip()
    floor=os.environ.get("PLACEMENT_PROOF_DISK_FLOOR_BYTES","")
    if not floor.isdigit() or int(floor)<=0:
        sys.exit("PLACEMENT_PROOF_DISK_FLOOR_BYTES must name the coordinator's free-disk floor in bytes")
    parent=D.parent
    while not parent.exists(): parent=parent.parent
    free=shutil.disk_usage(parent).free
    if free<int(floor): sys.exit(f"free disk {free} is under the floor {floor}")
    # The host reserve counts declared-but-unresident bytes in full, so
    # a hot host can refuse an honest declaration. Sleeping guests
    # don't make that deterministic; a floor does, roughly. Disk and
    # memory are checked only here at the start, which the checklist
    # accepts for sleeping guests, so a reserve refusal hours into
    # the run is host weather rather than a finding. In particular
    # the reserve-grown reclaim prefix can't bind under this floor.
    if meminfo("MemAvailable:")<meminfo("MemTotal:")//100+8*GIB:
        sys.exit("MemAvailable leaves no room for the 1% reserve beside an 8 GiB envelope")
    # fuse2fs only because the config must say ext4-image. The Condor
    # wrapper mounts no image, and the report has to say so.
    if not shutil.which("fuse2fs"): sys.exit("fuse2fs isn't on PATH")
    for n,port in PORTS.items():
        with socket.socket() as s:
            try: s.bind(("127.0.0.1",port))
            except OSError: sys.exit(f"port {port} busy")
    # No container-name preflight: the generated pin doesn't exist
    # yet, and an ambient listing can't see the pinned store anyway.
    # Random suffixes and the port checks carry this stage.
    # One governed worker per UID. The lock file's presence means
    # nothing, since the governor never unlinks it; only the flock
    # counts, and its own refusal stays the authority on the race.
    runtime=os.environ.get("XDG_RUNTIME_DIR","")
    run_dir=pathlib.Path(runtime) if runtime.startswith("/") else pathlib.Path(f"/run/user/{os.getuid()}")
    lock=run_dir/"farmd-governor.lock"; STATE["governor_lock"]=lock
    if lock.exists():
        with open(lock,"r+") as lock_file:
            try: fcntl.flock(lock_file,fcntl.LOCK_EX|fcntl.LOCK_NB)
            except OSError: sys.exit(f"governor lock {lock} is held; another governed worker owns this UID")
            fcntl.flock(lock_file,fcntl.LOCK_UN)
    global OWNED; D.mkdir(parents=True); OWNED=True; D.chmod(0o700); (D/"tmp").mkdir()
    root=D/"pool"; STATE["root"]=root
    log("farmd commit",PIN,"binary",BIN,"sha256",binary_sha256,"(matches PLACEMENT_PROOF_BINARY_SHA256)","version",version.replace("\n","; "))
    log("host at start load",os.getloadavg(),"free disk",free,"MemAvailable",meminfo("MemAvailable:"))
    log("limits: sleeping guests, synthetic totals, file probe, external_cpu_block_percent 100, accounted leg present but off",ACCOUNTED)
    log("LIMIT cron disagreement is unit-owned; this run shows only steady agreement on exact declared totals and factors")
    log("LIMIT disk and memory floors are start-only; a reserve refusal hours in is host weather, not a finding")
    image=guest(); log("guest",image,"nodes",SRV,A,f"{A}-bg",B)
    probe=D/"probe.json"; probe.write_text(json.dumps({"state":"present"}))
    def profiles(governed: bool) -> dict[str, Profile]:
        both=["foreground","background"] if governed else ["foreground"]
        ex: Executor = {"kind":"podman","image":image,"pids":32,"storage_root":str(D/"storage")}
        return {
            "quick":{"argv":["/guest","15"],"classes":["ci","benchmark","batch","backfill"],"placements":both,"executor":ex.copy()},
            "long":{"argv":["/guest","1800"],"classes":["ci","benchmark","batch","backfill"],"placements":both,"executor":ex.copy()},
            "fgonly":{"argv":["/guest","15"],"classes":["ci","batch"],"placements":["foreground"],"executor":ex.copy()}}
    def worker(name: str, tier: str, label: str, governed: bool) -> Worker:
        w: Worker = {"state_dir":str(root/name/"state"),"slots":4,"cpus":4,"memory_bytes":8*GIB,
           "disk_bytes":ENVELOPE_DISK,"labels":["linux",label],"data_tier":tier,
           "veto_file":str(root/name/"state/capacity/veto"),"profiles":profiles(governed)}
        if governed:
            # The server preset, adjusted in the open: 50..100 rather
            # than its 90 ceiling, raw factors rather than 1250, and a
            # probe age that doesn't turn a steady file unknown after
            # ten seconds. External load can't hold the ramp at 100,
            # which limits the claim to the band moving at all.
            w["governor"]={"preset":"server","probe":{"kind":"file","path":str(probe)},
                "cpu_floor_percent":50,"cpu_ceiling_percent":100,
                "memory_floor_percent":50,"memory_ceiling_percent":100,
                "idle_after_secs":0,"ramp_step_percent":50,"ramp_interval_secs":5,
                "external_cpu_block_percent":100,"host_memory_reserve_percent":1,
                "probe_max_age_secs":86400,"disk_quota":"ext4-image",
                "background":{"memory_cap_bytes":2*GIB,"concurrency":2},
                "oversubscription":{"foreground_cpu_milli":1000,"foreground_memory_milli":1000,"background_memory_milli":1000}}
        return w
    base_a=worker(A,"internal","host-a",True); base_b=worker(B,"approved-only","host-b",False)
    def pool() -> Pool:
        return {"domain":"pool.invalid","operator_user":os.environ["USER"],"submitter":"me",
            "condor_image":IMG,"farmd_binary":str(BIN),"state_root":str(root),
            "server":{"name":SRV,"address":"127.0.0.1","port":PORTS[SRV]},
            "nodes":[{"name":A,"address":"127.0.0.1","port":PORTS[A],"worker_config":f"{A}.json"},
                     {"name":B,"address":"127.0.0.1","port":PORTS[B],"worker_config":f"{B}.json"}],
            "ephemeral_ports":{"low":32768,"high":60999},
            "token_lifetime_secs":86400,"upload_quota_bytes":1048576,"upload_quota_files":8,
            "capacity_staleness_secs":120}
    def variant(name: str, p: Pool | None = None, wa: Worker | None = None, wb: Worker | None = None, proof: str | None = "disposable") -> subprocess.CompletedProcess[str]:
        d=D/"variants"/name; d.mkdir(parents=True)
        write_json(d/"pool.json",p if p is not None else pool())
        write_json(d/f"{A}.json",wa if wa is not None else base_a)
        write_json(d/f"{B}.json",wb if wb is not None else base_b)
        return run([BIN,"htcondor","pool-templates","--config",d/"pool.json"],check=False,
                   env={"FARMD_GOVERNED_CONDOR_PROOF":proof})
    def refuses(name: str, needle: str, p: Pool | None = None, wa: Worker | None = None, wb: Worker | None = None, proof: str | None = "disposable") -> None:
        r=variant(name,p=p,wa=wa,wb=wb,proof=proof)
        assert r.returncode!=0 and needle in r.stderr+r.stdout,(name,r.returncode,r.stdout[-800:],r.stderr[-800:])
        log("template refuses",name,needle)
    def generates(name: str, p: Pool | None = None, wa: Worker | None = None, wb: Worker | None = None, proof: str | None = "disposable") -> str:
        r=variant(name,p=p,wa=wa,wb=wb,proof=proof)
        assert r.returncode==0,(name,r.stdout[-800:],r.stderr[-800:]); log("template generates",name); return r.stdout
    # Template cases before any daemon, so a collision failure stops
    # the run while nothing is up. Each variant changes one thing,
    # because the generator finishes each node before the next and a
    # second change could steal the refusal.
    p=pool(); p["nodes"][1]["name"]=f"{A}-bg"
    refuses("sister-bg",f'"{A}-bg": names are safe ids, once each',p=p)
    p=pool(); p["nodes"][1]["name"]=f"{A.upper()}-BG"
    refuses("sister-mixed",f'"{A.upper()}-BG": names are safe ids, once each',p=p)
    p=pool(); p["server"]["name"]=f"{A}-bg"
    refuses("server-bg",f'"{A}-bg": names are safe ids, once each',p=p)
    p=pool(); p["server"]["name"]=f"{B.upper()}-BG"
    refuses("server-mixed",f'"{B.upper()}-BG": names are safe ids, once each',p=p)
    p=pool(); p["operator_user"]=f"{A}-bg"
    refuses("operator-bg",f'"{A}-bg": background names are safe ids, once each',p=p)
    p=pool(); p["nodes"][1]["name"]="x"*126
    refuses("name-overflow","background names are safe ids, once each",p=p)
    p=pool(); p["server"]["port"]=PORTS[f"{A}-bg"]
    refuses("bg-port-held",f"{A}-bg: port {PORTS[f'{A}-bg']} must be at least 1024",p=p)
    p=pool(); p["ephemeral_ports"]={"low":PORTS[f"{A}-bg"],"high":60999}
    refuses("bg-port-ephemeral",f"{A}-bg: port {PORTS[f'{A}-bg']}",p=p)
    refuses("no-proof-gate",f"{A}: governor-scheduler-unproven",proof=None)
    refuses("wrong-proof-gate",f"{A}: governor-scheduler-unproven",proof="Disposable")
    wb=copy.deepcopy(base_b); wb["state_dir"]=str(root/B/".."/"escape")
    refuses("state-escape",f"{B}: state_dir must live under the mounted node root",wb=wb)
    wb=copy.deepcopy(base_b); wb["state_dir"]=str(D/"elsewhere")
    refuses("state-outside",f"{B}: state_dir must live under the mounted node root",wb=wb)
    wb=copy.deepcopy(base_b); wb["veto_file"]=str(D/"veto-outside")
    refuses("veto-unseen","veto_file must live in capacity/",wb=wb)
    wb=copy.deepcopy(base_b); wb["profiles"]["quick"]["executor"]={"kind":"host"}
    refuses("host-profile",f"{B}: profile quick runs host work",wb=wb)
    # Ordinary shapes still work, including the control a careless
    # reservation would break: no cap, no background port held.
    p=pool(); p["nodes"]=p["nodes"][1:]
    text=generates("ungoverned-only",p=p)
    assert "FarmBand" not in text and f"farmd-condor-{B}-bg.service" not in split_templates(text)[1],text[-500:]
    wa=worker(A,"internal","host-a",False); p=pool(); p["nodes"][1]["port"]=PORTS[f"{A}-bg"]
    generates("no-cap-port-control",p=p,wa=wa)
    wa=copy.deepcopy(base_a); del wa["governor"]["background"]
    for prof in wa["profiles"].values(): prof["placements"]=["foreground"]
    text=generates("governed-no-cap",wa=wa)
    assert f"farmd-condor-{A}-bg.service" not in split_templates(text)[1]
    bg_texts=[]
    bg_variants: tuple[tuple[str, Background], ...] = (("percent-25",{"memory_cap_percent":25,"concurrency":2}),
                    ("percent-preset",{"concurrency":2}))
    for name,bg_variant in bg_variants:
        wa=copy.deepcopy(base_a); wa["governor"]["background"]=bg_variant
        files,_,_=split_templates(generates(name,wa=wa))
        bg_texts.append(files[f"{root}/{A}-bg/condor_config"])
    # The template can't know a remote clamp, so the percent decides
    # only whether the startd exists.
    assert bg_texts[0]==bg_texts[1]
    log("template cases ok")
    write_json(D/f"{A}.json",base_a); write_json(D/f"{B}.json",base_b); write_json(D/"pool.json",pool())
    # The proof gate goes on the generation call, so the generated
    # launcher units carry it. The driver never hand-adds it later.
    text=run([BIN,"htcondor","pool-templates","--config",D/"pool.json"],
             env={"FARMD_GOVERNED_CONDOR_PROOF":"disposable"}).stdout
    (D/"templates.txt").write_text(text)
    files,units,modes=split_templates(text)
    for path,body in files.items():
        dest=pathlib.Path(path); dest.parent.mkdir(parents=True,exist_ok=True); dest.write_text(body)
        if "mode 755" in modes[path]: dest.chmod(0o755)
    bg_cfg=files[f"{root}/{A}-bg/condor_config"]
    assert 'FarmPlacement = "background"' in bg_cfg and "PREEMPT = False" in bg_cfg,bg_cfg
    assert "SLOT_TYPE_1 = cpus=2, memory=256, disk=1073741824" in bg_cfg,bg_cfg
    assert "SLOT_TYPE_2" not in bg_cfg and "FarmBandCpuMillicores" not in bg_cfg.split("SLOT_TYPE_1_START =")[1]
    # The concurrency term itself, from the generated text. Case 4
    # can't isolate it live, since the slot's cpus=2 refuses the same
    # third job, so this exact clause beside the cap term, with the
    # evaluator's concurrency cases below, is the term's own evidence
    # and the live claim stays joint. A concurrency of zero refuses
    # on it now; <= 0 || used to read that value as unlimited.
    bg_start=[l for l in bg_cfg.splitlines() if l.startswith("SLOT_TYPE_1_START =")]
    assert len(bg_start)==1,bg_cfg
    assert "FarmBackgroundConcurrency >= 1 && FarmDeclaredBackgroundSlots < FarmBackgroundConcurrency" in bg_start[0],bg_start
    assert "FarmDeclaredBackgroundBytes <= FarmSoakMemoryCapBytes" in bg_start[0],bg_start
    log("background START",bg_start[0])
    assert "FarmBand" not in files[f"{root}/{B}/condor_config"]
    for name in (A,B):
        assert "Environment=FARMD_GOVERNED_CONDOR_PROOF=disposable" in units[f"farmd-launcher-{name}.service"]
    for name in (SRV,A,f"{A}-bg",B):
        assert "FARMD_GOVERNED_CONDOR_PROOF" not in units[f"farmd-condor-{name}.service"]
    # Host fact, not template: farmd clears tool environments, and this
    # host's Condor image lives in agent Podman storage.
    cenv="".join(f"export {k}={v}\n" for k,v in os.environ.items() if k.startswith("CONTAINERS_"))
    for script in (root/"bin").iterdir():
        script.write_text(script.read_text().replace("#!/bin/sh\n","#!/bin/sh\n"+cenv,1))
    # Hold and release in the same shim shape condor_rm already has, as
    # the adoption proof did. They're staging for the broken-file
    # legs, not farmd surface, and probes get held only while real
    # residents already block them.
    for extra in ("condor_hold","condor_release"):
        shim=(root/"bin/condor_rm").read_text().replace("/usr/bin/condor_rm",f"/usr/bin/{extra}")
        (root/"bin"/extra).write_text(shim); (root/"bin"/extra).chmod(0o755)
    for name in (A,B): (root/name/"shared").mkdir(exist_ok=True); shutil.copy(D/f"{name}.json",root/name/"shared/worker.json")
    # The evaluator runs before tokens and daemons, so a precedence
    # or wiring mistake stops the run while nothing is up.
    classad_check(files,root,SRV,A,cast(Pool, read_json(D/"pool.json")),base_a)
    # parse every config, no network, no daemon
    for name in (SRV,A,f"{A}-bg",B,"usr"):
        cfg=root/name/"condor_config"
        def config_val(key: str, cfg: pathlib.Path = cfg) -> subprocess.CompletedProcess[str]:
            return run(["podman","run","--rm","--pull=never","--network=none","--userns=keep-id",
                   "-v",f"{root}:{root}:Z","-e",f"CONDOR_CONFIG={cfg}",
                   "--entrypoint","/usr/bin/condor_config_val",IMG,key],check=False)
        r=config_val("DAEMON_LIST")
        log("config_val",name,r.returncode,r.stdout.strip(),r.stderr.strip()[-200:])
        assert r.returncode==0 and r.stdout.strip(),(name,r.stdout,r.stderr)
        for k in ("STARTD_CRON_AUTOPUBLISH","COLLECTOR_REQUIREMENTS","SLOT_TYPE_1_START","WANT_VACATE","PREEMPT"):
            r2=config_val(k); log(" ",k,r2.returncode,r2.stdout.strip()[:160])
            if name in (A,f"{A}-bg",B) and k=="SLOT_TYPE_1_START":
                assert r2.returncode==0 and "FarmVetoed" in r2.stdout,(name,r2.stdout,r2.stderr)
            if name==f"{A}-bg" and k=="SLOT_TYPE_1_START":
                assert "FarmSoakMemoryCapBytes" in r2.stdout,r2.stdout
                # Names rather than the exact clause here, since Condor
                # may respell the expression it parsed.
                assert "FarmDeclaredBackgroundSlots" in r2.stdout and "FarmBackgroundConcurrency" in r2.stdout,r2.stdout
    run([root/"mint-tokens"],timeout=300)
    log("tokens minted")
    def unit_parts(unit: str) -> tuple[UnitCommands, dict[str, str]]:
        # Generated launcher lines carry leading spaces, and the proof
        # Environment line adds more, so keys get read after stripping.
        logical=[]; pending=""
        for line in units[unit].splitlines():
            pending+=line.rstrip()
            if pending.endswith("\\"): pending=pending[:-1]+" "; continue
            logical.append(pending); pending=""
        env: dict[str, str] = {}; cmds: UnitCommands = {}; pres: list[list[str]] = []
        for line in logical:
            line=line.strip()
            if line.startswith("Environment="):
                for token in shlex.split(line[len("Environment="):]):
                    k,_,v=token.partition("="); env[k]=v
            if line.startswith("ExecStartPre="): pres.append(shlex.split(line[13:]))
            elif line.startswith("ExecStart="): cmds["ExecStart"]=shlex.split(line[10:])
        cmds["ExecStartPre"]=pres
        return cmds,env
    def start(name: str, unit: str) -> None:
        cmds,env=unit_parts(unit)
        for pre in cmds.get("ExecStartPre",[]): run(pre)
        procs[name]=subprocess.Popen(cmds["ExecStart"],stdout=open(D/f"{name}.out","ab"),
            stderr=subprocess.STDOUT,start_new_session=True,
            env={**os.environ,"TMPDIR":str(D/"tmp"),**env})
        log("started",name,procs[name].pid,"unit env",sorted(env))
    for name in (A,B): start(f"launcher-{name}",f"farmd-launcher-{name}.service")
    start(SRV,f"farmd-condor-{SRV}.service")
    # A startd that races the collector may never gain a CCB address in
    # this HTCondor, even minutes later. Standing deployment owes
    # that ordering or a restart; the proof waits for the collector
    # to answer a real status query first.
    def collector_up() -> str | None:
        r=run([root/"bin/condor_status","-collector","-af","Name"],check=False,
              env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
        return r.stdout.strip() if r.returncode==0 and r.stdout.strip() else None
    log("collector answering",wait_until("collector answering",collector_up,deadline=300,poll=2))
    for name in (A,f"{A}-bg",B): start(name,f"farmd-condor-{name}.service")
    backend=root/"backend.json"; sched: dict[str, str | None] = {"name":None}
    def farmd(*args: str | pathlib.Path, check: bool = True, timeout: float = 300) -> subprocess.CompletedProcess[str]:
        return run([BIN,*args,"--backend-config",backend],check=check,timeout=timeout)
    def pool_check() -> tuple[subprocess.CompletedProcess[str], dict[str, Json] | None]:
        r=run([BIN,"htcondor","pool-check","--backend-config",backend],check=False,timeout=120)
        try: return r,cast(dict[str, Json], json.loads(r.stdout))
        except Exception: return r,None
    def wait_ready(deadline: float = 420) -> dict[str, Json]:
        def once() -> dict[str, Json] | None:
            r,check=pool_check(); log("pool-check",r.returncode,check,r.stderr.strip()[-200:])
            return check if r.returncode==0 and check and check.get("ready") else None
        return wait_until("pool ready",once,deadline=deadline,poll=10)
    print("READY",json.dumps(wait_ready()),flush=True)
    def schedd_name() -> str | None:
        r=run([root/"bin/condor_status","-schedd","-af","Name"],check=False,
              env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
        return r.stdout.split()[0] if r.returncode==0 and r.stdout.split() else None
    sched["name"]=wait_until("schedd name",schedd_name,deadline=300,poll=5); log("schedd",sched["name"])
    bcfg=read_json(backend); bcfg["schedd"]=sched["name"]; write_json(backend,bcfg)
    r=run([root/"bin/condor_status","-version"],check=False,env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
    log("condor version",r.returncode,r.stdout.strip()[:300],r.stderr.strip()[:200])
    ATTRS=("Name,FarmNode,FarmPlacement,FarmSoakMemoryCapBytes,FarmGovernorSchema,FarmPreset,"
        "FarmBand,FarmBandSource,FarmBandCpuMillicores,FarmBandMemoryBytes,FarmBandMaxCpuMillicores,"
        "FarmBandMaxMemoryBytes,FarmBandObservedAt,FarmCpuPercent,FarmMemoryPercent,"
        "FarmForegroundCpuMilli,FarmForegroundMemoryMilli,FarmBackgroundMemoryMilli,"
        "FarmBaseCpuMillicores,FarmBaseMemoryBytes,FarmBackgroundConcurrency,"
        "FarmDeclaredCpuMillicores,FarmDeclaredMemoryBytes,FarmDeclaredBackgroundBytes,"
        "FarmDeclaredDiskBytes,FarmDeclaredSlots,FarmDeclaredBackgroundSlots,FarmEnvelopeDiskBytes,"
        "FarmEnvelopeDiskKiB,FarmSlots,FarmMemoryShedding,FarmExternalCpuPercent,FarmDiskQuota,"
        "FarmProfiles,FarmLabels,FarmDataTier,FarmGoverned,MyAddress,PartitionableSlot,DynamicSlot,"
        "SlotTypeId,NumDynamicSlots,FarmCapacityObserved,FarmVetoed,Cpus,TotalCpus,Memory,"
        "TotalMemory,Disk,TotalDisk,State,LastHeardFrom")
    def condor(tool: str, *args: str, check: bool = True, cwd: pathlib.Path | None = None) -> subprocess.CompletedProcess[str]:
        return run([root/"bin"/tool,*args],check=check,cwd=cwd,
                   env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
    def ads(full: bool = False) -> list[Ad]:
        args=["-json"] if full else ["-json","-attributes",ATTRS]
        out=condor("condor_status",*args).stdout.strip()
        return cast(list[Ad], json.loads(out)) if out else []
    def pslot(rows: list[Ad], node: str, bg: bool = False) -> Ad | None:
        # The type-1 partitionable ad by placement, since a claimed
        # dynamic slot can't lend it a stamp or a cap.
        found=[a for a in rows if a.get("FarmNode")==node and a.get("PartitionableSlot") is True
               and a.get("SlotTypeId") in (1,None)
               and (a.get("FarmPlacement")=="background")==bg]
        assert len(found)<=1,(node,bg,[a.get("Name") for a in found])
        return found[0] if found else None
    def ad(node: str, bg: bool = False) -> Ad | None: return pslot(ads(),node,bg)
    def shown(a: Ad | None) -> Ad: return {k:v for k,v in (a or {}).items() if k not in ("MyAddress","FarmProfiles")}
    def wait_ad(what: str, node: str, bg: bool, pred: Callable[[Ad], bool], deadline: float = 420) -> Ad:
        def once() -> Ad | None:
            try: a=ad(node,bg)
            except Exception as e: log("transient ad poll",what,e); return None
            return a if a and pred(a) else None
        a=wait_until(what,once,deadline=deadline); log(what,shown(a)); return a
    def declared(a: Ad) -> tuple[Json, ...]:
        return tuple(a.get(k) for k in ("FarmDeclaredCpuMillicores","FarmDeclaredMemoryBytes",
            "FarmDeclaredBackgroundBytes","FarmDeclaredDiskBytes","FarmDeclaredSlots",
            "FarmDeclaredBackgroundSlots"))
    def wait_declared(want: tuple[int, int, int, int, int, int], what: str = "declared") -> None:
        # Both crons, on their own clocks. A dependent submit before
        # this would race the snapshot the negotiator judges, and the
        # launcher would settle a case the driver meant for START.
        # Exact agreement here shows steady agreement only; cron
        # disagreement and its suppression stay unit-owned.
        for bg in (False,True):
            wait_ad(f"{what} {'bg' if bg else 'fg'}",A,bg,
                    lambda a: declared(a)==want and a.get("FarmVetoed") is False
                    and abs(time.time()-cast(int, a.get("FarmCapacityObserved",0)))<=120)
    ZERO=(0,0,0,0,0,0)
    def settle(what: str, node: str = A, bg: bool = False) -> None:
        # An idle claim needs the pool to have had its chance, read
        # from the relevant startd's own stamp rather than assumed
        # from a sleep. What this waits for is only a 55-second
        # advance in LastHeardFrom: one late collector update on a hot
        # host can jump the stamp that far, so it doesn't guarantee
        # two updates or a counted negotiation cycle. In practice the
        # negative cases still get their chance, at a 20s negotiation
        # interval, but the evidence shouldn't claim more.
        first=ad(node,bg); assert first and first.get("LastHeardFrom"),(what,shown(first))
        t0=cast(int, first["LastHeardFrom"])
        wait_ad(f"{what}: collector stamp advanced 55s",node,bg,lambda a: cast(int, a.get("LastHeardFrom",0))>=t0+55,deadline=300)
    def qads() -> list[Ad]:
        out=condor("condor_q","-name",cast(str, sched["name"]),"-json","-attributes",
            "ClusterId,ProcId,JobStatus,NumJobStarts,HoldReason,ExitCode,RemoteHost,"
            "LastRemoteHost,MachineAttrFarmNode0,FarmdJobId,FarmdEpoch,FarmClass,FarmPlacement").stdout.strip()
        return cast(list[Ad], json.loads(out)) if out else []
    def jads(job: str) -> list[Ad]: return [a for a in qads() if a.get("FarmdJobId")==job]
    def submit(key: str, profile: str = "quick", cls: str = "ci", placement: str = "foreground",
               cpus: int = 1, millicores: int | None = None, memory: int = 512*MIB,
               disk: int = DISK, internal: bool = True, require: str | None = None,
               max_attempts: int | None = None) -> subprocess.CompletedProcess[str]:
        args=["submit","--idempotency-key",key,"--profile",profile,"--class",cls,
              "--placement",placement,"--memory-bytes",str(memory),"--disk-bytes",str(disk),
              "--output","out.txt","--timeout-secs","2400"]
        args+=["--cpu-millicores",str(millicores)] if millicores else ["--cpus",str(cpus)]
        args+=(["--classification","internal-only"] if internal else
               ["--classification","external-approved","--approval-ref","a"*64])
        if require: args+=["--require",require]
        if max_attempts: args+=["--max-attempts",str(max_attempts)]
        r=farmd(*args,check=False)
        log("submit",key,r.returncode,r.stdout.strip()[-400:],r.stderr.strip()[-300:]); return r
    def jobid(r: subprocess.CompletedProcess[str]) -> str:
        assert r.returncode==0,(r.stdout,r.stderr); return cast(Answer,json.loads(r.stdout))["job"]["id"]
    def status(j: str) -> Answer: return cast(Answer,json.loads(farmd("status","--job",j).stdout))
    def wait_job(j: str, states: Collection[str], deadline: float = 600, poll: float = 3) -> Answer:
        def once() -> Answer | None:
            try: st=status(j)
            except Exception as e: log("transient status poll",j,e); return None
            log("job",j,st["job"]["state"],st.get("explain","")[:160],
                [(a.get("worker"),a.get("generation"),a.get("outcome")) for a in st["job"].get("attempts",[])])
            if st["job"]["state"] in states: return st
            if st["job"]["state"] in ("succeeded","failed","could_not_run","cancelled","aborted"):
                raise RuntimeError(f"{j} ended as {st['job']['state']}, not {states}: {st}")
            return None
        return wait_until(f"{j} in {states}",once,deadline=deadline,poll=poll)
    def execute_hits(job: str) -> list[str]:
        hits: list[str] = []
        for name in (A,f"{A}-bg",B):
            base=root/name/"lib/condor/execute"
            if not base.exists(): continue
            for f in base.rglob("farmd-job.json"):
                try: found=cast(dict[str, Json], read_json(f).get("job",{})).get("id")==job
                except Exception: found=job in f.read_text(errors="replace")
                if found: hits.append(str(f))
        return hits
    def zero_starts(job: str, what: str) -> None:
        # Schedd, farmd record, and execute directories together. Any
        # one of them alone can look clean over a start another saw.
        st=status(job); rows=jads(job)
        assert not st["job"].get("attempts"),(what,st)
        assert len(rows)==1 and rows[0].get("JobStatus")==1 and rows[0].get("NumJobStarts",0)==0,(what,rows)
        assert not execute_hits(job),(what,execute_hits(job))
        log("zero starts",what,job,rows)
    def guests() -> str:
        return run(["podman","--root",D/"storage/root","--runroot",D/"storage/run","ps","-a",
                    "--no-trunc","--format","{{.ID}} {{.Names}}"],scrub=True).stdout
    def container_id(job: str) -> str:
        def once() -> list[list[str]] | None:
            rows=[l.split() for l in guests().splitlines() if f"farmd-{job}-" in l]
            return rows if rows else None
        rows=wait_until(f"container for {job}",once,deadline=180,poll=2)
        assert len(rows)==1 and len(rows[0][0])==64,rows; log("container",job,rows[0]); return rows[0][0]
    def cancel(*jobs: str) -> None:
        for j in jobs:
            def once(j: str = j) -> Answer | None:
                try: st=status(j)
                except Exception as e: log("transient cancel poll",j,e); return None
                if st["job"]["state"] in ("cancelled","aborted","failed","could_not_run","succeeded"): return st
                r=farmd("cancel","--job",j,check=False)
                log("cancel",j,r.returncode,r.stdout.strip()[-300:],r.stderr.strip()[-200:]); return None
            wait_until(f"{j} cancelled",once,deadline=420,poll=5)
    def clear(*jobs: str) -> None:
        cancel(*jobs); wait_declared(ZERO,"cleared")
        left=guests(); assert not left.strip(),left
    def output(job: str) -> str:
        out=D/f"collected-{job}"; farmd("collect","--job",job,"--out",out)
        text=(out/"out.txt").read_text(); log("output",job,text.strip()); return text
    def hold(job: str, release: bool = False) -> None:
        rows=jads(job); assert len(rows)==1,rows
        tool="condor_release" if release else "condor_hold"
        r=condor(tool,"-name",cast(str, sched["name"]),f"{rows[0]['ClusterId']}.{rows[0].get('ProcId',0)}",check=False)
        log(tool,job,r.returncode,r.stdout.strip(),r.stderr.strip())
        assert r.returncode==0,(tool,job,r.stdout,r.stderr)
        if not release:
            wait_until(f"{job} held",lambda: [a for a in jads(job) if a.get("JobStatus")==5] or None,deadline=180)
    # 1. Readiness, judged not listed. The fact comes first, because a
    # clamped base changes every number after it and the driver won't
    # shrink the config to fit the host.
    fact_path=root/A/"state/capacity/governor-fact.json"; snap_path=root/A/"state/capacity/declared.json"
    fact=wait_until("governor fact",lambda: read_json(fact_path) if fact_path.exists() else None)
    log("fact",fact)
    assert fact["base_cpu_millicores"]==4000 and fact["base_memory_bytes"]==8*GIB,fact
    assert fact["reserve_bytes"]==meminfo("MemTotal:")//100,fact
    assert fact["soak_memory_cap_bytes"]==2*GIB and fact["background_concurrency"]==2,fact
    record_scope(cast(Scope, read_json(root/A/"state/governor-scope.json")))
    rows=ads()
    for bg in (False,True):
        a=pslot(rows,A,bg); assert a,(A,bg)
        assert "CCBID=" in cast(str, a.get("MyAddress","")) and "PrivNet=" in cast(str, a.get("MyAddress","")),shown(a)
        assert a["FarmGoverned"] is True and a["FarmVetoed"] is False,shown(a)
        assert (a["FarmBandCpuMillicores"],a["FarmBandMemoryBytes"])==(2000,4*GIB),shown(a)
        assert a["FarmSoakMemoryCapBytes"]==2*GIB and a["FarmBackgroundConcurrency"]==2,shown(a)
        assert (a["FarmForegroundCpuMilli"],a["FarmForegroundMemoryMilli"],a["FarmBackgroundMemoryMilli"])==(1000,1000,1000),shown(a)
        assert abs(time.time()-cast(int, a["FarmCapacityObserved"]))<=120,shown(a)
        log("direct ad",A,"bg" if bg else "fg",shown(a))
    b=pslot(rows,B); assert b and b["FarmGoverned"] is False and "FarmBandCpuMillicores" not in b,shown(b)
    assert pslot(rows,B,True) is None
    # Presence on no ad at all, which needs the full ads; asking only
    # for named attributes would prove nothing.
    for a in ads(full=True):
        leaked=[k for k in a if "presence" in k.lower()]
        assert not leaked,(a.get("Name"),leaked)
    r=run(["podman","ps","-a","--format","{{.Names}}"],check=False,env={"CONTAINER_HOST":None,"CONTAINER_CONNECTION":None,"CONTAINERS_CONF":None,"PODMAN_CONNECTIONS_CONF":None,"CONTAINERS_CONF_OVERRIDE":str(root/"containers.conf")})
    seen={n.strip() for n in r.stdout.splitlines()}; expected_containers={f"farmd-condor-{n}" for n in (SRV,A,f"{A}-bg",B)}
    log("pinned store control",sorted(seen&expected_containers),r.stderr.strip()[-200:]); assert expected_containers<=seen,(expected_containers,seen)
    log("CASE 1 readiness ok")
    # 1b. Negative isolation, because a green placement run says
    # nothing about the boundary unless a leg looks. Each path gets
    # its own code, credentials are never read, and positive controls
    # keep a typo from reading as isolation.
    def in_container(name: str, script: str) -> subprocess.CompletedProcess[str]:
        return run(["podman","exec",f"farmd-condor-{name}","/bin/sh","-c",script],check=False,
                   env={"CONTAINER_HOST":None,"CONTAINER_CONNECTION":None,"CONTAINERS_CONF":None,
                        "PODMAN_CONNECTIONS_CONF":None,"CONTAINERS_CONF_OVERRIDE":str(root/"containers.conf")})
    for name,absent,present in ((f"{A}-bg",[f"{root/A}/tokens.d",f"{root/A}/passwords.d",f"{root/SRV}",f"{root/B}"],
                                 [f"{root/A}-bg/tokens.d/tok",f"{root/A}/shared/worker.json"]),
                                (A,[f"{root/SRV}",f"{root/B}",f"{root/A}-bg"],[f"{root/A}/tokens.d/tok",f"{root/A}/shared/worker.json"])):
        for path in absent:
            r=in_container(name,f"test ! -e {path}"); log("absent",name,path,r.returncode); assert r.returncode==0,(name,path)
        for path in present:
            r=in_container(name,f"test -e {path}"); log("present control",name,path,r.returncode); assert r.returncode==0,(name,path)
    for name in (A,f"{A}-bg"):
        for target in (f"{root/A}/shared/.probe",f"{root/A}/state/capacity/.probe",f"{root/A}/launcher/.probe"):
            r=in_container(name,f"{{ : >> {target}; }} 2>&1; echo rc=$?")
            log("read-only probe",name,target,r.stdout.strip()[:200])
            assert "Read-only" in r.stdout and "rc=0" not in r.stdout,(name,target,r.stdout)
        r=in_container(name,"for p in /proc/[0-9]*; do [ \"$(cat $p/comm 2>/dev/null)\" = condor_master ] && echo $p; done")
        hits=r.stdout.split(); assert len(hits)==1,(name,hits); master=hits[0].split("/")[2]
        r=in_container(name,f"grep -E '^(Name|CapEff|NoNewPrivs):' /proc/{master}/status; hostname")
        log("master caps",name,master,r.stdout.strip())
        assert "condor_master" in r.stdout and "CapEff:\t0000000000000000" in r.stdout and "NoNewPrivs:\t1" in r.stdout,r.stdout
    log("schedd name under private UTS",sched["name"])
    # The generated shim's own argv, with only its entrypoint swapped.
    shim=(root/"bin/condor_q").read_text().replace("/usr/bin/condor_q","/bin/sh")
    (D/"shim-probe").write_text(shim); (D/"shim-probe").chmod(0o755)
    r=run([D/"shim-probe","-c",f"test ! -e {root/SRV}/passwords.d && test ! -e {root}/{A} && test -e {root}/usr/tokens.d/tok && test -d {root/SRV}/farmd-state"],check=False,env={"CONDOR_CONFIG":str(root/"usr/condor_config")})
    log("generated shim mounts",r.returncode,r.stdout.strip()[:200],r.stderr.strip()[-200:]); assert r.returncode==0,(r.stdout,r.stderr)
    planted=D/"planted.conf"; marker=D/"planted-marker"; marker.mkdir(exist_ok=True); (marker/"x").write_text("x")
    planted.write_text(f'[containers]\nvolumes=["{marker}:/planted"]\n')
    base=["podman","run","--rm","--pull=never","--network=none","--entrypoint","/bin/sh",IMG,"-c","test -e /planted/x"]
    r=run(base,check=False,env={"CONTAINERS_CONF":str(planted),"CONTAINERS_CONF_OVERRIDE":None})
    log("planted control without pin",r.returncode,r.stderr.strip()[-200:]); assert r.returncode==0,(r.stdout,r.stderr)
    base[-1]="test ! -e /planted/x"
    r=run(base,check=False,env={"CONTAINERS_CONF":str(planted),"CONTAINERS_CONF_OVERRIDE":str(root/"containers.conf")})
    log("planted under pin",r.returncode,r.stderr.strip()[-200:]); assert r.returncode==0,(r.stdout,r.stderr)
    r=in_container(A,"{ : >> /usr/.probe; } 2>&1"); assert "Read-only" in r.stdout,r.stdout
    log("CASE 1b isolation negatives ok (undefined identity, ExecStop, SELinux, memory/pids enforcement, host env still owed)")
    # 2. Consent refuses at submit in a clean pool, since static fit
    # wants the exact class:placement token and a soak record.
    wait_ready(deadline=180)
    r=submit("consent-fgonly-bg",profile="fgonly",placement="background")
    assert r.returncode!=0 and "no-worker-can-fit" in r.stderr,r.stderr
    r=submit("consent-bg-on-b",placement="background",internal=False,require="host-b")
    assert r.returncode!=0 and "no-worker-can-fit" in r.stderr,r.stderr
    assert not [a for a in qads() if a.get("FarmdJobId")],qads()
    j=jobid(submit("consent-fgonly-fg",profile="fgonly"))
    st=wait_job(j,{"succeeded","failed","could_not_run"})
    assert st["job"]["state"]=="succeeded" and st["job"]["attempts"][-1]["worker"]==A,st
    wait_declared(ZERO,"after consent"); log("CASE 2 consent ok")
    # 3. Full foreground with background beside it. A backfill shadow
    # can't pass this, which is why the background startd exists.
    fg=jobid(submit("full-fg",profile="long",cpus=2,memory=4*GIB))
    wait_job(fg,{"running"}); fg_id=container_id(fg)
    wait_declared((2000,4*GIB,0,DISK,1,0),"full foreground declared")
    bgj=jobid(submit("beside-bg",profile="long",placement="background",cls="batch",memory=1*GIB))
    wait_job(bgj,{"running"},poll=2)
    scope=pathlib.Path(STATE["scope"]["cgroup"])
    roots=list((scope/"jobs/soak").glob(f"job-{bgj}-g*")); assert len(roots)==1,roots
    weight=(roots[0]/"cpu.idle").read_text().strip()
    log("background idle weight",weight); assert weight=="1",weight
    assert fg_id in guests() and container_id(bgj) in guests()
    # Positive control for execute_hits, which skips directories that
    # don't exist. Without finding these running jobs first, the
    # execute-directory leg of every zero-starts claim below could
    # pass vacuously over a wrong path. Both placements get checked,
    # since the background startd has its own execute root.
    for running in (fg,bgj):
        def hits_once(running: str = running) -> list[str] | None:
            return execute_hits(running) or None
        hits=wait_until(f"execute_hits finds running {running}",hits_once,deadline=120,poll=2)
        log("execute_hits positive control",running,hits); assert hits
    cancel(bgj); wait_declared((2000,4*GIB,0,DISK,1,0),"foreground still full")
    # Nice comes from a finished guest's own output, still beside the
    # full foreground, rather than from the config that promised it.
    bgj=jobid(submit("beside-bg-nice",placement="background",cls="batch",memory=1*GIB))
    st=wait_job(bgj,{"succeeded","failed"}); assert st["job"]["state"]=="succeeded",st
    assert "nice=19" in output(bgj) and fg_id in guests()
    cancel(fg); wait_declared(ZERO,"after full foreground")
    # Two backfill types in one window: foreground backfill on the
    # shadow slot beside ordinary background work.
    fb=jobid(submit("fg-backfill",profile="long",cls="backfill",memory=1*GIB))
    wait_job(fb,{"running"}); wait_declared((1000,1*GIB,0,DISK,1,0),"fg backfill declared")
    bb=jobid(submit("bg-beside-backfill",profile="long",placement="background",cls="batch",memory=1*GIB))
    wait_job(bb,{"running"})
    assert container_id(fb) in guests() and container_id(bb) in guests()
    # Both containers running is the coexistence claim. How HTCondor
    # spells the claimed shadow ad is its own business, so that shape
    # gets recorded rather than asserted.
    claimed=[a for a in ads() if a.get("FarmNode")==A and a.get("State")=="Claimed"]
    log("claimed ads beside backfill",[(a.get("Name"),a.get("SlotTypeId"),a.get("FarmPlacement")) for a in claimed])
    clear(fb,bb); log("CASE 3 full foreground and two backfills ok")
    # 4. The cap, isolated by order; concurrency only jointly. Cap
    # tests need aggregate overflow from jobs that each fit, since one
    # oversized job refuses at submit and never reaches matching. The
    # background slot carries cpus=2 on purpose and every job here
    # requests one CPU, so once a smaller job ran beside the resident
    # there'd be no slot CPUs left, and CPU carving alone could pass a
    # case meant for the cap.
    r1=jobid(submit("cap-resident",profile="long",placement="background",cls="batch",memory=3*GIB//2))
    wait_job(r1,{"running"}); wait_declared((0,0,3*GIB//2,DISK,0,1),"cap resident declared")
    # One resident leaves a slot CPU free and one concurrency place
    # free, and disk and the shared base have room. 1.5 GiB plus
    # 768 MiB breaks only the 2 GiB cap, so settling this job before
    # any smaller one exists is what lets zero starts mean the cap.
    big=jobid(submit("cap-big",placement="background",cls="batch",memory=768*MIB))
    settle("cap alone",bg=True); zero_starts(big,"past the 2 GiB cap, with a slot CPU and a concurrency place free")
    small=jobid(submit("cap-small",profile="long",placement="background",cls="batch",memory=256*MIB))
    wait_job(small,{"running"})  # smaller work runs beside the resident
    third=jobid(submit("cap-third",placement="background",cls="batch",memory=256*MIB))
    wait_declared((0,0,3*GIB//2+256*MIB,2*DISK,0,2),"concurrency full")
    settle("joint concurrency and slot CPUs",bg=True)
    # The big job gets rechecked only for never having started; by now
    # the cap, concurrency, and slot CPUs all refuse it, so this isn't
    # cap evidence any more. The third job fits the cap exactly and
    # is refused jointly by concurrency 2 and the exhausted slot CPUs.
    zero_starts(big,"over-cap job still idle, jointly refused by now")
    zero_starts(third,"third job at exactly the cap, jointly refused by concurrency 2 and slot CPUs")
    log("LIMIT concurrency isn't isolated live: the joint bound is what's observed, and the concurrency term's own evidence is the generated START text and the evaluator cases run earlier")
    clear(big,third,r1,small); log("CASE 4 cap isolated, concurrency joint ok")
    # 5. The band moves and matching follows, judged on the ad's own
    # numbers. The resident job is a sleeping guest, so surviving the
    # shed is the claim here; growing inside a declaration isn't.
    j=jobid(submit("band-3cpu",profile="long",cpus=3,memory=1*GIB))
    settle("3-CPU job at the floor"); zero_starts(j,"3 CPUs against a 2000m floor")
    probe.write_text(json.dumps({"state":"idle","idle_secs":3600}))
    for bg in (False,True):
        wait_ad("band at ceiling",A,bg,lambda a: (a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),a.get("FarmBand"))==(4000,8*GIB,"ceiling"))
    st=wait_job(j,{"running"}); assert len(st["job"]["attempts"])==1,st
    resident=container_id(j)
    probe.write_text(json.dumps({"state":"present"}))
    for bg in (False,True):
        wait_ad("band back at floor",A,bg,lambda a: (a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"))==(2000,4*GIB))
    assert status(j)["job"]["state"]=="running" and resident in guests()
    new=jobid(submit("band-new-work"))
    settle("new work past the floor"); zero_starts(new,"foreground declared past the floor")
    assert resident in guests()
    clear(new,j); log("CASE 5 band moves ok")
    def scope_pid() -> int:
        return int(record_scope(cast(Scope, read_json(root/A/"state/governor-scope.json")))["pid"])
    def restart_launcher(sig: int = signal.SIGTERM) -> None:
        pid=scope_pid(); log("stopping launcher",pid,sig)
        try: os.kill(pid,sig)
        except ProcessLookupError: pass
        old=procs[f"launcher-{A}"]
        wait_until("launcher process gone",lambda: old.poll() is not None or not pathlib.Path(f"/proc/{pid}").exists(),deadline=120,poll=1)
        if old.poll() is None:
            try: os.killpg(old.pid,signal.SIGKILL)
            except Exception: pass
            old.wait(timeout=30)
        STATE["launcher_stopped"]=False
        start(f"launcher-{A}",f"farmd-launcher-{A}.service")
        wait_until("new governor scope",lambda: scope_pid()!=pid,deadline=180,poll=2)
    def refresher(fn: Callable[[], None]) -> tuple[threading.Event, threading.Thread]:
        # The other file, kept fresh by hand while the launcher is
        # stopped. Without this a fact case would quietly become a
        # stale-snapshot case ninety seconds in.
        fn(); stop=threading.Event()
        def loop() -> None:
            while not stop.wait(5): fn()
        t=threading.Thread(target=loop,daemon=True); t.start(); return stop,t
    def stop_refresher(keep: tuple[threading.Event, threading.Thread]) -> None:
        keep[0].set(); keep[1].join(timeout=30); assert not keep[1].is_alive()
    def fresh_snapshot() -> None:
        write_json(snap_path,{"cpu":0,"memory":0,"background":0,"disk":0,"slots":0,
                              "background_slots":0,"observed_secs":int(time.time())})
    def fresh_fact() -> None:
        f=read_json(fact_path); now=int(time.time()*1000)
        f["observed_ms"]=now; f["presence_observed_ms"]=now; write_json(fact_path,f)
    def stop_launcher() -> int:
        pid=scope_pid(); os.kill(pid,signal.SIGSTOP); STATE["launcher_stopped"]=True
        log("launcher stopped",pid); return pid
    def resume_launcher(pid: int) -> None:
        os.kill(pid,signal.SIGCONT); STATE["launcher_stopped"]=False; log("launcher resumed",pid)
    def edit_a(**changes: Json) -> None:
        w=read_json(root/A/"shared/worker.json"); w.update(changes); write_json(root/A/"shared/worker.json",w)
    def edit_governor(**changes: Json) -> None:
        w=read_json(root/A/"shared/worker.json"); cast(dict[str, Json], w["governor"]).update(changes); write_json(root/A/"shared/worker.json",w)
    # Probes for the broken-file legs, submitted while residents block
    # them for real and only then held. Submitted after the break,
    # background work would refuse at submit and matching would prove
    # nothing; held before the residents, the hold would be the case.
    fg=jobid(submit("stage-fg",profile="long",cpus=2,memory=4*GIB)); wait_job(fg,{"running"})
    residents=[fg]
    for i in (1,2):
        j=jobid(submit(f"stage-bg-{i}",profile="long",placement="background",cls="batch",memory=512*MIB))
        residents.append(j)
    wait_job(residents[-1],{"running"})
    wait_declared((2000,4*GIB,1*GIB,3*DISK,1,2),"staging residents declared")
    probes: dict[str, tuple[str, str]] = {}
    for name in ("nofact","badfact","snapshot"):
        probes[name]=(jobid(submit(f"{name}-fg")),jobid(submit(f"{name}-bg",placement="background",cls="batch")))
        for j in probes[name]: hold(j)
    clear(*residents)
    def broken(name: str, pair: tuple[str, str], what: str) -> None:
        for bg in (False,True):
            wait_ad(what,A,bg,lambda a: a.get("FarmVetoed") is True)
        _,check=pool_check(); log("pool-check while broken",name,check)
        for j in pair: hold(j,release=True)
        settle(what)
        for j in pair: zero_starts(j,what)
    def recovered(pair: tuple[str, str], what: str) -> None:
        for j in pair:
            st=wait_job(j,{"succeeded","failed","could_not_run"},deadline=600,poll=5)
            assert st["job"]["state"]=="succeeded" and len(st["job"]["attempts"])==1,(what,st)
        wait_declared(ZERO,f"after {what}")
    # 6. No fact matches nothing, and a fact that turns invalid after
    # a band published is its own step. The veto term should settle
    # both in code, but whether the old band attributes linger on the
    # ad is exactly what this records rather than asserts.
    pid=stop_launcher(); keep=refresher(fresh_snapshot)
    saved_fact=fact_path.read_text(); fact_path.unlink()
    broken("nofact",probes["nofact"],"no governor fact")
    log("band attributes with no fact",{k:(ad(A) or {}).get(k) for k in ("FarmBand","FarmBandCpuMillicores","FarmSoakMemoryCapBytes")})
    j=jobid(submit("b-beside-nofact",internal=False,require="host-b"))
    st=wait_job(j,{"succeeded","failed"},poll=5)
    assert st["job"]["state"]=="succeeded" and st["job"]["attempts"][-1]["worker"]==B,st
    stop_refresher(keep); resume_launcher(pid)  # no restart; the governor republishes its own fact
    recovered(probes["nofact"],"fact restored by resuming")
    pid=stop_launcher(); keep=refresher(fresh_snapshot)
    f=cast(dict[str, Json], json.loads(saved_fact)); f["cpu_millicores"]=cast(int, f["max_cpu_millicores"])+1; f["observed_ms"]=int(time.time()*1000)
    write_json(fact_path,f)
    broken("badfact",probes["badfact"],"fact turned invalid")
    log("band attributes with an invalid fact",{k:(ad(A) or {}).get(k) for k in ("FarmBand","FarmBandCpuMillicores","FarmSoakMemoryCapBytes")})
    stop_refresher(keep); resume_launcher(pid)
    recovered(probes["badfact"],"invalid fact healed by resuming")
    log("CASE 6 no fact and invalid fact ok")
    # 7. Governor death first, then snapshot honesty. Staleness is the
    # third fact behaviour and the only one that keeps matching: a
    # deleted or corrupt fact vetoes (case 6), while a stale fact
    # beside a fresh snapshot drops to the active floor, labels itself
    # fallback, and zeroes the percentages. That's also the cron case
    # the fallback work settled, where the cron once deleted the very
    # state the first resolution produced, so both crons have to
    # publish it here.
    pair=probes["snapshot"]
    # The ceiling first, so the fall to the floor is observed rather
    # than inferred from the label alone. Both startds have to agree
    # before anything stops.
    probe.write_text(json.dumps({"state":"idle","idle_secs":3600}))
    for bg in (False,True):
        wait_ad("ceiling before governor death",A,bg,lambda a: (a.get("FarmBandSource"),a.get("FarmBand"),
                a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),a.get("FarmCpuPercent"),
                a.get("FarmMemoryPercent"),a.get("FarmVetoed"),declared(a))
                ==("governor","ceiling",4000,8*GIB,100,100,False,ZERO))
    # Stop the launcher so it can't heal the fact in a second, keep
    # the snapshot fresh and at zero by hand so staleness there can't
    # veto the leg ninety seconds in, and backdate only observed_ms,
    # well past the fact's 120-second TTL. Everything else in the
    # fact stays exactly as the governor published it.
    pid=stop_launcher(); keep=refresher(fresh_snapshot)
    f=read_json(fact_path)
    assert f["band_source"]=="governor" and f["band"]=="ceiling",f
    f["observed_ms"]=int(time.time()*1000)-300000; write_json(fact_path,f)
    log("stale fact",f)
    for bg in (False,True):
        wait_ad("stale fact fallback",A,bg,lambda a: (a.get("FarmBandSource"),a.get("FarmBand"),
                a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),a.get("FarmCpuPercent"),
                a.get("FarmMemoryPercent"),a.get("FarmVetoed"),declared(a),
                a.get("FarmSoakMemoryCapBytes"),a.get("FarmBackgroundConcurrency"))
                ==("fallback","active",2000,4*GIB,0,0,False,ZERO,2*GIB,2))
    _,check=pool_check(); log("pool-check under fallback",check)
    # The probes stay held, and no other job is released either. A job
    # matched onto a stopped launcher would hang on its socket, so
    # the driver can't watch one start before the resume; without
    # that watch it makes no claim that work matched under the
    # fallback, since a healed governor would take the credit.
    log("LIMIT fallback is an ad observation on both startds; no job was released or watched starting under it, so matching there isn't claimed")
    stop_refresher(keep); resume_launcher(pid)
    # Resuming has to bring governor back on both startds, ceiling and
    # percentages included, before presence returns them to the floor
    # the snapshot legs below start from.
    for bg in (False,True):
        wait_ad("governor back after resume",A,bg,lambda a: (a.get("FarmBandSource"),a.get("FarmBand"),
                a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),a.get("FarmCpuPercent"),
                a.get("FarmMemoryPercent"),a.get("FarmVetoed"),declared(a))
                ==("governor","ceiling",4000,8*GIB,100,100,False,ZERO))
    probe.write_text(json.dumps({"state":"present"}))
    for bg in (False,True):
        wait_ad("floor after fallback",A,bg,lambda a: (a.get("FarmBandSource"),
                a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),a.get("FarmCpuPercent"),
                a.get("FarmMemoryPercent"),a.get("FarmVetoed"),declared(a))
                ==("governor",2000,4*GIB,50,50,False,ZERO))
    log("CASE 7 stale-fact fallback ok")
    # Snapshot honesty, in its own stopped-launcher leg: torn, absent,
    # and stale-but-valid each close admission, and a restart clears
    # even a fresh full snapshot instead of advertising it behind a
    # new stamp.
    pid=stop_launcher(); keep=refresher(fresh_fact)
    snap_path.write_text('{"cpu":0,"memory":')
    broken("torn",pair,"torn declared snapshot")
    assert (ad(A) or {}).get("FarmCapacityObserved")==0,shown(ad(A))
    band_seen=cast(int, (ad(A) or {}).get("FarmBandObservedAt",0)); snap_path.unlink()
    for bg in (False,True):
        def absent_pred(a: Ad, bg: bool = bg) -> bool:
            return (a.get("FarmVetoed") is True
                and a.get("FarmCapacityObserved")==0
                and (bg or cast(int, a.get("FarmBandObservedAt",0))>band_seen))
        wait_ad("absent snapshot",A,bg,absent_pred)
    settle("absent snapshot")
    for j in pair: zero_starts(j,"absent declared snapshot")
    stale=int(time.time())-300
    write_json(snap_path,{"cpu":0,"memory":0,"background":0,"disk":0,"slots":0,"background_slots":0,"observed_secs":stale})
    for bg in (False,True): wait_ad("stale snapshot",A,bg,lambda a: a.get("FarmVetoed") is True and a.get("FarmCapacityObserved")==stale)
    settle("stale snapshot")
    for j in pair: zero_starts(j,"stale-but-valid declared snapshot")
    stop_refresher(keep)
    def full_and_fresh() -> None:
        fresh_fact()
        write_json(snap_path,{"cpu":4000,"memory":8*GIB,"background":2*GIB,"disk":ENVELOPE_DISK,
                              "slots":4,"background_slots":2,"observed_secs":int(time.time())})
    keep=refresher(full_and_fresh)
    wait_ad("fresh full snapshot before restart",A,False,
            lambda a: declared(a)==(4000,8*GIB,2*GIB,ENVELOPE_DISK,4,2) and a.get("FarmVetoed") is False)
    stop_refresher(keep)
    restart_launcher(signal.SIGKILL)
    def cleared_snapshot() -> dict[str, Json] | None:
        try: s=read_json(snap_path)
        except Exception: return None
        return s if s.get("cpu")==0 else None
    snap=wait_until("snapshot cleared at startup",cleared_snapshot,deadline=180,poll=2)
    assert snap=={**snap,"cpu":0,"memory":0,"background":0,"disk":0,"slots":0,"background_slots":0},snap
    assert abs(time.time()-cast(int, snap["observed_secs"]))<=60,snap
    recovered(pair,"launcher restart cleared the snapshot")
    log("CASE 7 snapshot torn absent stale and restart ok")
    # 8 and 9. Reclaim twice, through the one deterministic route.
    # START judges disk against the fact's base, which the runtime
    # fixed at startup, while the launcher reloads disk_bytes per
    # launch. Shrinking the worker config under two residents is real
    # config drift, the same shape the landed exit-75 case used, and
    # it's what PLACEMENT_PROOF_RECLAIM_DRIFT acknowledged. A standing
    # pool's memory reclaim stays unproven by this. So do steady-state
    # reclaim and the reserve-grown prefix: the preflight wants 8 GiB
    # above the reserve while the candidate beside its survivor
    # declares about 1.5 GiB, so declare_blocker runs but can't refuse
    # unless the host deteriorates, which would be weather. Its unit
    # control (pool.rs:2474) stays the evidence. Disk is admission
    # accounting, since nothing mounts an image, and the drift itself
    # is a caveat rather than an endorsed edit: it splits what START
    # promises from what the launcher enforces until a restart.
    victim=jobid(submit("reclaim-victim",profile="long",cls="backfill",placement="background",
                         memory=768*MIB,disk=3000000000,max_attempts=1))
    survivor=jobid(submit("reclaim-survivor",profile="long",cls="batch",placement="background",
                           memory=1*GIB,disk=3000000000))
    wait_job(victim,{"running"}); wait_job(survivor,{"running"})
    survivor_id=container_id(survivor)
    # The survivor is larger, so taking the victim proves backfill
    # goes first. The deficit needs only the victim's disk, so a
    # survivor still running proves reclaim didn't take the lot.
    def reclaim_once(name: str, generation: int, epochs: list[int]) -> None:
        victim_id=container_id(victim)
        wait_declared((0,0,768*MIB+1*GIB,6000000000,0,2),f"{name} residents declared")
        edit_a(disk_bytes=5000000000)
        wait_ad(f"{name} drift published",A,False,
                lambda a: a.get("FarmEnvelopeDiskKiB")==5000000000//1024 and a.get("FarmEnvelopeDiskBytes")==ENVELOPE_DISK)
        cand=jobid(submit(name,memory=512*MIB,disk=1500000000))
        st=wait_job(cand,{"succeeded","failed","could_not_run"},deadline=900,poll=5)
        # Restore before the first read of the victim. That read drives
        # the resubmission, and a retry under the shrunken envelope
        # would spend a launcher-quota start nobody meant to test. This
        # is also why there's no follow-up that fits only if the
        # envelope came back: the candidate succeeding inside the
        # shrunken envelope is the freeing evidence.
        edit_a(disk_bytes=ENVELOPE_DISK)
        assert st["job"]["state"]=="succeeded" and len(st["job"]["attempts"])==1,st
        after=guests(); log("containers after",name,repr(after))
        assert victim_id not in after and survivor_id in after,after
        # Exactly the survivor's. Risk files live from before spawn to
        # proven removal, so a running job owning one is custody
        # working, while the victim's or candidate's would be unproven.
        assert len(list((root/A/"launcher").glob("risk-*")))==1
        st=wait_job(victim,{"running"},deadline=900,poll=5)
        attempts=[(a.get("generation"),a.get("outcome")) for a in st["job"]["attempts"]]
        log("victim after",name,attempts,"evictions",st["job"].get("evictions"))
        # max_attempts is 1, so running again at all means the eviction
        # consumed nothing. Only the newest evicted attempt survives a
        # second reclaim; the count is what keeps livelock visible.
        assert attempts==[(generation,"evicted"),(generation+1,None)],st
        assert st["job"].get("evictions")==len(epochs)-1,st
        assert "background-reclaim:" in (st["job"]["attempts"][0].get("reason") or ""),st
        rows=sorted(jads(victim),key=lambda a: cast(int, a.get("FarmdEpoch",-1)))
        log("victim clusters",[(a.get("ClusterId"),a.get("FarmdEpoch"),a.get("JobStatus")) for a in rows])
        assert [a.get("FarmdEpoch") for a in rows]==epochs,rows
        assert len({a.get("ClusterId") for a in rows})==len(rows),rows
        assert status(survivor)["job"]["state"]=="running" and survivor_id in guests()
    reclaim_once("reclaim-first",1,[0,1])
    reclaim_once("reclaim-second",2,[0,1,2])
    # One cluster per epoch and no duplicate sharing the spool. The
    # farmd record alone couldn't see a duplicate, so the schedd count
    # above is the assertion, with leave_in_queue keeping old epochs.
    log("CASE 8 reclaim twice with survivor and victim order ok (drift trigger)")
    log("LIMIT no steady-state or memory shared-base reclaim, no binding reserve-grown prefix, no write quota; disk drift splits START from the launcher until restart and isn't endorsed")
    log("CASE 9 attempt-free resubmission ok (newest eviction plus count; no earlier non-evicted attempt existed)")
    clear(victim,survivor)
    # 10. A malformed transfer beside a resident. The operator token
    # is the pool's only WRITE, and a hand submit controls every Farm
    # attribute, so a job small enough to pass START beside a resident
    # can still carry a garbage transfer. That shows shape refused and
    # a resident unharmed. The counterfactual — nothing displaces
    # anything first — is unit-owned, since an honest job big enough
    # to need reclaim wouldn't match here.
    resident=jobid(submit("malformed-resident",profile="long",placement="background",cls="batch",memory=512*MIB))
    wait_job(resident,{"running"}); resident_id=container_id(resident)
    wait_declared((0,0,512*MIB,DISK,0,1),"malformed resident declared")
    # The shim mounts usr and farmd-state, and the schedd sees
    # only its own node root, so a spool beside the nodes matches and
    # then holds on an inaccessible initial directory. The hand job
    # lives under the server root, exactly where farmd keeps its own.
    hand=root/SRV/"farmd-state/hand"; hand.mkdir()
    (hand/"farmd-placeholder").write_text("#!/bin/sh\nexit 97\n"); (hand/"farmd-placeholder").chmod(0o755)
    (hand/"farmd-job.json").write_text("not a transfer {")
    (hand/"job.sub").write_text(
        "universe = vanilla\nexecutable = farmd-placeholder\nshould_transfer_files = YES\n"
        "when_to_transfer_output = ON_EXIT_OR_EVICT\ntransfer_input_files = farmd-job.json\n"
        "transfer_output_files = farmd-result.json,farmd-upload.bin,farmd-job.log\n"
        '+FailureFiles = "farmd-result.json,farmd-job.log"\n'
        "output = condor.out\nerror = condor.err\nlog = condor.log\n"
        "request_cpus = 1\nrequest_memory = 64\nrequest_disk = 1024\n"
        f'requirements = FarmNode == "{A}" && (PartitionableSlot =?= True || DynamicSlot =?= True)\n'
        "leave_in_queue = true\nmax_retries = 0\nsuccess_exit_code = 0\n"
        '+FarmdJobId = "hand-malformed"\n+FarmdEpoch = 0\n+FarmClass = "ci"\n'
        '+FarmPlacement = "foreground"\n+FarmCpuMillicores = 1000\n'
        "+FarmMemoryBytes = 67108864\n+FarmDiskBytes = 76546048\n"
        '+FarmClassification = "internal-only"\nqueue 1\n')
    before=len((root/A/"launcher.jsonl").read_text().splitlines()) if (root/A/"launcher.jsonl").exists() else 0
    r=condor("condor_submit","-name",cast(str, sched["name"]),"-terse","job.sub",cwd=hand,check=False)
    log("hand submit",r.returncode,r.stdout.strip(),r.stderr.strip()); assert r.returncode==0,r.stderr
    def hand_done() -> list[Ad] | None:
        rows=jads("hand-malformed")
        # A hold before any start is staging, not a slow match: run4
        # burned the whole deadline on one whose reason was in hand.
        if rows and rows[0].get("HoldReason") and not rows[0].get("NumJobStarts",0):
            raise RuntimeError(f"malformed hand job held before starting: {rows}")
        return rows if rows and cast(int, rows[0].get("NumJobStarts",0))>=1 else None
    rows=wait_until("malformed job reached the launcher",hand_done,deadline=600)
    log("hand job (held or completed is HTCondor's call)",rows)
    def hand_evidence() -> tuple[str, list[dict[str, Json]]] | None:
        # The schedd can count the start before the launcher records
        # the refusal or the log transfers back, so the evidence is
        # the condition. The shape text itself has to appear: a bare
        # rc=1 would also accept a launcher config failure.
        transferred=(hand/"farmd-job.log").read_text() if (hand/"farmd-job.log").exists() else ""
        lines=[cast(dict[str, Json], json.loads(l)) for l in (root/A/"launcher.jsonl").read_text().splitlines()[before:] if l.strip()] if (root/A/"launcher.jsonl").exists() else []
        return (transferred,lines) if "farmd-job.json:" in transferred or any(
            "farmd-job.json:" in str(l.get("why","")) for l in lines) else None
    transferred,new_lines=wait_until("malformed shape refusal recorded",hand_evidence,deadline=300)
    log("hand refusal evidence",transferred.strip()[:300],new_lines)
    assert resident_id in guests() and status(resident)["job"]["state"]=="running"
    clear(resident); log("CASE 10 malformed hand job ok (shape refused, resident unharmed; counterfactual unit-owned)")
    # 11. Raw fit at factors of 1000. A benchmark can't be told from
    # ordinary raw accounting in this shape, and the report shouldn't
    # pretend otherwise; the accounted leg is where that separates.
    raw_cases: tuple[tuple[str, SubmitKw], ...] = (("raw-cpu",{"millicores":4001}),("raw-benchmark",{"millicores":4001,"cls":"benchmark"}),
                    ("raw-memory",{"memory":8*GIB+1}),("raw-disk",{"disk":ENVELOPE_DISK+1}),
                    ("raw-background",{"placement":"background","cls":"batch","memory":2*GIB+1}))
    for name,kw in raw_cases:
        r=submit(name,**kw)
        assert r.returncode!=0 and "no-worker-can-fit" in r.stderr,(name,r.stdout,r.stderr)
    log("CASE 11 raw fit ok (benchmark indistinguishable from raw at factors of 1000)")
    if ACCOUNTED:
        # Dead in this window, and the top of the file refuses the
        # variable that once selected it. Kept readable for a later,
        # separately reviewed window. Request carving still rides
        # raw numbers, so these boundaries sit inside the envelope
        # where submit, START, and the launcher can actually agree;
        # a job past the raw envelope would fail carving whatever the
        # accounting said, which is a finding, not a case to tune.
        edit_governor(oversubscription={"foreground_cpu_milli":1250,"foreground_memory_milli":1250,
                                        "background_memory_milli":2000})
        restart_launcher()
        for bg in (False,True):
            wait_ad("accounted factors",A,bg,lambda a: (a.get("FarmForegroundCpuMilli"),
                a.get("FarmForegroundMemoryMilli"),a.get("FarmBackgroundMemoryMilli"),
                a.get("FarmVetoed"))==(1250,1250,2000,False))
        wait_declared(ZERO,"accounted clean")
        j=jobid(submit("accounted-bg",placement="background",cls="batch",memory=3*GIB))
        st=wait_job(j,{"succeeded","failed"},poll=5); assert st["job"]["state"]=="succeeded",st
        r=submit("accounted-bg-over",placement="background",cls="batch",memory=4*GIB+1)
        assert r.returncode!=0 and "no-worker-can-fit" in r.stderr,r.stderr  # rounding up, not down
        wait_declared(ZERO,"accounted background done")
        j=jobid(submit("accounted-fg",millicores=2500))
        st=wait_job(j,{"succeeded","failed"},poll=5); assert st["job"]["state"]=="succeeded",st
        wait_declared(ZERO,"accounted foreground done")
        over=jobid(submit("accounted-fg-over",millicores=2501))
        bench=jobid(submit("accounted-benchmark",cls="benchmark",millicores=2500))
        settle("accounted boundary")
        zero_starts(over,"2501m accounts to 2001m past the band")
        zero_starts(bench,"benchmark never discounts")
        cancel(over,bench)
        # A zero factor can't arrive through config, since every level
        # wants 1000..=4000. In the fact it closes the node rather
        # than dividing, which is the reading this pins.
        pid=stop_launcher(); keep=refresher(fresh_snapshot)
        f=read_json(fact_path); f["foreground_cpu_milli"]=0; f["observed_ms"]=int(time.time()*1000)
        write_json(fact_path,f)
        for bg in (False,True): wait_ad("zero factor closes",A,bg,lambda a: a.get("FarmVetoed") is True)
        stop_refresher(keep); resume_launcher(pid)
        for bg in (False,True): wait_ad("zero factor healed",A,bg,lambda a: a.get("FarmVetoed") is False)
        log("CASE 11 accounted leg ok")
    else:
        log("LIMIT accounted leg exists but stays off; accounted Condor fit not claimed, request carving is still raw")
    # 12. Freeze, then veto. Custody ordering stays internal: polling
    # a container listing against a snapshot can't prove which moved
    # first, so the driver asserts the joint end state and no risk
    # files, and names the rest as code reading.
    edit_governor(cpu_floor_percent=0,memory_floor_percent=0,
                  oversubscription={"foreground_cpu_milli":1000,"foreground_memory_milli":1000,
                                    "background_memory_milli":1000})
    restart_launcher()
    for bg in (False,True):
        wait_ad("frozen band",A,bg,lambda a: (a.get("FarmBandCpuMillicores"),a.get("FarmBandMemoryBytes"),
                a.get("FarmBand"),a.get("FarmVetoed"))==(0,0,"active",False))
    check=wait_ready()  # visible and governed at zero, rather than gone from the view
    log("pool-check while frozen",check)
    residents=[]
    for i in (1,2):
        j=jobid(submit(f"frozen-bg-{i}",profile="long",placement="background",cls="batch",memory=512*MIB))
        residents.append(j); wait_job(j,{"running"})
    wait_declared((0,0,1*GIB,2*DISK,0,2),"background runs frozen")
    fg=jobid(submit("frozen-fg"))
    probe_j=jobid(submit("veto-bg-probe",placement="background",cls="batch"))
    settle("frozen foreground"); zero_starts(fg,"zero band")
    zero_starts(probe_j,"joint concurrency and slot CPUs before veto")
    (root/A/"state/capacity/veto").write_text("veto\n")
    for bg in (False,True): wait_ad("veto closes both startds",A,bg,lambda a: a.get("FarmVetoed") is True)
    cancel(*residents)
    # Declared zero while still vetoed, on both startds, before any
    # zero-starts judgement. Otherwise a lagging snapshot's
    # concurrency could be what blocks the background probe, and the
    # veto would get credit for the snapshot. wait_declared can't say
    # this, since it also wants the veto gone.
    for bg in (False,True):
        wait_ad(f"declared zero while vetoed {'bg' if bg else 'fg'}",A,bg,
                lambda a: a.get("FarmVetoed") is True and declared(a)==ZERO)
    settle("vetoed")
    # The foreground probe stays joint with the frozen band; the
    # background probe, with cap, concurrency, and slot CPUs all free,
    # is the one the veto alone refuses.
    zero_starts(fg,"foreground jointly frozen and vetoed")
    zero_starts(probe_j,"background vetoed with declared zero")
    (root/A/"state/capacity/veto").unlink()
    st=wait_job(probe_j,{"succeeded","failed"},poll=5); assert st["job"]["state"]=="succeeded",st
    zero_starts(fg,"still frozen after veto clears")
    assert not list((root/A/"launcher").glob("risk-*"))
    log("LIMIT custody removal order is code reading; a background envelope freed beside no container and no risk file is what's observed")
    clear(fg); log("CASE 12 freeze and veto ok")
    log("host at finish load",os.getloadavg(),"free disk",shutil.disk_usage(D).free)
    return "ok"
RESULT: str | None = None; OWNED = False; ERROR: BaseException | None = None
TEARDOWN: list[str] = []
def teardown() -> None:
    # Cleanup, then fail, and prove the cleanup. Anything removed by
    # hand fails the run even when the final listing is clean, every
    # removal gets a re-listing behind it with return codes kept, and
    # a failed listing reads as failure rather than as empty. Each
    # step also fails into TEARDOWN instead of out of this function:
    # a listing that times out, a cgroup events file that vanishes
    # between check and read, or a /proc race can't skip what follows.
    def fail(what: str, e: BaseException) -> None:
        TEARDOWN.append(f"{what} raised {type(e).__name__}: {e}")
        print("teardown step failed",what,repr(e),flush=True)
    def guard(what: str, fn: Callable[[], T], default: U | None = None) -> T | U | None:
        try: return fn()
        except Exception as e: fail(what,e); return default
    def step(what: str, fn: Callable[[], object]) -> None:
        guard(what,fn)
    def command(what: str, args: Sequence[str | pathlib.Path], scrub: bool = False, timeout: float = 120, record_rc: bool = True) -> subprocess.CompletedProcess[str] | None:
        # None means the command couldn't answer at all; a result with
        # a nonzero code keeps its code in the evidence either way.
        pin=STATE.get("root")
        if procs and (not pin or not (pathlib.Path(pin)/"containers.conf").exists()):
            TEARDOWN.append("containers pin missing with processes started, so listings are unknown") if "containers pin missing with processes started, so listings are unknown" not in TEARDOWN else None
        env=None if scrub or not pin or not (pathlib.Path(pin)/"containers.conf").exists() else {"CONTAINER_HOST":None,"CONTAINER_CONNECTION":None,"CONTAINERS_CONF":None,"PODMAN_CONNECTIONS_CONF":None,"CONTAINERS_CONF_OVERRIDE":str(pathlib.Path(pin)/"containers.conf")}
        try: r=run(args,check=False,scrub=scrub,timeout=timeout,env=env)
        except Exception as e: fail(what,e); return None
        print("teardown command",what,"rc",r.returncode,r.stdout.strip()[-300:],r.stderr.strip()[-300:],flush=True)
        if record_rc and r.returncode:
            TEARDOWN.append(f"{what} failed rc={r.returncode}: {r.stderr[-300:]}")
        return r
    def listing(what: str, args: Sequence[str | pathlib.Path], scrub: bool = False) -> str | None:
        r=command(f"{what} listing",args,scrub=scrub)
        return r.stdout if r is not None and r.returncode==0 else None
    scopes=STATE.get("scopes") or ([STATE["scope"]] if STATE.get("scope") else [])
    scope: Scope = STATE.get("scope") or {}
    def stop_processes() -> None:
        if STATE.get("launcher_stopped") and scope.get("pid"):
            guard("resume stopped launcher",lambda: os.kill(int(scope["pid"]),signal.SIGCONT))
        for name,p in reversed(list(procs.items())):
            def term(p: subprocess.Popen[bytes] = p) -> None:
                try: os.killpg(p.pid,signal.SIGTERM)
                except ProcessLookupError: pass
            step(f"SIGTERM {name}",term)
        t0=time.time()
        while time.time()-t0<90 and any(p.poll() is None for p in procs.values()): time.sleep(.2)
        for name,p in list(procs.items()):
            if p.poll() is None:
                TEARDOWN.append(f"{name} needed SIGKILL")
                def kill(p: subprocess.Popen[bytes] = p) -> None:
                    try: os.killpg(p.pid,signal.SIGKILL)
                    except ProcessLookupError: pass
                step(f"SIGKILL {name}",kill)
        for name,p in list(procs.items()):
            def wait_proc(p: subprocess.Popen[bytes] = p) -> int:
                return p.wait(timeout=30)
            step(f"wait for {name}",wait_proc)
    step("stop processes",stop_processes)
    def clean_store(what: str, prefix: Sequence[str | pathlib.Path], scrub: bool, wanted: Callable[[str], bool]) -> None:
        # Two removal rounds at most, then a final listing no matter
        # what happened above. The rounds matter when the first
        # listing failed and only a later one can name what's there;
        # the final listing is what tells the operator whether
        # anything still sits on the host after a failed rm -f.
        def rows(label: str) -> list[str] | None:
            out=listing(f"{what} {label}",[*prefix,"ps","-a","--format","{{.Names}}"],scrub=scrub)
            if out is None: return None
            return [n.strip() for n in out.splitlines() if n.strip() and wanted(n.strip())]
        reported=False
        for attempt in (1,2):
            found=rows(f"round {attempt}")
            print("teardown",what,"round",attempt,found,flush=True)
            if found is None: continue
            if not found: break
            if not reported:
                TEARDOWN.append(f"{what} left {found}"); reported=True
            for n in found:
                command(f"remove {what} {n}",[*prefix,"rm","-f",n],scrub=scrub)
        final=rows("final")
        print("teardown",what,"final",final,flush=True)
        if final: TEARDOWN.append(f"{what} still left after removal {final}")
        elif final is None: TEARDOWN.append(f"{what} final listing unavailable, so the host state is unknown")
    expected={f"farmd-condor-{n}" for n in PORTS}
    step("condor containers",lambda: clean_store("condor containers",["podman"],False,lambda n: n in expected))
    step("guest containers",lambda: clean_store("guest containers",
        ["podman","--root",D/"storage/root","--runroot",D/"storage/run"],True,lambda n: True))
    def check_scopes() -> None:
        # Every scope the run created. The SIGKILL restart and the
        # freeze restart each leave their own record behind, and
        # checking only the latest wouldn't be checking the governor.
        print("teardown scopes recorded",scopes,flush=True)
        if not scopes:
            if procs: TEARDOWN.append("no governor scope was recorded, though processes started")
            return
        t0=time.time()
        while time.time()-t0<30 and any(pathlib.Path(str(s.get("cgroup",""))).exists()
                                        for s in scopes if s.get("cgroup")): time.sleep(1)
        def observe(s: Scope, label: str) -> bool | None:
            unit=str(s.get("unit","")); cgroup=pathlib.Path(str(s.get("cgroup","")))
            r=command(f"systemctl show {unit} ({label})",
                      ["systemctl","--user","show",unit,"-p","LoadState","-p","ActiveState"],timeout=60)
            def read_events() -> str:
                try: return (cgroup/"cgroup.events").read_text()
                except FileNotFoundError: return ""  # gone between check and read is the goal
            events=guard(f"read {unit} cgroup.events ({label})",read_events,"")
            exists=guard(f"stat {unit} cgroup ({label})",cgroup.exists,None)
            # A failed show isn't an inactive scope, the same way a
            # failed listing isn't an empty one. command() already put
            # its code in TEARDOWN; None here keeps empty output from
            # passing neither-string-matched.
            shown=r.stdout if r is not None and r.returncode==0 else None
            print("teardown scope",label,unit,"pid",s.get("pid"),"cgroup exists",exists,
                  (events or "").strip(),shown.strip() if shown else shown,flush=True)
            if shown is None: return None
            return "populated 1" in (events or "") or "ActiveState=active" in shown
        for s in scopes:
            def one_scope(s: Scope = s) -> None:
                if not s.get("unit"):
                    TEARDOWN.append(f"governor scope record has no unit {s}"); return
                live=observe(s,"before")
                if live:
                    TEARDOWN.append(f"governor scope {s['unit']} (pid {s.get('pid')}) populated or active")
                    command(f"stop governor scope {s['unit']}",
                            ["systemctl","--user","stop",str(s["unit"])],timeout=60)
                    t0=time.time()
                    while time.time()-t0<30 and pathlib.Path(str(s.get("cgroup",""))).exists(): time.sleep(1)
                # The final observation happens whether or not a stop
                # was needed, so the evidence always ends with the
                # host state rather than with the attempt. Empty
                # sub-cgroups can keep a collected scope around as a
                # husk; no live work in it is the check, recorded above.
                final=observe(s,"final")
                if final: TEARDOWN.append(f"governor scope {s['unit']} (pid {s.get('pid')}) still populated or active after removal")
                elif final is None: TEARDOWN.append(f"governor scope {s['unit']} final state unknown")
            step(f"governor scope {s.get('unit')} pid {s.get('pid')}",one_scope)
    step("governor scopes",check_scopes)
    def clean_mounts() -> None:
        def read_mounts(label: str) -> list[str] | None:
            def parse() -> list[str]:
                found: list[str] = []
                for line in pathlib.Path("/proc/mounts").read_text().splitlines():
                    parts=line.split()
                    if len(parts)>=2 and (parts[1]==str(D) or parts[1].startswith(str(D)+"/")):
                        found.append(parts[1])
                return found
            return guard(f"read /proc/mounts ({label})",parse,None)
        mounts=read_mounts("before")
        print("teardown mounts under workdir before",mounts,flush=True)
        if mounts: TEARDOWN.append(f"mounts left under the workdir {mounts}")
        for m in mounts or []:
            def unmount(m: str = m) -> None:
                codes: dict[str, int | None] = {}
                for tool in ("fusermount3","fusermount"):
                    if not shutil.which(tool): continue
                    # Codes get printed by command(); only a mount no
                    # available tool could drop belongs in the list.
                    r=command(f"{tool} -u {m}",[tool,"-u",m],timeout=60,record_rc=False)
                    codes[tool]=r.returncode if r is not None else None
                    if codes[tool]==0: break
                print("teardown unmount",m,"return codes",codes,flush=True)
                if 0 not in codes.values():
                    TEARDOWN.append(f"unmount {m} failed, return codes {codes}")
            step(f"unmount {m}",unmount)
        final=read_mounts("final")
        print("teardown mounts under workdir final",final,flush=True)
        if final: TEARDOWN.append(f"mounts still left under the workdir after unmounting {final}")
        elif final is None: TEARDOWN.append("final /proc/mounts unavailable, so the mount state is unknown")
    step("mounts",clean_mounts)
    def check_ports() -> None:
        for n,p in PORTS.items():
            def one_port(n: str = n, p: int = p) -> None:
                with socket.socket() as s:
                    s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
                    try: s.bind(("127.0.0.1",p))
                    except OSError as e:
                        TEARDOWN.append(f"port {p} ({n}) still held: {e}"); return
                print("teardown port free",n,p,flush=True)
            step(f"port {p} ({n})",one_port)
    step("ports",check_ports)
    def check_pids() -> None:
        pids: dict[str, int] = {}
        for name,p in list(procs.items()):
            if guard(f"poll {name}",p.poll,"unknown") is None: pids[name]=p.pid
        # Every recorded scope PID, with the /proc race read as gone.
        # An old PID can be reused hours later, so a live one only
        # counts when its command line names this binary or workdir;
        # anything else gets printed rather than silently dropped.
        for s in scopes:
            if not s.get("pid"): continue
            pid=int(s["pid"])
            def observe_pid(pid: int = pid, s: Scope = s) -> None:
                try: status=pathlib.Path(f"/proc/{pid}/status").read_text()
                except (FileNotFoundError,ProcessLookupError,NotADirectoryError): return
                state=[l for l in status.splitlines() if l.startswith("State:")]
                if not state or "Z" in state[0]: return
                try: cmd=pathlib.Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0",b" ").decode(errors="replace")
                except (FileNotFoundError,ProcessLookupError,NotADirectoryError): return
                print("teardown scope pid live",pid,state[0],cmd[:300],flush=True)
                if str(BIN) in cmd or str(D) in cmd:
                    pids[f"governor-scope-{s.get('unit')}-{pid}"]=pid
                else:
                    print("teardown scope pid reused, not this run",pid,flush=True)
            step(f"scope pid {pid}",observe_pid)
        print("teardown pids",pids,"ports",PORTS,flush=True)
        if pids: TEARDOWN.append(f"processes left {pids}")
    step("processes",check_pids)
    def check_lock() -> None:
        lock=STATE.get("governor_lock")
        if lock is None:
            TEARDOWN.append("governor lock path wasn't recorded"); return
        lock=pathlib.Path(str(lock))
        if not lock.exists():
            print("teardown governor lock absent",lock,flush=True)
            if scopes: TEARDOWN.append(f"governor lock {lock} is absent after a governed run, so its state is unknown")
            return
        # Presence means nothing, since the governor never unlinks it;
        # the flock is the check, and it closes the preflight's loop.
        with open(lock,"r+") as f:
            try: fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB)
            except OSError as e:
                TEARDOWN.append(f"governor lock {lock} still held: {e}"); return
            fcntl.flock(f,fcntl.LOCK_UN)
        print("teardown governor lock free",lock,flush=True)
    step("governor lock",check_lock)
try:
    RESULT=main()
except BaseException as e:  # keep the real reason, preflight included
    ERROR=e
finally:
    if OWNED:
        try: teardown()
        except Exception as e: TEARDOWN.append(f"teardown itself failed: {e!r}")
    # Unconditionally, and before ERROR re-raises below. A failed run
    # is exactly when SIGKILLs, failed listings, held ports, and
    # what's still on the host matter most.
    print("TEARDOWN",TEARDOWN or "clean",flush=True)
if ERROR is not None: raise ERROR
assert not TEARDOWN,TEARDOWN
assert RESULT=="ok"
print("PROOF OK farmd",PIN,flush=True)
