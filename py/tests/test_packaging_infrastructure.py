from __future__ import annotations

import importlib.util
import json
import os
import re
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path
from types import ModuleType

import pytest


REPO_ROOT = Path(__file__).resolve().parents[2]


def _collect_lifecycle_tests(mark_expression: str | None = None) -> set[str]:
    command = [
        sys.executable,
        "-m",
        "pytest",
        "--collect-only",
        "-q",
        "--strict-markers",
        "-p",
        "no:cacheprovider",
        # Collection needs no assertion rewriting. Rewriting this 57,000-line module took a
        # 450 MiB child beside this run, past the step's memory cap; plain asserts take 66 MiB
        # and collect the same IDs.
        "--assert=plain",
        "-c",
        "pyproject.toml",
        "--rootdir=.",
        "wrkslots/tests/test_lifecycle.py",
    ]
    if mark_expression is not None:
        command.extend(("-m", mark_expression))
    environment = os.environ.copy()
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    # The census counts every case, including load-quarantined ones (#1267):
    # they are excluded from shard runs by default but remain in exactly one
    # partition, so the opt-in includes them here.
    environment["WRKSLOTS_INCLUDE_QUARANTINED"] = "1"
    completed = subprocess.run(
        command,
        cwd=REPO_ROOT / "py",
        env=environment,
        text=True,
        capture_output=True,
        check=False,
    )
    assert completed.returncode == 0, completed.stderr or completed.stdout
    return {
        line
        for line in completed.stdout.splitlines()
        if line.startswith("wrkslots/tests/test_lifecycle.py::")
    }


