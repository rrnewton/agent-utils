"""Build the agentctl differential's executables once per test process.

Every case compares the same checked-out Rust implementation with the Python
oracle. Invoking the tracked launcher per case repeats its source-freshness
work under the shared Cargo lock, and one launch case rebuilt the release
binaries per test. This target belongs only to these tests. Cargo still
checks source freshness once in every new test process, including standalone
pytest runs.

Run as a script, it builds every executable these tests use and prints their
paths. The validation DAG does that in its own step, ``python.agentctl.build-rust``,
before either agentctl shard starts (#2306): the release compile of the
agentctl crate peaks near 3 GiB in one rustc, which a pytest shard's memory cap
must not have to cover, so each shard's freshness check finds the binaries
current and its cap measures the Python tests alone.

When the build's inputs are committed and match an earlier build on this host, the executables
come from the content-keyed cache in ``tests.adapter_cache`` without running Cargo (#2340).
"""

from __future__ import annotations

import functools
import json
import os
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

if __package__ in (None, ""):  # run as a script: put py/ on the path for the cache module
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tests import adapter_cache, artifact_bundle  # noqa: E402


REPO_ROOT = Path(__file__).resolve().parents[2]
TARGET_DIR = REPO_ROOT / "rs" / "target" / "validation-adapters" / "agentctl"


def _build(
    packages: list[str], binaries: list[str], env: dict[str, str] | None = None
) -> dict[str, Path]:
    # Bound Cargo's job parallelism (#883), as in the wrkslots helper.
    build_env = dict(os.environ if env is None else env)
    build_env["CARGO_BUILD_JOBS"] = "2"
    spec = _spec(packages, binaries, build_env)
    return artifact_bundle.restore("agentctl-adapters", spec, TARGET_DIR) or adapter_cache.fetch_or_build(
        spec, lambda: _cargo_build(packages, binaries, build_env), TARGET_DIR
    )


def _spec(packages: list[str], binaries: list[str], env: dict[str, str] | None = None) -> adapter_cache.Spec:
    build_env = dict(os.environ if env is None else env)
    build_env["CARGO_BUILD_JOBS"] = "2"
    return adapter_cache.Spec(
        name="-".join(packages), packages=tuple(packages), binaries=tuple(binaries),
        cargo_args=("build", "--release", "--locked",
                    *[item for package in packages for item in ("-p", package)]),
        env=build_env)


