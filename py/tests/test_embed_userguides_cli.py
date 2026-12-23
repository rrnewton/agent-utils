"""The guide embedder's command line: --json, and a bad tree writes nothing.

Every case drives a fixture repository the script's own tables describe,
so a new document or link joins the fixture without a test edit. Nothing
here touches the real tree.
"""

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import signal
import stat
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/embed_userguides.py"


def _module() -> ModuleType:
    spec = importlib.util.spec_from_file_location("_embed_cli_test", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


DOCS = _module()


def _repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    (root / "scripts").mkdir(parents=True)
    shutil.copy(SCRIPT, root / "scripts/embed_userguides.py")
    files: dict[str, str] = {"LICENSE": "License\n",
                             "skills/agentctl/SKILL.md": "Skill\n"}
    for item in DOCS.RENDERS:
        files[item.template] = "Guide.\n\n{{DISTRIBUTION}}\n"
        files[item.fragment] = "Details.\n"
    for item in DOCS.STANDALONE_DOCUMENTS:
        files[item.source] = "Guide.\n"
    for relative, text in files.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    return root


def _run(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(root / "scripts/embed_userguides.py"), *args],
        capture_output=True, text=True, timeout=30)


def _snapshot(root: Path) -> dict[str, tuple[str, str]]:
    out: dict[str, tuple[str, str]] = {}
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root).as_posix()
        if path.is_symlink():
            out[relative] = ("link", os.readlink(path))
        elif path.is_dir():
            out[relative] = ("dir", "")
        elif path.is_file():
            out[relative] = ("file", path.read_bytes().hex())
        else:
            out[relative] = ("special", "")
    return out


def _document(done: subprocess.CompletedProcess[str]) -> dict[str, object]:
    document = json.loads(done.stdout)
    assert isinstance(document, dict)
    # One document and nothing beside it.
    assert done.stdout == json.dumps(document, sort_keys=True) + "\n"
    return document


def _counts() -> dict[str, object]:
    return {"paired_documents": len(DOCS.RENDERS),
            "single_language_documents": len(DOCS.STANDALONE_DOCUMENTS),
            "package_links": len(DOCS.PACKAGE_LINKS)}


def _run_umask(root: Path, mask: int,
               *args: str) -> subprocess.CompletedProcess[str]:
    script = str(root / "scripts/embed_userguides.py")
    code = (
        "import os, runpy, sys\n"
        f"old = os.umask({mask})\n"
        f"sys.argv = {[script, *args]!r}\n"
        "code = 0\n"
        "try:\n"
        f"    runpy.run_path({script!r}, run_name='__main__')\n"
        "except SystemExit as error:\n"
        "    code = error.code if isinstance(error.code, int) else 0\n"
        "finally:\n"
        "    os.umask(old)\n"
        "raise SystemExit(code)\n")
    return subprocess.run([sys.executable, "-c", code], capture_output=True,
                          text=True, timeout=30)


def _library(root: Path, monkeypatch: pytest.MonkeyPatch) -> ModuleType:
    docs = _module()
    monkeypatch.setattr(docs, "REPO_ROOT", root)
    return docs


def test_the_ordinary_text_doesnt_move_and_json_names_both_answers(
        tmp_path: Path) -> None:
    root = _repo(tmp_path)
    checked = _run(root, "--check")
    assert checked.returncode == 1 and checked.stdout == ""
    assert checked.stderr.startswith(
        "embed_userguides: stale or missing generated document(s):\n"
        f"  {DOCS.RENDERS[0].destination}\n")

    made = _run(root)
    assert made.returncode == 0 and made.stderr == ""
    total = len(DOCS.RENDERS) + len(DOCS.PACKAGE_LINKS)
    assert made.stdout.startswith(
        f"embed_userguides: refreshed {total} rendered files and package links:\n")
    current = _run(root, "--check")
    assert current.returncode == 0 and current.stderr == ""
    assert current.stdout == (
        f"embed_userguides: {len(DOCS.RENDERS)} paired documents and "
        f"{len(DOCS.STANDALONE_DOCUMENTS)} single-language documents are "
        f"current, standalone, and linked through "
        f"{len(DOCS.PACKAGE_LINKS)} package paths\n")
    # A second refresh rewrites nothing, mtimes included.
    destination = root / DOCS.RENDERS[0].destination
    os.utime(destination, ns=(1_600_000_000_000_000_000,) * 2)
    again = _run(root)
    assert again.stdout == "embed_userguides: refreshed 0 rendered files and package links:\n"
    assert destination.stat().st_mtime_ns == 1_600_000_000_000_000_000

    document = _document(_run(root, "--check", "--json"))
    assert document == {"schema": "embed-userguides/v1", "ok": True,
                        "command": "check", **_counts(),
                        "stale": [], "violations": []}
    destination.write_text("stale\n", encoding="utf-8")
    done = _run(root, "--check", "--json")
    assert done.returncode == 1 and done.stderr == ""
    assert _document(done)["stale"] == [DOCS.RENDERS[0].destination]
    done = _run(root, "--json")
    assert done.returncode == 0
    assert _document(done) == {"schema": "embed-userguides/v1", "ok": True,
                               "command": "generate", **_counts(),
                               "written": [DOCS.RENDERS[0].destination]}
    # A finished parse keeps an abbreviation, in either order.
    assert _document(_run(root, "--che", "--jso"))["command"] == "check"


