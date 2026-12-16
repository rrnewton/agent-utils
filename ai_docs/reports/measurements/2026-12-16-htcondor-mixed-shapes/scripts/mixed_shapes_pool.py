#!/usr/bin/env python3
"""Disposable two-host HTCondor pool for the mixed-shapes run.

HTCondor 26.1.0 runs in Podman (host network, keep-id), and farmd jobs run
as sibling containers through a host launcher socket prototype.

  mixed_shapes_pool.py prepare-cross WORKDIR SERVER_ADDR REMOTE_ADDR
  mixed_shapes_pool.py run-node WORKDIR NAME    exec condor_master container (foreground)
  mixed_shapes_pool.py launcher WORKDIR         host launcher socket (foreground)

The mixed run exercised only those three. The loopback and client paths
came over from the earlier pool proof; they aren't evidence here and the
client still names a profile this config doesn't define.

Required environment: FARMD (the same absolute path on both hosts) and
CONDOR_IMAGE (preloaded on both, because every run is --pull=never).
MIXED_SERVER_PORT / MIXED_LOCAL_PORT / MIXED_REMOTE_PORT default below
the ephemeral range, and a port inside this host's range refuses unless
MIXED_ALLOW_EPHEMERAL_PORTS is set. prepare-cross addresses must be IPv6.

All state lives under WORKDIR (mode 700). Tokens are throwaway, mode 600,
and they never belong in a log or a commit. The job container gets no
socket; only the startd container's wrapper talks to the launcher, and
the launcher re-derives the node from the execute directory it's asked
about rather than trusting a name.
"""
import getpass, json, os, pathlib, secrets, shlex, shutil, signal, socket, subprocess, sys, threading, time
from collections.abc import Sequence
from typing import cast

Json = str | int | float | bool | None | list["Json"] | dict[str, "Json"]
Ep = tuple[str, int, str, int, str]

# The recorded run used a preloaded local image ID, a79b1aac..., with the
# daemon reporting CondorVersion 26.1.0; nothing in the evidence ties that
# ID to a published digest. For a rerun, pin by digest yourself (manifest
# and LTS pins: common/docs/farmd/HTCONDOR.md) -- this script accepts any
# CONDOR_IMAGE string and doesn't check for a digest.
IMG = os.environ.get("CONDOR_IMAGE") or sys.exit("set CONDOR_IMAGE (preloaded; pin by digest yourself, this script does not check)")
DOM, USER = "demo.invalid", getpass.getuser()
EP_LABEL = {"ep-a": "host-a", "ep-b": "host-b"}
EP_IFACES: dict[str, str] = {}
BIN = pathlib.Path(os.environ.get("FARMD") or sys.exit("set FARMD to the farmd binary, same path on both hosts"))
SERVER_PORT = int(os.environ.get("MIXED_SERVER_PORT", "19618"))
LOCAL_PORT = int(os.environ.get("MIXED_LOCAL_PORT", "19620"))
REMOTE_PORT = int(os.environ.get("MIXED_REMOTE_PORT", "19621"))
try:  # The recorded run's shared port sat inside this range; see REPORT.md.
    _lo, _hi = (int(x) for x in pathlib.Path("/proc/sys/net/ipv4/ip_local_port_range").read_text().split())
    for _p in (SERVER_PORT, LOCAL_PORT, REMOTE_PORT):
        if _lo <= _p <= _hi and not os.environ.get("MIXED_ALLOW_EPHEMERAL_PORTS"):
            sys.exit(f"port {_p} is in the ephemeral range {_lo}-{_hi}; pick below it, or set MIXED_ALLOW_EPHEMERAL_PORTS=1")
except OSError:
    pass
D = pathlib.Path(sys.argv[2]).resolve()
EPS: list[Ep] = [  # name, port, warm, cache_bytes, tier
    ("cold1", LOCAL_PORT, "false", 0, "internal"),
    ("warm1", REMOTE_PORT, "true", 10737418240, "internal"),
    ("ext1", REMOTE_PORT + 1, "true", 107374182400, "approved-only"),
]
if os.environ.get("MIXED_FLIP"):
    EPS[0] = ("cold1", LOCAL_PORT, "true", 10737418240, "internal")
    EPS[1] = ("warm1", REMOTE_PORT, "false", 0, "internal")