def _cargo_build(
    packages: list[str], binaries: list[str], build_env: dict[str, str]
) -> dict[str, Path]:
    result = subprocess.run(
        [
            "cargo", "build", "--quiet", "--release", "--locked",
            "--manifest-path", str(REPO_ROOT / "rs" / "Cargo.toml"),
            *[item for package in packages for item in ("-p", package)],
            "--target-dir", str(TARGET_DIR),
            "--message-format", "json",
        ],
        cwd=REPO_ROOT, check=True, capture_output=True, text=True,
        # Leniently, at the capture site: a strict decode here raises
        # before the judging below can call a garbled stdout what it
        # is, and it loses a garbled diagnostic on stderr entirely.
        encoding="utf-8", errors="replace", timeout=1200,
        env=build_env,
    )
    built: dict[str, Path] = {}
    for line in result.stdout.splitlines():
        if not line.strip():
            continue
        try:
            artifact: object = json.loads(line)
        except ValueError:
            raise RuntimeError(
                f"Cargo's JSON output holds a line that isn't JSON: {line[:200]!r}"
            ) from None
        if not isinstance(artifact, dict):
            raise RuntimeError(f"Cargo's JSON output holds a non-object line: {line[:200]!r}")
        target = artifact.get("target")
        executable = artifact.get("executable")
        if not (
            artifact.get("reason") == "compiler-artifact"
            and isinstance(target, dict)
            and target.get("kind") == ["bin"]
            and isinstance(target.get("name"), str)
            and target["name"] in binaries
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
        name = str(target["name"])
        if name in built and built[name] != path:
            raise RuntimeError(
                f"Cargo reported {name} at two paths, {built[name]} and {path}, "
                "so there's no one executable to hand the tests"
            )
        built[name] = path
    missing = [binary for binary in binaries if binary not in built]
    if missing:
        raise RuntimeError(f"Cargo did not report executables for {missing}")
    # Only what the spec asked for. The agentctl package declares three
    # binaries, and returning the other two made the cache publish count
    # their bytes against its cap and learn inputs from their dep-info,
    # although no spec names them and nothing copies them into an entry.
    return {binary: built[binary] for binary in binaries}


@functools.cache
def rust_agentctl() -> Path:
    """Return this session's freshly built release binary, or fail the build."""
    return _build(["agentctl"], ["agentctl"])["agentctl"]


def _fake_env() -> dict[str, str]:
    env = dict(os.environ)
    env.update({"CARGO_PROFILE_DEV_DEBUG": "line-tables-only",
                "CARGO_PROFILE_TEST_DEBUG": "line-tables-only", "CARGO_INCREMENTAL": "0"})
    return env


@functools.cache
def rust_agentctl_with_fake() -> tuple[Path, Path]:
    """The launch differential's agentctl and fake-plugin binaries, built once."""
    env = _fake_env()
    built = _build(
        ["agentctl", "chat-subscription-fake"],
        ["agentctl", "chat-subscription-fake-plugin"],
        env=env,
    )
    return built["agentctl"], built["chat-subscription-fake-plugin"]


_HELP = """usage: rust_binary.py [--json] | --help

Build the agentctl differential's Rust executables -- agentctl on its
own, then agentctl beside the fake chat plugin -- export them as the
agentctl-adapters validation artifact, and print where each one is.
The validation DAG runs this with no arguments as
python.agentctl.build-rust, before either agentctl shard starts.

With no arguments the answer is one path per line: the exported
bundle when the export wasn't declined, the three executables in
build order, and the adapter cache's summary last. --json runs the
same build and answers with one agentctl-adapter-build/v1 document
instead, naming each build's executables and the cache summary;
cache notes and compiler diagnostics stay on stderr either way.

The build restores a matching delivered bundle or cache entry
before it runs Cargo, and Cargo's own freshness check covers the
rest, so a second run is usually a check rather than a compile.
AGENT_UTILS_ADAPTER_CACHE=off disables the cache (its limit
variables and the bundle signals are documented in
tests/adapter_cache.py and tests/artifact_bundle.py).

Exit codes: 0 when every executable is built, 1 when Cargo, the
export, or Cargo's own answer fails, and 2 for a command line this
script doesn't take or an answer it couldn't write. A declined
bundle export still exits 0 for a standalone run, as it always
has; a DAG step that declares the artifact fails on the missing
signal instead.

Examples:
  python3 py/tests/rust_binary.py
  python3 py/tests/rust_binary.py --json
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
        document = {"schema": "agentctl-adapter-error/v1", "message": message,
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
        except ValueError:
            continue
        if isinstance(message, dict) and message.get("reason") == "compiler-message":
            body = message.get("message")
            if isinstance(body, dict) and isinstance(body.get("rendered"), str):
                _stderr(body["rendered"])
    _stderr(errors or "")


def main(argv: Sequence[str] = ()) -> int:
    """Build every adapter executable above and print where each one is.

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
        # both Cargo builds and exported an artifact.
        repeated = words.count("--json") > 1
        message = ("--json was given more than once" if repeated
                   else f"this script doesn't take {' '.join(repr(w) for w in words)}")
        code = _fail(message, 2, as_json)
        _stderr("usage: rust_binary.py [--json] | --help\n")
        return code
    try:
        agentctl = rust_agentctl()
        # Merge and stay quiet: the fake build below overwrites this
        # binary's path, so plain copies out first, but a delivered
        # fake spec must survive for that build to restore, and nobody
        # may be released until the complete bundle signals.
        plain = artifact_bundle.export("agentctl-adapters",
            [(_spec(["agentctl"], ["agentctl"]), {"agentctl": agentctl})],
            TARGET_DIR, merge=True, signal=False)
        launch_agentctl, fake_plugin = rust_agentctl_with_fake()
        # A declined plain export leaves nothing complete to signal.
        bundle = None if plain is None else artifact_bundle.export("agentctl-adapters", [(
            _spec(["agentctl", "chat-subscription-fake"],
                  ["agentctl", "chat-subscription-fake-plugin"], _fake_env()),
            {"agentctl": launch_agentctl, "chat-subscription-fake-plugin": fake_plugin})],
            TARGET_DIR, merge=True)
        summary = adapter_cache.summary()
    except subprocess.CalledProcessError as error:
        _diagnostics(error.stdout, error.stderr)
        return _fail(f"Cargo exited {error.returncode}", 1, as_json)
    except subprocess.TimeoutExpired as error:
        _diagnostics(error.output, error.stderr)
        limit = "its limit" if error.timeout is None else f"{error.timeout:.0f} seconds"
        return _fail(f"Cargo did not finish within {limit}", 1, as_json)
    except (OSError, RuntimeError) as error:
        # A missing Cargo, an export the disk refused, or Cargo's own
        # answer not holding what the spec asked for. Each one used to
        # reach the DAG step as a traceback.
        return _fail(str(error), 1, as_json)
    if as_json:
        document: dict[str, object] = {
            "schema": "agentctl-adapter-build/v1",
            "bundle": None if bundle is None else str(bundle),
            "builds": [
                {"spec": "agentctl", "executables": {"agentctl": str(agentctl)}},
                {"spec": "agentctl-chat-subscription-fake",
                 "executables": {"agentctl": str(launch_agentctl),
                                 "chat-subscription-fake-plugin": str(fake_plugin)}},
            ],
            "cache_summary": summary,
        }
        return 0 if _stdout(json.dumps(document, sort_keys=True) + "\n",
                            "the build result") else 2
    lines = [] if bundle is None else [str(bundle)]
    lines += [str(executable) for executable in (agentctl, launch_agentctl, fake_plugin)]
    # Last, so the DAG step's summary line shows each build's cache outcome and the cache size.
    lines.append(summary)
    return 0 if _stdout("\n".join(lines) + "\n", "the build result") else 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
