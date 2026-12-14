"""Exercise slot networking through a command-scoped host wrapper."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import textwrap
from collections.abc import Mapping, Sequence
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests import test_lifecycle as lifecycle
from wrkslots.tests.rust_binary import rust_wrkslotsd


def install_proxy_wrapper(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    tools = tmp_path / "network-tools"
    tools.mkdir()
    log = tmp_path / "proxy-calls.jsonl"
    wrapper = tools / "with-proxy"
    wrapper.write_text(
        f"#!{sys.executable}\n"
        + textwrap.dedent(
            """\
            import json
            import os
            import sys
            from pathlib import Path

            command = sys.argv[1:]
            with Path(os.environ['WRKSLOTS_TEST_PROXY_LOG']).open('a') as output:
                output.write(json.dumps(command) + '\\n')
            with Path(os.environ['WRKSLOTS_TEST_PROXY_ENV_LOG']).open('a') as output:
                output.write(json.dumps({
                    'env': {
                        key: os.environ[key]
                        for key in (
                            'WRKSLOTS_CALLER_HTTP_PROXY',
                            'WRKSLOTS_CALLER_HTTPS_PROXY',
                        )
                        if key in os.environ
                    },
                    'git_config_present': sorted(
                        key for key in os.environ if key.startswith('GIT_CONFIG_')
                    ),
                    'other_caller_config_present': any(
                        'OTHERCONFIGSECRET' in value
                        for value in (*os.environ.values(), *command)
                    ),
                }) + '\\n')
            if os.environ.get('WRKSLOTS_TEST_PROXY_ECHO_CALLER_PROXY') == '1':
                print(
                    os.environ.get('WRKSLOTS_CALLER_HTTP_PROXY', ''),
                    os.environ.get('WRKSLOTS_CALLER_HTTPS_PROXY', ''),
                    file=sys.stderr,
                )
                raise SystemExit(19)
            if command[0] == 'git':
                if 'ls-remote' in command:
                    assert os.environ['GIT_DIR'] == '/dev/null'
                else:
                    assert 'GIT_DIR' not in os.environ
                assert 'GIT_CONFIG_COUNT' not in os.environ
                assert 'GIT_CONFIG_PARAMETERS' not in os.environ
                assert 'WRKSLOTS_NETWORK_CONFIG_SHA256' not in os.environ
                assert os.environ['GIT_CONFIG_GLOBAL'] == '/dev/null'
                assert os.environ['GIT_CONFIG_SYSTEM'] == '/dev/null'
                assert os.environ['GIT_NO_REPLACE_OBJECTS'] == '1'
            if os.environ.get('WRKSLOTS_TEST_PROXY_REFUSE_SSH') == '1' and any(
                argument.startswith(('git@', 'ssh://', 'git+ssh://', 'ssh+git://'))
                for argument in command
            ):
                print('test proxy refused ssh', file=sys.stderr)
                raise SystemExit(19)
            if os.environ.get('WRKSLOTS_TEST_PROXY_FAIL') == command[0]:
                print('test proxy refused the command', file=sys.stderr)
                raise SystemExit(17)
            os.environ['WRKSLOTS_TEST_PROXY_MARKER'] = 'via-with-proxy'
            os.execvp(command[0], command)
            """
        ),
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tools}{os.pathsep}{os.environ['PATH']}")
    monkeypatch.setenv("WRKSLOTS_TEST_PROXY_LOG", str(log))
    monkeypatch.setenv(
        "WRKSLOTS_TEST_PROXY_ENV_LOG", str(tmp_path / "proxy-env.jsonl")
    )
    return log


def install_https_transport_helper(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    remote: Path,
) -> None:
    """Route an HTTPS-shaped URL through Git's real remote-helper protocol."""

    tools = tmp_path / "network-tools"
    real_git_value = shutil.which("git")
    assert real_git_value is not None
    real_git = Path(real_git_value).resolve()
    exec_path = Path(
        subprocess.run(
            [str(real_git), "--exec-path"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
    )
    upload_pack = exec_path / "git-upload-pack"
    receive_pack = exec_path / "git-receive-pack"
    assert upload_pack.is_file()
    assert receive_pack.is_file()
    git_wrapper = tools / "git"
    git_wrapper.write_text(
        f"#!{sys.executable}\n"
        + textwrap.dedent(
            f"""\
            import os
            import sys

            os.environ['GIT_EXEC_PATH'] = {str(tools)!r}
            os.execv({str(real_git)!r}, [{str(real_git)!r}, *sys.argv[1:]])
            """
        ),
        encoding="utf-8",
    )
    git_wrapper.chmod(0o755)
    helper = tools / "git-remote-https"
    helper.write_text(
        f"#!{sys.executable}\n"
        + textwrap.dedent(
            f"""\
            import os
            import sys

            stdin = sys.stdin.buffer
            stdout = sys.stdout.buffer
            if stdin.readline() != b'capabilities\\n':
                raise SystemExit('expected remote-helper capabilities request')
            stdout.write(b'connect\\n\\n')
            stdout.flush()
            request = stdin.readline()
            services = {{
                b'connect git-upload-pack\\n': {str(upload_pack)!r},
                b'connect git-receive-pack\\n': {str(receive_pack)!r},
            }}
            executable = services.get(request)
            if executable is None:
                raise SystemExit(f'unexpected remote-helper request: {{request!r}}')
            stdout.write(b'\\n')
            stdout.flush()
            environment = dict(os.environ)
            environment.pop('GIT_OBJECT_DIRECTORY', None)
            os.execve(
                executable,
                [executable, os.environ['WRKSLOTS_TEST_HTTPS_REMOTE']],
                environment,
            )
            """
        ),
        encoding="utf-8",
    )
    helper.chmod(0o755)
    monkeypatch.setenv("WRKSLOTS_TEST_HTTPS_REMOTE", str(remote))


def proxy_commands(log: Path) -> list[list[str]]:
    commands: list[list[str]] = []
    for line in log.read_text(encoding="utf-8").splitlines():
        value: object = json.loads(line)
        assert isinstance(value, list)
        command: list[str] = []
        for argument in value:
            assert isinstance(argument, str)
            command.append(argument)
        commands.append(command)
    return commands


def proxy_environments(log: Path) -> list[dict[str, object]]:
    path = log.parent / "proxy-env.jsonl"
    if not path.exists():
        return []
    records: list[dict[str, object]] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        value: object = json.loads(line)
        assert isinstance(value, dict)
        records.append(value)
    return records


def install_credential_helper(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    helper = tmp_path / "real-gh"
    helper.write_text(
        f"#!{sys.executable}\n"
        + textwrap.dedent(
            """\
            import sys

            assert sys.argv[1:] == ['auth', 'git-credential', 'get']
            request = sys.stdin.read()
            assert 'protocol=https' in request
            assert 'host=github.com' in request
            print('username=test-user')
            print('password=test-password')
            """
        ),
        encoding="utf-8",
    )
    helper.chmod(0o755)
    monkeypatch.setenv("FLEET_REAL_GH", str(helper))
    return helper.resolve()


def test_network_git_commands_use_wrapper_and_preserve_git_isolation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _project, repository, remote = lifecycle.make_project(tmp_path)
    expected = lifecycle.git(repository, "rev-parse", "HEAD").stdout.strip()
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    helper = install_credential_helper(tmp_path, monkeypatch)
    monkeypatch.setenv("GIT_DIR", str(tmp_path / "unrelated-git-directory"))
    monkeypatch.setenv("GIT_CONFIG_COUNT", "1")
    monkeypatch.setenv("GIT_CONFIG_KEY_0", "core.useReplaceRefs")
    monkeypatch.setenv("GIT_CONFIG_VALUE_0", "true")

    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)
    assert vcs.verify_ref(repository, "refs/remotes/origin/main", "fetched ref") == expected
    ref = "refs/salvage/testhost/slot01/network-test"
    vcs.push_salvage(repository, "origin", expected, ref, authority)
    assert vcs.verify_ref(remote, ref, "published ref") == expected
    assert vcs.head(repository) == expected
    assert vcs.status(repository) == ""

    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == [
        "ls-remote", "fetch", "ls-remote", "push", "ls-remote"
    ]
    assert all(command[:4] == [
        "git", "--no-replace-objects", "-c", "core.useReplaceRefs=false"
    ] for command in commands)
    expected_helper = f"credential.helper=!{helper} auth git-credential"
    assert all(
        command[4:8]
        == ["-c", "credential.helper=", "-c", expected_helper]
        for command in commands
    )
    fetch = commands[0]
    operation = fetch.index("-C") + 2
    assert fetch[operation:operation + 3] == [
        "ls-remote",
        "--refs",
        "--heads",
    ]
    assert "--no-auto-maintenance" in commands[1]


def test_https_shaped_remote_fetch_and_salvage_use_transport_helper(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _project, repository, remote = lifecycle.make_project(tmp_path)
    publisher = tmp_path / "publisher"
    subprocess.run(
        ["git", "clone", str(remote), str(publisher)],
        check=True,
        capture_output=True,
        text=True,
    )
    lifecycle.git(publisher, "config", "user.name", "Wrkslots Test")
    lifecycle.git(publisher, "config", "user.email", "wrkslots@example.invalid")
    expected = lifecycle.commit_local(
        publisher,
        "https-fetched.txt",
        "remote-helper object transfer\n",
        "https fetched",
    )
    lifecycle.git(publisher, "push", "origin", "main")
    assert (
        lifecycle.git(
            repository,
            "cat-file",
            "-e",
            f"{expected}^{{commit}}",
            check=False,
        ).returncode
        != 0
    )
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    install_https_transport_helper(tmp_path, monkeypatch, remote)
    authorized_url = "https://authority.invalid/repository.git"
    lifecycle.git(repository, "remote", "set-url", "origin", authorized_url)
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")

    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    assert authority.url == authorized_url
    vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)
    assert vcs.verify_ref(repository, "refs/remotes/origin/main", "fetched ref") == expected
    lifecycle.git(repository, "cat-file", "-e", f"{expected}^{{commit}}")

    commit = lifecycle.commit_local(
        repository,
        "https-salvage.txt",
        "transport helper exercised\n",
        "https salvage",
    )
    ref = "refs/salvage/testhost/https-shaped"
    vcs.push_salvage(
        repository, "origin", commit, ref, authority,
        salvage_push_remotes=(authorized_url,),
    )
    assert lifecycle.git(remote, "rev-parse", ref).stdout.strip() == commit

    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == [
        "ls-remote",
        "fetch",
        "ls-remote",
        "push",
        "ls-remote",
    ]
    assert all(authorized_url in command for command in commands)
    assert all(str(remote) not in command for command in commands)
    assert "--no-auto-maintenance" in commands[1]


def test_fetch_remote_does_not_download_tag_only_history(tmp_path: Path) -> None:
    _project, repository, remote = lifecycle.make_project(tmp_path)
    tag_source = tmp_path / "tag-source"
    subprocess.run(
        ["git", "clone", str(remote), str(tag_source)],
        check=True,
        capture_output=True,
        text=True,
    )
    lifecycle.git(tag_source, "config", "user.name", "Wrkslots Test")
    lifecycle.git(tag_source, "config", "user.email", "wrkslots@example.invalid")
    lifecycle.git(tag_source, "checkout", "--orphan", "tag-only")
    (tag_source / "tag-only.txt").write_text("unrelated\n", encoding="utf-8")
    lifecycle.git(tag_source, "add", "tag-only.txt")
    lifecycle.git(tag_source, "commit", "-m", "tag-only history")
    tag_only = lifecycle.git(tag_source, "rev-parse", "HEAD").stdout.strip()
    lifecycle.git(tag_source, "push", "origin", "HEAD:refs/tags/unreachable")
    assert (
        lifecycle.git(
            repository,
            "cat-file",
            "-e",
            f"{tag_only}^{{commit}}",
            check=False,
        ).returncode
        != 0
    )

    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)

    assert (
        lifecycle.git(
            repository,
            "cat-file",
            "-e",
            f"{tag_only}^{{commit}}",
            check=False,
        ).returncode
        != 0
    )
    assert not vcs.ref_exists(repository, "refs/tags/unreachable")


def test_fetch_remote_refuses_head_change_after_advertisement(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _project, repository, remote = lifecycle.make_project(tmp_path)
    publisher = tmp_path / "moving-publisher"
    subprocess.run(
        ["git", "clone", str(remote), str(publisher)],
        check=True,
        capture_output=True,
        text=True,
    )
    lifecycle.git(publisher, "config", "user.name", "Wrkslots Test")
    lifecycle.git(publisher, "config", "user.email", "wrkslots@example.invalid")
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    original_run = wrkslots._GitVcs._run
    moved = False

    def move_before_fetch(
        repository_path: Path,
        args: Sequence[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        env_overrides: Mapping[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        nonlocal moved
        if args and args[0] == "fetch" and not moved:
            lifecycle.commit_local(
                publisher,
                "moved.txt",
                "changed after advertisement\n",
                "move advertised head",
            )
            lifecycle.git(publisher, "push", "origin", "main")
            moved = True
        return original_run(
            repository_path,
            args,
            check=check,
            input_text=input_text,
            env_overrides=env_overrides,
        )

    monkeypatch.setattr(wrkslots._GitVcs, "_run", staticmethod(move_before_fetch))
    with pytest.raises(wrkslots.Refusal, match="different head inventory"):
        vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)

    assert moved is True
    assert not vcs.ref_exists(repository, "refs/remotes/origin/main")


def test_salvage_push_preserves_ref_created_after_preflight(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    _project, repository, remote = lifecycle.make_project(tmp_path)
    original = lifecycle.git(repository, "rev-parse", "HEAD").stdout.strip()
    commit = lifecycle.commit_local(
        repository,
        "salvage-race.txt",
        "must not overwrite a concurrent ref\n",
        "salvage race",
    )
    ref = "refs/salvage/testhost/concurrent"
    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    original_run = wrkslots._GitVcs._run
    created = False

    def create_before_push(
        repository_path: Path,
        args: Sequence[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        env_overrides: Mapping[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        nonlocal created
        if args and args[0] == "push" and not created:
            lifecycle.git(remote, "update-ref", ref, original)
            created = True
        return original_run(
            repository_path,
            args,
            check=check,
            input_text=input_text,
            env_overrides=env_overrides,
        )

    monkeypatch.setattr(wrkslots._GitVcs, "_run", staticmethod(create_before_push))
    with pytest.raises(wrkslots.Refusal, match="Git refused"):
        vcs.push_salvage(repository, "origin", commit, ref, authority)

    assert created is True
    assert lifecycle.git(remote, "rev-parse", ref).stdout.strip() == original


def test_github_credential_helper_works_with_global_git_config_disabled(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    helper = install_credential_helper(tmp_path, monkeypatch)
    arguments = wrkslots._github_credential_helper_args(os.environ)

    completed = subprocess.run(
        ["git", *arguments, "credential", "fill"],
        input="protocol=https\nhost=github.com\n\n",
        text=True,
        capture_output=True,
        check=False,
        env={**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null"},
    )

    assert completed.returncode == 0, completed.stderr
    assert completed.stdout.splitlines() == [
        "protocol=https",
        "host=github.com",
        "username=test-user",
        "password=test-password",
    ]
    assert arguments == (
        "-c",
        "credential.helper=",
        "-c",
        f"credential.helper=!{helper} auth git-credential",
    )


def test_invalid_configured_github_cli_refuses_before_network(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    missing = tmp_path / "missing-gh"
    monkeypatch.setenv("FLEET_REAL_GH", str(missing))

    with pytest.raises(wrkslots.Refusal, match="configured GitHub CLI is unavailable"):
        wrkslots._github_credential_helper_args(os.environ)


def test_create_hooks_and_recursive_submodules_inherit_wrapper_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, repository, _remote = lifecycle.make_project(tmp_path)
    component_head, leaf_head = lifecycle.add_recursive_submodules(
        tmp_path, project, repository
    )
    hook = lifecycle.python_hook(
        "import os, subprocess, sys; from pathlib import Path; "
        "assert os.environ['WRKSLOTS_TEST_PROXY_MARKER'] == 'via-with-proxy'; "
        "subprocess.run([sys.executable, '-c', "
        "\"import os; assert os.environ['WRKSLOTS_TEST_PROXY_MARKER'] == 'via-with-proxy'\"], "
        "check=True); "
        "assert Path('component/leaf/leaf.txt').read_text() == 'leaf sentinel\\n'; "
        "Path('hook-completed').write_text('complete')"
    )
    lifecycle.update_configuration(
        project,
        post_provision_hooks=[
            "git -c protocol.file.allow=always submodule update --init --recursive",
            hook,
        ],
    )
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", f"network-tools{os.pathsep}{os.environ['PATH']}")
    secret = "proxy-secret-must-not-appear"
    monkeypatch.setenv("WRKSLOTS_TEST_PRIVATE_VALUE", secret)

    made = lifecycle.create(project)

    assert made.returncode == 0, made.stderr
    target = lifecycle.checkout(project)
    assert (target / "hook-completed").read_text(encoding="utf-8") == "complete"
    assert lifecycle.git(target / "component", "rev-parse", "HEAD").stdout.strip() == component_head
    assert lifecycle.git(target / "component" / "leaf", "rev-parse", "HEAD").stdout.strip() == leaf_head
    assert len(lifecycle.active_slots(project)) == 1
    commands = proxy_commands(log)
    assert [command[0] for command in commands] == [
        "git",
        "git",
        "/bin/sh",
        "/bin/sh",
    ]
    assert [command[command.index("-C") + 2] for command in commands[:2]] == [
        "ls-remote",
        "fetch",
    ]
    assert secret not in made.stdout + made.stderr + log.read_text(encoding="utf-8")


def test_failed_fetch_wrapper_never_retries_direct_or_registers_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _repository, _remote = lifecycle.make_project(tmp_path)
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    monkeypatch.setenv("WRKSLOTS_TEST_PROXY_FAIL", "git")

    refused = lifecycle.create(project)

    assert refused.returncode == 3
    assert "test proxy refused the command" in refused.stderr
    assert lifecycle.active_slots(project) == []
    assert not lifecycle.checkout(project).exists()
    assert not lifecycle.create_journal_path(project).exists()
    commands = proxy_commands(log)
    assert len(commands) == 1
    assert commands[0][commands[0].index("-C") + 2] == "ls-remote"


def test_failed_hook_wrapper_preserves_journal_and_recovery_uses_wrapper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    hook = lifecycle.python_hook(
        "import os; from pathlib import Path; "
        "assert os.environ['WRKSLOTS_TEST_PROXY_MARKER'] == 'via-with-proxy'; "
        "Path('hook-completed').write_text('complete')"
    )
    project, _repository, _remote = lifecycle.make_project(
        tmp_path, post_provision_hooks=(hook,)
    )
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    monkeypatch.setenv("WRKSLOTS_TEST_PROXY_FAIL", "/bin/sh")

    refused = lifecycle.create(project)

    assert refused.returncode == 3
    assert "test proxy refused the command" in refused.stderr
    assert lifecycle.active_slots(project) == []
    target = lifecycle.checkout(project)
    assert target.is_dir()
    assert not (target / "hook-completed").exists()
    assert lifecycle.create_journal_path(project).is_file()
    assert [command[0] for command in proxy_commands(log)] == [
        "git",
        "git",
        "/bin/sh",
    ]

    monkeypatch.delenv("WRKSLOTS_TEST_PROXY_FAIL")
    recovered = lifecycle.command(
        project, "recover", "--coordinator-pid", str(os.getpid())
    )

    assert recovered.returncode == 0, recovered.stderr
    assert (target / "hook-completed").read_text(encoding="utf-8") == "complete"
    assert len(lifecycle.active_slots(project)) == 1
    assert not lifecycle.create_journal_path(project).exists()
    assert [command[0] for command in proxy_commands(log)] == [
        "git",
        "git",
        "/bin/sh",
        "/bin/sh",
    ]


def test_create_and_remote_round_trip_work_without_installed_wrapper(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    hook = lifecycle.python_hook(
        "import os; from pathlib import Path; "
        "assert os.environ['WRKSLOTS_TEST_NETWORK_ENV'] == 'inherited'; "
        "Path('hook-completed').write_text('complete')"
    )
    project, repository, remote = lifecycle.make_project(
        tmp_path, post_provision_hooks=(hook,)
    )
    tools = tmp_path / "tools-without-proxy"
    tools.mkdir()
    for name in ("git", "python3"):
        executable = shutil.which(name)
        assert executable is not None
        (tools / name).symlink_to(executable)
    monkeypatch.setenv("PATH", str(tools))
    monkeypatch.setenv("WRKSLOTS_TEST_NETWORK_ENV", "inherited")

    made = lifecycle.create(project)

    assert made.returncode == 0, made.stderr
    assert (lifecycle.checkout(project) / "hook-completed").read_text(encoding="utf-8") == "complete"
    assert len(lifecycle.active_slots(project)) == 1
    vcs = wrkslots._GitVcs()
    expected = vcs.head(repository)
    ref = "refs/salvage/testhost/slot01/network-test"
    authority = vcs.remote_authority(repository, "origin")
    vcs.push_salvage(repository, "origin", expected, ref, authority)
    assert vcs.verify_ref(remote, ref, "published ref") == expected


def test_credential_pacing_wait_retries_until_a_credential_slot_frees(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#894: a paced credential helper is waited out, not refused at once."""

    attempts: list[object] = []

    def fake_run(command: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        attempts.append(command)
        if len(attempts) < 3:
            return subprocess.CompletedProcess(
                ["git"], 1, "", "fatal: credential helper 'gh' told us to quit"
            )
        return subprocess.CompletedProcess(["git"], 0, "ok", "")

    monkeypatch.setattr(subprocess, "run", fake_run)
    monkeypatch.setattr(wrkslots, "_CREDENTIAL_PACING_POLL_SECONDS", 0.01)

    completed = wrkslots._GitVcs._run(
        tmp_path, ["ls-remote", "https://example.invalid/repo.git"]
    )

    assert completed.returncode == 0
    assert len(attempts) == 3


def test_credential_pacing_wait_times_out_with_retry_later(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#894: a pacing wait that never frees refuses 'retry later: credential pacing'."""

    def fake_run(command: object, **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(
            ["git"], 1, "", "fatal: credential helper 'gh' told us to quit"
        )

    monkeypatch.setattr(subprocess, "run", fake_run)
    monkeypatch.setattr(wrkslots, "_CREDENTIAL_PACING_WAIT_SECONDS", 0.05)
    monkeypatch.setattr(wrkslots, "_CREDENTIAL_PACING_POLL_SECONDS", 0.01)

    with pytest.raises(wrkslots.Refusal, match="retry later: credential pacing"):
        wrkslots._GitVcs._run(
            tmp_path, ["ls-remote", "https://example.invalid/repo.git"]
        )


#: The SSH authority and its one accepted HTTPS spelling in #1609 tests.
_RECORDED_SSH_URL = "git@authority.invalid:org/repository.git"
_REWRITTEN_HTTPS_URL = "https://authority.invalid/org/repository.git"
#: Credential-bearing caller proxies in #1609 tests; neither secret may
#: reach an argument or output, and no other caller key may reach a child.
_CALLER_HTTP_PROXY = "http://proxy-user:HTTPPROXYSECRET@proxy.invalid:8080"
_CALLER_HTTPS_PROXY = "http://proxy-user:HTTPSPROXYSECRET@secure-proxy.invalid:8443"
_OTHER_CALLER_CONFIG = (
    ("wrkslots.sentinel", "OTHERCONFIGSECRET"),
    ("http.extraheader", "X-Test: OTHERCONFIGSECRET"),
    ("credential.helper", "!OTHERCONFIGSECRET"),
)


def clear_caller_git_config(monkeypatch: pytest.MonkeyPatch) -> None:
    """Remove the host's own rewrite entries, keeping the test config guard."""

    for key in tuple(os.environ):
        if key in ("GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT") or key.startswith(
            ("GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_")
        ):
            monkeypatch.delenv(key)


def install_caller_config(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    source: str,
    entries: Sequence[tuple[str, str]],
) -> None:
    """Carry caller keys in global config or a Git config variable."""

    clear_caller_git_config(monkeypatch)
    if source == "global":
        home = tmp_path / "caller-home"
        home.mkdir()
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("GIT_")
        }
        for key, value in entries:
            subprocess.run(
                ["git", "config", "--file", str(home / ".gitconfig"), key, value],
                check=True,
                capture_output=True,
                env=env,
            )
        monkeypatch.setenv("HOME", str(home))
        monkeypatch.setenv("XDG_CONFIG_HOME", str(home / ".config"))
        monkeypatch.delenv("GIT_CONFIG_GLOBAL", raising=False)
    elif source == "parameters":
        assert all("'" not in key + value for key, value in entries)
        monkeypatch.setenv(
            "GIT_CONFIG_PARAMETERS",
            " ".join(f"'{key}={value}'" for key, value in entries),
        )
    elif source == "count":
        monkeypatch.setenv("GIT_CONFIG_COUNT", str(len(entries)))
        for index, (key, value) in enumerate(entries):
            monkeypatch.setenv(f"GIT_CONFIG_KEY_{index}", key)
            monkeypatch.setenv(f"GIT_CONFIG_VALUE_{index}", value)
    else:
        raise AssertionError(f"unknown caller rewrite source {source!r}")


def install_caller_rewrite(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    source: str,
    replacement: str,
    prefix: str,
) -> None:
    """Carry one insteadOf rule in global config or a Git config variable."""

    install_caller_config(
        tmp_path,
        monkeypatch,
        source,
        ((f"url.{replacement}.insteadOf", prefix),),
    )


def assert_caller_proxy_children(
    commands: list[list[str]],
    records: list[dict[str, object]],
    expected: Mapping[str, str],
) -> None:
    """Only the named proxy values reach each child, and only by environment."""

    assert commands
    assert len(records) == len(commands), (commands, records)
    options = {
        "WRKSLOTS_CALLER_HTTP_PROXY": (
            "--config-env=http.proxy=WRKSLOTS_CALLER_HTTP_PROXY"
        ),
        "WRKSLOTS_CALLER_HTTPS_PROXY": (
            "--config-env=https.proxy=WRKSLOTS_CALLER_HTTPS_PROXY"
        ),
    }
    for command, record in zip(commands, records, strict=True):
        env = record["env"]
        assert isinstance(env, dict)
        assert {
            key: env[key] for key in options if key in env
        } == dict(expected), record
        present = record["git_config_present"]
        assert isinstance(present, list)
        assert set(present) <= {
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_SYSTEM",
        }, record
        assert record["other_caller_config_present"] is False, record
        assert {
            argument for argument in command if argument.startswith("--config-env=")
        } == {options[key] for key in expected}, command
        assert all(
            secret not in argument
            for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
            for argument in command
        ), command


def install_recorded_ssh_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, repository: Path, remote: Path
) -> Path:
    """Point origin at SSH, serve HTTPS locally, and refuse SSH at the proxy."""

    log = install_proxy_wrapper(tmp_path, monkeypatch)
    install_https_transport_helper(tmp_path, monkeypatch, remote)
    monkeypatch.setenv("WRKSLOTS_TEST_PROXY_REFUSE_SSH", "1")
    lifecycle.git(repository, "remote", "set-url", "origin", _RECORDED_SSH_URL)
    return log


def assert_commands_contact(
    commands: list[list[str]], url: str, forbidden: str
) -> None:
    assert commands
    assert all(url in command for command in commands), commands
    assert all(forbidden not in command for command in commands), commands


def recorded_remote_digest(project: Path) -> str:
    row = lifecycle.active_slots(project)[0]
    assert isinstance(row, dict)
    checkouts = row["checkouts"]
    assert isinstance(checkouts, list)
    checkout_row = checkouts[0]
    assert isinstance(checkout_row, dict)
    digest = checkout_row["remote_url_sha256"]
    assert isinstance(digest, str)
    return digest


@pytest.mark.parametrize("source", ("global", "parameters", "count"))
def test_create_and_unpushed_honour_caller_insteadof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str
) -> None:
    """#1609: create and unpushed use one same-repository HTTPS rewrite."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    publisher = tmp_path / "rewrite-publisher"
    subprocess.run(
        ["git", "clone", str(remote), str(publisher)],
        check=True,
        capture_output=True,
        text=True,
    )
    lifecycle.git(publisher, "config", "user.name", "Wrkslots Test")
    lifecycle.git(publisher, "config", "user.email", "wrkslots@example.invalid")
    created_tip = lifecycle.commit_local(
        publisher, "created.txt", "fetched by create\n", "created tip"
    )
    lifecycle.git(publisher, "push", "origin", "main")
    unpushed_tip = lifecycle.commit_local(
        publisher, "unpushed.txt", "fetched by unpushed\n", "unpushed tip"
    )
    # Stage the second tip outside the heads create fetches. Moving the
    # bare ref later needs no transport under the fake HTTPS exec path.
    lifecycle.git(publisher, "push", "origin", "HEAD:refs/test/staged")
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        != created_tip
    )
    log = install_recorded_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        source,
        "https://authority.invalid/",
        "git@authority.invalid:",
    )

    made = lifecycle.create(project)

    assert made.returncode == 0, made.stderr
    assert "caller insteadOf rewrite applied" in made.stderr
    assert (
        "<redacted>@authority.invalid:org/repository.git -> "
        f"{_REWRITTEN_HTTPS_URL}" in made.stderr
    )
    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(commands, _REWRITTEN_HTTPS_URL, _RECORDED_SSH_URL)
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        == created_tip
    )
    expected_digest = hashlib.sha256(_RECORDED_SSH_URL.encode("utf-8")).hexdigest()
    assert recorded_remote_digest(project) == expected_digest

    lifecycle.git(remote, "update-ref", "refs/heads/main", unpushed_tip)
    report = lifecycle.command(project, "unpushed", "--format", "json")

    assert report.returncode == 0, report.stderr
    assert "caller insteadOf rewrite applied" in report.stderr
    rows = json.loads(report.stdout)["slots"]
    assert [row["state"] for row in rows] == ["PUBLISHED"]
    later = proxy_commands(log)[len(commands) :]
    assert [command[command.index("-C") + 2] for command in later] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(later, _REWRITTEN_HTTPS_URL, _RECORDED_SSH_URL)
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        == unpushed_tip
    )
    assert recorded_remote_digest(project) == expected_digest


def test_create_and_unpushed_carry_parameters_proxy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: PARAMETERS insteadOf and proxy keys reach both probes."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    log = install_recorded_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_config(
        tmp_path,
        monkeypatch,
        "parameters",
        (
            ("url.https://authority.invalid/.insteadOf", "git@authority.invalid:"),
            ("http.proxy", _CALLER_HTTP_PROXY),
            ("https.proxy", _CALLER_HTTPS_PROXY),
            *_OTHER_CALLER_CONFIG,
        ),
    )
    expected = {
        "WRKSLOTS_CALLER_HTTP_PROXY": _CALLER_HTTP_PROXY,
        "WRKSLOTS_CALLER_HTTPS_PROXY": _CALLER_HTTPS_PROXY,
    }

    made = lifecycle.create(project)

    assert made.returncode == 0, made.stderr
    assert "caller insteadOf rewrite applied" in made.stderr
    assert (
        "caller proxy applied: http.proxy, https.proxy (values redacted)"
        in made.stderr
    )
    assert all(
        secret not in made.stdout + made.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )
    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(commands, _REWRITTEN_HTTPS_URL, _RECORDED_SSH_URL)
    assert_caller_proxy_children(commands, proxy_environments(log), expected)

    report = lifecycle.command(project, "unpushed", "--format", "json")

    assert report.returncode == 0, report.stderr
    assert (
        "caller proxy applied: http.proxy, https.proxy (values redacted)"
        in report.stderr
    )
    assert all(
        secret not in report.stdout + report.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )
    later = proxy_commands(log)[len(commands) :]
    assert [command[command.index("-C") + 2] for command in later] == [
        "ls-remote",
        "fetch",
    ]
    assert_caller_proxy_children(
        later, proxy_environments(log)[len(commands) :], expected
    )


@pytest.mark.parametrize("source", ("global", "parameters", "count"))
def test_caller_proxy_url_match_from_each_source(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    source: str,
) -> None:
    """#1609: Git resolves per-URL proxies from every caller source."""

    repository = tmp_path / "repository"
    repository.mkdir()
    lifecycle.git(repository, "init", "-q")
    install_caller_config(
        tmp_path,
        monkeypatch,
        source,
        (
            ("http.proxy", "http://generic.invalid:1"),
            ("http.https://authority.invalid/org.proxy", _CALLER_HTTP_PROXY),
            ("https.proxy", "http://generic.invalid:2"),
            ("https.https://authority.invalid/org.proxy", _CALLER_HTTPS_PROXY),
            *_OTHER_CALLER_CONFIG,
        ),
    )

    assert wrkslots._caller_proxy_config(repository, _REWRITTEN_HTTPS_URL) == (
        ("http.proxy", _CALLER_HTTP_PROXY),
        ("https.proxy", _CALLER_HTTPS_PROXY),
    )
    shown = capsys.readouterr().err
    assert "caller proxy applied: http.proxy, https.proxy" in shown
    assert all(
        secret not in shown
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )


def test_caller_proxy_empty_scope_and_ignored_values(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#1609: empty disables, non-HTTP gets none, and bad values are named."""

    repository = tmp_path / "repository"
    repository.mkdir()
    lifecycle.git(repository, "init", "-q")
    install_caller_config(
        tmp_path,
        monkeypatch,
        "count",
        (("http.proxy", ""), ("https.proxy", _CALLER_HTTPS_PROXY)),
    )
    assert wrkslots._caller_proxy_config(repository, _REWRITTEN_HTTPS_URL) == (
        ("http.proxy", ""),
        ("https.proxy", _CALLER_HTTPS_PROXY),
    )
    assert wrkslots._caller_proxy_config(
        repository, "http://authority.invalid/org/repository.git"
    ) == (("http.proxy", ""),)
    assert wrkslots._caller_proxy_config(repository, _RECORDED_SSH_URL) == ()
    capsys.readouterr()

    install_caller_config(
        tmp_path,
        monkeypatch,
        "count",
        (("http.proxy", "http://bad host:8080"),),
    )
    assert wrkslots._caller_proxy_config(repository, _REWRITTEN_HTTPS_URL) == ()
    shown = capsys.readouterr().err
    assert "caller proxy ignored: http.proxy holds a space" in shown
    assert "bad host" not in shown

    clear_caller_git_config(monkeypatch)
    monkeypatch.setenv("GIT_CONFIG_COUNT", "not-a-count")
    assert wrkslots._caller_proxy_config(repository, _REWRITTEN_HTTPS_URL) == ()
    assert "Git could not read http.proxy" in capsys.readouterr().err
    assert wrkslots._redact_caller_proxy(
        f"failed {_CALLER_HTTP_PROXY} proxy-user:HTTPPROXYSECRET HTTPPROXYSECRET",
        (_CALLER_HTTP_PROXY,),
    ) == "failed <redacted proxy> <redacted> <redacted>"


def test_exact_https_proxy_scope_and_failure_redaction(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#1609: an opted-in exact HTTPS fetch gets proxy; defaults get none."""

    _project, repository, remote = lifecycle.make_project(tmp_path)
    log = install_proxy_wrapper(tmp_path, monkeypatch)
    install_https_transport_helper(tmp_path, monkeypatch, remote)
    lifecycle.git(repository, "remote", "set-url", "origin", _REWRITTEN_HTTPS_URL)
    install_caller_config(
        tmp_path,
        monkeypatch,
        "count",
        (
            ("http.proxy", _CALLER_HTTP_PROXY),
            ("https.proxy", _CALLER_HTTPS_PROXY),
            *_OTHER_CALLER_CONFIG,
        ),
    )
    monkeypatch.setenv("WRKSLOTS_CALLER_HTTP_PROXY", "http://stale.invalid:1")
    expected = {
        "WRKSLOTS_CALLER_HTTP_PROXY": _CALLER_HTTP_PROXY,
        "WRKSLOTS_CALLER_HTTPS_PROXY": _CALLER_HTTPS_PROXY,
    }
    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")

    vcs.fetch_remote(
        repository,
        "origin",
        "refs/remotes/origin/main",
        authority,
        honour_caller_rewrite=True,
    )
    assert "caller proxy applied: http.proxy, https.proxy" in capsys.readouterr().err
    commands = proxy_commands(log)
    assert_caller_proxy_children(commands, proxy_environments(log), expected)

    vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)
    assert "caller proxy" not in capsys.readouterr().err
    later = proxy_commands(log)[len(commands) :]
    assert_caller_proxy_children(
        later, proxy_environments(log)[len(commands) :], {}
    )

    monkeypatch.setenv("WRKSLOTS_TEST_PROXY_ECHO_CALLER_PROXY", "1")
    with pytest.raises(wrkslots.Refusal) as refused:
        vcs.fetch_remote(
            repository,
            "origin",
            "refs/remotes/origin/main",
            authority,
            honour_caller_rewrite=True,
        )
    shown = str(refused.value) + capsys.readouterr().err
    assert "<redacted proxy>" in shown
    assert all(
        secret not in shown
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )


@pytest.mark.parametrize(
    "case", ("another-repository", "local-mirror", "http", "token", "alias")
)
def test_caller_insteadof_rejected_target_is_never_contacted(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: str,
) -> None:
    """#1609: an unsafe rewrite is named, ignored, and never probed."""

    _project, repository, remote = lifecycle.make_project(tmp_path)
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    log = install_recorded_ssh_remote(tmp_path, monkeypatch, repository, remote)
    targets = {
        "another-repository": "https://authority.invalid/other/repository.git",
        "local-mirror": str(remote),
        "http": "http://authority.invalid/org/repository.git",
        "token": (
            "https://user:USERINFOSECRET@authority.invalid/org/repository.git"
            "?token=QUERYSECRET"
        ),
        "alias": "https://alias/org/repository.git",
    }
    target = targets[case]
    install_caller_rewrite(tmp_path, monkeypatch, "count", target, _RECORDED_SSH_URL)

    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    with pytest.raises(wrkslots.Refusal, match="test proxy refused ssh") as refused:
        vcs.fetch_remote(
            repository,
            "origin",
            "refs/remotes/origin/main",
            authority,
            honour_caller_rewrite=True,
        )

    stderr = capsys.readouterr().err
    assert "caller insteadOf rewrite ignored" in stderr
    assert "probing the recorded URL" in stderr
    if case == "token":
        assert (
            "https://<redacted>@authority.invalid/org/repository.git?<redacted>"
            in stderr
        )
    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == ["ls-remote"]
    assert_commands_contact(commands, _RECORDED_SSH_URL, target)
    shown = stderr + str(refused.value) + log.read_text(encoding="utf-8")
    assert "USERINFOSECRET" not in shown
    assert "QUERYSECRET" not in shown
    assert not vcs.ref_exists(repository, "refs/remotes/origin/main")
    assert authority.sha256 == hashlib.sha256(
        _RECORDED_SSH_URL.encode("utf-8")
    ).hexdigest()


def test_default_fetch_proof_and_salvage_stay_exact(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#1609: only the opted-in fetch may use the caller rewrite."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    head = lifecycle.git(repository, "rev-parse", "HEAD").stdout.strip()
    log = install_recorded_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        "count",
        "https://authority.invalid/",
        "git@authority.invalid:",
    )
    monkeypatch.chdir(tmp_path)
    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")

    with pytest.raises(wrkslots.Refusal, match="test proxy refused ssh"):
        vcs.fetch_remote(repository, "origin", "refs/remotes/origin/main", authority)
    assert "insteadOf" not in capsys.readouterr().err

    proof = tmp_path / "remote-proof.json"
    captured = lifecycle.command(
        project,
        "capture-remote-proof",
        "--url",
        _RECORDED_SSH_URL,
        "--output",
        str(proof),
    )
    assert captured.returncode == 3, captured.stderr
    assert "test proxy refused ssh" in captured.stderr
    assert _REWRITTEN_HTTPS_URL not in captured.stdout + captured.stderr
    assert not proof.exists()

    with pytest.raises(wrkslots.Refusal, match="test proxy refused ssh"):
        vcs.push_salvage(
            repository,
            "origin",
            head,
            "refs/salvage/testhost/exact-1609",
            authority,
            salvage_push_remotes=(_RECORDED_SSH_URL,),
        )

    commands = proxy_commands(log)
    assert [command[command.index("-C") + 2] for command in commands] == [
        "ls-remote",
        "ls-remote",
        "ls-remote",
    ]
    assert_commands_contact(commands, _RECORDED_SSH_URL, _REWRITTEN_HTTPS_URL)


def test_caller_insteadof_rechecks_recorded_authority_after_fetch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: a moved recorded remote adopts no rewritten fetch."""

    _project, repository, remote = lifecycle.make_project(tmp_path)
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    install_recorded_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        "count",
        "https://authority.invalid/",
        "git@authority.invalid:",
    )
    vcs = wrkslots._GitVcs()
    authority = vcs.remote_authority(repository, "origin")
    original_run = wrkslots._GitVcs._run
    moved = False

    def move_after_fetch(
        repository_path: Path,
        args: Sequence[str],
        *,
        check: bool = True,
        input_text: str | None = None,
        env_overrides: Mapping[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        nonlocal moved
        completed = original_run(
            repository_path,
            args,
            check=check,
            input_text=input_text,
            env_overrides=env_overrides,
        )
        if args and args[0] == "fetch" and not moved:
            lifecycle.git(
                repository,
                "remote",
                "set-url",
                "origin",
                "git@other.invalid:org/repository.git",
            )
            moved = True
        return completed

    monkeypatch.setattr(wrkslots._GitVcs, "_run", staticmethod(move_after_fetch))
    with pytest.raises(wrkslots.Refusal, match="changed after authority was captured"):
        vcs.fetch_remote(
            repository,
            "origin",
            "refs/remotes/origin/main",
            authority,
            honour_caller_rewrite=True,
        )

    assert moved is True
    assert not vcs.ref_exists(repository, "refs/remotes/origin/main")


def test_caller_rewrite_validation_fails_closed() -> None:
    """#1609: accepted spellings and every unsafe class, without network."""

    accepted = (
        (_RECORDED_SSH_URL, _REWRITTEN_HTTPS_URL),
        (_RECORDED_SSH_URL, "https://AUTHORITY.INVALID/org/repository.git"),
        (
            "ssh://git@authority.invalid/org/repository.git",
            "https://authority.invalid:443/org/repository/",
        ),
        ("git+ssh://git@authority.invalid/org/repository.git", _REWRITTEN_HTTPS_URL),
        (
            "ssh://git@ssh.github.com:443/org/repository.git",
            "https://github.com/org/repository.git",
        ),
    )
    for recorded, target in accepted:
        assert wrkslots._caller_rewrite_rejection(recorded, target) is None, target

    unsafe = (
        "https://authority.invalid/other/repository.git",
        "https://other.invalid/org/repository.git",
        "https://authority.invalid/Org/repository.git",
        "http://authority.invalid/org/repository.git",
        "file:///tmp/remote.git",
        "/tmp/remote.git",
        "https://alias/org/repository.git",
        "https://user:secret@authority.invalid/org/repository.git",
        "https://authority.invalid/org/repository.git?token=secret",
        "https://authority.invalid/org/repository.git#fragment",
        "https://authority.invalid/org/repository .git",
        "https://authority.invalid/org/\x1brepository.git",
        "https://authority.invalid/org\\repository.git",
        "https://authority.invalid/org/%2e%2e/repository.git",
        "https://authority.invalid/org/../org/repository.git",
        "https://authority.invalid:22/org/repository.git",
        "https://authority.invalid:8443/org/repository.git",
        "https://authority.invalid:/org/repository.git",
        "https://authority.invalid",
        "https:///org/repository.git",
        "ssh://git@authority.invalid/org/repository.git",
    )
    for target in unsafe:
        assert wrkslots._caller_rewrite_rejection(_RECORDED_SSH_URL, target), target
    assert wrkslots._caller_rewrite_rejection(
        "git@alias:org/repository.git", "https://alias.invalid/org/repository.git"
    )
    assert wrkslots._caller_rewrite_rejection(
        "ssh://git@authority.invalid:2222/org/repository.git", _REWRITTEN_HTTPS_URL
    )

    for url in (
        _RECORDED_SSH_URL,
        "alias:org/repository.git",
        "ssh://git@authority.invalid/org/repository.git",
        "ssh+git://git@authority.invalid/org/repository.git",
    ):
        assert wrkslots._is_ssh_remote_url(url), url
    for url in (
        _REWRITTEN_HTTPS_URL,
        "git://authority.invalid/org/repository.git",
        "file:///tmp/remote.git",
        "/tmp/remote:remote.git",
        "./remote:remote.git",
        "remote.git",
        "C:\\remote.git",
        "",
    ):
        assert not wrkslots._is_ssh_remote_url(url), url

    assert wrkslots._redacted_remote_url(
        "https://user:SECRET@authority.invalid/org/repository.git?token=Q#F"
    ) == "https://<redacted>@authority.invalid/org/repository.git?<redacted>"
    shown = wrkslots._redacted_remote_url(
        "https://authority.invalid/org/\x1brepository.git"
    )
    assert "\x1b" not in shown and "\\x1b" in shown


def test_caller_rewrite_expansion_failure_probes_recorded(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """#1609: no rewrite is silent, and broken caller config is named."""

    clear_caller_git_config(monkeypatch)
    repository = tmp_path / "repository"
    subprocess.run(
        ["git", "init", "--initial-branch=main", str(repository)],
        check=True,
        capture_output=True,
        text=True,
    )
    assert (
        wrkslots._caller_rewrite_transport_url(repository, _RECORDED_SSH_URL)
        == _RECORDED_SSH_URL
    )
    assert capsys.readouterr().err == ""

    monkeypatch.setenv("GIT_CONFIG_COUNT", "not-a-count")
    assert (
        wrkslots._caller_rewrite_transport_url(repository, _RECORDED_SSH_URL)
        == _RECORDED_SSH_URL
    )
    stderr = capsys.readouterr().err
    assert "caller insteadOf rewrite ignored" in stderr
    assert "probing the recorded URL" in stderr

    # A rewrite Git prints as invalid UTF-8 is the same named fallback,
    # not a decode traceback.
    monkeypatch.setenv("GIT_CONFIG_COUNT", "1")
    monkeypatch.setenv(
        "GIT_CONFIG_KEY_0",
        os.fsdecode(b"url.https://authority.invalid/\xff.insteadOf"),
    )
    monkeypatch.setenv("GIT_CONFIG_VALUE_0", "git@authority.invalid:")
    assert (
        wrkslots._caller_rewrite_transport_url(repository, _RECORDED_SSH_URL)
        == _RECORDED_SSH_URL
    )
    stderr = capsys.readouterr().err
    assert "caller insteadOf rewrite ignored" in stderr
    assert "Git could not expand it" in stderr
    assert "probing the recorded URL" in stderr
    # A non-SSH authority never asks the caller configuration at all.
    assert (
        wrkslots._caller_rewrite_transport_url(repository, _REWRITTEN_HTTPS_URL)
        == _REWRITTEN_HTTPS_URL
    )
    assert capsys.readouterr().err == ""


def install_rust_git_transport(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, remote: Path
) -> Path:
    """Serve HTTPS locally for the Rust edition, logging every Git call.

    The Rust edition has no proxy wrapper, so the logging Git wrapper
    is its exact-URL evidence. It refuses an SSH listing or fetch, and
    a fetch of the remote by name, deterministically; the resolver's
    network-free ``--get-url`` expansion still runs. Caller Git config
    is logged by name only, beside the two extracted proxy variables,
    so a token rewrite cannot leak into the log.
    """

    # Build before PATH, HOME, or caller Git config are changed.
    rust_wrkslotsd()
    real_git_value = shutil.which("git")
    assert real_git_value is not None
    real_git = Path(real_git_value).resolve()
    install_proxy_wrapper(tmp_path, monkeypatch)
    install_https_transport_helper(tmp_path, monkeypatch, remote)
    tools = tmp_path / "network-tools"
    log = tmp_path / "rust-git-calls.jsonl"
    monkeypatch.setenv("WRKSLOTS_TEST_GIT_LOG", str(log))
    monkeypatch.setenv("WRKSLOTS_TEST_REFUSE_SSH", "1")
    monkeypatch.setenv("https_proxy", "http://proxy.invalid:8080")
    script = textwrap.dedent(
        """\
        import json
        import os
        import subprocess
        import sys
        from pathlib import Path

        REAL_GIT = __REAL_GIT__
        argv = sys.argv[1:]
        operation = ""
        if "-C" in argv and argv.index("-C") + 2 < len(argv):
            operation = argv[argv.index("-C") + 2]
        record = {
            "argv": argv,
            "env": {
                key: os.environ[key]
                for key in (
                    "GIT_CONFIG_GLOBAL",
                    "GIT_CONFIG_SYSTEM",
                    "WRKSLOTS_TEST_HTTPS_REMOTE",
                    "WRKSLOTS_CALLER_HTTP_PROXY",
                    "WRKSLOTS_CALLER_HTTPS_PROXY",
                    "https_proxy",
                )
                if key in os.environ
            },
            "git_config_present": sorted(
                key for key in os.environ if key.startswith("GIT_CONFIG_")
            ),
            "other_caller_config_present": any(
                "OTHERCONFIGSECRET" in value
                for value in (*os.environ.values(), *argv)
            ),
        }
        with Path(os.environ["WRKSLOTS_TEST_GIT_LOG"]).open("a") as output:
            output.write(json.dumps(record) + "\\n")
        if (
            os.environ.get("WRKSLOTS_TEST_ECHO_CALLER_PROXY") == "1"
            and operation in ("fetch", "ls-remote", "push")
            and "--get-url" not in argv
        ):
            print(
                os.environ.get("WRKSLOTS_CALLER_HTTP_PROXY", ""),
                os.environ.get("WRKSLOTS_CALLER_HTTPS_PROXY", ""),
                file=sys.stderr,
            )
            raise SystemExit(19)
        if operation in ("fetch", "ls-remote", "push") and "--get-url" not in argv:
            # Only transport uses the helper directory: as the whole
            # exec path it hides external subcommands such as submodule.
            os.environ["GIT_EXEC_PATH"] = __TOOLS__
        if (
            os.environ.get("WRKSLOTS_TEST_REFUSE_SSH") == "1"
            and operation in ("fetch", "ls-remote", "push")
            and "--get-url" not in argv
            and (
                (operation == "fetch" and "origin" in argv)
                or any(
                    argument.startswith(
                        ("git@", "ssh://", "git+ssh://", "ssh+git://")
                    )
                    for argument in argv
                )
            )
        ):
            print("test git refused ssh", file=sys.stderr)
            raise SystemExit(19)
        move = os.environ.get("WRKSLOTS_TEST_MOVE_CHECKOUT")
        if move and operation == "fetch":
            completed = subprocess.run([REAL_GIT, *argv])
            if completed.returncode == 0:
                env = {
                    key: value
                    for key, value in os.environ.items()
                    if not key.startswith("GIT_")
                }
                env.update(
                    {
                        "GIT_CONFIG_GLOBAL": "/dev/null",
                        "GIT_CONFIG_SYSTEM": "/dev/null",
                    }
                )
                subprocess.run(
                    [
                        REAL_GIT,
                        "-C",
                        move,
                        "remote",
                        "set-url",
                        "origin",
                        os.environ["WRKSLOTS_TEST_MOVE_URL"],
                    ],
                    check=True,
                    env=env,
                )
            raise SystemExit(completed.returncode)
        os.execv(REAL_GIT, [REAL_GIT, *argv])
        """
    )
    wrapper = tools / "git"
    wrapper.write_text(
        f"#!{sys.executable}\n"
        + script.replace("__REAL_GIT__", repr(str(real_git))).replace(
            "__TOOLS__", repr(str(tools))
        ),
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    return log


def install_rust_ssh_remote(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, repository: Path, remote: Path
) -> Path:
    log = install_rust_git_transport(tmp_path, monkeypatch, remote)
    lifecycle.git(repository, "remote", "set-url", "origin", _RECORDED_SSH_URL)
    return log


def rust_git_records(log: Path) -> list[dict[str, object]]:
    if not log.exists():
        return []
    records: list[dict[str, object]] = []
    for line in log.read_text(encoding="utf-8").splitlines():
        value: object = json.loads(line)
        assert isinstance(value, dict)
        records.append(value)
    return records


def record_argv(record: dict[str, object]) -> list[str]:
    value = record["argv"]
    assert isinstance(value, list)
    argv: list[str] = []
    for argument in value:
        assert isinstance(argument, str)
        argv.append(argument)
    return argv


def git_operation(argv: list[str]) -> str:
    if "-C" in argv and argv.index("-C") + 2 < len(argv):
        return argv[argv.index("-C") + 2]
    return ""


def network_records(records: list[dict[str, object]]) -> list[dict[str, object]]:
    return [
        record
        for record in records
        if git_operation(record_argv(record)) in ("fetch", "ls-remote", "push")
        and "--get-url" not in record_argv(record)
    ]


def assert_network_isolated(records: list[dict[str, object]]) -> None:
    """No caller Git config variable reaches the network; proxy env does."""

    assert records
    for record in records:
        env = record["env"]
        assert isinstance(env, dict)
        assert env["GIT_CONFIG_GLOBAL"] == "/dev/null", record
        assert env["GIT_CONFIG_SYSTEM"] == "/dev/null", record
        assert env["https_proxy"] == "http://proxy.invalid:8080", record
        present = record["git_config_present"]
        assert isinstance(present, list)
        assert set(present) <= {
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_SYSTEM",
        }, record


def rust_wrkslots(*args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd()), *args],
        capture_output=True,
        text=True,
        check=False,
        timeout=600,
        env=env,
    )


def rust_create(project: Path) -> subprocess.CompletedProcess[str]:
    return rust_wrkslots(
        "create",
        "slot01",
        "--slot-type",
        "agent",
        "--coordinator-authorized",
        "--agent",
        "codex-1",
        "--task",
        "task-slot01",
        "--purpose",
        "test slot01",
        "--owner-pid",
        str(os.getpid()),
        "--coordinator-pid",
        str(os.getpid()),
        "--repo",
        "product=repo",
        "--branch",
        "product=codex/task",
        "--root",
        str(project),
        "--machine",
        "testhost",
    )


@pytest.mark.parametrize("source", ("global", "parameters", "count"))
def test_rust_create_and_unpushed_honour_caller_insteadof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source: str
) -> None:
    """#1609: Rust create and unpushed use one same-repository rewrite."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    publisher = tmp_path / "rust-rewrite-publisher"
    subprocess.run(
        ["git", "clone", str(remote), str(publisher)],
        check=True,
        capture_output=True,
        text=True,
    )
    lifecycle.git(publisher, "config", "user.name", "Wrkslots Test")
    lifecycle.git(publisher, "config", "user.email", "wrkslots@example.invalid")
    created_tip = lifecycle.commit_local(
        publisher, "created.txt", "fetched by create\n", "created tip"
    )
    lifecycle.git(publisher, "push", "origin", "main")
    unpushed_tip = lifecycle.commit_local(
        publisher, "unpushed.txt", "fetched by unpushed\n", "unpushed tip"
    )
    lifecycle.git(publisher, "push", "origin", "HEAD:refs/test/staged")
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        != created_tip
    )
    lifecycle.git(repository, "update-ref", "refs/remotes/origin/stale", "HEAD")
    log = install_rust_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        source,
        "https://authority.invalid/",
        "git@authority.invalid:",
    )

    # Other Git variables never reach the resolver or the fetch.
    monkeypatch.setenv("GIT_DIR", str(tmp_path / "unrelated-git-directory"))
    before = len(rust_git_records(log))
    made = rust_create(project)
    monkeypatch.delenv("GIT_DIR")

    assert made.returncode == 0, made.stdout + made.stderr
    assert "caller insteadOf rewrite applied" in made.stderr
    assert (
        "<redacted>@authority.invalid:org/repository.git -> "
        f"{_REWRITTEN_HTTPS_URL}" in made.stderr
    )
    records = rust_git_records(log)[before:]
    resolvers = [record for record in records if "--get-url" in record_argv(record)]
    assert [record_argv(record) for record in resolvers] == [
        ["-C", str(repository), "ls-remote", "--get-url", "--", _RECORDED_SSH_URL]
    ]
    network = network_records(records)
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(
        [record_argv(record) for record in network],
        _REWRITTEN_HTTPS_URL,
        _RECORDED_SSH_URL,
    )
    assert_network_isolated(network)
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        == created_tip
    )
    # The shared fetch prunes tracking refs the old create fetch kept.
    assert lifecycle.git(
        repository, "rev-parse", "--verify", "-q", "refs/remotes/origin/stale", check=False
    ).returncode != 0
    expected_digest = hashlib.sha256(_RECORDED_SSH_URL.encode("utf-8")).hexdigest()
    assert recorded_remote_digest(project) == expected_digest

    lifecycle.git(remote, "update-ref", "refs/heads/main", unpushed_tip)
    before = len(rust_git_records(log))
    report = rust_wrkslots("unpushed", "--root", str(project), "--machine", "testhost")

    assert report.returncode == 0, report.stdout + report.stderr
    assert "caller insteadOf rewrite applied" in report.stderr
    rows = json.loads(report.stdout)["slots"]
    assert [row["state"] for row in rows] == ["PUBLISHED"]
    records = rust_git_records(log)[before:]
    assert len([record for record in records if "--get-url" in record_argv(record)]) == 1
    network = network_records(records)
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(
        [record_argv(record) for record in network],
        _REWRITTEN_HTTPS_URL,
        _RECORDED_SSH_URL,
    )
    assert_network_isolated(network)
    assert (
        lifecycle.git(repository, "rev-parse", "refs/remotes/origin/main").stdout.strip()
        == unpushed_tip
    )
    assert recorded_remote_digest(project) == expected_digest


def test_rust_create_and_unpushed_carry_parameters_proxy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: Rust PARAMETERS insteadOf and proxy keys reach both probes."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    log = install_rust_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_config(
        tmp_path,
        monkeypatch,
        "parameters",
        (
            ("url.https://authority.invalid/.insteadOf", "git@authority.invalid:"),
            ("http.proxy", _CALLER_HTTP_PROXY),
            ("https.proxy", _CALLER_HTTPS_PROXY),
            *_OTHER_CALLER_CONFIG,
        ),
    )
    expected = {
        "WRKSLOTS_CALLER_HTTP_PROXY": _CALLER_HTTP_PROXY,
        "WRKSLOTS_CALLER_HTTPS_PROXY": _CALLER_HTTPS_PROXY,
    }

    before = len(rust_git_records(log))
    made = rust_create(project)

    assert made.returncode == 0, made.stdout + made.stderr
    assert "caller insteadOf rewrite applied" in made.stderr
    assert (
        "caller proxy applied: http.proxy, https.proxy (values redacted)"
        in made.stderr
    )
    assert all(
        secret not in made.stdout + made.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(
        [record_argv(record) for record in network],
        _REWRITTEN_HTTPS_URL,
        _RECORDED_SSH_URL,
    )
    assert_network_isolated(network)
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, expected
    )

    before = len(rust_git_records(log))
    report = rust_wrkslots("unpushed", "--root", str(project), "--machine", "testhost")

    assert report.returncode == 0, report.stdout + report.stderr
    assert (
        "caller proxy applied: http.proxy, https.proxy (values redacted)"
        in report.stderr
    )
    assert all(
        secret not in report.stdout + report.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, expected
    )

    monkeypatch.setenv("WRKSLOTS_TEST_ECHO_CALLER_PROXY", "1")
    refused = rust_wrkslots(
        "unpushed", "--root", str(project), "--machine", "testhost"
    )
    assert refused.returncode != 0
    assert "<redacted proxy>" in refused.stderr
    assert all(
        secret not in refused.stdout + refused.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )


def test_rust_exact_https_proxy_scope_and_failure_redaction(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: Rust exact create and unpushed get proxy; finish gets none."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    log = install_rust_git_transport(tmp_path, monkeypatch, remote)
    lifecycle.git(repository, "remote", "set-url", "origin", _REWRITTEN_HTTPS_URL)
    monkeypatch.setenv("WRKSLOTS_TEST_REFUSE_SSH", "0")
    install_caller_config(
        tmp_path,
        monkeypatch,
        "global",
        (
            ("http.proxy", "http://generic.invalid:1"),
            ("http.https://authority.invalid/org.proxy", _CALLER_HTTP_PROXY),
            ("https.proxy", "http://generic.invalid:2"),
            ("https.https://authority.invalid/org.proxy", _CALLER_HTTPS_PROXY),
            *_OTHER_CALLER_CONFIG,
        ),
    )
    monkeypatch.setenv("WRKSLOTS_CALLER_HTTP_PROXY", "http://stale.invalid:1")
    expected = {
        "WRKSLOTS_CALLER_HTTP_PROXY": _CALLER_HTTP_PROXY,
        "WRKSLOTS_CALLER_HTTPS_PROXY": _CALLER_HTTPS_PROXY,
    }

    monkeypatch.setenv("WRKSLOTS_TEST_ECHO_CALLER_PROXY", "1")
    before = len(rust_git_records(log))
    refused = rust_create(project)
    assert refused.returncode != 0
    assert "<redacted proxy>" in refused.stderr
    assert all(
        secret not in refused.stdout + refused.stderr
        for secret in ("HTTPPROXYSECRET", "HTTPSPROXYSECRET", "OTHERCONFIGSECRET")
    )
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == ["fetch"]
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, expected
    )
    monkeypatch.delenv("WRKSLOTS_TEST_ECHO_CALLER_PROXY")

    before = len(rust_git_records(log))
    made = rust_create(project)
    assert made.returncode == 0, made.stdout + made.stderr
    assert "caller proxy applied: http.proxy, https.proxy" in made.stderr
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == ["fetch"]
    assert "origin" in record_argv(network[0])
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, expected
    )

    before = len(rust_git_records(log))
    report = rust_wrkslots("unpushed", "--root", str(project), "--machine", "testhost")
    assert report.returncode == 0, report.stdout + report.stderr
    assert "caller proxy applied: http.proxy, https.proxy" in report.stderr
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, expected
    )

    before = len(rust_git_records(log))
    finished = rust_wrkslots(
        "finish",
        "slot01",
        "--agent",
        "codex-1",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--validation",
        "cargo test: passed",
        "--root",
        str(project),
        "--machine",
        "testhost",
    )
    assert finished.returncode == 0, finished.stdout + finished.stderr
    assert "caller proxy" not in finished.stderr
    network = network_records(rust_git_records(log)[before:])
    assert_caller_proxy_children(
        [record_argv(record) for record in network], network, {}
    )


@pytest.mark.parametrize(
    "case",
    (
        "another-repository",
        "local-mirror",
        "http",
        "token",
        "alias",
        "broken-config",
        "none",
    ),
)
def test_rust_caller_insteadof_rejected_target_is_never_contacted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, case: str
) -> None:
    """#1609: a rejected Rust rewrite is named and never probed.

    Create keeps its exact fetch of the recorded remote by name,
    which the Git wrapper refuses as SSH. No rewrite is silent, and
    broken caller config is named.
    """

    project, repository, remote = lifecycle.make_project(tmp_path)
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    log = install_rust_ssh_remote(tmp_path, monkeypatch, repository, remote)
    targets = {
        "another-repository": "https://authority.invalid/other/repository.git",
        "local-mirror": str(remote),
        "http": "http://authority.invalid/org/repository.git",
        "token": (
            "https://user:USERINFOSECRET@authority.invalid/org/repository.git"
            "?token=QUERYSECRET"
        ),
        "alias": "https://alias/org/repository.git",
    }
    target = targets.get(case)
    if target is not None:
        install_caller_rewrite(tmp_path, monkeypatch, "count", target, _RECORDED_SSH_URL)
    elif case == "broken-config":
        clear_caller_git_config(monkeypatch)
        monkeypatch.setenv("GIT_CONFIG_COUNT", "not-a-count")
    else:
        clear_caller_git_config(monkeypatch)

    before = len(rust_git_records(log))
    made = rust_create(project)

    assert made.returncode != 0, made.stdout + made.stderr
    assert "test git refused ssh" in made.stderr
    if case == "none":
        assert "insteadOf" not in made.stderr
    else:
        assert "caller insteadOf rewrite ignored" in made.stderr
        assert "probing the recorded URL" in made.stderr
    if case == "broken-config":
        assert "Git could not expand it" in made.stderr
    if case == "token":
        assert (
            "https://<redacted>@authority.invalid/org/repository.git?<redacted>"
            in made.stderr
        )
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == ["fetch"]
    assert "origin" in record_argv(network[0])
    if target is not None:
        assert all(target not in record_argv(record) for record in network)
    assert_network_isolated(network)
    shown = made.stderr + log.read_text(encoding="utf-8")
    assert "USERINFOSECRET" not in shown
    assert "QUERYSECRET" not in shown
    clear_caller_git_config(monkeypatch)
    assert lifecycle.git(
        repository, "rev-parse", "--verify", "-q", "refs/remotes/origin/main", check=False
    ).returncode != 0
    assert lifecycle.active_slots(project) == []


def test_rust_default_fetch_stays_exact_and_rewrite_rechecks_authority(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: finish stays exact; a moved remote adopts no rewrite."""

    project, repository, remote = lifecycle.make_project(tmp_path)
    log = install_rust_ssh_remote(tmp_path, monkeypatch, repository, remote)
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        "count",
        "https://authority.invalid/",
        "git@authority.invalid:",
    )
    made = rust_create(project)
    assert made.returncode == 0, made.stdout + made.stderr

    # Finish is a default fetch_remote caller: the accepted rewrite
    # in the caller config must not be resolved, named, or contacted.
    before = len(rust_git_records(log))
    finished = rust_wrkslots(
        "finish",
        "slot01",
        "--agent",
        "codex-1",
        "--owner-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--validation",
        "cargo test: passed",
        "--root",
        str(project),
        "--machine",
        "testhost",
    )

    assert finished.returncode != 0, finished.stdout + finished.stderr
    assert "test git refused ssh" in finished.stderr
    assert "insteadOf" not in finished.stderr
    records = rust_git_records(log)[before:]
    assert not [record for record in records if "--get-url" in record_argv(record)]
    network = network_records(records)
    # Finish may list more than once; every listing stays exact.
    assert {git_operation(record_argv(record)) for record in network} == {"ls-remote"}
    assert_commands_contact(
        [record_argv(record) for record in network],
        _RECORDED_SSH_URL,
        _REWRITTEN_HTTPS_URL,
    )
    assert_network_isolated(network)

    # The Git wrapper moves the recorded remote after unpushed's
    # rewritten fetch. The recheck must adopt neither tracking nor
    # scratch refs.
    lifecycle.git(repository, "update-ref", "-d", "refs/remotes/origin/main")
    monkeypatch.setenv("WRKSLOTS_TEST_MOVE_CHECKOUT", str(repository))
    monkeypatch.setenv(
        "WRKSLOTS_TEST_MOVE_URL", "git@other.invalid:org/repository.git"
    )
    before = len(rust_git_records(log))
    report = rust_wrkslots("unpushed", "--root", str(project), "--machine", "testhost")

    assert report.returncode != 0, report.stdout + report.stderr
    assert "changed after authority was captured" in report.stderr
    network = network_records(rust_git_records(log)[before:])
    assert [git_operation(record_argv(record)) for record in network] == [
        "ls-remote",
        "fetch",
    ]
    assert_commands_contact(
        [record_argv(record) for record in network],
        _REWRITTEN_HTTPS_URL,
        _RECORDED_SSH_URL,
    )
    assert lifecycle.git(
        repository, "rev-parse", "--verify", "-q", "refs/remotes/origin/main", check=False
    ).returncode != 0
    assert (
        lifecycle.git(repository, "for-each-ref", "refs/wrkslotsd-finish-fetch/").stdout
        == ""
    )


@pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2948)"
)
def test_rust_foreign_fetch_keeps_non_git_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1609: the foreign-store fetch gets proxy variables, not Git config.

    The HTTPS helper itself needs a non-Git variable naming the bare
    remote, so a cleared environment cannot complete this removal.
    The embedded parent store stays byte-stable (#2948).
    """

    from wrkslots.tests.test_remove_shared_store import _fixture, _git, _store_snapshot

    root, parent = _fixture(tmp_path)
    bare = tmp_path / "remote.git"
    checkout = root / "worktrees" / "slot-x" / "repo"
    (checkout / "file.txt").write_text("one\n")
    _git(checkout, "push", "-q", "origin", "suite/slot-x")
    (parent / "file.txt").write_text("three\n")
    _git(parent, "add", "file.txt")
    _git(parent, "commit", "-q", "-m", "three")
    _git(parent, "push", "-q", "origin", "main")
    log = install_rust_git_transport(tmp_path, monkeypatch, bare)
    _git(parent, "remote", "set-url", "origin", _REWRITTEN_HTTPS_URL)
    active = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active.read_text(encoding="utf-8"))
    document["slots"][0]["checkouts"][0]["remote_url_sha256"] = hashlib.sha256(
        _REWRITTEN_HTTPS_URL.encode("utf-8")
    ).hexdigest()
    active.write_text(json.dumps(document), encoding="utf-8")
    install_caller_rewrite(
        tmp_path,
        monkeypatch,
        "count",
        "https://other.invalid/",
        "https://authority.invalid/",
    )
    store_before = _store_snapshot(parent)
    before = len(rust_git_records(log))

    removed = rust_wrkslots(
        "remove",
        "slot-x",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--root",
        str(root),
        "--machine",
        "node-a",
    )

    assert removed.returncode == 0, removed.stdout + removed.stderr
    records = rust_git_records(log)[before:]
    assert not [record for record in records if "--get-url" in record_argv(record)]
    network = network_records(records)
    fetches = [
        record for record in network if git_operation(record_argv(record)) == "fetch"
    ]
    assert fetches
    assert_commands_contact(
        [record_argv(record) for record in fetches],
        _REWRITTEN_HTTPS_URL,
        "https://other.invalid/org/repository.git",
    )
    assert_network_isolated(network)
    for record in fetches:
        env = record["env"]
        assert isinstance(env, dict)
        assert env["WRKSLOTS_TEST_HTTPS_REMOTE"] == str(bare)
    assert _store_snapshot(parent) == store_before
    assert json.loads(active.read_text(encoding="utf-8"))["slots"] == []