def run(args: Sequence[str | pathlib.Path], check: bool = True, timeout: float | None = None, env: dict[str, str] | None = None, scrub_containers: bool = False) -> subprocess.CompletedProcess[str]:
    e = {**os.environ, "TMPDIR": str(D / "tmp")}
    if scrub_containers: e = {k: v for k, v in e.items() if not k.startswith("CONTAINERS_")}
    if env: e.update(env)
    r = subprocess.run([str(a) for a in args], env=e, capture_output=True, text=True, timeout=timeout)
    if check and r.returncode:
        out = "<redacted>" if "condor_token_create" in str(args) else r.stdout
        raise RuntimeError(f"{args} rc={r.returncode}\n{out}\n{r.stderr}")
    return r

def pod(cfg: pathlib.Path | None = None, extra: Sequence[str] = ()) -> list[str]:
    a = ["podman", "run", "--rm", "--pull=never", "--network=host", "--userns=keep-id",
         "--user", f"{os.getuid()}:{os.getgid()}",
         "-v", f"{D}:{D}", "-e", f"HOME={pathlib.Path.home()}", "-e", f"USER={USER}",
         "-e", f"TMPDIR={D}/tmp"]
    if cfg: a += ["-e", f"CONDOR_CONFIG={cfg}"]
    return a + list(extra) + ["--entrypoint", "/bin/bash", IMG, "-c"]

def tool(name: str, cfg: pathlib.Path, *args: str) -> subprocess.CompletedProcess[str]:
    cmd = shlex.join([f"/usr/bin/{name}"] + [str(a) for a in args])
    return run(pod(cfg) + [f"exec {cmd}"])

def guest_image() -> str:
    ctx = D / "ctx"; ctx.mkdir(parents=True, exist_ok=True)
    (D / "guest.c").write_text(r"""
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <net/if.h>
#include <stdlib.h>
#include <time.h>
#include <pthread.h>
static double now(void){struct timespec t;clock_gettime(CLOCK_REALTIME,&t);return t.tv_sec+t.tv_nsec/1e9;}
static volatile double sink;
static double burn_until;
static void* burn(void*x){double a=1.000001; while(now()<burn_until){for(int i=0;i<200000;i++) a=a*1.0000001+0.0000001; if(a>1e100)a=1.0;} sink=a; return 0;}
static long slurp_long(const char*path,const char*key){FILE*f=fopen(path,"r"); if(!f)return -1; char l[128]; long v=-1; size_t k=strlen(key); while(fgets(l,128,f)){if(!strncmp(l,key,k)){v=atol(l+k);break;}} fclose(f); return v;}
int main(int argc,char**argv) {
    double start=now(); int secs=argc>1?atoi(argv[1]):10;
    char host[128]="", ifs[256]="", mem[64]="", cpu[64]="";
    gethostname(host,sizeof host);
    struct if_nameindex *ix=if_nameindex();
    if(ix) for(int i=0;ix[i].if_index;i++){strcat(ifs,ix[i].if_name);strcat(ifs,",");}
    FILE*f=fopen("/sys/fs/cgroup/memory.max","r"); if(f){fgets(mem,64,f);fclose(f);}
    f=fopen("/sys/fs/cgroup/cpu.max","r"); if(f){fgets(cpu,64,f);fclose(f);}
    mem[strcspn(mem,"\n")]=0; cpu[strcspn(cpu,"\n")]=0;
    long memb=atol(mem), quota=atol(cpu); char*sp=strchr(cpu,' '); long period=sp?atol(sp+1):100000;
    long alloc=memb/4; char*buf=malloc(alloc);
    if(buf) for(long i=0;i<alloc;i+=4096) buf[i]=1;
    int threads=(int)((quota+period-1)/period); if(threads<1)threads=1; if(threads>8)threads=8;
    double burn_secs=secs<10?secs:10; burn_until=now()+burn_secs;
    pthread_t th[8]; for(int i=0;i<threads;i++) pthread_create(&th[i],0,burn,0);
    for(int i=0;i<threads;i++) pthread_join(th[i],0);
    long usage=slurp_long("/sys/fs/cgroup/cpu.stat","usage_usec ");
    long throttled=slurp_long("/sys/fs/cgroup/cpu.stat","throttled_usec ");
    long memcur=slurp_long("/sys/fs/cgroup/memory.current","");
    if(buf) sink+=buf[alloc-4096];
    double rest=start+secs-now(); if(rest>0){struct timespec t={(time_t)rest,(long)((rest-(time_t)rest)*1e9)}; nanosleep(&t,0);}
    f=fopen("/work/out.txt","w");
    fprintf(f,"guest host=%s uid=%d ifs=%s secs=%d start=%.3f end=%.3f memory.max=%s cpu.max=%s alloc=%ld memory.current=%ld threads=%d burn_secs=%.1f cpu_usage_usec=%ld cpu_throttled_usec=%ld socket=%d\n",
      host,getuid(),ifs,secs,start,now(),mem,cpu,alloc,memcur,threads,burn_secs,usage,throttled,access("/run/podman",F_OK)==0);
    fclose(f); puts("guest-log"); return 0;
}
""")
    run(["cc", "-O2", "-pthread", "-o", ctx / "guest", D / "guest.c"])
    for w in run(["ldd", ctx / "guest"]).stdout.split():
        if w.startswith("/"):
            dst = ctx / w.lstrip("/"); dst.parent.mkdir(parents=True, exist_ok=True); shutil.copy(w, dst)
    (ctx / "Containerfile").write_text("FROM scratch\nCOPY . /\n")
    storage = D / "storage"
    p: list[str | pathlib.Path] = ["podman", "--root", storage / "root", "--runroot", storage / "run"]
    run([*p, "build", "-q", "-t", "localhost/condor-mixed-guest", ctx], scrub_containers=True)
    dig = run([*p, "image", "inspect", "localhost/condor-mixed-guest", "--format", "{{.Digest}}"], scrub_containers=True).stdout.strip()
    return f"localhost/condor-mixed-guest@{dig}"

