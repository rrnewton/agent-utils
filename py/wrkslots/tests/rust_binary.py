"""Build the wrkslots differential's executable once per test process.

Every case compares the same checked-out Rust implementation with the Python
oracle. Invoking Cargo per case repeats build-directory locking and dependency
resolution; sharing the launcher's target can also replace its stamped binary.
This target belongs only to these tests. Cargo still checks source freshness
once in every new test process, including standalone pytest runs.

Run as a script, it builds the executable and prints its path. The validation
DAG does that in its own step, ``python.wrkslots.build-rust``, before any
wrkslots shard starts (#2318, the shape of #2306): the Rust differential cases
are spread over every shard, so whichever shard reached one first used to run
the release compile inside its own memory cap. Now each shard's freshness
check finds the binary current, and its cap measures the Python tests alone.

When the build's inputs are committed and match an earlier build on this host, the executable
comes from the content-keyed cache in ``tests.adapter_cache`` without running Cargo (#2340).
However it arrives — a bundle, the cache, or Cargo — it carries this checkout's provenance
stamp beside it, since the binary reads its commit from there and the cache key deliberately
leaves HEAD out.
"""

from __future__ import annotations

import functools
import json
import os
import subprocess
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path

if __package__ in (None, ""):  # run as a script: put py/ on the path for the cache module
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tests import adapter_cache, artifact_bundle  # noqa: E402

# The cache module puts scripts/ on the path for the stamping machinery,
# whose refusal this script has to name rather than trace back.
import build_stamped  # noqa: E402


REPO_ROOT = Path(__file__).resolve().parents[3]
TARGET = REPO_ROOT / "rs" / "target" / "validation-adapters" / "wrkslotsd"


def _spec(env: dict[str, str] | None = None) -> adapter_cache.Spec:
    env = dict(os.environ if env is None else env)
    env["CARGO_BUILD_JOBS"] = "2"
    return adapter_cache.Spec(
        name="wrkslotsd",
        packages=("wrkslotsd",),
        binaries=("wrkslotsd",),
        cargo_args=("build", "--release", "--locked", "-p", "wrkslotsd", "--bin", "wrkslotsd"),
        env=env,
        stamp_package="wrkslotsd",
    )


@functools.cache
def rust_wrkslotsd() -> Path:
    """Return this session's release binary, cached or freshly built, or fail the build."""
    # Bound Cargo's job parallelism (#883): a cold release build at the
    # host's default width peaked past a test shard's memory cap, while
    # two jobs keep the same binary with a much smaller build tree.
    env = dict(os.environ)
    env["CARGO_BUILD_JOBS"] = "2"
    spec = _spec(env)
    restored = artifact_bundle.restore("wrkslotsd-adapter", spec, TARGET)
    if restored is not None:
        return _one(restored, "the restored bundle")
    built = adapter_cache.fetch_or_build(spec, lambda: {"wrkslotsd": _cargo_build(env)}, TARGET)
    return _one(built, "the build")


def _one(executables: Mapping[str, Path], where: str) -> Path:
    """The wrkslotsd an arrival carries, by name rather than by position.

    A bundle and a cache entry both promise exactly the spec's binaries,
    so this should never refuse. Taking whichever value came first would
    hand the shards some other executable if that promise ever broke,
    and they'd compare the Python oracle against the wrong program.
    """
    executable = executables.get("wrkslotsd")
    if executable is None:
        raise RuntimeError(f"{where} carries no wrkslotsd, only {sorted(executables)}")
    return executable


