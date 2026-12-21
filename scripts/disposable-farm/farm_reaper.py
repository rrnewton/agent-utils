#!/usr/bin/env python3
"""Reap finished disposable farm folders down to their receipts.

A farm run folder (``farm-<label>-<sha8>`` under the scratch root) is
finished only when its runner wrote ``DONE``. The reaper deletes exactly
the disposable parts -- ``tree/`` and ``tree.tar.gz`` -- and keeps every
receipt in place: ``summary.txt``, ``logs/``, evidence, step logs, the
runner scripts, ``DONE``, and any harvest. Thinning trees by hand is what
this replaces; one host accumulated 74 GB of finished trees in two days
because cleanup depended on each lane remembering.

Harvest first, always
---------------------
Deletion is the last step, and anything going wrong earlier keeps the
folder whole. When the folder carries its own ``harvest.py`` and no
``harvest.tar.gz`` exists yet, the reaper runs that script and refuses
unless it succeeds and leaves a non-empty tarball. It then saves a
tracked-but-dirty tree diff (``git diff --binary HEAD``, staged changes
included) beside the receipts, hashes every kept regular file into
``PRESERVED.sha256``, and only then deletes, appending what it did and
why it was safe to ``RETENTION.txt``. An untracked file, a dirty
submodule, or a tree that is not a git checkout with a resolvable
``HEAD`` keeps the folder whole: a tracked diff can be saved, while
those exist only in that tree.

Safety, rechecked after the harvest and again before the deletion:

- ``DONE`` present and no ``KEEP-TREE`` marker.
- No running systemd user unit naming the folder (an exited
  ``RemainAfterExit`` unit is fine) and no process outside the reaper's
  own ancestor chain with the folder in its command line or working
  directory.
- No live mount touching the folder. The reaper reads ``/proc/mounts``
  and the loop-device list before it walks or sizes anything, so it
  never walks a mount: a mountpoint at or inside the folder, a folder
  sitting inside an Eden checkout, a tree on a different filesystem,
  and a loop-device source inside the folder are each refused by name.
- ``tree/`` is a plain directory and ``tree.tar.gz`` a plain file, not
  symlinks; deletion stays on one filesystem.

Automatic reaping after terminal
---------------------------------
The runner can't reap itself inline, because its own unit and working
directory still name the folder, and a rerun or control often reuses the
same tree shortly after ``DONE``. So the runner ships this script into
the folder root, beside ``harvest.py``, and arms one detached reaper on
exit::

    trap '[ -e "$B/DONE" ] && python3 "$B/farm_reaper.py" \\
        --detach "$(basename "$B")" || true' EXIT

``--detach`` starts a collected transient user unit that waits out a
grace period (one hour by default, measured from the newest receipt, so
a rerun that writes fresh markers earns a fresh hour) and then reaps
only when every blocker is gone. Touching ``KEEP-TREE`` in the folder,
or setting ``FARM_KEEP_TREE=1`` for the runner, keeps a tree whole for a
planned control or an inspection. A crash before ``DONE`` also keeps
everything, since that folder is the diagnosis. The detached reaper
gives up after a bounded wait and says so in its journal, and the next
manual sweep finds the folder again. Nothing here touches the standing
farmd worker, whose own retention already prunes its finished attempts.

Dry run by default. ``--apply`` deletes, ``--only NAME ...`` restricts
the run to named folders and exits 2 when any of them is kept, while a
whole-root sweep exits 0 and reports what it kept, since live runs in a
sweep are routine rather than a failure.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path.home() / "agent_scratch"
DISPOSABLE = ("tree", "tree.tar.gz")
RUNNING = {"running", "activating", "deactivating", "reloading",
           "start-pre", "start-post", "mounted"}
NAME = re.compile(r"farm-[A-Za-z0-9][A-Za-z0-9._-]*\Z")
HARVEST_TIMEOUT = 1800.0


def run(*a: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(a, capture_output=True, text=True)


def _unescape(field: str) -> str:
    return re.sub(r"\\([0-7]{3})",
                  lambda m: chr(int(m.group(1), 8)), field)


def mounts() -> list[tuple[str, str, str]]:
    """(source, mountpoint, fstype) from the kernel's own list."""
    rows = []
    for line in Path("/proc/mounts").read_text().splitlines():
        p = line.split()
        if len(p) >= 3:
            rows.append((_unescape(p[0]), _unescape(p[1]), p[2]))
    return rows


def loop_sources() -> list[str]:
    srcs = []
    for line in run("losetup", "-a").stdout.splitlines():
        if "(" in line and line.rstrip().endswith(")"):
            srcs.append(line[line.index("(") + 1:line.rindex(")")])
    return srcs