def node(name: str, daemons: str, server: str, extra: str = "", ipv6: bool = False, iface: str = "127.0.0.1") -> pathlib.Path:
    p = D / name
    for d in ["run/condor", "log/condor", "lock/condor", "lib/condor/spool",
              "lib/condor/execute", "passwords.d", "tokens.d"]:
        (p / d).mkdir(parents=True, exist_ok=True)
    eps = " ".join(f"{n}@{DOM}" for n, *_ in EPS)
    # Auth shape: family and match holes carry
    # daemon traffic, so DAEMON/ADMINISTRATOR stay undefined (=deny token
    # holders); COLLECTOR_REQUIREMENTS binds each keyless EP token to its
    # own ad names. The colocated server (family or its one scoped token)
    # is a single trust boundary and stays name-unrestricted. Legacy
    # broad config only under MIXED_LEGACY_AUTH. condor@password
    # stays in ALLOW_CLIENT only: pool12 showed a signing-key holder
    # presents that identity TO its clients, who otherwise refuse it.
    if os.environ.get("MIXED_LEGACY_AUTH"):
        auth = f"""ALLOW_READ = *@{DOM}
ALLOW_CLIENT = *@{DOM} condor@password
ALLOW_WRITE = {USER}@{DOM} condor@{DOM}
ALLOW_DAEMON = condor@{DOM} {eps} condor@password
ALLOW_NEGOTIATOR = condor@{DOM} condor@password
ALLOW_ADMINISTRATOR = condor@{DOM} condor@password
ALLOW_ADVERTISE_STARTD = {eps} condor@{DOM}
ALLOW_ADVERTISE_MASTER = {eps} condor@{DOM}
ALLOW_ADVERTISE_SCHEDD = condor@{DOM}"""
    else:
        auth = f"""SEC_DEFAULT_SESSION_DURATION = 3600
SEC_ENABLE_MATCH_PASSWORD_AUTHENTICATION = True
SEC_ENABLE_REMOTE_ADMINISTRATION = False
SEC_ENABLE_TOKEN_REQUEST = False
SEC_ENABLE_TOKEN_FETCH = False
SEC_ACCEPT_CAPABILITY_TOKENS = False
COLLECTOR_DEBUG = D_ALWAYS D_ERROR D_STATUS D_MACHINE
ALLOW_READ = {USER}@{DOM} condor@{DOM} {eps}
ALLOW_CLIENT = {USER}@{DOM} condor@{DOM} {eps} condor@password
ALLOW_WRITE = {USER}@{DOM}
ALLOW_NEGOTIATOR = condor@{DOM}
ALLOW_ADVERTISE_STARTD = {eps}
ALLOW_ADVERTISE_MASTER = {eps} condor@{DOM}
ALLOW_ADVERTISE_SCHEDD = condor@{DOM}"""
        if "COLLECTOR" in daemons:
            dot = "[.]"  # pool20: \\. in config never matches live, though classad_eval says true
            clauses = " || ".join(
                f'(TARGET.AuthenticatedIdentity == "{n}@{DOM}" && regexp("^(slot[0-9]+(_[0-9]+)?@)?{n}{dot}{DOM.replace(".", dot)}(@.*)?$", TARGET.Name))'
                for n, *_ in EPS)
            auth += "\nCOLLECTOR_REQUIREMENTS = " + os.environ["MIXED_COLLECTOR_REQ"] if os.environ.get("MIXED_COLLECTOR_REQ") else f"""
COLLECTOR_REQUIREMENTS = (TARGET.AuthenticatedIdentity is undefined) || (TARGET.AuthenticatedIdentity == "condor@family") || (TARGET.AuthenticatedIdentity == "condor@{DOM}") || {clauses}"""
    (p / "condor_config").write_text(f"""
RELEASE_DIR = /usr
LOCAL_DIR = {p}
LOCAL_CONFIG_FILE = {p}/none.local
REQUIRE_LOCAL_CONFIG_FILE = false
LOCAL_CONFIG_DIR =
RUN = $(LOCAL_DIR)/run/condor
LOG = $(LOCAL_DIR)/log/condor
LOCK = $(LOCAL_DIR)/lock/condor
SPOOL = $(LOCAL_DIR)/lib/condor/spool
EXECUTE = $(LOCAL_DIR)/lib/condor/execute
ETC = /etc/condor
BIN = /usr/bin
LIB = /usr/lib64/condor
SBIN = /usr/sbin
LIBEXEC = /usr/libexec/condor
SHARE = /usr/share/condor
SEC_PASSWORD_DIRECTORY = $(LOCAL_DIR)/passwords.d
SEC_TOKEN_SYSTEM_DIRECTORY = $(LOCAL_DIR)/tokens.d
SEC_TOKEN_DIRECTORY = $(LOCAL_DIR)/tokens.d
DAEMON_LIST = {daemons}
FULL_HOSTNAME = {name}.{DOM}
HOSTNAME = {name}
HOST_ALIAS = {name}.{DOM}
MASTER_NAME = {name}.{DOM}
SCHEDD_NAME = {name}.{DOM}
STARTD_NAME = {name}.{DOM}
SEC_USE_FAMILY_SESSION = True
CONDOR_HOST = {server}
COLLECTOR_HOST = {f"[{server}]" if ipv6 else server}:{SERVER_PORT}
COLLECTOR_PORT = {SERVER_PORT}
COLLECTOR_NAME = farmd-condor-mixed
USE_SHARED_PORT = True
BIND_ALL_INTERFACES = False
NETWORK_INTERFACE = {iface}
ENABLE_IPV6 = {ipv6}
ENABLE_IPV4 = {not ipv6}
UID_DOMAIN = {DOM}
TRUST_DOMAIN = {DOM}
FILESYSTEM_DOMAIN = {DOM}
TRUST_UID_DOMAIN = True
SEC_DEFAULT_AUTHENTICATION = REQUIRED
SEC_DEFAULT_ENCRYPTION = REQUIRED
SEC_DEFAULT_INTEGRITY = REQUIRED
SEC_DEFAULT_AUTHENTICATION_METHODS = IDTOKENS
{auth}
NUM_CPUS = 8
MEMORY = 16384
SLOT_TYPE_1 = cpus=8, memory=16384
SLOT_TYPE_1_PARTITIONABLE = True
NUM_SLOTS_TYPE_1 = 1
START = True
SUSPEND = False
PREEMPT = False
KILL = False
CONTINUE = True
WANT_SUSPEND = False
WANT_VACATE = False
BASE_CGROUP =
CGROUP_MEMORY_LIMIT_POLICY = none
STARTER_ALLOW_RUNAS_OWNER = True
UPDATE_INTERVAL = 5
MASTER_UPDATE_INTERVAL = 5
POLLING_INTERVAL = 1
NEGOTIATOR_INTERVAL = 5
NEGOTIATOR_CYCLE_DELAY = 1
NEGOTIATOR_MIN_INTERVAL = 1
CLAIM_PARTITIONABLE_LEFTOVERS = True
SCHEDD_INTERVAL = 5
CCB_HEARTBEAT_INTERVAL = 30
MAX_JOB_RETIREMENT_TIME = 60
{extra}
""")
    return p

