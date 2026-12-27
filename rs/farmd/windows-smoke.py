#!/usr/bin/env python3
"""Windows client smoke (#3105 farmd-tray-dashboard), run by CI.

A cross-build proves the client links and nothing more, so this runs
the real .exe on a Windows machine: the DLLs it imports, help in its
client-only reading, the embedded guides whole, named refusals for
the server and worker it doesn't have, a tray state from a fixture,
the dashboard fixture over raw HTTP with its guards, health against
nothing with a token whose DACL is judged both ways, and the installer
applying, reporting, and applying again into a temp tree that stands
in for the profile and the Startup folder. A second install goes into
a tree with spaces, an ampersand, and non-ASCII in its name, and the
smoke runs that Startup stub through cmd and waits for the tray it
starts to dial a local listener, which is what proves the batch files
rather than their bytes.

What it can't prove is the shell. A CI runner may have no interactive
Explorer, and even one that does can't click, so the bare tray gets
one bounded attempt whose outcome is reported either way: the named
refusal, or a window that answers a sent message and quits when it's
closed. Staying alive on its own isn't a pass here, since a hung pump
stays alive too. Nobody should read any of it as an icon someone saw.

    rs/farmd/windows-smoke.py --farmd PATH/farmd.exe
"""

from __future__ import annotations

import argparse
import csv
import ctypes
import io
import json
import os
import pathlib
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse
import xml.etree.ElementTree as ET

FIXTURES = pathlib.Path(__file__).parent / "tests" / "fixtures"
failures: list[str] = []
# A real Ed25519 public key (the RFC 8032 test vector's), because a
# key that doesn't parse would make every health check below red for
# a reason that has nothing to do with what it's testing.
SERVER_KEY = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
TRAY_CLASS = "agent-utils-farmd-tray"


def check(label: str, ok: bool, detail: str = "") -> None:
    # Flushed, so a hang shows the last check that finished rather
    # than an empty log.
    print(f"{'ok  ' if ok else 'FAIL'} {label}" + (f" -- {detail}" if detail else ""),
          flush=True)
    if not ok:
        failures.append(label)


def run(farmd: pathlib.Path, *args: str, timeout: float = 30) -> subprocess.CompletedProcess[str]:
    # UTF-8 by name: farmd prints it whatever the console code page
    # says, and a runner's locale would otherwise mangle the guides.
    return subprocess.run(
        [str(farmd), *args], capture_output=True, text=True,
        encoding="utf-8", timeout=timeout
    )


