#!/usr/bin/env python3
"""Strict disk usage compliance for one host. Read-only and fast.

Usage: check.py --team NAME=PROJECT_ROOT [--team ...] [--io SECONDS]
Image paths come from each team's config and the containers storage.conf,
never from constants here. --io stays opt-in because it sleeps.
"""
import argparse, json, os, pathlib, re, socket, subprocess, time

HOME = pathlib.Path.home()

def mounts():
    out = {}
    for line in pathlib.Path("/proc/mounts").read_text().splitlines():
        p = line.split()
        if len(p) > 2: out[p[1].replace("\\040"," ")] = {"source":p[0],"fstype":p[2],"options":p[3]}
    return out

def under(path, roots):
    return any(path == r or path.startswith(r.rstrip("/")+"/") for r in roots if r)

def longest_mount(path, mnt):
    hits = [k for k in mnt if path == k or path.startswith(k.rstrip("/")+"/")]
    return max(hits, key=len) if hits else None

def on_image(path, mnt):
    k = longest_mount(path, mnt)
    return bool(k and mnt[k]["source"].startswith("/dev/loop"))

def config_text(root):
    text = ""
    for n in (".wrkslots.yml", ".wrkslots.local.yml"):
        f = root/n
        if f.exists(): text += f.read_text(errors="ignore")+"\n"
    return text

def find(text, key):
    m = (re.search(rf'^{key}\s*=\s*"([^"]+)"', text, re.M) or re.search(rf'"{key}":\s*"([^"]+)"', text) or re.search(rf"^{key}:\s*(\S+)", text, re.M)
         or re.search(rf"\b{key}: ([^,}}]+)", text))
    return m.group(1) if m else None

def unit(name):
    x = subprocess.run(["systemctl","--user","show",name,"-p","LoadState,ActiveState,UnitFileState,FragmentPath"],
                       capture_output=True,text=True)
    d = dict(l.split("=",1) for l in x.stdout.splitlines() if "=" in l)
    d["persistent"] = bool(d.get("FragmentPath")) and "/transient/" not in d.get("FragmentPath","")
    return d

def team(name, root, mnt):
    root = pathlib.Path(root); gaps = []; checks = {}
    if not (root/".wrkslots.yml").exists():
        return {"team":name,"status":"not started","gaps":["no .wrkslots.yml"],"checks":checks}
    text = config_text(root)
    section = text.split("worktrees_image",1)[1] if "worktrees_image" in text else ""
    image = find(section,"path") if section else None
    machines = re.search(r"machines[^\]]*\[([^\]]*)\]", section)
    host = socket.gethostname().split(".")[0]
    if image and machines and machines.group(1).strip() and host not in machines.group(1):
        gaps.append(f"worktrees_image scoped away from {host}: {machines.group(1).strip()}")
        image = None
    cache = find(text,"build_cache_root")
    checks["worktrees_image"] = image
    checks["build_cache_root"] = cache
    if not image: gaps.append("no worktrees_image section")
    mounted = [k for k in mnt if k.startswith(str(root)) and ".slots-image" in k]
    checks["image_mounted_at"] = mounted
    if image and not mounted: gaps.append("worktrees image configured but not mounted")
    if not cache: gaps.append("build_cache_root unset, so lanes fall back to agent_scratch")
    elif not on_image(cache, mnt): gaps.append(f"build cache {cache} is not on a mounted image")
    prof = root/".agentctl/profiles.json"; boxed = unboxed = headless = 0
    if prof.exists():
        try:
            d = json.load(open(prof))
            for n,v in d.get("profiles",{}).items():
                if v.get("role") == "coordinator" or "coordinator" in n or n.endswith("-coord"): continue
                if v.get("mode") == "headless": headless += 1
                if v.get("write_sandbox"): boxed += 1
                else: unboxed += 1
        except Exception as e: gaps.append(f"profiles unreadable: {e}")
    checks["lane_profiles"] = {"boxed":boxed,"unboxed":unboxed,"headless":headless}
    if unboxed: gaps.append(f"{unboxed} lane profiles without write_sandbox")
    if headless: gaps.append(f"{headless} headless profiles; headless can't take a slot yet (#3328)")
    slots = root/"worktrees/slots"
    plain = sorted(p.name for p in slots.iterdir() if p.is_dir() and str(p) not in mnt and not p.name.startswith(".")) if slots.exists() else []
    checks["slots_not_image_mounts"] = plain
    if plain: gaps.append(f"{len(plain)} slots aren't image mounts")
    return {"team":name,"status":"compliant" if not gaps else "partial","gaps":gaps,"checks":checks}

def agents(roots, mnt):
    """Agent processes, their cwd, and open files outside designated areas."""
    designated = ["/proc","/sys","/dev","/run","/usr","/lib","/etc","/tmp",
                  str(HOME/".local/share/muse"),str(HOME/".cache/dotslash")]
    rows = []
    for p in pathlib.Path("/proc").iterdir():
        if not p.name.isdigit(): continue
        try:
            cmd = (p/"cmdline").read_bytes().decode(errors="ignore")
            if not any(k in cmd for k in ("muse.real","claude_code/native","/codex")): continue
            cwd = os.readlink(p/"cwd")
            outside = []
            for fd in (p/"fd").iterdir():
                try: t = os.readlink(fd)
                except OSError: continue
                if t.startswith("/") and not under(t, designated) and not on_image(t, mnt): outside.append(t)
        except OSError: continue
        rows.append({"pid":int(p.name),"cwd":cwd,"cwd_in_slot":"/worktrees/slots/" in cwd,
                     "open_outside_designated":sorted(set(outside))[:12]})
    return rows

