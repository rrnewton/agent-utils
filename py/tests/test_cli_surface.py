"""Keep runnable Python modules and the repository checks' help honest."""

from __future__ import annotations

import ast
import os
import re
import subprocess
import sys
from pathlib import Path


PY_ROOT = Path(__file__).resolve().parents[1]
REPO_ROOT = PY_ROOT.parent
ENTRY_POINT = re.compile(
    r'^[-\w]+\s*=\s*"(?P<module>[a-zA-Z_][\w.]*)\:(?P<function>[a-zA-Z_]\w*)"$',
    re.MULTILINE,
)

# These helpers are exec targets for trusted parent processes and require
# inherited private descriptors. Publishing them as user-facing console scripts
# would expose a nonsensical and unsafe interface, but their exact callable
# surface remains declared here so a new CLI-shaped module cannot evade review.
PRIVATE_ENTRY_POINTS = frozenset({
    ("agentctl._command_anchor", "main"),
    ("agentctl._command_supervisor", "main"),
    ("agentctl._event_command_supervisor", "main"),
    ("agentctl._launch_gate", "main"),
    ("agentctl._unit_query_supervisor", "main"),
})


def test_public_main_functions_are_declared_entry_points() -> None:
    """Reject CLI-shaped modules that package installers cannot discover."""
    declared: set[tuple[str, str]] = set()
    manifests = sorted(PY_ROOT.glob("*/pyproject.toml"))
    assert manifests
    for manifest in manifests:
        for match in ENTRY_POINT.finditer(manifest.read_text(encoding="utf-8")):
            declared.add((match.group("module"), match.group("function")))

    discovered: set[tuple[str, str]] = set()
    package_dirs = sorted(manifest.parent for manifest in manifests)
    for package_dir in package_dirs:
        for source in sorted(package_dir.glob("*.py")):
            module = ".".join(source.relative_to(PY_ROOT).with_suffix("").parts)
            tree = ast.parse(source.read_text(encoding="utf-8"), filename=str(source))
            for node in tree.body:
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == "main":
                    discovered.add((module, node.name))

    assert declared.isdisjoint(PRIVATE_ENTRY_POINTS)
    assert all(module.rsplit(".", 1)[-1].startswith("_")
               for module, _ in PRIVATE_ENTRY_POINTS)
    assert discovered == declared | PRIVATE_ENTRY_POINTS


def _run_check(
    name: str, *args: str, cwd: Path = REPO_ROOT, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(REPO_ROOT / "scripts" / name), *args],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )


def _flat(text: str) -> str:
    """One line, so argparse's wrapping at any terminal width can't fail a case."""
    return " ".join(text.split())


def test_every_check_script_help_says_what_it_enforces() -> None:
    """--help is help on all of them, never the check itself (#3367 check-cli-help).

    Two of them used to answer it by running: check_deps ignored its command
    line altogether, and check_no_any read ``--help`` as a path, found nothing
    under it and reported a clean check of zero files. Four more printed a
    bare usage line with no contract and no word on their flags.
    """
    scripts = sorted((REPO_ROOT / "scripts").glob("check_*.py"))
    assert scripts
    for script in scripts:
        doc = ast.get_docstring(ast.parse(script.read_text(encoding="utf-8"))) or ""
        assert doc.strip(), script.name
        # check_standalone writes its own description instead of showing its
        # docstring; the contract is there, in these words.
        contract = ("Install one subset of the suite alone in a clean environment"
                    if script.name == "check_standalone.py"
                    else doc.strip().splitlines()[0])
        done = _run_check(script.name, "--help")
        assert done.returncode == 0, (script.name, done.stdout, done.stderr)
        assert done.stdout.startswith("usage: "), (script.name, done.stdout)
        assert done.stderr == "", (script.name, done.stderr)
        assert _flat(contract) in _flat(done.stdout), (script.name, done.stdout)


def test_the_repaired_checks_document_their_flags_and_exit_codes() -> None:
    """The six this slice touched say what 0, 1 and 2 mean, beside their flags."""
    phrases = {
        "check_deps.py": ["It takes no arguments",
                          "0 every invocation started cleanly, 1 one crashed"],
        "check_no_any.py": ["default: py scripts cross",
                            "0 no file uses `typing.Any`, 1 a file uses it"],
        "check_tool_versions.py": [
            "judge REF..HEAD plus the worktree",
            "prove the judgement on fixtures",
            "$VALIDATE_BASE",
            "0 every changed tool bumped its version and changelog (or the "
            "self-test passed), 1 the check failed",
        ],
        **{name: ["prove the byte comparator on fixtures, without cargo",
                  "overwrite the checked-in schemas instead of diffing them",
                  "0 the schemas are current, were written, or the self-test "
                  "passed, 1 the check failed"]
           for name in ("check_agent_queue_schemas.py", "check_wrkslots_schemas.py",
                        "check_wrkviz_schemas.py")},
    }
    for name, wanted in phrases.items():
        help_text = _flat(_run_check(name, "--help").stdout)
        assert "Exit codes: 0 " in help_text, name
        assert ", 1 " in help_text and ", 2 a bad command line" in help_text, name
        for phrase in wanted:
            assert phrase in help_text, (name, phrase, help_text)


