"""Differential: wrkslotsd doctor-text/audit-text against Python.

#562 rust-primary-wrkslots soak slice: the Python `doctor` envelope
(schema/roots/layout/machines/event_counts/active/max_active_slots/
findings) and human form, and the Python `audit` human form and gate
exit codes, at parity, so the soak launcher can run both commands in
Rust in both formats. Findings include the real filesystem/Git
storage census on this fixture (missing slot directories).
"""

from __future__ import annotations

import datetime as dt
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import cast

import pytest

from wrkslots.tests.test_doctor_state_rust import _fixture, _root

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_status_cli_rust import change_mid_read_env


AU_ROOT = Path(__file__).resolve().parents[3]


def _python(root: Path, command: str, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), command, *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _rust(root: Path, command: str, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), command, "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


def _normalized(document: dict[str, object]) -> dict[str, object]:
    active = cast(list[dict[str, object]], document["active"])
    for record in active:
        age = cast(int, record.pop("heartbeat_age_seconds"))
        assert age >= 0
    # #1706: per-phase timings and subprocess counts describe the run,
    # not the registry; two editions never agree on them exactly.
    document.pop("timings", None)
    document.pop("subprocesses", None)
    return document


def test_doctor_json_envelope_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "doctor", "--format", "json")
    rust_result = _rust(root, "doctor-text", "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    kinds = [str(item["kind"]) for item in cast(list[dict[str, object]], rust_document["findings"])]
    # Storage drift (missing slot directories) leads, then the
    # operational findings the scoped parse-doctor already covered.
    assert "directory-without-row" in kinds or "row-without-directory" in kinds
    for kind in (
        "invalid-hold",
        "dead-owner",
        "unfinished-journal",
        "partial-atomic-update",
        "cap-breach",
    ):
        assert kind in kinds


def test_doctor_human_form_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "doctor")
    rust_result = _rust(root, "doctor-text")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    assert rust_result.stdout == python_result.stdout


