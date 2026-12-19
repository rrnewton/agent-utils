from collections.abc import Mapping
from pathlib import Path
"""Dark bus-masking contract; no run enables it yet."""
VERSION = 1
SOCKETS = ("bus", "systemd/private", "systemd/io.systemd.Manager")
SYSTEM = ("/run/dbus/system_bus_socket", "/run/systemd/io.systemd.Manager")
def masked_paths(runtime: str) -> tuple[str, ...]:
    return tuple(f"{runtime}/{x}" for x in SOCKETS) + SYSTEM
def refusal(env: Mapping[str,str]) -> str | None:
    if env.get("DAGRUN_DIRECT_CGROUP"): return "bus-masking-direct-cgroup"
    return None

import ctypes, os
def apply_mask(runtime: str) -> None:
    mounts=[l.split()[4] for l in open("/proc/self/mountinfo") if len(l.split())>4]
    if any(p==runtime or p.startswith(runtime+"/") for p in mounts if p!=runtime): raise OSError(1,"bus-masking-bind")
    libc=ctypes.CDLL(None,use_errno=True)
    for path in masked_paths(runtime):
        parts=Path(path).parents
        if any(x.is_symlink() for x in parts if str(x)!="/"): raise OSError(1,"bus-masking-alias")
        if not os.path.exists(path) or Path(path).is_symlink() or os.lstat(path).st_nlink!=1: raise OSError(2,path)
        if libc.mount(b"/dev/null",os.fsencode(path),None,4096,None):
            raise OSError(ctypes.get_errno(),path)
def preflight(env: Mapping[str,str], allow_cgroup_failure: bool=False, expected: int=VERSION) -> str | None:
    if env.get("DAGRUN_BUS_MASKING") != "1": return None
    if env.get("DAGRUN_DIRECT_CGROUP"): return "bus-masking-direct-cgroup"
    if allow_cgroup_failure: return "bus-masking-cgroup-allowance"
    if expected != VERSION: return "bus-masking-version-mismatch"
    if not env.get("XDG_RUNTIME_DIR"): return "bus-masking-runtime-absent"
    return None
