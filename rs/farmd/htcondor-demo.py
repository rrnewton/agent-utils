#!/usr/bin/env python3
"""One real container job through HTCondor, WAN-shaped on loopback.

Central manager, access point, and execute box are separate nodes with
separate state and IDTOKENS (authentication, encryption, and integrity
required); the execute box is keyless, holding only an advertise+read
token, never POOL and never DAEMON scope. The job goes through the
exact farmd client CLI -- submit, queue, wait, collect -- and runs in
one digest-pinned sibling Podman container via USER_JOB_WRAPPER. That
is the production shape with the network collapsed to loopback: a real
NAT execute box (CCB, a reachable access point) is still a gate, see
common/docs/farmd/HTCONDOR.md.

  htcondor-demo.py FARMD_BINARY WORK_DIR HTCondor_ROOT

HTCondor_ROOT holds usr/{bin,sbin,lib64,libexec,share} and etc/condor
(an upstream tarball, unpacked). Needs rootless podman and cc; builds
a scratch guest image locally and pulls nothing. All state, keys, and
tokens are throwaway, under WORK_DIR; the pool is stopped on exit.
"""

import getpass
import json
import os
import pathlib
import secrets
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import time

BIN, D, ROOT = (pathlib.Path(a).resolve() for a in sys.argv[1:4])
B, S, DOM, USER = ROOT / "usr/bin", ROOT / "usr/sbin", "demo.invalid", getpass.getuser()


def run(args: list[object], cfg: pathlib.Path | None = None, check: bool = True,
        timeout: float | None = None) -> subprocess.CompletedProcess[str]:
    env = {**os.environ, "TMPDIR": str(D)}
    env.pop("CONTAINERS_STORAGE_CONF", None)
    env.pop("CONTAINERS_CONF_OVERRIDE", None)
    if cfg:
        env["CONDOR_CONFIG"] = str(cfg)
    r = subprocess.run([str(a) for a in args], env=env, capture_output=True, text=True,
                       timeout=timeout)
    if check and r.returncode:
        # A failing token create must never echo token material.
        out = "<redacted>" if "condor_token_create" in str(args[0]) else r.stdout
        raise RuntimeError(f"{args} rc={r.returncode}\n{out}\n{r.stderr}")
    return r


def job_record(reply: dict[str, object]) -> dict[str, object]:
    job = reply["job"]
    if not isinstance(job, dict):
        raise RuntimeError(f"farmd reply carries no job record: {reply}")
    return {str(k): v for k, v in job.items()}


def guest_image() -> str:
    """Scratch image: a guest that reports its own containment."""
    ctx = D / "ctx"
    ctx.mkdir(parents=True, exist_ok=True)
    (D / "guest.c").write_text(r"""
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <net/if.h>
int main(void) {
    char host[128] = "", ifs[256] = "", mem[64] = "", cpu[64] = "";
    gethostname(host, sizeof host);
    struct if_nameindex *ix = if_nameindex();
    if (ix) for (int i = 0; ix[i].if_index; i++) { strcat(ifs, ix[i].if_name); strcat(ifs, ","); }
    FILE *f = fopen("/sys/fs/cgroup/memory.max", "r"); if (f) { fgets(mem, 64, f); fclose(f); }
    f = fopen("/sys/fs/cgroup/cpu.max", "r"); if (f) { fgets(cpu, 64, f); fclose(f); }
    mem[strcspn(mem, "\n")] = 0; cpu[strcspn(cpu, "\n")] = 0;
    f = fopen("/work/out.txt", "w");
    fprintf(f, "container host=%s uid=%d ifs=%s memory.max=%s cpu.max=%s socket=%d\n",
            host, getuid(), ifs, mem, cpu, access("/run/podman", F_OK) == 0);
    fclose(f); puts("guest-log"); return 0;
}
""")
    run(["cc", "-O2", "-o", ctx / "guest", D / "guest.c"])
    for word in run(["ldd", ctx / "guest"]).stdout.split():
        if word.startswith("/"):
            dst = ctx / word.lstrip("/")
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(word, dst)
    (ctx / "Containerfile").write_text("FROM scratch\nCOPY . /\n")
    storage = D / "storage"
    pod = ["podman", "--root", storage / "root", "--runroot", storage / "run"]
    run([*pod, "build", "-q", "-t", "localhost/farmd-demo", ctx])
    digest = run([*pod, "image", "inspect", "localhost/farmd-demo",
                  "--format", "{{.Digest}}"]).stdout.strip()
    assert digest.startswith("sha256:"), digest
    return f"localhost/farmd-demo@{digest}"