def smoke_machine_tray_task(farmd: pathlib.Path, root: pathlib.Path) -> None:
    prefix = root / "Program Files & tools"
    config = root / "ProgramData & tools" / "config"
    units = root / "Startup"
    client = config / "client.json"
    token = root / "credentials" / "client.token"
    token.parent.mkdir(parents=True)
    token.write_text("smoke-machine-client", encoding="utf-8")
    token.chmod(0o600)
    acl = subprocess.run(
        ["icacls", str(token), "/inheritance:r", "/grant:r",
         "*S-1-5-18:F", "*S-1-5-32-544:F"],
        capture_output=True, timeout=10,
    )
    check("machine tray fixture token is private", acl.returncode == 0)
    with socket.socket() as port_reservation:
        port_reservation.bind(("127.0.0.1", 0))
        port = port_reservation.getsockname()[1]
        request = root / "request.json"
        request.write_text(json.dumps({
            "schema": "farmd/install-request/v1", "prefix": str(prefix),
            "config_dir": str(config), "units_dir": str(units), "tray_autostart": True,
            "client": {"server": f"127.0.0.1:{port}", "server_key": SERVER_KEY,
                       "token_file": str(token), "auto_update": False},
        }), encoding="utf-8")
        exe = prefix / "bin" / "farmd.exe"
        env = {**os.environ, "LOCALAPPDATA": str(root / "local"),
               "APPDATA": str(root / "roaming"), "PROGRAMDATA": str(root / "machine-data"),
               "PROGRAMFILES": str(root / "machine-programs")}
        install = [str(farmd), "install", "apply", "--scope", "machine", "--request", str(request)]
        uninstall = ["uninstall", "--scope", "machine", "--prefix", str(prefix),
                     "--config-dir", str(config), "--units-dir", str(units)]

        def query(*opts: str) -> subprocess.CompletedProcess[bytes]:
            return subprocess.run(["schtasks", "/Query", "/TN", r"\farmd-tray", *opts],
                                  capture_output=True, timeout=10)

        # Exports can omit defaults and render principals as names. Read
        # the effective task principal and normalize the group to its SID.
        principal_script = r"""
$ErrorActionPreference = 'Stop'
$scheduler = New-Object -ComObject 'Schedule.Service'
$scheduler.Connect()
$principal = $scheduler.GetFolder('\').GetTask('farmd-tray').Definition.Principal
$group = $principal.GroupId
if ($group -and $group -notlike 'S-1-*') {
    $group = [System.Security.Principal.NTAccount]::new($group).Translate(
        [System.Security.Principal.SecurityIdentifier]).Value
}
'{0}|{1}|{2}' -f $group, $principal.LogonType, $principal.RunLevel
"""
        try:
            for attempt in ("install", "reinstall"):
                applied = subprocess.run(install, env=env, capture_output=True,
                                         text=True, encoding="utf-8", timeout=45)
                check(f"machine {attempt} reaches farm health after task setup",
                      applied.returncode == 0 or "install-health-failed" in applied.stderr,
                      applied.stderr.strip()[:250])
                exported = query("/XML")
                check(f"machine {attempt} registers tray task", exported.returncode == 0)
                if exported.returncode != 0:
                    return
                xml = exported.stdout
                if xml.startswith((b"\xff\xfe", b"\xfe\xff")):
                    xml = xml.decode("utf-16").encode("utf-8")
                elif xml[:2] == b"<\0":
                    xml = xml.decode("utf-16-le").encode("utf-8")
                task = ET.fromstring(xml.decode("utf-8-sig"))
                ns = {"t": "http://schemas.microsoft.com/windows/2004/02/mit/task"}
                triggers = task.findall("t:Triggers/*", ns)
                registered = [(t.tag.split("}")[-1], t.findtext("t:StateChange", namespaces=ns))
                              for t in triggers]
                check("machine task has three unfiltered triggers", sorted(registered) == [
                    ("LogonTrigger", None), ("SessionStateChangeTrigger", "ConsoleConnect"),
                    ("SessionStateChangeTrigger", "SessionUnlock"),
                ] and all(not t.findtext("t:UserId", namespaces=ns) for t in triggers))
                principal = subprocess.run(
                    ["powershell", "-NoProfile", "-NonInteractive", "-Command", principal_script],
                    capture_output=True, text=True, timeout=15,
                )
                # TASK_LOGON_GROUP (4) and TASK_RUNLEVEL_LUA (0).
                check("machine task uses the interactive Users group at least privilege",
                      principal.returncode == 0 and principal.stdout.strip() == "S-1-5-32-545|4|0",
                      (principal.stdout.strip() or principal.stderr.strip())[:250])
                check("machine task allows multiple sessions",
                      task.findtext("t:Settings/t:MultipleInstancesPolicy", namespaces=ns) == "Parallel")
                check("machine task launches the installed tray without a shell",
                      task.findtext("t:Actions/t:Exec/t:Command", namespaces=ns) == str(exe) and
                      task.findtext("t:Actions/t:Exec/t:Arguments", namespaces=ns) ==
                      f'tray --client-config "{client}" --detach-console')

            endpoint = config.parent / "state" / "service-endpoint.json"
            service = json.loads(endpoint.read_bytes()) if endpoint.is_file() else {}
            check("machine endpoint records the SCM account",
                  service.get("install_scope") == "machine"
                  and service.get("worker_os_user", "").upper() == "SYSTEM")

            # Hold the same session mutex as an existing tray. This tests the
            # duplicate path even when the runner has no interactive Explorer.
            kernel = getattr(ctypes, "WinDLL")("kernel32", use_last_error=True)  # Windows only
            kernel.CreateMutexW.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_wchar_p)
            kernel.CreateMutexW.restype = ctypes.c_void_p
            kernel.CloseHandle.argtypes = kernel.ReleaseMutex.argtypes = (ctypes.c_void_p,)
            lock = kernel.CreateMutexW(None, 1, r"Local\agent-utils-farmd-machine-tray")
            if lock:
                try:
                    check("a duplicate machine tray exits successfully",
                          run(exe, "tray", "--client-config", str(client), timeout=12).returncode == 0)
                finally:
                    kernel.ReleaseMutex(lock)
                    kernel.CloseHandle(lock)
            else:
                check("open the per-session tray mutex", False)
        finally:
            for attempt in ("uninstall", "repeat uninstall"):
                removed = subprocess.run([str(farmd), *uninstall], env=env, capture_output=True,
                                         text=True, encoding="utf-8", timeout=30)
                check(f"machine {attempt} leaves no tray task",
                      removed.returncode == 0 and query().returncode != 0,
                      removed.stderr.strip()[:250])


