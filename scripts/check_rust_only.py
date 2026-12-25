#!/usr/bin/env python3
"""Meter the rust-primary campaign: what still needs a Python interpreter?

For every dispatched tool in `validation/editions.tsv`, this runs the tracked
dispatcher (`common/bin/<tool> --help`) with a PATH that contains every
ordinary system tool except any Python interpreter, and reports one line per
tool:

* ``ok``            -- a Rust-primary tool ran with no Python on PATH;
* ``needs-python``  -- a Python-primary tool could not run (expected today);
* ``FAIL``          -- a Rust-primary tool did not run, or a Python-primary
  tool *did* run (the PATH scrub leaked an interpreter).

The meter doubles as a regression gate: the day a Rust tool secretly grows
a Python dependency, this goes red. It judges the dispatchers with no
interpreter, engine override or interpreter variable in reach, since an
absolute `$AGENT_UTILS_PYTHON` used to hand the Python edition straight
back through the scrub, and the editions model has to name every
dispatched tool exactly once rather than metering whatever rows parsed. The agentctl subcommands the editions model records as
python-primary are listed as ``needs-python`` without being executed (one of
them starts a server). This is the campaign's progress meter
(#542 rust-primary-rust-only-check); run it in a container from
`validation/rust-only/` for the hermetic version. The functional smoke
(`validation/rust-only/smoke.sh`, #2131) is the deeper check: real flows
with known answers plus a whole-repo NOT YET verdict. `--functional`
runs it on the host against already-built release binaries and skips
by name when none are built; the smoke remains authoritative for the
functional claim and this meter for the dispatch claim.

Usage:
    python3 scripts/check_rust_only.py
    python3 scripts/check_rust_only.py --self-test
    python3 scripts/check_rust_only.py --functional [--bin-dir DIR]

Only the default binary directory may skip the functional smoke. A
directory somebody named, with `--bin-dir` or `$BIN_DIR`, has to hold
every release binary, because falling through to another directory or
to a skip answered a question nobody asked. A relative one means what
it means in the caller's directory, in either spelling: the checker
makes its candidate absolute before it runs the smoke from the
repository root, where the spelling as given could name some other
``bin`` entirely. The smoke gets the meter's own environment, too,
rather than the caller's whole one, so an ordinary PATH no longer
fails its environment flow however the tools do, and no variable
naming an interpreter outright travels beside the scrub.

Exit codes: 0 every dispatched tool matched its edition (or the
self-test passed, or the default functional binaries aren't built and
the smoke skipped by name), 1 the check failed, 2 a bad command line
or a `$BIN_DIR` set but empty, which does no work. A functional smoke
that runs answers with its own exit, mapped above 128 where a signal
ended it.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Mapping, Sequence
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
PROBE_ARGS = ("--help",)


_INTERPRETER = re.compile(
    r"(?:python|pypy)(?:[0-9]+(?:\.[0-9]+)*)?(?:[a-z]|-(?:config|dbg))?")


def is_python_name(name: str) -> bool:
    """Interpreter names the scrub removes: python, python3.12,
    python3.12-config, pypy3, and their kin, never pythonic."""
    return _INTERPRETER.fullmatch(name) is not None


def scrubbed_path(source_path: str, shim_dir: Path) -> str:
    """A PATH of symlinks to everything on `source_path` except interpreters.

    Only absolute entries count, since an empty or relative one names
    wherever the caller happened to stand, and a name is claimed only
    once its link stands, so a broken first entry can't shadow a working
    command further along the path. Only an executable file counts
    either, as it does in the smoke's scan, since command search
    skips past a plain file and a shim that claimed the name for one
    would hold a dead shell and nothing else.
    """
    seen: set[str] = set()
    for directory in source_path.split(os.pathsep):
        if not directory or not Path(directory).is_absolute():
            continue
        try:
            entries = sorted(Path(directory).iterdir())
        except OSError:
            continue
        for entry in entries:
            if entry.name in seen or is_python_name(entry.name):
                continue
            try:
                if not entry.is_file() or not os.access(entry, os.X_OK):
                    continue
                (shim_dir / entry.name).symlink_to(entry.resolve())
            except OSError:
                continue
            seen.add(entry.name)
    return str(shim_dir)


def editions_rows(tsv_text: str) -> list[tuple[str, str, str]]:
    """The editions model, judged whole before anything runs.

    A line that doesn't parse, a primary that isn't an edition, or a
    tool named twice used to be skipped or metered twice, so the meter
    could go green over a model it hadn't read.
    """
    rows: list[tuple[str, str, str]] = []
    seen: set[str] = set()
    for number, line in enumerate(tsv_text.splitlines(), start=1):
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) not in (3, 4) or not parts[0] or not parts[2]:
            raise SystemExit(
                f"check-rust-only: validation/editions.tsv line {number} "
                "isn't a tool, a primary edition and a mirror state")
        name, primary, state = parts[0], parts[1], parts[2]
        if "/" in name or name in (".", ".."):
            raise SystemExit(
                f"check-rust-only: validation/editions.tsv line {number} "
                f"names {name!r}, which isn't a tool name")
        if primary not in ("rust", "python"):
            raise SystemExit(
                f"check-rust-only: {name} is {primary!r}-primary in "
                "validation/editions.tsv, which isn't an edition")
        if name in seen:
            raise SystemExit(
                f"check-rust-only: validation/editions.tsv names {name} twice")
        seen.add(name)
        rows.append((name, primary, state))
    if not rows:
        raise SystemExit("check-rust-only: validation/editions.tsv holds no tools")
    return rows


def _read_model(path: Path, what: str) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise SystemExit(f"check-rust-only: {what} can't be read: {error}")


def _subcommand_lines(root: Path) -> list[str]:
    """The python-primary subcommands, from a model judged for shape."""
    try:
        document: object = json.loads(
            _read_model(root / "validation" / "editions.json",
                        "validation/editions.json"))
    except json.JSONDecodeError as error:
        raise SystemExit(f"check-rust-only: validation/editions.json: {error}")
    if not isinstance(document, dict) or not isinstance(document.get("tools"), list):
        raise SystemExit(
            "check-rust-only: validation/editions.json doesn't hold a tools list")
    lines: list[str] = []
    for tool in document["tools"]:
        if not isinstance(tool, dict) or not isinstance(tool.get("name"), str):
            raise SystemExit(
                "check-rust-only: validation/editions.json holds a tool "
                "without a name")
        subcommands = tool.get("subcommands", [])
        if not isinstance(subcommands, list):
            raise SystemExit(
                f"check-rust-only: {tool['name']} subcommands isn't a list")
        for item in subcommands:
            if not isinstance(item, dict) or not isinstance(item.get("name"), str):
                raise SystemExit(
                    f"check-rust-only: {tool['name']} holds a subcommand "
                    "without a name")
            lines.append(
                f"needs-python {tool['name']} {item['name']} (subcommand)")
    return lines


def probe_tools(root: Path, *, environ: Mapping[str, str]) -> tuple[list[str], list[str]]:
    """Run the meter against `root`; return (report lines, failures)."""
    rows = editions_rows(_read_model(root / "validation" / "editions.tsv",
                                     "validation/editions.tsv"))
    try:
        dispatched = {
            path.name
            for path in (root / "common" / "bin").iterdir()
            if path.is_symlink() and path.name != "engine-resolver"
        }
    except OSError as error:
        raise SystemExit(f"check-rust-only: common/bin can't be read: {error}")
    if not dispatched:
        raise SystemExit("check-rust-only: common/bin dispatches no tools")
    subcommands = _subcommand_lines(root)
    lines: list[str] = []
    failures: list[str] = []
    for name in sorted(dispatched - {row[0] for row in rows}):
        failures.append(
            f"FAIL {name}: dispatched from common/bin, but "
            "validation/editions.tsv doesn't name it")
        lines.append(failures[-1])
    ok = 0
    for name, primary, _state in rows:
        if name not in dispatched:
            continue
        try:
            result = subprocess.run(
                [str(root / "common" / "bin" / name), *PROBE_ARGS],
                cwd=root,
                capture_output=True,
                env=dict(environ),
                check=False,
                timeout=600,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            failures.append(f"FAIL {name}: the probe couldn't run: {error}")
            lines.append(failures[-1])
            continue
        if primary == "rust":
            if result.returncode == 0:
                ok += 1
                lines.append(f"ok {name}")
            else:
                failures.append(f"FAIL {name}: Rust-primary tool exited {result.returncode} with no Python on PATH")
                lines.append(failures[-1])
        else:
            if result.returncode == 0:
                failures.append(f"FAIL {name}: Python-primary tool ran with no Python on PATH (interpreter leak in the scrub?)")
                lines.append(failures[-1])
            else:
                lines.append(f"needs-python {name}")
    lines.extend(subcommands)
    total = sum(1 for name, _p, _s in rows if name in dispatched)
    rust_primary = sum(1 for name, primary, _s in rows if name in dispatched and primary == "rust")
    lines.append(
        f"rust-only meter: {ok}/{rust_primary} Rust-primary dispatched tools run with no Python on PATH; "
        f"{total - rust_primary} dispatched tools still need Python"
    )
    return lines, failures


def _probe_environ(shim: Path) -> dict[str, str]:
    """No engine override and no interpreter by another name.

    The resolver honours per-tool *_ENGINE switches and an absolute
    $AGENT_UTILS_PYTHON, either of which would judge a different dispatch
    than the default one the meter claims.
    """
    environ = {
        key: value
        for key, value in os.environ.items()
        if not key.endswith("_ENGINE")
        and not key.startswith("PYTHON")
        and key not in ("AGENT_UTILS_PYTHON", "CI_HUB_PYTHON",
                        "WRKSLOTS_PYTHON_BIN", "VIRTUAL_ENV", "BASH_ENV", "ENV")
    }
    # No PATH at all means the system default a shell or an execvp
    # search would use, rather than a shim with nothing in it; a PATH
    # set but empty stays empty, because that caller said something.
    environ["PATH"] = scrubbed_path(os.environ.get("PATH", os.defpath), shim)
    return environ


def run_check(root: Path = REPO_ROOT) -> int:
    with tempfile.TemporaryDirectory(prefix="agent-utils-rust-only-") as directory:
        shim = Path(directory) / "bin"
        shim.mkdir()
        environ = _probe_environ(shim)
        lines, failures = probe_tools(root, environ=environ)
    print("\n".join(lines))
    if failures:
        print(f"check-rust-only: {len(failures)} failure(s)", file=sys.stderr)
        return 1
    print("check-rust-only: OK")
    return 0


def _self_test() -> int:
    failures: list[str] = []
    if not is_python_name("python3.12") or is_python_name("pythonic") or not is_python_name("python"):
        failures.append("is_python_name misclassifies interpreter names")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "au"
        (root / "common" / "bin").mkdir(parents=True)
        (root / "py" / "bin").mkdir(parents=True)
        (root / "rs" / "bin").mkdir(parents=True)
        (root / "validation").mkdir(parents=True)
        resolver = REPO_ROOT / "common" / "bin" / "engine-resolver"
        shutil.copy2(resolver, root / "common" / "bin" / "engine-resolver")
        (root / "common" / "bin" / "engine-resolver").chmod(0o755)
        for tool in ("tick-hub", "wrkslots"):
            (root / "common" / "bin" / tool).symlink_to("engine-resolver")
            (root / "py" / "bin" / tool).write_text("print('py')\n")
            (root / "py" / "bin" / tool).chmod(0o755)
        rust_stub = root / "rs" / "bin" / "tick-hub"
        rust_stub.write_text("#!/bin/sh\necho rs\n")
        rust_stub.chmod(0o755)
        (root / "validation" / "editions.tsv").write_text(
            "tick-hub\trust\tparity\t\nwrkslots\tpython\tabsent\t\n"
        )
        (root / "validation" / "editions.json").write_text(
            json.dumps({"tools": [{"name": "agentctl", "subcommands": [{"name": "mcp"}]}]})
        )
        with tempfile.TemporaryDirectory() as shim_dir:
            shim = Path(shim_dir)
            environ = _probe_environ(shim)
            if (shim / "python3").exists():
                failures.append("scrubbed PATH still contains python3")
            lines, found = probe_tools(root, environ=environ)
        if found:
            failures.append(f"sandbox meter: expected no failures, got {found}")
        if "ok tick-hub" not in lines or "needs-python wrkslots" not in lines:
            failures.append(f"sandbox meter: unexpected lines {lines}")
        if not any("agentctl mcp (subcommand)" in line for line in lines):
            failures.append(f"sandbox meter: subcommand line missing from {lines}")
    # The functional host mode must skip (exit 0), never fail, when no
    # release binaries have been built.
    saved_bin = os.environ.pop("BIN_DIR", None)
    try:
        skipped = run_functional(root)
    finally:
        if saved_bin is not None:
            os.environ["BIN_DIR"] = saved_bin
    if skipped != 0:
        failures.append("functional mode: expected a named skip (exit 0) with no built binaries")
    if failures:
        print("\n".join(failures), file=sys.stderr)
        print(f"\n{len(failures)} self-test failure(s)", file=sys.stderr)
        return 1
    print("check-rust-only --self-test: PASSED (4 controls)")
    return 0


FUNCTIONAL_BINARIES = (
    "agentctl", "agent-teams", "agent-usage", "cpuset-alloc", "dagrun",
    "dirsize", "gh-paced", "herdr-agent", "herdr-run", "pr-landing-planner",
    "tick-hub", "wrkslotsd", "wrkvizd",
)


def run_functional(root: Path = REPO_ROOT, *, bin_dir: Path | None = None) -> int:
    """Host mode for the #2131 functional smoke: run validation/rust-only/smoke.sh
    against already-built release binaries when they are present.

    This is the scheduled/non-gating wiring that exists today: the rust-only
    DAG job invokes it after the meter, and it skips by name (exit 0) when
    the release binaries have not been built, so normal gates never depend
    on podman or the network. There is no separate scheduler concept for
    environment-dependent steps in the DAG yet; that gap is recorded on
    #2131. Exit status is the smoke's own: 1 on any real flow failure.

    The smoke itself never scrubs, so the checker does it here with the
    meter's environment, and the candidate becomes absolute while the
    caller's directory still gives a relative spelling its meaning.
    The smoke then runs from the repository root, as it always has,
    without that change of directory reinterpreting anything it was
    handed. Judging the binaries and the named skip comes first,
    though, since a run that does nothing needs no shell to do it with.
    """
    root = root.absolute()
    smoke = root / "validation" / "rust-only" / "smoke.sh"
    fixtures = root / "validation" / "rust-only" / "fixtures"
    if bin_dir is None and os.environ.get("BIN_DIR") == "":
        print("check-rust-only: $BIN_DIR is set but empty; name a release "
              "binary directory or unset it", file=sys.stderr)
        return 2
    named = bin_dir if bin_dir is not None else (
        Path(os.environ["BIN_DIR"]) if "BIN_DIR" in os.environ else None)
    source = "--bin-dir" if bin_dir is not None else "$BIN_DIR"
    candidate = (named if named is not None
                 else root / "rs" / "target" / "release").absolute()
    missing = [name for name in FUNCTIONAL_BINARIES
               if not (candidate / name).is_file()
               or not os.access(candidate / name, os.X_OK)]
    if missing:
        if named is not None:
            print(
                f"check-rust-only: {source} {candidate} doesn't hold every "
                f"release binary (missing or not executable: "
                f"{', '.join(missing)}); a named directory doesn't fall "
                "through to another one or to a skip", file=sys.stderr)
            return 1
        print(
            "SKIP functional smoke: release binaries not built in "
            + str(candidate)
            + " (build with `cargo build --release --locked --workspace --manifest-path rs/Cargo.toml`, "
            "or run the hermetic podman build from validation/rust-only/Containerfile)"
        )
        return 0
    if not smoke.is_file():
        print(f"check-rust-only: {smoke} is missing, so the functional "
              "smoke can't run", file=sys.stderr)
        return 1
    print(f"functional smoke: running {smoke} against {candidate}")
    with tempfile.TemporaryDirectory(prefix="agent-utils-rust-only-") as directory:
        shim = Path(directory) / "bin"
        shim.mkdir()
        env = _probe_environ(shim)
        env["BIN_DIR"] = str(candidate)
        env["SMOKE_FIXTURES"] = str(fixtures)
        try:
            result = subprocess.run(
                ["sh", str(smoke)], cwd=root, env=env, check=False, timeout=600,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            print(f"check-rust-only: the functional smoke couldn't run: {error}",
                  file=sys.stderr)
            return 1
    return result.returncode if result.returncode >= 0 else 128 - result.returncode


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="check the meter offline, then exit")
    parser.add_argument(
        "--functional",
        action="store_true",
        help="run the #2131 functional smoke against built release binaries, "
        "with Python scrubbed from PATH; skips by name (exit 0) when they "
        "are absent",
    )
    parser.add_argument("--bin-dir", default=None, metavar="DIR",
                        help="release binary directory for --functional; a relative "
                        "directory means the caller's, and a named one must hold "
                        "every binary and never skips")
    args = parser.parse_args(argv)
    if args.self_test and (args.functional or args.bin_dir is not None):
        named = "--functional" if args.functional else "--bin-dir"
        parser.error(f"{named} doesn't apply to --self-test; a line that "
                     "contradicts itself does no work")
    if args.bin_dir is not None and not args.functional:
        parser.error("--bin-dir only applies to --functional")
    if args.bin_dir is not None and not args.bin_dir:
        parser.error("--bin-dir is empty; name a release binary directory")
    if args.self_test:
        return _self_test()
    if args.functional:
        return run_functional(
            bin_dir=Path(args.bin_dir) if args.bin_dir is not None else None)
    return run_check()


if __name__ == "__main__":
    raise SystemExit(main())