def node(name: str, daemons: str, port: int, extra: str = "") -> pathlib.Path:
    p = D / name
    for d in ["run/condor", "log/condor", "lock/condor", "lib/condor/spool",
              "lib/condor/execute", "passwords.d", "tokens.d"]:
        (p / d).mkdir(parents=True, exist_ok=True)
    host = f"{name}.{DOM}"
    (p / "condor_config").write_text(f"""
RELEASE_DIR = {ROOT}/usr
LOCAL_DIR = {p}
LOCAL_CONFIG_FILE = {p}/none.local
REQUIRE_LOCAL_CONFIG_FILE = false
LOCAL_CONFIG_DIR =
RUN = $(LOCAL_DIR)/run/condor
LOG = $(LOCAL_DIR)/log/condor
LOCK = $(LOCAL_DIR)/lock/condor
SPOOL = $(LOCAL_DIR)/lib/condor/spool
EXECUTE = $(LOCAL_DIR)/lib/condor/execute
ETC = {ROOT}/etc/condor
BIN = $(RELEASE_DIR)/bin
LIB = $(RELEASE_DIR)/lib64/condor
INCLUDE = $(RELEASE_DIR)/include/condor
SBIN = $(RELEASE_DIR)/sbin
LIBEXEC = $(RELEASE_DIR)/libexec/condor
SHARE = $(RELEASE_DIR)/share/condor
SEC_PASSWORD_DIRECTORY = $(LOCAL_DIR)/passwords.d
SEC_TOKEN_SYSTEM_DIRECTORY = $(LOCAL_DIR)/tokens.d
SEC_TOKEN_DIRECTORY = $(LOCAL_DIR)/tokens.d
DAEMON_LIST = {daemons}
FULL_HOSTNAME = {host}
HOSTNAME = {name}
HOST_ALIAS = {host}
MASTER_NAME = {host}
SCHEDD_NAME = {host}
STARTD_NAME = {host}
SEC_USE_FAMILY_SESSION = False
CONDOR_HOST = 127.0.0.1
COLLECTOR_HOST = 127.0.0.1:{port}
COLLECTOR_PORT = {port}
COLLECTOR_NAME = farmd-demo
USE_SHARED_PORT = False
BIND_ALL_INTERFACES = False
NETWORK_INTERFACE = 127.0.0.1
ENABLE_IPV6 = False
UID_DOMAIN = {DOM}
TRUST_DOMAIN = {DOM}
FILESYSTEM_DOMAIN = {DOM}
TRUST_UID_DOMAIN = True
SEC_DEFAULT_AUTHENTICATION = REQUIRED
SEC_DEFAULT_ENCRYPTION = REQUIRED
SEC_DEFAULT_INTEGRITY = REQUIRED
SEC_DEFAULT_AUTHENTICATION_METHODS = IDTOKENS
ALLOW_READ = *@{DOM}
ALLOW_CLIENT = *@{DOM} condor@password
ALLOW_WRITE = {USER}@{DOM} condor@{DOM}
ALLOW_DAEMON = condor@{DOM} ap@{DOM} ep1@{DOM} condor@password
ALLOW_NEGOTIATOR = condor@{DOM} condor@password
ALLOW_ADMINISTRATOR = condor@{DOM} condor@password
ALLOW_ADVERTISE_STARTD = ep1@{DOM} condor@{DOM}
ALLOW_ADVERTISE_MASTER = ep1@{DOM} ap@{DOM} condor@{DOM}
ALLOW_ADVERTISE_SCHEDD = ap@{DOM} condor@{DOM}
NUM_CPUS = 4
MEMORY = 8192
SLOT_TYPE_1 = cpus=4, memory=8192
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
SCHEDD_INTERVAL = 5
MAX_JOB_RETIREMENT_TIME = 60
{extra}
""")
    return p


def token(cm: pathlib.Path, identity: str, authz: tuple[str, ...] = ()) -> str:
    args: list[object] = [B / "condor_token_create", "-identity", identity, "-lifetime", "3600"]
    for z in authz:
        args += ["-authz", z]
    return run(args, cfg=cm / "condor_config").stdout.strip()


def put(p: pathlib.Path, tok: str) -> None:
    f = p / "tokens.d/tok"
    f.write_text(tok + "\n")
    f.chmod(0o600)


