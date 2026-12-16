#!/usr/bin/env python3
"""Summarise an evidence JSON: overlaps, quotas, slot vectors, checks.

Usage: analyze.py [EVIDENCE.json]  (defaults to ../evidence.json)
"""
import json, pathlib, re, sys
C = pathlib.Path(__file__).parent
E = json.load(open(sys.argv[1] if len(sys.argv)>1 else C.parent / 'evidence.json'))
print("KNOBS\n" + str(E.get("knobs")))
print("\nCHECKS")
for c in E["checks"]: print(("ok " if c["ok"] else "NO "), c["name"], c["detail"])
jobs = []
for jid, j in E["jobs"].items():
    m = dict(re.findall(r"(\w+(?:\.\w+)?)=([^ ]+(?: \d+)?)", j.get("out", ""))) if j.get("out") else {}
    # cpu.max carries a space; pull it explicitly
    cm = re.search(r"cpu\.max=(\d+ \d+)", j.get("out", ""))
    j = {**j, "id": jid, "g": m, "cpu_max": cm.group(1) if cm else None}
    jobs.append(j)
    sub = {k: v for k, v in re.findall(r"^(request_\w+) = (\d+)", j["job_sub"], re.M)}
    print(f"{j['tag']:12} {jid} cl={j['cluster']} {j['millicores']}m/{j['mem_mib']}MiB "
          f"condor={sub} worker={j.get('worker')} state={j.get('state')} att={j.get('attempts')} "
          f"start={m.get('start')} end={m.get('end')} mem.max={m.get('memory.max')} "
          f"cpu.max={j['cpu_max']} alloc={m.get('alloc')} mem.cur={m.get('memory.current')} "
          f"thr={m.get('threads')} cpu_us={m.get('cpu_usage_usec')} throttled={m.get('cpu_throttled_usec')} "
          f"ifs={m.get('ifs')} sock={m.get('socket')}")
def overlap(tags: set[str]) -> float:
    js = [j for j in jobs if j["tag"] in tags and j["g"].get("start")]
    lo = max(float(j["g"]["start"]) for j in js); hi = min(float(j["g"]["end"]) for j in js)
    print(f"OVERLAP {sorted(tags)}: all-running window {hi-lo:.1f}s "
          f"(last start {lo:.1f}, first end {hi:.1f})")
    return hi - lo
print()
overlap({j["tag"] for j in jobs if j["tag"].startswith("p1") and not j["tag"].endswith("wait")})
overlap({j["tag"] for j in jobs if j["tag"].startswith("b-")})
for label, snap in E["snapshots"].items():
    print(f"\nSNAPSHOT {label} epoch={snap['epoch']:.1f}")
    for a in sorted(snap["slots"], key=lambda x: x.get("Name", "")):
        print(f"  {a.get('Name')} {a.get('Cpus')}c/{a.get('Memory')}MiB/disk{a.get('Disk')} "
              f"{a.get('State')}/{a.get('Activity')} dyn={a.get('DynamicSlot')} "
              f"part={a.get('PartitionableSlot')} w={a.get('SlotWeight')} id={a.get('AuthenticatedIdentity')}")
    for a in sorted(snap["queue"], key=lambda x: x.get("ClusterId", 0)):
        print(f"  job {a.get('ClusterId')}.{a.get('ProcId')} {a.get('FarmdJobId')} st={a.get('JobStatus')} "
              f"req={a.get('RequestCpus')}c/{a.get('RequestMemory')}/{a.get('RequestDisk')} "
              f"remote={a.get('RemoteHost')} last={a.get('LastRemoteHost')} starts={a.get('NumJobStarts')} "
              f"q={a.get('QDate')} start={a.get('JobStartDate')}")
print("\nQUEUE_A workers", json.dumps(E.get("queue_A", {}).get("workers"), indent=1)[:2000])
