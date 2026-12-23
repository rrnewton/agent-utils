"""The one judgement behind the vendored-crate dependency checks.

``check_dagrun_model_deps.py`` and ``check_testrun_core_deps.py`` ask
the same question of two crates, and they used to ask it with two
copies of the resolver.  The copies drifted the way copies do: the
model's help described testrun-core's build, twice, because nobody
had a reason to reread it.  What's genuinely different between the
checks is an allowlist and the direct set its manifest has to
declare, so that's what each script still carries; everything else
lives here.

This module isn't a command.  The scripts are, and their help says
what they judge and what their exits mean.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import stat
import subprocess
import sys
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn, TextIO

REPO_ROOT = Path(__file__).resolve().parent.parent
_TREE_LINE = re.compile(r"^(?P<name>[A-Za-z0-9_-]+) v(?P<version>\S+)(?P<rest>.*)$")
#: A usage refusal is bounded, so one very long word can't size the
#: report.  A check's own failure isn't: it carries Cargo's own words,
#: which are the diagnostic the step log exists for.
_MAX_USAGE = 2000
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
#: Every target kind Cargo writes.  The real closures carry test and
#: bench targets beside lib, so a narrower list would fail the genuine
#: tree, and anything outside this set removes build-script or
#: proc-macro evidence rather than naming a target.
_TARGET_KINDS = frozenset({
    "lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro", "bin",
    "example", "test", "bench", "custom-build"})


class CheckFailure(RuntimeError):
    """The check failed, with the reason named rather than traced back."""


@dataclass(frozen=True)
class Package:
    """One resolved package: its name, version and the target kinds it builds."""

    name: str
    version: str
    kinds: frozenset[str]
    features: frozenset[str] = frozenset()


@dataclass(frozen=True)
class DependencyCheck:
    """What one vendored crate may depend on."""

    prog: str
    script: str
    subject: str
    allowed: frozenset[str]
    build_script_allowed: frozenset[str]
    direct_allowed: frozenset[str]
    direct_manifest: str
    #: Why the direct set is exactly that set, in this subject's own
    #: words, because the model's reason says nothing about the core.
    direct_reason: str
    proc_macro_allowed: frozenset[str] = frozenset({"serde_derive"})


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling.

    Arguments that aren't UTF-8 arrive surrogateescaped, which no
    strict JSON caller can read back.  Literal text that already
    spells one of this helper's escapes gets its backslash escaped in
    turn, so a raw byte and the six characters naming it never publish
    as one word.
    """
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if 0xD800 <= ord(char) <= 0xDFFF:
            shown.append(f"\\u{ord(char):04x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0.
    """
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an exit
    the check already earned, in either direction."""
    stream = sys.stderr
    if stream is not None:
        try:
            stream.write(text)
            stream.flush()
            return
        except (OSError, ValueError):
            pass
    _write(2, text)


def _stdout(check: DependencyCheck, text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    detail = (f"[Errno {failure.errno}] {failure.strerror}"
              if failure.errno is not None and failure.strerror
              else failure.strerror or str(failure))
    _stderr(f"{check.prog}: cannot write {what} to stdout: {detail}\n")
    return False


def _jsonable(value: object) -> object:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, dict):
        return {key: _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value


def _emit(
    check: DependencyCheck, document: dict[str, object], what: str,
    *, shown: bool = False,
) -> bool:
    ready = document if shown else _jsonable(document)
    return _stdout(
        check, json.dumps(ready, sort_keys=True, allow_nan=False) + "\n", what)


def _error_document(
    check: DependencyCheck, message: str, exit_code: int,
) -> dict[str, object]:
    return {
        "schema": "dependency-check-error/v1", "check": check.prog,
        "subject": check.subject, "message": message, "exit_code": exit_code,
    }


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape.  A line the
    parser finished keeps an abbreviation instead.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []
    judged: DependencyCheck | None = None

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None or self.judged is None:
            super().print_help(file)
            return
        if not _stdout(self.judged, self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        shown = _shown(message)
        if len(shown) > _MAX_USAGE:
            shown = shown[:_MAX_USAGE - 3] + "..."
        if self.judged is not None and _json_in_argv(self.words):
            _emit(self.judged, _error_document(self.judged, shown, 2),
                  "the error document", shown=True)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {shown}\n")
        raise SystemExit(2)


def violations(check: DependencyCheck, packages: list[Package]) -> list[str]:
    """Return every rule the resolved closure breaks; empty means it holds.

    The closure stays *inside* the allowed set rather than equalling
    it, because a crate that stops needing one of the base crates
    hasn't broken anything a consumer cares about.
    """
    errors: list[str] = []
    if check.subject not in {package.name for package in packages}:
        errors.append(f"{check.subject} is missing from its own dependency tree")
    for package in sorted(packages, key=lambda item: (item.name, item.version)):
        label = f"{package.name} v{package.version}"
        if "yaml" in package.name.lower():
            errors.append(f"{label}: YAML crates are not allowed")
        if "proc-macro" in package.kinds \
                and package.name not in check.proc_macro_allowed:
            errors.append(
                f"{label}: procedural macros other than serde_derive are not allowed")
        if package.name not in check.allowed:
            errors.append(
                f"{label}: not in the allowed dependency set {sorted(check.allowed)}")
        if "custom-build" in package.kinds \
                and package.name not in check.build_script_allowed:
            errors.append(
                f"{label}: build scripts are not allowed (only {check.subject}'s "
                f"allowed base crates {sorted(check.build_script_allowed)} may have "
                f"one, and {check.subject} itself may not)")
        if package.name == check.subject and package.features:
            errors.append(
                f"{label}: declares features {sorted(package.features)}; "
                "it must have none")
    return errors


def direct_violations(check: DependencyCheck, direct: set[str]) -> list[str]:
    """Return the direct-dependency break, if any."""
    if direct == check.direct_allowed:
        return []
    return [
        f"{check.subject}: direct dependencies are {sorted(direct)}; they must be "
        f"exactly {sorted(check.direct_allowed)} ({check.direct_reason})"
    ]


def _read_regular(check: DependencyCheck, path: Path) -> str:
    """One manifest's text, judged without blocking on it."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as exc:
        raise CheckFailure(f"{check.prog}: cannot read {path}: {exc}") from exc
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise CheckFailure(f"{check.prog}: {path} is not a regular file")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 65536):
            chunks.append(chunk)
    except OSError as exc:
        raise CheckFailure(f"{check.prog}: cannot read {path}: {exc}") from exc
    finally:
        os.close(descriptor)
    try:
        return b"".join(chunks).decode("utf-8")
    except UnicodeError as exc:
        raise CheckFailure(f"{check.prog}: {path} isn't UTF-8") from exc


def _toml(check: DependencyCheck, path: Path) -> Mapping[str, object]:
    # The reader loads where a manifest is read, so the help and the
    # self-test start on Python 3.10 without tomli installed.
    if sys.version_info >= (3, 11):
        import tomllib
    else:
        try:
            import tomli as tomllib
        except ImportError as exc:
            raise CheckFailure(
                f"{check.prog}: reading {path} needs the tomli package on "
                "Python 3.10") from exc
    try:
        data: object = tomllib.loads(_read_regular(check, path))
    except ValueError as exc:
        raise CheckFailure(f"{check.prog}: {path} doesn't parse: {exc}") from exc
    if not isinstance(data, dict):
        raise CheckFailure(f"{check.prog}: {path} isn't a TOML table")
    return data


def _table(
    check: DependencyCheck, path: Path, data: Mapping[str, object],
    key: str, where: str,
) -> Mapping[str, object]:
    value = data.get(key, {})
    if not isinstance(value, dict):
        raise CheckFailure(
            f"{check.prog}: {path}: {where}{key} isn't a table")
    return value


def _declared_name(
    check: DependencyCheck, path: Path, key: str, value: object,
    workspace: Callable[[], Mapping[str, object]],
) -> str:
    """The crate one dependency entry really names, rename and all."""
    if isinstance(value, str):
        return key
    if not isinstance(value, dict):
        raise CheckFailure(
            f"{check.prog}: {path}: dependency {key!r} isn't a version or a table")
    renamed = value.get("package")
    if renamed is not None:
        if not isinstance(renamed, str) or not renamed:
            raise CheckFailure(
                f"{check.prog}: {path}: dependency {key!r} renames itself "
                "to something that isn't a crate name")
        return renamed
    if value.get("workspace") is True:
        table = _table(check, path, _table(check, path, workspace(),
                                           "workspace", ""),
                       "dependencies", "workspace.")
        if key not in table:
            raise CheckFailure(
                f"{check.prog}: {path}: dependency {key!r} inherits from the "
                "workspace, which doesn't declare it")
        inherited = table[key]
        if isinstance(inherited, dict) and inherited.get("workspace") is True:
            raise CheckFailure(
                f"{check.prog}: {path}: the workspace entry for {key!r} "
                "inherits from itself")
        return _declared_name(check, path, key, inherited, workspace)
    return key


def _direct_names(
    check: DependencyCheck, path: Path, data: Mapping[str, object],
    workspace: Callable[[], Mapping[str, object]],
) -> set[str]:
    """Every crate the manifest declares for a shipped build.

    Target-specific and build dependencies count beside the plain
    table, because ``serde`` under ``cfg(unix)`` is still a direct
    dependency and the host tree alone wouldn't say who declared it.
    Dev-dependencies don't ship, so they stay out.
    """
    tables = [_table(check, path, data, key, "")
              for key in ("dependencies", "build-dependencies")]
    targets = _table(check, path, data, "target", "")
    for target, body in targets.items():
        if not isinstance(body, dict):
            raise CheckFailure(
                f"{check.prog}: {path}: target {target!r} isn't a table")
        tables.extend(
            _table(check, path, body, key, f"target.{target}.")
            for key in ("dependencies", "build-dependencies"))
    return {_declared_name(check, path, key, value, workspace)
            for table in tables for key, value in table.items()}


def manifest_direct_dependencies(check: DependencyCheck, root: Path) -> set[str]:
    """The subject's declared direct set, read before Cargo may start.

    Both manifests are read here, the subject's and the workspace's,
    even where nothing inherits: the workspace manifest is the
    ``--manifest-path`` itself, so it wants the same regular-file
    refusal before Cargo sees it, and a lazy read would hand Cargo a
    FIFO to block on first.
    """
    path = root / check.direct_manifest
    data = _toml(check, path)
    workspace_data = _toml(check, root / "rs" / "Cargo.toml")
    return _direct_names(check, path, data, lambda: workspace_data)


def _cargo_env() -> dict[str, str]:
    """The caller's environment, without the settings that choose a closure.

    An ambient ``CARGO_BUILD_TARGET`` resolves another platform's
    tree, a source replacement redirects the registry, and ``RUSTC``
    names a compiler nobody chose here; the check would answer for a
    build that isn't the one being judged.  Dropping ``RUSTC`` while
    executing an ambient wrapper around that compiler wouldn't hold
    together, so both wrappers and the rest of ``RUSTC_*`` go with
    ``CARGO`` itself, which doesn't start with ``CARGO_``.

    The cache and the toolchain stay trusted.  ``CARGO_HOME`` stays,
    config file inside it included, because the cache is the
    toolchain's and an offline run needs it; ``RUSTUP_TOOLCHAIN`` and
    ``RUSTUP_HOME`` stay beside it, since an uninstalled toolchain
    fails closed and a caller may well pin its toolchain that way.  A
    relative cache, home or toolchain home is made absolute against
    the caller's directory, because Cargo runs from the filesystem
    root and the move would otherwise quietly point the offline
    cache somewhere else.  The PATH keeps only its absolute entries,
    so an executable planted in the tree can't answer for the tree.
    """
    dropped = {"CARGO", "RUSTC", "RUSTDOC", "RUSTFLAGS", "RUSTDOCFLAGS"}
    env = {key: value for key, value in os.environ.items()
           if key not in dropped and not key.startswith("RUSTC_")
           and not key.startswith("__CARGO")
           and not (key.startswith("CARGO_") and key != "CARGO_HOME")}
    for key in ("CARGO_HOME", "HOME", "RUSTUP_HOME"):
        value = env.get(key)
        if value and not os.path.isabs(value):
            env[key] = os.path.abspath(value)
    env["PATH"] = ":".join(
        entry for entry in os.environ.get("PATH", "").split(":")
        if entry.startswith("/"))
    return env


def _find_cargo(check: DependencyCheck, env: Mapping[str, str]) -> Path:
    for entry in env["PATH"].split(":"):
        if not entry:
            continue
        candidate = Path(entry) / "cargo"
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise CheckFailure(
        f"{check.prog}: cargo is not on an absolute PATH entry, so the "
        "dependency tree can't be resolved")


def _run_cargo(
    check: DependencyCheck, cargo: Path,
    env: Mapping[str, str], words: list[str],
) -> str:
    # The filesystem root, never the tree: Cargo discovers
    # .cargo/config.toml from its working directory upward rather
    # than from --manifest-path, so a target, source replacement or
    # wrapper written into the tree being judged, or into an ancestor
    # of it, would otherwise choose the closure this check answers
    # for.  Pinning --target alone wouldn't cover a source
    # replacement, and the manifest path is already absolute.  The
    # cargo runner runs its frontend from the root for the same
    # reason; only a config at the root itself and the trusted cache
    # can still speak.
    try:
        result = subprocess.run(
            [str(cargo), *words], cwd="/", env=dict(env),
            capture_output=True, check=False)
    except OSError as exc:
        raise CheckFailure(
            f"{check.prog}: cannot run cargo {words[0]}: {exc}") from exc
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", "replace").rstrip()
        message = (f"{check.prog}: command failed ({result.returncode}): "
                   f"cargo {' '.join(words)}")
        raise CheckFailure(f"{message}\n{detail}" if detail else message)
    try:
        return result.stdout.decode("utf-8")
    except UnicodeError as exc:
        # Replacements would quietly respell a crate, so the identity
        # half of Cargo's answer has to be UTF-8 or nothing.
        raise CheckFailure(
            f"{check.prog}: cargo {words[0]} output isn't UTF-8") from exc


def _words(check: DependencyCheck, value: object, what: str) -> list[str]:
    if not isinstance(value, list) \
            or not all(isinstance(item, str) for item in value):
        raise CheckFailure(f"{check.prog}: cargo metadata {what} isn't a list of words")
    return [item for item in value if isinstance(item, str)]


def _judged_package(
    check: DependencyCheck, raw: Mapping[str, object], name: str, version: str,
) -> Package:
    label = f"{name} v{version}"
    targets = raw.get("targets")
    if not isinstance(targets, list) or not targets:
        raise CheckFailure(
            f"{check.prog}: cargo metadata targets for {label} aren't a "
            "non-empty list, so a build script or a procedural macro "
            "could hide in the absence")
    kinds: set[str] = set()
    for target in targets:
        if not isinstance(target, dict):
            raise CheckFailure(
                f"{check.prog}: cargo metadata target for {label} isn't a table")
        here = _words(check, target.get("kind"), f"kind for {label}")
        if not here:
            raise CheckFailure(
                f"{check.prog}: cargo metadata target for {label} has no "
                "kind, which Cargo never writes")
        unknown = sorted(set(here) - _TARGET_KINDS)
        if unknown:
            raise CheckFailure(
                f"{check.prog}: cargo metadata kind {unknown} for {label} "
                "isn't a kind Cargo writes, so it can't be judged")
        kinds.update(here)
    features = raw.get("features")
    if not isinstance(features, dict):
        raise CheckFailure(
            f"{check.prog}: cargo metadata features for {label} aren't a table, "
            "so a declared feature could hide in them")
    for feature, enables in features.items():
        if not isinstance(feature, str):
            raise CheckFailure(
                f"{check.prog}: cargo metadata names a feature of {label} "
                "with something that isn't a word")
        _words(check, enables, f"feature {feature!r} of {label}")
    return Package(name, version, frozenset(kinds),
                   frozenset(str(feature) for feature in features))


def resolved_packages(check: DependencyCheck, root: Path) -> list[Package]:
    """Resolve the host closure with cargo tree, then judge its metadata.

    The tree names name-and-version pairs and the metadata has to
    describe each one exactly once: a second package under the same
    pair used to win by standing last, which is how a build script
    could hide behind a clean copy.
    """
    env = _cargo_env()
    cargo = _find_cargo(check, env)
    # Cargo runs from the filesystem root, so the one path it's handed
    # has to stand on its own.
    manifest = str(root.absolute() / "rs" / "Cargo.toml")
    tree = _run_cargo(check, cargo, env, [
        "tree", "--manifest-path", manifest, "--offline", "--locked",
        "-p", check.subject, "-e", "normal,build", "--prefix", "none",
        "--format", "{p}"])
    wanted: set[tuple[str, str]] = set()
    for line in tree.splitlines():
        line = line.strip()
        if not line:
            continue
        match = _TREE_LINE.match(line)
        if match is None:
            raise CheckFailure(
                f"{check.prog}: cannot parse cargo tree line {line!r}")
        wanted.add((match["name"], match["version"]))
    text = _run_cargo(check, cargo, env, [
        "metadata", "--manifest-path", manifest, "--offline", "--locked",
        "--format-version", "1"])
    try:
        payload: object = json.loads(text)
    except ValueError as exc:
        raise CheckFailure(
            f"{check.prog}: cargo metadata isn't JSON: {exc}") from exc
    if not isinstance(payload, dict) \
            or not isinstance(payload.get("packages"), list):
        raise CheckFailure(f"{check.prog}: cargo metadata has no package list")
    found: dict[tuple[str, str], Package] = {}
    for raw in payload["packages"]:
        if not isinstance(raw, dict):
            raise CheckFailure(
                f"{check.prog}: cargo metadata holds a package that isn't a table")
        name, version = raw.get("name"), raw.get("version")
        if not isinstance(name, str) or not name \
                or not isinstance(version, str) or not version:
            raise CheckFailure(
                f"{check.prog}: cargo metadata holds a package with no "
                "name and version")
        key = (name, version)
        if key not in wanted:
            continue
        if key in found:
            raise CheckFailure(
                f"{check.prog}: cargo metadata describes {name} v{version} "
                "twice, so the tree doesn't say which one the build gets")
        found[key] = _judged_package(check, raw, name, version)
    missing = sorted(wanted - set(found))
    if missing:
        raise CheckFailure(f"{check.prog}: cargo metadata lacks {missing}")
    return list(found.values())


def self_test(check: DependencyCheck) -> int:
    """Prove each rule rejects what it should; return how many cases ran.

    The judgements are ordinary conditions rather than asserts,
    because an optimised interpreter doesn't carry an assert at all
    and the old self-test answered ok for an allowlist it never read.
    """
    def pkg(name: str, *kinds: str, version: str = "1.0.0",
            features: tuple[str, ...] = ()) -> Package:
        return Package(name, version, frozenset(kinds or ("lib",)),
                       frozenset(features))

    good = [pkg(name, "lib", "custom-build")
            if name in check.build_script_allowed else pkg(name)
            for name in sorted(check.allowed)]
    plain = sorted(check.allowed - check.build_script_allowed
                   - {check.subject})[0]
    subject = [p for p in good if p.name != check.subject]
    cases: list[tuple[list[Package], str]] = [
        ([*good, pkg("serde_norway")], "not in the allowed"),
        ([*good, pkg("unsafe-libyaml-norway")], "YAML crates are not allowed"),
        ([*good, pkg("serde_yaml")], "YAML crates are not allowed"),
        ([*good, pkg("thiserror-impl", "proc-macro")],
         "procedural macros other than serde_derive"),
        ([pkg(check.subject, "lib", "custom-build"), *subject],
         "build scripts are not allowed"),
        ([*good, pkg(plain, "lib", "custom-build", version="2.0.0")],
         "build scripts are not allowed"),
        ([pkg(check.subject, features=("default",)), *subject], "it must have none"),
        (subject, "missing from its own dependency tree"),
    ]
    problems: list[str] = []
    if violations(check, good):
        problems.append(f"the expected tree doesn't pass: {violations(check, good)}")
    # A second version of an allowed crate is still an allowed crate,
    # and so is a closure that needs less than the whole set.
    if violations(check, [*good, pkg(plain, version="2.0.0")]):
        problems.append("a second version of an allowed crate doesn't pass")
    if violations(check, [pkg(check.subject)]):
        problems.append("a closure inside the allowed set doesn't pass")
    for packages, expected in cases:
        found = violations(check, packages)
        if not any(expected in error for error in found):
            problems.append(f"{expected!r} isn't in {found}")
    # serde_derive passes the procedural-macro rule but still needs an
    # allowlist decision.
    derive = violations(check, [*good, pkg("serde_derive", "proc-macro")])
    if not derive or any("procedural macros" in error for error in derive):
        problems.append(f"serde_derive isn't judged by the allowlist alone: {derive}")
    counted = len(cases) + 7
    if direct_violations(check, set(check.direct_allowed)):
        problems.append("the exact direct set doesn't pass")
    # An extra crate rather than serde, which the core declares itself.
    if not direct_violations(check, {*check.direct_allowed, "extra-crate"}):
        problems.append("an extra direct crate isn't refused")
    declared = _direct_names(check, Path("Cargo.toml"), {
        "dependencies": {"libc": {"package": "serde", "version": "1"}},
        "dev-dependencies": {"serde_yaml": "1"},
        "target": {"cfg(unix)": {"build-dependencies": {"itoa": "1"}}},
    }, lambda: {})
    if declared != {"serde", "itoa"}:
        problems.append(f"the manifest's own tables read as {sorted(declared)}")
    if problems:
        raise CheckFailure(
            f"{check.prog}: self-test failed: " + "; ".join(problems))
    return counted


def _rule(check: DependencyCheck) -> str:
    return (
        f"{check.prog}: the rule: {check.subject} has no build script; "
        f"its direct dependencies are exactly {sorted(check.direct_allowed)}; "
        f"its closure stays inside {sorted(check.allowed)}; no crate named like "
        f"YAML; no proc-macro but serde_derive; build scripts only in "
        f"{sorted(check.build_script_allowed)}, which ship their own.")


def run(
    check: DependencyCheck, description: str,
    argv: list[str] | None = None, root: Path = REPO_ROOT,
) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(prog=check.script, description=description,
                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    parser.judged = check
    parser.add_argument(
        "--self-test", action="store_true",
        help="check the rules on synthetic trees only, without running Cargo")
    parser.add_argument(
        "--json", action="store_true",
        help="print one dependency-check/v1 document, and answer a failure "
             "that isn't a verdict with one dependency-check-error/v1 document")
    arguments = parser.parse_args(words)
    as_json = bool(arguments.json)

    def failed(message: str, exit_code: int) -> int:
        _stderr(f"{_shown(message)}\n")
        if as_json and not _emit(check, _error_document(check, message, exit_code),
                                 "the error document"):
            return 2
        return exit_code

    try:
        if arguments.self_test:
            cases = self_test(check)
            if as_json:
                document: dict[str, object] = {
                    "schema": "dependency-check/v1", "command": "self-test",
                    "check": check.prog, "subject": check.subject, "ok": True,
                    "exit_code": 0, "cases": cases}
                return 0 if _emit(check, document, "the self-test document") else 2
            text = f"{check.prog}: self-test ok ({cases} cases)\n"
            return 0 if _stdout(check, text, "the self-test report") else 2
        # Every file this check names is a regular file before Cargo
        # starts, lock included, because Cargo ran first once and
        # blocked on a FIFO manifest the refusal never reached.
        # Another workspace member can still block it, as it would any
        # Cargo step in the gate.
        direct = manifest_direct_dependencies(check, root)
        _read_regular(check, root / "rs" / "Cargo.lock")
        packages = resolved_packages(check, root)
    except KeyboardInterrupt:
        return failed(f"{check.prog}: interrupted, so there's no verdict", 130)
    except CheckFailure as exc:
        return failed(str(exc), 1)
    errors = violations(check, packages) + direct_violations(check, direct)
    if errors:
        for error in errors:
            _stderr(f"{check.prog}: {_shown(error)}\n")
        _stderr(f"{_rule(check)}\n")
    if as_json:
        document = {
            "schema": "dependency-check/v1", "command": "check",
            "check": check.prog, "subject": check.subject,
            "ok": not errors, "exit_code": 1 if errors else 0,
            "packages": [
                {"name": p.name, "version": p.version,
                 "kinds": sorted(p.kinds), "declared_features": sorted(p.features)}
                for p in sorted(packages, key=lambda p: (p.name, p.version))],
            "direct_dependencies": sorted(direct),
            "violations": errors,
        }
        if not _emit(check, document, "the check document"):
            _stderr(f"{check.prog}: the check itself finished; only its "
                    "document didn't land\n")
            return 2
        return 1 if errors else 0
    if errors:
        return 1
    names = ", ".join(sorted(f"{p.name} v{p.version}" for p in packages))
    text = f"{check.prog}: ok - {len(packages)} packages: {names}\n"
    return 0 if _stdout(check, text, "the check report") else 2