def test_doctor_all_machines_json_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "doctor", "--all-machines", "--format", "json")
    rust_result = _rust(root, "doctor-text", "--all-machines", "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)


def test_doctor_owner_release_void_matches_python(tmp_path: Path) -> None:
    from wrkslots import cli as wrkslots_cli

    root = _root(tmp_path)
    _fixture(root)
    control = root / "worktrees"
    active = json.loads((control / "ACTIVE.node-a.json").read_text())
    record = active["slots"][0]
    core: dict[str, object] = {
        "schema": 1,
        "machine": "node-a",
        "sequence": 1,
        "previous_sha256": "0" * 64,
        "recorded_at": "2026-10-26T04:00:00Z",
        "kind": "owner-released",
        "payload": {
            "slot": record["slot"],
            "generation": record["generation"],
            "heartbeat_at": record["heartbeat_at"],
            "owner": record["owner"],
            "agent": record["agent"],
            "handoff": {
                "path": str(control / "HANDOFF.node-a.slot-a.1.json"),
                "sha256": "c" * 64,
                "source": "write-handoff",
                "intent_sequence": 1,
            },
        },
    }
    # A present event log must hold a complete imported state before
    # the release event, in both editions.
    (control / "HOLD.6.node-a.slot-b.json").unlink()
    imported: dict[str, object] = {
        "schema": 1,
        "machine": "node-a",
        "sequence": 1,
        "previous_sha256": "0" * 64,
        "recorded_at": "2026-10-26T03:00:00Z",
        "kind": "state-imported",
        "payload": {
            "active": active,
            "archive": {"schema": 2, "machine": "node-a", "revision": 3, "records": []},
            "holds": [],
        },
    }
    first = {**imported, "sha256": wrkslots_cli._event_digest(imported)}
    core["sequence"] = 2
    core["previous_sha256"] = first["sha256"]
    event = {**core, "sha256": wrkslots_cli._event_digest(core)}
    events = control / "EVENTS.node-a"
    (events / "00000000000000000001.json").write_text(json.dumps(first))
    (events / "00000000000000000002.json").write_text(json.dumps(event))
    python_result = _python(root, "doctor", "--format", "json")
    rust_result = _rust(root, "doctor-text", "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    kinds = [str(item["kind"]) for item in cast(list[dict[str, object]], rust_document["findings"])]
    assert "owner-release-void" in kinds
    rows = cast(list[dict[str, object]], rust_document["active"])
    assert rows[0]["owner_release"]["state"] == "void"  # type: ignore[index]


def test_doctor_two_unavailable_repositories_match_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    control = root / "worktrees"
    active_path = control / "ACTIVE.node-a.json"
    active = json.loads(active_path.read_text())
    active["slots"][1]["checkouts"][0]["repository"] = "../other-missing-repo"
    active_path.write_text(json.dumps(active))
    python_result = _python(root, "doctor", "--format", "json")
    rust_result = _rust(root, "doctor-text", "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    kinds = [str(item["kind"]) for item in cast(list[dict[str, object]], rust_document["findings"])]
    assert kinds.count("repository-evidence-unavailable") == 2


def test_doctor_refuses_duplicate_slot_in_both_editions(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    control = root / "worktrees"
    other_path = control / "ACTIVE.node-b.json"
    other = json.loads(other_path.read_text())
    other["slots"][0]["slot"] = "slot-a"
    other_path.write_text(json.dumps(other))
    python_result = _python(root, "doctor", "--format", "json")
    rust_result = _rust(root, "doctor-text", "--format", "json")
    assert python_result.returncode != 0
    assert rust_result.returncode != 0


@pytest.mark.load_quarantine  # #1267 wrkslots-load-robust
def test_audit_human_and_gate_match_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    # The audit refuses an interrupted registry in both editions;
    # remove the fixture's partial-update artefacts so the audit runs.
    control = root / "worktrees"
    (control / "ACTIVE.node-a.journal").unlink()
    (control / "ACTIVE.node-a.json.tmp.1").unlink()
    (control / "EVENTS.node-a" / "00000000000000000001.json.tmp.x").unlink()
    (control / "HOLD.6.node-a.slot-b.json").unlink()
    # The records name ../upstream-repo as their source repository;
    # give the audit a real repository to resolve.
    upstream = tmp_path / "upstream-repo"
    upstream.mkdir()
    subprocess.run(["git", "init", "-q", str(upstream)], check=True, timeout=60)
    subprocess.run(
        ["git", "-C", str(upstream), "commit", "-q", "--allow-empty", "-m", "seed"],
        check=True, timeout=60,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"},
    )
    python_result = _python(root, "audit", "--gate")
    rust_result = _rust(root, "audit-text", "--gate")
    assert rust_result.returncode == python_result.returncode, (
        rust_result.stdout,
        rust_result.stderr,
        python_result.stdout,
        python_result.stderr,
    )
    # Disk free space and heartbeat-derived verdicts can move between
    # the two runs; the verdict lines and gate block must agree once
    # the header's free-space figure is scrubbed.
    def scrub(text: str) -> list[str]:
        lines = []
        for line in text.splitlines():
            if line.startswith("worktrees="):
                head, _, _tail = line.partition(" free=")
                line = f"{head} free=<free>"
            lines.append(line)
        return lines

    assert scrub(rust_result.stdout) == scrub(python_result.stdout)


# #1097 wrkslots-doctor-identity: effective Git identity against configuration.identity.

_IDENTITY = "identity: {name: Slot Bot, email: slot-bot@example.invalid}\n"


def _identity_project(tmp_path: Path, *, identity: bool = True) -> tuple[Path, Path, Path]:
    from wrkslots.tests.test_remove_write_rust import _fixture as checkout_fixture

    root = checkout_fixture(tmp_path)
    if identity:
        config = root / ".wrkslots.yml"
        config.write_text(config.read_text() + _IDENTITY)
    home = tmp_path / "home"
    home.mkdir()
    return root, root / "worktrees" / "slot-a" / "repo", home


def _identity_git(cwd: Path, *args: str) -> None:
    from wrkslots.tests.test_remove_write_rust import _git

    _git(cwd, *args)


def _identity_findings(root: Path, home: Path) -> list[dict[str, object]]:
    """Both editions' identity-drift findings, which must agree."""

    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update({"HOME": str(home), "XDG_CONFIG_HOME": str(home / ".config")})
    python_env = dict(env, PYTHONPATH=str(AU_ROOT / "py"))
    python_result = subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), "doctor", "--format", "json"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=python_env,
    )
    rust_result = subprocess.run(
        [str(rust_wrkslotsd()), "doctor-text", "--root", str(root), "--format", "json"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr

    def drift(text: str) -> list[dict[str, object]]:
        findings = cast(list[dict[str, object]], json.loads(text)["findings"])
        return [item for item in findings if item["kind"] == "identity-drift"]

    python_drift = drift(python_result.stdout)
    assert drift(rust_result.stdout) == python_drift
    return python_drift


def test_doctor_is_silent_for_a_checkout_with_the_configured_identity(tmp_path: Path) -> None:
    root, checkout, home = _identity_project(tmp_path)
    _identity_git(tmp_path / "upstream-repo", "config", "extensions.worktreeConfig", "true")
    _identity_git(checkout, "config", "--worktree", "user.name", "Slot Bot")
    _identity_git(checkout, "config", "--worktree", "user.email", "slot-bot@example.invalid")
    assert _identity_findings(root, home) == []


def test_doctor_is_silent_without_a_configured_identity(tmp_path: Path) -> None:
    root, _checkout, home = _identity_project(tmp_path, identity=False)
    assert _identity_findings(root, home) == []


def test_doctor_names_a_worktree_override_and_its_origin(tmp_path: Path) -> None:
    root, checkout, home = _identity_project(tmp_path)
    _identity_git(tmp_path / "upstream-repo", "config", "extensions.worktreeConfig", "true")
    _identity_git(checkout, "config", "--worktree", "user.name", "Slot Bot")
    _identity_git(checkout, "config", "--worktree", "user.email", "agent@example.invalid")
    findings = _identity_findings(root, home)
    assert len(findings) == 1
    finding = findings[0]
    assert (finding["slot"], finding["checkout"], finding["scope"]) == ("slot-a", "repo", "row")
    detail = str(finding["detail"])
    assert detail.startswith("checkout repo: user.email is 'agent@example.invalid' from file:")
    assert "config.worktree" in detail
    assert detail.endswith(", configured 'slot-bot@example.invalid'")
    assert "user.name" not in detail


def test_doctor_names_a_global_fall_through(tmp_path: Path) -> None:
    root, _checkout, home = _identity_project(tmp_path)
    (home / ".gitconfig").write_text(
        "[user]\n\tname = Slot Bot\n\temail = person@example.invalid\n"
    )
    findings = _identity_findings(root, home)
    assert len(findings) == 1
    assert str(findings[0]["detail"]) == (
        f"checkout repo: user.email is 'person@example.invalid' from file:{home / '.gitconfig'}, "
        "configured 'slot-bot@example.invalid'"
    )


def test_doctor_names_a_shared_config_write(tmp_path: Path) -> None:
    root, checkout, home = _identity_project(tmp_path)
    _identity_git(checkout, "config", "user.name", "Slot Bot")
    _identity_git(checkout, "config", "user.email", "shared@example.invalid")
    findings = _identity_findings(root, home)
    assert len(findings) == 1
    detail = str(findings[0]["detail"])
    assert "user.email is 'shared@example.invalid' from file:" in detail
    assert "upstream-repo/.git/config," in detail


def test_doctor_names_an_unset_identity(tmp_path: Path) -> None:
    root, _checkout, home = _identity_project(tmp_path)
    findings = _identity_findings(root, home)
    assert [str(item["detail"]) for item in findings] == [
        "checkout repo: user.name is unset, configured 'Slot Bot'; "
        "user.email is unset, configured 'slot-bot@example.invalid'"
    ]

def test_both_editions_find_the_harness_root_from_a_slot_through_symlinks(
    tmp_path: Path,
) -> None:
    """#984: called through symlinks from a slot, each edition finds the harness root.

    The executables are reached through a harness's own symlinks, and the
    working directory through a symlinked path; both editions search from the
    working directory upward, never from the executable's location.
    """

    from wrkslots.tests.test_remove_write_rust import _fixture as checkout_fixture

    root = checkout_fixture(tmp_path / "real")
    via = tmp_path / "via"
    via.symlink_to(root, target_is_directory=True)
    slot = via / "worktrees" / "slot-a" / "repo"
    links = tmp_path / "harness-bin"
    links.mkdir()
    (links / "wrkslots").symlink_to(AU_ROOT / "py" / "bin" / "wrkslots")
    (links / "wrkslotsd").symlink_to(rust_wrkslotsd())
    for command in (
        [str(links / "wrkslots"), "doctor", "--format", "json"],
        [str(links / "wrkslotsd"), "doctor-text", "--format", "json"],
    ):
        result = subprocess.run(
            command, cwd=slot, capture_output=True, text=True, check=False, timeout=900,
        )
        assert result.returncode == 0, (command[0], result.stderr)
        assert json.loads(result.stdout)["project_root"] == str(root.resolve()), command[0]


def test_doctor_publishes_the_registry_after_a_change_mid_read_like_python(
    tmp_path: Path,
) -> None:
    """#1200 rust-status-consistency: a report never mixes two instants of the registry."""
    root = _root(tmp_path)
    _fixture(root)
    rust_result = subprocess.run(
        [str(rust_wrkslotsd()), "doctor-text", "--root", str(root), "--format", "json"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=change_mid_read_env(root, tmp_path),
    )
    python_result = _python(root, "doctor", "--format", "json")
    assert rust_result.returncode == python_result.returncode, (
        rust_result.stderr, python_result.stderr,
    )
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    first = cast(list[dict[str, object]], rust_document["active"])[0]
    assert first["task"] == "changed while measuring", first
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)


def test_doctor_worktrees_image_scope_matches_python(tmp_path: Path) -> None:
    for label, machines in (("listed", "[node-a]"), ("unlisted", "[other-host]")):
        base = tmp_path / label
        base.mkdir()
        root = _root(base)
        _fixture(root)
        config_path = root / ".wrkslots.yml"
        config_path.write_text(
            config_path.read_text()
            + f"worktrees_image: {{path: wt.img, size_bytes: 2147483648, machines: {machines}}}\n"
        )
        python = _python(root, "doctor", "--format", "json")
        rust = _rust(root, "doctor-text", "--format", "json")
        # stderr may carry Python's once-per-process load warning
        # (#1148 follow-up); the scope field itself must match.
        assert rust.returncode == python.returncode
        assert _normalized(json.loads(rust.stdout)) == _normalized(json.loads(python.stdout))
        assert json.loads(rust.stdout)["worktrees_image"].startswith(
            "applies:" if machines == "[node-a]" else "skipped:"
        )
        text_python = _python(root, "doctor")
        text_rust = _rust(root, "doctor-text")
        assert (text_rust.returncode, text_rust.stdout) == (
            text_python.returncode,
            text_python.stdout,
        )
        assert "worktrees-image:" in text_rust.stdout


def test_doctor_nested_rows_match_python(tmp_path: Path) -> None:
    """#2790: a live-owned slot's nested worktrees are rows, not findings, in both editions."""

    from wrkslots.tests.test_status_cli_rust import live_nested_host

    project, trees = live_nested_host(tmp_path)
    python_result = _python(project, "doctor", "--format", "json")
    rust_result = _rust(project, "doctor-text", "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    nested = cast(list[dict[str, object]], rust_document["nested_worktrees"])
    assert [(item["path"], item["depth"]) for item in nested] == [
        (str(trees["x"]), 1), (str(trees["y"]), 1), (str(trees["z"]), 2),
    ]
    counts = cast(dict[str, int], rust_document["counts_by_kind"])
    assert counts.get("nested-registration-absent") == 1
    assert "git-registration-without-row" not in counts
    python_human = _python(project, "doctor")
    rust_human = _rust(project, "doctor-text")
    assert python_human.returncode == 0, python_human.stderr
    assert rust_human.returncode == 0, rust_human.stderr
    assert rust_human.stdout == python_human.stdout
    assert "nested-worktrees: 3 (rows of live-owned slots, not findings)" in rust_human.stdout


# #1567: an Eden backing in a real config, through the real commands
# in both editions. Rust's nested-layout unit built settings from a
# raw object, so it never saw `load_config` normalize the backing
# into pairs its settings parser refused; doctor swallowed that
# parse error and dropped the scope line and the finding with it.


def _real_python(
    root: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    child = dict(os.environ if env is None else env)
    child["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        [sys.executable, "-m", "wrkslots.tests.idle_validation_host",
         "--project-root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=900, env=child,
    )


def _real_rust(
    root: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    child = dict(os.environ if env is None else env)
    child["WRKSLOTS_PYCOMPAT"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd()), "--project-root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=900, env=child,
    )


def _same_cli(
    root: Path, *args: str, env: dict[str, str] | None = None
) -> tuple[subprocess.CompletedProcess[str], subprocess.CompletedProcess[str]]:
    """One argv in both editions, agreeing on the code and on stdout.

    Stderr isn't compared: each edition's load warning for an
    unmounted image carries its own reason text, by design.
    """

    python = _real_python(root, *args, env=env)
    rust = _real_rust(root, *args, env=env)
    assert (rust.returncode, rust.stdout) == (python.returncode, python.stdout), (
        args, rust.returncode, rust.stdout, rust.stderr,
        python.returncode, python.stdout, python.stderr,
    )
    return python, rust


def _image_project(base: Path, section: str, extra: str = "") -> Path:
    rust_wrkslotsd()  # a cold release build must not age the fixture
    root = _root(base)
    _fixture(root)
    config_path = root / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text() + extra
        + "worktrees_image:\n  path: wt.img\n  size_bytes: 2147483648\n"
        + section
    )
    # Python's load creates the empty mount directory on its way to
    # finding no image file; making it first keeps both editions
    # reading the same state, and the absent file keeps sudo away.
    (root / "worktrees" / ".slots-image").mkdir(exist_ok=True)
    # The records name ../upstream-repo, and worktrees-image status
    # loads the registry with repositories required for its lock
    # check, so the source has to be a real repository.
    upstream = base / "upstream-repo"
    upstream.mkdir(exist_ok=True)
    subprocess.run(["git", "init", "-q", str(upstream)], check=True, timeout=60)
    subprocess.run(
        ["git", "-C", str(upstream), "commit", "-q", "--allow-empty", "-m", "seed"],
        check=True, timeout=60,
        env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"},
    )
    # The shared fixture's heartbeat sits a minute from doctor's
    # live-owner threshold; a fresh one keeps a hot host from
    # straddling it between the two editions.
    now = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    for shard in (root / "worktrees").glob("ACTIVE.*.json"):
        document = json.loads(shard.read_text())
        for record in document["slots"]:
            record["heartbeat_at"] = now
        shard.write_text(json.dumps(document))
    return root


@pytest.mark.parametrize(
    ("label", "section", "names", "state"),
    [
        ("scalar", "  eden_backing_repo: repo\n", "repo", "not-mounted"),
        ("list", "  eden_backing_repo: [repo-z, repo-a]\n",
         "repo-z, repo-a", "not-mounted"),
        # Written unsorted, with a nested suffix: a standalone Rust
        # build once sorted config maps, so doctor and status both
        # reported alpha first while Python kept the written order.
        ("map",
         "  eden_backing_repo:\n    zeta: zeta-store\n"
         "    alpha: team/alpha-store\n",
         "zeta, alpha", "not-mounted"),
        ("direct",
         "  mount_at: worktrees_dir\n  eden_backing_repo: repo\n",
         "repo", "not-empty-unmounted"),
    ],
)
def test_eden_backing_config_loads_in_doctor_and_status(
    tmp_path: Path, label: str, section: str, names: str, state: str
) -> None:
    root = _image_project(tmp_path / label, section)

    python = _real_python(root, "doctor", "--format", "json")
    rust = _real_rust(root, "doctor", "--format", "json")
    assert python.returncode == rust.returncode == 0, (python.stderr, rust.stderr)
    documents = [cast(dict[str, object], json.loads(item.stdout))
                 for item in (python, rust)]
    # The whole envelope, bar the fields that describe the run
    # itself: timings, the subprocess count, heartbeat ages.
    assert _normalized(documents[1]) == _normalized(documents[0])
    # Named outright, so two empty reports can't pass for agreement.
    assert documents[1]["worktrees_image"] == f"applies: state={state}"
    findings = [item for item in cast(list[dict[str, object]], documents[1]["findings"])
                if item["kind"] == "eden-backing"]
    assert [item["detail"] for item in findings] == [
        f"configuration.worktrees_image.eden_backing_repo={names!r} "
        f"cannot be checked: worktrees image is {state}; remedy: "
        "wrkslots worktrees-image mount"
    ]
    assert findings[0]["slot"] is None and findings[0]["slot_type"] is None
    _python_human, rust_human = _same_cli(root, "doctor")
    assert f"worktrees-image: applies: state={state}" in rust_human.stdout
    assert "eden-backing: -: " in rust_human.stdout

    commands: tuple[tuple[str, str], ...] = (
        ("worktrees-image", "status"), ("image", "status"))
    for command in commands:
        _same_cli(root, *command, "--format", "human")
        _python_json, rust_json = _same_cli(root, *command, "--format", "json")
        report = cast(dict[str, object], json.loads(rust_json.stdout))
        if command[0] == "image":
            report = cast(dict[str, object], report["worktrees_image"])
        assert report["state"] == state
        backing = report["eden_backing"]
        entries = (cast(list[dict[str, object]], backing)
                   if isinstance(backing, list) else [cast(dict[str, object], backing)])
        assert [entry["configured_name"] for entry in entries] == names.split(", ")
        assert [entry["present"] for entry in entries] == [False] * len(entries)
        assert [entry["repo_ok"] for entry in entries] == [False] * len(entries)
        if label == "map":
            assert str(entries[0]["path"]).endswith(
                "/.slots-image/.eden-backing/zeta-store"
            )
            assert str(entries[1]["path"]).endswith(
                "/.slots-image/.eden-backing/team/alpha-store"
            )
        if label == "direct":
            assert report["mount_point"] == str(root / "worktrees")
            assert entries[0]["path"] == str(root / "worktrees/.eden-backing/repo")


def test_eden_backing_on_a_skipped_host_loads_in_both_editions(
    tmp_path: Path,
) -> None:
    root = _image_project(
        tmp_path / "skipped",
        "  machines: [other-host]\n  eden_backing_repo: repo\n",
    )
    python = _real_python(root, "doctor", "--format", "json")
    rust = _real_rust(root, "doctor", "--format", "json")
    assert python.returncode == rust.returncode == 0, (python.stderr, rust.stderr)
    documents = [cast(dict[str, object], json.loads(item.stdout))
                 for item in (python, rust)]
    assert _normalized(documents[1]) == _normalized(documents[0])
    assert str(documents[1]["worktrees_image"]).startswith(
        "skipped: configuration.worktrees_image applies on machines [other-host]"
    )
    assert not [item for item in cast(list[dict[str, object]], documents[1]["findings"])
                if item["kind"] == "eden-backing"]
    _same_cli(root, "doctor")
    # The image commands read the same skipped section: one refuses
    # by name, the other reports no worktrees image at all.
    for fmt in ("human", "json"):
        python_status, rust_status = _same_cli(
            root, "worktrees-image", "status", "--format", fmt
        )
        assert rust_status.returncode == 3 and rust_status.stdout == ""
        assert "does not apply on this host" in rust_status.stderr
        assert "does not apply on this host" in python_status.stderr
        _same_cli(root, "image", "status", "--format", fmt)


def _fake_eden_bin(base: Path) -> Path:
    """sl, git, eden and systemd-run stand-ins, answering by mount name.

    `eden` lists nothing, so Python's cap census never queries a
    real daemon a host process named; `git` delegates everything
    except the discovery probe at a fixture mount; `systemd-run`
    records its argv and execs what follows `--`.
    """

    import shutil

    bin_dir = base / "fake-bin"
    bin_dir.mkdir(parents=True)
    scripts = {
        "sl": '''
import json, os, sys
from pathlib import Path
argv = sys.argv[1:]
with open(os.environ["FAKE_SL_LOG"], "a") as log:
    log.write(json.dumps(argv) + "\\n")
if len(argv) != 3 or argv[0] not in ("-R", "--cwd") or argv[2] != "root":
    sys.exit(1)
mount = Path(argv[1])
slot = mount.parent.name if mount.name == "checkout" else mount.name
if slot == "slfail":
    sys.exit(1)
if slot in ("escape", "other") or (slot == "inimage" and argv[0] == "--cwd"):
    print(os.environ["FAKE_OUTER_ROOT"])
else:
    print(argv[1])
''',
        "git": '''
import os, sys
from pathlib import Path
argv = sys.argv[1:]
if argv[:1] == ["-C"] and argv[2:] == ["rev-parse", "--show-toplevel"]:
    mount = Path(argv[1])
    slot = mount.parent.name if mount.name == "checkout" else mount.name
    if slot in ("gitfail", "healthy"):
        if slot == "gitfail":
            sys.exit(1)
        print(argv[1])
        sys.exit(0)
real = os.environ["FAKE_REAL_GIT"]
os.execv(real, [real, *argv])
''',
        "eden": "import sys\nsys.exit(0)\n",
        "systemd-run": '''
import json, os, sys
argv = sys.argv[1:]
with open(os.environ["FAKE_SYSTEMD_LOG"], "a") as log:
    log.write(json.dumps(argv) + "\\n")
rest = argv[argv.index("--") + 1:]
os.execvp(rest[0], rest)
''',
    }
    for name, body in scripts.items():
        path = bin_dir / name
        path.write_text(f"#!{sys.executable}\n" + body)
        path.chmod(0o755)
    assert shutil.which("git") is not None
    return bin_dir


def test_doctor_eden_discovery_and_backing_match_python(tmp_path: Path) -> None:
    import shutil

    from wrkslots.tests.test_doctor_state_rust import _record

    base = tmp_path / "discovery"
    root = _image_project(
        base, "", extra="eden_in_image_mounts: true\neden_probe_slice: app.slice\n"
    )
    control = root / "worktrees"
    owner = json.loads((control / "ACTIVE.node-a.json").read_text())["slots"][0]["owner"]
    for artifact in control.glob("HOLD.*"):
        artifact.unlink()
    image = control / ".slots-image"
    host_backing = str(tmp_path / "host-backing/repo")

    def record(
        slot: str, machine: str = "node-a", path: str | None = None,
        repository: str = host_backing,
    ) -> dict[str, object]:
        held = _record(slot, f"agent-{slot}", owner, machine=machine)
        held["heartbeat_at"] = dt.datetime.now(dt.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        )
        checkout = cast(list[dict[str, object]], held["checkouts"])[0]
        checkout.update({
            "name": "main",
            "path": path if path is not None else f"worktrees/{slot}/checkout",
            "repository": repository,
            "branch": "eden", "remote": "eden",
            "landed_ref": "refs/remotes/eden/main",
            "containing_remote_refs": [], "vcs": "eden",
        })
        return held

    slots = ["escape", "slfail", "gitfail", "healthy", "missing",
             "inimage", "inimgok", "inside", "exempt"]
    records = []
    for slot in slots:
        path = None
        repository = host_backing
        if slot in ("inimage", "inimgok"):
            path = str(image / f"eden-mounts/agent/{slot}")
        if slot == "inside":
            repository = str(control / "inside/backing")
        if slot == "exempt":
            # The in-image root is exempt whenever a section applies,
            # even with no configured backing and no mount.
            repository = str(image / ".eden-backing/repo")
        records.append(record(slot, path=path, repository=repository))
        mount = (Path(path) if path is not None
                 else control / slot / "checkout")
        if slot != "missing":
            mount.mkdir(parents=True)
            if slot in ("gitfail", "healthy"):
                (mount / ".git").write_text("gitdir: /nowhere\n")
    (control / "ACTIVE.node-a.json").write_text(json.dumps(
        {"schema": 2, "machine": "node-a", "revision": 7, "slots": records}
    ))
    other = record("other", machine="node-b",
                   repository=str(control / "other/backing"))
    (control / "other/checkout").mkdir(parents=True)
    (control / "ACTIVE.node-b.json").write_text(json.dumps(
        {"schema": 2, "machine": "node-b", "revision": 7, "slots": [other]}
    ))

    bin_dir = _fake_eden_bin(base)
    answers: dict[str, list[dict[str, object]]] = {}
    logs: dict[str, tuple[list[list[str]], list[list[str]]]] = {}
    for label, run in (("python", _real_python), ("rust", _real_rust)):
        env = dict(os.environ)
        env["PATH"] = f"{bin_dir}:{env['PATH']}"
        env["FAKE_REAL_GIT"] = str(shutil.which("git"))
        env["FAKE_OUTER_ROOT"] = str(root)
        env["FAKE_SL_LOG"] = str(base / f"sl-{label}.jsonl")
        env["FAKE_SYSTEMD_LOG"] = str(base / f"systemd-{label}.jsonl")
        result = run(root, "doctor", "--all-machines", "--format", "json", env=env)
        assert result.returncode == 0, (label, result.stderr)
        findings = cast(list[dict[str, object]], json.loads(result.stdout)["findings"])
        # Eden-cap stays out: Rust ports neither the cap census nor
        # its `eden` section, a pre-existing gap this doesn't close.
        answers[label] = [item for item in findings if item["kind"] in
                          ("eden-discovery-mismatch", "eden-backing")]
        logs[label] = tuple(
            [json.loads(line) for line in Path(env[key]).read_text().splitlines()]
            for key in ("FAKE_SL_LOG", "FAKE_SYSTEMD_LOG")
        )  # type: ignore[assignment]
    assert answers["rust"] == answers["python"]
    findings = answers["rust"]
    assert [(item["kind"], item["slot"]) for item in findings] == [
        ("eden-discovery-mismatch", "escape"),
        ("eden-discovery-mismatch", "slfail"),
        ("eden-discovery-mismatch", "gitfail"),
        ("eden-discovery-mismatch", "inimage"),
        ("eden-backing", "inside"),
    ]
    assert all(item["checkout"] == "main" and item["slot_type"] is None
               for item in findings)
    details = [str(item["detail"]) for item in findings]
    escape = control / "escape/checkout"
    assert details[0] == (
        f"sl root at Eden mount {escape} reports {str(root)!r}; mutating "
        f"through it would move the outer checkout; use 'sl -R {escape}' "
        "until the mount discovers as itself again"
    )
    assert "does not answer" in details[1] and ": sl root failed; use" in details[1]
    assert "git toplevel does not answer" in details[2]
    assert ": git rev-parse failed; use" in details[2]
    inimage = image / "eden-mounts/agent/inimage"
    assert details[3] == (
        f"ERROR: in-image Eden mount: sl --cwd root at {inimage} reports "
        f"{str(root)!r}, not the mount itself; use 'sl -R {inimage}' until "
        "the mount discovers as itself again"
    )
    assert details[4] == (
        f"Eden backing repository {control / 'inside/backing'} lives inside "
        "slot storage; backings belong outside slots (host store or the "
        "in-image .eden-backing root)"
    )
    # The host-namespace proof, argv for argv. Python probes twice,
    # once for the findings and once for the status rows'
    # `eden_discovery` field, which Rust doesn't port yet.
    assert logs["python"][1] == logs["rust"][1] * 2
    assert logs["rust"][1] == [
        ["--user", "--wait", "--pipe", "--collect", "-p", "PrivateMounts=no",
         "-p", "Slice=app.slice", "--", "sl", form, str(mount), "root"]
        for mount in (inimage, image / "eden-mounts/agent/inimgok")
        for form in ("-R", "--cwd")
    ]
    # The findings pass probes the same mounts in both editions;
    # Python's row pass then probes every row, missing and
    # other-machine ones included.
    assert logs["python"][0][:len(logs["rust"][0])] == logs["rust"][0]
    assert len(logs["python"][0]) > len(logs["rust"][0])
    probed = [argv[1] for argv in logs["rust"][0]]
    assert not [path for path in probed if "/missing/" in path or "/other/" in path]
