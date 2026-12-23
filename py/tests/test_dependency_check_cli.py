"""The dependency checks' command lines (#3409 dependency-check-cli).

A fake ``cargo`` drives both scripts, because the interesting cases are
the ones the real tree can't offer on demand: a renamed or
target-specific direct dependency, metadata that doesn't describe the
tree it was handed, and a Cargo that isn't there at all.  The farm's
``rust.dagrun.dagrun-model-deps`` and ``rust.dagrun.testrun-core-deps``
steps are what prove the real closures; what these cases pin is
everything around them, with the ordinary text beside every refusal.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ("check_dagrun_model_deps.py", "check_testrun_core_deps.py")
_MODEL = SCRIPTS[0]
_CORES = SCRIPTS[1]

_ORDINARY_MANIFEST = """\
[package]
name = "dagrun-model"

[dependencies]
serde_json = { version = "1", features = ["float_roundtrip"] }
testrun-core = { version = "0.1.0", path = "../testrun-core" }
libc = "0.2"
"""

_ORDINARY_CORE_MANIFEST = """\
[package]
name = "testrun-core"

[dependencies]
libc = "0.2"
serde = "1"
serde_json = "1"
"""


def _strict(text: str) -> dict[str, object]:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")

    document = json.loads(text, parse_constant=refuse)
    assert isinstance(document, dict)
    return document


def _package(
    name: str,
    kinds: tuple[str, ...] = ("lib",),
    version: str = "1.0.0",
    features: dict[str, list[str]] | None = None,
) -> dict[str, object]:
    return {
        "name": name,
        "version": version,
        "id": f"registry+https://example.invalid/#{name}@{version}",
        "targets": [{"kind": [kind]} for kind in kinds],
        "features": features or {},
    }


def _metadata(*packages: dict[str, object]) -> str:
    return json.dumps({"packages": list(packages), "workspace_members": []})


class _Fixture:
    """A throwaway tree holding copies of the scripts and a fake Cargo."""

    def __init__(self, root: Path) -> None:
        self.root = root / "repo"
        self.bin = root / "bin"
        self.ran = root / "cargo-argv.jsonl"
        (self.root / "scripts").mkdir(parents=True)
        (self.root / "rs" / "dagrun-model").mkdir(parents=True)
        (self.root / "rs" / "testrun-core").mkdir(parents=True)
        self.bin.mkdir()
        for name in (*SCRIPTS, "dependency_check.py"):
            source = REPO_ROOT / "scripts" / name
            if source.exists():
                shutil.copy(source, self.root / "scripts" / name)
        (self.root / "rs" / "Cargo.toml").write_text(
            "[workspace]\nmembers = []\n", encoding="utf-8")
        (self.root / "rs" / "Cargo.lock").write_text(
            "version = 4\n", encoding="utf-8")
        self.manifest(_ORDINARY_MANIFEST)
        self.core_manifest(_ORDINARY_CORE_MANIFEST)
        self.cargo(
            "testrun-core v1.0.0\nlibc v1.0.0\n",
            _metadata(_package("testrun-core"),
                      _package("libc", ("lib", "custom-build"))))

    def manifest(self, text: str) -> None:
        (self.root / "rs" / "dagrun-model" / "Cargo.toml").write_text(
            text, encoding="utf-8")

    def core_manifest(self, text: str) -> None:
        (self.root / "rs" / "testrun-core" / "Cargo.toml").write_text(
            text, encoding="utf-8")

    def workspace(self, text: str) -> None:
        (self.root / "rs" / "Cargo.toml").write_text(text, encoding="utf-8")

    def cargo(
        self,
        tree: str,
        metadata: str,
        *,
        tree_rc: int = 0,
        tree_err: str = "",
        tree_bytes: bytes | None = None,
        ready: Path | None = None,
    ) -> None:
        scenario = {
            "tree": tree, "metadata": metadata, "tree_rc": tree_rc,
            "tree_err": tree_err,
            "tree_bytes": None if tree_bytes is None else list(tree_bytes),
            "ready": None if ready is None else str(ready),
            "ran": str(self.ran),
        }
        (self.bin / "scenario.json").write_text(
            json.dumps(scenario), encoding="utf-8")
        program = self.bin / "cargo"
        program.write_text(
            f"#!{sys.executable}\n"
            "import json, os, sys, time\n"
            "from pathlib import Path\n"
            f"s = json.loads(Path({str(self.bin / 'scenario.json')!r}).read_text())\n"
            "with open(s['ran'], 'a', encoding='utf-8') as fh:\n"
            "    fh.write(json.dumps({'argv': sys.argv[1:], 'cwd': os.getcwd(), 'env': {\n"
            "        k: os.environ.get(k) for k in ('CARGO', 'CARGO_HOME',\n"
            "        'CARGO_BUILD_TARGET', 'CARGO_SOURCE_CRATES_IO_REPLACE_WITH',\n"
            "        'HOME', 'RUSTC', 'RUSTC_BOOTSTRAP', 'RUSTC_WRAPPER',\n"
            "        'RUSTC_WORKSPACE_WRAPPER', 'RUSTFLAGS', 'RUSTUP_HOME',\n"
            "        'RUSTUP_TOOLCHAIN', 'PATH')}}) + '\\n')\n"
            "if s['ready']:\n"
            "    Path(s['ready']).write_text('ready')\n"
            "    time.sleep(120)\n"
            "if sys.argv[1] == 'tree' and s['tree_rc']:\n"
            "    sys.stderr.write(s['tree_err'])\n"
            "    raise SystemExit(s['tree_rc'])\n"
            "if sys.argv[1] == 'tree' and s['tree_bytes'] is not None:\n"
            "    sys.stdout.buffer.write(bytes(s['tree_bytes']))\n"
            "elif sys.argv[1] == 'tree':\n"
            "    sys.stdout.write(s['tree'])\n"
            "else:\n"
            "    sys.stdout.write(s['metadata'])\n",
            encoding="utf-8")
        program.chmod(0o755)

    def env(self, **extra: str) -> dict[str, str]:
        env = {
            **os.environ,
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "PYTHONDONTWRITEBYTECODE": "1",
        }
        env.update(extra)
        return env

    def run(
        self, script: str, *words: str, python: tuple[str, ...] = (),
        **extra: str,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, *python, f"scripts/{script}", *words],
            cwd=self.root, env=self.env(**extra), text=True,
            capture_output=True, check=False, timeout=30)

    def argv(self) -> list[dict[str, object]]:
        if not self.ran.exists():
            return []
        return [json.loads(line)
                for line in self.ran.read_text(encoding="utf-8").splitlines()]


@pytest.fixture()
def fixture(tmp_path: Path) -> _Fixture:
    return _Fixture(tmp_path)


def test_help_names_the_exits_and_the_crate_it_judges(fixture: _Fixture) -> None:
    for script, subject in ((_MODEL, "dagrun-model"), (_CORES, "testrun-core")):
        done = fixture.run(script, "--help")
        assert done.returncode == 0 and done.stderr == ""
        for wanted in ("--json", "--self-test", "Exit 0", "exit 1", "exit 2",
                       "130", f"cargo build -p {subject}", f"{script} --json",
                       "filesystem root", "RUSTUP_TOOLCHAIN", "by name",
                       "another workspace member"):
            assert wanted in done.stdout, (script, wanted)
        # The model's help used to describe testrun-core's build, twice.
        assert f"none in {subject} itself" in done.stdout
    assert fixture.argv() == []


def test_usage_errors_answer_json_only_for_the_exact_flag(fixture: _Fixture) -> None:
    done = fixture.run(_CORES, "--bogus", "--json")
    assert done.returncode == 2
    document = _strict(done.stdout)
    assert document["schema"] == "dependency-check-error/v1"
    assert document["check"] == "check-testrun-core-deps"
    assert document["subject"] == "testrun-core"
    assert document["exit_code"] == 2
    message = document["message"]
    assert isinstance(message, str)
    assert "--bogus" in message and message in done.stderr
    for line in (("--json=1",), ("--bogus", "--", "--json"),
                 ("extra", "--jso"), ("--self-test=1",)):
        refused = fixture.run(_CORES, *line)
        assert refused.returncode == 2 and refused.stdout == "", line
    raw = subprocess.run(
        [os.fsencode(sys.executable),
         os.fsencode(fixture.root / "scripts" / _CORES), b"--bogus-\xff", b"--json"],
        cwd=fixture.root, env=fixture.env(), capture_output=True,
        check=False, timeout=30)
    assert raw.returncode == 2
    document = _strict(raw.stdout.decode("utf-8"))
    message = document["message"]
    assert isinstance(message, str) and "\\udcff" in message
    assert b"\\udcff" in raw.stderr and b"\xff" not in raw.stderr
    # A bad line resolves nothing.
    assert fixture.argv() == []


def test_ordinary_text_keeps_its_shape_and_json_carries_it(fixture: _Fixture) -> None:
    done = fixture.run(_CORES)
    assert done.returncode == 0 and done.stderr == ""
    assert done.stdout == (
        "check-testrun-core-deps: ok - 2 packages: libc v1.0.0, "
        "testrun-core v1.0.0\n")
    done = fixture.run(_CORES, "--json")
    assert done.returncode == 0 and done.stderr == ""
    document = _strict(done.stdout)
    assert document["schema"] == "dependency-check/v1"
    assert document["command"] == "check"
    assert document["ok"] is True and document["exit_code"] == 0
    assert document["violations"] == []
    assert document["direct_dependencies"] == ["libc", "serde", "serde_json"]
    packages = document["packages"]
    assert isinstance(packages, list)
    assert packages[0] == {
        "name": "libc", "version": "1.0.0",
        "kinds": ["custom-build", "lib"], "declared_features": []}
    # An abbreviation argparse finished keeps working, and a boolean
    # named twice is still the same line.
    assert fixture.run(_CORES, "--jso", "--json").stdout == done.stdout
    # The closure is judged inside the allowed set, not against all of
    # it: a crate that stops needing memchr hasn't broken anything.
    fixture.cargo(
        "dagrun-model v1.0.0\nserde_json v1.0.0\ntestrun-core v1.0.0\nlibc v1.0.0\n",
        _metadata(_package("dagrun-model"), _package("serde_json"),
                  _package("testrun-core"), _package("libc")))
    done = fixture.run(_MODEL, "--json")
    assert done.returncode == 0, done.stderr
    document = _strict(done.stdout)
    assert document["direct_dependencies"] == ["libc", "serde_json", "testrun-core"]
    assert fixture.run(_MODEL).stdout.startswith(
        "check-dagrun-model-deps: ok - 4 packages: dagrun-model v1.0.0, ")


def test_violations_answer_in_both_shapes(fixture: _Fixture) -> None:
    fixture.cargo(
        "testrun-core v1.0.0\nserde_yaml v1.0.0\nthiserror-impl v1.0.0\n"
        "memchr v1.0.0\nmemchr v2.0.0\n",
        _metadata(
            _package("testrun-core", features={"default": []}),
            _package("serde_yaml"), _package("thiserror-impl", ("proc-macro",)),
            _package("memchr", ("lib", "custom-build")),
            _package("memchr", version="2.0.0")))
    text = fixture.run(_CORES)
    assert text.returncode == 1 and text.stdout == ""
    for wanted in ("YAML crates are not allowed", "procedural macros",
                   "build scripts are not allowed", "it must have none",
                   "not in the allowed dependency set", "the rule:"):
        assert wanted in text.stderr, wanted
    # The rule the code judges is a subset, so the log stops claiming
    # the closure is exactly the allowed set.
    assert "its closure stays inside" in text.stderr
    done = fixture.run(_CORES, "--json")
    assert done.returncode == 1 and done.stderr == text.stderr
    document = _strict(done.stdout)
    assert document["ok"] is False and document["exit_code"] == 1
    violations = document["violations"]
    assert isinstance(violations, list) and len(violations) >= 5
    packages = document["packages"]
    assert isinstance(packages, list) and len(packages) == 5


def test_self_test_judges_even_when_asserts_are_gone(fixture: _Fixture) -> None:
    for script in SCRIPTS:
        done = fixture.run(script, "--self-test")
        assert done.returncode == 0 and done.stderr == ""
        assert re.fullmatch(r"check-[a-z-]+: self-test ok \(\d+ cases\)\n", done.stdout)
        document = _strict(fixture.run(script, "--self-test", "--json").stdout)
        assert document["command"] == "self-test" and document["ok"] is True
        cases = document["cases"]
        assert isinstance(cases, int) and cases >= 10
        assert f"({cases} cases)" in done.stdout
    assert fixture.argv() == []
    # Let the allowlist admit the crate a case expects refused.  Under
    # -O the old asserts weren't in the program at all, so this
    # answered ok; a self-test the gate can't trust is decoration.
    path = fixture.root / "scripts" / _CORES
    broken, count = re.subn(r'"memchr",', '"memchr", "serde_norway",',
                            path.read_text(encoding="utf-8"), count=1)
    assert count == 1
    path.write_text(broken, encoding="utf-8")
    for python in ((), ("-O",)):
        done = fixture.run(_CORES, "--self-test", python=python)
        assert done.returncode == 1 and done.stdout == "", python
        assert "self-test" in done.stderr and "Traceback" not in done.stderr
    done = fixture.run(_CORES, "--self-test", "--json", python=("-O",))
    assert done.returncode == 1
    assert _strict(done.stdout)["schema"] == "dependency-check-error/v1"


def test_direct_dependencies_are_the_ones_the_manifest_declares(
        fixture: _Fixture) -> None:
    fixture.cargo(
        "dagrun-model v1.0.0\nserde v1.0.0\nserde_json v1.0.0\ntestrun-core v1.0.0\n",
        _metadata(_package("dagrun-model"), _package("serde"),
                  _package("serde_json"), _package("testrun-core")))
    ordinary = _ORDINARY_MANIFEST + "\n[dev-dependencies]\nserde_yaml = \"1\"\n"
    fixture.manifest(ordinary)
    # Dev-dependencies don't ship, so they stay out of the judgement.
    assert fixture.run(_MODEL).returncode == 0
    hiding = {
        "renamed": ordinary.replace(
            'libc = "0.2"', 'libc = { package = "serde", version = "1" }'),
        "target": ordinary + "\n[target.'cfg(unix)'.dependencies]\nserde = \"1\"\n",
        "build": ordinary + "\n[build-dependencies]\nserde = \"1\"\n",
        "target-build": ordinary
        + "\n[target.'cfg(windows)'.build-dependencies]\nserde = \"1\"\n",
    }
    for label, text in hiding.items():
        fixture.manifest(text)
        done = fixture.run(_MODEL, "--json")
        assert done.returncode == 1, (label, done.stdout, done.stderr)
        assert "direct dependencies" in done.stderr, label
        assert _strict(done.stdout)["ok"] is False
    # Inheritance resolves through the workspace table, rename and all.
    fixture.manifest(ordinary.replace('libc = "0.2"', "libc = { workspace = true }"))
    fixture.workspace(
        "[workspace]\nmembers = []\n\n[workspace.dependencies]\nlibc = \"0.2\"\n")
    assert fixture.run(_MODEL).returncode == 0
    fixture.workspace(
        "[workspace]\nmembers = []\n\n[workspace.dependencies]\n"
        'libc = { package = "serde", version = "1" }\n')
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "direct dependencies" in done.stderr
    fixture.workspace("[workspace]\nmembers = []\n")
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "Traceback" not in done.stderr
    assert "libc" in done.stderr and "workspace" in done.stderr
    # Testrun-core's manifest gets the same reading, because it's the
    # only sight of a declaration the host closure can't show: the
    # tree below is clean for every case here, and only the manifest
    # speaks.  A windows-only YAML crate used to answer clean.
    fixture.cargo(
        "testrun-core v1.0.0\nlibc v1.0.0\nserde v1.0.0\nserde_json v1.0.0\n",
        _metadata(_package("testrun-core"), _package("libc"),
                  _package("serde"), _package("serde_json")))
    core = _ORDINARY_CORE_MANIFEST + "\n[dev-dependencies]\nserde_yaml = \"1\"\n"
    fixture.core_manifest(core)
    assert fixture.run(_CORES).returncode == 0
    hiding_core = {
        "windows": core
        + "\n[target.'cfg(windows)'.dependencies]\nserde_yaml = \"1\"\n",
        "build": core + "\n[build-dependencies]\nevil = \"1\"\n",
        "renamed": core.replace(
            'libc = "0.2"', 'libc = { package = "serde_yaml", version = "1" }'),
        "missing": core.replace('serde = "1"\n', ""),
    }
    for label, text in hiding_core.items():
        fixture.core_manifest(text)
        done = fixture.run(_CORES, "--json")
        assert done.returncode == 1, (label, done.stdout, done.stderr)
        assert "direct dependencies" in done.stderr, label
        document = _strict(done.stdout)
        assert document["ok"] is False
        if label == "windows":
            assert document["direct_dependencies"] == [
                "libc", "serde", "serde_json", "serde_yaml"]
            # The parenthetical is the subject's own, not the model's.
            assert "transitively via testrun-core" not in done.stderr


def test_metadata_that_doesnt_describe_the_tree_fails_by_name(
        fixture: _Fixture) -> None:
    tree = "testrun-core v1.0.0\nmemchr v1.0.0\n"
    shapes = {
        # The clean copy used to win by standing last.
        "ambiguous": _metadata(
            _package("testrun-core"), _package("memchr", ("lib", "custom-build")),
            _package("memchr")),
        "features-list": _metadata(
            {"name": "testrun-core", "version": "1.0.0",
             "targets": [{"kind": ["lib"]}], "features": ["default"]},
            _package("memchr")),
        "targets-word": _metadata(
            {"name": "testrun-core", "version": "1.0.0", "targets": "nope",
             "features": {}},
            _package("memchr")),
        "kind-word": _metadata(
            {"name": "testrun-core", "version": "1.0.0",
             "targets": [{"kind": "custom-build"}], "features": {}},
            _package("memchr")),
        # Empty and unknown kinds are shapes Cargo never writes, and
        # each one removes exactly the build-script and proc-macro
        # evidence this check exists to read, in the subject and in a
        # base crate alike.
        "no-targets": _metadata(
            {"name": "testrun-core", "version": "1.0.0",
             "targets": [], "features": {}},
            _package("memchr")),
        "no-targets-base": _metadata(
            _package("testrun-core"),
            {"name": "memchr", "version": "1.0.0",
             "targets": [], "features": {}}),
        "empty-kind": _metadata(
            {"name": "testrun-core", "version": "1.0.0",
             "targets": [{"kind": []}], "features": {}},
            _package("memchr")),
        "empty-kind-base": _metadata(
            _package("testrun-core"),
            {"name": "memchr", "version": "1.0.0",
             "targets": [{"kind": ["lib"]}, {"kind": []}], "features": {}}),
        "custom-build-underscored": _metadata(
            _package("testrun-core"), _package("memchr", ("custom_build",))),
        "proc-macro-underscored": _metadata(
            _package("testrun-core", ("proc_macro",)), _package("memchr")),
        "unknown-beside-lib": _metadata(
            _package("testrun-core", ("lib", "surprise")), _package("memchr")),
        "missing": _metadata(_package("testrun-core")),
        "not-a-list": json.dumps({"packages": {}}),
        "package-word": json.dumps({"packages": ["testrun-core"]}),
        "no-name": _metadata({"version": "1.0.0", "targets": [], "features": {}}),
    }
    for label, metadata in shapes.items():
        fixture.cargo(tree, metadata)
        done = fixture.run(_CORES, "--json")
        assert done.returncode == 1, (label, done.stdout)
        assert "Traceback" not in done.stderr, label
        document = _strict(done.stdout)
        assert document["schema"] == "dependency-check-error/v1", label
        message = document["message"]
        assert isinstance(message, str) and message in done.stderr
    fixture.cargo(tree, shapes["ambiguous"])
    assert "memchr" in fixture.run(_CORES).stderr
    # The real closures carry test and bench targets beside lib, so
    # the kind list can't be narrower than Cargo's own.
    fixture.cargo(tree, _metadata(
        _package("testrun-core", ("lib", "test", "bench")),
        _package("memchr", ("lib", "test", "bench", "example"))))
    done = fixture.run(_CORES, "--json")
    assert done.returncode == 0, done.stderr
    packages = _strict(done.stdout)["packages"]
    assert isinstance(packages, list)
    assert packages[0]["kinds"] == ["bench", "example", "lib", "test"]


def test_cargo_failures_keep_the_check_exit(fixture: _Fixture) -> None:
    fixture.cargo("", "", tree_rc=101, tree_err="error: the lock file moved\n")
    done = fixture.run(_CORES)
    assert done.returncode == 1 and done.stdout == ""
    assert "command failed (101)" in done.stderr
    assert "the lock file moved" in done.stderr and "Traceback" not in done.stderr
    fixture.cargo("", "", tree_bytes=b"testrun-core v1 \xff\n")
    done = fixture.run(_CORES, "--json")
    assert done.returncode == 1 and "Traceback" not in done.stderr
    assert "isn't UTF-8" in done.stderr
    fixture.cargo("testrun-core v1.0.0\n", "not json")
    done = fixture.run(_CORES)
    assert done.returncode == 1 and "cargo metadata" in done.stderr
    assert "Traceback" not in done.stderr
    fixture.cargo("garbage line here\n", _metadata())
    done = fixture.run(_CORES)
    assert done.returncode == 1 and "cannot parse cargo tree line" in done.stderr
    # Cargo missing, and Cargo only where a relative entry points: a
    # planted executable in the tree being judged doesn't get to
    # answer for it.
    shutil.copy(fixture.bin / "cargo", fixture.root / "cargo")
    for path in (str(fixture.root / "nowhere"), f"./:{fixture.root}/nowhere", f":{fixture.root}/nowhere"):
        done = fixture.run(_CORES, PATH=path)
        assert done.returncode == 1, path
        assert "absolute PATH" in done.stderr and "Traceback" not in done.stderr


def test_ambient_cargo_settings_dont_choose_the_closure(fixture: _Fixture) -> None:
    # Cargo discovers .cargo/config.toml from its working directory
    # upward, which is how a target written into the tree being
    # judged resolved another platform's closure with real Cargo.
    # The fake can't read a config, so the case pins where Cargo ran
    # with configs planted in the tree as the ordinary-looking case.
    for place in (fixture.root / ".cargo", fixture.root / "rs" / ".cargo"):
        place.mkdir()
        (place / "config.toml").write_text(
            '[build]\ntarget = "x86_64-pc-windows-msvc"\n', encoding="utf-8")
    done = fixture.run(
        _CORES, CARGO="/elsewhere/cargo",
        CARGO_BUILD_TARGET="x86_64-pc-windows-msvc",
        CARGO_SOURCE_CRATES_IO_REPLACE_WITH="elsewhere",
        CARGO_HOME="cache-here", HOME="home-here", RUSTUP_HOME="rustup-here",
        RUSTUP_TOOLCHAIN="pinned", RUSTC="/elsewhere/evil",
        RUSTC_BOOTSTRAP="1", RUSTC_WRAPPER="/elsewhere/wrap",
        RUSTC_WORKSPACE_WRAPPER="/elsewhere/wrap-too", RUSTFLAGS="-Znope",
        PATH=f"./:{fixture.bin}:/usr/bin:/bin")
    assert done.returncode == 0, done.stderr
    rows = fixture.argv()
    assert len(rows) == 2
    for row in rows:
        # The filesystem root, never the tree or anywhere inside it,
        # so neither planted config nor an ancestor's can speak.  The
        # manifest path Cargo is handed stays absolute.
        assert row["cwd"] == "/"
        argv = row["argv"]
        assert isinstance(argv, list)
        manifest = argv[argv.index("--manifest-path") + 1]
        assert manifest == str(fixture.root.resolve() / "rs" / "Cargo.toml")
        env = row["env"]
        assert isinstance(env, dict)
        for dropped in ("CARGO", "CARGO_BUILD_TARGET",
                        "CARGO_SOURCE_CRATES_IO_REPLACE_WITH", "RUSTC",
                        "RUSTC_BOOTSTRAP", "RUSTC_WRAPPER",
                        "RUSTC_WORKSPACE_WRAPPER", "RUSTFLAGS"):
            assert env[dropped] is None, dropped
        # The cache and the toolchain stay trusted, and a relative
        # one is made absolute first or the move would quietly point
        # the offline cache somewhere else.
        here = fixture.root.resolve()
        assert env["CARGO_HOME"] == str(here / "cache-here")
        assert env["HOME"] == str(here / "home-here")
        assert env["RUSTUP_HOME"] == str(here / "rustup-here")
        assert env["RUSTUP_TOOLCHAIN"] == "pinned"
        path = env["PATH"]
        assert isinstance(path, str)
        assert all(entry.startswith("/") for entry in path.split(":"))
    # An absolute cache doesn't move at all.
    fixture.ran.unlink()
    done = fixture.run(_CORES, CARGO_HOME="/somewhere/cache")
    assert done.returncode == 0, done.stderr
    for row in fixture.argv():
        env = row["env"]
        assert isinstance(env, dict)
        assert env["CARGO_HOME"] == "/somewhere/cache"


def test_a_manifest_that_cant_be_read_fails_by_name(fixture: _Fixture) -> None:
    fixture.cargo("dagrun-model v1.0.0\n", _metadata(_package("dagrun-model")))
    manifest = fixture.root / "rs" / "dagrun-model" / "Cargo.toml"
    manifest.write_bytes(b'[dependencies\nlibc = "\xff"\n')
    done = fixture.run(_MODEL, "--json")
    assert done.returncode == 1 and "Cargo.toml" in done.stderr
    assert "Traceback" not in done.stderr
    assert _strict(done.stdout)["schema"] == "dependency-check-error/v1"
    fixture.manifest('[dependencies]\nlibc = 3\n')
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "libc" in done.stderr
    assert "Traceback" not in done.stderr
    manifest.unlink()
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "Cargo.toml" in done.stderr
    # A FIFO in a place this check names refuses through an open that
    # doesn't block, and Cargo is never invoked: it ran first once,
    # so real Cargo blocked on the FIFO while the fake, which doesn't
    # read a manifest, let the case pass.  Another workspace member
    # can still block Cargo, as it would any Cargo step.
    os.mkfifo(manifest)
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "regular file" in done.stderr
    assert fixture.argv() == []
    manifest.unlink()
    fixture.manifest(_ORDINARY_MANIFEST)
    workspace = fixture.root / "rs" / "Cargo.toml"
    workspace.unlink()
    os.mkfifo(workspace)
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "regular file" in done.stderr
    assert fixture.argv() == []
    workspace.unlink()
    fixture.workspace("[workspace]\nmembers = []\n")
    lock = fixture.root / "rs" / "Cargo.lock"
    lock.unlink()
    os.mkfifo(lock)
    done = fixture.run(_MODEL)
    assert done.returncode == 1 and "Cargo.lock" in done.stderr
    assert "regular file" in done.stderr and fixture.argv() == []
    lock.unlink()
    lock.write_text("version = 4\n", encoding="utf-8")
    core = fixture.root / "rs" / "testrun-core" / "Cargo.toml"
    core.unlink()
    os.mkfifo(core)
    done = fixture.run(_CORES)
    assert done.returncode == 1 and "regular file" in done.stderr
    assert fixture.argv() == []


def test_output_that_cant_be_written_is_exit_two(fixture: _Fixture) -> None:
    for script, words in ((_CORES, ["--help"]), (_CORES, []),
                          (_CORES, ["--json"]), (_MODEL, ["--self-test"])):
        done = subprocess.run(
            [sys.executable, "-c",
             "import os, sys; os.close(1); "
             f"os.execv(sys.executable, [sys.executable, "
             f"{str(fixture.root / 'scripts' / script)!r}, *sys.argv[1:]])",
             *words],
            cwd=fixture.root, env=fixture.env(), text=True,
            capture_output=True, check=False, timeout=30)
        assert done.returncode == 2, (script, words, done.stderr)
        assert "cannot write" in done.stderr


def test_an_interrupt_is_130_without_a_traceback(fixture: _Fixture) -> None:
    ready = fixture.root / "cargo-ready"
    fixture.cargo("", "", ready=ready)
    child = subprocess.Popen(
        [sys.executable, f"scripts/{_CORES}", "--json"], cwd=fixture.root,
        env=fixture.env(), text=True, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 30
        while not ready.exists():
            assert child.poll() is None, "the check ended before Cargo started"
            assert time.monotonic() < deadline, "Cargo never said it was running"
            time.sleep(0.02)
        child.send_signal(signal.SIGINT)
        out, err = child.communicate(timeout=30)
    finally:
        if child.poll() is None:
            child.kill()
            child.communicate()
    assert child.returncode == 130, err
    assert "interrupted" in err and "Traceback" not in err
    document = _strict(out)
    assert document["schema"] == "dependency-check-error/v1"
    assert document["exit_code"] == 130


def test_the_scripts_share_one_judgement() -> None:
    # Two copies of the resolver is how the model's help came to
    # describe testrun-core; the allowlists are the only real
    # difference between the checks, so they're what's left in each.
    for script in SCRIPTS:
        text = (REPO_ROOT / "scripts" / script).read_text(encoding="utf-8")
        assert "from dependency_check import" in text, script
        assert "subprocess" not in text, script