def pe_imports(exe: pathlib.Path) -> list[str]:
    """The DLL names in the import directory, read directly.

    This is the property a cross-build can't speak for. The farm's
    GNU build imported msvcrt and the system DLLs, while the default
    MSVC toolchain here would have wanted VCRUNTIME140.dll, which a
    clean Windows install may not have -- and this artifact is the
    one a person would actually download to install from.
    """
    data = exe.read_bytes()

    def u16(at: int) -> int:
        return int(struct.unpack_from("<H", data, at)[0])

    def u32(at: int) -> int:
        return int(struct.unpack_from("<I", data, at)[0])

    if data[:2] != b"MZ":
        return []
    pe = u32(0x3C)
    if data[pe:pe + 4] != b"PE\0\0":
        return []
    sections_at, count = pe + 24 + u16(pe + 20), u16(pe + 6)
    optional = pe + 24
    # The import directory is the second data directory, and where
    # those start is the one thing PE32 and PE32+ disagree about here.
    directories = optional + (112 if u16(optional) == 0x20B else 96)
    import_rva = u32(directories + 8)
    sections = []
    for i in range(count):
        at = sections_at + i * 40
        sections.append((u32(at + 12), max(u32(at + 8), u32(at + 16)), u32(at + 20)))

    def offset(rva: int) -> int:
        for addr, size, raw in sections:
            if addr <= rva < addr + size:
                return raw + (rva - addr)
        return rva

    names = []
    at = offset(import_rva) if import_rva else 0
    while at and any(data[at:at + 20]):
        name_at = offset(u32(at + 12))
        names.append(data[name_at:data.index(b"\0", name_at)].decode("ascii").lower())
        at += 20
    return names


def icacls(path: pathlib.Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["icacls", str(path), *args], capture_output=True,
                          text=True, encoding="utf-8", errors="replace", timeout=30)


def owner_only(path: pathlib.Path) -> bool:
    """One allow entry, this user's, whatever the temp tree inherited."""
    who = subprocess.run(["whoami", "/user", "/fo", "csv", "/nh"],
                         capture_output=True, text=True, encoding="utf-8",
                         errors="replace", timeout=30)
    rows = list(csv.reader(io.StringIO(who.stdout)))
    if who.returncode != 0 or not rows or len(rows[0]) < 2:
        return False
    # Owner first: an elevated runner creates files owned by
    # Administrators, and then this user's own allow entry would be
    # an untrusted one rather than the owner's.
    sid = rows[0][1]
    return icacls(path, "/setowner", f"*{sid}").returncode == 0 and \
        icacls(path, "/inheritance:r",
               "/grant:r", f"*{sid}:(F)").returncode == 0


def user32_dll() -> ctypes.CDLL:
    """user32 through WinDLL, named dynamically on purpose.

    WinDLL and get_last_error only exist on Windows, so a checker
    running this file down on Linux hasn't got them in ctypes at all.
    The smoke itself only ever runs on Windows, where both are there
    and the stdcall convention WinDLL carries is the one user32 wants.
    """
    dll: ctypes.CDLL = getattr(ctypes, "WinDLL")("user32", use_last_error=True)
    return dll


def last_error() -> int:
    return int(getattr(ctypes, "get_last_error")())


def nested(doc: dict[str, object], key: str) -> dict[str, object]:
    value = doc.get(key)
    return value if isinstance(value, dict) else {}


def tray_window(pid: int | None = None) -> int:
    """The hidden tray window's handle, or 0 where there isn't one."""
    user32 = user32_dll()
    user32.FindWindowW.restype = ctypes.c_void_p
    hwnd = user32.FindWindowW(TRAY_CLASS, None) or 0
    if hwnd and pid is not None:
        found = ctypes.c_ulong(0)
        user32.GetWindowThreadProcessId(ctypes.c_void_p(hwnd), ctypes.byref(found))
        if found.value != pid:
            return 0
    return hwnd


def close_tray(hwnd: int) -> None:
    """Ask a tray this smoke started to quit, and don't leave it.

    WM_CLOSE is the tray's own quit path, so this exercises the pump
    rather than killing around it; taskkill is only for a window that
    won't go, because a leftover tray would answer the next check.
    """
    user32 = user32_dll()
    user32.PostMessageW(ctypes.c_void_p(hwnd), 0x0010, 0, 0)  # WM_CLOSE
    deadline = time.time() + 10
    while time.time() < deadline and user32.IsWindow(ctypes.c_void_p(hwnd)):
        time.sleep(0.1)
    if user32.IsWindow(ctypes.c_void_p(hwnd)):
        found = ctypes.c_ulong(0)
        user32.GetWindowThreadProcessId(ctypes.c_void_p(hwnd), ctypes.byref(found))
        subprocess.run(["taskkill", "/PID", str(found.value), "/F"],
                       capture_output=True, timeout=30)