def units() -> dict[str, dict[str, str]]:
    out: dict[str, dict[str, str]] = {}
    r = run("systemctl", "--user", "list-units", "--all", "--no-pager",
            "--plain", "--no-legend")
    for line in r.stdout.splitlines():
        p = line.split()
        if len(p) >= 4:
            out[p[0]] = {"active": p[2], "sub": p[3], "desc": " ".join(p[4:])}
    return out


def _ancestors() -> set[int]:
    """This process and its parents.

    The shell that launched the reaper may well name the folder in its
    own command line, and so does the detached reaper itself; neither
    is evidence that the run is live.
    """
    pids, pid = set(), os.getpid()
    while pid > 1 and pid not in pids:
        pids.add(pid)
        try:
            stat = Path(f"/proc/{pid}/stat").read_text()
        except OSError:
            break
        pid = int(stat[stat.rindex(")") + 2:].split()[1])
    return pids


def farm_procs() -> dict[int, tuple[str, str]]:
    out = {}
    skip = _ancestors()
    for d in Path("/proc").iterdir():
        if not d.name.isdigit() or int(d.name) in skip:
            continue
        try:
            cmd = (d / "cmdline").read_bytes().replace(b"\0", b" ") \
                .decode("utf-8", "replace").strip()
            cwd = os.readlink(d / "cwd")
        except OSError:
            continue
        if "farm-" in cmd or "farm-" in cwd:
            out[int(d.name)] = (cmd, cwd)
    return out


def _inside(path: str, parent: str) -> bool:
    return path == parent or path.startswith(parent.rstrip("/") + "/")


def _names(d: Path, text: str) -> bool:
    """Does text name this folder, as a path rather than a prefix?

    A sibling like ``farm-x-1234-auto-reap.sh`` or ``farm-x-12345/``
    must not count, so the name has to end at a path boundary.
    """
    if _inside(text, str(d)):
        return True
    return re.search(r"/" + re.escape(d.name) + r"(?=/|\s|\Z)", text) is not None


def blockers(d: Path) -> list[str]:
    """Reasons this folder must be kept whole right now.

    Mounts are judged from the kernel's lists alone, before anything
    walks the folder, so a mounted folder is refused unread.
    """
    why = []
    here = str(d)
    for src, point, fstype in mounts():
        eden = src.startswith("edenfs") or "eden" in fstype
        if _inside(point, here):
            why.append(f"{'Eden ' if eden else ''}mountpoint {point} "
                       f"({fstype}, {src}) is at or inside the folder")
        elif eden and _inside(here, point):
            why.append(f"folder sits inside Eden mount {point} ({fstype})")
    for s in loop_sources():
        if _inside(s, here) or _names(d, s):
            why.append(f"loop-device source {s} lives in the folder")
    if (d / "KEEP-TREE").exists():
        why.append("KEEP-TREE marker present")
    if not (d / "DONE").is_file():
        why.append("no DONE (not terminal)")
    for unit, info in units().items():
        named = unit.startswith(d.name + ".") or unit.startswith(d.name + "-") \
            or _names(d, info["desc"])
        if named and info["sub"] in RUNNING:
            why.append(f"unit {unit} is {info['active']}/{info['sub']}")
    for pid, (cmd, cwd) in farm_procs().items():
        if _names(d, cmd) or _inside(cwd, here):
            why.append(f"process {pid} names the folder "
                       f"({cmd[:120] or cwd})")
            break
    tree, tar = d / "tree", d / "tree.tar.gz"
    if tree.is_symlink():
        why.append("tree is a symlink")
    elif tree.is_dir() and tree.stat().st_dev != d.stat().st_dev:
        why.append("tree is on a different filesystem than the folder "
                   "(a live mount the mount list didn't name)")
    if tar.is_symlink():
        why.append("tree.tar.gz is a symlink")
    return why


def du(p: Path) -> int:
    r = run("nice", "-n", "19", "du", "-sbx", "--", str(p))
    parts = r.stdout.split()
    return int(parts[0]) if parts else 0


def _receipts(d: Path) -> list[Path]:
    """Kept files and symlinks, without ever entering the tree."""
    found: list[Path] = []

    def walk(here: Path) -> None:
        for e in sorted(here.iterdir()):
            if here == d and e.name in DISPOSABLE:
                continue
            if e.is_symlink() or e.is_file():
                found.append(e)
            elif e.is_dir():
                walk(e)

    walk(d)
    return found


