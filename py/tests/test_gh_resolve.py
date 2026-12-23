"""The shared GitHub CLI resolver: explicit override, then gh-paced, then gh on PATH.

The host, PATH and detection case tables here are written out again in the
Rust wrkviz mirror's tests on purpose. Nothing guards that mirror's parity
with Python, so identical cases are the only thing keeping it honest. Every
fake is hermetic and no real gh runs.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

import pytest

from wrkviz.gh_resolve import (
    GhCommand,
    GhResolveError,
    normalize_hostname,
    program_on_path,
    resolve_gh,
)


def _program(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(f"#!{sys.executable}\n{body}")
    path.chmod(0o755)
    return path


def _real_gh(directory: Path, login: str = "active-login-that-must-not-be-used") -> Path:
    """A stand-in gh that would name an active login if anybody asked it.

    The resolver mustn't ask. The program records every call beside itself,
    so a test can show that no discovery happened rather than inferring it
    from the answer.
    """

    return _program(
        directory / "gh",
        "import pathlib, sys\n"
        f"pathlib.Path({str(directory / 'gh-calls')!r}).write_text(' '.join(sys.argv[1:]))\n"
        f"print({login!r})\n",
    )


def _env(*directories: Path, **extra: str) -> dict[str, str]:
    return {"PATH": os.pathsep.join(str(d) for d in directories), **extra}


def _recorder(path: Path, record: Path, output: str = "") -> Path:
    """A fake that records the argv and identity environment it was spawned with."""

    return _program(
        path,
        "import json, os, sys\n"
        f"open({str(record)!r}, 'w').write(json.dumps({{"
        "'argv': sys.argv[1:], "
        "'env': {k: os.environ.get(k) for k in "
        "('GH_PACED_ACCOUNT', 'GH_HOST', 'GH_TEAM_HOST', 'GH_TOKEN')}}))\n"
        + (f"sys.stdout.write({output!r})\n" if output else ""),
    )


def _v1_wrapper(directory: Path, record: Path, output: str = "") -> Path:
    """A declared v1 wrapper execing a recorder gh-paced kept off PATH."""

    paced = _recorder(directory / "off-path" / "gh-paced", record, output)
    wrapper = directory / "gh-team"
    wrapper.parent.mkdir(parents=True, exist_ok=True)
    wrapper.write_text(
        "#!/bin/bash\n"
        "# gh-paced-wrapper/v1\n"
        "set -euo pipefail\n"
        f'paced="{paced}"\n'
        'account="${GH_PACED_ACCOUNT:?}"\n'
        'host="${GH_HOST:-github.com}"\n'
        "unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN\n"
        'export GH_PATH="$0"\n'
        'exec "$paced" --account "$account" --hostname "$host" -- "$@"\n'
    )
    wrapper.chmod(0o755)
    return wrapper


def _script(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)
    return path


def _elf() -> bytes:
    """A plausible ELF64 header, its program header inside the file.

    Identical in the Rust mirror, where the same shape earns the skip.
    """

    text = bytearray(64 + 56)
    text[:7] = b"\x7fELF\x02\x01\x01"
    text[16:18] = (3).to_bytes(2, "little")
    text[18:20] = (62).to_bytes(2, "little")
    text[20:24] = (1).to_bytes(4, "little")
    text[24:32] = (0x1000).to_bytes(8, "little")
    text[32:40] = (64).to_bytes(8, "little")
    text[52:54] = (64).to_bytes(2, "little")
    text[54:56] = (56).to_bytes(2, "little")
    text[56:58] = (1).to_bytes(2, "little")
    return bytes(text) + b"gh-paced"


def _openings() -> dict[str, bytes]:
    """Wrapper scripts a shell fallback runs, however they open.

    A Rust spawn retries an ``ENOEXEC`` file through ``/bin/sh``, so
    none of these may answer as the real gh. Identical in the Rust
    mirror.
    """

    body = b'exec /elsewhere/gh-paced --account somebody-else -- "$@"\n'
    return {
        "shebangless": body,
        "bom": b"\xef\xbb\xbf#!/bin/bash\n" + body,
        "blank-line": b"\n#!/bin/bash\n" + body,
        "space": b" #!/bin/bash\n" + body,
        "bare-elf": b"\x7fELF\n" + body,
        "pe": b"MZ\n" + body,
        "macho": b"\xcf\xfa\xed\xfe\n" + body,
        "zip": b"PK\x03\x04\n" + body,
    }


def _bytes(path: Path, data: bytes) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(0o755)
    return path


def test_plain_gh_on_path_when_gh_paced_is_absent(tmp_path: Path) -> None:
    _real_gh(tmp_path / "bin")

    # The canonical absolute file, so the child can't be redirected by an
    # empty entry or a later directory change, and no added environment.
    assert resolve_gh(_env(tmp_path / "bin"), use_source_root=False) == GhCommand(
        [str((tmp_path / "bin" / "gh").resolve())]
    )
    # An empty account is no account: a standalone tool keeps working, on a
    # route that's neither paced nor identity-proved.
    assert resolve_gh(
        _env(tmp_path / "bin", GH_PACED_ACCOUNT="  "), use_source_root=False
    ).argv == [str((tmp_path / "bin" / "gh").resolve())]


def test_a_configured_account_without_gh_paced_refuses_a_plain_gh(tmp_path: Path) -> None:
    _real_gh(tmp_path / "bin")

    with pytest.raises(GhResolveError) as refusal:
        resolve_gh(
            _env(tmp_path / "bin", GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )

    message = str(refusal.value)
    assert "example-user" in message
    assert "build or install gh-paced" in message
    assert "wrapper" in message and "PATH" in message
    assert "AGENT_UTILS_GH" in message
    assert not (tmp_path / "bin" / "gh-calls").exists(), "the resolver ran the plain gh"
    # No gh at all answers the same way, rather than naming a command that
    # would fail later with nothing about the account in it.
    with pytest.raises(GhResolveError, match="example-user"):
        resolve_gh(
            _env(tmp_path / "empty", GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )


def test_a_wrapper_first_on_path_answers_when_gh_paced_is_absent(tmp_path: Path) -> None:
    # The sanctioned host setup links gh-team as gh without necessarily
    # installing gh-paced on PATH, and that wrapper proves the account.
    wrapper = _v1_wrapper(tmp_path / "team", tmp_path / "record")
    (tmp_path / "bin").mkdir()
    (tmp_path / "bin" / "gh").symlink_to(wrapper)
    _real_gh(tmp_path / "real")

    # The canonical target of the link, not the bare name a judged file
    # could be swapped out from under, plus the identity environment.
    assert resolve_gh(
        _env(tmp_path / "bin", tmp_path / "real", GH_PACED_ACCOUNT=" example-user "),
        use_source_root=False,
    ) == GhCommand(
        [str(wrapper.resolve())],
        (
            ("GH_PACED_ACCOUNT", "example-user"),
            ("GH_HOST", "github.com"),
            ("GH_TEAM_HOST", "github.com"),
        ),
    )
    # Order is the whole point of PATH: a real gh ahead of the wrapper is
    # the one a bare name would run, so it refuses.
    with pytest.raises(GhResolveError, match="example-user"):
        resolve_gh(
            _env(tmp_path / "real", tmp_path / "bin", GH_PACED_ACCOUNT="example-user"),
            use_source_root=False,
        )


def test_an_unreadable_gh_is_not_a_wrapper(tmp_path: Path) -> None:
    # Execute-only is how a real binary can stand, and a script nobody can
    # read can't be shown to wrap anything.
    candidate = _program(tmp_path / "bin" / "gh", "# exec gh-paced -- \"$@\"\n")
    candidate.chmod(0o111)
    if os.access(candidate, os.R_OK):
        pytest.skip("this process can read an execute-only file, so it isn't unreadable here")

    with pytest.raises(GhResolveError, match="example-user"):
        resolve_gh(
            _env(tmp_path / "bin", GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )
    # With gh-paced present the same execute-only file is the real gh it
    # looks like, rather than a wrapper to skip.
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    command = resolve_gh(
        _env(tmp_path / "paced", tmp_path / "bin", GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )
    assert command.argv == [
        str(paced.resolve()), "--account", "example-user", "--hostname", "github.com",
        "--real-gh", str(candidate.resolve()), "--",
    ]


def test_an_explicit_override_wins(tmp_path: Path) -> None:
    _program(tmp_path / "bin" / "gh-paced", "")

    command = resolve_gh(
        _env(tmp_path / "bin", AGENT_UTILS_GH="/opt/tools/my gh-wrapper --flag"),
        use_source_root=False,
    )

    assert command.argv == ["/opt/tools/my", "gh-wrapper", "--flag"]
    assert command.env == ()
    # It wins in the refusing case too, because naming a command outright
    # is already the explicit choice the refusal asks for.
    _real_gh(tmp_path / "real")
    assert resolve_gh(
        _env(
            tmp_path / "real",
            AGENT_UTILS_GH="/opt/tools/my-gh",
            GH_PACED_ACCOUNT="example-user",
        ),
        use_source_root=False,
    ) == GhCommand(["/opt/tools/my-gh"])


def test_installed_gh_paced_wraps_the_real_gh_with_the_configured_account(tmp_path: Path) -> None:
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    # A gh-paced wrapper script earlier on PATH must not be wrapped again.
    _program(tmp_path / "wrapper" / "gh", "# exec gh-paced --account someone -- \"$@\"\n")
    real = _real_gh(tmp_path / "real")

    command = resolve_gh(
        _env(tmp_path / "paced", tmp_path / "wrapper", tmp_path / "real", GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )

    assert command.argv == [
        str(paced.resolve()), "--account", "example-user", "--hostname", "github.com",
        "--real-gh", str(real.resolve()), "--",
    ]
    assert not (tmp_path / "real" / "gh-calls").exists(), "the resolver asked gh who was active"


def test_account_and_real_gh_variables_take_precedence(tmp_path: Path) -> None:
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    _real_gh(tmp_path / "real", login="ignored-login")

    command = resolve_gh(
        _env(
            tmp_path / "paced",
            tmp_path / "real",
            GH_PACED_ACCOUNT="example-user",
            GH_HOST="ghe.example.invalid",
            GH_PACED_REAL_GH="/usr/bin/gh",
        ),
        use_source_root=False,
    )

    assert command.argv == [
        str(paced.resolve()), "--account", "example-user", "--hostname", "ghe.example.invalid",
        "--real-gh", "/usr/bin/gh", "--",
    ]


def test_a_build_in_the_checkout_comes_before_an_installed_gh_paced(tmp_path: Path) -> None:
    checkout = tmp_path / "agent-utils"
    built = _program(checkout / "rs" / "target" / "x86_64-unknown-linux-gnu" / "release" / "gh-paced", "")
    _program(tmp_path / "paced" / "gh-paced", "")
    real = _real_gh(tmp_path / "real")

    command = resolve_gh(
        _env(tmp_path / "paced", tmp_path / "real", GH_PACED_ACCOUNT="example-user"), root=checkout
    )

    assert command.argv == [
        str(built.resolve()), "--account", "example-user", "--hostname", "github.com",
        "--real-gh", str(real.resolve()), "--",
    ]


def test_gh_paced_without_a_configured_account_refuses_rather_than_guessing(
    tmp_path: Path,
) -> None:
    _program(tmp_path / "paced" / "gh-paced", "")
    _real_gh(tmp_path / "real")

    with pytest.raises(GhResolveError, match="no GitHub account is configured"):
        resolve_gh(_env(tmp_path / "paced", tmp_path / "real"), use_source_root=False)
    with pytest.raises(GhResolveError, match="active gh login isn't used"):
        resolve_gh(
            _env(tmp_path / "paced", tmp_path / "real", GH_PACED_ACCOUNT="  "),
            use_source_root=False,
        )
    assert not (tmp_path / "real" / "gh-calls").exists(), "the resolver asked gh who was active"


def test_no_home_directory_path_is_assumed(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # A gh-paced and gh under HOME/bin are invisible unless that directory is on PATH.
    home = tmp_path / "home"
    _program(home / "bin" / "gh-paced", "")
    _real_gh(home / "bin")
    monkeypatch.setenv("HOME", str(home))

    # Nothing to find refuses, because a bare name would let the spawn run
    # the current directory's gh.
    with pytest.raises(GhResolveError, match="no GitHub CLI is available"):
        resolve_gh(_env(tmp_path / "empty"), use_source_root=False)


def test_the_resolved_command_runs(tmp_path: Path) -> None:
    # End to end: a stand-in gh-paced receives the account, the real gh and gh's arguments.
    record = tmp_path / "argv"
    _program(
        tmp_path / "paced" / "gh-paced",
        f"import sys\nopen({str(record)!r}, 'w').write(' '.join(sys.argv[1:]))\n",
    )
    real = _real_gh(tmp_path / "real")
    command = resolve_gh(
        _env(tmp_path / "paced", tmp_path / "real", GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )

    subprocess.run([*command.argv, "pr", "view", "5"], check=True, env=command.environment({}))

    assert record.read_text() == (
        f"--account example-user --hostname github.com --real-gh {real.resolve()} -- pr view 5"
    )
    assert shutil.which("gh-paced", path=str(tmp_path / "paced"))


def test_dagrun_github_artifacts_backend_runs_the_resolved_command(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dagrun.sync import GitHubArtifactsBackend

    record = tmp_path / "argv"
    _program(
        tmp_path / "paced" / "gh-paced",
        f"import sys\nopen({str(record)!r}, 'w').write(' '.join(sys.argv[1:]))\nprint('[]')\n",
    )
    real = _real_gh(tmp_path / "real")
    monkeypatch.setenv("PATH", os.pathsep.join([str(tmp_path / "paced"), str(tmp_path / "real")]))
    for name in ("AGENT_UTILS_GH", "GH_PACED_REAL_GH", "GH_HOST", "GH_TEAM_HOST"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("GH_PACED_ACCOUNT", "example-user")
    monkeypatch.setattr("dagrun.gh_resolve.source_root", lambda: None)

    GitHubArtifactsBackend("summary", "owner/repo", staging_dir=tmp_path)._gh(["api", "x"])

    assert record.read_text() == (
        f"--account example-user --hostname github.com --real-gh {real.resolve()} -- api x"
    )


def test_planner_uses_gh_cmd_when_given_and_the_resolver_otherwise(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from pr_landing_planner.githubhost import GitHubHost

    _real_gh(tmp_path / "real")
    monkeypatch.setenv("PATH", str(tmp_path / "real"))
    monkeypatch.delenv("AGENT_UTILS_GH", raising=False)
    monkeypatch.delenv("GH_PACED_ACCOUNT", raising=False)
    monkeypatch.setattr("pr_landing_planner.gh_resolve.source_root", lambda: None)

    assert GitHubHost(gh_cmd="/opt/gh-wrapper")._gh().argv == ["/opt/gh-wrapper"]
    assert GitHubHost()._gh().argv == [str((tmp_path / "real" / "gh").resolve())]
    monkeypatch.setenv("AGENT_UTILS_GH", "/opt/other-gh")
    assert GitHubHost()._gh().argv == ["/opt/other-gh"]


# The host cases, identical in the Rust mirror: each variable alone, same-host
# spellings agreeing, a non-default port kept, and blanks counting as absent.
_HOST_CASES = [
    ({"GH_HOST": "tenant.ghe.com"}, "tenant.ghe.com"),
    ({"GH_TEAM_HOST": "tenant.ghe.com"}, "tenant.ghe.com"),
    ({"GH_HOST": "GitHub.COM.:0443", "GH_TEAM_HOST": "github.com"}, "github.com"),
    ({"GH_HOST": "tenant.ghe.com:8443"}, "tenant.ghe.com:8443"),
    ({"GH_HOST": "  ", "GH_TEAM_HOST": ""}, "github.com"),
    ({"GH_HOST": " tenant.ghe.com. "}, "tenant.ghe.com"),
    ({"GH_HOST": "github.com:"}, "github.com"),
    ({"GH_HOST": "tenant.ghe.com:0008443"}, "tenant.ghe.com:8443"),
    ({"GH_HOST": "\tTenant.GHE.com\r\n"}, "tenant.ghe.com"),
    ({}, "github.com"),
]


@pytest.mark.parametrize(("hosts", "expected"), _HOST_CASES)
@pytest.mark.parametrize("branch", ["paced", "wrapper"])
def test_one_host_rule_reaches_the_spawned_child(
    tmp_path: Path, hosts: dict[str, str], expected: str, branch: str
) -> None:
    record = tmp_path / "record"
    if branch == "paced":
        _recorder(tmp_path / "paced" / "gh-paced", record)
        _real_gh(tmp_path / "real")
        env = _env(tmp_path / "paced", tmp_path / "real", GH_PACED_ACCOUNT=" example-user ")
    else:
        _v1_wrapper(tmp_path / "team", record).rename(tmp_path / "team" / "gh")
        env = _env(tmp_path / "team", GH_PACED_ACCOUNT=" example-user ")
    command = resolve_gh({**env, **hosts}, use_source_root=False)

    # Spawn it, because an argv assertion wouldn't have caught the wrapper
    # branch dropping a configured host on its way to the child.
    subprocess.run(
        [*command.argv, "pr", "view", "5"], check=True, env=command.environment({})
    )
    seen = json.loads(record.read_text())
    assert seen["argv"][:4] == ["--account", "example-user", "--hostname", expected]
    assert seen["env"] == {
        "GH_PACED_ACCOUNT": "example-user",
        "GH_HOST": expected,
        "GH_TEAM_HOST": expected,
        "GH_TOKEN": None,
    }


@pytest.mark.parametrize("branch", ["paced", "wrapper"])
def test_conflicting_hosts_refuse_without_spawning(tmp_path: Path, branch: str) -> None:
    record = tmp_path / "record"
    if branch == "paced":
        _recorder(tmp_path / "paced" / "gh-paced", record)
        env = _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user")
    else:
        _v1_wrapper(tmp_path / "team", record).rename(tmp_path / "team" / "gh")
        env = _env(tmp_path / "team", GH_PACED_ACCOUNT="example-user")
    conflict = {"GH_HOST": "tenant.ghe.com", "GH_TEAM_HOST": "other.ghe.com:8443"}

    with pytest.raises(GhResolveError) as refusal:
        resolve_gh({**env, **conflict}, use_source_root=False)
    assert "GH_HOST=tenant.ghe.com" in str(refusal.value)
    assert "GH_TEAM_HOST=other.ghe.com:8443" in str(refusal.value)
    assert not record.exists()
    # The check belongs only to configured routes: an explicit choice and the
    # no-account route promise nothing about a host.
    assert resolve_gh(
        {**env, **conflict, "AGENT_UTILS_GH": "/opt/gh"}, use_source_root=False
    ).env == ()
    _real_gh(tmp_path / "real")
    assert resolve_gh(
        {**_env(tmp_path / "real"), **conflict}, use_source_root=False
    ).env == ()


def test_an_invalid_host_echoes_no_userinfo_and_a_huge_port_doesnt_crash(
    tmp_path: Path,
) -> None:
    # The same cases stand in the Rust mirror and in gh-team's tests, so
    # the three invalid-host errors can't drift apart on what they show.
    record = tmp_path / "record"
    _recorder(tmp_path / "paced" / "gh-paced", record)
    env = _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user")
    for hostile in (
        "user:PLANTED9X7@tenant.ghe.com",
        "https://user:PLANTED9X7@tenant.ghe.com/repos",
        "tenant.ghe.com/repos?token=PLANTED9X7",
        "tenant.ghe.com:" + "9" * 5000,
        "tenant.ghe.com:0",
        "tenant.ghe.com:65536",
        "-tenant.ghe.com",
    ):
        with pytest.raises(GhResolveError) as refusal:
            resolve_gh(
                {**env, "GH_HOST": hostile, "GH_TEAM_HOST": "other.ghe.com"},
                use_source_root=False,
            )
        text = str(refusal.value)
        assert "PLANTED9X7" not in text
        assert "GH_HOST=<invalid host> isn't a hostname" in text
        assert len(text) < 500
    assert not record.exists()
    # Python's int() refuses a digit string past a few thousand places,
    # so the port is judged by its significant digits instead. Gh-paced
    # keeps a too-large spelling exactly, and the resolver has to agree.
    assert normalize_hostname("tenant.ghe.com:" + "9" * 5000) == (
        "tenant.ghe.com:" + "9" * 5000
    )
    assert normalize_hostname("github.com:" + "0" * 5000 + "443") == "github.com"
    assert normalize_hostname("tenant.ghe.com:4294967296") == "tenant.ghe.com:4294967296"
    assert normalize_hostname("tenant.ghe.com:0008443") == "tenant.ghe.com:8443"
    # An invalid host nobody disagrees with refuses here too: travelling
    # isn't safe when normalization itself launders some spellings.
    with pytest.raises(GhResolveError, match="isn't a hostname"):
        resolve_gh({**env, "GH_HOST": "tenant.ghe.com:" + "9" * 5000}, use_source_root=False)


def test_empty_and_relative_path_entries_cannot_redirect_the_child(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # execvp treats an empty entry as the current directory, so a resolver
    # that judged one file and executed a bare name ran ./gh here.
    record, stray = tmp_path / "record", tmp_path / "stray"
    _v1_wrapper(tmp_path / "team", record).rename(tmp_path / "team" / "gh")
    work = tmp_path / "work"
    _recorder(work / "gh", stray)
    monkeypatch.chdir(work)
    for path in (
        os.pathsep.join(["", str(tmp_path / "team")]),
        os.pathsep.join([str(tmp_path / "team"), ""]),
        os.pathsep.join(["", str(tmp_path / "team"), ""]),
    ):
        command = resolve_gh(
            {"PATH": path, "GH_PACED_ACCOUNT": "example-user",
             "GH_HOST": "tenant.ghe.com"},
            use_source_root=False,
        )
        subprocess.run([*command.argv, "pr", "list"], check=True,
                       env=command.environment({}))
        assert json.loads(record.read_text())["env"]["GH_HOST"] == "tenant.ghe.com"
        assert not stray.exists(), "the current directory's gh ran"
    # An empty entry alone finds nothing, however executable ./gh is, and
    # the refusal below spawns what it can to prove the stray never runs.
    with pytest.raises(GhResolveError, match="no GitHub CLI is available"):
        resolve_gh({"PATH": os.pathsep}, use_source_root=False)

    # A relative entry canonicalizes where it was resolved, so the same file
    # runs after the tool changes directory.
    monkeypatch.chdir(tmp_path)
    command = resolve_gh(
        {"PATH": "team", "GH_PACED_ACCOUNT": "example-user"}, use_source_root=False
    )
    assert Path(command.argv[0]).is_absolute()
    monkeypatch.chdir(work)
    subprocess.run([*command.argv, "pr", "list"], check=True, env=command.environment({}))
    assert not stray.exists()
    # gh-paced gets the same treatment as the wrapper.
    _program(tmp_path / "bin" / "gh-paced", "")
    monkeypatch.chdir(tmp_path)
    paced = resolve_gh(
        {"PATH": "bin", "GH_PACED_ACCOUNT": "example-user"}, use_source_root=False
    )
    assert paced.argv[0] == str((tmp_path / "bin" / "gh-paced").resolve())


_V1_HEAD = '#!/bin/bash\n# gh-paced-wrapper/v1\npaced="/opt/tools/gh-paced"\n'
_V1_EXEC = 'exec "$paced" --account "$a" --hostname "$h" -- "$@"\n'
# Identical in the Rust mirror.
_NOT_WRAPPERS = {
    "comment-only": "#!/bin/bash\n# this mentions gh-paced and nothing else\n",
    "unmarked": '#!/bin/bash\npaced="/opt/tools/gh-paced"\n' + _V1_EXEC,
    "marker-without-exec": _V1_HEAD,
    "marker-not-exact": _V1_HEAD.replace("v1\n", "v1 please\n") + _V1_EXEC,
    "commented-exec": _V1_HEAD + "# " + _V1_EXEC,
    "exec-missing-account": _V1_HEAD + 'exec "$paced" --hostname "$h" -- "$@"\n',
    "exec-missing-hostname": _V1_HEAD + 'exec "$paced" --account "$a" -- "$@"\n',
    "exec-missing-separator": _V1_HEAD + 'exec "$paced" --account "$a" --hostname "$h" "$@"\n',
    "exec-missing-args": _V1_HEAD + 'exec "$paced" --account "$a" --hostname "$h" --\n',
    "exec-unquoted-args": _V1_HEAD + 'exec "$paced" --account "$a" --hostname "$h" -- $@\n',
    "non-shell-shebang": "#!/usr/bin/python3\n# gh-paced-wrapper/v1\n"
    'paced="/opt/tools/gh-paced"\n' + _V1_EXEC,
    "gh-paced-only-in-comment": '#!/bin/bash\n# gh-paced-wrapper/v1\npaced="/opt/pacer" # gh-paced\n'
    + _V1_EXEC,
    "no-shebang": "# gh-paced-wrapper/v1\n" + 'paced="/opt/tools/gh-paced"\n' + _V1_EXEC,
}


@pytest.mark.parametrize("name", sorted(_NOT_WRAPPERS))
def test_a_script_that_does_not_declare_the_contract_is_not_trusted(
    tmp_path: Path, name: str
) -> None:
    _script(tmp_path / "bin" / "gh", _NOT_WRAPPERS[name])
    with pytest.raises(GhResolveError, match="gh-paced-wrapper/v1"):
        resolve_gh(
            _env(tmp_path / "bin", GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )


def test_a_binary_is_not_a_wrapper_and_env_shebangs_can_be(tmp_path: Path) -> None:
    binary = tmp_path / "bin" / "gh"
    binary.parent.mkdir(parents=True)
    binary.write_bytes(_elf() + b" # gh-paced-wrapper/v1")
    binary.chmod(0o755)
    with pytest.raises(GhResolveError, match="example-user"):
        resolve_gh(
            _env(tmp_path / "bin", GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )
    for shebang in ("#!/bin/sh", "#!/usr/bin/env bash", "#!/usr/bin/env -S bash -e"):
        directory = tmp_path / shebang.replace("/", "_").replace(" ", "_")
        _script(directory / "gh", shebang + "\n" + _V1_HEAD.split("\n", 1)[1] + _V1_EXEC)
        command = resolve_gh(
            _env(directory, GH_PACED_ACCOUNT="example-user"), use_source_root=False
        )
        assert command.argv == [str((directory / "gh").resolve())]


def test_an_unmarked_script_still_is_skipped_when_choosing_the_real_gh(
    tmp_path: Path,
) -> None:
    # The opposite direction, and the reason detection is two predicates: a
    # script too weak to trust alone is still too wrapper-shaped to wrap.
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    _script(tmp_path / "wrapper" / "gh", _NOT_WRAPPERS["comment-only"])
    _script(tmp_path / "custom" / "gh", _NOT_WRAPPERS["unmarked"])
    real = _real_gh(tmp_path / "real")

    command = resolve_gh(
        _env(tmp_path / "paced", tmp_path / "wrapper", tmp_path / "custom",
             tmp_path / "real", GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )
    assert command.argv == [
        str(paced.resolve()), "--account", "example-user", "--hostname", "github.com",
        "--real-gh", str(real.resolve()), "--",
    ]


def test_the_shipped_gh_team_declares_the_contract() -> None:
    from wrkviz.gh_resolve import _declared_wrapper, source_root

    root = source_root()
    if root is None:
        pytest.skip("installed copy, with no checkout to read gh-team from")
    assert _declared_wrapper(root / "rs" / "gh-paced" / "gh-team")


def _wrapper_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, module: str,
    output: str = "", extra_path: tuple[Path, ...] = (),
) -> Path:
    """Put a v1 wrapper alone on PATH, with a tenant only GH_HOST names."""

    record = tmp_path / "record"
    _v1_wrapper(tmp_path / "team", record, output).rename(tmp_path / "team" / "gh")
    monkeypatch.setenv(
        "PATH", os.pathsep.join(str(d) for d in (tmp_path / "team", *extra_path))
    )
    for name in ("AGENT_UTILS_GH", "GH_PACED_REAL_GH", "GH_TEAM_HOST"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("GH_PACED_ACCOUNT", " example-user ")
    monkeypatch.setenv("GH_HOST", "Tenant.GHE.com.:0443")
    monkeypatch.setattr(f"{module}.gh_resolve.source_root", lambda: None)
    return record


_IDENTITY = {
    "GH_PACED_ACCOUNT": "example-user",
    "GH_HOST": "tenant.ghe.com",
    "GH_TEAM_HOST": "tenant.ghe.com",
    "GH_TOKEN": None,
}


def test_wrkviz_spawns_the_wrapper_with_the_configured_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkviz.github_metadata import GhApiTransport

    # The consequence the review made concrete: wrkviz pins github.com in its
    # api line, so a wrapper that lost the host would quietly answer there
    # as the same login name instead of letting gh-paced refuse.
    record = _wrapper_environment(
        tmp_path, monkeypatch, "wrkviz", "HTTP/2.0 200 OK\r\n\r\n{}"
    )
    GhApiTransport().get(
        url="https://api.github.com/repos/o/r/pulls/1", headers={}, timeout_seconds=5.0
    )
    seen = json.loads(record.read_text())
    assert seen["env"] == _IDENTITY
    assert seen["argv"][:4] == ["--account", "example-user", "--hostname", "tenant.ghe.com"]
    assert seen["argv"][5:9] == ["api", "--hostname", "github.com", "--include"]


def test_dagrun_spawns_both_gh_routes_with_the_configured_host(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from dagrun.sync import GitHubArtifactsBackend

    record = _wrapper_environment(tmp_path, monkeypatch, "dagrun", "zip-bytes")
    backend = GitHubArtifactsBackend("summary", "owner/repo", staging_dir=tmp_path)
    backend._gh(["api", "x"])
    assert json.loads(record.read_text())["env"] == _IDENTITY
    backend._gh_download("repos/o/r/actions/artifacts/1/zip", tmp_path / "out.zip")
    assert json.loads(record.read_text())["env"] == _IDENTITY
    assert (tmp_path / "out.zip").read_text() == "zip-bytes"


def test_planner_net_wrapper_keeps_the_identity_and_git_does_not_get_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from pr_landing_planner.githubhost import GitHubHost

    # A net wrapper that execs what it was given, beside a fake git: the
    # composition most likely to drop the environment, and the fetch that
    # shares _net without sharing gh's identity.
    tools = tmp_path / "tools"
    _program(tools / "net", "import os, sys\nos.execvp(sys.argv[1], sys.argv[1:])\n")
    git_record = tmp_path / "git-record"
    _program(
        tools / "git",
        "import json, os, sys\n"
        "if sys.argv[1] == 'fetch':\n"
        f"    open({str(git_record)!r}, 'w').write(json.dumps({{"
        "'argv': sys.argv[1:], 'env': {k: os.environ.get(k) for k in "
        "('GH_PACED_ACCOUNT', 'GH_HOST', 'GH_TEAM_HOST', 'GH_TOKEN', 'GITHUB_TOKEN', "
        "'GH_ENTERPRISE_TOKEN', 'GITHUB_ENTERPRISE_TOKEN')}}))\n"
        "else:\n    print('a' * 40)\n",
    )
    record = _wrapper_environment(
        tmp_path, monkeypatch, "pr_landing_planner", "[]", extra_path=(tools,)
    )
    for name in ("GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"):
        monkeypatch.setenv(name, "ambient-token-that-must-not-reach-git")
    host = GitHubHost(
        git_dir=str(tmp_path), net_wrapper=[str(tools / "net")]
    )
    assert host._run_gh(["pr", "list"]).stdout == "[]"
    seen = json.loads(record.read_text())
    assert seen["env"] == _IDENTITY
    assert seen["argv"][-2:] == ["pr", "list"]

    # The fetch keeps this process's ambient environment minus every token
    # variable: the unnormalized host, and no GH_TEAM_HOST the resolver
    # invented. A credential helper still sees GH_PACED_ACCOUNT, because
    # stripping it would break the one route where git does reach the
    # wrapper, while an ambient token isn't a credential anybody proved.
    assert host.prefetch_refs([("refs/heads/x", "refs/planner/x")])
    fetched = json.loads(git_record.read_text())
    assert fetched["argv"][:2] == ["fetch", "--quiet"]
    assert fetched["env"] == {
        "GH_PACED_ACCOUNT": " example-user ",
        "GH_HOST": "Tenant.GHE.com.:0443",
        "GH_TEAM_HOST": None,
        "GH_TOKEN": None,
        "GITHUB_TOKEN": None,
        "GH_ENTERPRISE_TOKEN": None,
        "GITHUB_ENTERPRISE_TOKEN": None,
    }


# Invalid hosts, identical in the Rust mirror and gh-team's tests: the
# spellings that normalize to empty, the ones normalization laundered into
# accepted spellings, and the trimming corners where the editions used to
# disagree.
_INVALID_HOSTS = [
    ".",
    ":",
    ".:",
    ":443",
    ".:443",
    "github.com:443:443",
    "tenant:443.",
    "github.com..",
    "github.com::",
    "github.com:443.",
    "x.example:8443:",
    "github.com:443:",
    "-tenant.ghe.com",
    "tenant-.ghe.com",
    "tenant..ghe.com",
    "tenant.ghe.com:0",
    "tenant.ghe.com:65536",
    "user:PLANTED9X7@tenant.ghe.com",
    "https://tenant.ghe.com",
    "tenant.ghe.com/repos",
    "\xa0tenant.ghe.com",
    "tenant.ghe.com\xa0",
    "\x1ctenant.ghe.com",
    "tenant.ghe.com\x1c",
    "te nant.ghe.com",
    "a" * 64 + ".com",
]


@pytest.mark.parametrize("variable", ["GH_HOST", "GH_TEAM_HOST"])
@pytest.mark.parametrize("invalid", _INVALID_HOSTS)
def test_an_invalid_host_refuses_on_the_paced_route(
    tmp_path: Path, variable: str, invalid: str
) -> None:
    record = tmp_path / "record"
    _recorder(tmp_path / "paced" / "gh-paced", record)
    env = _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user")
    with pytest.raises(GhResolveError) as refusal:
        resolve_gh({**env, variable: invalid}, use_source_root=False)
    assert f"{variable}=<invalid host> isn't a hostname" in str(refusal.value)
    assert "PLANTED9X7" not in str(refusal.value)
    assert not record.exists()


@pytest.mark.parametrize("branch", ["paced", "wrapper"])
def test_an_empty_normalizing_host_refuses_in_both_orders(tmp_path: Path, branch: str) -> None:
    # `GH_HOST=.` used to become an empty host the wrapper read as
    # github.com, and it ran on the tenant when the other variable named
    # one, while the reverse order refused. Neither order spawns now.
    record = tmp_path / "record"
    if branch == "paced":
        _recorder(tmp_path / "paced" / "gh-paced", record)
        env = _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user")
    else:
        _v1_wrapper(tmp_path / "team", record).rename(tmp_path / "team" / "gh")
        env = _env(tmp_path / "team", GH_PACED_ACCOUNT="example-user")
    for hosts in (
        {"GH_HOST": "."},
        {"GH_HOST": ".", "GH_TEAM_HOST": "tenant.ghe.com"},
        {"GH_HOST": "tenant.ghe.com", "GH_TEAM_HOST": "."},
        {"GH_HOST": "github.com:443:443", "GH_TEAM_HOST": "github.com"},
        {"GH_HOST": "github.com", "GH_TEAM_HOST": "tenant:443."},
    ):
        with pytest.raises(GhResolveError, match="isn't a hostname"):
            resolve_gh({**env, **hosts}, use_source_root=False)
    assert not record.exists()


# The override split, identical in the Rust mirror. Every program here
# carries a slash, so the table stays about splitting: a bare word now
# has to name a file in a nonempty PATH entry, and the test below this
# one owns that reading in both editions.
_OVERRIDE_CASES = [
    ('/opt/gh "" x', ["/opt/gh", "", "x"]),
    ("/opt/gh ''", ["/opt/gh", ""]),
    ('"/opt/my gh" --x', ["/opt/my gh", "--x"]),
    (r"/opt/a\ b c", ["/opt/a b", "c"]),
    (r'"/a\$b"', [r"/a\$b"]),
    (r"'/a\b'", [r"/a\b"]),
    ("/a #b", ["/a", "#b"]),
    ("/a\tb", ["/a", "b"]),
    ("/a\x0bb", ["/a\x0bb"]),
    ("/a\rb", ["/a", "b"]),
]
_BAD_OVERRIDES = ['"a', "'a", "a\\", '""', '"" x', "'' x"]


def test_the_override_split_keeps_empty_arguments_and_refuses_bad_quoting(
    tmp_path: Path,
) -> None:
    for text, expected in _OVERRIDE_CASES:
        command = resolve_gh(
            _env(tmp_path / "empty", AGENT_UTILS_GH=text), use_source_root=False
        )
        assert command.argv == expected, text
    for text in _BAD_OVERRIDES:
        # GhResolveError, never shlex's own ValueError: callers catch only
        # the resolver's error.
        with pytest.raises(GhResolveError):
            resolve_gh(_env(tmp_path / "empty", AGENT_UTILS_GH=text), use_source_root=False)


def test_non_utf8_identity_refuses_rather_than_dropping_it(tmp_path: Path) -> None:
    _real_gh(tmp_path / "real")
    env = _env(tmp_path / "real")
    for extra in (
        {"GH_PACED_ACCOUNT": "acct-\udcff"},
        {"GH_PACED_ACCOUNT": "example-user", "GH_HOST": "tenant-\udcff"},
        {"GH_PACED_ACCOUNT": "example-user", "GH_TEAM_HOST": "tenant-\udcff"},
        {"AGENT_UTILS_GH": "/opt/gh-\udcff"},
    ):
        with pytest.raises(GhResolveError, match="isn't valid UTF-8"):
            resolve_gh({**env, **extra}, use_source_root=False)
    assert not (tmp_path / "real" / "gh-calls").exists()


def test_no_account_never_spawns_the_current_directorys_gh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Spawn whatever resolution returns, in a working directory holding a
    # recorder gh: a bare "gh" ran that recorder for every PATH below.
    stray, record = tmp_path / "stray", tmp_path / "record"
    work = tmp_path / "work"
    _recorder(work / "gh", stray)
    _recorder(tmp_path / "real" / "gh", record)
    monkeypatch.chdir(work)
    for env in (
        {"PATH": ""},
        {"PATH": ":"},
        {"PATH": ":/nonexistent-xyz"},
        {},
    ):
        with pytest.raises(GhResolveError, match="no GitHub CLI is available"):
            command = resolve_gh(env, use_source_root=False)
            subprocess.run([*command.argv, "pr", "list"], check=False, env=env)
        # An account that trims to nothing takes this route too.
        with pytest.raises(GhResolveError, match="no GitHub CLI is available"):
            resolve_gh({**env, "GH_PACED_ACCOUNT": "  "}, use_source_root=False)
    assert not stray.exists(), "the current directory's gh ran"
    # A judged candidate between empty entries is the file that runs.
    command = resolve_gh(
        {"PATH": os.pathsep.join(["", str(tmp_path / "real"), ""])},
        use_source_root=False,
    )
    assert Path(command.argv[0]).is_absolute()
    subprocess.run([*command.argv, "pr", "list"], check=True, env={})
    assert json.loads(record.read_text())["argv"] == ["pr", "list"]
    assert not stray.exists()


def test_the_whole_script_is_scanned_and_hardlinks_are_the_same_file(
    tmp_path: Path,
) -> None:
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    real = _real_gh(tmp_path / "real")
    # A hardcoded wrapper behind 70,000 bytes, and mentions
    # straddling a chunk boundary itself: a 64-byte head and then
    # 64 KiB reads end at 65600 and 131136, so a mention starting
    # three bytes earlier is what an overlap-free scan would miss.
    # The older cases padded by eye and straddled nothing.
    for index, at in enumerate((70000, 65600, 131136)):
        script = tmp_path / f"wrap{index}" / "gh"
        head = b"#!/bin/bash\n#"
        mention = b"\nexec /opt/gh-paced --account hardcoded\n"
        start = at if index == 0 else at - 3
        text = head + b"x" * (start - len(head) - len(b"\nexec /opt/")) + mention
        assert text[start : start + 8] == b"gh-paced"
        _bytes(script, text)
        command = resolve_gh(
            _env(tmp_path / "paced", script.parent, tmp_path / "real",
                 GH_PACED_ACCOUNT="example-user"),
            use_source_root=False,
        )
        assert str(real.resolve()) in command.argv, at
    # A hardlink to gh-paced isn't the real gh, however it's named.
    linked = tmp_path / "linked"
    linked.mkdir()
    os.link(paced, linked / "gh")
    command = resolve_gh(
        _env(tmp_path / "paced", linked, tmp_path / "real",
             GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )
    assert str(real.resolve()) in command.argv
    # And a declared wrapper may put its exec past any head, too.
    _script(
        tmp_path / "long" / "gh",
        _V1_HEAD + "#" + "x" * 70000 + "\n" + _V1_EXEC,
    )
    assert resolve_gh(
        _env(tmp_path / "long", GH_PACED_ACCOUNT="example-user"), use_source_root=False
    ).argv == [str((tmp_path / "long" / "gh").resolve())]


def test_deleting_the_shebang_doesnt_answer_as_the_real_gh(tmp_path: Path) -> None:
    # Python's own spawn raises an exec-format error for these files,
    # which is why this looked closed from here; gh-paced's spawn
    # retries one through /bin/sh and the inner account ran. The
    # resolver may not hand it over in the first place, on a PATH
    # candidate or a configured one, while a plausible ELF carrying
    # the word still answers. Identical in the Rust mirror.
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    real = _real_gh(tmp_path / "real")
    for name, data in _openings().items():
        candidate = _bytes(tmp_path / name / "gh", data)
        command = resolve_gh(
            _env(tmp_path / "paced", candidate.parent, tmp_path / "real",
                 GH_PACED_ACCOUNT="example-user"),
            use_source_root=False,
        )
        assert str(real.resolve()) in command.argv, name
        with pytest.raises(GhResolveError, match="GH_PACED_REAL_GH"):
            resolve_gh(
                _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user",
                     GH_PACED_REAL_GH=str(candidate)),
                use_source_root=False,
            )
    elf = _bytes(tmp_path / "elf" / "gh", _elf())
    command = resolve_gh(
        _env(tmp_path / "paced", elf.parent, tmp_path / "real",
             GH_PACED_ACCOUNT="example-user"),
        use_source_root=False,
    )
    assert command.argv[-3:] == ["--real-gh", str(elf.resolve()), "--"]
    assert command.argv[0] == str(paced.resolve())
    # The stated limit of that skip, so the guides can't quietly
    # promise more: the same header with a foreign machine and a
    # newline in the identification bytes, in front of a shell script
    # naming gh-paced, still skips the scan and answers on a PATH
    # candidate and a configured one alike. The kernel answers
    # ENOEXEC for it and gh-paced's pre-exec spawn ran the script
    # through /bin/sh in a probe, which is why this sits with the
    # hostile-configuration limits rather than with the accidental
    # wrappers above. Identical in the Rust mirror.
    crafted = bytearray(_elf()[: -len(b"gh-paced")])
    crafted[7] = 0x0A
    crafted[18:20] = (10).to_bytes(2, "little")
    polyglot = _bytes(
        tmp_path / "polyglot" / "gh",
        bytes(crafted) + b'\nexec /elsewhere/gh-paced --account somebody-else -- "$@"\n',
    )
    for env in (
        _env(tmp_path / "paced", polyglot.parent, tmp_path / "real",
             GH_PACED_ACCOUNT="example-user"),
        _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user",
             GH_PACED_REAL_GH=str(polyglot)),
    ):
        command = resolve_gh(env, use_source_root=False)
        assert command.argv[-3:] == ["--real-gh", str(polyglot.resolve()), "--"]


# Script shapes, identical in the Rust mirror.
_SHELL_SHEBANGS = [
    "#!/bin/bash",
    "#!/usr/bin/env bash",
    "#!/usr/bin/env -S bash -e",
    "#!/usr/bin/env -i bash",
    "#!/usr/bin/env -u FOO bash",
    "#!/usr/bin/env -i -u FOO -uBAR FOO=1 bash",
    "#!/usr/bin/env -- bash",
    "#!/usr/bin/env NAME=value bash",
    "#! /bin/sh -e",
]
_NOT_SHELL_SHEBANGS = [
    "#!/usr/bin/env -u",
    "#!/usr/bin/env -Z bash",
    "#!/usr/bin/env FOO=1 -i bash",
    "#!/usr/bin/env -0 bash",
    "#!/usr/bin/env -u FOO",
    "#!/usr/bin/python3",
]
_EXEC_SHAPES = [
    _V1_EXEC,
    'exec -c "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec -l "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec -a name "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec -cla name "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec -- "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec "$paced" --account "$a" \\\n    --hostname "$h" -- "$@"\n',
]
_NOT_EXEC_SHAPES = [
    # exec's own `--` can't be gh-paced's separator.
    'exec -- "$paced" --account "$a" --hostname "$h" "$@"\n',
    'exec -z "$paced" --account "$a" --hostname "$h" -- "$@"\n',
    'exec -a\n',
]


def test_script_shapes_agree_with_the_rust_mirror(tmp_path: Path) -> None:
    body = _V1_HEAD.split("\n", 1)[1]
    for index, shebang in enumerate(_SHELL_SHEBANGS):
        directory = tmp_path / f"shell{index}"
        _script(directory / "gh", shebang + "\n" + body + _V1_EXEC)
        assert resolve_gh(
            _env(directory, GH_PACED_ACCOUNT="example-user"), use_source_root=False
        ).argv == [str((directory / "gh").resolve())], shebang
    for index, shebang in enumerate(_NOT_SHELL_SHEBANGS):
        directory = tmp_path / f"notshell{index}"
        _script(directory / "gh", shebang + "\n" + body + _V1_EXEC)
        with pytest.raises(GhResolveError):
            resolve_gh(_env(directory, GH_PACED_ACCOUNT="example-user"),
                       use_source_root=False)
    for index, shape in enumerate(_EXEC_SHAPES):
        directory = tmp_path / f"exec{index}"
        _script(directory / "gh", _V1_HEAD + shape)
        assert resolve_gh(
            _env(directory, GH_PACED_ACCOUNT="example-user"), use_source_root=False
        ).argv == [str((directory / "gh").resolve())], shape
    for index, shape in enumerate(_NOT_EXEC_SHAPES):
        directory = tmp_path / f"notexec{index}"
        _script(directory / "gh", _V1_HEAD + shape)
        with pytest.raises(GhResolveError):
            resolve_gh(_env(directory, GH_PACED_ACCOUNT="example-user"),
                       use_source_root=False)
    # CRLF is a script; CR-only and U+2028 are one line to a shell.
    text = _V1_HEAD + _V1_EXEC
    _script(tmp_path / "crlf" / "gh", text.replace("\n", "\r\n"))
    assert resolve_gh(
        _env(tmp_path / "crlf", GH_PACED_ACCOUNT="example-user"), use_source_root=False
    ).argv
    for name, separated in (
        ("cr", text.replace("\n", "\r")),
        ("u2028", text.replace("\n", "\u2028")),
    ):
        _script(tmp_path / name / "gh", separated)
        with pytest.raises(GhResolveError):
            resolve_gh(_env(tmp_path / name, GH_PACED_ACCOUNT="example-user"),
                       use_source_root=False)


def test_a_non_utf8_path_runs_the_judged_file_not_a_decoy(tmp_path: Path) -> None:
    record, stray = tmp_path / "record", tmp_path / "stray"
    bad = tmp_path / os.fsdecode(b"bad-\xff")
    decoy = tmp_path / "bad-\ufffd"
    paced = _recorder(tmp_path / "off-path" / "gh-paced", record)
    _script(
        bad / "gh",
        "#!/bin/bash\n# gh-paced-wrapper/v1\n"
        f'paced="{paced}"\n'
        'exec "$paced" --account "$GH_PACED_ACCOUNT" --hostname "$GH_HOST" -- "$@"\n',
    )
    _recorder(decoy / "gh", stray)
    command = resolve_gh(
        {"PATH": str(bad), "GH_PACED_ACCOUNT": "example-user"}, use_source_root=False
    )
    assert os.fsencode(command.argv[0]).endswith(b"bad-\xff/gh")
    subprocess.run([*command.argv, "pr", "list"], check=True,
                   env=command.environment({}))
    assert json.loads(record.read_text())["argv"][-2:] == ["pr", "list"]
    assert not stray.exists(), "the replacement-character decoy ran"


def test_an_executable_bit_this_user_cant_use_doesnt_answer(tmp_path: Path) -> None:
    candidate = _script(tmp_path / "bin" / "gh", _V1_HEAD + _V1_EXEC)
    candidate.chmod(0o001)
    if os.access(candidate, os.X_OK):
        pytest.skip("this process can execute it anyway, so the bit isn't unusable here")
    real = _real_gh(tmp_path / "real")
    assert resolve_gh(_env(tmp_path / "bin", tmp_path / "real"),
                      use_source_root=False).argv == [str(real.resolve())]



def test_the_copy_paste_wrappers_declare_the_contract_and_run(tmp_path: Path) -> None:
    # The guide and the quickstart both carry the whole script, and a recipe
    # that hard-coded an account or forgot GH_PATH couldn't honestly have
    # the marker. Run what the docs actually say, with a recorder pacer.
    from wrkviz.gh_resolve import _declared_wrapper, source_root

    root = source_root()
    if root is None:
        pytest.skip("installed copy, with no checkout to read the guides from")
    scripts = []
    for name in ("USER_GUIDE.md", "QUICKSTART.md"):
        text = (root / "common" / "docs" / "gh-paced" / name).read_text()
        blocks = [
            block.split("```", 1)[0]
            for block in text.split("```bash\n")[1:]
            if "# gh-paced-wrapper/v1" in block.split("```", 1)[0]
        ]
        assert len(blocks) == 1, name
        scripts.append(blocks[0])
    assert scripts[0] == scripts[1]
    record = tmp_path / "record"
    paced = _program(
        tmp_path / "gh-paced",
        "import json, os, sys\n"
        f"open({str(record)!r}, 'w').write(json.dumps({{"
        "'argv': sys.argv[1:], "
        "'env': {k: os.environ.get(k) for k in "
        "('GH_PACED_ACCOUNT', 'GH_HOST', 'GH_TEAM_HOST', 'GH_TOKEN', 'GH_PATH')}}))\n",
    )
    fake_real = _program(tmp_path / "real-gh", "")
    script = scripts[0].replace("/opt/tools/bin/gh-paced", str(paced)).replace(
        "real_gh=/usr/bin/gh", f"real_gh={fake_real}"
    )
    wrapper = _script(tmp_path / "bin" / "gh", script)
    assert _declared_wrapper(wrapper)
    subprocess.run(
        [str(wrapper), "pr", "list"],
        check=True,
        env={"GH_PACED_ACCOUNT": " example-user ", "GH_HOST": "Tenant.GHE.com.:0443",
             "GH_TOKEN": "ambient"},
    )
    seen = json.loads(record.read_text())
    assert seen["argv"] == [
        "--account", "example-user", "--hostname", "tenant.ghe.com",
        "--real-gh", str(fake_real), "--", "pr", "list",
    ]
    assert seen["env"].pop("GH_PATH") == str(wrapper.resolve())
    assert seen["env"] == _IDENTITY
    conflict = subprocess.run(
        [str(wrapper), "pr", "list"],
        env={"GH_PACED_ACCOUNT": "example-user", "GH_HOST": "tenant.ghe.com",
             "GH_TEAM_HOST": "other.ghe.com"},
        capture_output=True, text=True,
    )
    assert conflict.returncode == 78 and "different hosts" in conflict.stderr
    # The printed script gets the same hostile host the resolvers do,
    # since a copy that echoes userinfo would differ where it matters.
    hostile = subprocess.run(
        [str(wrapper), "pr", "list"],
        env={"GH_PACED_ACCOUNT": "example-user",
             "GH_HOST": "user:PLANTED9X7@tenant.ghe.com",
             "GH_TEAM_HOST": "other.ghe.com"},
        capture_output=True, text=True,
    )
    assert hostile.returncode == 78
    assert "PLANTED9X7" not in hostile.stderr
    assert "GH_HOST=<invalid host> isn't a hostname" in hostile.stderr

    # The resolvers' invalid hosts, in the copy a reader pastes: `.` alone
    # used to supply github.com here, and the two orders disagreed.
    record.unlink()
    for hosts in (
        {"GH_HOST": "."},
        {"GH_HOST": ".", "GH_TEAM_HOST": "tenant.ghe.com"},
        {"GH_HOST": "tenant.ghe.com", "GH_TEAM_HOST": "."},
        {"GH_HOST": "github.com:443:443"},
        {"GH_HOST": "tenant:443."},
        {"GH_HOST": "x.example:8443:"},
        {"GH_HOST": "\xa0tenant.ghe.com"},
        {"GH_HOST": "\x1ctenant.ghe.com"},
    ):
        refused = subprocess.run(
            [str(wrapper), "pr", "list"],
            env={"GH_PACED_ACCOUNT": "example-user", **hosts},
            capture_output=True, text=True,
        )
        assert refused.returncode == 78, hosts
        assert "isn't a hostname" in refused.stderr, hosts
    assert not record.exists()

    # `bash gh` through PATH leaves $0 as the bare name, so a pin read from
    # $0 named $PWD/gh; BASH_SOURCE names the file that ran.
    work = tmp_path / "work"
    work.mkdir()
    subprocess.run(
        ["/bin/bash", "gh", "pr", "list"], check=True, cwd=work,
        env={"GH_PACED_ACCOUNT": "example-user",
             "PATH": os.pathsep.join([str(wrapper.parent), "/usr/bin", "/bin"])},
    )
    assert json.loads(record.read_text())["env"]["GH_PATH"] == str(wrapper.resolve())
    # Readlink comes from an absolute path, so a ./readlink behind an
    # empty PATH entry can't pin GH_PATH, and no PATH at all still works.
    record.unlink()
    planted = work / "readlink-ran"
    _program(work / "readlink", f"open({str(planted)!r}, 'w').write('ran')\nprint('/elsewhere/gh')\n")
    subprocess.run(
        [str(wrapper), "pr", "list"], check=True, cwd=work,
        env={"GH_PACED_ACCOUNT": "example-user", "PATH": ":/bin"},
    )
    assert not planted.exists()
    assert json.loads(record.read_text())["env"]["GH_PATH"] == str(wrapper.resolve())
    record.unlink()
    # A directory passes -x, and the real gh wasn't checked at all:
    # both seats want regular files now.
    for seat in ("paced", "real"):
        directory = tmp_path / f"dir-{seat}"
        directory.mkdir()
        text = script.replace(str(paced), str(directory)) if seat == "paced" else script.replace(
            str(fake_real), str(directory)
        )
        dir_wrapper = _script(tmp_path / f"dir-wrapper-{seat}" / "gh", text)
        refused = subprocess.run(
            [str(dir_wrapper), "pr", "list"],
            env={"GH_PACED_ACCOUNT": "example-user"},
            capture_output=True, text=True,
        )
        assert refused.returncode == 127, (seat, refused.stderr)
    assert not record.exists()
    # A relative pacer and a hardlink to the wrapper refuse too.
    relative = _script(
        tmp_path / "relative" / "gh",
        scripts[0].replace("/opt/tools/bin/gh-paced", "gh-paced"),
    )
    refused = subprocess.run(
        [str(relative), "pr", "list"], cwd=tmp_path,
        env={"GH_PACED_ACCOUNT": "example-user"},
        capture_output=True, text=True,
    )
    assert refused.returncode == 78 and "absolute" in refused.stderr
    own = tmp_path / "recursing" / "gh-paced"
    recursing = _script(
        tmp_path / "recursing" / "gh",
        scripts[0].replace("/opt/tools/bin/gh-paced", str(own)),
    )
    os.link(recursing, own)
    refused = subprocess.run(
        [str(recursing), "pr", "list"],
        env={"GH_PACED_ACCOUNT": "example-user"},
        capture_output=True, text=True,
    )
    assert refused.returncode == 78 and "recurse" in refused.stderr
    # The real-gh seat gets the same two checks, since a hardlink to the
    # wrapper there would recurse through gh-paced just as surely.
    relative_real = _script(
        tmp_path / "relative-real" / "gh",
        scripts[0]
        .replace("/opt/tools/bin/gh-paced", str(paced))
        .replace("real_gh=/usr/bin/gh", "real_gh=gh"),
    )
    refused = subprocess.run(
        [str(relative_real), "pr", "list"], cwd=tmp_path,
        env={"GH_PACED_ACCOUNT": "example-user"},
        capture_output=True, text=True,
    )
    assert refused.returncode == 78 and "absolute" in refused.stderr
    own_real = tmp_path / "recursing-real" / "real-gh"
    recursing_real = _script(
        tmp_path / "recursing-real" / "gh",
        scripts[0]
        .replace("/opt/tools/bin/gh-paced", str(paced))
        .replace("real_gh=/usr/bin/gh", f"real_gh={own_real}"),
    )
    os.link(recursing_real, own_real)
    refused = subprocess.run(
        [str(recursing_real), "pr", "list"],
        env={"GH_PACED_ACCOUNT": "example-user"},
        capture_output=True, text=True,
    )
    assert refused.returncode == 78 and "recurse" in refused.stderr
    assert not record.exists()


def test_a_bare_program_never_resolves_through_an_empty_path_entry(tmp_path: Path) -> None:
    work = tmp_path / "work"
    _program(work / "git", "")
    _program(work / "gh", "")
    tools = tmp_path / "tools"
    git = _program(tools / "git", "")
    for path in ("", ":", "::"):
        with pytest.raises(GhResolveError, match="nonempty PATH"):
            program_on_path("git", {"PATH": path})
    # The empty entry is skipped, not read as the working directory,
    # and a name with a slash stands as spelled.
    assert program_on_path("git", {"PATH": f":{tools}"}) == str(git)
    assert program_on_path("./git", {"PATH": ""}) == "./git"
    assert program_on_path("/opt/tools/git", {"PATH": ""}) == "/opt/tools/git"


def test_an_ordinary_program_keeps_its_shim_name_while_gh_stays_canonical(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A version manager exposes codex, git, hg and zstd as symlinks to
    # one dispatching binary, and canonicalizing every program ran all
    # of them under the shim's own name on a perfectly ordinary PATH.
    # The search didn't loosen with the answer: these are the same
    # nonempty entries, and only the file's name came back.
    shim = _program(
        tmp_path / "shimbin" / "mise-like",
        "import os, sys\nprint(os.path.basename(sys.argv[0]))\n",
    )
    work = tmp_path / "work"
    tools = work / "tools"
    tools.mkdir(parents=True)
    for name in ("git", "codex", " "):
        (tools / name).symlink_to(shim)
    _program(work / "git", "print('planted')\n")
    monkeypatch.chdir(work)
    here = Path.cwd()

    # Absolute, beside an empty entry, relative, and an explicit dot:
    # the entry's own file every time, anchored where it counted from
    # so a child's directory can't choose a different one later.
    assert program_on_path("git", {"PATH": str(tools)}) == str(tools / "git")
    assert program_on_path("git", {"PATH": f":{tools}:"}) == str(tools / "git")
    assert program_on_path("git", {"PATH": "tools"}) == str(here / "tools" / "git")
    assert program_on_path("git", {"PATH": "./tools"}) == str(here / "tools" / "git")
    assert program_on_path("git", {"PATH": "."}) == str(here / "git")
    assert program_on_path(" ", {"PATH": str(tools)}) == str(tools / " ")
    ran = subprocess.run(
        [program_on_path("codex", {"PATH": "tools"})],
        cwd=tmp_path, capture_output=True, text=True, env={},
    )
    assert ran.stdout.strip() == "codex", ran.stderr
    # Nothing about an empty, colon-only, missing or unset PATH moved.
    for env in ({"PATH": ""}, {"PATH": ":"}, {"PATH": ":/nope"}, {"PATH": "~/tools"}, {}):
        with pytest.raises(GhResolveError, match="nonempty PATH"):
            program_on_path("git", env)

    # The first executable regular file wins, and the shapes that were
    # never one yield to the next entry.
    other = tmp_path / "other"
    _program(other / "git", "print('other')\n")
    assert program_on_path("git", {"PATH": f"{other}:{tools}"}) == str(other / "git")
    (tmp_path / "skip").mkdir()
    for setup in ("non-executable", "directory", "dangling", "fifo"):
        entry = tmp_path / "skip" / setup
        entry.mkdir()
        if setup == "non-executable":
            _program(entry / "git", "").chmod(0o644)
        elif setup == "directory":
            (entry / "git").mkdir()
        elif setup == "dangling":
            (entry / "git").symlink_to(tmp_path / "nope")
        else:
            os.mkfifo(entry / "git")
        assert program_on_path("git", {"PATH": f"{entry}:{tools}"}) == str(
            tools / "git"
        ), setup

    # The named limit beside them: choosing the file before the spawn
    # means a shebangless first candidate, or one whose interpreter is
    # missing, shadows a working one where execvp moved on. Reading a
    # header wouldn't vouch for an execute-only binary or a binfmt_misc
    # format, so the spawn's own error is the answer.
    for name, text in (
        ("shebangless", "echo first\n"),
        ("missing-interp", "#!/no-such-interpreter-xyz\necho first\n"),
    ):
        broken = _script(tmp_path / name / "codex", text)
        chosen = program_on_path("codex", {"PATH": f"{tmp_path / name}:{tools}"})
        assert chosen == str(broken), name
        with pytest.raises(OSError):
            subprocess.run([chosen], capture_output=True, env={})

    # GitHub keeps the canonical target through every seat that judges
    # one: an explicit command, the override, and the plain gh a
    # no-account route answers with. A wrapper mustn't dispatch on its
    # name, which is the contract that price buys.
    team = _program(tmp_path / "team" / "gh-team", "print('gh-team')\n")
    (tools / "gh").symlink_to(team)
    canonical = str(team.resolve())
    monkeypatch.setenv("PATH", str(tools))
    assert GhCommand(["gh"]).argv == [canonical]
    assert GhCommand(["gh"]).spawn_argv() == [canonical]
    assert resolve_gh(
        {"PATH": str(tools), "AGENT_UTILS_GH": "gh"}, use_source_root=False
    ).argv == [canonical]
    assert resolve_gh({"PATH": str(tools)}, use_source_root=False).argv == [canonical]
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    configured = resolve_gh(
        {"PATH": f"{tmp_path / 'paced'}:{tools}", "GH_PACED_ACCOUNT": "example-user",
         "GH_PACED_REAL_GH": "gh"},
        use_source_root=False,
    )
    assert configured.argv[0] == str(paced.resolve())
    assert configured.argv[-3:] == ["--real-gh", canonical, "--"]
    # The same directory's git still answers by its own name.
    assert program_on_path("git", {"PATH": str(tools)}) == str(tools / "git")


def test_a_configured_real_gh_meets_the_path_judgement(tmp_path: Path) -> None:
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    env = _env(tmp_path / "paced", GH_PACED_ACCOUNT="example-user")
    hardlink = tmp_path / "hardlinked-gh"
    os.link(paced, hardlink)
    wrapper = _script(tmp_path / "wrapper-gh", "#!/bin/bash\nexec gh-paced --account someone -- \"$@\"\n")
    for configured in (hardlink, wrapper):
        with pytest.raises(GhResolveError, match="GH_PACED_REAL_GH"):
            resolve_gh({**env, "GH_PACED_REAL_GH": str(configured)}, use_source_root=False)
    # A clean configured file and a missing one both stand as spelled,
    # so gh-paced's own missing-gh refusal still answers for the latter.
    real = _real_gh(tmp_path / "real")
    for spelled in (str(real), str(tmp_path / "no-such-gh")):
        command = resolve_gh({**env, "GH_PACED_REAL_GH": spelled}, use_source_root=False)
        assert command.argv[-3:] == ["--real-gh", spelled, "--"]


def test_a_bare_override_never_spawns_the_current_directorys_gh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The guide recommends AGENT_UTILS_GH=gh, and that spelling came back
    # as the word itself: a spawn then read an empty PATH entry as the
    # working directory and ran the planted ./gh. The same cases stand in
    # the Rust mirror.
    stray, record = tmp_path / "stray", tmp_path / "record"
    work = tmp_path / "work"
    _recorder(work / "gh", stray)
    _recorder(tmp_path / "real" / "gh", record)
    monkeypatch.chdir(work)
    for path in ("", ":", ":/nope", "/nope"):
        with pytest.raises(GhResolveError, match="AGENT_UTILS_GH: gh isn't"):
            command = resolve_gh(
                {"PATH": path, "AGENT_UTILS_GH": "gh"}, use_source_root=False
            )
            subprocess.run([*command.argv, "pr", "list"], check=False,
                           env={"PATH": path})
    assert not stray.exists(), "the current directory's gh ran"

    real = str((tmp_path / "real" / "gh").resolve())
    # An account and a host nobody could validate don't change the choice:
    # the override is the documented escape hatch, and only its file
    # naming got honest.
    command = resolve_gh(
        {"PATH": f":{tmp_path / 'real'}:", "AGENT_UTILS_GH": "gh",
         "GH_PACED_ACCOUNT": "example-user", "GH_HOST": "x.example:8443:"},
        use_source_root=False,
    )
    assert command == GhCommand([real])
    subprocess.run([*command.argv, "pr", "list"], check=True, env={})
    assert json.loads(record.read_text())["argv"] == ["pr", "list"]
    assert not stray.exists()

    # Only the first word is the program this code spawns. Later words
    # stand verbatim, program-shaped or not, quoting makes one bare name
    # with a space in it, and with no shell in sight an env-style
    # assignment is the program being looked for.
    _recorder(tmp_path / "real" / "my gh", record)
    _recorder(tmp_path / "real" / "env", record)
    env = {"PATH": str(tmp_path / "real")}
    assert resolve_gh({**env, "AGENT_UTILS_GH": "gh pr gh --flag"},
                      use_source_root=False).argv == [real, "pr", "gh", "--flag"]
    assert resolve_gh({**env, "AGENT_UTILS_GH": '"my gh" --x'},
                      use_source_root=False).argv == [
        str((tmp_path / "real" / "my gh").resolve()), "--x"]
    assert resolve_gh({**env, "AGENT_UTILS_GH": "env FOO=1 gh"},
                      use_source_root=False).argv == [
        str((tmp_path / "real" / "env").resolve()), "FOO=1", "gh"]
    with pytest.raises(GhResolveError, match=r"FOO=1 isn't"):
        resolve_gh({**env, "AGENT_UTILS_GH": "FOO=1 gh"}, use_source_root=False)
    # A slash stands exactly as spelled, missing or working-directory
    # relative, because a spawn doesn't search for it.
    for text in ("/no-such/gh --x", "./gh", "tools/gh"):
        assert resolve_gh({"PATH": ":/nope", "AGENT_UTILS_GH": text},
                          use_source_root=False).argv[0] == text.split()[0]

    # A relative entry counts from this process's directory, and a
    # non-UTF-8 one runs the judged file rather than its decoy.
    monkeypatch.chdir(tmp_path)
    assert resolve_gh({"PATH": "real", "AGENT_UTILS_GH": "gh"},
                      use_source_root=False).argv == [real]
    bad = tmp_path / os.fsdecode(b"bad-\xff")
    _recorder(bad / "gh", record)
    _recorder(tmp_path / "bad-\ufffd" / "gh", stray)
    command = resolve_gh({"PATH": str(bad), "AGENT_UTILS_GH": "gh"},
                         use_source_root=False)
    assert os.fsencode(command.argv[0]).endswith(b"bad-\xff/gh")
    subprocess.run([*command.argv, "pr", "list"], check=True, env={})
    assert not stray.exists()


def test_every_explicit_seam_names_a_file_or_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # GhCommand is the seat the planner's --gh-cmd and wrkviz's explicit
    # transport both build, so neither can forget to ask. An empty
    # transport command used to make "api" the program it spawned.
    from wrkviz.github_metadata import GhApiTransport

    stray, record = tmp_path / "stray", tmp_path / "record"
    work = tmp_path / "work"
    _recorder(work / "gh", stray)
    _recorder(tmp_path / "real" / "gh", record, "HTTP/2.0 200 OK\r\n\r\n{}")
    monkeypatch.chdir(work)
    monkeypatch.setenv("PATH", ":/nope")
    for build in (
        lambda: GhCommand(["gh"]),
        lambda: GhCommand(["gh", "--flag"]),
        lambda: GhApiTransport(gh="gh"),
        lambda: GhApiTransport(gh=["gh", "--flag"]),
    ):
        with pytest.raises(GhResolveError, match="gh isn't in a nonempty PATH"):
            build()
    for build in (
        lambda: GhCommand([]),
        lambda: GhCommand([""]),
        lambda: GhApiTransport(gh=[]),
        lambda: GhApiTransport(gh=""),
    ):
        with pytest.raises(GhResolveError, match="no program|empty program"):
            build()
    assert not stray.exists()
    assert GhCommand(["/no-such/gh"]).argv == ["/no-such/gh"]

    monkeypatch.setenv("PATH", f":{tmp_path / 'real'}")
    transport = GhApiTransport(gh="gh")
    assert transport.gh is not None
    assert transport.gh.argv == [str((tmp_path / "real" / "gh").resolve())]
    response = transport.get(
        url="https://api.github.com/repos/o/r/pulls/1", headers={},
        timeout_seconds=5.0,
    )
    assert response.status == 200
    assert json.loads(record.read_text())["argv"][:3] == [
        "api", "--hostname", "github.com"]
    assert not stray.exists()

    # Construction isn't the guard, because argv is a list a caller can
    # clear afterwards: a cleared transport ran a planted ./api, since
    # "api" became the program behind the empty PATH entry. The spawn
    # seat judges again, before its own arguments join the line.
    from wrkviz.github_metadata import GitHubMetadataError

    _recorder(work / "api", stray)
    _recorder(work / "pr", stray)
    url = "https://api.github.com/repos/o/r/pulls/1"
    assert transport.gh is not None
    transport.gh.argv.clear()
    with pytest.raises(GitHubMetadataError, match="names no program"):
        transport.get(url=url, headers={}, timeout_seconds=5.0)
    # A bare rewrite resolves from a nonempty entry or refuses; the
    # planted files in the working directory answer for neither.
    monkeypatch.setenv("PATH", ":/nope")
    for rewritten in (["gh"], ["api"], ["pr"], [""]):
        transport.gh.argv[:] = rewritten
        with pytest.raises(GitHubMetadataError, match="nonempty PATH|empty program"):
            transport.get(url=url, headers={}, timeout_seconds=5.0)
    assert not stray.exists(), "a planted working-directory file ran"
    monkeypatch.setenv("PATH", f":{tmp_path / 'real'}")
    transport.gh.argv[:] = ["gh"]
    record.unlink()
    assert transport.get(url=url, headers={}, timeout_seconds=5.0).status == 200
    assert json.loads(record.read_text())["argv"][:1] == ["api"]
    assert not stray.exists()


def test_a_bare_configured_real_gh_is_the_judged_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Judging Path("gh") read ./gh, while gh-paced would have searched
    # PATH for the word it was handed. A wrapper planted here and a clean
    # gh on PATH tell the two readings apart. Identical in the Rust mirror.
    paced = _program(tmp_path / "paced" / "gh-paced", "")
    real = _real_gh(tmp_path / "real")
    work = tmp_path / "work"
    _script(work / "gh", "#!/bin/bash\nexec gh-paced --account someone -- \"$@\"\n")
    monkeypatch.chdir(work)
    env = {"PATH": f":{tmp_path / 'paced'}:{tmp_path / 'real'}",
           "GH_PACED_ACCOUNT": "example-user", "GH_PACED_REAL_GH": "gh"}
    command = resolve_gh(env, use_source_root=False)
    assert command.argv[-3:] == ["--real-gh", str(real.resolve()), "--"]
    assert command.argv[0] == str(paced.resolve())
    # No nonempty entry holds it: the resolver refuses by name, where a
    # slash-carrying missing file still stands for gh-paced to refuse.
    with pytest.raises(GhResolveError, match="GH_PACED_REAL_GH: gh isn't"):
        resolve_gh({**env, "PATH": f":{tmp_path / 'paced'}:/nope"},
                   use_source_root=False)
    assert resolve_gh({**env, "GH_PACED_REAL_GH": "/no-such/gh"},
                      use_source_root=False).argv[-3:] == [
        "--real-gh", "/no-such/gh", "--"]
    # And a bare wrapper script meets the don't-wrap judgement.
    _script(tmp_path / "wrap" / "gh",
            "#!/bin/bash\nexec gh-paced --account someone -- \"$@\"\n")
    with pytest.raises(GhResolveError, match="GH_PACED_REAL_GH names"):
        resolve_gh({**env, "PATH": f"{tmp_path / 'paced'}:{tmp_path / 'wrap'}"},
                   use_source_root=False)


def test_a_symlink_loop_yields_and_dot_dot_isnt_folded(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Every guide names a loop among the shapes that yield and promises
    # that .. isn't folded away, and a review probe checked both while
    # nothing shipped did. The yielding shapes beside them — a
    # non-executable file, a directory, a dangling symlink, a fifo —
    # are in the shim test above.
    work = tmp_path / "work"
    tools = work / "tools"
    git = _program(
        tools / "git",
        "import os, sys\nprint(os.path.basename(sys.argv[0]))\n",
    )
    monkeypatch.chdir(work)
    here = Path.cwd()

    # A loop in one node or two, and a loop as the entry itself: none
    # of them is an executable regular file, so the working copy
    # behind each one answers. The canonical reading a GitHub command
    # gets yields the same way, since it's one search with two answers.
    single = tmp_path / "single"
    single.mkdir()
    (single / "git").symlink_to(single / "git")
    pair = tmp_path / "pair"
    pair.mkdir()
    (pair / "git").symlink_to(pair / "other")
    (pair / "other").symlink_to(pair / "git")
    entry_loop = tmp_path / "entry-loop"
    entry_loop.symlink_to(entry_loop, target_is_directory=True)
    for entry in (single, pair, entry_loop):
        assert program_on_path("git", {"PATH": f"{entry}:{tools}"}) == str(git), entry
        with pytest.raises(GhResolveError, match="nonempty PATH"):
            program_on_path("git", {"PATH": str(entry)})
    team = _program(tmp_path / "team" / "gh-team", "print('gh-team')\n")
    (tools / "gh").symlink_to(team)
    (single / "gh").symlink_to(single / "gh")
    monkeypatch.setenv("PATH", f"{single}:{tools}")
    assert GhCommand(["gh"]).argv == [str(team.resolve())]

    # .. stays in the answer, relative and absolute alike, and the
    # kernel walks it. Anchoring a relative entry names the same file
    # the entry named without resolving a symlink or folding anything
    # by hand.
    assert program_on_path("git", {"PATH": "tools/../tools"}) == str(
        here / "tools" / ".." / "tools" / "git"
    )
    assert program_on_path("git", {"PATH": "../work/tools"}) == str(
        here / ".." / "work" / "tools" / "git"
    )
    assert program_on_path("git", {"PATH": f"{tools}/../tools"}) == (
        f"{tools}/../tools/git"
    )
    ran = subprocess.run(
        [program_on_path("git", {"PATH": "tools/../tools"})],
        cwd=tmp_path, capture_output=True, text=True, env={},
    )
    assert ran.stdout.strip() == "git", ran.stderr

    # The case that proves it rather than illustrating it. linkdir
    # points outside work/, so the kernel walks the symlink before the
    # .. and linkdir/../tools isn't work/tools at all; folding by hand
    # would have found the planted copy and run it.
    outside = tmp_path / "outside"
    outside.mkdir()
    (work / "linkdir").symlink_to(outside, target_is_directory=True)
    with pytest.raises(GhResolveError, match="nonempty PATH"):
        program_on_path("git", {"PATH": "linkdir/../tools"})
    # A symlinked directory without the .. still answers under its own
    # name, so the refusal above is the kernel's walk and not a
    # suspicion of symlinks.
    outside_git = _program(outside / "git", "print('outside')\n")
    assert outside_git.exists()
    assert program_on_path("git", {"PATH": "linkdir"}) == str(here / "linkdir" / "git")
    ran = subprocess.run(
        [program_on_path("git", {"PATH": "linkdir"})],
        cwd=tmp_path, capture_output=True, text=True, env={},
    )
    assert ran.stdout.strip() == "outside", ran.stderr