def test_a_bad_line_writes_nothing_and_answers_the_error_document(
        tmp_path: Path) -> None:
    root = _repo(tmp_path)
    before = _snapshot(root)
    for args in (["--bogus"], ["x"], ["--"], ["--check=1"], ["-"]):
        done = _run(root, *args)
        assert done.returncode == 2 and done.stdout == "", args
        assert "error:" in done.stderr
    done = _run(root, "--json", "--bogus")
    assert done.returncode == 2
    document = _document(done)
    assert document["schema"] == "embed-userguides-error/v1"
    assert document["exit_code"] == 2 and "written" not in document
    assert str(document["message"]) in done.stderr
    # Only the exact flag earns a document for a refused line.
    assert _run(root, "--json=1").stdout == ""
    assert _run(root, "--jso", "--bogus").stdout == ""
    assert _snapshot(root) == before

    # A raw byte in an argument publishes in literal spelling, and the
    # six characters naming it don't collide with it.
    raw = subprocess.run(
        [sys.executable.encode(), str(root / "scripts/embed_userguides.py").encode(),
         b"--json", b"\xffsq"], capture_output=True, timeout=30)
    literal = _run(root, "--json", "\\udcffsq")
    assert raw.returncode == 2 and literal.returncode == 2
    assert json.loads(raw.stdout)["message"] != _document(literal)["message"]
    assert _snapshot(root) == before

    help_text = _run(root, "--help")
    flat = " ".join(help_text.stdout.split())
    assert help_text.returncode == 0 and help_text.stderr == ""
    for words in ("Exit 0", "exit 1", "exit 2", "130", "--json", "Examples:"):
        assert words in flat


def test_a_symlink_destination_goes_instead_of_the_file_it_named(
        tmp_path: Path) -> None:
    root = _repo(tmp_path)
    assert _run(root).returncode == 0
    victim = tmp_path / "victim.txt"
    victim.write_text("VICTIM\n", encoding="utf-8")
    destination = root / DOCS.RENDERS[0].destination
    destination.unlink()
    destination.symlink_to(victim)
    assert _run(root, "--check").returncode == 1
    assert _run(root).returncode == 0
    assert victim.read_text(encoding="utf-8") == "VICTIM\n"
    assert not destination.is_symlink() and destination.is_file()
    assert _run(root, "--check").returncode == 0
    assert stat.S_IMODE(destination.stat().st_mode) == 0o644

    # A dangling link and a link to a directory come back the same way.
    for target in (tmp_path / "gone", tmp_path):
        destination.unlink()
        destination.symlink_to(target, target_is_directory=target.is_dir())
        assert _run(root).returncode == 0
        assert _run(root, "--check").returncode == 0


def test_a_hard_linked_template_survives_its_own_render(tmp_path: Path) -> None:
    root = _repo(tmp_path)
    assert _run(root).returncode == 0
    template = root / DOCS.RENDERS[0].template
    destination = root / DOCS.RENDERS[0].destination
    destination.unlink()
    os.link(template, destination)
    assert _run(root).returncode == 0
    assert "{{DISTRIBUTION}}" in template.read_text(encoding="utf-8")
    assert _run(root, "--check").returncode == 0
    # An existing document's mode rides through the rename.
    destination.chmod(0o755)
    destination.write_text("stale\n", encoding="utf-8")
    assert _run(root).returncode == 0
    assert stat.S_IMODE(destination.stat().st_mode) == 0o755


def test_a_bad_tree_refuses_before_anything_is_written(tmp_path: Path) -> None:
    def refused(root: Path, words: str) -> None:
        before = _snapshot(root)
        done = _run(root, "--json")
        assert done.returncode == 1, done
        document = _document(done)
        assert document["schema"] == "embed-userguides-error/v1"
        assert words in str(document["message"]), document
        assert "written" not in document
        assert _snapshot(root) == before

    # A directory in the last link's place used to leave eighty paths done.
    root = _repo(tmp_path / "a")
    (root / DOCS.PACKAGE_LINKS[-1].destination).mkdir(parents=True)
    refused(root, "package link destination is a directory")

    # A FIFO used to hang generation outright; the check still calls it stale.
    root = _repo(tmp_path / "b")
    destination = root / DOCS.RENDERS[0].destination
    destination.parent.mkdir(parents=True)
    os.mkfifo(destination)
    checked = _run(root, "--check")
    assert checked.returncode == 1
    assert DOCS.RENDERS[0].destination in checked.stderr
    refused(root, "not a regular file or a symlink")

    # A missing or directory link target isn't a refresh that can't converge.
    root = _repo(tmp_path / "c")
    (root / "LICENSE").unlink()
    refused(root, "package link target missing")
    root = _repo(tmp_path / "d")
    skill = root / "skills/agentctl/SKILL.md"
    skill.unlink()
    skill.mkdir()
    refused(root, "package link target missing")

    # A symlinked directory would take the refresh outside the repository,
    # and the old check passed over that outside tree.
    root = _repo(tmp_path / "e")
    outside = tmp_path / "outside"
    outside.mkdir()
    (root / "common/docs/dagrun/rendered").symlink_to(outside, target_is_directory=True)
    refused(root, "is a symlink")
    assert _run(root, "--check").returncode == 1
    assert list(outside.iterdir()) == []

    root = _repo(tmp_path / "f")
    (root / "common/docs/dagrun/rendered").write_text("x", encoding="utf-8")
    refused(root, "is not a directory")

    # A read-only parent for a late link stops the run at the preflight.
    root = _repo(tmp_path / "g")
    parent = root / "py/agent_scratch"
    parent.mkdir(parents=True)
    parent.chmod(0o555)
    try:
        if os.access(parent, os.W_OK):
            pytest.skip("this user writes through a read-only directory")
        refused(root, "isn't writable")
    finally:
        parent.chmod(0o755)


def test_bytes_that_arent_utf8_are_stale_in_a_render_and_named_in_a_source(
        tmp_path: Path) -> None:
    root = _repo(tmp_path)
    assert _run(root).returncode == 0
    destination = root / DOCS.RENDERS[0].destination
    destination.write_bytes(b"\xff\xfe\n")
    other = root / DOCS.RENDERS[1].destination
    other.write_text("Guide.\n\nDetails.\n\nagent-utils\n", encoding="utf-8")
    done = _run(root, "--check", "--json")
    assert done.returncode == 1
    document = _document(done)
    # The whole report survives one unreadable render.
    assert document["stale"] == [DOCS.RENDERS[0].destination,
                                 DOCS.RENDERS[1].destination]
    violations = document["violations"]
    assert isinstance(violations, list) and len(violations) == 1
    assert "suite name" in str(violations[0])
    assert _run(root).returncode == 0
    assert _run(root, "--check").returncode == 0

    (root / DOCS.RENDERS[0].template).write_bytes(b"\xff")
    before = _snapshot(root)
    done = _run(root, "--json")
    assert done.returncode == 1
    assert DOCS.RENDERS[0].template in str(_document(done)["message"])
    assert "is not UTF-8" in str(_document(done)["message"])
    assert _snapshot(root) == before