def test_a_bad_check_command_line_does_no_work() -> None:
    """An unknown or contradictory line exits 2 before the check starts.

    ``--self-test --write`` used to run the self-test and say nothing about
    the write it had dropped, which is the worst answer available to somebody
    who asked for schemas to be written.
    """
    bad = [
        ("check_deps.py", ["--bogus"], "check-deps: ok"),
        ("check_deps.py", ["wrkslots"], "check-deps: ok"),
        ("check_no_any.py", ["--bogus"], "check-no-any: ok"),
        ("check_tool_versions.py", ["--self-test", "--base", "origin/main"], "PASSED"),
        ("check_tool_versions.py", ["--bogus"], "PASSED"),
        # The same dropped write in two checks the slice didn't repair
        # for help: editions stayed quiet about editions.tsv, and site
        # about the published files somebody had asked it to copy.
        ("check_editions.py", ["--self-test", "--write-tsv"], "PASSED"),
        ("check_site.py", ["--self-test", "--stage", "no-such-3367-stage"], "PASSED"),
        *[(name, ["--self-test", "--write"], "self-test: ok")
          for name in ("check_agent_queue_schemas.py", "check_wrkslots_schemas.py",
                       "check_wrkviz_schemas.py")],
        *[(name, ["--bogus"], "self-test: ok")
          for name in ("check_agent_queue_schemas.py", "check_wrkslots_schemas.py",
                       "check_wrkviz_schemas.py")],
    ]
    for name, args, success in bad:
        done = _run_check(name, *args)
        assert done.returncode == 2, (name, args, done.stdout, done.stderr)
        assert done.stdout == "", (name, args, done.stdout)
        assert success not in done.stderr, (name, args, done.stderr)
    # The flags still mean what the gate asks them for on their own.
    for name in ("check_agent_queue_schemas.py", "check_wrkslots_schemas.py",
                 "check_wrkviz_schemas.py"):
        done = _run_check(name, "--self-test")
        assert done.returncode == 0 and "self-test: ok" in done.stdout, name
    done = _run_check("check_editions.py", "--self-test")
    assert done.returncode == 0 and "PASSED" in done.stdout


def test_the_tool_version_base_comes_from_the_environment() -> None:
    """The help names $VALIDATE_BASE, and the code really reads it (#3367).

    Pinning only the help string let a mutant drop the variable from the
    resolution, which is the exact drift the prose fix corrected. A bogus
    value has to fail, since the origin/main fallback would otherwise
    succeed, and an empty ``--base=`` is a base somebody named rather
    than a reason to fall through.
    """
    env = {**os.environ, "VALIDATE_BASE": "no-such-3367-ref"}
    done = _run_check("check_tool_versions.py", env=env)
    assert done.returncode == 1 and "no resolvable base" in done.stderr, done
    done = _run_check("check_tool_versions.py", "--base=", env={**os.environ, "VALIDATE_BASE": "HEAD"})
    assert done.returncode == 1 and "no resolvable base" in done.stderr, done


def test_check_no_any_refuses_to_pass_nothing(tmp_path: Path) -> None:
    """A typo'd path is a usage error, and a file it can't parse is a failure."""
    clean = tmp_path / "clean.py"
    clean.write_text("value: int = 1\n", encoding="utf-8")
    (tmp_path / "notes.md").write_text("not Python\n", encoding="utf-8")
    (tmp_path / "empty").mkdir()
    cached = tmp_path / "only-cache" / "__pycache__"
    cached.mkdir(parents=True)
    (cached / "stale.py").write_text("value: int = 1\n", encoding="utf-8")

    done = _run_check("check_no_any.py", str(clean))
    assert done.returncode == 0 and "1 Python files" in done.stdout, done
    # Naming a file outright still checks it, ignored directory or not.
    done = _run_check("check_no_any.py", str(cached / "stale.py"))
    assert done.returncode == 0 and "1 Python files" in done.stdout, done

    for args in ([str(tmp_path / "clena.py")], [str(tmp_path / "notes.md")],
                 [str(tmp_path / "empty")], [str(tmp_path / "only-cache")],
                 [str(clean), str(tmp_path / "empty")]):
        done = _run_check("check_no_any.py", *args)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        assert "check-no-any: ok" not in done.stdout + done.stderr
    # The defaults are relative to the current directory, so running it
    # somewhere that isn't a checkout says so instead of passing.
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    done = _run_check("check_no_any.py", cwd=elsewhere)
    assert done.returncode == 2 and "py" in done.stderr, done

    # The defaults really are all three trees. Narrowing them to py alone
    # kept the help text and the suite green while losing scripts and
    # cross, so count one clean file in each and then put the loose one
    # in the last of them.
    checkout = tmp_path / "checkout"
    for tree in ("py", "scripts", "cross"):
        (checkout / tree).mkdir(parents=True)
        (checkout / tree / "clean.py").write_text("value: int = 1\n", encoding="utf-8")
    done = _run_check("check_no_any.py", cwd=checkout)
    assert done.returncode == 0 and "3 Python files" in done.stdout, done
    (checkout / "cross" / "loose.py").write_text(
        "from typing import " + "Any\n", encoding="utf-8")
    done = _run_check("check_no_any.py", cwd=checkout)
    assert done.returncode == 1 and "cross" in done.stderr, done

    loose = tmp_path / "loose.py"
    loose.write_text("from typing import " + "Any\n", encoding="utf-8")
    done = _run_check("check_no_any.py", str(loose))
    assert done.returncode == 1 and "importing typing.Any is forbidden" in done.stderr, done
    broken = tmp_path / "broken.py"
    broken.write_text("def broken(:\n", encoding="utf-8")
    done = _run_check("check_no_any.py", str(broken))
    assert done.returncode == 1, done
    assert "broken.py" in done.stderr and "Traceback" not in done.stderr, done.stderr
    # Undecodable bytes are the same kind of failure as a syntax error,
    # and only the parse failure was pinned before.
    (tmp_path / "bytes.py").write_bytes(b"value = b'\xff'\n\xff\n")
    done = _run_check("check_no_any.py", str(tmp_path / "bytes.py"))
    assert done.returncode == 1, done
    assert "bytes.py" in done.stderr and "Traceback" not in done.stderr, done.stderr