def _cargo_build(env: dict[str, str]) -> Path:
    result = subprocess.run(
        [
            "cargo", "build", "--quiet", "--release", "--locked",
            "--manifest-path", str(REPO_ROOT / "rs" / "Cargo.toml"),
            "-p", "wrkslotsd", "--bin", "wrkslotsd", "--target-dir", str(TARGET),
            "--message-format", "json",
        ],
        cwd=REPO_ROOT, check=True, capture_output=True, text=True,
        # Leniently, at the capture site: a strict decode here raises
        # before the judging below can run, so a garbled warning fails a
        # good build and a garbled diagnostic is lost entirely.
        encoding="utf-8", errors="replace", timeout=900, env=env,
    )
    # Cargo's whole answer, judged. Returning at the first match meant a
    # wrkslotsd reported again at another path, a malformed line after it
    # and anything else Cargo had to say were never even read.
    found: Path | None = None
    for line in result.stdout.splitlines():
        if not line.strip():
            continue
        try:
            artifact: object = json.loads(line)
        except (ValueError, RecursionError):  # nested past the limit isn't JSON here
            raise RuntimeError(
                f"Cargo's JSON output holds a line that isn't JSON: {line[:200]!r}"
            ) from None
        if not isinstance(artifact, dict):
            raise RuntimeError(f"Cargo's JSON output holds a non-object line: {line[:200]!r}")
        built = artifact.get("target")
        executable = artifact.get("executable")
        if not (
            artifact.get("reason") == "compiler-artifact"
            and isinstance(built, dict)
            and built.get("name") == "wrkslotsd"
            and built.get("kind") == ["bin"]
            and isinstance(executable, str)
        ):
            continue
        path = Path(executable)
        try:
            present = path.is_file()
        except OSError:
            present = False  # a path we can't even stat is a missing executable, not a crash
        if not present:
            continue
        if found is not None and found != path:
            raise RuntimeError(
                f"Cargo reported wrkslotsd at two paths, {found} and {path}, "
                "so there's no one executable to hand the tests"
            )
        found = path
    if found is None:
        raise RuntimeError("Cargo did not report a wrkslotsd executable")
    return found

_HELP = """usage: rust_binary.py [--json] | --help

Build the wrkslots differential's Rust executable, wrkslotsd, export
it as the wrkslotsd-adapter validation artifact, and print where it
is. The validation DAG runs this with no arguments as
python.wrkslots.build-rust, before any wrkslots shard starts.

With no arguments the answer is one path per line: the exported
bundle when the export wasn't declined, the executable, and the
adapter cache's summary last. --json runs the same build and answers
with one wrkslots-adapter-build/v1 document instead, naming the
executable and the cache summary; cache notes and compiler
diagnostics stay on stderr either way.

The build restores a matching delivered bundle or cache entry before
it runs Cargo, and Cargo's own freshness check covers the rest, so a
second run is usually a check rather than a compile. However the
executable arrives it carries this checkout's provenance stamp
beside it, and a tree that moved during the build refuses rather
than stamping bytes with a commit they weren't built from.
AGENT_UTILS_ADAPTER_CACHE=off disables the cache (its limit
variables and the bundle signals are documented in
tests/adapter_cache.py and tests/artifact_bundle.py).

Exit codes: 0 when the executable is built, 1 when Cargo, the stamp,
the export, or Cargo's own answer fails, and 2 for a command line
this script doesn't take or an answer it couldn't write. A declined
bundle export still exits 0 for a standalone run, as it always has;
a DAG step that declares the artifact fails on the missing signal
instead.

Examples:
  python3 py/wrkslots/tests/rust_binary.py
  python3 py/wrkslots/tests/rust_binary.py --json
"""


def _stderr(text: str) -> None:
    try:
        sys.stderr.write(text)
        sys.stderr.flush()
    except (OSError, ValueError):
        pass  # stderr is the only place left to report it, and it's gone too


def _stdout(text: str, what: str) -> bool:
    """The answer, checked: output that can't be written doesn't keep its exit."""
    try:
        sys.stdout.write(text)
        sys.stdout.flush()
    except (OSError, ValueError) as error:
        _stderr(f"rust_binary: cannot write {what} to stdout: {error}\n")
        return False
    return True