def test_a_source_that_breaks_a_rule_still_writes_nothing(tmp_path: Path) -> None:
    root = _repo(tmp_path)
    (root / DOCS.RENDERS[0].fragment).write_text("agent-utils\n", encoding="utf-8")
    before = _snapshot(root)
    done = _run(root)
    assert done.returncode == 1 and "is not standalone" in done.stderr
    assert _snapshot(root) == before
    # One very long token can't size the report.
    (root / DOCS.RENDERS[0].fragment).write_text(
        "ds-" + "a" * 5000 + "\n", encoding="utf-8")
    done = _run(root, "--json")
    assert done.returncode == 1 and len(done.stdout) < 3000


def test_a_refresh_that_stops_partway_names_what_landed(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    root = _repo(tmp_path)
    docs = _module()
    monkeypatch.setattr(docs, "REPO_ROOT", root)
    publish = docs._publish
    calls: list[str] = []

    def flaky(relative: str, fill: bytes | str) -> None:
        calls.append(relative)
        if len(calls) == 3:
            raise OSError("the disk filled")
        publish(relative, fill)

    monkeypatch.setattr(docs, "_publish", flaky)
    assert docs.main(["--json"]) == 1
    out, err = capfd.readouterr()
    document = json.loads(out)
    assert document["written"] == calls[:2]
    assert "already" in err and calls[0] in err
    # No staging file is left behind, and a retry converges.
    assert not [p for p in root.rglob("*.tmp")]
    monkeypatch.setattr(docs, "_publish", publish)
    assert docs.main([]) == 0
    capfd.readouterr()
    assert docs.check() == ([], [])

    # An interrupt is 130, with the same accounting.
    (root / DOCS.RENDERS[0].destination).write_text("stale\n", encoding="utf-8")
    (root / DOCS.RENDERS[1].destination).write_text("stale\n", encoding="utf-8")

    def interrupted(relative: str, fill: bytes | str) -> None:
        if relative == DOCS.RENDERS[1].destination:
            raise KeyboardInterrupt
        publish(relative, fill)

    monkeypatch.setattr(docs, "_publish", interrupted)
    assert docs.main(["--json"]) == 130
    out, _err = capfd.readouterr()
    assert json.loads(out)["written"] == [DOCS.RENDERS[0].destination]
    assert json.loads(out)["exit_code"] == 130

    # A refresh whose own check disagrees isn't a success.
    monkeypatch.setattr(docs, "_publish", publish)
    monkeypatch.setattr(docs, "check", lambda: (["x.md"], []))
    assert docs.main(["--json"]) == 1
    out, _err = capfd.readouterr()
    assert "its own check" in json.loads(out)["message"]


def test_unwritable_output_doesnt_trace_back(tmp_path: Path) -> None:
    root = _repo(tmp_path)
    assert _run(root).returncode == 0
    script = str(root / "scripts/embed_userguides.py")

    def piped(args: list[str], stream: str) -> tuple[int, str, str]:
        read_end, write_end = os.pipe()
        os.close(read_end)
        process = subprocess.Popen(
            [sys.executable, script, *args], text=True,
            stdout=write_end if stream == "stdout" else subprocess.PIPE,
            stderr=write_end if stream == "stderr" else subprocess.PIPE)
        os.close(write_end)
        out, err = process.communicate(timeout=30)
        return process.returncode, out or "", err or ""

    for args in ([], ["--check"], ["--check", "--json"], ["--help"]):
        code, _out, err = piped(args, "stdout")
        assert code == 2, (args, err)
        assert "Traceback" not in err
    code, _out, err = piped([], "stdout")
    assert "the refresh itself finished" in err
    # A stderr that can't be written doesn't move a verdict either way.
    code, out, _err = piped(["--check"], "stderr")
    assert code == 0 and "current" in out
    (root / DOCS.RENDERS[0].destination).write_text("stale\n", encoding="utf-8")
    code, out, _err = piped(["--check", "--json"], "stderr")
    assert code == 1 and json.loads(out)["stale"]


def test_a_restrictive_umask_doesnt_break_a_refresh(tmp_path: Path) -> None:
    # A fresh tree under the worst umask there is. The directories the
    # run creates get an explicit mode, and the documents go through the
    # descriptor the staging open returned, so neither asks the umask.
    root = _repo(tmp_path / "fresh")
    done = _run_umask(root, 0o777, "--json")
    assert done.returncode == 0, done.stderr
    total = len(DOCS.RENDERS) + len(DOCS.PACKAGE_LINKS)
    assert len(_document(done)["written"]) == total  # type: ignore[arg-type]
    for relative in ("common/docs/dagrun/rendered",
                     "common/docs/dagrun/rendered/python", "py/dagrun"):
        assert stat.S_IMODE((root / relative).stat().st_mode) == 0o755, relative
    destination = root / DOCS.RENDERS[0].destination
    assert stat.S_IMODE(destination.stat().st_mode) == 0o644
    assert _run(root, "--check").returncode == 0

    # The same for a private umask, which used to leave 0700 directories
    # around documents the script deliberately makes 0644.
    private = _repo(tmp_path / "private")
    assert _run_umask(private, 0o077).returncode == 0
    rendered = private / "common/docs/dagrun/rendered"
    assert stat.S_IMODE(rendered.stat().st_mode) == 0o755

    # A completely existing tree is the case that used to fail forever,
    # since reopening the staging file by name gave its mode a vote.
    for mask in (0o200, 0o222, 0o777):
        destination.write_text("stale\n", encoding="utf-8")
        done = _run_umask(root, mask, "--json")
        assert done.returncode == 0, (oct(mask), done.stderr)
        assert _document(done)["written"] == [DOCS.RENDERS[0].destination]
        assert not [q for q in root.rglob("*.tmp")]
        assert _run(root, "--check").returncode == 0
    # A link-only refresh doesn't mind either.
    (root / DOCS.PACKAGE_LINKS[0].destination).unlink()
    assert _run_umask(root, 0o222).returncode == 0
    assert _run(root, "--check").returncode == 0


def test_an_interrupt_between_syscalls_names_what_landed(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    # A real signal delivered after the rename returned, where the
    # accounting used to be a list append the signal could land in
    # front of.
    root = _repo(tmp_path / "renamed")
    docs = _library(root, monkeypatch)
    replace = os.replace
    calls: list[str] = []

    def renamed(src: object, dst: object) -> None:
        replace(src, dst)  # type: ignore[arg-type]
        calls.append(str(dst))
        if len(calls) == 1:
            os.kill(os.getpid(), signal.SIGINT)

    monkeypatch.setattr(os, "replace", renamed)
    # Pytest's own SIGINT handling would take the signal for itself.
    previous = signal.signal(signal.SIGINT, signal.default_int_handler)
    try:
        assert docs.main(["--json"]) == 130
    finally:
        signal.signal(signal.SIGINT, previous)
    monkeypatch.setattr(os, "replace", replace)
    out, err = capfd.readouterr()
    document = json.loads(out)
    assert (root / DOCS.RENDERS[0].destination).is_file()
    assert document["written"] == [DOCS.RENDERS[0].destination]
    assert document["exit_code"] == 130
    assert "common/docs/dagrun/rendered/python" in document["created_directories"]
    assert DOCS.RENDERS[0].destination in err
    assert not [q for q in root.rglob("*.tmp")]

    # An interrupt at the staging descriptor's close used to leak the
    # staging file unnamed, because the run only learned its name
    # afterwards. The settle step closes and removes it.
    root = _repo(tmp_path / "close")
    docs = _library(root, monkeypatch)
    publish, close = docs._publish, os.close
    armed: list[int] = []

    def closing(relative: str, fill: bytes | str) -> None:
        armed.append(1)
        publish(relative, fill)

    def interrupted_close(fd: int) -> None:
        if armed:
            armed.clear()
            raise KeyboardInterrupt
        close(fd)

    monkeypatch.setattr(docs, "_publish", closing)
    monkeypatch.setattr(os, "close", interrupted_close)
    assert docs.main(["--json"]) == 130
    monkeypatch.setattr(os, "close", close)
    out, _err = capfd.readouterr()
    assert json.loads(out)["written"] == []
    assert not [q for q in root.rglob("*.tmp")]

    # The neighbouring points take the same path: the preflight hasn't
    # begun a refresh to account for, the self-check has all of it, and
    # a signal in the cleanup after a failure keeps that failure.
    root = _repo(tmp_path / "early")
    docs = _library(root, monkeypatch)
    monkeypatch.setattr(docs, "_preflight",
                        lambda rendered: (_ for _ in ()).throw(KeyboardInterrupt))
    assert docs.main(["--json"]) == 130
    out, _err = capfd.readouterr()
    assert "written" not in json.loads(out)

    root = _repo(tmp_path / "selfcheck")
    docs = _library(root, monkeypatch)
    monkeypatch.setattr(docs, "check",
                        lambda: (_ for _ in ()).throw(KeyboardInterrupt))
    assert docs.main(["--json"]) == 130
    out, _err = capfd.readouterr()
    total = len(DOCS.RENDERS) + len(DOCS.PACKAGE_LINKS)
    assert len(json.loads(out)["written"]) == total

    root = _repo(tmp_path / "cleanup")
    assert _run(root).returncode == 0
    (root / DOCS.RENDERS[0].destination).write_text("stale\n", encoding="utf-8")
    docs = _library(root, monkeypatch)
    unlink = os.unlink
    hits: list[int] = []

    def full(src: object, dst: object) -> None:
        raise OSError(28, "No space left on device", str(src))

    def interrupted_unlink(path: object, **kwargs: object) -> None:
        if not hits and str(path).endswith(".tmp"):
            hits.append(1)
            raise KeyboardInterrupt
        unlink(path)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "replace", full)
    monkeypatch.setattr(os, "unlink", interrupted_unlink)
    assert docs.main(["--json"]) == 130
    monkeypatch.setattr(os, "replace", replace)
    monkeypatch.setattr(os, "unlink", unlink)
    out, _err = capfd.readouterr()
    document = json.loads(out)
    assert "No space left on device" in document["message"]
    assert str(root) not in out
    assert not [q for q in root.rglob("*.tmp")]


def test_an_interrupt_in_the_output_doesnt_trace_back_or_double_up(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    write = os.write

    def partial(fd: int, data: bytes) -> int:
        if fd == 1:
            write(1, data[:40])
            raise KeyboardInterrupt
        return write(fd, data)

    scenarios: list[tuple[str, list[str], str]] = [
        ("check-json", ["--check", "--json"], "stale"),
        ("check-text", ["--check"], "ok"),
        ("generate-json", ["--json"], "stale"),
        ("generate-text", [], "stale"),
        ("help", ["--help"], "ok"),
        ("parser", ["--json", "--bogus"], "ok"),
    ]
    for label, args, setup in scenarios:
        root = _repo(tmp_path / label)
        assert _run(root).returncode == 0
        if setup == "stale":
            (root / DOCS.RENDERS[0].destination).write_text(
                "stale\n", encoding="utf-8")
        docs = _library(root, monkeypatch)
        hits: list[int] = []

        def once(fd: int, data: bytes, hits: list[int] = hits) -> int:
            if fd == 1 and not hits:
                hits.append(1)
                return partial(fd, data)
            return write(fd, data)

        monkeypatch.setattr(os, "write", once)
        assert docs.main(args) == 130, label
        monkeypatch.setattr(os, "write", write)
        out, err = capfd.readouterr()
        assert "Traceback" not in err, label
        # One output, never a second document glued to a partial first.
        assert out.count("embed-userguides") <= 1, (label, out)
        assert out.count("{") <= 1, (label, out)
        assert "interrupted while writing" in err, (label, err)
        if label.startswith("generate"):
            assert DOCS.RENDERS[0].destination in err, label
        if label == "parser":
            assert "unrecognized arguments" in err

    # A signal in a failure's own stderr write still answers, and the
    # failure it was reporting travels with the interrupt.
    root = _repo(tmp_path / "fail-stderr")
    (root / "LICENSE").unlink()
    docs = _library(root, monkeypatch)
    hits = []

    def stopped(fd: int, data: bytes) -> int:
        if fd == 2 and not hits:
            hits.append(1)
            raise KeyboardInterrupt
        return write(fd, data)

    monkeypatch.setattr(os, "write", stopped)
    assert docs.main(["--json"]) == 130
    monkeypatch.setattr(os, "write", write)
    out, _err = capfd.readouterr()
    document = json.loads(out)
    assert document["exit_code"] == 130
    assert "LICENSE" in document["message"]


def test_a_failed_cleanup_keeps_the_original_failure(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    replace = os.replace
    for label, failure, code in (
            ("enospc", OSError(28, "No space left on device"), 1),
            ("interrupt", KeyboardInterrupt(), 130)):
        root = _repo(tmp_path / label)
        assert _run(root).returncode == 0
        for item in DOCS.RENDERS[:2]:
            (root / item.destination).write_text("stale\n", encoding="utf-8")
        docs = _library(root, monkeypatch)
        parent = (root / DOCS.RENDERS[1].destination).parent
        calls: list[str] = []

        def moved(src: object, dst: object, calls: list[str] = calls,
                  parent: Path = parent, failure: BaseException = failure) -> None:
            calls.append(str(dst))
            if len(calls) == 2:
                if isinstance(failure, OSError):
                    failure.filename = str(src)
                parent.chmod(0o555)
                raise failure
            replace(src, dst)  # type: ignore[arg-type]

        monkeypatch.setattr(os, "replace", moved)
        try:
            assert docs.main(["--json"]) == code, label
        finally:
            monkeypatch.setattr(os, "replace", replace)
            parent.chmod(0o755)
        out, err = capfd.readouterr()
        document = json.loads(out)
        assert document["written"] == [DOCS.RENDERS[0].destination], label
        staging = document["staging_file"]
        assert staging.startswith("common/docs/dagrun/rendered/python/.")
        assert (root / staging).is_file()
        assert staging in err
        # The message names the relative destination and what the
        # system said, never an absolute path or the staging name.
        assert str(root) not in out + err, label
        assert staging not in document["message"], label
        if label == "enospc":
            assert "No space left on device" in document["message"]
            assert DOCS.RENDERS[1].destination in document["message"]

    # Directories a failed first publish made are named, beside a
    # written list that's honestly empty.
    root = _repo(tmp_path / "mkdir-fail")
    docs = _library(root, monkeypatch)
    publish, opened = docs._publish, os.open
    armed: list[int] = []

    def publishing(relative: str, fill: bytes | str) -> None:
        armed.append(1)
        publish(relative, fill)

    def full(path: object, flags: int, mode: int = 0o777) -> int:
        if armed:
            armed.clear()
            raise OSError(28, "No space left on device", str(path))
        return opened(path, flags, mode)  # type: ignore[arg-type]

    monkeypatch.setattr(docs, "_publish", publishing)
    monkeypatch.setattr(os, "open", full)
    assert docs.main(["--json"]) == 1
    monkeypatch.setattr(os, "open", opened)
    out, err = capfd.readouterr()
    document = json.loads(out)
    assert document["written"] == []
    assert document["created_directories"] == [
        "common/docs/dagrun/rendered", "common/docs/dagrun/rendered/python"]
    assert "No space left on device" in document["message"]
    assert str(root) not in out + err

    # An ancestor swapped for a symlink after the preflight is judged
    # before anything is made below it, so the missing child doesn't
    # get created outside the repository.
    root = _repo(tmp_path / "swap")
    outside = tmp_path / "swap-outside"
    outside.mkdir()
    docs = _library(root, monkeypatch)
    publish = docs._publish
    swapped: list[int] = []

    def swap(relative: str, fill: bytes | str) -> None:
        if not swapped:
            swapped.append(1)
            (root / "common/docs/dagrun/rendered").symlink_to(
                outside, target_is_directory=True)
        publish(relative, fill)

    monkeypatch.setattr(docs, "_publish", swap)
    assert docs.main(["--json"]) == 1
    out, _err = capfd.readouterr()
    assert list(outside.iterdir()) == []
    assert "is a symlink" in json.loads(out)["message"]
    assert json.loads(out)["written"] == []


def test_an_unreadable_render_keeps_the_rest_of_the_check(
        tmp_path: Path) -> None:
    root = _repo(tmp_path / "mode")
    assert _run(root).returncode == 0
    destination = root / DOCS.RENDERS[0].destination
    (root / DOCS.RENDERS[1].destination).write_text(
        "stale agent-utils\n", encoding="utf-8")
    destination.chmod(0)
    try:
        if os.access(destination, os.R_OK):
            pytest.skip("this user reads through mode 0000")
        done = _run(root, "--check", "--json")
        assert done.returncode == 1
        document = _document(done)
        # Counted stale, since current is a claim about bytes the check
        # read, and named as unjudged beside it, since a refresh won't
        # simply repair it.
        assert document["stale"] == [DOCS.RENDERS[0].destination,
                                     DOCS.RENDERS[1].destination]
        assert document["unjudged"] == [DOCS.RENDERS[0].destination]
        violations = document["violations"]
        assert isinstance(violations, list) and len(violations) == 1
        text = _run(root, "--check")
        assert text.returncode == 1
        assert "counted stale above" in text.stderr
        assert DOCS.RENDERS[1].destination in text.stderr
        # Generation still refuses, because it can't judge what it
        # would replace, and it refuses by the relative name.
        refused = _run(root, "--json")
        assert refused.returncode == 1
        assert DOCS.RENDERS[0].destination in str(_document(refused)["message"])
        assert str(root) not in refused.stdout + refused.stderr
    finally:
        destination.chmod(0o644)

    # A parent without execute permission, at either depth, is the
    # same shape rather than an aborted report.
    for label, relative in (("leaf", "common/docs/dagrun/rendered/python"),
                            ("trunk", "common/docs/dagrun/rendered")):
        root = _repo(tmp_path / label)
        assert _run(root).returncode == 0
        other = DOCS.RENDERS[len(DOCS.RENDERS) // 2].destination
        (root / other).write_text("stale agent-utils\n", encoding="utf-8")
        parent = root / relative
        parent.chmod(0o444)
        try:
            done = _run(root, "--check", "--json")
            assert done.returncode == 1, (label, done.stderr)
            document = _document(done)
            assert DOCS.RENDERS[0].destination in document["unjudged"]  # type: ignore[operator]
            assert DOCS.RENDERS[0].destination in document["stale"]  # type: ignore[operator]
            assert other in document["stale"]  # type: ignore[operator]
            assert other not in document["unjudged"]  # type: ignore[operator]
            assert document["violations"]
        finally:
            parent.chmod(0o755)


def test_a_closed_stdout_refuses_before_any_work(tmp_path: Path) -> None:
    for label in ("closed", "readonly"):
        root = _repo(tmp_path / label)
        before = _snapshot(root)
        script = str(root / "scripts/embed_userguides.py")
        if label == "closed":
            done = subprocess.run(
                [sys.executable, "-c",
                 f"import os; os.close(1); os.execv({sys.executable!r}, "
                 f"[{sys.executable!r}, {script!r}, '--json'])"],
                capture_output=True, text=True, timeout=30)
        else:
            with open(root / "LICENSE", "rb") as readable:
                done = subprocess.run([sys.executable, script, "--json"],
                                      stdout=readable, stderr=subprocess.PIPE,
                                      text=True, timeout=30)
        assert done.returncode == 2, (label, done.stderr)
        assert "stdout is closed" in done.stderr
        assert _snapshot(root) == before, label

    # A full disk can't be known in advance, and it keeps the note that
    # says the refresh itself finished.
    root = _repo(tmp_path / "full")
    script = str(root / "scripts/embed_userguides.py")
    with open("/dev/full", "wb") as full:
        done = subprocess.run([sys.executable, script, "--json"], stdout=full,
                              stderr=subprocess.PIPE, text=True, timeout=30)
    assert done.returncode == 2
    assert "the refresh itself finished" in done.stderr
    assert _run(root, "--check").returncode == 0


def test_special_bits_and_escape_cuts_dont_survive(tmp_path: Path) -> None:
    root = _repo(tmp_path)
    assert _run(root).returncode == 0
    destination = root / DOCS.RENDERS[0].destination
    for mode in (0o4755, 0o2755, 0o1755):
        destination.write_text("stale\n", encoding="utf-8")
        destination.chmod(mode)
        assert _run(root).returncode == 0, oct(mode)
        assert stat.S_IMODE(destination.stat().st_mode) == 0o755, oct(mode)
        assert _run(root, "--check").returncode == 0
    # An ordinary mode still rides through.
    destination.chmod(0o640)
    destination.write_text("stale\n", encoding="utf-8")
    assert _run(root).returncode == 0
    assert stat.S_IMODE(destination.stat().st_mode) == 0o640

    for padding in range(1990, 2002):
        text = DOCS._refusal_text("x" * padding + "\udcff" + "y" * 50)
        assert len(text) <= 2000
        assert "\\udcff" in text or "\\u" not in text.removesuffix("..."), padding


def test_a_failed_syscall_doesnt_claim_what_it_didnt_make(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    # Recording a name before its syscall is for a signal, which leaves
    # the outcome unknown. An ordinary refusal is knowledge: the run
    # didn't make the thing, and the report may not claim it anyway
    # just because a moved permission also hides the name from the
    # settle step.
    root = _repo(tmp_path / "mkdir")
    rendered = root / "common/docs/dagrun/rendered"
    rendered.mkdir()
    docs = _library(root, monkeypatch)
    mkdir = os.mkdir

    def moved(path: object, mode: int = 0o777, **kwargs: object) -> None:
        if str(path).endswith("rendered/python"):
            rendered.chmod(0o444)
        mkdir(path, mode, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "mkdir", moved)
    try:
        assert docs.main(["--json"]) == 1
    finally:
        monkeypatch.setattr(os, "mkdir", mkdir)
        rendered.chmod(0o755)
    out, _err = capfd.readouterr()
    document = json.loads(out)
    assert "cannot create directory common/docs/dagrun/rendered/python" \
        in document["message"]
    assert "created_directories" not in document
    assert not (rendered / "python").exists()

    # The staging twin: an open refused behind a mode 0000 parent
    # didn't leave a staging file, though the destination itself
    # honestly can't be judged there.
    root = _repo(tmp_path / "staging")
    assert _run(root).returncode == 0
    destination = root / DOCS.RENDERS[0].destination
    destination.write_text("stale\n", encoding="utf-8")
    docs = _library(root, monkeypatch)
    publish = docs._publish

    def closed(relative: str, fill: bytes | str) -> None:
        destination.parent.chmod(0)
        publish(relative, fill)

    monkeypatch.setattr(docs, "_publish", closed)
    try:
        assert docs.main(["--json"]) == 1
    finally:
        destination.parent.chmod(0o755)
    out, _err = capfd.readouterr()
    document = json.loads(out)
    assert "staging_file" not in document
    assert document["unjudged"] == [DOCS.RENDERS[0].destination]
    assert not [q for q in root.rglob("*.tmp")]

    # A link's symlink syscall gets the same honesty. The staging file
    # was already unlinked, so a refused symlink beside a parent that
    # lost execute permission still names no staging file.
    root = _repo(tmp_path / "symlink")
    assert _run(root).returncode == 0
    link = root / DOCS.PACKAGE_LINKS[0].destination
    link.unlink()
    docs = _library(root, monkeypatch)
    symlink = os.symlink

    def refused(src: object, dst: object, **kwargs: object) -> None:
        link.parent.chmod(0o444)
        raise OSError(28, "No space left on device", str(dst))

    monkeypatch.setattr(os, "symlink", refused)
    try:
        assert docs.main(["--json"]) == 1
    finally:
        monkeypatch.setattr(os, "symlink", symlink)
        link.parent.chmod(0o755)
    out, _err = capfd.readouterr()
    document = json.loads(out)
    assert "No space left on device" in document["message"]
    assert "staging_file" not in document
    assert not [q for q in root.rglob("*.tmp")]

    # The neighbouring failure keeps its claim, though: a directory
    # whose chmod refused was still made, and the report says so.
    root = _repo(tmp_path / "chmod")
    docs = _library(root, monkeypatch)
    chmod = os.chmod
    hits: list[int] = []

    def once(path: object, mode: int, **kwargs: object) -> None:
        if not hits and str(path).endswith("dagrun/rendered"):
            hits.append(1)
            raise PermissionError(13, "Permission denied", str(path))
        chmod(path, mode, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "chmod", once)
    try:
        assert docs.main(["--json"]) == 1
    finally:
        monkeypatch.setattr(os, "chmod", chmod)
    out, _err = capfd.readouterr()
    assert json.loads(out)["created_directories"] == [
        "common/docs/dagrun/rendered"]
    assert (root / "common/docs/dagrun/rendered").is_dir()


def test_a_directory_is_judged_before_the_run_builds_below_it(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    mkdir = os.mkdir
    for label in ("swapped", "raced"):
        root = _repo(tmp_path / label)
        outside = tmp_path / f"{label}-outside"
        outside.mkdir()
        outside.chmod(0o700)
        docs = _library(root, monkeypatch)
        hits: list[int] = []

        def racing(path: object, mode: int = 0o777,
                   label: str = label, outside: Path = outside,
                   hits: list[int] = hits, **kwargs: object) -> None:
            if str(path).endswith("dagrun/rendered") and not hits:
                hits.append(1)
                if label == "swapped":
                    # The mkdir returned, and an external actor swapped
                    # the new directory for a symlink before the run
                    # could chmod it or make anything below it.
                    mkdir(path, mode, **kwargs)  # type: ignore[arg-type]
                    Path(str(path)).rmdir()
                    Path(str(path)).symlink_to(outside, target_is_directory=True)
                    return
                Path(str(path)).symlink_to(outside, target_is_directory=True)
                raise FileExistsError(17, "File exists", str(path))
            mkdir(path, mode, **kwargs)  # type: ignore[arg-type]

        monkeypatch.setattr(os, "mkdir", racing)
        try:
            assert docs.main(["--json"]) == 1, label
        finally:
            monkeypatch.setattr(os, "mkdir", mkdir)
        out, _err = capfd.readouterr()
        document = json.loads(out)
        assert "is a symlink" in document["message"], label
        # Nothing was built outside, and the outside directory didn't
        # even take the chmod meant for the run's own directory.
        assert list(outside.iterdir()) == [], label
        assert stat.S_IMODE(outside.stat().st_mode) == 0o700, label
        outside.chmod(0o755)
        if label == "swapped":
            # The run did create it before the swap, so that much of
            # the accounting stands.
            assert document["created_directories"] == [
                "common/docs/dagrun/rendered"]
        else:
            assert "created_directories" not in document

    # Another actor's plain directory still stands with its own mode,
    # and the refresh simply builds below it.
    root = _repo(tmp_path / "plain")
    docs = _library(root, monkeypatch)
    hits = []

    def theirs(path: object, mode: int = 0o777, **kwargs: object) -> None:
        if str(path).endswith("dagrun/rendered") and not hits:
            hits.append(1)
            mkdir(path, 0o700, **kwargs)  # type: ignore[arg-type]
            raise FileExistsError(17, "File exists", str(path))
        mkdir(path, mode, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "mkdir", theirs)
    try:
        assert docs.main(["--json"]) == 0
    finally:
        monkeypatch.setattr(os, "mkdir", mkdir)
    capfd.readouterr()
    rendered = root / "common/docs/dagrun/rendered"
    assert stat.S_IMODE(rendered.stat().st_mode) == 0o700
    assert docs.check() == ([], [])

    # The explicit mode is the whole decision: a setgid, group-writable
    # parent doesn't pass either bit to a directory the run creates,
    # because the script makes ordinary tracked documents in a tree
    # whose directory modes git doesn't record.
    root = _repo(tmp_path / "setgid")
    parent = root / "common/docs/dagrun"
    parent.chmod(0o2775)
    try:
        assert _run(root, "--json").returncode == 0
    finally:
        parent.chmod(0o755)
    for relative in ("common/docs/dagrun/rendered",
                     "common/docs/dagrun/rendered/python"):
        assert stat.S_IMODE((root / relative).stat().st_mode) == 0o755, relative


def test_an_interrupt_keeps_130_when_stdout_is_full(tmp_path: Path) -> None:
    # The stderr accounting lands in every one of these, so a full
    # stdout doesn't get to demote an interrupt to the output exit.
    hooks = {
        "publish": ("docs._publish = lambda *a: "
                    "(_ for _ in ()).throw(KeyboardInterrupt)\n"),
        "check": ("docs._check = lambda: "
                  "(_ for _ in ()).throw(KeyboardInterrupt)\n"),
        "failure": ("write, hits = os.write, []\n"
                    "def stopped(fd, data):\n"
                    "    if fd == 2 and not hits:\n"
                    "        hits.append(1); raise KeyboardInterrupt\n"
                    "    return write(fd, data)\n"
                    "os.write = stopped\n"),
    }
    for label, hook in hooks.items():
        root = _repo(tmp_path / label)
        args = ["--json"]
        if label == "check":
            assert _run(root).returncode == 0
            args = ["--check", "--json"]
        if label == "failure":
            (root / "LICENSE").unlink()
        script = str(root / "scripts/embed_userguides.py")
        code = ("import importlib.util, os, sys\n"
                f"spec = importlib.util.spec_from_file_location('emb', {script!r})\n"
                "docs = importlib.util.module_from_spec(spec)\n"
                "sys.modules['emb'] = docs; spec.loader.exec_module(docs)\n"
                + hook
                + "os.dup2(os.open('/dev/full', os.O_WRONLY), 1)\n"
                + f"raise SystemExit(docs.main({args!r}))\n")
        done = subprocess.run([sys.executable, "-c", code],
                              capture_output=True, text=True, timeout=30)
        assert done.returncode == 130, (label, done.stderr)
        assert "interrupted" in done.stderr, label
        assert "Traceback" not in done.stderr, label

    # A plain failure to the same full stdout still belongs to the
    # output, at exit 2.
    root = _repo(tmp_path / "plain")
    (root / "LICENSE").unlink()
    with open("/dev/full", "wb") as full:
        done = subprocess.run(
            [sys.executable, str(root / "scripts/embed_userguides.py"), "--json"],
            stdout=full, stderr=subprocess.PIPE, text=True, timeout=30)
    assert done.returncode == 2
    assert "LICENSE" in done.stderr


def test_a_stdout_that_cant_be_written_refuses_by_access_mode(
        tmp_path: Path) -> None:
    # Access mode 3 is neither writable spelling, so the kernel won't
    # write to it. The run asks whether the mode is one of the two
    # writable ones, rather than refusing read-only by name and
    # letting the class through in its other spelling.
    root = _repo(tmp_path / "repo-root")
    before = _snapshot(root)
    script = str(root / "scripts/embed_userguides.py")
    out = tmp_path / "out"
    out.write_text("x\n", encoding="utf-8")
    try:
        fd = os.open(out, 3)
    except OSError:
        pytest.skip("this system has no access mode 3")
    try:
        done = subprocess.run([sys.executable, script, "--json"], stdout=fd,
                              stderr=subprocess.PIPE, text=True, timeout=30)
    finally:
        os.close(fd)
    assert done.returncode == 2, done.stderr
    assert "stdout is closed" in done.stderr
    assert _snapshot(root) == before
    if hasattr(os, "O_PATH"):
        fd = os.open(root / "LICENSE", os.O_PATH)
        try:
            done = subprocess.run([sys.executable, script, "--json"], stdout=fd,
                                  stderr=subprocess.PIPE, text=True, timeout=30)
        finally:
            os.close(fd)
        assert done.returncode == 2, done.stderr
        assert _snapshot(root) == before


def test_a_source_behind_a_closed_parent_is_named(tmp_path: Path) -> None:
    if os.geteuid() == 0:
        pytest.skip("root reads through a closed parent")
    # Stripping a raw error's filename mustn't lose the name entirely,
    # and the is_file judgement is where a parent without execute
    # permission refuses. The script names the relative path itself,
    # for a template, a fragment, a standalone source and a link
    # target alike.
    source = DOCS.STANDALONE_DOCUMENTS[0].source
    cases = [
        ("template", "common/docs/dagrun", ["--check", "--json"],
         DOCS.RENDERS[0].template),
        ("fragment", "common/docs/dagrun/fragments", ["--check", "--json"],
         DOCS.RENDERS[0].fragment),
        ("standalone-check", str(Path(source).parent), ["--check", "--json"],
         source),
        ("standalone-generate", str(Path(source).parent), ["--json"], source),
        ("target", "skills/agentctl", ["--json"], "skills/agentctl/SKILL.md"),
    ]
    for label, relative, args, named in cases:
        root = _repo(tmp_path / label)
        assert _run(root).returncode == 0, label
        parent = root / relative
        parent.chmod(0o444)
        try:
            done = _run(root, *args)
        finally:
            parent.chmod(0o755)
        assert done.returncode == 1, (label, done.stderr)
        assert _document(done)["message"] == \
            f"cannot judge {named}: Permission denied", label
        assert str(root) not in done.stdout + done.stderr, label


def test_an_interrupt_in_the_prologue_doesnt_leak_the_run(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    # A signal before the run existed used to leave the fresh run
    # installed, interrupted flag and all, so a later library refresh
    # in the same process wrote one path and raised a signal nobody
    # sent. The guard restores what it found, whichever prologue it
    # was.
    root = _repo(tmp_path)
    docs = _library(root, monkeypatch)
    scan = docs._json_in_argv
    hits: list[int] = []

    def once(words: list[str]) -> bool:
        if not hits:
            hits.append(1)
            raise KeyboardInterrupt
        return scan(words)  # type: ignore[no-any-return]

    monkeypatch.setattr(docs, "_json_in_argv", once)
    assert docs.main(["--json"]) == 130
    out, _err = capfd.readouterr()
    assert json.loads(out)["exit_code"] == 130
    assert docs._RUN is None
    total = len(DOCS.RENDERS) + len(DOCS.PACKAGE_LINKS)
    assert len(docs.generate()) == total
    assert docs._RUN is None
    assert docs.check() == ([], [])

    (root / DOCS.RENDERS[0].destination).write_text("stale\n", encoding="utf-8")
    helper = docs._run
    stopped: list[int] = []

    def leaky() -> object:
        found = helper()
        if not stopped:
            stopped.append(1)
            raise KeyboardInterrupt
        return found

    monkeypatch.setattr(docs, "_run", leaky)
    with pytest.raises(KeyboardInterrupt):
        docs.generate()
    assert docs._RUN is None
    assert docs.generate() == [DOCS.RENDERS[0].destination]
    assert docs._RUN is None
