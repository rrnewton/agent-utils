#!/usr/bin/env python3
"""Stamp a whole-tree farm runner whose reaper can't be copied away.

The reaper beside this file always worked; the generators around it
didn't. Each run copied the previous stage folder and replaced names
and hashes, so one lane's "reap nobody" became every later lane's
runner, reaper copy and exit trap included. This template is the one
checked-in place a generator gets its runner, its controls script and
its harvest from, and a body script supplies only the work itself::

    stage_template.py stamp --folder STAGE \\
        --run-folder ~/agent_scratch/farm-x-12345678 \\
        --commit <full sha> --body body.sh [--controls expected]
    stage_template.py controls --folder FARM --body controls.sh

The trap is the steward's proven line, verbatim
-----------------------------------------------
A nine-case dummy proof on 2026-12-22 ran the unmodified reaper
through this exact line, and this template adopts it rather than
inventing a second mechanism::

    trap '[ -e "$B/DONE" ] && python3 "$B/farm_reaper.py" --root "$(dirname "$B")" --detach "$(basename "$B")" || true' EXIT

The proof covered a finished folder reaping after the grace period, a
live process and a live unit each holding the tree, ``KEEP-TREE`` and
``FARM_KEEP_TREE=1`` preserving it, a late control whose receipts
reset the grace and rode the harvest, a late ``KEEP-TREE``, and a
runner without ``DONE`` arming nothing. The ``--root`` matters: the
reaper defaults to ``~/agent_scratch``, so a folder nested anywhere
else would otherwise judge a same-named folder at the default root.
There's no grace override, since production wants the reaper's own
hour from the newest receipt.

The template's job is guaranteeing the proof's conditions. The trap
sits immediately after ``B=``, both wrappers carry it, and a body
that reassigns ``B`` or carries its own trap gets refused at stamp
time. The stamp copies ``farm_reaper.py`` and ``harvest.py`` into the
folder before anything runs, because a missing reaper would fail
silently into the trap's ``|| true``, and the wrapper's preflight
refuses to start the body when either one, or the identity, is gone.

What the trap can't see, the template names
-------------------------------------------
The wrapper owns ``DONE`` and records the body's real exit code,
signal included, so an ordinary failure is terminal and reaps after
the grace hour with its receipts, bundle and diff preserved.
``--controls expected`` stamps ``KEEP-TREE`` with
``CONTROLS-EXPECTED`` for controls that may arrive after that hour;
the controls wrapper removes the pair when it finishes, and its own
trap then arms the reaper the first ``KEEP-TREE`` turned away. That
rearm can't fail silently. Controls need ``DONE`` before their body
runs, because a folder without it is staged, live, or crashed. The
wrapper remembers a hash of what ``DONE`` held, since comparing it
against the backup file trusted both: a link to the backup read as
unchanged and then dangled, and a rewritten backup got its code
restated as the run's. It restores only from a backup that still
hashes the same, rechecks the shipped files it checked at preflight,
and leaves a named keep rather than a folder nobody will reap.
Stamping controls into an older folder refreshes the shipped reaper
and template too, so the new wrapper doesn't promise a terminal
path the folder's old code can't keep; a waiter that process already
loaded is the reaper's argv check to refuse, since no file on disk
changes it. The reaper answers the remaining case itself. A reap unit that's still
loaded may be a waiter on its way out, or a live one that's inside
its harvest while fast controls finish, so ``--detach`` retries and
then believes only its own waiter argv for this root and folder. That
waiter doesn't need to be polling to be safe, because it waits again
whenever the folder changed under its reap and leaves
``REAPER-FAILED`` when waiting can't fix the folder.
The waiter only ends its wait early for the markers themselves,
since a process blocker quotes a command line and the shell that
launches controls has ``KEEP-TREE`` in its own guard while it
sleeps. A bare ``KEEP-TREE`` is an operator's, and no wrapper removes it;
``FARM_KEEP_TREE=1`` makes the keep bare on either wrapper, even
when controls were expected, for the same reason. A rerun clears
the last run's ``DONE`` and failure markers at start and writes
``DONE`` itself at the end, so an in-flight reaper never judges a
run by stale markers and a body can't claim a code it didn't exit
with.

A tree that doesn't hold the stamped commit gets ``UNIDENTIFIED`` and
``KEEP-TREE`` before the wrapper exits, so the trap's reaper turns
away from a folder nobody can identify. The head may legitimately sit
at the base after controls, so the check is for the commit as an
object, not for ``HEAD``. A crash before ``DONE`` (``SIGKILL``, a
reboot) runs no trap at all, and the template doesn't pretend
otherwise: the runner writes ``STARTED`` before the body, so
``classify`` can write ``CRASHED`` once nothing live names a folder
that did start, while a merely staged folder stays staged. The
reaper's sweep remains the backstop.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import re
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Protocol, cast

HERE = Path(__file__).resolve().parent
NAME = re.compile(r"farm-[A-Za-z0-9][A-Za-z0-9._-]*\Z")
COMMIT = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})\Z")
REASSIGNS_B = re.compile(r"(?m)^\s*(?:export\s+)?B=")
IDENTITY = "FARM-IDENTITY.json"
# Verbatim from the nine-case dummy proof (trap-proof.md, 2026-12-22).
# Changing a character here invalidates that proof; don't.
TRAP = ("trap '[ -e \"$B/DONE\" ] && python3 \"$B/farm_reaper.py\" "
        "--root \"$(dirname \"$B\")\" --detach \"$(basename \"$B\")\" "
        "|| true' EXIT")


class _Reaper(Protocol):
    MARKER_BLOCKERS: set[str]

    def blockers(self, d: Path) -> list[str]: ...


_FR: _Reaper | None = None


def reaper() -> _Reaper:
    """The reaper shipped beside this file, in the recipe or the folder."""
    global _FR
    if _FR is None:
        path = HERE / "farm_reaper.py"
        spec = importlib.util.spec_from_file_location("_farm_reaper_shipped", path)
        if spec is None or spec.loader is None:
            raise SystemExit(f"{path} can't be loaded; the template ships it "
                             "beside itself and refuses to judge without it")
        module = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = module
        spec.loader.exec_module(module)
        _FR = cast("_Reaper", module)
    return _FR


def _identity(d: Path) -> dict[str, object]:
    return cast("dict[str, object]", json.loads((d / IDENTITY).read_text()))


def _aux(d: Path) -> Path:
    return d.parent / f".{d.name}-aux"


# The default harvest: the receipts, never the tree or the staged
# binaries under bin/ (those stay in place; the reaper deletes only
# the tree and its tarball). A farm with its
# own evidence layout passes --harvest instead, but a farm always has
# one, because the reaper refuses a folder whose harvest can't refresh.
DEFAULT_HARVEST = '''#!/usr/bin/env python3
"""Rewrite harvest.tar.gz from the receipts, never the tree."""
import tarfile
from pathlib import Path

B = Path(__file__).resolve().parent
SKIP = {"tree", "tree.tar.gz", "harvest.tar.gz", "harvest", "bin"}
with tarfile.open(B / "harvest.tar.gz", "w:gz") as tar:
    for p in sorted(B.iterdir()):
        if p.name in SKIP or p.is_symlink():
            continue
        tar.add(p, arcname=p.name)
print("harvest", (B / "harvest.tar.gz").stat().st_size)
'''


def _run_body_bash(body: str) -> str:
    """Run a body as a child so signals still leave a terminal marker."""
    return f'''
SIGNAL=0; BODY_PID=
on_signal() {{ SIGNAL=$1; [ -n "$BODY_PID" ] && kill -TERM "$BODY_PID" 2>/dev/null; true; }}
trap 'on_signal 143' TERM
trap 'on_signal 130' INT
if [ "$SIGNAL" = 0 ]; then
  bash "$B/{body}" & BODY_PID=$!
  wait "$BODY_PID"; rc=$?
  while kill -0 "$BODY_PID" 2>/dev/null; do wait "$BODY_PID"; rc=$?; done
else rc=$SIGNAL; fi
trap - TERM INT
[ "$SIGNAL" != 0 ] && rc=$SIGNAL
'''


def _prologue(run: Path, need_tree: bool, fresh: str = "") -> str:
    tree = '''
if [ ! -d "$B/tree" ]; then
  say "controls refused: $B/tree is gone (reaped, or never staged); the receipts, harvest.tar.gz and reap-head.bundle are what remains, and a fresh farm is how controls run now"
  exit 2
fi
''' if need_tree else ""
    # The trap goes immediately after B=, exactly as proven; nothing
    # later reassigns B, because the single-quoted trap reads it at exit.
    return f'''#!/bin/bash
# Stamped by scripts/disposable-farm/stage_template.py. Edit the body
# script, not this wrapper: the wrapper owns DONE, the reaper trap and
# KEEP-TREE, so a copied stage can't quietly drop the reaper again.
set -u
B={shlex.quote(str(run))}
{TRAP}
A={shlex.quote(str(_aux(run)))}
export B A FARM_BASE="$B"
mkdir -p "$B/logs" "$A"
S="$B/summary.txt"; export S; touch "$S"
say() {{ echo "$*"; echo "$*" >> "$S"; }}
export -f say
{fresh}for f in farm_reaper.py stage_template.py harvest.py {IDENTITY}; do
  if [ ! -f "$B/$f" ]; then
    say "ABORT unidentified folder: $f is missing, so this folder wasn't stamped whole and the trap would fail silently"
    echo "missing $f" > "$B/UNIDENTIFIED"; touch "$B/KEEP-TREE"; [ -e "$B/DONE" ] || echo 2 > "$B/DONE"; exit 2
  fi
done
{tree}'''


def _terminal_guard_bash() -> str:
    """Recheck at the end what the preflight checked at the start.

    A body can delete the reaper as easily as a copy-forward stage
    could leave it out, and the trap's ``|| true`` would hide either
    one. A missing shipped file therefore gets the unidentified keep
    here, while the wrapper can still write a summary that says why.
    """
    return f'''
SHIPPED_OK=1
for f in farm_reaper.py stage_template.py harvest.py {IDENTITY}; do
  if [ ! -f "$B/$f" ]; then
    say "UNIDENTIFIED at terminal: $f is missing, so the trap can't be trusted to arm a reaper and KEEP-TREE stays"
    echo "missing $f at terminal" > "$B/UNIDENTIFIED"; touch "$B/KEEP-TREE"; SHIPPED_OK=0
  fi
done
if [ "$SHIPPED_OK" = 1 ]; then python3 "$B/stage_template.py" check-identity --folder "$B" >>"$S" 2>&1 || true; fi
'''


def runner_bash(run: Path) -> str:
    # A rerun starts un-terminal: a stale DONE would let an in-flight
    # reaper judge this run by the last one's markers, and STARTED is
    # what later tells a crashed run from a folder only staged.
    fresh = ('rm -f "$B/DONE" "$B/CRASHED" "$B/FAILED"\n'
             'echo "pid=$$ at=$(date -Is)" > "$B/STARTED"\n')
    return _prologue(run, need_tree=False, fresh=fresh) + '''
case "${FARM_KEEP_TREE:-}" in ""|0) ;; *) touch "$B/KEEP-TREE"; rm -f "$B/CONTROLS-EXPECTED"; say "FARM_KEEP_TREE set; bare KEEP-TREE stamped for the operator, and controls won't remove it";; esac
''' + _run_body_bash("farm-body.sh") + '''
if [ "$rc" != 0 ]; then echo "rc=$rc at=$(date -Is) body=farm-body.sh" > "$B/FAILED"; fi
''' + _terminal_guard_bash() + '''
echo "$rc" > "$B/.DONE.tmp.$$" && mv "$B/.DONE.tmp.$$" "$B/DONE"
say "terminal rc=$rc done=$(cat "$B/DONE")"
exit "$rc"
'''


def controls_bash(run: Path) -> str:
    return _prologue(run, need_tree=True) + '''
# Controls reuse a finished tree. Without DONE the folder is staged,
# live, or crashed, and finishing here would remove its keep while
# the trap armed no reaper at all.
if [ ! -f "$B/DONE" ]; then
  say "controls refused: $B has no DONE, so the run hasn't finished (staged, live, or crashed); classify it or run a fresh farm, because controls can't rearm a reaper for a folder that isn't terminal"
  exit 2
fi
# The wrapper remembers what DONE held, rather than believing either
# file afterwards. Comparing DONE against the backup trusted both: a
# link to the backup read as unchanged and then dangled when the
# backup went, and a rewritten backup got its code restated as the
# run's. A hash in this shell is the one copy the body can't reach.
farm_done_sha() { local h; h=$(sha256sum -- "$1" 2>/dev/null) || return 1; printf '%s' "${h%% *}"; }
DONE_SHA=$(farm_done_sha "$B/DONE")
if [ -z "$DONE_SHA" ] || ! cp "$B/DONE" "$A/DONE.controls.$$"; then
  say "controls refused: DONE couldn't be read and backed up, so the wrapper can't prove it can restore the terminal marker afterwards"
  exit 2
fi
case "${FARM_KEEP_TREE:-}" in ""|0) ;; *) touch "$B/KEEP-TREE"; rm -f "$B/CONTROLS-EXPECTED"; say "FARM_KEEP_TREE set; bare KEEP-TREE stamped for the operator, so these controls won't remove it or leave the folder without a marker";; esac
# A control protects itself even when nobody planned it; a bare
# KEEP-TREE without CONTROLS-EXPECTED is an operator's and stays.
if [ ! -e "$B/KEEP-TREE" ]; then touch "$B/KEEP-TREE" "$B/CONTROLS-EXPECTED"; fi
rm -f "$B/CONTROLS-DONE" "$B/FAILED-CONTROLS"
''' + _run_body_bash("controls-body.sh") + '''
if [ "$rc" != 0 ]; then echo "rc=$rc at=$(date -Is) body=controls-body.sh" > "$B/FAILED-CONTROLS"; fi
echo "$rc" > "$B/.CONTROLS-DONE.tmp.$$" && mv "$B/.CONTROLS-DONE.tmp.$$" "$B/CONTROLS-DONE"
# The wrapper owns DONE through the body: a body that deletes it,
# links it elsewhere or rewrites it can't turn the trap off or
# restate the run's code. DONE that still hashes as it did needs no
# backup at all, however the body treated the one under $A. Anything
# else is restored only from a backup that still holds the original,
# since a body that clobbered both would otherwise leave an invented
# code, the keep pair removed, and a trap that arms nobody.
if [ ! -f "$B/DONE" ] || [ -L "$B/DONE" ] || [ "$(farm_done_sha "$B/DONE")" != "$DONE_SHA" ]; then
  if [ -f "$A/DONE.controls.$$" ] && [ ! -L "$A/DONE.controls.$$" ] && [ "$(farm_done_sha "$A/DONE.controls.$$")" = "$DONE_SHA" ]; then
    rm -f "$B/DONE"
    # A directory where DONE was isn't removed here; the check below
    # names it instead of copying the backup inside it.
    if [ ! -e "$B/DONE" ] && [ ! -L "$B/DONE" ]; then cp "$A/DONE.controls.$$" "$B/DONE" 2>/dev/null || true; fi
  fi
  if [ -f "$B/DONE" ] && [ ! -L "$B/DONE" ] && [ "$(farm_done_sha "$B/DONE")" = "$DONE_SHA" ]; then
    say "DONE restored: the controls body moved it, and the wrapper owns the terminal marker"
  else
    say "UNIDENTIFIED at terminal: DONE couldn't be restored from the wrapper's backup, so the trap can't arm a reaper and KEEP-TREE stays"
    echo "DONE couldn't be restored after controls" > "$B/UNIDENTIFIED"; touch "$B/KEEP-TREE"
  fi
fi
rm -f "$A/DONE.controls.$$"
''' + _terminal_guard_bash() + '''
if [ -e "$B/CONTROLS-EXPECTED" ] && [ ! -e "$B/UNIDENTIFIED" ]; then rm -f "$B/CONTROLS-EXPECTED" "$B/KEEP-TREE"; fi
say "controls terminal rc=$rc"
exit "$rc"
'''


def _write(path: Path, text: str) -> None:
    path.write_text(text)
    path.chmod(0o755)


def _carries_reaper_detach(text: str) -> bool:
    """Does a command arm the reaper itself, rather than merely name it?

    ``--detach`` alone isn't the terminal path: farm bodies make their
    base controls with ``git worktree add --detach`` and move a tree
    with ``git checkout --detach``, so banning the flag refused the
    ordinary body. Line continuations join first, comment lines don't
    count, and each command on a line is judged on its own. This is a
    cooperative rail against a copied trap, not a sandbox, so a body
    that hides the script behind a variable isn't what it pretends to
    catch.
    """
    for line in text.replace("\\\n", " ").splitlines():
        if line.lstrip().startswith("#"):
            continue
        for command in re.split(r";|&&|\|\||\|", line):
            _before, found, rest = command.partition("farm_reaper.py")
            if found and re.search(r"--detach(?:\s|=|$)", rest):
                return True
    return False


def _body(source: Path) -> str:
    text = source.read_text()
    if REASSIGNS_B.search(text):
        raise SystemExit(
            f"{source} assigns B= itself; the wrapper exports B, A and S, "
            "and a body that repoints them can walk away from the folder "
            "the trap will judge at exit. Delete that line and stamp again.")
    if re.search(r"(?m)^\s*trap .*EXIT", text) \
            or _carries_reaper_detach(text):
        raise SystemExit(
            f"{source} carries its own exit trap or reaper detach; the "
            "wrapper owns the terminal path now, and two owners are how "
            "one of them gets edited away. A git --detach is work and "
            "stays welcome; only farm_reaper.py --detach is refused.")
    return text


def _ship(folder: Path) -> None:
    """One version of the shipped code in the folder, this one.

    A link where a shipped file belongs goes first, because copying
    through it would refresh whatever it points at and leave the
    folder exactly as drifted as it was.
    """
    for shipped in ("farm_reaper.py", "stage_template.py"):
        source, dest = HERE / shipped, folder / shipped
        if dest.is_symlink():
            dest.unlink()
        if source.resolve() != dest.resolve():
            shutil.copy2(source, dest)
        dest.chmod(0o755)


def stamp(folder: Path, run: Path, commit: str, body: Path,
          controls_body: Path | None = None, controls: str = "none",
          harvest: Path | None = None, label: str = "") -> dict[str, object]:
    """Write one farm folder whole: identity, reaper, wrappers, bodies."""
    if not NAME.match(run.name) or not run.is_absolute():
        raise SystemExit(f"--run-folder {run} isn't an absolute farm-* path")
    if not COMMIT.match(commit):
        raise SystemExit(f"--commit {commit!r} isn't a full commit id; an "
                         "unidentified farm is refused at stamp time, not "
                         "discovered at reap time")
    if controls not in ("none", "expected"):
        raise SystemExit("--controls is none or expected")
    # Judge everything readable before writing anything, so a refused
    # stamp doesn't leave a half-stamped folder for the next attempt.
    body_text = _body(body)
    controls_text = _body(controls_body) if controls_body else None
    harvest_text = harvest.read_text() if harvest else DEFAULT_HARVEST
    for marker in ("DONE", "CRASHED", "UNIDENTIFIED"):
        if (folder / marker).exists():
            raise SystemExit(f"{folder / marker} exists; a terminal folder "
                             "isn't restamped, a fresh farm is")
    ident: dict[str, object] = {
        "name": run.name, "run_folder": str(run), "commit": commit,
        "label": label, "controls": controls,
        "template": "scripts/disposable-farm/stage_template.py"}
    existing = folder / IDENTITY
    if existing.exists():
        try:
            same = _identity(folder) == ident
        except (OSError, ValueError):
            same = False
        if not same:
            raise SystemExit(f"{existing} names a different farm; refusing "
                             "to restamp one folder as another")
    (folder / "logs").mkdir(parents=True, exist_ok=True)
    _ship(folder)
    _write(folder / "harvest.py", harvest_text)
    _write(folder / "farm-body.sh", body_text)
    _write(folder / "run-farm.sh", runner_bash(run))
    if controls_text is not None:
        _write(folder / "controls-body.sh", controls_text)
        _write(folder / "run-controls.sh", controls_bash(run))
    if controls == "expected":
        (folder / "KEEP-TREE").touch()
        (folder / "CONTROLS-EXPECTED").touch()
    existing.write_text(json.dumps(ident, indent=1, sort_keys=True) + "\n")
    return ident


def stamp_controls(folder: Path, body: Path) -> dict[str, object]:
    """Add controls to a stamped folder, however late they were decided.

    The shipped reaper and template come along, because a folder
    stamped by an older template otherwise gets a wrapper that
    promises the current terminal path beside code that can't keep
    it -- a reaper with no waiter loop, most consequentially. The
    lane's harvest stays, and so does the runner, which a live run
    may still be reading. A waiter already in flight keeps the code
    it loaded whatever lands here, so ``--detach`` believes a
    collision only when that process's argv carries the loop.
    """
    if not (folder / IDENTITY).exists():
        raise SystemExit(f"{folder} has no {IDENTITY}; controls don't get "
                         "stamped into an unidentified folder")
    ident = _identity(folder)
    run = Path(str(ident["run_folder"]))
    controls_text = _body(body)  # judged before anything is written
    _ship(folder)
    _write(folder / "controls-body.sh", controls_text)
    _write(folder / "run-controls.sh", controls_bash(run))
    return ident


def check_identity(d: Path) -> str:
    """Mark an unidentified tree before the trap can arm a reaper on it.

    Returns the reason, or an empty string. No tree yet isn't
    unidentified -- an abort before extraction leaves the tarball,
    which the reaper keeps by name on its own.
    """
    why = ""
    try:
        ident = _identity(d)
    except (OSError, ValueError) as e:
        ident, why = {}, f"{IDENTITY} can't be read ({e})"
    if not why and ident.get("name") != d.name:
        why = f"identity names {ident.get('name')!r}, the folder is {d.name}"
    commit = ident.get("commit")
    if not why and (not isinstance(commit, str) or not COMMIT.match(commit)):
        why = f"identity commit {commit!r} isn't a full commit id"
    if not why and (d / "tree").is_dir():
        r = subprocess.run(["git", "-C", str(d / "tree"), "cat-file", "-e",
                            f"{commit}^{{commit}}"],
                           capture_output=True, text=True)
        if r.returncode != 0:
            why = (f"the tree doesn't hold the stamped commit {commit} "
                   f"as an object (git cat-file rc={r.returncode})")
    if why:
        (d / "UNIDENTIFIED").write_text(
            f"{why} at {time.strftime('%Y-%m-%dT%H:%M:%S%z')}; "
            "KEEP-TREE stamped, nothing will be deleted\n")
        (d / "KEEP-TREE").touch()
    return why


def classify(d: Path) -> dict[str, object]:
    """Name a crashed folder once nothing live names it; never delete.

    A ``SIGKILL`` or a reboot runs no trap, so this is the honest
    remainder: the sweep (or a waiter that saw the unit end) calls it,
    and ``CRASHED`` keeps the tree as the diagnosis. A folder without
    ``STARTED`` is only staged, however quiet the host is, because a
    run that never started hasn't crashed.
    """
    if not d.is_dir():
        raise SystemExit(f"{d} isn't a folder; there's nothing to classify")
    if (d / "DONE").is_file():
        return {"name": d.name, "state": "terminal"}
    if not (d / "STARTED").is_file():
        return {"name": d.name, "state": "staged"}
    # Markers go by identity, not by text: a process blocker quotes
    # a command line, and a launch shell's guard names KEEP-TREE
    # while that shell is very much alive.
    fr = reaper()
    live = [w for w in fr.blockers(d) if w not in fr.MARKER_BLOCKERS]
    if live:
        return {"name": d.name, "state": "live", "why": live}
    (d / "CRASHED").write_text(
        f"no DONE and nothing live names the folder at "
        f"{time.strftime('%Y-%m-%dT%H:%M:%S%z')}; the tree stays whole, "
        "because this folder is the diagnosis\n")
    return {"name": d.name, "state": "crashed"}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="verb", required=True)
    st = sub.add_parser("stamp", help="write a farm folder whole")
    st.add_argument("--folder", type=Path, required=True,
                    help="where the stamped files go (a stage folder counts)")
    st.add_argument("--run-folder", type=Path, default=None,
                    help="the farm-* folder on the run host (default --folder)")
    st.add_argument("--commit", required=True)
    st.add_argument("--body", type=Path, required=True)
    st.add_argument("--controls-body", type=Path, default=None)
    st.add_argument("--controls", choices=("none", "expected"),
                    default="none",
                    help="expected stamps KEEP-TREE with CONTROLS-EXPECTED, "
                         "so controls may arrive long after the grace hour")
    st.add_argument("--harvest", type=Path, default=None)
    st.add_argument("--label", default="")
    ct = sub.add_parser("controls", help="stamp controls into a farm folder")
    ct.add_argument("--folder", type=Path, required=True)
    ct.add_argument("--body", type=Path, required=True)
    for verb in ("check-identity", "classify"):
        sub.add_parser(verb).add_argument("--folder", type=Path, required=True)
    a = ap.parse_args(argv)
    if a.verb == "stamp":
        run = (a.run_folder or a.folder).expanduser()
        print(json.dumps(stamp(a.folder.expanduser(), run, a.commit, a.body,
                               a.controls_body, a.controls, a.harvest,
                               a.label), sort_keys=True))
        return 0
    if a.verb == "controls":
        print(json.dumps(stamp_controls(a.folder.expanduser(), a.body),
                         sort_keys=True))
        return 0
    folder = a.folder.expanduser()
    if a.verb == "check-identity":
        why = check_identity(folder)
        print(f"unidentified: {why}" if why else "identity holds")
        return 2 if why else 0
    print(json.dumps(classify(folder)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