def token(cfg: pathlib.Path, identity: str, authz: Sequence[str] = ()) -> str:
    args = ["-identity", identity, "-lifetime", "7200"]
    for z in authz: args += ["-authz", z]
    return tool("condor_token_create", cfg, *args).stdout.strip()

def put(p: pathlib.Path, tok: str) -> None:
    f = p / "tokens.d/tok"; f.write_text(tok + "\n"); f.chmod(0o600)

def prepare(server: str = "127.0.0.1", ipv6: bool = False, server_iface: str = "127.0.0.1", ep_iface: str | None = None, eps: list[Ep] | None = None) -> None:
    global EPS
    if eps: EPS = eps
    D.mkdir(parents=True, exist_ok=True); D.chmod(0o700); (D / "tmp").mkdir(exist_ok=True)
    image = guest_image(); print("guest", image, flush=True)
    if os.environ.get("MIXED_VETO"): (D / "veto").write_text("veto\n")
    wrapper = D / "launcher-wrapper.py"
    wrapper.write_text("#!/usr/bin/python3\n"
        "import json, os, socket, sys\n"
        "def probe():\n"  # counts/names only, never secret values
        "    pids=readable=family=0; condor=[]\n"
        "    for n in os.listdir('/proc'):\n"
        "        if not n.isdigit(): continue\n"
        "        pids+=1\n"
        "        try: env=open(f'/proc/{n}/environ','rb').read()\n"
        "        except OSError: env=b''\n"
        "        readable+=bool(env); family+=b'CONDOR_PRIVATE_INHERIT=' in env or b'FamilySession' in env\n"
        "        try: cmd=open(f'/proc/{n}/cmdline','rb').read().split(bytes([0]))[0].decode(errors='replace')\n"
        "        except OSError: cmd=''\n"
        "        if 'condor_' in cmd: condor.append(os.path.basename(cmd))\n"
        "    return {'pids':pids,'environ_readable':readable,'family_hits':family,'condor':sorted(condor)}\n"
        f"s = socket.socket(socket.AF_UNIX); s.settimeout(900); s.connect({str(D / 'launcher.sock')!r})\n"
        "s.sendall((json.dumps({'cwd': os.getcwd(), 'wrapper_proc': probe()}) + chr(10)).encode()); s.shutdown(socket.SHUT_WR)\n"
        "r = json.loads(s.recv(65536)); sys.stdout.write(r.get('out', '')); sys.stderr.write(r.get('err', ''))\n"
        "sys.exit(r['rc'])\n")
    wrapper.chmod(0o755)
    nodes = {}
    nodes["server"] = node("server", "MASTER, COLLECTOR, NEGOTIATOR, SCHEDD", server,
                           extra=f"SHARED_PORT_PORT={SERVER_PORT}\n", ipv6=ipv6, iface=server_iface)
    for name, port, warm, cache, tier in EPS:
        worker = D / f"{name}-worker.json"
        worker.write_text(json.dumps({
            "state_dir": str(D / f"{name}-wstate"), "slots": 8, "cpus": 8,
            "memory_bytes": 17179869184, "disk_bytes": 20000000000,
            "labels": ["linux", f"tier-{tier}", EP_LABEL.get(name, f"host-{name}")],
            "profiles": {pname: {"argv": ["/guest", str(secs)], "classes": ["ci"],
                "executor": {"kind": "podman", "image": image, "pids": 32,
                             "storage_root": str(D / "storage")}}
                for pname, secs in (("long", 170), ("medium", 70), ("quick", 8))}}))
        attrs = run([BIN, "htcondor", "attrs", "--config", worker, "--node", name]).stdout
        ccb = f"[{server}]:{SERVER_PORT}" if ipv6 else f"{server}:{SERVER_PORT}"
        extra = (attrs + f"USER_JOB_WRAPPER = {wrapper}\nSHARED_PORT_PORT={port}\n"
                 f"CCB_ADDRESS={ccb}\nPRIVATE_NETWORK_NAME={name}-private\n"
                 f"FarmWarm={warm}\nFarmCacheBytes={cache}\nFarmDataTier=\"{tier}\"\n"
                 "STARTD_ATTRS = FarmNode FarmProfiles FarmLabels FarmWarm FarmCacheBytes FarmDataTier\n")
        nodes[name] = node(name, "MASTER, STARTD", server, extra=extra, ipv6=ipv6,
                           iface=EP_IFACES.get(name, ep_iface or server_iface))
    nodes["usr"] = node("usr", "MASTER", server, ipv6=ipv6, iface=server_iface)
    key = nodes["server"] / "passwords.d/POOL"
    key.write_text(secrets.token_urlsafe(48)); key.chmod(0o600)
    scfg = nodes["server"] / "condor_config"
    put(nodes["server"], token(scfg, f"condor@{DOM}") if os.environ.get("MIXED_LEGACY_AUTH")
        else token(scfg, f"condor@{DOM}", ("ADVERTISE_SCHEDD", "ADVERTISE_MASTER", "NEGOTIATOR", "READ", "CLIENT")))
    for name, *_ in EPS:  # keyless EPs: advertise+read only
        put(nodes[name], token(scfg, f"{name}@{DOM}", ("ADVERTISE_STARTD", "ADVERTISE_MASTER", "CLIENT")))
        assert not list((nodes[name] / "passwords.d").iterdir())
    put(nodes["usr"], token(scfg, f"{USER}@{DOM}", ("WRITE", "CLIENT")))
    # Condor tool shims: farmd calls these; each runs the real tool in Podman.
    shims = D / "bin"; shims.mkdir(exist_ok=True)
    for t in ["condor_submit", "condor_q", "condor_rm", "condor_status", "condor_history"]:
        f = shims / t
        cenv = "".join(f"export {k}={v}\n" for k, v in os.environ.items() if k.startswith("CONTAINERS_"))
        f.write_text(f"""#!/bin/sh
{cenv}W="$PWD"; case "$W" in {D}|{D}/*) ;; *) W={D};; esac
exec podman run --rm --pull=never --network=host --userns=keep-id --user {os.getuid()}:{os.getgid()} \\
  -v {D}:{D} -w "$W" -e HOME={pathlib.Path.home()} -e USER={USER} -e TMPDIR={D}/tmp \\
  -e CONDOR_CONFIG="$CONDOR_CONFIG" --entrypoint /usr/bin/{t} {IMG} "$@"
""")
        f.chmod(0o755)
    (D / "backend.json").write_text(json.dumps({
        "backend": "htcondor", "state_dir": str(D / "state"), "submitter": "me",
        "condor_config": str(nodes["usr"] / "condor_config"), "condor_bin_dir": str(shims),
        "schedd": None, "inventory": [n for n, *_ in EPS],
        "upload_quota_bytes": 1048576, "upload_quota_files": 8, "command_timeout_secs": 120}))
    (D / "eps.json").write_text(json.dumps(EPS))
    print("prepared", D, [n for n, *_ in EPS], flush=True)

