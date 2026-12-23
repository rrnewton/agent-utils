"""The repository checks #3367 left behind: bad lines and unreadable files.

#3367 check-cli-help repaired the six checks that couldn't explain
themselves and recorded the rest, the ``--base`` beside ``--self-test``
family among them. Running those lines, rather than reading for them,
found the sharper half: three scanners answered clean for a file they
couldn't read, one bad byte exempted a file, a FIFO hung the scan, and
an ambient ``GIT_DIR`` pointed two of them at somebody else's tree.
Each case here drives the real script in a fixture repository of its
own, with the ordinary form beside the refusal.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = (
    "check_client_names",
    "check_confidential_names",
    "check_issue_numbers",
    "check_rust_only",
    "check_signal_targets",
)
# Built rather than spelled: this file is scanned by the client checker.
CLIENT = "dev-her" + "mit"
HOST = "devbig" + "999"
# Sends are built from pieces too, for the signal checker.
SEND_PARENT = "import os\nos.ki" + "ll(os.getppid(), 9)\n"
SEND_ONE = "import os\nos.ki" + "ll(1, 9)\n"
SYNTHETIC = "zqxsynthetic"


def _env(**extra: str) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("GIT_")
           and key not in ("VALIDATE_BASE", "BIN_DIR",
                           "AGENT_UTILS_CONFIDENTIAL_NAMES",
                           "AGENT_UTILS_PYTHON", "CI_HUB_PYTHON")}
    env.update({"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
                "PYTHONDONTWRITEBYTECODE": "1"})
    env.update(extra)
    return env


def _git(root: Path, *args: str) -> str:
    done = subprocess.run(["git", *args], cwd=root, env=_env(),
                          capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, (args, done.stdout, done.stderr)
    return done.stdout.strip()


def _repo(tmp_path: Path, *scripts: str, ignore_scripts: bool = True) -> Path:
    root = tmp_path / "repo"
    (root / "scripts").mkdir(parents=True)
    (root / "validation").mkdir()
    for name in scripts:
        shutil.copy(REPO_ROOT / "scripts" / f"{name}.py",
                    root / "scripts" / f"{name}.py")
    (root / "validation" / "signal-targets.toml").write_text("", encoding="utf-8")
    (root / ".gitignore").write_text(
        ("scripts/\n" if ignore_scripts else "") + "__pycache__/\n",
        encoding="utf-8")
    (root / "clean.txt").write_text("clean\n", encoding="utf-8")
    _git(root, "init", "-q", "-b", "main")
    _git(root, "config", "user.email", "check@example.invalid")
    _git(root, "config", "user.name", "check")
    _git(root, "add", ".")
    _git(root, "commit", "-q", "-m", "base")
    _git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
    return root


def _run(root: Path, name: str, *args: str, timeout: int = 120,
         **extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(root / "scripts" / f"{name}.py"), *args],
        cwd=root, env=_env(**extra), capture_output=True, text=True,
        timeout=timeout)


def _unreadable(path: Path) -> None:
    if os.geteuid() == 0:
        pytest.skip("root reads a file whatever its mode")
    path.chmod(0)


def test_a_contradictory_line_does_no_work(tmp_path: Path) -> None:
    root = _repo(tmp_path, *SCRIPTS)
    bad = [
        ("check_client_names", ("--self-test", "--base", "bogus")),
        ("check_client_names", ("--drift-report", "--base", "bogus")),
        ("check_confidential_names", ("--self-test", "--base", "bogus")),
        ("check_confidential_names",
         ("--self-test", "--extra-names", "/no-such-names")),
        ("check_issue_numbers", ("--self-test", "--base", "bogus")),
        ("check_rust_only", ("--self-test", "--functional")),
        ("check_rust_only", ("--self-test", "--bin-dir", "/no-such-bin")),
        ("check_rust_only", ("--bin-dir", "/no-such-bin")),
        ("check_rust_only", ("--functional", "--bin-dir=")),
        ("check_signal_targets", ("--bogus",)),
    ]
    for name, args in bad:
        done = _run(root, name, *args)
        assert done.returncode == 2, (name, args, done.stdout, done.stderr)
        assert done.stdout == "", (name, args, done.stdout)
        assert "PASSED" not in done.stderr and "SKIP" not in done.stderr
    # The help says what every exit means, in the sibling checks' words.
    for name in SCRIPTS:
        done = _run(root, name, "--help")
        flat = " ".join(done.stdout.split())
        assert done.returncode == 0 and done.stderr == "", name
        assert "Exit codes: 0 " in flat, name
        assert ", 1 " in flat and "2 a bad command line" in flat, name


def _client_repo(tmp_path: Path) -> Path:
    root = _repo(tmp_path, "check_client_names", ignore_scripts=False)
    # The exemption stubs the checker requires to still earn their place.
    for relative in ("scripts/check_python_packages.py",
                     "scripts/check_rust_packages.py",
                     "scripts/embed_userguides.py",
                     "py/tests/test_packaging_infrastructure.py"):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"# forbids {CLIENT}\n", encoding="utf-8")
    return root


def test_the_client_checker_scans_filenames_and_unreadable_files(
        tmp_path: Path) -> None:
    root = _client_repo(tmp_path)
    assert _run(root, "check_client_names").returncode == 0

    (root / f"{CLIENT}-notes.txt").write_text("clean\n", encoding="utf-8")
    done = _run(root, "check_client_names")
    assert done.returncode == 1 and "filename carries" in done.stderr, done
    (root / f"{CLIENT}-notes.txt").unlink()

    # A dangling link is judged by the target text git would publish.
    (root / "link.txt").symlink_to(f"{CLIENT}-elsewhere")
    done = _run(root, "check_client_names")
    assert done.returncode == 1 and "link.txt" in done.stderr, done
    (root / "link.txt").unlink()

    clean = root / "clean.txt"
    clean.write_text(f"{CLIENT}\n", encoding="utf-8")
    _unreadable(clean)
    try:
        done = _run(root, "check_client_names")
        assert done.returncode == 1 and "clean.txt" in done.stderr, done
        assert "can't be scanned" in done.stderr
        # The drift report won't undercount it either.
        done = _run(root, "check_client_names", "--drift-report")
        assert done.returncode == 1 and "can't be scanned" in done.stderr
    finally:
        clean.chmod(0o644)
    # A tracked file replaced by a FIFO refuses instead of hanging, and
    # a plain deletion still passes: it publishes nothing.
    clean.unlink()
    os.mkfifo(clean)
    done = _run(root, "check_client_names", timeout=30)
    assert done.returncode == 1 and "not a regular file" in done.stderr
    clean.unlink()
    assert _run(root, "check_client_names").returncode == 0


def test_the_confidential_checker_names_nothing_it_refuses(
        tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_client_names", "check_confidential_names")
    extra = tmp_path / "private.txt"
    extra.write_text(f"# local only\n{SYNTHETIC}\n", encoding="utf-8")
    args = ("--extra-names", str(extra))
    assert _run(root, "check_confidential_names", *args).returncode == 0

    # The filename itself, with the token replaced in every line shown.
    (root / f"{SYNTHETIC}-notes.txt").write_text("clean\n", encoding="utf-8")
    done = _run(root, "check_confidential_names", *args)
    assert done.returncode == 1 and "<confidential>-notes.txt" in done.stderr
    assert SYNTHETIC not in done.stdout + done.stderr
    (root / f"{SYNTHETIC}-notes.txt").unlink()

    # One bad byte used to exempt the whole file.
    (root / "bad.txt").write_bytes(f"{SYNTHETIC} ".encode() + b"\xff\n")
    done = _run(root, "check_confidential_names", *args)
    assert done.returncode == 1 and "bad.txt:1" in done.stderr
    assert SYNTHETIC not in done.stdout + done.stderr
    (root / "bad.txt").unlink()

    clean = root / "clean.txt"
    clean.write_text(f"{SYNTHETIC}\n", encoding="utf-8")
    _unreadable(clean)
    try:
        done = _run(root, "check_confidential_names", *args)
        assert done.returncode == 1 and "can't be scanned" in done.stderr
    finally:
        clean.chmod(0o644)
    clean.write_text("clean\n", encoding="utf-8")

    # A named private file has to be one the scan could ever match.
    for content, why in (
            ("two-words\n", "not one alphanumeric token"),
            ("two words\n", "not one alphanumeric token"),
            ("# only a comment\n", "holds no names"),
            ("", "holds no names")):
        extra.write_text(content, encoding="utf-8")
        done = _run(root, "check_confidential_names", *args)
        assert done.returncode == 1 and why in done.stderr, (content, done)
        assert "two" not in done.stderr
    extra.write_bytes(b"name\xff\n")
    done = _run(root, "check_confidential_names", *args)
    assert done.returncode == 1 and "not UTF-8" in done.stderr
    inside = root / "private.txt"
    inside.write_text(f"{SYNTHETIC}\n", encoding="utf-8")
    done = _run(root, "check_confidential_names", "--extra-names", str(inside))
    assert done.returncode == 1 and "inside the repository" in done.stderr
    assert SYNTHETIC not in done.stdout + done.stderr
    inside.unlink()
    pipe = tmp_path / "pipe.txt"
    os.mkfifo(pipe)
    done = _run(root, "check_confidential_names", "--extra-names", str(pipe),
                timeout=30)
    assert done.returncode == 1 and "not a regular file" in done.stderr
    # An empty named file is named, by flag and by environment alike.
    for done in (_run(root, "check_confidential_names", "--extra-names="),
                 _run(root, "check_confidential_names",
                      AGENT_UTILS_CONFIDENTIAL_NAMES="")):
        assert done.returncode == 1 and "is empty" in done.stderr, done


def test_the_signal_checker_judges_its_own_tree(tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_signal_targets")
    assert _run(root, "check_signal_targets").returncode == 0
    bad = root / "x.py"
    bad.write_text(SEND_PARENT, encoding="utf-8")
    other = tmp_path / "other"
    other.mkdir()
    _git(other, "init", "-q", "-b", "main")
    # An ambient GIT_DIR used to scan the empty tree and answer clean.
    done = _run(root, "check_signal_targets",
                GIT_DIR=str(other / ".git"), GIT_WORK_TREE=str(other))
    assert done.returncode == 1 and "x.py" in done.stderr, done

    # A bad byte, then a syntax error: neither hides the send beside it.
    bad.write_bytes(SEND_PARENT[:-1].encode() + b" # \xff\n")
    done = _run(root, "check_signal_targets")
    assert done.returncode == 1 and "parent" in done.stderr
    bad.write_text(SEND_PARENT + "def broken(:\n",
                   encoding="utf-8")
    done = _run(root, "check_signal_targets")
    assert done.returncode == 1 and "unparseable" in done.stderr, done
    # Python that doesn't parse but mentions no send isn't this check's.
    bad.write_text("def broken(:\n", encoding="utf-8")
    assert _run(root, "check_signal_targets").returncode == 0
    bad.unlink()

    clean = root / "clean.txt"
    _unreadable(clean)
    try:
        done = _run(root, "check_signal_targets")
        assert done.returncode == 1 and "can't be scanned" in done.stderr
    finally:
        clean.chmod(0o644)
    # The allowlist itself: a repeated entry can never go stale alone.
    (root / "x.py").write_text(SEND_ONE, encoding="utf-8")
    entry = ('[[allow]]\nfile = "x.py"\npattern = "os.ki' + 'll(1"\n'
             'reason = "a namespace the sender owns"\n')
    (root / "validation" / "signal-targets.toml").write_text(
        entry, encoding="utf-8")
    assert _run(root, "check_signal_targets").returncode == 0
    (root / "validation" / "signal-targets.toml").write_text(
        entry + entry, encoding="utf-8")
    done = _run(root, "check_signal_targets")
    assert done.returncode == 1 and "repeats an earlier" in done.stderr


def _issue(root: Path, name: str, slug: str, created: str = "2026-01-01") -> Path:
    path = root / ".minibeads" / "issues" / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"---\ntitle: '{slug}: a thing'\ncreated_at: {created}\n---\n",
                    encoding="utf-8")
    return path


def test_the_issue_checker_judges_the_base_it_was_named(
        tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_issue_numbers")
    assert _run(root, "check_issue_numbers").returncode == 0
    # An empty base fell through to the remote ref; a tree and an option
    # reached git and came back as its own complaint.
    for base in ("--base=", "--base=-h", "--base=HEAD^{tree}", "--base=bogus"):
        done = _run(root, "check_issue_numbers", base)
        assert done.returncode == 1 and "doesn't name a commit" in done.stderr, base
        assert "Traceback" not in done.stderr

    filed = _issue(root, "agent-utils-10.md", "slug-b")
    _git(root, "add", ".")
    _git(root, "commit", "-q", "-m", "file ten")
    _git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
    # Its own tree, whatever GIT_DIR says: the collision still shows.
    _issue(root, "agent-utils-10.md", "slug-a", "2026-01-02")
    other = tmp_path / "other"
    other.mkdir()
    _git(other, "init", "-q", "-b", "main")
    done = _run(root, "check_issue_numbers",
                GIT_DIR=str(other / ".git"), GIT_WORK_TREE=str(other))
    assert done.returncode == 1 and "slug-a" in done.stderr, done

    # A bad byte in the body is not a traceback, and the same slug passes.
    filed.write_bytes(b"---\ntitle: 'slug-b: a thing'\n"
                      b"created_at: 2026-01-01\n---\n\xff\n")
    assert _run(root, "check_issue_numbers").returncode == 0
    # A directory at an issue path isn't the deletion it read as.
    filed.unlink()
    filed.mkdir()
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "not a regular file" in done.stderr
    filed.rmdir()
    # A plain deletion still claims no number.
    assert _run(root, "check_issue_numbers").returncode == 0

    # A number the base itself files twice can't be settled by file order.
    _issue(root, "agent-utils-10.md", "slug-b")
    _issue(root, "other-10.md", "slug-c")
    _git(root, "add", ".")
    _git(root, "commit", "-q", "-m", "duplicate")
    _git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
    _issue(root, "agent-utils-10.md", "slug-c")
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "the base itself files" in done.stderr


def test_the_meter_reads_its_model_and_its_named_directory(
        tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_rust_only")
    (root / "common" / "bin").mkdir(parents=True)
    # The dispatcher stub answers the way the real resolver would with an
    # interpreter in reach: an absolute interpreter variable, an engine
    # override, or an interpreter still on PATH each let it run.
    resolver = root / "common" / "bin" / "engine-resolver"
    resolver.write_text(
        "#!/bin/sh\n"
        '[ -n "$AGENT_UTILS_PYTHON" ] && exit 0\n'
        '[ -n "$TOOL_ENGINE" ] && exit 0\n'
        "command -v python3 >/dev/null && exit 0\n"
        "command -v python3.12-config >/dev/null && exit 0\n"
        "exit 1\n", encoding="utf-8")
    resolver.chmod(0o755)
    (root / "common" / "bin" / "tool").symlink_to("engine-resolver")
    (root / "validation" / "editions.json").write_text(
        '{"tools": [{"name": "tool", "subcommands": []}]}\n', encoding="utf-8")
    tsv = root / "validation" / "editions.tsv"
    tsv.write_text("tool\tpython\tabsent\t\n", encoding="utf-8")
    done = _run(root, "check_rust_only", AGENT_UTILS_PYTHON=sys.executable,
                TOOL_ENGINE="python")
    assert done.returncode == 0 and "needs-python tool" in done.stdout, done

    for content, why in (
            ("garbage\n", "isn't a tool"),
            ("tool\tbanana\tabsent\t\n", "isn't an edition"),
            ("tool\tpython\tabsent\t\ntool\trust\tabsent\t\n", "twice"),
            ("", "holds no tools")):
        tsv.write_text(content, encoding="utf-8")
        done = _run(root, "check_rust_only")
        assert done.returncode == 1 and why in done.stderr, (content, done)
    # A dispatched tool the model doesn't name used to meter 0/0 clean.
    tsv.write_text("other\trust\tabsent\t\n", encoding="utf-8")
    done = _run(root, "check_rust_only")
    assert done.returncode == 1 and "doesn't name it" in done.stdout
    tsv.write_text("tool\tpython\tabsent\t\n", encoding="utf-8")
    (root / "validation" / "editions.json").write_text(
        '{"tools": "nope"}\n', encoding="utf-8")
    done = _run(root, "check_rust_only")
    assert done.returncode == 1 and "tools list" in done.stderr

    # Only the default directory may skip.
    done = _run(root, "check_rust_only", "--functional")
    assert done.returncode == 0 and "SKIP functional smoke" in done.stdout
    for done in (_run(root, "check_rust_only", "--functional",
                      "--bin-dir", str(tmp_path / "nope")),
                 _run(root, "check_rust_only", "--functional",
                      BIN_DIR=str(tmp_path / "nope"))):
        assert done.returncode == 1, done
        assert "doesn't hold every" in done.stderr and "SKIP" not in done.stdout
    # A partial named directory is the same refusal, not a fall-through.
    partial = tmp_path / "partial"
    partial.mkdir()
    binary = partial / "agentctl"
    binary.write_text("#!/bin/sh\n", encoding="utf-8")
    binary.chmod(0o755)
    done = _run(root, "check_rust_only", "--functional",
                "--bin-dir", str(partial))
    assert done.returncode == 1 and "dagrun" in done.stderr
    # A complete named directory really runs the smoke, exit and all.
    full = tmp_path / "full"
    full.mkdir()
    for name in ("agentctl", "agent-teams", "agent-usage", "cpuset-alloc",
                 "dagrun", "dirsize", "gh-paced", "herdr-agent", "herdr-run",
                 "pr-landing-planner", "tick-hub", "wrkslotsd", "wrkvizd"):
        (full / name).write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        (full / name).chmod(0o755)
    smoke = root / "validation" / "rust-only"
    smoke.mkdir(parents=True)
    (smoke / "smoke.sh").write_text("echo smoke-ran; exit 3\n", encoding="utf-8")
    done = _run(root, "check_rust_only", "--functional", "--bin-dir", str(full))
    assert done.returncode == 3 and "smoke-ran" in done.stdout
    (full / "dagrun").chmod(0o644)
    done = _run(root, "check_rust_only", "--functional", "--bin-dir", str(full))
    assert done.returncode == 1 and "not executable: dagrun" in done.stderr


def test_the_client_checker_judges_link_text_whatever_it_resolves_to(
        tmp_path: Path) -> None:
    root = _client_repo(tmp_path / "client")
    (root / ".gitignore").write_text("__pycache__/\nignored/\n", encoding="utf-8")
    assert _run(root, "check_client_names").returncode == 0
    # Git would publish the same target text in every one of these, so
    # none of them may answer differently for what exists on the machine:
    # a clean file outside the tree, ignored output present during the
    # run, something under .git/, and an empty directory.
    for where in (root.parent / CLIENT, root / "ignored" / CLIENT,
                  root / ".git" / CLIENT):
        where.mkdir(parents=True)
        (where / "clean.txt").write_text("clean\n", encoding="utf-8")
    (root / CLIENT).mkdir()
    for name, target in (
            ("link-out.txt", f"../{CLIENT}/clean.txt"),
            ("link-ignored.txt", f"ignored/{CLIENT}/clean.txt"),
            ("link-git.txt", f".git/{CLIENT}/clean.txt"),
            ("link-dir", CLIENT)):
        (root / name).symlink_to(target)
        done = _run(root, "check_client_names")
        assert done.returncode == 1, (name, done)
        assert f"{name}: link target carries a scrubbed name" in done.stderr
        (root / name).unlink()

    # Clean links still pass, a directory among them, and the contents
    # keep their own line numbers: the target text isn't glued on top.
    (root.parent / "clean-outside.txt").write_text("clean\n", encoding="utf-8")
    (root / "empty").mkdir()
    (root / "link-clean.txt").symlink_to("../clean-outside.txt")
    (root / "link-empty").symlink_to("empty")
    assert _run(root, "check_client_names").returncode == 0
    (root / "link-clean.txt").unlink()
    (root / "link-empty").unlink()
    (root.parent / "dirty.txt").write_text(f"clean\n{CLIENT}\n", encoding="utf-8")
    (root / "link.txt").symlink_to("../dirty.txt")
    done = _run(root, "check_client_names")
    assert done.returncode == 1 and "link.txt:2:" in done.stderr, done
    assert "link target" not in done.stderr
    (root / "link.txt").unlink()
    # Nor does a pattern wrap over the boundary between the two texts.
    where = root.parent / ("Meta " + "codex")
    where.mkdir()
    (where / "clean.txt").write_text("launcher\n", encoding="utf-8")
    (root / "link-wrap.txt").symlink_to(f"../{where.name}/clean.txt")
    assert _run(root, "check_client_names").returncode == 0
    (root / "link-wrap.txt").unlink()

    # The link's own name decides prose against code, as it does for the
    # contents, and a link can't exercise a path's exemption for it.
    (root / HOST).mkdir()
    (root / "notes.md").symlink_to(HOST)
    assert _run(root, "check_client_names").returncode == 0
    (root / "link.py").symlink_to(HOST)
    done = _run(root, "check_client_names")
    assert done.returncode == 1
    assert "link.py: link target carries a scrubbed name" in done.stderr
    (root / "notes.md").unlink()
    (root / "link.py").unlink()
    stub = root / "scripts/check_rust_packages.py"
    stub.unlink()
    stub.symlink_to(f"../../{CLIENT}/clean.txt")
    done = _run(root, "check_client_names")
    assert done.returncode == 1, done
    assert ("scripts/check_rust_packages.py: link target carries"
            in done.stderr)
    assert "no longer contains a client name" in done.stderr
    stub.unlink()
    stub.write_text(f"# forbids {CLIENT}\n", encoding="utf-8")
    assert _run(root, "check_client_names").returncode == 0

    # The drift report counts a link the check would refuse, the link
    # to a directory it used to skip wholly included.
    root = _repo(tmp_path / "drift", "check_client_names")

    def hosts() -> list[str]:
        done = _run(root, "check_client_names", "--drift-report")
        assert done.returncode == 0, done
        row = next(line for line in done.stdout.splitlines()
                   if line.startswith("| short-hostnames "))
        return [cell.strip() for cell in row.strip("|").split("|")]

    assert hosts() == ["short-hostnames", "0", "0", "0", "0"]
    (root / HOST).mkdir()
    (root / "link-dir").symlink_to(HOST)
    (root / "notes.md").symlink_to(HOST)
    (root / "link-gone").symlink_to(f"{HOST}/gone")
    assert hosts() == ["short-hostnames", "2", "1", "0", "0"]


def test_the_confidential_checker_judges_link_text_and_shows_none_of_it(
        tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_client_names", "check_confidential_names")
    (root / ".gitignore").write_text("scripts/\n__pycache__/\nignored/\n",
                                     encoding="utf-8")
    extra = tmp_path / "private.txt"
    extra.write_text(f"{SYNTHETIC}\n", encoding="utf-8")
    args = ("--extra-names", str(extra))
    assert _run(root, "check_confidential_names", *args).returncode == 0
    for where in (root.parent / SYNTHETIC, root / "ignored" / SYNTHETIC,
                  root / ".git" / SYNTHETIC):
        where.mkdir(parents=True)
        (where / "clean.txt").write_text("clean\n", encoding="utf-8")
    (root / SYNTHETIC).mkdir()
    for name, target in (
            ("link-out.txt", f"../{SYNTHETIC}/clean.txt"),
            ("link-ignored.txt", f"ignored/{SYNTHETIC}/clean.txt"),
            ("link-git.txt", f".git/{SYNTHETIC}/clean.txt"),
            ("link-dir", SYNTHETIC),
            ("link-gone.txt", f"{SYNTHETIC}/gone.txt")):
        (root / name).symlink_to(target)
        done = _run(root, "check_confidential_names", *args)
        assert done.returncode == 1, (name, done)
        assert f"{name}: link target matches confidential digest" in done.stderr
        assert SYNTHETIC not in done.stdout + done.stderr
        (root / name).unlink()

    (root.parent / "clean-outside.txt").write_text("clean\n", encoding="utf-8")
    (root / "empty").mkdir()
    (root / "link-clean.txt").symlink_to("../clean-outside.txt")
    (root / "link-empty").symlink_to("empty")
    assert _run(root, "check_confidential_names", *args).returncode == 0
    (root / "link-clean.txt").unlink()
    (root / "link-empty").unlink()
    (root.parent / "dirty.txt").write_text(f"clean\n{SYNTHETIC}\n",
                                           encoding="utf-8")
    (root / "link.txt").symlink_to("../dirty.txt")
    done = _run(root, "check_confidential_names", *args)
    assert done.returncode == 1 and "link.txt:2:" in done.stderr, done
    assert "link target" not in done.stderr
    assert SYNTHETIC not in done.stdout + done.stderr


def test_the_confidential_checker_scrubs_the_base_it_prints(
        tmp_path: Path) -> None:
    root = _repo(tmp_path, "check_client_names", "check_confidential_names")
    extra = tmp_path / "private.txt"
    extra.write_text(f"{SYNTHETIC}\n", encoding="utf-8")
    args = ("--extra-names", str(extra))
    # The ordinary range line still names the base it judged.
    done = _run(root, "check_confidential_names", *args)
    assert done.returncode == 0 and "base=origin/main" in done.stdout

    # A branch name can arrive through the environment or a ticket, so
    # a valid one doesn't put the token in the log either way round.
    _git(root, "branch", f"lane-{SYNTHETIC}", "HEAD")
    for done in (_run(root, "check_confidential_names", *args,
                      "--base", f"lane-{SYNTHETIC}"),
                 _run(root, "check_confidential_names", *args,
                      VALIDATE_BASE=f"lane-{SYNTHETIC}")):
        assert done.returncode == 0, done
        assert "base=lane-<confidential>" in done.stdout
        assert SYNTHETIC not in done.stdout + done.stderr
    # Nor does a base that names nothing. The newline case is why the
    # scrub runs before the name is quoted: a repr's escape would glue
    # its letter onto the token and hide it from a scrub done after.
    for done in (_run(root, "check_confidential_names", *args,
                      "--base", SYNTHETIC),
                 _run(root, "check_confidential_names", *args,
                      VALIDATE_BASE=SYNTHETIC),
                 _run(root, "check_confidential_names", *args,
                      "--base", f"bogus\n{SYNTHETIC}")):
        assert done.returncode == 1, done
        assert "doesn't name a commit" in done.stderr
        assert "<confidential>" in done.stderr
        assert SYNTHETIC not in done.stdout + done.stderr
    # A real commit that shares no history is the other error line.
    tree = _git(root, "rev-parse", "HEAD^{tree}")
    orphan = _git(root, "commit-tree", tree, "-m", "orphan")
    _git(root, "update-ref", f"refs/heads/lane-{SYNTHETIC}-orphan", orphan)
    done = _run(root, "check_confidential_names", *args,
                "--base", f"lane-{SYNTHETIC}-orphan")
    assert done.returncode == 1 and "shares no history" in done.stderr, done
    assert "lane-<confidential>-orphan" in done.stderr
    assert SYNTHETIC not in done.stdout + done.stderr


def test_the_issue_checker_reads_odd_filenames_whole(tmp_path: Path) -> None:
    def base_repo(where: Path, base_name: str,
                  extra_name: str | None = None) -> Path:
        root = _repo(where, "check_issue_numbers")
        _issue(root, base_name, "slug-b")
        if extra_name is not None:
            _issue(root, extra_name, "slug-b")
        _git(root, "add", ".")
        _git(root, "commit", "-q", "-m", "file ten")
        _git(root, "update-ref", "refs/remotes/origin/main", "HEAD")
        return root

    bad_bytes = os.fsdecode(b"agent-utils-\xff-10.md")
    # A newline in the prefix used to miss the pattern entirely, which
    # was a false green for a number the base already owned, and bytes
    # that aren't UTF-8 died on the batch encode. The same slug passing
    # beside each refusal is what shows the blob really was read.
    root = base_repo(tmp_path / "newline", "agent\nutils-10.md",
                     "agent\tutils-12.md")
    _issue(root, "agent-utils-10.md", "slug-b")
    _issue(root, "agent-utils-12.md", "slug-b")
    assert _run(root, "check_issue_numbers").returncode == 0
    # A tab past the listing's own doesn't cut the path in two either.
    _issue(root, "agent-utils-12.md", "slug-a", "2026-01-02")
    assert _run(root, "check_issue_numbers").returncode == 1
    _issue(root, "agent-utils-12.md", "slug-b")
    _issue(root, "agent-utils-10.md", "slug-a", "2026-01-02")
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "'slug-a'" in done.stderr, done
    assert "'slug-b'" in done.stderr and "Traceback" not in done.stderr

    root = base_repo(tmp_path / "bytes", bad_bytes)
    _issue(root, "agent-utils-10.md", "slug-b")
    assert _run(root, "check_issue_numbers").returncode == 0
    _issue(root, "agent-utils-10.md", "slug-a", "2026-01-02")
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "'slug-a'" in done.stderr, done
    assert "'slug-b'" in done.stderr and "Traceback" not in done.stderr

    # The changed side travels through -z too, and now matches as well.
    root = base_repo(tmp_path / "changed", "agent-utils-10.md",
                     "agent-utils-11.md\n")
    filed = _issue(root, "agent\nutils-10.md", "slug-b")
    # A name that ends in .md only before a trailing newline isn't an
    # issue file, so eleven is still free.
    _issue(root, "agent-utils-11.md", "slug-a", "2026-01-02")
    assert _run(root, "check_issue_numbers").returncode == 0
    _issue(root, "agent\nutils-10.md", "slug-a", "2026-01-02")
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "'slug-a'" in done.stderr, done
    filed.unlink()
    _issue(root, bad_bytes, "slug-a", "2026-01-02")
    done = _run(root, "check_issue_numbers")
    assert done.returncode == 1 and "'slug-b'" in done.stderr, done
    assert "Traceback" not in done.stderr


def test_the_signal_checker_parses_contents_not_link_text(
        tmp_path: Path) -> None:
    # A control rather than a fix. The name checkers judge link text
    # beside the contents now, but this checker parses Python, so the
    # target text must never reach that parse.
    root = _repo(tmp_path, "check_signal_targets")
    where = root.parent / ("os.ki" + "ll(1")
    where.mkdir()
    (where / "clean.py").write_text("value = 1\n", encoding="utf-8")
    (root / "y.py").symlink_to(f"../{where.name}/clean.py")
    assert _run(root, "check_signal_targets").returncode == 0
    (root / "y.py").unlink()
    (root.parent / "dirty.py").write_text(SEND_PARENT, encoding="utf-8")
    (root / "y.py").symlink_to("../dirty.py")
    done = _run(root, "check_signal_targets")
    assert done.returncode == 1 and "y.py:2:" in done.stderr, done
    assert "parent" in done.stderr
    (root / "y.py").unlink()
    (root / "x.py").write_bytes(SEND_PARENT[:-1].encode() + b"\x00\n")
    done = _run(root, "check_signal_targets")
    assert done.returncode == 1 and "unparseable" in done.stderr, done
