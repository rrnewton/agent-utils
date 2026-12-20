#!/usr/bin/env python3
"""Strict disk usage compliance for one host. Read-only and fast.

Usage: check.py --team NAME=PROJECT_ROOT [--team ...] [--io SECONDS]
Image paths come from each team's config and the containers storage.conf,
never from constants here. --io stays opt-in because it sleeps. The report
is JSON with per-team gaps plus host gaps; it always exits 0, so callers
must judge the JSON rather than the exit code (#3330).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import socket
import subprocess
import time
from pathlib import Path
from typing import TypedDict

HOME = Path.home()


class Mount(TypedDict):
    source: str
    fstype: str
    options: str


def mounts() -> dict[str, Mount]:
    rows: dict[str, Mount] = {}
    for line in Path("/proc/mounts").read_text(encoding="utf-8", errors="replace").splitlines():
        parts = line.split()
        if len(parts) > 3:
            rows[parts[1].replace("\\040", " ")] = {
                "source": parts[0], "fstype": parts[2], "options": parts[3]
            }
    return rows


def under(path: str, roots: list[str]) -> bool:
    return any(path == root or path.startswith(root.rstrip("/") + "/") for root in roots if root)


def longest_mount(path: str, mnt: dict[str, Mount]) -> str | None:
    hits = [key for key in mnt if path == key or path.startswith(key.rstrip("/") + "/")]
    return max(hits, key=len) if hits else None


def on_image(path: str, mnt: dict[str, Mount]) -> bool:
    key = longest_mount(os.path.realpath(os.path.expanduser(path)), mnt)
    return bool(key and re.fullmatch(r"/dev/loop[0-9]+", mnt[key]["source"]))


def config_text(root: Path) -> str:
    text = ""
    for name in (".wrkslots.yml", ".wrkslots.local.yml"):
        path = root / name
        if path.exists():
            # Comments aren't configuration. A commented build_cache_root
            # once counted as configured, which is false health.
            for line in path.read_text(errors="ignore").splitlines():
                if line.lstrip().startswith("#"):
                    continue
                # An inline comment isn't a value, and a quoted # stays.
                text += re.sub(r'\s+#(?![^"]*")', " #", line).split(" #", 1)[0] + "\n"
    return text


def find(text: str, key: str) -> str | None:
    for line in text.splitlines():
        match = re.match(rf"{key}\s*[:=]\s*([^\s#,}}]+)\s*$", line)
        if match:
            return match.group(1).strip(chr(34)+chr(39))
    return None


def unit(name: str) -> dict[str, object]:
    run = subprocess.run(
        ["systemctl", "--user", "show", name,
         "-p", "LoadState,ActiveState,UnitFileState,FragmentPath"],
        capture_output=True, text=True, check=False,
    )
    if run.returncode:
        return {"error": f"systemctl exited {run.returncode}", "persistent": False}
    values: dict[str, object] = {k: v for k, v in (
        line.split("=", 1) for line in run.stdout.splitlines() if "=" in line)}
    fragment = str(values.get("FragmentPath", ""))
    values["persistent"] = bool(fragment) and "/transient/" not in fragment
    return values


def team(name: str, root_text: str, mnt: dict[str, Mount]) -> dict[str, object]:
    root = Path(os.path.expanduser(root_text))
    gaps: list[str] = []
    checks: dict[str, object] = {}
    if not (root / ".wrkslots.yml").exists():
        return {"team": name, "status": "not started",
                "gaps": ["no .wrkslots.yml"], "checks": checks}
    text = config_text(root)
    section_match = re.search(r"(?m)^worktrees_image:\s*(?:\{([^}]*)\}|\n((?:[ \t]+[^\n]*\n?)*))", text)
    raw_section = (section_match.group(1) or section_match.group(2) or "") if section_match else ""
    section = "\n".join(part.strip() for part in re.split(r"[\n,]", raw_section))
    image = find(section, "path") if section else None
    machines = re.search(r"machines[^\]]*\[([^\]]*)\]", section)
    host = socket.gethostname().split(".")[0]
    if image and machines and machines.group(1).strip() and host not in machines.group(1):
        gaps.append(f"worktrees_image scoped away from {host}: {machines.group(1).strip()}")
        image = None
    cache = find(text, "build_cache_root")
    checks["worktrees_image"] = image
    checks["build_cache_root"] = cache
    if not image:
        gaps.append("no worktrees_image section")
    # Path-aware, so a sibling project sharing a prefix can't claim this
    # team's image.
    slots_image = str(root / "worktrees/.slots-image")
    mounted = [key for key in mnt if key == slots_image or key.startswith(slots_image + "/")]
    checks["image_mounted_at"] = mounted
    if image and not mounted:
        gaps.append("worktrees image configured but not mounted")
    if not cache:
        gaps.append("build_cache_root unset, so lanes fall back to agent_scratch")
    elif not on_image(cache, mnt):
        gaps.append(f"build cache {cache} is not on a mounted image")
    profiles_path = root / ".agentctl/profiles.json"
    boxed = unboxed = headless = 0
    if not profiles_path.exists():
        gaps.append("no .agentctl/profiles.json, so no lane profile can be boxed")
    else:
        try:
            loaded: object = json.loads(profiles_path.read_text(encoding="utf-8"))
            profiles = loaded.get("profiles", {}) if isinstance(loaded, dict) else {}
            if not isinstance(profiles, dict) or not profiles:
                gaps.append("profiles.json names no profiles")
            for profile_name, value in profiles.items() if isinstance(profiles, dict) else []:
                if not isinstance(value, dict):
                    gaps.append(f"profile {profile_name} isn't a mapping")
                    continue
                if value.get("role") == "coordinator":
                    continue
                if value.get("mode") == "headless":
                    headless += 1
                if value.get("write_sandbox") is True:
                    boxed += 1
                else:
                    unboxed += 1
                del profile_name
        except (OSError, ValueError) as error:
            gaps.append(f"profiles unreadable: {error}")
    checks["lane_profiles"] = {"boxed": boxed, "unboxed": unboxed, "headless": headless}
    if unboxed:
        gaps.append(f"{unboxed} lane profiles without write_sandbox")
    if headless:
        gaps.append(f"{headless} headless profiles; headless can't take a slot yet (#3328)")
    slots = root / "worktrees/slots"
    plain = sorted(
        path.name for path in slots.iterdir()
        if path.is_dir() and str(path) not in mnt and not path.name.startswith(".")
    ) if slots.exists() else []
    checks["slots_not_image_mounts"] = plain
    if plain:
        gaps.append(f"{len(plain)} slots aren't image mounts")
    return {"team": name, "status": "compliant" if not gaps else "partial",
            "gaps": gaps, "checks": checks}


def agents(mnt: dict[str, Mount]) -> list[dict[str, object]]:
    designated = ["/proc", "/sys", "/dev", "/run", "/usr", "/lib", "/etc", "/tmp",
                  str(HOME / ".local/share/muse"), str(HOME / ".cache/dotslash")]
    rows: list[dict[str, object]] = []
    for process in Path("/proc").iterdir():
        if not process.name.isdigit():
            continue
        try:
            cmd = (process / "cmdline").read_bytes().decode(errors="ignore")
            if not any(key in cmd for key in ("muse.real", "claude_code/native", "/codex")):
                continue
            cwd = os.readlink(process / "cwd")
            outside: list[str] = []
            for fd in (process / "fd").iterdir():
                try:
                    target = os.readlink(fd)
                except OSError:
                    continue
                if target.startswith("/") and not under(target, designated) \
                        and not on_image(target, mnt):
                    outside.append(target)
        except OSError:
            continue
        rows.append({"pid": int(process.name), "cwd": cwd,
                     "cwd_in_slot": "/worktrees/slots/" in cwd,
                     "open_outside_designated": sorted(set(outside))[:12]})
    return rows


def stores(mnt: dict[str, Mount]) -> dict[str, object]:
    conf = HOME / ".config/containers/storage.conf"
    graph = (find(conf.read_text(errors="ignore"), "graphroot") or None) if conf.exists() else None
    state = HOME / ".local/state/farmd"
    return {
        "podman": {"graphroot": graph,
                   "on_mounted_image": bool(graph and on_image(graph, mnt)),
                   "default_store_still_present": (HOME / ".local/share/containers/storage").exists()},
        "farmd": {"state": str(state) if state.exists() else None,
                  # Each directory is judged on its own mount, and only
                  # directories count. A loop mounted at state/images is
                  # compliant even though state itself sits on home, while
                  # an old-images note isn't a store at all.
                  "images_in_home": [q.name for q in state.iterdir()
                                     if q.is_dir() and "images" in q.name
                                     and not on_image(str(q), mnt)]
                  if state.exists() else [],
                  "worker": unit("farmd-worker.service"),
                  "tunnel": unit("farmd-tunnel.service")},
    }


def services() -> dict[str, dict[str, object]]:
    run = subprocess.run(
        ["systemctl", "--user", "list-units", "--all", "--no-legend"],
        capture_output=True, text=True, check=False,
    )
    if run.returncode:
        return {"systemctl": {"error": f"list-units exited {run.returncode}", "persistent": False}}
    output = run.stdout
    names = [word for line in output.splitlines() for word in line.split()
             if word.endswith(".service")
             and re.search(r"(storage-|wrkslots-image|agent-watch|agentctl-watch|agentctl-slack|farmd-)", word)]
    return {name: unit(name) for name in sorted(set(names))}


def home_device() -> str | None:
    try:
        info = os.stat("/data" if Path("/data").exists() else HOME)
    except OSError:
        return None
    return f"{os.major(info.st_dev)}:{os.minor(info.st_dev)}"


def io_sample(seconds: int) -> dict[str, object]:
    """Cgroup writes by slice, with the home device read from the host.

    Loop writes also land on the underlying device, so devices can't
    separate them; cgroups can, and parents matter because children
    often lack the io controller. Deleted scopes vanish between samples
    unless a watcher keeps last-seen counters (#3330).
    """

    base = Path("/sys/fs/cgroup/user.slice")
    device = home_device()

    def read() -> dict[str, dict[str, dict[str, str]]]:
        rows: dict[str, dict[str, dict[str, str]]] = {}
        for path in base.rglob("io.stat"):
            values: dict[str, dict[str, str]] = {}
            for line in path.read_text(errors="ignore").splitlines():
                parts = line.split()
                if parts:
                    values[parts[0]] = dict(item.split("=") for item in parts[1:] if "=" in item)
            rows[str(path.parent)] = values
        return rows

    before = read()
    time.sleep(seconds)
    after = read()
    rows: dict[str, dict[str, object]] = {}
    for key in sorted(set(before) | set(after)):
        loop = home = 0
        for dev in set(before.get(key, {})) | set(after.get(key, {})):
            start = int(before.get(key, {}).get(dev, {}).get("wbytes", 0))
            end = int(after.get(key, {}).get(dev, {}).get("wbytes", start))
            if dev.startswith("7:"):
                loop += end - start
            elif dev == device:
                home += end - start
        if loop or home:
            rows[key] = {"loop_write_gb": round(loop / 1e9, 3),
                         "home_write_gb": round(home / 1e9, 3),
                         "deleted": key not in after}
    leaves = {key: value for key, value in rows.items()
              if not any(other != key and other.startswith(key + "/") for other in rows)}
    def total(key: str) -> float:
        values = [v[key] for v in leaves.values()]
        return sum(float(v) for v in values if isinstance(v, float))
    home_rate = total("home_write_gb") / max(seconds, 1)
    loop_rate = total("loop_write_gb") / max(seconds, 1)
    return {"cgroups": leaves, "home_device": device,
            "home_gb_per_s": round(home_rate, 4), "loop_gb_per_s": round(loop_rate, 4),
            "warning": "sustained direct home writes above 20 MB/s; something may build outside an image"
            if home_rate > .02 and home_rate > loop_rate else None}


def proved_top_coordinator_pid(
    roots: dict[str, str], name: str, cwd: str, proc: Path = Path("/proc")
) -> int:
    """The live pid only when designation, record, and process all agree.

    A headless coordinator carries harness_identity alone, while a relayed
    one carries custom_process_identity, so either may prove it. Pid alone
    proves nothing: the record must be running, and the process must match
    the recorded boot and kernel start time or a reused pid would inherit
    the exemption.
    """

    if not name or "/" in name or ".." in name or not cwd:
        return 0
    try:
        current_boot = (proc / "sys/kernel/random/boot_id").read_text(encoding="utf-8").strip()
    except OSError:
        return 0
    for root in roots.values():
        try:
            designation = json.loads((Path(root) / ".agentctl/coordinator.json").read_text(encoding="utf-8"))
            record = json.loads((Path(root) / ".agentctl/agents" / name / "agent.json").read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if not isinstance(designation, dict) or not isinstance(record, dict):
            continue
        if designation.get("name") != name or record.get("name") != name:
            continue
        if record.get("lifecycle") != "running":
            continue
        if os.path.realpath(str(record.get("cwd", ""))) != cwd:
            continue
        for key in ("harness_identity", "custom_process_identity"):
            identity = record.get(key)
            if not isinstance(identity, dict):
                continue
            pid = identity.get("pid")
            ticks = identity.get("starttime_ticks")
            if (not isinstance(pid, int) or isinstance(pid, bool) or pid <= 1
                    or not isinstance(ticks, int) or isinstance(ticks, bool)
                    or identity.get("boot_id") != current_boot):
                continue
            try:
                stat_text = (proc / str(pid) / "stat").read_text(encoding="utf-8")
                live_ticks = int(stat_text.rsplit(") ", 1)[1].split()[19])
            except (OSError, ValueError, IndexError):
                continue
            if live_ticks == ticks:
                return pid
    return 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--team", action="append", default=[])
    parser.add_argument("--io", type=int, default=0)
    parser.add_argument("--top-coordinator", default="")
    args = parser.parse_args()
    mnt = mounts()
    store = stores(mnt)
    service = services()
    report: dict[str, object] = {"teams": [], "stores": store, "services": service}
    # Eden list can start a daemon, so only ask when one already runs.
    pgrep = subprocess.run(["pgrep", "-x", "edenfs"], capture_output=True, check=False)
    if pgrep.returncode not in (0, 1):
        report["eden_checkouts"] = "unknown"
    elif pgrep.returncode == 0:
        try:
            run = subprocess.run(["eden", "list"], capture_output=True, text=True, timeout=30, check=False)
            report["eden_checkouts"] = len(run.stdout.splitlines()) if run.returncode == 0 else "unknown"
        except (OSError, subprocess.TimeoutExpired):
            report["eden_checkouts"] = "unknown"
    else:
        report["eden_checkouts"] = "daemon not running; not asked"
    teams: list[dict[str, object]] = []
    roots: dict[str, str] = {}
    for entry in args.team:
        name, root = entry.split("=", 1)
        roots[name] = os.path.expanduser(root)
        teams.append(team(name, root, mnt))
    report["teams"] = teams
    fleet = agents(mnt)
    for row in fleet:
        cwd = str(row["cwd"])
        row["team"] = next(
            (name for name, root in roots.items()
             if cwd == root or cwd.startswith(root.rstrip("/") + "/")),
            "unattributed",
        )
    report["agents"] = {
        "by_team": {name: {"total": sum(1 for r in fleet if r["team"] == name),
                           "outside_slots": sum(1 for r in fleet
                                                if r["team"] == name and not r["cwd_in_slot"])}
                    for name in [*roots, "unattributed"]},
        "total": len(fleet),
        "outside_slots": [r for r in fleet if not r["cwd_in_slot"]],
        "with_open_files_outside": [r for r in fleet if r["open_outside_designated"]],
    }
    # Host violations feed gaps too. A report whose teams pass while the
    # podman store sits on home and bridges are transient isn't compliant.
    host_gaps: list[str] = []
    podman = store["podman"]
    if isinstance(podman, dict) and podman.get("graphroot") and not podman.get("on_mounted_image"):
        host_gaps.append("podman graphroot isn't on a mounted image")
    if isinstance(podman, dict) and podman.get("default_store_still_present") and not podman.get("graphroot"):
        host_gaps.append("podman has no configured graphroot and its default store remains")
    transient = [name for name, value in service.items()
                 if value.get("ActiveState") == "active" and not value.get("persistent")]
    if transient:
        host_gaps.append(f"transient services won't survive reboot: {', '.join(transient[:6])}")
    if isinstance(report["eden_checkouts"], int) and report["eden_checkouts"] > 5:
        host_gaps.append(f"{report['eden_checkouts']} Eden checkouts on this host")
    exempt_name, _, exempt_cwd = args.top_coordinator.partition("=")
    exempt_cwd = os.path.realpath(os.path.expanduser(exempt_cwd)) if exempt_cwd else ""
    exempt_pid = proved_top_coordinator_pid(roots, exempt_name, exempt_cwd)
    def proved_coordinator(row: dict[str, object]) -> bool:
        if not exempt_pid or os.path.realpath(str(row["cwd"])) != exempt_cwd:
            return False
        pid = row["pid"]
        if not isinstance(pid, int):
            return False
        for _ in range(12):
            if pid == exempt_pid:
                return True
            try:
                stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
                pid = int(stat_text.rsplit(") ", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                return False
            if pid <= 1:
                return False
        return False
    outside = [r for r in fleet if not r["cwd_in_slot"] and r["team"] != "unattributed"
               and not proved_coordinator(r)]
    farmd = store["farmd"]
    if isinstance(farmd, dict) and farmd.get("images_in_home"):
        host_gaps.append(f"farmd images in home: {farmd['images_in_home']}")
    opened = [r for r in fleet if r["team"] != "unattributed" and r["open_outside_designated"] and not proved_coordinator(r)]
    if opened:
        host_gaps.append(f"{len(opened)} team agents hold files outside designated areas (inferred)")
    farmd_units = farmd if isinstance(farmd, dict) else {}
    failed_units = [n for n, v in service.items() if "error" in v] + [
        n for n in ("worker", "tunnel") if isinstance(farmd_units.get(n), dict) and "error" in farmd_units[n]]
    if failed_units:
        host_gaps.append(f"systemctl couldn't check: {', '.join(failed_units[:6])}")
    if report["eden_checkouts"] == "unknown":
        host_gaps.append("Eden couldn't be checked")
    if outside:
        host_gaps.append(f"{len(outside)} team agents aren't working in slots")
    report["gaps"] = host_gaps
    if args.io:
        report["io"] = io_sample(args.io)
    print(json.dumps(report, indent=1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