def launcher() -> None:
    eps = json.loads((D / "eps.json").read_text())
    roots = {str((D / n / "lib/condor/execute").resolve()): n for n, *_ in eps}
    sock = D / "launcher.sock"; sock.unlink(missing_ok=True)
    s = socket.socket(socket.AF_UNIX); s.bind(str(sock)); s.listen(8)
    # Container user is keep-id operator, so mode 600 suffices; 700 parent too.
    sock.chmod(0o600); print("launcher up", sock, roots, flush=True)
    def handle(c: socket.socket) -> None:
        try:
            req = json.loads(c.recv(65536)); cwd = str(pathlib.Path(req["cwd"]).resolve())
            node_name = next((n for r, n in roots.items() if cwd == r or cwd.startswith(r + "/")), None)
            if not node_name:
                c.sendall(json.dumps({"rc": 97, "err": f"launcher: cwd {cwd} outside any execute root"}).encode()); return
            print(f"launcher: {node_name} cwd={cwd} wrapper_proc={req.get('wrapper_proc')}", flush=True)
            env = {k: v for k, v in os.environ.items() if not k.startswith("CONTAINERS_")}
            env["TMPDIR"] = str(D / "tmp")
            r = subprocess.run([str(BIN), "htcondor", "wrapper", "--config",
                                str(D / f"{node_name}-worker.json"), "--node", node_name],
                               cwd=cwd, capture_output=True, text=True, timeout=600, env=env)
            res = pathlib.Path(cwd, "farmd-result.json")
            print(f"launcher: {node_name} rc={r.returncode} files={sorted(os.listdir(cwd))} result={res.read_text()[:800] if res.exists() else '-'} {r.stdout[-500:]} {r.stderr[-500:]}", flush=True)
            c.sendall(json.dumps({"rc": r.returncode, "out": r.stdout[-8000:], "err": r.stderr[-8000:]}).encode())
        except Exception as e:
            try: c.sendall(json.dumps({"rc": 97, "err": f"launcher: {e}"}).encode())
            except Exception: pass
        finally: c.close()
    while True:
        c, _ = s.accept(); threading.Thread(target=handle, args=(c,), daemon=True).start()