def _fail(message: str, code: int, as_json: bool) -> int:
    if as_json:
        document = {"schema": "wrkslots-adapter-error/v1", "message": message,
                    "exit_code": code}
        if not _stdout(json.dumps(document, sort_keys=True) + "\n", "the error document"):
            _stderr(f"rust_binary: {message}\n")
            return 2
    _stderr(f"rust_binary: {message}\n")
    return code


def _diagnostics(output: str | bytes | None, errors: str | bytes | None) -> None:
    """Cargo's captured compiler diagnostics, for a build that failed.

    The build captures Cargo's output, and a DAG step must still show why
    it failed. With --message-format json the compiler's own diagnostics
    arrive on stdout, beside records nobody here needs to see again.
    """
    if isinstance(output, bytes):
        output = output.decode("utf-8", "replace")
    if isinstance(errors, bytes):
        errors = errors.decode("utf-8", "replace")
    for line in (output or "").splitlines():
        try:
            message: object = json.loads(line)
        except (ValueError, RecursionError):
            continue  # this runs inside a failure handler; nothing rescues it
        if isinstance(message, dict) and message.get("reason") == "compiler-message":
            body = message.get("message")
            if isinstance(body, dict) and isinstance(body.get("rendered"), str):
                _stderr(body["rendered"])
    _stderr(errors or "")


def main(argv: Sequence[str] = ()) -> int:
    """Build the adapter executable above and print where it is.

    The default is the empty command line rather than ``sys.argv``, so a
    test that calls ``main()`` isn't judged on pytest's own arguments;
    the script entry point below passes the real ones.
    """
    words = list(argv)
    if words in (["-h"], ["--help"]):
        return 0 if _stdout(_HELP, "the help") else 2
    as_json = "--json" in words
    if words not in ([], ["--json"]):
        # The whole line first, before any build: this script used to
        # ignore its arguments entirely, so --help and a typo each ran
        # the Cargo build and tried to export an artifact.
        repeated = words.count("--json") > 1
        message = ("--json was given more than once" if repeated
                   else f"this script doesn't take {' '.join(repr(w) for w in words)}")
        code = _fail(message, 2, as_json)
        _stderr("usage: rust_binary.py [--json] | --help\n")
        return code
    try:
        executable = rust_wrkslotsd()
        bundle = artifact_bundle.export(
            "wrkslotsd-adapter", [(_spec(), {"wrkslotsd": executable})], TARGET)
        summary = adapter_cache.summary()
    except subprocess.CalledProcessError as error:
        _diagnostics(error.stdout, error.stderr)
        return _fail(f"Cargo exited {error.returncode}", 1, as_json)
    except subprocess.TimeoutExpired as error:
        _diagnostics(error.output, error.stderr)
        limit = "its limit" if error.timeout is None else f"{error.timeout:.0f} seconds"
        return _fail(f"Cargo did not finish within {limit}", 1, as_json)
    except (OSError, RuntimeError, ValueError, build_stamped.Refusal) as error:
        # A missing Cargo, a stamp the tree moved under, an export the
        # disk refused, or Cargo's own answer not holding one wrkslotsd.
        # The stamp refusal stays a failure rather than a fallback,
        # since quietly rebuilding over it would hide the race it
        # catches; it just isn't a traceback any more.
        return _fail(str(error), 1, as_json)
    if as_json:
        document: dict[str, object] = {
            "schema": "wrkslots-adapter-build/v1",
            "bundle": None if bundle is None else str(bundle),
            "executables": {"wrkslotsd": str(executable)},
            "cache_summary": summary,
        }
        return 0 if _stdout(json.dumps(document, sort_keys=True) + "\n",
                            "the build result") else 2
    lines = [] if bundle is None else [str(bundle)]
    lines.append(str(executable))
    # Last, so the DAG step's summary line shows the cache outcome and the cache size.
    lines.append(summary)
    return 0 if _stdout("\n".join(lines) + "\n", "the build result") else 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