def _load_script(name: str) -> ModuleType:
    path = REPO_ROOT / "scripts" / f"{name}.py"
    spec = importlib.util.spec_from_file_location(f"_packaging_test_{name}", path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_python_package_selectors_accept_both_aliases_and_reject_duplicates() -> None:
    python_check = _load_script("check_python_packages")

    selected = python_check._select_projects(
        ["parallel_experiment_runner", "local-ci-hub"]
    )

    assert [project.distribution for project in selected] == [
        "local-ci-hub",
        "parallel-experiment-runner",
    ]
    assert python_check._select_projects([]) == python_check.PROJECTS
    with pytest.raises(python_check.CheckError, match="unknown project 'missing'"):
        python_check._select_projects(["missing"])
    with pytest.raises(
        python_check.CheckError,
        match="parallel-experiment-runner.*selected more than once",
    ):
        python_check._select_projects(
            ["parallel-experiment-runner", "parallel_experiment_runner"]
        )


def test_python_package_selector_list_and_help_are_discoverable(
    capsys: pytest.CaptureFixture[str],
) -> None:
    python_check = _load_script("check_python_packages")

    assert python_check.main(["--list-projects"]) == 0
    listed = capsys.readouterr().out
    assert "local-ci-hub (directory alias: local_ci_hub)" in listed
    assert "dagrun\n" in listed
    help_text = python_check._argument_parser().format_help()
    assert "--project NAME" in help_text
    assert "--list-projects" in help_text


def test_python_package_main_only_builds_selected_projects(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    python_check = _load_script("check_python_packages")
    observed: list[tuple[str, str]] = []
    inspection = python_check._WheelInspection("1.0", "guide\n", ())

    monkeypatch.setattr(
        python_check,
        "_check_project_topology",
        lambda: observed.append(("global", "topology")),
    )
    monkeypatch.setattr(python_check, "_require_build_backend", lambda: None)
    monkeypatch.setattr(
        python_check,
        "_check_public_docstrings",
        lambda projects: observed.extend(
            ("docstrings", project.distribution) for project in projects
        ),
    )
    monkeypatch.setattr(
        python_check,
        "_copy_project",
        lambda project, root: root / project.directory,
    )
    monkeypatch.setattr(
        python_check,
        "_build_wheel",
        lambda project, _source, root: root / f"{project.distribution}.whl",
    )

    def inspect_wheel(_project: object, wheel: Path) -> object:
        observed.append(("inspect", wheel.stem))
        return inspection

    monkeypatch.setattr(
        python_check,
        "_inspect_wheel",
        inspect_wheel,
    )
    monkeypatch.setattr(
        python_check,
        "_build_sdist",
        lambda project, _source, root: root / f"{project.distribution}.tar.gz",
    )
    monkeypatch.setattr(python_check, "_inspect_sdist", lambda *_args: None)
    monkeypatch.setattr(
        python_check,
        "_smoke_wheel",
        lambda project, *_args: observed.append(("smoke", project.distribution)),
    )

    assert python_check.main(["--project", "local_ci_hub"]) == 0
    assert observed == [
        ("global", "topology"),
        ("docstrings", "local-ci-hub"),
        ("inspect", "local-ci-hub"),
        ("inspect", "local-ci-hub"),
        ("smoke", "local-ci-hub"),
    ]


def test_python_project_topology_rejects_unregistered_and_missing_manifests(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    python_check = _load_script("check_python_packages")
    registered = python_check.Project(
        directory="registered",
        distribution="registered",
        package="registered",
        commands=("registered",),
        resources=(),
        required_dependencies=(),
    )
    (tmp_path / "registered").mkdir()
    (tmp_path / "registered" / "pyproject.toml").touch()
    monkeypatch.setattr(python_check, "PY_ROOT", tmp_path)
    monkeypatch.setattr(python_check, "PROJECTS", (registered,))

    python_check._check_project_topology()
    (tmp_path / "unregistered").mkdir()
    (tmp_path / "unregistered" / "pyproject.toml").touch()
    with pytest.raises(python_check.CheckError, match="unregistered"):
        python_check._check_project_topology()

    (tmp_path / "unregistered" / "pyproject.toml").unlink()
    (tmp_path / "registered" / "pyproject.toml").unlink()
    with pytest.raises(python_check.CheckError, match="without manifests"):
        python_check._check_project_topology()


def test_rust_package_selectors_resolve_dependency_archive_closure() -> None:
    rust_check = _load_script("check_rust_packages")

    selected = rust_check._select_crates(["agentctl"])
    work, reasons = rust_check._crate_work(selected)

    assert [crate.name for crate in selected] == ["agentctl"]
    assert [crate.name for crate in work] == [
        "agent-queue",
        "claude-stream-session",
        "agent-harness",
        "term-backend",
        "chat-subscription",
        "chat-subscription-plugin",
        "agentctl",
    ]
    assert reasons == {
        "agent-queue": ("agentctl",),
        "agent-harness": ("agentctl",),
        "term-backend": ("agentctl",),
        "chat-subscription": ("agentctl",),
        "chat-subscription-plugin": ("agentctl",),
        "claude-stream-session": ("agentctl",),
    }
    assert rust_check._select_crates([]) == rust_check.CRATES
    with pytest.raises(rust_check.CheckError, match="unknown crate 'missing'"):
        rust_check._select_crates(["missing"])
    with pytest.raises(rust_check.CheckError, match="selected more than once"):
        rust_check._select_crates(["dagrun", "dagrun"])


def test_rust_package_selector_list_and_help_are_discoverable(
    capsys: pytest.CaptureFixture[str],
) -> None:
    rust_check = _load_script("check_rust_packages")

    assert rust_check.main(["--list-crates"]) == 0
    listed = capsys.readouterr().out.splitlines()
    assert listed == [crate.name for crate in rust_check.CRATES]
    help_text = rust_check._argument_parser().format_help()
    assert "--crate NAME" in help_text
    assert "--list-crates" in help_text


def test_rust_package_main_globally_checks_topology_but_only_smokes_selection(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rust_check = _load_script("check_rust_packages")
    observed: list[tuple[str, str]] = []

    monkeypatch.setattr(
        rust_check,
        "_check_workspace_topology",
        lambda: observed.append(("global", "topology")),
    )
    monkeypatch.setattr(
        rust_check,
        "_check_public_rustdoc",
        lambda crates: observed.extend(("rustdoc", crate.name) for crate in crates),
    )
    monkeypatch.setattr(
        rust_check,
        "_check_missing_docs",
        lambda crates: observed.extend(
            ("missing-docs", crate.name) for crate in crates
        ),
    )
    monkeypatch.setattr(
        rust_check,
        "_metadata",
        lambda crate: ("1.0", set(crate.bins), {crate.library}),
    )
    monkeypatch.setattr(
        rust_check,
        "_package",
        lambda crate, _version, root: root / f"{crate.name}.crate",
    )
    monkeypatch.setattr(rust_check, "_inspect", lambda *_args: {})
    monkeypatch.setattr(
        rust_check,
        "_verify_package_archive",
        lambda crate, *_args: observed.append(("verify", crate.name)),
    )
    monkeypatch.setattr(
        rust_check,
        "_smoke",
        lambda crate, *_args: observed.append(("smoke", crate.name)),
    )

    assert rust_check.main(["--crate", "agentctl"]) == 0
    assert observed == [
        ("global", "topology"),
        ("rustdoc", "agentctl"),
        ("missing-docs", "agentctl"),
        ("verify", "agent-queue"),
        ("verify", "claude-stream-session"),
        ("verify", "agent-harness"),
        ("verify", "term-backend"),
        ("verify", "chat-subscription"),
        ("verify", "chat-subscription-plugin"),
        ("verify", "agentctl"),
        ("smoke", "agentctl"),
    ]


def test_embed_lint_rejects_unknown_placeholders_and_sibling_packages() -> None:
    docs = _load_script("embed_userguides")
    item = docs.Render("dagrun", "README", "python", "out/README.md")

    errors = docs._lint(item, "{{UNKNOWN}}\nRust\ntick-hub\n")

    assert any("unexpanded template syntax" in error for error in errors)
    assert any("other implementation language" in error for error in errors)
    assert any("sibling package" in error for error in errors)


def test_embed_check_reports_both_staleness_and_lint(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    docs = _load_script("embed_userguides")
    item = docs.Render("dagrun", "README", "python", "out/README.md")
    template = tmp_path / item.template
    fragment = tmp_path / item.fragment
    destination = tmp_path / item.destination
    template.parent.mkdir(parents=True)
    fragment.parent.mkdir(parents=True)
    destination.parent.mkdir(parents=True)
    template.write_text("# dagrun\n\n{{DISTRIBUTION}}\n", encoding="utf-8")
    fragment.write_text("Install this distribution.\n", encoding="utf-8")
    destination.write_text("{{UNKNOWN}}\ntick-hub\n", encoding="utf-8")
    monkeypatch.setattr(docs, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(docs, "RENDERS", (item,))
    monkeypatch.setattr(docs, "STANDALONE_DOCUMENTS", ())
    monkeypatch.setattr(docs, "PACKAGE_LINKS", ())

    stale, lint_errors = docs.check()

    assert stale == [item.destination]
    assert any("unexpanded template syntax" in error for error in lint_errors)
    assert any("sibling package" in error for error in lint_errors)


def test_embed_generate_prevalidates_and_writes_only_changed_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    docs = _load_script("embed_userguides")
    first = docs.Render("dagrun", "README", "python", "out/README.md")
    second = docs.Render("dagrun", "USER_GUIDE", "python", "out/USER_GUIDE.md")
    first_template = tmp_path / first.template
    first_fragment = tmp_path / first.fragment
    first_destination = tmp_path / first.destination
    second_template = tmp_path / second.template
    first_template.parent.mkdir(parents=True)
    first_fragment.parent.mkdir(parents=True)
    first_destination.parent.mkdir(parents=True)
    second_template.parent.mkdir(parents=True, exist_ok=True)
    first_template.write_text("{{DISTRIBUTION}}\n", encoding="utf-8")
    first_fragment.write_text("valid\n", encoding="utf-8")
    first_destination.write_text("leave me alone\n", encoding="utf-8")
    second_template.write_text("{{DISTRIBUTION}}\n", encoding="utf-8")
    monkeypatch.setattr(docs, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(docs, "RENDERS", (first, second))
    monkeypatch.setattr(docs, "STANDALONE_DOCUMENTS", ())
    monkeypatch.setattr(docs, "PACKAGE_LINKS", ())

    with pytest.raises(FileNotFoundError, match="fragment missing"):
        docs.generate()

    assert first_destination.read_text(encoding="utf-8") == "leave me alone\n"
    second_fragment = tmp_path / second.fragment
    second_fragment.parent.mkdir(parents=True, exist_ok=True)
    second_fragment.write_text("also valid\n", encoding="utf-8")
    assert docs.generate() == [first.destination, second.destination]
    assert first_destination.read_text(encoding="utf-8") == "valid\n"

    old_mtime_ns = 1_600_000_000_000_000_000
    os.utime(first_destination, ns=(old_mtime_ns, old_mtime_ns))

    assert docs.generate() == []
    assert first_destination.stat().st_mtime_ns == old_mtime_ns

    first_destination.write_text("stale\n", encoding="utf-8")
    assert docs.generate() == [first.destination]
    assert first_destination.read_text(encoding="utf-8") == "valid\n"


def test_embed_check_rejects_regular_copy_and_wrong_link_target(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    docs = _load_script("embed_userguides")
    link = docs.PackageLink("package/README.md", "common/README.md")
    wanted = tmp_path / link.target
    destination = tmp_path / link.destination
    wanted.parent.mkdir(parents=True)
    destination.parent.mkdir(parents=True)
    wanted.write_text("authoritative\n", encoding="utf-8")
    destination.write_text("authoritative\n", encoding="utf-8")
    monkeypatch.setattr(docs, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(docs, "RENDERS", ())
    monkeypatch.setattr(docs, "STANDALONE_DOCUMENTS", ())
    monkeypatch.setattr(docs, "PACKAGE_LINKS", (link,))

    stale, lint_errors = docs.check()
    assert stale == [link.destination]
    assert lint_errors == []

    destination.unlink()
    destination.symlink_to("../wrong/README.md")
    stale, _ = docs.check()
    assert stale == [link.destination]

    destination.unlink()
    destination.symlink_to(link.relative_target)
    assert docs.check() == ([], [])


def test_package_docs_and_licenses_are_authoritative_links() -> None:
    docs = _load_script("embed_userguides")

    assert len(docs.PACKAGE_LINKS) == 65  # plus agent-scratch
    assert {
        "rs/chat-subscription/README.md",
        "rs/chat-subscription/LICENSE",
        "rs/chat-subscription-plugin/README.md",
        "rs/chat-subscription-plugin/LICENSE",
        "py/agentctl/AGENT_USER_GUIDE.md",
        "py/agentctl/FOREIGN_USER_GUIDE.md",
        "py/agentctl/AGENTCTL_SKILL.md",
        "rs/agentctl/src/embedded_userguide.md",
        "rs/agentctl/src/embedded_quickstart.md",
        "rs/agentctl/src/embedded_agentctl_skill.md",
    } <= {link.destination for link in docs.PACKAGE_LINKS}
    assert not {
        "py/herdr_run/AGENT_USER_GUIDE.md",
        "py/herdr_run/CHAT_USER_GUIDE.md",
        "py/herdr_run/FOREIGN_USER_GUIDE.md",
        "rs/herdr-run/src/embedded_agent_userguide.md",
    } & {link.destination for link in docs.PACKAGE_LINKS}
    for link in docs.PACKAGE_LINKS:
        destination = REPO_ROOT / link.destination
        assert destination.is_symlink(), link.destination
        assert docs._link_is_current(link), link.destination


def test_artifact_doc_linters_reject_suite_language_sibling_and_template_leaks() -> None:
    python_check = _load_script("check_python_packages")
    rust_check = _load_script("check_rust_packages")

    python_errors = python_check._doc_violations(
        python_check.PROJECTS[0], "agent-utils Rust wrkslots {{UNKNOWN}}"
    )
    rust_errors = rust_check._doc_violations(
        rust_check.CRATES[0], "agent-utils Python tick-hub {{UNKNOWN}}"
    )

    for errors in (python_errors, rust_errors):
        assert any("suite name" in error for error in errors)
        assert any("foreign" in error for error in errors)
        assert any("sibling package" in error for error in errors)
        assert any("template" in error for error in errors)


def test_python_doc_lint_exemption_cannot_hide_a_later_foreign_term() -> None:
    python_check = _load_script("check_python_packages")
    project = next(
        project for project in python_check.PROJECTS if "cargo" in project.doc_term_exemptions
    )

    errors = python_check._doc_violations(
        project,
        "Cargo is supported as a target program. Install the unrelated Rust implementation.",
    )

    assert "foreign-language term 'Rust'" in errors
    assert "foreign-language term 'Cargo'" not in errors


def test_agentctl_capability_comparison_exemption_is_scoped_to_its_operator_guide() -> None:
    python_check = _load_script("check_python_packages")
    rust_check = _load_script("check_rust_packages")
    project = next(project for project in python_check.PROJECTS if project.package == "agentctl")
    crate = next(crate for crate in rust_check.CRATES if crate.name == "agentctl")
    comparison = "Python includes worker/Chat/MCP capabilities; Rust provides the interactive core."
    assert not python_check._doc_violations(project, comparison, document_name="USER_GUIDE.md")
    assert not rust_check._doc_violations(crate, comparison, document_name="src/embedded_userguide.md")
    assert python_check._doc_violations(project, comparison)
    assert rust_check._doc_violations(crate, comparison)
    assert python_check._doc_violations(project, comparison, document_name="README.md")
    assert rust_check._doc_violations(crate, comparison, document_name="README.md")
    assert "foreign-language term 'Cargo'" in python_check._doc_violations(
        project, comparison + " Cargo", document_name="USER_GUIDE.md")
    assert "foreign-package term 'pip'" in rust_check._doc_violations(
        crate, comparison + " pip", document_name="src/embedded_userguide.md")


def test_tick_hub_git_hooks_default_exemption_is_exact() -> None:
    python_check = _load_script("check_python_packages")
    rust_check = _load_script("check_rust_packages")
    project = next(p for p in python_check.PROJECTS if p.distribution == "tick-hub")
    other = next(p for p in python_check.PROJECTS if p.distribution == "dagrun")
    crate = next(c for c in rust_check.CRATES if c.name == "tick-hub")
    other_crate = next(c for c in rust_check.CRATES if c.name == "dagrun")
    default = "hashes hooks against a ref's `source_dir` (default `scripts/git-hooks`)"
    assert not python_check._doc_violations(project, default, document_name="USER_GUIDE.md")
    assert not rust_check._doc_violations(
        crate, default, document_name="src/embedded_userguide.md"
    )
    # The exemption is the one default value for the one tool: another
    # scripts/ path, or the same value in another guide, still refuses.
    leaked = default + "; see `scripts/internal`"
    assert python_check._doc_violations(project, leaked, document_name="USER_GUIDE.md")
    assert rust_check._doc_violations(crate, leaked, document_name="src/embedded_userguide.md")
    assert python_check._doc_violations(other, default, document_name="USER_GUIDE.md")
    assert rust_check._doc_violations(
        other_crate, default, document_name="src/embedded_userguide.md"
    )


def test_agentctl_protocol_identity_exemption_does_not_allow_sibling_package_prose() -> None:
    rust_check = _load_script("check_rust_packages")
    agentctl = next(crate for crate in rust_check.CRATES if crate.name == "agentctl")

    assert not rust_check._doc_violations(
        agentctl,
        '"capability":"chat-subscription.example" '
        '"protocol":{"name":"agentctl-chat-subscription"} '
        "chat-subscription.google-chat.workspace-events "
        "chat-subscription.google-chat.polling "
        "https://docs.rs/chat-subscription-plugin/0.1.0/chat_subscription_plugin/",
    )
    assert "sibling package 'chat-subscription'" in rust_check._doc_violations(
        agentctl, "Import the chat-subscription package."
    )
    assert "sibling package 'chat-subscription'" in rust_check._doc_violations(
        agentctl, '"capability":"chat-subscription.unreviewed"'
    )
    plugin = next(
        crate for crate in rust_check.CRATES if crate.name == "chat-subscription-plugin"
    )
    assert not rust_check._doc_violations(plugin, "agentctl-chat-subscription")
    assert "sibling package 'chat-subscription'" in rust_check._doc_violations(
        plugin, "Import the chat-subscription package."
    )


def test_rust_package_dependency_patch_uses_the_exact_prior_archive(tmp_path: Path) -> None:
    rust_check = _load_script("check_rust_packages")
    source = tmp_path / "source" / "chat-subscription-0.1.0"
    (source / "src").mkdir(parents=True)
    (source / "Cargo.toml").write_text(
        '[package]\nname="chat-subscription"\nversion="0.1.0"\n',
        encoding="utf-8",
    )
    (source / "src" / "lib.rs").write_text("archive bytes\n", encoding="utf-8")
    archive = tmp_path / "chat-subscription-0.1.0.crate"
    with tarfile.open(archive, mode="w:gz") as package:
        package.add(source, arcname=source.name)
    (source / "src" / "lib.rs").write_text("changed live bytes\n", encoding="utf-8")
    plugin = next(
        crate for crate in rust_check.CRATES if crate.name == "chat-subscription-plugin"
    )

    arguments = rust_check._package_patch_arguments(
        plugin, {"chat-subscription": archive}, tmp_path / "target"
    )

    assert arguments[0] == "--config"
    prefix = "patch.crates-io.chat-subscription.path="
    assert arguments[1].startswith(prefix)
    extracted = Path(json.loads(arguments[1][len(prefix) :]))
    assert (extracted / "src" / "lib.rs").read_text(encoding="utf-8") == "archive bytes\n"
    assert extracted != source


def test_rust_package_creation_shim_is_locked_and_never_verifies_live_source(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_check = _load_script("check_rust_packages")
    plugin = next(
        crate for crate in rust_check.CRATES if crate.name == "chat-subscription-plugin"
    )
    fake_rs_root = tmp_path / "rs"
    (fake_rs_root / plugin.name).mkdir(parents=True)
    (fake_rs_root / "chat-subscription").mkdir()
    monkeypatch.setattr(rust_check, "RS_ROOT", fake_rs_root)
    observed: list[str] = []

    def run(command: list[str]) -> subprocess.CompletedProcess[str]:
        observed.extend(command)
        target = Path(command[command.index("--target-dir") + 1])
        archive = target / "package" / f"{plugin.name}-0.1.0.crate"
        archive.parent.mkdir(parents=True)
        archive.write_bytes(b"fixture archive")
        return subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr(rust_check, "_run", run)
    rust_check._package(plugin, "0.1.0", tmp_path / "target")

    assert "--no-verify" in observed
    assert "--locked" in observed
    patch = next(value for value in observed if value.startswith("patch.crates-io."))
    assert str(fake_rs_root / "chat-subscription") in patch


def test_rust_archive_lock_subset_binds_versions_but_allows_smaller_feature_graph(
    tmp_path: Path,
) -> None:
    rust_check = _load_script("check_rust_packages")

    def lock(path: Path, version: str, dependencies: str) -> None:
        path.write_text(
            "# This file is automatically @generated by Cargo.\n"
            "# It is not intended for manual editing.\n"
            "version = 4\n\n"
            "[[package]]\n"
            'name = "fixture"\n'
            f'version = "{version}"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            'checksum = "abc"\n'
            f"dependencies = [{dependencies}]\n",
            encoding="utf-8",
        )

    workspace = tmp_path / "workspace.lock"
    generated = tmp_path / "generated.lock"
    lock(workspace, "1.2.3", '\n "extra",\n')
    lock(generated, "1.2.3", "")
    rust_check._verify_lock_subset(generated, workspace)

    lock(generated, "1.2.4", "")
    with pytest.raises(rust_check.CheckError, match="fixture 1.2.4"):
        rust_check._verify_lock_subset(generated, workspace)


def test_rust_package_dependency_patch_requires_prior_archive_and_rejects_links(
    tmp_path: Path,
) -> None:
    rust_check = _load_script("check_rust_packages")
    plugin = next(
        crate for crate in rust_check.CRATES if crate.name == "chat-subscription-plugin"
    )
    with pytest.raises(rust_check.CheckError, match="was not packaged and inspected first"):
        rust_check._package_patch_arguments(plugin, {}, tmp_path / "target")

    archive = tmp_path / "chat-subscription-0.1.0.crate"
    with tarfile.open(archive, mode="w:gz") as package:
        manifest = tarfile.TarInfo("chat-subscription-0.1.0/Cargo.toml")
        manifest.size = 0
        package.addfile(manifest)
        link = tarfile.TarInfo("chat-subscription-0.1.0/src/lib.rs")
        link.type = tarfile.SYMTYPE
        link.linkname = "/tmp/outside"
        package.addfile(link)
    with pytest.raises(rust_check.CheckError, match="contains non-file"):
        rust_check._extract_dependency_archive(
            "chat-subscription", archive, tmp_path / "extract"
        )


def test_rust_workspace_topology_requires_public_members_and_exempts_only_publish_false(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    rust_check = _load_script("check_rust_packages")
    checked = rust_check.Crate("checked", (), "checked", ())
    monkeypatch.setattr(rust_check, "CRATES", (checked,))

    def metadata(packages: list[dict[str, object]]) -> object:
        return subprocess.CompletedProcess(
            args=[], returncode=0, stdout=json.dumps({"packages": packages}), stderr=""
        )

    monkeypatch.setattr(
        rust_check,
        "_run",
        lambda _argv: metadata(
            [
                {"name": "checked", "publish": None},
                {"name": "fake", "publish": []},
            ]
        ),
    )
    rust_check._check_workspace_topology()

    monkeypatch.setattr(
        rust_check,
        "_run",
        lambda _argv: metadata(
            [
                {"name": "checked", "publish": None},
                {"name": "omitted", "publish": None},
            ]
        ),
    )
    with pytest.raises(rust_check.CheckError, match="omitted.*missing from the package gate"):
        rust_check._check_workspace_topology()


def test_python_sibling_dependency_requires_a_project_local_exemption() -> None:
    python_check = _load_script("check_python_packages")
    parallel = next(
        project
        for project in python_check.PROJECTS
        if project.distribution == "parallel-experiment-runner"
    )
    dagrun_requirement = {"dagrun"}

    assert not python_check._unexpected_sibling_requirements(
        parallel, dagrun_requirement
    )
    assert python_check._unexpected_sibling_requirements(
        python_check.PROJECTS[0], {"wrkslots"}
    ) == ["wrkslots"]


def test_every_declared_markdown_resource_is_standalone() -> None:
    python_check = _load_script("check_python_packages")

    for project in python_check.PROJECTS:
        source = python_check.PY_ROOT / project.directory
        # Reading the declared resources is the artifact checker's common source/sdist/wheel gate.
        python_check._source_resources(project, source)


def test_secondary_markdown_resource_gets_the_standalone_lint(tmp_path: Path) -> None:
    python_check = _load_script("check_python_packages")
    project = python_check.Project(
        directory="demo",
        distribution="demo",
        package="demo",
        commands=("demo",),
        resources=("AGENT_USER_GUIDE.md",),
        required_dependencies=(),
    )
    (tmp_path / "AGENT_USER_GUIDE.md").write_text(
        "Use the DeepScry workspace.\n", encoding="utf-8"
    )

    with pytest.raises(
        python_check.CheckError,
        match=r"AGENT_USER_GUIDE\.md is not standalone: unrelated project 'DeepScry'",
    ):
        python_check._source_resources(project, tmp_path)


def test_unexpected_package_members_reject_undeclared_documentation() -> None:
    python_check = _load_script("check_python_packages")

    unexpected = python_check._unexpected_package_members(
        {
            "demo/__init__.py",
            "demo/README.md",
            "demo/ARCHITECTURE.md",
            "demo/static/",
        },
        "demo/",
        {"demo/__init__.py"},
        ("README.md",),
    )

    assert unexpected == ["demo/ARCHITECTURE.md"]


def test_wheel_rejects_present_but_corrupted_declared_resource(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    python_check = _load_script("check_python_packages")
    repo_root = tmp_path / "repo"
    py_root = repo_root / "py"
    source = py_root / "asset_demo"
    (source / "static").mkdir(parents=True)

    readme = "# Asset demo\n"
    userguide = "# Asset demo user guide\n"
    (repo_root / "LICENSE").write_text("test license\n", encoding="utf-8")
    (source / "__init__.py").write_text('"""Asset demo package."""\n', encoding="utf-8")
    (source / "README.md").write_text(readme, encoding="utf-8")
    (source / "USER_GUIDE.md").write_text(userguide, encoding="utf-8")
    (source / "py.typed").write_bytes(b"")
    trusted_core = b"globalThis.TimelineCore = {trusted: true};\n"
    (source / "static" / "timeline-core.js").write_bytes(trusted_core)

    project = python_check.Project(
        directory="asset_demo",
        distribution="asset-demo",
        package="asset_demo",
        commands=("asset-demo",),
        resources=("README.md", "USER_GUIDE.md", "py.typed", "static/timeline-core.js"),
        required_dependencies=(),
    )
    monkeypatch.setattr(python_check, "REPO_ROOT", repo_root)
    monkeypatch.setattr(python_check, "PY_ROOT", py_root)
    monkeypatch.setattr(python_check, "PROJECTS", (project,))

    wheel = tmp_path / "asset_demo-1.0-py3-none-any.whl"
    dist_info = "asset_demo-1.0.dist-info"
    package_prefix = "asset_demo/"
    with zipfile.ZipFile(wheel, mode="w") as archive:
        archive.writestr(
            f"{dist_info}/METADATA",
            "Metadata-Version: 2.4\n"
            "Name: asset-demo\n"
            "Version: 1.0\n"
            "Requires-Python: >=3.10\n"
            "Description-Content-Type: text/markdown\n"
            f"\n{readme}",
        )
        archive.writestr(
            f"{dist_info}/entry_points.txt",
            "[console_scripts]\nasset-demo = asset_demo.cli:main\n",
        )
        archive.writestr(f"{dist_info}/licenses/LICENSE", b"test license\n")
        archive.writestr(f"{package_prefix}__init__.py", b'"""Asset demo package."""\n')
        archive.writestr(f"{package_prefix}README.md", readme)
        archive.writestr(f"{package_prefix}USER_GUIDE.md", userguide)
        archive.writestr(f"{package_prefix}py.typed", b"")
        # This member's presence satisfied the old checker even though its payload is corrupt.
        archive.writestr(
            f"{package_prefix}static/timeline-core.js",
            b"globalThis.TimelineCore = {trusted: false};\n",
        )

    with zipfile.ZipFile(wheel) as archive:
        assert f"{package_prefix}static/timeline-core.js" in archive.namelist()
    with pytest.raises(
        python_check.CheckError,
        match=r"wheel static/timeline-core\.js differs from its authoritative source",
    ):
        python_check._inspect_wheel(project, wheel)


def test_public_api_docs_are_standalone_without_banning_native_package_terms() -> None:
    python_check = _load_script("check_python_packages")
    rust_check = _load_script("check_rust_packages")

    python_check._check_public_docstrings()
    rust_check._check_public_rustdoc()

    assert not python_check._doc_violations(
        python_check.PROJECTS[0], "Install this Python package from PyPI with pip."
    )
    assert not rust_check._doc_violations(
        rust_check.CRATES[0], "Install this Rust crate with Cargo."
    )


def test_dagrun_rust_dependency_snippets_match_the_published_minor_version() -> None:
    manifest = (REPO_ROOT / "rs" / "dagrun" / "Cargo.toml").read_text(encoding="utf-8")
    matched = re.search(r'^version = "(\d+\.\d+)\.\d+"$', manifest, re.MULTILINE)
    assert matched is not None
    dependency = f'dagrun = "{matched.group(1)}"'
    for name in ("README.md", "USER_GUIDE.md"):
        fragment = (
            REPO_ROOT / "common" / "docs" / "dagrun" / "fragments" / "rust" / name
        ).read_text(encoding="utf-8")
        assert dependency in fragment


def test_package_indexes_name_real_check_commands() -> None:
    python_index = (REPO_ROOT / "py" / "README.md").read_text(encoding="utf-8")
    rust_index = (REPO_ROOT / "rs" / "README.md").read_text(encoding="utf-8")
    makefile = (REPO_ROOT / "Makefile").read_text(encoding="utf-8")

    assert "make check-python-packages" in python_index
    assert "make check-rust-packages" in rust_index
    assert "check-python-packages:" in makefile
    assert "check-rust-packages:" in makefile
    assert "python" not in rust_index.lower()


def test_wrkslots_lifecycle_partitions_are_disjoint_and_complete() -> None:
    all_tests = _collect_lifecycle_tests()
    ordinary = _collect_lifecycle_tests("ordinary_environment")
    mapped = _collect_lifecycle_tests("not ordinary_environment")
    mapped_root = _collect_lifecycle_tests("mapped_root_namespace")

    both = ordinary & mapped
    assert not both, (
        "lifecycle tests marked for both partitions: " + ", ".join(sorted(both))
    )
    unpartitioned = all_tests - (ordinary | mapped)
    assert not unpartitioned, (
        "lifecycle tests in no partition: " + ", ".join(sorted(unpartitioned))
    )
    outside = mapped_root - mapped
    assert not outside, (
        "mapped_root lifecycle tests outside the mapped partition: "
        + ", ".join(sorted(outside))
    )
    # The check's purpose is partition discipline, not a census: every
    # lifecycle test lands in exactly one partition, and mapped_root stays
    # inside mapped. Totals are deliberately not pinned (#874): a correctly
    # marked new test needs no edit here. A floor keeps an empty collection
    # (a broken mark expression) from passing vacuously.
    assert len(all_tests) >= 2000
    assert len(mapped_root) >= 2
    assert {
        node.split("::", 1)[1].split("[", 1)[0] for node in ordinary
    } == {
        "test_adopt_refuses_pid_outside_invoking_process_ancestry",
        "test_batch_census_isolated_real_file_alias_mapping_and_socket",
        "test_batch_census_two_selected_trees_cannot_mask_socket_holder",
        "test_batch_census_validation_filesystem_outside_hardlink_mapping",
        "test_batch_maps_filter_preserves_large_inode_strings_and_read_errors",
        "test_bounded_read_only_command_cleans_up_post_spawn_setup_failure",
        "test_bounded_read_only_command_discards_output_before_timeout",
        "test_bounded_read_only_command_kills_descendant_holding_output",
        "test_bounded_read_only_command_refuses_when_killed_child_cannot_be_reaped",
        "test_bounded_lsof_reports_installed_binary_file_and_alias_matches",
        "test_create_binds_owner_running_beside_its_assigned_coordinator",
        "test_current_frozen_result_without_removal_proof_blocks_entry",
        "test_current_incomplete_frozen_accepts_later_service_result_schemas",
        "test_current_incomplete_frozen_allows_configured_reclaimable_output",
        "test_validate_remove_accepts_schema_8_proof",
        "test_current_incomplete_frozen_binds_checkout_and_gitlink_identity",
        "test_current_incomplete_frozen_binds_initial_facts_to_recursive_snapshot",
        "test_current_incomplete_frozen_preserves_ignored_content_beside_reclaimable_output",
        "test_current_incomplete_frozen_reclaimable_walk_bound_preserves_checkout",
        "test_current_incomplete_frozen_rechecks_after_fresh_census",
        "test_current_incomplete_frozen_refuses_untrusted_or_live_evidence",
        "test_current_incomplete_frozen_requires_exact_current_shape",
        "test_current_incomplete_frozen_requires_pristine_recursive_checkout",
        "test_current_incomplete_frozen_retains_evidence_and_allows_stable_source_work",
        "test_current_incomplete_frozen_retention_does_not_authorize_direct_recovery",
        "test_current_incomplete_frozen_without_matching_reclaimable_paths_preserves_output",
        "test_current_incomplete_frozen_with_durable_result_is_still_only_retained",
        "test_direct_current_frozen_recovery_refuses_lost_journal_proof",
        "test_direct_current_frozen_recovery_refuses_tampered_proof",
        "test_direct_current_frozen_recovery_requires_removal_proof",
        "test_direct_frozen_recovery_preserves_proofless_legacy_schemas",
        "test_direct_historical_projection_cannot_use_batch_only_nonblocking_result",
        "test_direct_inode_census_preserves_socket_holder_identity",
        "test_frozen_parser_and_consumer_use_exact_real_projection_shape",
        "test_frozen_parser_authority_accepts_real_nested_linked_worktree",
        "test_frozen_parser_failures_preserve_checkout_without_journal",
        "test_frozen_parser_reads_immutable_initial_snapshot_during_live_restore",
        "test_frozen_parser_refuses_each_module_tampered_before_or_after_inspect",
        "test_frozen_parser_refuses_record_mutation_after_inspect",
        "test_frozen_validate_batch_closes_operation_owned_fds_before_censuses",
        "test_frozen_validate_batch_accepts_exact_validation_removal_proof",
        "test_frozen_validate_batch_fresh_census_does_not_ignore_current_process",
        "test_frozen_validate_detects_pre_exclusion_same_uid_holder_and_rolls_back",
        "test_frozen_validate_excludes_late_same_uid_checkout_entry",
        "test_frozen_validate_sealed_guard_fd_cannot_open_late_payload",
        "test_frozen_validate_checkout_binds_terminal_record_fields",
        "test_frozen_validate_checkout_recovers_each_durable_crash_boundary",
        "test_frozen_validate_recovery_refuses_exclusion_identity_tampering",
        "test_frozen_validate_recovery_refuses_absent_fenced_path",
        "test_frozen_validate_recovery_refuses_absent_prepared_path_twice",
        "test_frozen_validate_recovery_refuses_changed_identity_binding",
        "test_frozen_validate_recovery_refuses_changed_terminal_record_digest",
        "test_frozen_validate_rebinds_external_proof_after_exclusion_census",
        "test_frozen_validate_refuses_disappearance_after_final_check",
        "test_frozen_validate_refuses_cross_device_exclusion_root",
        "test_frozen_validate_refuses_fenced_replacement_after_final_check",
        "test_frozen_validate_refuses_replacement_after_final_check",
        "test_frozen_validate_refuses_when_verified_root_context_is_unavailable",
        "test_frozen_validate_rejects_counterfeit_minimal_terminal_records",
        "test_historical_frozen_entry_classification_closes_operation_owned_fds",
        "test_historical_frozen_entry_classification_fails_closed_on_evidence_change",
        "test_historical_frozen_entry_classification_fails_closed_on_shape_changes",
        "test_historical_frozen_live_process_identity_blocks_entry",
        "test_historical_frozen_retention_reports_schema_two_exactly",
        "test_host_context_owner_proof_removes_one_validate_slot",
        "test_host_context_owner_proof_retires_absent_row_without_stale_journal",
        "test_host_context_recover_finish_preserves_actor_and_issued_proof",
        "test_host_context_recover_rechecks_authority_before_locked_writes",
        "test_host_context_recover_rejects_invalid_handoff_before_mutation",
        "test_lock_conflict_refuses_without_state_change",
        "test_lock_conflict_under_json_format_prints_a_json_refusal",
        "test_mounting_an_attached_image_again_reuses_its_loop_device",
        "test_capture_ignores_an_insteadof_rule_in_the_global_config",
        "test_capture_remote_proof_refuses_local_and_file_urls",
        "test_ownerless_apply_with_remote_proof_needs_no_egress",
        "test_ownerless_proof_apply_refuses_a_dirty_tree",
        "test_ownerless_remote_proof_refusals_preserve_the_worktree",
        "test_ownerless_validate_batch_removes_terminal_frozen_checkout",
        "test_process_entering_after_final_scan_before_path_move_is_not_deleted",
        "test_process_path_census_reports_a_live_user_while_unrelated_processes_exit_during_it",
        "test_recover_finishes_an_image_slot_removal_interrupted_at_its_fence",
        "test_release_frozen_incomplete_dry_run_changes_nothing",
        "test_release_frozen_incomplete_refusals_preserve_checkout",
        "test_release_frozen_incomplete_refuses_a_recorded_result",
        "test_release_frozen_incomplete_removes_after_salvage",
        "test_release_frozen_incomplete_resumes_from_its_journal",
        "test_release_frozen_incomplete_with_submodules_on_their_remotes",
        "test_remove_agent_batch_refuses_a_detached_holder_of_an_image_slot_after_its_fence",
        "test_remove_agent_batch_refuses_before_fencing_an_image_slot_whose_budget_ran_out",
        "test_remove_agent_batch_removes_disk_image_slots",
        "test_remove_of_an_image_backed_agent_slot_checks_use_outside_the_lock",
        "test_remove_refuses_an_image_slot_whose_fence_mounted_another_device_while_the_old_one_holds_it",
        "test_remove_refuses_live_process_using_slot",
        "test_result_recorded_frozen_checkout_classifies_as_terminal_and_stays",
        "test_result_recorded_frozen_checkout_is_removed_by_batch",
        "test_result_recorded_frozen_checkout_still_refuses_direct_recovery",
        "test_result_recorded_frozen_removal_resumes_from_its_journal",
        "test_root_owned_executable_accepts_host_root_helper",
        "test_run1773_historical_frozen_checkout_is_retained_without_blocking_entry",
        "test_socket_orphan_namespace_unavailable_is_an_exact_classifier",
        "test_uncontained_current_frozen_checkout_still_cannot_be_removed",
        "test_uncontained_historical_frozen_retention_binds_head_and_source",
        "test_validate_batch_rechecks_external_proof_after_private_seal",
        "test_validate_complete_still_refuses_live_path_use_after_owner_dies",
    }

    negative = (
        "wrkslots/tests/test_lifecycle.py::"
        "test_root_owned_executable_rejects_namespace_root_without_host_root"
    )
    exclusion_root = (
        "wrkslots/tests/test_lifecycle.py::"
        "test_validation_exclusion_fixture_preserves_host_root_boundary"
    )
    assert mapped_root == {negative, exclusion_root}
    assert negative in mapped
    assert negative not in ordinary
    assert exclusion_root in mapped
    assert exclusion_root not in ordinary

    replay_test = (
        "wrkslots/tests/test_lifecycle.py::"
        "test_doctor_replays_hold_events_once_per_machine"
    )
    assert replay_test in mapped
    assert replay_test not in ordinary
    assert replay_test not in mapped_root

    degenerate_owner_test = (
        "wrkslots/tests/test_lifecycle.py::"
        "test_remove_releases_a_slot_whose_owner_record_is_degenerate"
    )
    assert degenerate_owner_test in mapped
    assert degenerate_owner_test not in ordinary
    assert degenerate_owner_test not in mapped_root

    # The unproven-gate mutations run in the mapped partition, where
    # the one that reaches the exclusion gets namespace root rather
    # than real sudo (#2685). Pin the family by equality, so losing,
    # renaming, or moving one mutation can't pass quietly.
    unproven_prefix = (
        "wrkslots/tests/test_lifecycle.py::"
        "test_result_recorded_frozen_removal_refuses_each_unproven_gate"
    )
    unproven_tests = {
        f"{unproven_prefix}[{mutation}]"
        for mutation in (
            "live-process",
            "missing-result",
            "empty-result",
            "other-target",
            "not-current-result",
            "head-moved",
            "fresh-census-live",
            "record-changed",
            "result-changed-at-final-census",
            "missing-result-record",
            "other-result-record",
            "symlinked-result-directory",
            "forged-commit-only-row",
            "forged-wrong-checkout-pass-row",
            "row-other-checkout",
            "row-without-admission",
            "row-claims-qualifying-receipt",
            "row-other-repository",
            "row-predates-run",
            "row-without-start",
            "row-verdict-disagrees",
            "row-fail-with-zero-exit",
            "measured-result-disagrees",
        )
    }
    assert {
        name for name in mapped if name.startswith(unproven_prefix)
    } == unproven_tests
    assert not unproven_tests & ordinary
    assert not unproven_tests & mapped_root

    makefile = re.sub(
        r"\s+",
        " ",
        (REPO_ROOT / "Makefile").read_text(encoding="utf-8").replace("\\\n", " "),
    )
    assert (
        'test_python="$$(python3 -c '
        "'import os, sys; print(os.path.realpath(sys.executable))')\" && "
        "unshare --user --map-root-user --pid --fork --mount-proc "
        '"$$test_python" ../scripts/pid_namespace_init.py -- '
        "python3 -m pytest -q -c pyproject.toml --rootdir=. "
        "wrkslots/tests/test_lifecycle.py -m 'not ordinary_environment'"
    ) in makefile
    assert (
        "python3 -m pytest -q -c pyproject.toml --rootdir=. "
        "wrkslots/tests/test_lifecycle.py -m ordinary_environment"
    ) in makefile
    assert "wrkslots/tests/test_lifecycle.py::" not in makefile


def _load_check_standalone() -> ModuleType:
    return _load_script("check_standalone")


def test_standalone_system_tools_pin_system_git(tmp_path: Path) -> None:
    system_git = Path("/usr/bin/git")
    if not system_git.is_file():
        pytest.skip("no system git to pin")
    module = _load_check_standalone()
    farm = module._system_tools(tmp_path, frozenset())
    assert (farm / "git").resolve() == system_git.resolve()


def test_standalone_sandbox_env_rebuilds_from_root(tmp_path: Path) -> None:
    module = _load_check_standalone()
    home = tmp_path / "home"
    assert module._sandbox_env(tmp_path) == {
        "HOME": str(home),
        "PATH": f"{tmp_path / 'venv' / 'bin'}:{tmp_path / 'system-bin'}",
        "PYTHONNOUSERSITE": "1",
        "PYTHONDONTWRITEBYTECODE": "1",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TMPDIR": str(tmp_path / "tmp"),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "NO_COLOR": "1",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "standalone",
        "GIT_AUTHOR_EMAIL": "standalone@example.invalid",
        "GIT_COMMITTER_NAME": "standalone",
        "GIT_COMMITTER_EMAIL": "standalone@example.invalid",
        "WRKSLOTS_MACHINE": "standalone",
    }


def test_standalone_namespace_probe_names_its_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module = _load_check_standalone()
    monkeypatch.setattr(module.shutil, "which", lambda _name: None)
    probe = module._namespace_probe(Path("/nonexistent/python"))
    assert isinstance(probe, str) and "not on PATH" in probe


def _probe_subset(module: ModuleType, ran: list[str]) -> object:
    subset: object = module.Subset(
        name="probe",
        summary="",
        projects=(),
        dependencies=(),
        commands=(),
        scenario=lambda _box: ran.append("ran"),
        pid_namespace_scenario=True,
    )
    return subset


def test_standalone_scenario_fails_without_namespace_or_opt_out(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_check_standalone()
    ran: list[str] = []
    monkeypatch.delenv("WRKSLOTS_TEST_ALLOW_HOST_CENSUS", raising=False)
    monkeypatch.setattr(
        module, "_namespace_probe", lambda _python: "unshare probe exited 1: denied"
    )
    with pytest.raises(module.CheckError, match="PID namespace unavailable"):
        module._run_scenario(
            module.Sandbox(tmp_path, tmp_path, {}), _probe_subset(module, ran)
        )
    assert ran == []


def test_standalone_probe_timeout_is_no_result_and_denial_is_hard_red(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Through the real probe and runner: a timeout answered nothing,
    # so it is NoResultError, never the unavailable FAIL; a denial is
    # an answer and keeps that named hard red (#2811).
    module = _load_check_standalone()
    ran: list[str] = []
    monkeypatch.delenv("WRKSLOTS_TEST_ALLOW_HOST_CENSUS", raising=False)
    monkeypatch.setattr(module.shutil, "which", lambda _name: "/usr/bin/unshare")

    def timed_out(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        raise subprocess.TimeoutExpired(argv, 60)

    monkeypatch.setattr(module.subprocess, "run", timed_out)
    with pytest.raises(module.NoResultError, match="no result within the 60s"):
        module._run_scenario(
            module.Sandbox(tmp_path, tmp_path, {}), _probe_subset(module, ran)
        )

    def denied(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(argv, 1, stdout="", stderr="denied\n")

    monkeypatch.setattr(module.subprocess, "run", denied)
    with pytest.raises(module.CheckError, match="PID namespace unavailable.*denied") as caught:
        module._run_scenario(
            module.Sandbox(tmp_path, tmp_path, {}), _probe_subset(module, ran)
        )
    assert not isinstance(caught.value, module.NoResultError)
    assert ran == []


def test_standalone_scenario_falls_back_visibly_with_opt_out(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    module = _load_check_standalone()
    ran: list[str] = []
    monkeypatch.setenv("WRKSLOTS_TEST_ALLOW_HOST_CENSUS", "1")
    monkeypatch.setattr(
        module, "_namespace_probe", lambda _python: "unshare probe exited 1: denied"
    )
    module._run_scenario(
        module.Sandbox(tmp_path, tmp_path, {}), _probe_subset(module, ran)
    )
    assert ran == ["ran"]
    assert "PID namespace unavailable" in capsys.readouterr().err


class _FakeRunnerProcess:
    def __init__(self, returncode: int, stdout: str = "", stderr: str = "") -> None:
        self.returncode = returncode
        self.pid = 4242
        self._output = (stdout, stderr)
        self.communicate_calls = 0

    def communicate(self, timeout: float | None = None) -> tuple[str, str]:
        self.communicate_calls += 1
        if self.returncode == -99 and self.communicate_calls == 1:
            raise subprocess.TimeoutExpired(["unshare"], timeout or 0)
        return self._output


def _run_scenario_with_fake_runner(
    module: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    process: _FakeRunnerProcess,
) -> list[str]:
    argv_seen: list[str] = []

    def fake_popen(argv: list[str], **_kwargs: object) -> _FakeRunnerProcess:
        argv_seen.extend(argv)
        return process

    monkeypatch.setattr(
        module,
        "_namespace_probe",
        lambda _python: (Path("/usr/bin/unshare"), Path("/usr/bin/python3")),
    )
    monkeypatch.setattr(module.subprocess, "Popen", fake_popen)
    monkeypatch.setattr(module.os, "killpg", lambda _pid, _signal: None)
    module._run_scenario(
        module.Sandbox(tmp_path, tmp_path, {}), _probe_subset(module, [])
    )
    return argv_seen


def test_standalone_scenario_runner_maps_exit_codes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_check_standalone()
    argv = _run_scenario_with_fake_runner(
        module, monkeypatch, tmp_path, _FakeRunnerProcess(0)
    )
    assert argv[-4:] == ["--run-scenario", "probe", "--root", str(tmp_path)]
    assert "--pid" in argv and "-I" in argv
    with pytest.raises(module.NoResultError):
        _run_scenario_with_fake_runner(
            module, monkeypatch, tmp_path, _FakeRunnerProcess(75, "out", "err")
        )
    with pytest.raises(module.CheckError, match="exit 1"):
        _run_scenario_with_fake_runner(
            module, monkeypatch, tmp_path, _FakeRunnerProcess(1, "out", "err")
        )
    with pytest.raises(module.NoResultError):
        _run_scenario_with_fake_runner(
            module, monkeypatch, tmp_path, _FakeRunnerProcess(-99)
        )


def test_standalone_scenario_main_refuses_outside_namespace(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_check_standalone()
    monkeypatch.setattr(module.os, "getppid", lambda: 999)
    assert module._scenario_main("wrkslots", tmp_path) == 1


def test_standalone_scenario_main_runs_inside_namespace(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    module = _load_check_standalone()
    ran: list[str] = []
    monkeypatch.setattr(module.os, "getppid", lambda: 1)
    monkeypatch.setattr(
        module, "SUBSETS", (_probe_subset(module, ran),)
    )
    assert module._scenario_main("probe", tmp_path) == 0
    assert ran == ["ran"]