def start_node(name: str) -> subprocess.Popen[bytes]:
    cfg = D / name / "condor_config"
    cmd = pod(cfg, ["--name", f"condormixed-{D.name}-{name}"]) + ["exec /usr/sbin/condor_master -f"]
    print("starting", name, shlex.join(cmd), flush=True)
    return subprocess.Popen(cmd, stdout=open(D / f"{name}.out", "wb"),
                            stderr=subprocess.STDOUT, start_new_session=True)

def farmd(*args: str | pathlib.Path, check: bool = True) -> subprocess.CompletedProcess[str]:
    r = run([BIN, *args, "--backend-config", D / "backend.json"], check=check, timeout=300)
    return r

def spoof_test() -> None:
    """COLLECTOR_REQUIREMENTS negative control: first EP's token replays
    its own slot ad under another node's Name; the ad must not appear."""
    name = json.loads((D / "eps.json").read_text())[0][0] if (D / "eps.json").exists() else EPS[0][0]
    # In cross, eps.json = [warm1]; loopback prepare writes all three.
    st = run([D / "bin/condor_status", "-long"], check=False,
             env={"CONDOR_CONFIG": str(D / "usr/condor_config")})
    import re
    block = next((b for b in st.stdout.split("\n\n") if f'Name = "slot1@{name}.' in b), "")
    if not block:
        print("SPOOF SKIP no slot1 ad for", name, st.stdout[:500], st.stderr); return
    spoof = re.sub(r'Name = "[^"]+"', 'Name = "slot1@cold999.demo.invalid@spoof"', block)
    (D / "spoof.ad").write_text(spoof + "\n")
    cfg = D / name / "condor_config"
    r = run(pod(cfg) + [f"exec /usr/sbin/condor_advertise -tcp UPDATE_STARTD_AD {D}/spoof.ad"], check=False)
    time.sleep(2)
    q = run([D / "bin/condor_status", "-af", "Name", "AuthenticatedIdentity"], check=False,
            env={"CONDOR_CONFIG": str(D / "usr/condor_config")})
    print(f"SPOOF advertise as {name} -> cold999 rc={r.returncode} {r.stdout} {r.stderr}")
    print("SPOOF ads after:\n" + q.stdout + q.stderr)
    print("SPOOF RESULT", "INVALID" if r.returncode == 127 else "REJECTED" if "cold999" not in q.stdout else "ACCEPTED-BAD")


