"""Dark bus-masking contract; no run enables it yet."""
VERSION = 1
SOCKETS = ("bus", "systemd/private", "systemd/io.systemd.Manager")
SYSTEM = ("/run/dbus/system_bus_socket", "/run/systemd/io.systemd.Manager")
def masked_paths(runtime):
    return tuple(f"{runtime}/{x}" for x in SOCKETS) + SYSTEM
def refusal(env):
    if env.get("DAGRUN_DIRECT_CGROUP"): return "bus-masking-direct-cgroup"
    return None

import ctypes, os
def apply_mask(runtime):
    libc=ctypes.CDLL(None,use_errno=True)
    for path in masked_paths(runtime):
        if os.path.exists(path) and libc.mount(b"/dev/null",os.fsencode(path),None,4096,None):
            raise OSError(ctypes.get_errno(),path)