def main() -> None:
    D.mkdir(parents=True, exist_ok=True)
    D.chmod(0o700)  # keys/tokens live here, whatever the caller umask
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = int(s.getsockname()[1])
    image = guest_image()
    print(f"guest image {image}")
    worker = D / "worker.json"
    worker.write_text(json.dumps({
        "state_dir": str(D / "w-state"), "slots": 2, "cpus": 4,
        "memory_bytes": 8_000_000_000, "disk_bytes": 20_000_000_000,
        "labels": ["linux"], "data_tier": "internal",
        "profiles": {"boxed": {
            "argv": ["/guest"], "classes": ["ci"],
            "executor": {"kind": "podman", "image": image, "pids": 32,
                         "storage_root": str(D / "storage")}}}}))
    attrs = run([BIN, "htcondor", "attrs", "--config", worker, "--node", "ep1"]).stdout
    wrapper = D / "farmd-wrapper"
    wrapper.write_text(
        "#!/bin/sh\n"
        "unset CONTAINERS_STORAGE_CONF CONTAINERS_CONF_OVERRIDE\n"
        f"export PATH={shlex.quote(os.environ['PATH'])} HOME={shlex.quote(str(pathlib.Path.home()))} TMPDIR={shlex.quote(str(D))}\n"
        f'exec {shlex.quote(str(BIN))} htcondor wrapper --config {shlex.quote(str(worker))} --node ep1 "$@"\n')
    wrapper.chmod(0o755)
    nodes = {
        "cm": node("cm", "MASTER, COLLECTOR, NEGOTIATOR", port),
        "ap": node("ap", "MASTER, SCHEDD", port),
        "ep": node("ep", "MASTER, STARTD", port,
                   extra=attrs + f"USER_JOB_WRAPPER = {wrapper}\n"),
        "usr": node("usr", "MASTER", port),
    }
    key = nodes["cm"] / "passwords.d/POOL"
    key.write_text(secrets.token_urlsafe(48))
    key.chmod(0o600)
    shutil.copy(key, nodes["ap"] / "passwords.d/POOL")  # demo only; split keys in production
    (nodes["ap"] / "passwords.d/POOL").chmod(0o600)
    put(nodes["cm"], token(nodes["cm"], f"condor@{DOM}"))
    put(nodes["ap"], token(nodes["cm"], f"ap@{DOM}",
                           ("DAEMON", "ADVERTISE_SCHEDD", "ADVERTISE_MASTER", "READ", "CLIENT")))
    # Keyless execute: advertise and read only, never DAEMON (a DAEMON
    # token could submit to the schedd in the spike).
    put(nodes["ep"], token(nodes["cm"], f"ep1@{DOM}",
                           ("ADVERTISE_STARTD", "ADVERTISE_MASTER", "READ")))
    put(nodes["usr"], token(nodes["cm"], f"{USER}@{DOM}", ("WRITE", "READ", "CLIENT")))
    assert not list((nodes["ep"] / "passwords.d").iterdir()), "execute box holds a key"

    backend = D / "backend.json"
    backend.write_text(json.dumps({
        "backend": "htcondor", "state_dir": str(D / "state"), "submitter": "me",
        "condor_config": str(nodes["usr"] / "condor_config"),
        "condor_bin_dir": str(B), "schedd": f"ap.{DOM}", "inventory": ["ep1"],
        "upload_quota_bytes": 1_048_576, "upload_quota_files": 8}))

    procs: dict[str, subprocess.Popen[bytes]] = {}
    try:
        for name in ["cm", "ap", "ep"]:
            if name == "ap":
                time.sleep(3)  # collector first
            env = {**os.environ, "CONDOR_CONFIG": str(nodes[name] / "condor_config"),
                   "TMPDIR": str(D)}
            procs[name] = subprocess.Popen(
                [str(S / "condor_master"), "-f"], env=env,
                stdout=open(D / f"{name}.out", "wb"), stderr=subprocess.STDOUT,
                start_new_session=True)
        def farmd(*args: object) -> dict[str, object]:
            r = run([BIN, *args, "--backend-config", backend], timeout=240)
            print(r.stdout)
            return dict(json.loads(r.stdout))
        deadline = time.time() + 90
        while True:  # a condition, not a sleep: the ad, through farmd
            r = run([BIN, "queue", "--backend-config", backend], check=False, timeout=60)
            sched = run([B / "condor_status", "-schedd", "-af", "Name"],
                        cfg=nodes["usr"] / "condor_config", check=False, timeout=60)
            names = sched.stdout.split()
            if r.returncode == 0 and json.loads(r.stdout)["workers"] and names:
                # The ad's name, not an assumption: HTCondor suffixes
                # the real hostname onto SCHEDD_NAME.
                cfg = json.loads(backend.read_text())
                cfg["schedd"] = names[0]
                backend.write_text(json.dumps(cfg))
                print(f"schedd {names[0]}")
                break
            if time.time() > deadline:
                raise RuntimeError(f"no worker ad in 90s: {r.stdout} {r.stderr}")
            time.sleep(1)
        print(f"pool up on 127.0.0.1:{port}, keyless ep1 advertised")
        job = farmd("submit", "--idempotency-key", "demo-1", "--profile", "boxed",
                    "--class", "ci", "--cpu-millicores", "1500",
                    "--memory-bytes", "536870912", "--require", "linux",
                    "--classification", "internal-only",
                    "--output", "out.txt")
        jid = str(job_record(job)["id"])
        done = farmd("wait", "--job", jid, "--timeout-ms", "180000")
        assert job_record(done)["state"] == "succeeded", done
        farmd("collect", "--job", jid, "--out", D / "collected")
        out = (D / "collected/out.txt").read_text()
        log = (D / "collected/job.log").read_text()
        print(f"out.txt: {out}job.log: {log}")
        assert "ifs=lo," in out and "memory.max=536870912" in out, out
        assert "socket=0" in out and "guest-log" in log
        print(f"htcondor demo ok: {jid} one container job, CAS under {D}/state/cas")
    finally:
        for p in procs.values():
            if p.poll() is None:
                try:
                    os.killpg(p.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        for p in procs.values():
            try:
                p.wait(timeout=25)
            except subprocess.TimeoutExpired:
                os.killpg(p.pid, signal.SIGKILL)
                p.wait()


if __name__ == "__main__":
    main()