def client(want_eps: int, key: str = "demo-1", require: Sequence[str] = ("linux", "tier-internal")) -> str:
    deadline = time.time() + int(os.environ.get("MIXED_AD_DEADLINE", "90"))
    while True:
        r = farmd("queue", check=False)
        workers = []
        if r.returncode == 0:
            try: workers = json.loads(r.stdout).get("workers", [])
            except Exception: pass
        names = sorted(w.get("id") or w.get("node") or str(w)[:60] for w in workers)
        print(f"queue workers={names}", flush=True)
        if len(workers) >= want_eps:
            print(r.stdout); break
        if time.time() > deadline: raise RuntimeError(f"ads {len(workers)}/{want_eps}: {r.stdout} {r.stderr}")
        time.sleep(3)
    # Schedd ad name, not an assumption.
    st = run([D / "bin/condor_status", "-schedd", "-af", "Name"], check=False,
             env={"CONDOR_CONFIG": str(D / "usr/condor_config")})
    print("schedd ads:", st.stdout, st.stderr, flush=True)
    if st.stdout.split():
        cfg = json.loads((D / "backend.json").read_text()); cfg["schedd"] = st.stdout.split()[0]
        (D / "backend.json").write_text(json.dumps(cfg))
    for kind in ["-slot", "-startd", "-master", "-schedd"]:
        st = run([D / "bin/condor_status", kind, "-af", "Name", "AuthenticatedIdentity", "AuthenticationMethod", "MyAddress"],
                 check=False, env={"CONDOR_CONFIG": str(D / "usr/condor_config")})
        print(f"ads {kind}:\n{st.stdout}{st.stderr}", flush=True)
    args = ["submit", "--idempotency-key", key, "--profile", "boxed", "--class", "ci",
            "--cpu-millicores", "1500", "--memory-bytes", "536870912", "--output", "out.txt"]
    for q in require: args += ["--require", q]
    job = json.loads(farmd(*args).stdout); print(json.dumps(job, indent=1))
    jid = job["job"]["id"]
    sub = list((D / "state/spool").rglob("job.sub"))
    if sub: print("job.sub:\n" + sub[0].read_text())
    done = json.loads(farmd("wait", "--job", jid, "--timeout-ms", "240000").stdout)
    print(json.dumps(done, indent=1))
    assert done["job"]["state"] == "succeeded", done
    out = D / "collected"
    print(farmd("collect", "--job", jid, "--out", out).stdout)
    print("out.txt:", (out / "out.txt").read_text())
    print("job.log:", (out / "job.log").read_text())
    print("WORKER:", done["job"]["attempts"][-1]["worker"], "job", jid)
    if not os.environ.get("MIXED_NO_SPOOF"): spoof_test()
    return cast(str, done["job"]["attempts"][-1]["worker"])