def http(port: int, request: bytes) -> tuple[int, bytes]:
    with socket.create_connection(("127.0.0.1", port), timeout=10) as s:
        s.sendall(request)
        s.shutdown(socket.SHUT_WR)
        chunks = []
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            chunks.append(chunk)
    raw = b"".join(chunks)
    head, _, body = raw.partition(b"\r\n\r\n")
    status = int(head.split(b" ", 2)[1]) if head else 0
    return status, body


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--farmd", required=True, type=pathlib.Path)
    args = ap.parse_args()
    farmd = args.farmd.resolve()

    imports = pe_imports(farmd)
    print(f"note imports {imports}")
    check("no C runtime to install first",
          bool(imports) and not any(
              name.startswith(("vcruntime", "msvcp", "msvcr1", "ucrtbase",
                               "libgcc", "libwinpthread", "libstdc"))
              for name in imports), str(imports))
    check("the shell imports are the tray's",
          "shell32.dll" in imports and "user32.dll" in imports, str(imports))
    r = run(farmd, "--version")
    check("version", r.returncode == 0 and r.stdout.startswith("farmd "), r.stdout.strip())
    r = run(farmd, "--help")
    check("help is the client reading", r.returncode == 0 and "tray" in r.stdout
          and "no Windows worker" in r.stdout)
    # The guides are symlinks in the tree, and a Windows checkout that
    # doesn't materialize symlinks turns each one into a small text
    # file holding a path, which include_str! accepts without
    # complaint. Length, content, and the file in this checkout are
    # what tell a guide from a path.
    for command, name, first, least, said in (
            ("quickstart", "QUICKSTART.md", "# farmd quickstart", 10_000,
             "farmd1_"),
            ("userguide", "USER_GUIDE.md", "# farmd user guide", 50_000,
             "farmd1_")):
        r = run(farmd, command)
        source = pathlib.Path(__file__).resolve().parents[2] / "common" / "docs" / "farmd" / name
        check(f"embedded {command} is the whole guide",
              r.returncode == 0 and r.stdout.startswith(first)
              and len(r.stdout) > least and "Windows" in r.stdout
              and said in r.stdout,
              f"rc={r.returncode} chars={len(r.stdout)} {r.stdout[:120]!r}")
        if source.is_file():
            check(f"embedded {command} matches {name}",
                  r.stdout.replace("\r\n", "\n")
                  == source.read_text(encoding="utf-8").replace("\r\n", "\n"),
                  f"{len(r.stdout)} against {source.stat().st_size} bytes")
    for cmd in ("serve", "worker", "doctor", "token", "identity", "htcondor",
                "governor", "storage", "unit-templates", "accept-cache"):
        r = run(farmd, cmd)
        check(f"{cmd} refuses by name", r.returncode == 1
              and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])
    r = run(farmd, "health", "--backend-config", "x.json")
    check("htcondor backend refuses", r.returncode == 1
          and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])
    r = run(farmd, "health", "--config", "worker.json",
            "--server-key", SERVER_KEY, "--token-file", "t")
    check("worker config refuses", r.returncode == 1
          and "windows-client-only:" in r.stderr, r.stderr.strip()[:160])

    fixture = FIXTURES / "dashboard-busy.json"
    r = run(farmd, "tray", "--once", "--fixture", str(fixture))
    state = json.loads(r.stdout) if r.returncode == 0 else {}
    menu = state.get("menu", [])
    open_items = [m for m in menu if m.get("id") == "open-dashboard"]
    check("tray --once fixture", state.get("schema") == "farmd/tray/v1"
          and len(menu) >= 3
          and menu[0].get("id") == "header"
          and "job farm client" in menu[0].get("label", "")
          and len(open_items) == 1
          and open_items[0].get("default") is True,
          json.dumps(state)[:240])
    r = run(farmd, "tray", "--stream", "--polls", "2", "--fixture", str(fixture))
    lines = [json.loads(x) for x in r.stdout.splitlines() if x.strip()]
    check("tray --stream fixture", len(lines) == 2
          and all(x["source"] == "fixture" for x in lines))

    # Cleanup errors don't fail the smoke: a tray the checks above
    # couldn't close is already a failure they named, and its running
    # image locking the tree shouldn't bury that in a traceback.
    with tempfile.TemporaryDirectory(prefix="farmd-windows-smoke-",
                                     ignore_cleanup_errors=True) as td:
        d = pathlib.Path(td)
        token = d / "admin.token"
        token.write_text("smoke-token-canary\n")
        # The DACL is set rather than inherited, because health
        # against nothing is red whether the token was accepted or
        # refused, and only the problem code tells those apart.
        check("token DACL set to its owner", owner_only(token))

        def health(server: str, which: pathlib.Path) -> tuple[
                subprocess.CompletedProcess[str], dict[str, object], list[object]]:
            r = run(farmd, "health", "--server", server,
                    "--server-key", SERVER_KEY, "--token-file", str(which))
            raw: object = json.loads(r.stdout) if r.stdout.strip() else {}
            snap = raw if isinstance(raw, dict) else {}
            problems = snap.get("problems")
            codes = [p.get("code") if isinstance(p, dict) else None for p in problems] \
                if isinstance(problems, list) else []
            return r, snap, codes

        # Health against nothing: a red snapshot is the contract, and
        # a unix: address keeps that shape instead of becoming usage.
        # A reach code is also the proof the DACL passed, since the
        # token is judged before anything connects. Which one depends
        # on the machine: a runner's firewall drops a closed loopback
        # port until the deadline rather than refusing it, and the
        # first run said backend-timeout exactly that way.
        r, snap, codes = health("127.0.0.1:9", token)
        check("health unreachable is a snapshot", r.returncode == 3
              and snap.get("schema") == "farmd/health/v1"
              and nested(snap, "tray").get("icon") == "down"
              and codes in (["backend-unreachable"], ["backend-timeout"]),
              f"rc={r.returncode} codes={codes} {r.stderr.strip()[:160]}")
        r, snap, codes = health("unix:/run/farmd.sock", token)
        check("health unix: is red, not usage", r.returncode == 3
              and nested(snap, "tray").get("icon") == "down"
              and codes == ["backend-unreachable"],
              f"rc={r.returncode} codes={codes}")
        # Everyone may read this one, so the client refuses it before
        # it dials anything, and health says auth rather than reach.
        wide = d / "wide.token"
        wide.write_text("smoke-token-canary\n")
        granted = owner_only(wide) and \
            icacls(wide, "/grant", "*S-1-1-0:(R)").returncode == 0
        check("wide token DACL granted", granted)
        r, snap, codes = health("127.0.0.1:9", wide)
        check("health refuses a token Everyone can read", r.returncode == 3
              and codes == ["backend-auth"]
              and "smoke-token-canary" not in r.stdout,
              f"rc={r.returncode} codes={codes}")
        r = run(farmd, "ping", "--server", "127.0.0.1:9",
                "--server-key", SERVER_KEY, "--token-file", str(wide))
        check("ping names the DACL refusal", r.returncode == 1
              and "token-file-permissions:" in r.stderr, r.stderr.strip()[:200])

        dash = subprocess.Popen(
            [str(farmd), "dashboard", "--fixture", str(fixture),
             "--listen", "127.0.0.1:0"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            encoding="utf-8")
        try:
            assert dash.stdout is not None
            line = dash.stdout.readline()
            url = json.loads(line)["dashboard"]
            parsed = urllib.parse.urlparse(url)
            port = parsed.port or 0
            bearer = urllib.parse.parse_qs(parsed.fragment)["token"][0]
            host = f"Host: 127.0.0.1:{port}\r\n".encode()
            status, body = http(port, b"GET / HTTP/1.1\r\n" + host + b"\r\n")
            check("dashboard shell", status == 200 and b"farmd" in body.lower())
            status, _ = http(port, b"GET /api/dashboard.json HTTP/1.1\r\n" + host + b"\r\n")
            check("dashboard data wants the token", status == 401, str(status))
            status, body = http(
                port, b"GET /api/dashboard.json HTTP/1.1\r\n" + host
                + f"Authorization: Bearer {bearer}\r\n\r\n".encode())
            doc = json.loads(body) if status == 200 else {}
            check("dashboard fixture json", doc.get("schema") == "farmd/dashboard/v1"
                  and doc.get("source") == "fixture")
            status, _ = http(port, b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n")
            check("dashboard host guard", status == 421, str(status))
        finally:
            dash.kill()
            dash.wait(timeout=10)

        # The installer into a tree standing in for the profile; the
        # Startup folder is just units_dir, as the caller supplies it.
        request = d / "request.json"
        req = {
            "schema": "farmd/install-request/v1",
            "prefix": str(d / "prefix"), "config_dir": str(d / "config"),
            "units_dir": str(d / "Startup"), "tray_autostart": True,
            "client": {"server": "127.0.0.1:7411", "server_key": SERVER_KEY,
                       "token_file": str(token), "backend_config": None,
                       "worker_config": None},
        }
        request.write_text(json.dumps(req))
        r = run(farmd, "install", "plan", "--request", str(request))
        plan = json.loads(r.stdout) if r.returncode == 0 else {}
        check("install plan", [a["kind"] for a in plan.get("actions", [])]
              == ["binary", "client-config", "tray-unit", "tray-enabled-link"],
              r.stderr.strip()[:200])
        r = run(farmd, "install", "apply", "--request", str(request))
        applied = json.loads(r.stdout) if r.returncode == 0 else {}
        exe = d / "prefix" / "bin" / "farmd.exe"
        launcher = d / "config" / "farmd-tray.cmd"
        stub = d / "Startup" / "farmd-tray.cmd"
        check("install apply", applied.get("changed") is True and exe.is_file()
              and launcher.is_file() and stub.is_file(), r.stderr.strip()[:200])
        check("installed exe is this build",
              exe.read_bytes() == farmd.read_bytes())
        text = launcher.read_text(encoding="utf-8")
        check("launcher starts the tray", "tray --client-config" in text
              and "--detach-console" in text and "smoke-token-canary" not in text,
              text.replace(chr(13), "")[:200])
        r = run(farmd, "install", "status", "--request", str(request))
        install_status = json.loads(r.stdout)["status"] if r.returncode == 0 else {}
        check("install status",
              install_status.get("tray_autostart", {}).get("state") == "enabled"
              and install_status.get("token_file_mode") is None
              and install_status.get("problems") == [],
              json.dumps(install_status)[:300])
        r = run(farmd, "install", "apply", "--request", str(request))
        again = json.loads(r.stdout) if r.returncode == 0 else {}
        check("install again changes nothing", again.get("changed") is False)
        # The installed copy runs from where the stub would start it.
        r = run(exe, "tray", "--once", "--client-config",
                str(d / "config" / "client.json"))
        state = json.loads(r.stdout) if r.returncode == 0 else {}
        check("installed tray --once is red, not broken",
              state.get("color") == "red", r.stderr.strip()[:200])
        # Overlapping directories refuse on a plan, in either
        # spelling, rather than writing the stub over the launcher or
        # reporting install-busy against this very process.
        for label, change in (
                ("units_dir is config_dir", {"units_dir": str(d / "config")}),
                ("units_dir is CONFIG", {"units_dir": str(d / "CONFIG")}),
                ("config_dir is prefix", {"config_dir": str(d / "prefix")})):
            overlapping = dict(req, **change)
            request.write_text(json.dumps(overlapping))
            r = run(farmd, "install", "plan", "--request", str(request))
            check(f"install refuses where {label}", r.returncode == 1
                  and "install-path-collision:" in r.stderr,
                  r.stderr.strip()[:200])
        request.write_text(json.dumps(req))

        # The batch files run, from a tree cmd has to quote properly.
        # The tray polls before it draws, so a local listener sees the
        # wire challenge whether or not this runner has a shell to
        # take an icon: chcp 65001, start /b, the quoted ampersand and
        # non-ASCII paths, and the config the launcher names all have
        # to have worked for those bytes to arrive. The challenge
        # carries no token, which the check says out loud.
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(30)
        awkward = d / "a b & café"
        awkward.mkdir()
        awkward_token = awkward / "admin.token"
        awkward_token.write_text("smoke-token-canary\n")
        check("awkward token DACL", owner_only(awkward_token))
        awkward_req = {
            "schema": "farmd/install-request/v1",
            "prefix": str(awkward / "prefix"),
            "config_dir": str(awkward / "config"),
            "units_dir": str(awkward / "Startup"), "tray_autostart": True,
            "client": {"server": f"127.0.0.1:{listener.getsockname()[1]}",
                       "server_key": SERVER_KEY,
                       "token_file": str(awkward_token), "backend_config": None,
                       "worker_config": None},
        }
        awkward_request = d / "awkward-request.json"
        awkward_request.write_text(json.dumps(awkward_req), encoding="utf-8")
        r = run(farmd, "install", "apply", "--request", str(awkward_request))
        awkward_stub = awkward / "Startup" / "farmd-tray.cmd"
        check("install into an awkward tree", r.returncode == 0
              and awkward_stub.is_file(), r.stderr.strip()[:200])
        cmd = os.environ.get("COMSPEC", "cmd.exe")
        # call, not the bare path: cmd strips the quotes around a
        # lone /c argument and then splits it at the ampersand, which
        # the first runner run demonstrated. The Startup folder runs
        # the stub itself rather than through /c, so call is the
        # faithful stand-in.
        # A file, never a pipe: the tray start /b leaves behind
        # inherits cmd's handles, so a pipe wouldn't reach end of
        # file until the tray exits and this call would hang on a
        # tray that's working exactly as intended. The runner run
        # that proved it sat in this step until it was cancelled.
        cmd_log = d / "stub.log"
        with cmd_log.open("wb") as out:
            stub_run = subprocess.run([cmd, "/d", "/c", "call", str(awkward_stub)],
                                      stdin=subprocess.DEVNULL, stdout=out,
                                      stderr=subprocess.STDOUT, timeout=30)
        said = cmd_log.read_text(encoding="utf-8", errors="replace")
        check("cmd runs the Startup stub", stub_run.returncode == 0,
              f"rc={stub_run.returncode} {said[:200]}")
        try:
            conn, _ = listener.accept()
            with conn:
                conn.settimeout(10)
                wire_line = conn.makefile("rb").readline(65536)
            hello = json.loads(wire_line) if wire_line.strip() else {}
            check("the stub's tray dialled the farm it was configured for",
                  hello.get("schema") == "farmd/wire/v4"
                  and len(hello.get("challenge", "")) == 64
                  and b"smoke-token-canary" not in wire_line, repr(wire_line[:200]))
        except (OSError, ValueError) as e:
            check("the stub's tray dialled the farm it was configured for",
                  False, repr(e))
        listener.close()
        # That tray may still be running where a shell took its icon.
        hwnd = tray_window()
        if hwnd:
            close_tray(hwnd)
        # Prove --launch-tray does not leak inherited stdout/stderr pipes to
        # the spawned tray (which would hang subprocess.run(..., capture_output=True)).
        r_pipe = subprocess.run(
            [str(farmd), "install", "apply", "--request", str(awkward_request), "--launch-tray"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, timeout=15,
        )
        check("install apply --launch-tray exits under captured pipe",
              r_pipe.returncode == 0 and '"binary"' in r_pipe.stdout,
              f"rc={r_pipe.returncode} err={r_pipe.stderr.strip()[:200]}")
        hwnd = tray_window()
        if hwnd:
            close_tray(hwnd)
        req["tray_autostart"] = False
        request.write_text(json.dumps(req))
        r = run(farmd, "install", "apply", "--request", str(request))
        off = json.loads(r.stdout) if r.returncode == 0 else {}
        check("autostart off removes the pair",
              off.get("status", {}).get("tray_autostart", {}).get("state") == "disabled"
              and not launcher.exists() and not stub.exists())

        # Prove running uninstall FROM the installed binary deletes itself and
        # cleans up the empty install directory without hanging a captured pipe.
        installed_bin = d / "prefix" / "bin" / "farmd.exe"
        r_un = subprocess.run(
            [str(installed_bin), "uninstall", "--prefix", str(d / "prefix"),
             "--config-dir", str(d / "config"), "--units-dir", str(d / "Startup")],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, timeout=15,
        )
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and (installed_bin.exists() or (d / "prefix").exists()):
            time.sleep(0.25)
        check("self-uninstall removes installed farmd.exe without hanging",
              r_un.returncode == 0 and not installed_bin.exists() and not (d / "prefix").exists(),
              f"rc={r_un.returncode} bin={installed_bin.exists()} prefix={(d / 'prefix').exists()} out={r_un.stdout.strip()[:200]}")

        # Interactive setup GUI (no --request): starts in setup phase,
        # exchanges its handoff code, and plans from a POSTed request.
        program_data = d / "program-data"
        machine_config = program_data / "farmd" / "config" / "client.json"
        machine_config.parent.mkdir(parents=True)
        machine_config.write_text(json.dumps({"schema": "farmd/client/v1", "client": req["client"]}),
                                  encoding="utf-8")
        setup_gui = subprocess.Popen(
            [str(farmd), "install", "gui", "--listen", "127.0.0.1:0", "--no-open"],
            env={**os.environ, "PROGRAMDATA": str(program_data), "PROGRAMFILES": str(d / "program-files"),
                 "LOCALAPPDATA": str(d / "local-app-data")},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            encoding="utf-8")
        try:
            assert setup_gui.stdout is not None
            first_line = json.loads(setup_gui.stdout.readline())
            second_line = json.loads(setup_gui.stdout.readline())
            parsed_url = urllib.parse.urlparse(second_line["installer_url"])
            gui_port = parsed_url.port or 0
            gui_code = urllib.parse.parse_qs(parsed_url.fragment)["code"][0]
            gui_host = f"Host: 127.0.0.1:{gui_port}\r\n".encode()
            check("setup gui starts in setup phase",
                  first_line.get("phase") == "setup" and gui_port > 0, str(first_line))
            st, body = http(
                gui_port, b"POST /api/handoff HTTP/1.1\r\n" + gui_host
                + f"Authorization: Bearer {gui_code}\r\nContent-Length: 0\r\n\r\n".encode())
            gui_token = json.loads(body).get("token", "") if st == 200 else ""
            check("setup gui handoff exchanges code", st == 200 and bool(gui_token), str(st))
            st, body = http(gui_port, b"GET /api/install.json HTTP/1.1\r\n" + gui_host
                            + f"Authorization: Bearer {gui_token}\r\n\r\n".encode())
            state_doc = json.loads(body) if st == 200 else {}
            check("setup gui opens on the existing machine connection",
                  state_doc.get("install_scope") == "machine"
                  and (state_doc.get("defaults") or {}).get("server_key") == SERVER_KEY)
            plan_payload = json.dumps(req).encode("utf-8")
            st, body = http(
                gui_port, b"POST /api/plan HTTP/1.1\r\n" + gui_host
                + f"Authorization: Bearer {gui_token}\r\n".encode()
                + f"Content-Length: {len(plan_payload)}\r\n\r\n".encode()
                + plan_payload)
            planned_doc = json.loads(body) if st == 200 else {}
            check("setup gui plans from posted request",
                  st == 200 and planned_doc.get("phase") == "planned",
                  f"st={st} {body[:200]!r}")
        finally:
            setup_gui.kill()
            setup_gui.wait(timeout=10)

    # The pump itself, bounded and reported rather than judged. A
    # runner without an interactive shell should refuse by name,
    # since the first icon is the one refusal that ends a tray. A
    # runner with a shell gets asked something a hung pump couldn't
    # answer: the hidden window has to belong to this process, answer
    # a sent message inside a timeout, and then quit cleanly when
    # it's closed. None of that is a click, and the note says so.
    tray = subprocess.Popen(
        [str(farmd), "tray", "--fixture", str(fixture)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        encoding="utf-8")
    hwnd, deadline = 0, time.time() + 15
    while time.time() < deadline and tray.poll() is None and not hwnd:
        hwnd = tray_window(tray.pid)
        if not hwnd:
            time.sleep(0.1)
    if tray.poll() is not None or not hwnd:
        if tray.poll() is None:
            tray.kill()
            tray.wait(timeout=10)
            check("bare tray either draws a window or refuses by name", False,
                  "it did neither inside 15s")
        else:
            err = (tray.stderr.read() if tray.stderr else "").strip()
            print(f"note bare tray exited rc={tray.returncode}: {err[:300]}")
            check("bare tray refuses by name where there's no shell",
                  tray.returncode == 1 and err.startswith("farmd: tray-"), err[:300])
    else:
        user32 = user32_dll()
        result = ctypes.c_size_t(0)
        answered = user32.SendMessageTimeoutW(
            ctypes.c_void_p(hwnd), 0, 0, 0, 0x0002, 5000,  # WM_NULL, abort if hung
            ctypes.byref(result))
        if tray.poll() is not None:
            err = (tray.stderr.read() if tray.stderr else "").strip()
            print(f"note bare tray exited rc={tray.returncode}: {err[:300]}")
            check("bare tray refuses by name where there's no shell",
                  tray.returncode == 1 and err.startswith("farmd: tray-"), err[:300])
        else:
            print("note bare tray has a window that answers; a shell took "
                  "the icon or the pump is waiting for one, and no click "
                  "was proven")
            check("bare tray pump answers a sent message", bool(answered),
                  f"SendMessageTimeoutW={answered} error={last_error()}")
            user32.PostMessageW(ctypes.c_void_p(hwnd), 0x0010, 0, 0)  # WM_CLOSE
            try:
                rc = tray.wait(timeout=10)
                check("bare tray quits when its window closes", rc == 0, f"rc={rc}")
            except subprocess.TimeoutExpired:
                check("bare tray quits when its window closes", False,
                      "still running 10s after WM_CLOSE")
                tray.kill()
                tray.wait(timeout=10)

    with tempfile.TemporaryDirectory(prefix="farmd-machine-smoke-") as directory:
        smoke_machine_tray_task(farmd, pathlib.Path(directory))

    if failures:
        print(f"windows-smoke FAIL: {failures}", file=sys.stderr)
        return 1
    print("windows-smoke ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