def stores(mnt):
    out = {}
    conf = HOME/".config/containers/storage.conf"
    graph = (find(conf.read_text(errors="ignore"),"graphroot") or "").strip(chr(34)) or None if conf.exists() else None
    out["podman"] = {"graphroot":graph,"on_mounted_image":bool(graph and on_image(graph,mnt)),
                     "default_store_still_present":(HOME/".local/share/containers/storage").exists()}
    state = HOME/".local/state/farmd"
    out["farmd"] = {"state":str(state) if state.exists() else None,
                    "images_in_home":[q.name for q in state.iterdir() if "images" in q.name] if state.exists() else [],
                    "worker":unit("farmd-worker.service"),"tunnel":unit("farmd-tunnel.service")}
    return out

def services():
    x = subprocess.run(["systemctl","--user","list-units","--all","--no-legend"],capture_output=True,text=True).stdout
    names = [w for l in x.splitlines() for w in l.split() if w.endswith(".service") and re.search(r"(storage-|wrkslots-image|agent-watch|agentctl-watch|agentctl-slack|farmd-)",w)]
    return {n:unit(n) for n in sorted(set(names))}

def io_sample(seconds, mnt):
    """Cgroup writes by slice. Loop writes also land on the underlying
    device, so devices can't separate them; cgroups can, and parents
    matter because children often lack the io controller."""
    base = pathlib.Path("/sys/fs/cgroup/user.slice")
    def read():
        out = {}
        for f in base.rglob("io.stat"):
            vals = {}
            for l in f.read_text(errors="ignore").splitlines():
                p = l.split(); vals[p[0]] = dict(x.split("=") for x in p[1:])
            out[str(f.parent)] = vals
        return out
    a = read(); time.sleep(seconds); b = read()
    rows = {}
    for k in sorted(set(a) | set(b)):
        loop = home = 0
        for dev in set(a.get(k,{})) | set(b.get(k,{})):
            # Deleted cgroups keep their last counters rather than vanishing;
            # a cgroup that appeared mid-sample counts from zero.
            delta = int(b.get(k,{}).get(dev,{}).get("wbytes", a.get(k,{}).get(dev,{}).get("wbytes",0))) - int(a.get(k,{}).get(dev,{}).get("wbytes",0))
            if dev.startswith("7:"): loop += delta
            elif dev == "9:0": home += delta
        if loop or home: rows[k] = {"loop_write_gb":round(loop/1e9,3),"md0_write_gb":round(home/1e9,3),
                                    "deleted": k not in b}
    # Leaves only for totals: parents repeat their children's bytes.
    leaves = {k:v for k,v in rows.items() if not any(o != k and o.startswith(k+"/") for o in rows)}
    md0_rate = sum(v["md0_write_gb"] for v in leaves.values()) / max(seconds,1)
    loop_rate = sum(v["loop_write_gb"] for v in leaves.values()) / max(seconds,1)
    # 20 MB/s direct for the whole sample: watchers and logs stay under it,
    # a build outside an image doesn't.
    return {"cgroups":leaves,"md0_gb_per_s":round(md0_rate,4),"loop_gb_per_s":round(loop_rate,4),
            "warning":"sustained direct md0 writes above 20 MB/s; something may build outside an image"
            if md0_rate > .02 and md0_rate > loop_rate else None}

ap=argparse.ArgumentParser(); ap.add_argument("--team",action="append",default=[]); ap.add_argument("--io",type=int,default=0)
a=ap.parse_args(); mnt=mounts()
report={"teams":[],"stores":stores(mnt),"services":services()}
# Eden list can start a daemon, so only ask when one already runs.
if subprocess.run(["pgrep","-x","edenfs"],capture_output=True).returncode == 0:
    try: report["eden_checkouts"]=len(subprocess.run(["eden","list"],capture_output=True,text=True,timeout=30).stdout.splitlines())
    except Exception: report["eden_checkouts"]="unknown"
else: report["eden_checkouts"]="daemon not running; not asked"
for t in a.team:
    n,r=t.split("=",1); report["teams"].append(team(n,r,mnt))
fleet=agents(a.team,mnt)
roots={t.split("=",1)[0]:t.split("=",1)[1] for t in a.team}
for r in fleet:
    r["team"]=next((n for n,root in roots.items() if (r["cwd"] == root or r["cwd"].startswith(root.rstrip("/")+"/"))),"unattributed")
report["agents"]={"by_team":{n:{"total":sum(1 for r in fleet if r["team"]==n),
    "outside_slots":sum(1 for r in fleet if r["team"]==n and not r["cwd_in_slot"])} for n in list(roots)+["unattributed"]},
    "total":len(fleet),"outside_slots":[r for r in fleet if not r["cwd_in_slot"]],
                  "with_open_files_outside":[r for r in fleet if r["open_outside_designated"]]}
if a.io: report["io"]=io_sample(a.io,mnt)
print(json.dumps(report,indent=1))
