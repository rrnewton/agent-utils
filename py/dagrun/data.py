"""Declared data measurement and transfer costs (#3114)."""
from __future__ import annotations
import json, shutil, statistics, subprocess
from pathlib import Path
from .model import DataItem, Step

def measure_outputs(step: Step, root: Path) -> str:
    rows=[]
    for item in step.outputs:
        p=(root/item.path).resolve()
        if root.resolve() not in p.parents and p!=root.resolve(): continue
        if not p.exists(): continue
        files=[p] if p.is_file() else sorted(x for x in p.rglob("*") if x.is_file())
        total=sum(x.stat().st_size for x in files); digest=None
        # b3sum hashes large files in parallel; absence keeps hash missing.
        if len(files)==1 and shutil.which("b3sum"):
            q=subprocess.run(["b3sum","--no-names",str(files[0])],capture_output=True,text=True)
            digest=q.stdout.strip() or None
        rows.append({"name":item.name,"bytes":total,"blake3":digest})
    return json.dumps(rows,sort_keys=True) if rows else ""

def learned_bytes(rows, step: str, name: str) -> int | None:
    vals=[]
    for r in rows:
        if r.get("step")==step and str(r.get("ok")).lower() in ("true","1"):
            try: vals += [x["bytes"] for x in json.loads(r.get("data_outputs") or "[]") if x["name"]==name and x["bytes"]>0] 
            except Exception: pass
    return int(statistics.median(vals)) if vals else None

def transfer_seconds(item: DataItem, learned: int | None, bandwidth: float | None, startup_s: float = 0) -> float | None:
    size=learned or item.measured_bytes or item.expected_bytes
    return None if size is None or size<=0 or not bandwidth or bandwidth<=0 else startup_s+size/bandwidth