def preserve_hashes(d: Path) -> tuple[int, list[str]]:
    lines, links = [], []
    for p in _receipts(d):
        rel = p.relative_to(d)
        if rel.name in ("PRESERVED.sha256", "RETENTION.txt") and len(rel.parts) == 1:
            continue
        if p.is_symlink():
            links.append(f"{rel} -> {os.readlink(p)}")
        else:
            lines.append(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {rel}")
    (d / "PRESERVED.sha256").write_text("\n".join(lines) + "\n")
    return len(lines), links


def _kept(d: Path, why: list[str], actions: list[str] | None = None) -> dict[str, object]:
    row: dict[str, object] = {"name": d.name, "kept": why}
    if actions:
        row["actions"] = actions
    return row


def reap(d: Path, apply: bool) -> dict[str, object]:
    why = blockers(d)
    if why:
        return _kept(d, why)
    tree, tar = d / "tree", d / "tree.tar.gz"
    if not tree.is_dir() and not tar.exists():
        return _kept(d, ["already reaped (no tree or tree.tar.gz)"])
    if not tree.is_dir():
        return _kept(d, ["tree/ is gone but tree.tar.gz remains; its "
                         "identity can't be judged, so a person decides"])
    head = run("git", "-C", str(tree), "rev-parse", "HEAD")
    if head.returncode != 0 or not head.stdout.strip():
        return _kept(d, ["tree is not a git checkout with a resolvable "
                         "HEAD; it may be the only copy of its work"])
    treesha = run("git", "-C", str(tree), "rev-parse", "HEAD^{tree}").stdout.strip()
    status = run("git", "-C", str(tree), "status", "--porcelain").stdout
    untracked = [x for x in status.splitlines() if x.startswith("??")]
    if untracked:
        return _kept(d, [f"untracked files in tree: {untracked[:8]}"])
    if "160000" in run("git", "-C", str(tree), "diff", "--raw", "HEAD").stdout:
        return _kept(d, ["a submodule differs from HEAD; its contents "
                         "aren't in the tree diff"])
    harvest, harvest_py = d / "harvest.tar.gz", d / "harvest.py"
    if harvest.is_file() and harvest.stat().st_size == 0:
        return _kept(d, ["harvest.tar.gz is empty; nothing was harvested"])
    sizes = {n: du(d / n) for n in DISPOSABLE if (d / n).exists()}
    actions: list[str] = []
    if apply:
        if harvest_py.is_file() and not harvest.is_file():
            try:
                r = subprocess.run([sys.executable, str(harvest_py)], cwd=d,
                                   capture_output=True, text=True,
                                   timeout=HARVEST_TIMEOUT)
                said = (r.stdout + r.stderr).strip().replace("\n", "; ")[:300]
                actions.append(f"ran own harvest.py rc={r.returncode}: {said}")
                ok = r.returncode == 0
            except subprocess.TimeoutExpired:
                actions.append(f"harvest.py timed out after {int(HARVEST_TIMEOUT)}s")
                ok = False
            if not ok or not harvest.is_file() or harvest.stat().st_size == 0:
                return _kept(d, ["harvest.py failed or left no harvest; "
                                 "nothing deleted"], actions)
        elif not harvest_py.is_file() and not harvest.is_file():
            actions.append("no harvest.py in the folder; the receipts "
                           "in place are the preservation")
        if status.strip():
            diff = run("git", "-C", str(tree), "diff", "--binary", "HEAD").stdout
            (d / "reap-tree-dirty.diff").write_text(
                f"# status at reap:\n{status}\n{diff}")
            actions.append("saved reap-tree-dirty.diff "
                           "(git diff --binary HEAD)")
        # The world may have moved while the harvest ran; judge again.
        why = blockers(d)
        if why:
            return _kept(d, why, actions)
        hashed, links = preserve_hashes(d)
        why = blockers(d)  # last look, immediately before deleting
        if why:
            return _kept(d, why, actions)
        r = run("nice", "-n", "19", "ionice", "-c", "3", "rm", "-rf",
                "--one-file-system", "--", str(tree))
        if r.returncode != 0 or tree.exists():
            return _kept(d, [f"rm tree rc={r.returncode} {r.stderr[:200]}"],
                         actions)
        if tar.exists():
            tar.unlink()
        with (d / "RETENTION.txt").open("a") as f:
            f.write(
                f"reaped={time.strftime('%Y-%m-%dT%H:%M:%S%z')} "
                f"host={os.uname().nodename}\n"
                f"scope: deleted tree/ and tree.tar.gz only ({sizes})\n"
                f"kept: every receipt in place ({hashed} files hashed in "
                f"PRESERVED.sha256)\n"
                + "".join(f"kept symlink, not hashed: {x}\n" for x in links)
                + f"why-safe: DONE present, no running unit or process "
                f"naming the folder, no mount, Eden checkout or loop "
                f"source touching it, checked before the harvest, after "
                f"it, and immediately before deleting; "
                f"head={head.stdout.strip()} tree={treesha}\n"
                + "".join(a + "\n" for a in actions) + "\n")
    return {"name": d.name, "reaped_bytes": sum(sizes.values()), "sizes": sizes,
            "head": head.stdout.strip(), "tree": treesha,
            "dirty": status.strip().splitlines(), "actions": actions,
            "applied": apply}


def newest_receipt_mtime(d: Path) -> float:
    """Newest receipt write, so a rerun's fresh markers restart grace.

    Top-level files plus ``logs/`` only; the tree itself is disposable,
    and walking it is exactly what this script exists to avoid.
    """
    times = [e.stat().st_mtime for e in d.iterdir() if e.is_file()]
    logs = d / "logs"
    if logs.is_dir() and not logs.is_symlink():
        times += [e.stat().st_mtime for e in logs.iterdir() if e.is_file()]
    return max(times, default=0.0)


def wait_terminal(d: Path, grace: float, bound: float,
                  poll: float = 30.0) -> list[str]:
    """Wait until the folder is reapable and grace has passed.

    Returns the blockers still standing when the bound runs out, or an
    empty list when the folder is ready. ``KEEP-TREE`` and a missing
    ``DONE`` end the wait at once, since neither is something to
    out-wait; a live unit is, because a rerun finishing is the point.
    """
    start = time.monotonic()
    while True:
        why = blockers(d)
        if any("KEEP-TREE" in w or "no DONE" in w for w in why):
            return why
        age = time.time() - newest_receipt_mtime(d)
        if not why and age >= grace:
            return []
        if time.monotonic() - start >= bound:
            return why or [f"grace not elapsed (receipts {int(age)}s old, "
                           f"want {int(grace)}s)"]
        time.sleep(min(poll, max(0.05, bound - (time.monotonic() - start))))


def detach(name: str, root: Path, grace: float) -> int:
    if os.environ.get("FARM_KEEP_TREE", "") not in ("", "0"):
        print(f"farm-reaper: FARM_KEEP_TREE set; not arming a reaper for {name}")
        return 0
    cmd = ["systemd-run", "--user", "--collect", f"--unit=reap-{name}",
           "--description=farm reaper", "--nice=19", sys.executable,
           str(Path(__file__).resolve()), "--apply", "--root", str(root),
           "--grace-seconds", str(grace),
           "--wait-terminal", str(grace + 6 * 3600), "--only", name]
    r = subprocess.run(cmd, capture_output=True, text=True)
    print((r.stdout + r.stderr).strip())
    return r.returncode


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--apply", action="store_true",
                    help="delete (default: dry run)")
    ap.add_argument("--only", nargs="+", metavar="NAME",
                    help="restrict to these folders; exit 2 if one is kept")
    ap.add_argument("--root", default=str(ROOT))
    ap.add_argument("--detach", metavar="NAME",
                    help="arm a detached reaper for one folder and exit")
    ap.add_argument("--grace-seconds", type=float, default=None,
                    help="receipt age required before reaping "
                         "(default 3600 detached, 0 manual)")
    ap.add_argument("--wait-terminal", type=float, default=0.0, metavar="SECONDS",
                    help="wait this long for blockers and grace to clear")
    args = ap.parse_args(argv)
    root = Path(args.root)
    if args.detach:
        if not NAME.match(args.detach):
            print(f"farm-reaper: {args.detach!r} is not a farm-* folder name")
            return 2
        return detach(args.detach, root,
                      3600.0 if args.grace_seconds is None else args.grace_seconds)
    grace = 0.0 if args.grace_seconds is None else args.grace_seconds
    names: list[str] = args.only or sorted(
        p.name for p in root.glob("farm-*") if p.is_dir())
    print(f"host={os.uname().nodename} apply={args.apply} "
          f"free_before={shutil.disk_usage(root).free}", flush=True)
    rows: list[dict[str, object]] = []
    for name in names:
        d = root / name
        if not NAME.match(name) or not d.is_dir() or d.is_symlink():
            row: dict[str, object] = {"name": name,
                                      "kept": ["not a top-level farm-* directory"]}
        elif args.wait_terminal:
            why = wait_terminal(d, grace, args.wait_terminal)
            row = {"name": name, "kept": why} if why else reap(d, args.apply)
        elif grace and time.time() - newest_receipt_mtime(d) < grace:
            row = {"name": name, "kept": ["grace not elapsed"]}
        else:
            row = reap(d, args.apply)
        rows.append(row)
        print(json.dumps(row), flush=True)
    total = sum(v for r in rows
                if isinstance((v := r.get("reaped_bytes")), int))
    print(f"TOTAL reaped_folders={sum('reaped_bytes' in r for r in rows)} "
          f"kept={sum('kept' in r for r in rows)} bytes={total} "
          f"GB={total / 1e9:.2f} GiB={total / 2 ** 30:.2f}")
    print(f"free_after={shutil.disk_usage(root).free}")
    return 2 if args.only and any("kept" in r for r in rows) else 0


if __name__ == "__main__":
    raise SystemExit(main())