if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "launcher": launcher()
    elif cmd == "run-node":
        p = start_node(sys.argv[3]); sys.exit(p.wait())
    elif cmd == "client": client(int(sys.argv[3]), key=sys.argv[4] if len(sys.argv) > 4 else "demo-1")
    elif cmd == "loopback":
        prepare()
        procs = {}
        try:
            procs["launcher"] = subprocess.Popen([sys.executable, __file__, "launcher", str(D)],
                stdout=open(D / "launcher.log", "wb"), stderr=subprocess.STDOUT, start_new_session=True)
            procs["server"] = start_node("server"); time.sleep(3)
            for n, *_ in EPS: procs[n] = start_node(n)
            w = client(3)
            print(f"RESULT loopback worker={w} (warm1 expected: warm+internal; ext1 warmest but tier-approved-only, cold1 cold)")
        finally:
            for n, p in procs.items():
                if p.poll() is None:
                    try: os.killpg(p.pid, signal.SIGTERM)
                    except ProcessLookupError: pass
            for p in procs.values():
                try: p.wait(timeout=20)
                except subprocess.TimeoutExpired: os.killpg(p.pid, signal.SIGKILL); p.wait()
            run(["podman", "ps", "-a", "--filter", f"name=condormixed-{D.name}", "--format", "{{.Names}} {{.Status}}"], check=False)
    elif cmd == "prepare-cross":
        # Server and ep-a on host-a; ep-b (warm) on host-b. Addresses are
        # the ones the daemons advertise. They must be IPv6: ipv6=True is
        # hardcoded here, and an IPv4 attempt fails confusingly.
        EP_IFACES.update({"ep-a": sys.argv[3], "ep-b": sys.argv[4]})
        prepare(server=sys.argv[3], ipv6=True, server_iface=sys.argv[3],
                eps=[("ep-a", LOCAL_PORT, "false", 0, "internal"),
                     ("ep-b", REMOTE_PORT, "true", 10737418240, "internal")])
    else: raise SystemExit(cmd)
