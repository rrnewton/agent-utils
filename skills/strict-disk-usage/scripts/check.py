#!/usr/bin/env python3
"""Strict disk usage compliance for one host. Read-only and fast.

Usage: check.py --team NAME=PROJECT_ROOT [--team ...] [--io SECONDS]
Image paths come from each team's config and the containers storage.conf,
never from constants here. --io stays opt-in because it sleeps.
"""
import argparse, json, os, pathlib, re, subprocess, time

HOME = pathlib.Path.home()

def mounts():
    out = {}
    for line in pathlib.Path("/proc/mounts").read_text().splitlines():
        p = line.split()
        if len(p) > 2: out[p[1].replace("\\040"," ")] = {"source":p[0],"fstype":p[2],"options":p[3]}
    return out

def under(path, roots):
    return any(path == r or path.startswith(r.rstrip("/")+"/") for r in roots if r)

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
    image = find(text,"path") if "worktrees_image" in text else None
    cache = find(text,"build_cache_root")
    checks["worktrees_image"] = image
    checks["build_cache_root"] = cache
    if not image: gaps.append("no worktrees_image section")
    mounted = [k for k in mnt if k.startswith(str(root)) and ".slots-image" in k]
    checks["image_mounted_at"] = mounted
    if image and not mounted: gaps.append("worktrees image configured but not mounted")
    if not cache: gaps.append("build_cache_root unset, so lanes fall back to agent_scratch")
    elif not under(cache, list(mnt)): gaps.append(f"build cache {cache} is not on a mounted image")
    prof = root/".agentctl/profiles.json"; boxed = unboxed = headless = 0
    if prof.exists():
        try:
            d = json.load(open(prof))
            for n,v in d.get("profiles",{}).items():
                if v.get("role") == "coordinator": continue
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
    designated = list(mnt) + ["/proc","/sys","/dev","/run","/usr","/lib","/etc",str(HOME/".local/share/muse"),
                              str(HOME/".cache/dotslash"),"/tmp"]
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
                if t.startswith("/") and not under(t, designated): outside.append(t)
        except OSError: continue
        rows.append({"pid":int(p.name),"cwd":cwd,"cwd_in_slot":"/worktrees/slots/" in cwd,
                     "open_outside_designated":sorted(set(outside))[:12]})
    return rows

def stores(mnt):
    out = {}
    conf = HOME/".config/containers/storage.conf"
    graph = (find(conf.read_text(errors="ignore"),"graphroot") or "").strip(chr(34)) or None if conf.exists() else None
    out["podman"] = {"graphroot":graph,"on_mounted_image":bool(graph and under(graph,list(mnt))),
                     "default_store_still_present":(HOME/".local/share/containers/storage").exists()}
    state = HOME/".local/state/farmd"
    out["farmd"] = {"state":str(state) if state.exists() else None,
                    "images_in_home":(state/"w030-images").exists(),
                    "worker":unit("farmd-worker.service"),"tunnel":unit("farmd-tunnel.service")}
    return out

def services():
    x = subprocess.run(["systemctl","--user","list-units","--all","--no-legend"],capture_output=True,text=True).stdout
    names = [l.split("● ")[-1].split()[0] for l in x.splitlines() if re.search(r"(storage-|wrkslots-image|agent-watch|agentctl-watch|agentctl-slack|farmd-)",l)]
    return {n:unit(n) for n in sorted(set(names))}

def io_sample(seconds, mnt):
    def read():
        d={}
        for l in pathlib.Path("/proc/diskstats").read_text().splitlines():
            p=l.split(); d[p[2]]=(int(p[5]),int(p[9]))
        return d
    a=read(); time.sleep(seconds); b=read()
    rows={k:{"read_gb":round((b[k][0]-a[k][0])*512/1e9,3),"write_gb":round((b[k][1]-a[k][1])*512/1e9,3)}
          for k in b if k in a and b[k]!=a[k]}
    home = sum(v["write_gb"] for k,v in rows.items() if k.startswith(("md","nvme")))
    loops = sum(v["write_gb"] for k,v in rows.items() if k.startswith("loop"))
    return {"devices":rows,"warning": "home-device writes exceed loop-image writes; something is building outside an image"
            if home > max(loops*2, .05) else None}

ap=argparse.ArgumentParser(); ap.add_argument("--team",action="append",default=[]); ap.add_argument("--io",type=int,default=0)
a=ap.parse_args(); mnt=mounts()
report={"teams":[],"stores":stores(mnt),"services":services()}
try: report["eden_checkouts"]=len(subprocess.run(["eden","list"],capture_output=True,text=True,timeout=30).stdout.splitlines())
except Exception: report["eden_checkouts"]="unknown"
for t in a.team:
    n,r=t.split("=",1); report["teams"].append(team(n,r,mnt))
fleet=agents(a.team,mnt)
report["agents"]={"total":len(fleet),"outside_slots":[r for r in fleet if not r["cwd_in_slot"]],
                  "with_open_files_outside":[r for r in fleet if r["open_outside_designated"]]}
if a.io: report["io"]=io_sample(a.io,mnt)
print(json.dumps(report,indent=1))
